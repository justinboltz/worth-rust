import SwiftUI
import UniformTypeIdentifiers
import WebKit

struct CSVDocument: FileDocument {
    static var readableContentTypes: [UTType] { [.commaSeparatedText] }
    let contents: Data
    init(_ contents: Data) { self.contents = contents }
    init(configuration: ReadConfiguration) throws {
        guard let data = configuration.file.regularFileContents else { throw CocoaError(.fileReadCorruptFile) }
        contents = data
    }
    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: contents)
    }
}

@MainActor
final class WorthBrowser: NSObject, ObservableObject, WKNavigationDelegate, WKUIDelegate, WKDownloadDelegate {
    let endpoint: Endpoint
    let web: WKWebView
    @Published private(set) var history = PageHistory()
    @Published private(set) var busy = false
    @Published private(set) var unavailable = false
    @Published var message: String?
    @Published var question: String?
    @Published var document: CSVDocument?
    @Published var exporting = false
    var openBrowser: (URL) -> Void = { _ in }
    private var confirmation: ((Bool) -> Void)?
    private var activeDownload: WKDownload?
    private var destination: URL?
    private var nextPage: URL?
    private var submitting = false
    private let staging = FileManager.default.temporaryDirectory
        .appendingPathComponent("WorthCSV", isDirectory: true)

    init(endpoint: Endpoint) {
        self.endpoint = endpoint
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.applicationNameForUserAgent = "Worth iOS"
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        // Each page gets a real navigation policy check, including bank links,
        // sign-out and server validation errors. Keep the site's own JS helpers.
        config.userContentController.addUserScript(WKUserScript(
            source: "document.documentElement.setAttribute('data-turbo', 'false')",
            injectionTime: .atDocumentEnd, forMainFrameOnly: true))
        web = WKWebView(frame: .zero, configuration: config)
        super.init()
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsBackForwardNavigationGestures = false
        // Only one app window. Clean a partial download left by a forced quit.
        try? FileManager.default.removeItem(at: staging)
        #if os(iOS)
        Self.clearUploadCopies(in: FileManager.default.temporaryDirectory)
        #endif
    }

    #if os(iOS)
    // WKWebView can leave local copies of picked files even after sign-out.
    // A committed navigation has replaced the old form. Never remove a file
    // while the user is still choosing it or a request is in flight.
    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        Self.clearUploadCopies(in: FileManager.default.temporaryDirectory)
    }

    static func clearUploadCopies(in directory: URL) {
        let manager = FileManager.default
        guard let entries = try? manager.contentsOfDirectory(at: directory,
            includingPropertiesForKeys: [.isDirectoryKey, .isSymbolicLinkKey]) else { return }
        for entry in entries where entry.lastPathComponent.hasPrefix("WKFileUploadPanel-") {
            guard let values = try? entry.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey]),
                  values.isDirectory == true, values.isSymbolicLink == false else { continue }
            try? manager.removeItem(at: entry)
        }
    }
    #endif

    func start() {
        if web.url == nil && !busy && !unavailable { load(endpoint.root) }
    }

    func home() { load(endpoint.root) }
    func transactions() { load(endpoint.root.appendingPathComponent("transactions")) }
    func refresh() { load(history.current ?? endpoint.root) }
    func back() {
        if let url = history.back() { load(url) }
    }

    private func load(_ url: URL) {
        guard endpoint.route(url) == .page else { return }
        unavailable = false
        busy = true
        web.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20))
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        let request = action.request
        let route = endpoint.route(request.url)
        let read = request.httpMethod == "GET"
        guard action.targetFrame?.isMainFrame == true, read || request.httpMethod == "POST" else {
            decisionHandler(.cancel)
            return
        }
        switch route {
        case .bank:
            decisionHandler(.cancel)
            if read { openBrowser(endpoint.browserURL(for: .bank)) }
        case .blocked:
            decisionHandler(.cancel)
        case .csv:
            // Let the server enforce the session and handle a sign-in redirect.
            // Convert to a download only after checking the actual response.
            decisionHandler(read && activeDownload == nil && !exporting ? .allow : .cancel)
        case .page:
            submitting = !read
            nextPage = read ? request.url : nil
            decisionHandler(.allow)
        }
    }

    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        guard response.isForMainFrame, let url = response.response.url else {
            decisionHandler(.cancel)
            return
        }
        if endpoint.acceptsCSV(response.response) && activeDownload == nil && !exporting {
            busy = false
            decisionHandler(.download)
            return
        }
        guard endpoint.route(url) == .page && response.canShowMIMEType else {
            busy = false
            message = "Worth couldn’t open this response. Try again from the ledger."
            decisionHandler(.cancel)
            return
        }
        if let http = response.response as? HTTPURLResponse, http.statusCode >= 500 {
            disconnected()
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        busy = true
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        busy = false
        unavailable = false
        if let url = webView.url, endpoint.route(url) == .page, !submitting, nextPage != nil {
            history.record(url)
        }
    }

    private func disconnected() {
        busy = false
        unavailable = true
        if submitting {
            message = "Worth couldn’t confirm the change. Check the ledger before submitting it again."
        }
    }

    private func failed(_ error: Error) {
        let failure = error as NSError
        if failure.domain == NSURLErrorDomain && failure.code == NSURLErrorCancelled { return }
        // WebKit interrupts a load intentionally when its policy hands it off.
        if failure.domain == "WebKitErrorDomain" && failure.code == 102 { return }
        disconnected()
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        failed(error)
    }
    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
                 withError error: Error) {
        failed(error)
    }
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { disconnected() }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage text: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        guard frame.isMainFrame, endpoint.route(frame.request.url) == .page, confirmation == nil else {
            completionHandler(false)
            return
        }
        confirmation = completionHandler
        question = text
    }

    func answer(_ confirmed: Bool) {
        let reply = confirmation
        confirmation = nil
        question = nil
        reply?(confirmed)
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse,
                 didBecome download: WKDownload) {
        guard activeDownload == nil else {
            download.cancel { _ in }
            return
        }
        activeDownload = download
        download.delegate = self
    }

    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse,
                  suggestedFilename: String, completionHandler: @escaping (URL?) -> Void) {
        guard activeDownload === download, endpoint.acceptsCSV(response) else {
            completionHandler(nil)
            return
        }
        do {
            var attributes: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
            #if os(iOS)
            attributes[.protectionKey] = FileProtectionType.complete
            #endif
            try FileManager.default.createDirectory(at: staging, withIntermediateDirectories: true,
                                                    attributes: attributes)
            let file = staging.appendingPathComponent(UUID().uuidString + ".csv")
            destination = file
            completionHandler(file)
        } catch {
            completionHandler(nil)
            clearDownload()
            message = "Worth couldn’t prepare the CSV file."
        }
    }

    private func clearDownload() {
        if let destination { try? FileManager.default.removeItem(at: destination) }
        destination = nil
        activeDownload = nil
    }

    func downloadDidFinish(_ download: WKDownload) {
        guard activeDownload === download else { return }
        defer { clearDownload() }
        guard let destination, let data = try? Data(contentsOf: destination), !data.isEmpty else {
            message = "No CSV file was saved. Try exporting again."
            return
        }
        document = CSVDocument(data)
        exporting = true
    }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        guard activeDownload === download else { return }
        clearDownload()
        message = "The download stopped. Try exporting again."
    }
}
