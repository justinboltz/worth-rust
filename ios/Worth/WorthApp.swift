import SwiftUI
import WebKit

@main
struct WorthApp: App {
    var body: some Scene {
        WindowGroup {
            if let endpoint = Endpoint.configured {
                LedgerWindow(endpoint: endpoint)
            } else {
                ContentUnavailableView("Server required", systemImage: "lock.shield",
                    description: Text("Install a build configured for your Worth server."))
            }
        }
    }
}

private struct WebContent: PlatformWebView {
    let web: WKWebView
    #if os(iOS)
    func makeUIView(context: Context) -> WKWebView { web }
    func updateUIView(_ view: WKWebView, context: Context) {}
    #else
    func makeNSView(context: Context) -> WKWebView { web }
    func updateNSView(_ view: WKWebView, context: Context) {}
    #endif
}

#if os(iOS)
private typealias PlatformWebView = UIViewRepresentable
#else
private typealias PlatformWebView = NSViewRepresentable
#endif

@MainActor
private struct LedgerWindow: View {
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.openURL) private var openURL
    @StateObject private var browser: WorthBrowser
    private let teal = Color(red: 0, green: 0.48, blue: 0.44)

    init(endpoint: Endpoint) {
        _browser = StateObject(wrappedValue: WorthBrowser(endpoint: endpoint))
    }

    var body: some View {
        VStack(spacing: 0) {
            ZStack(alignment: .top) {
                WebContent(web: browser.web)
                    .accessibilityHidden(browser.unavailable || scenePhase != .active)
                if browser.busy { ProgressView().padding(10).background(.regularMaterial, in: Capsule()) }
                if browser.unavailable {
                    ContentUnavailableView {
                        Label("Can’t reach Worth", systemImage: "wifi.slash")
                    } description: {
                        Text("Check your connection and make sure your Worth server is running.")
                    } actions: {
                        Button("Try again") { browser.refresh() }.buttonStyle(.borderedProminent)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(.background)
                }
            }
            Divider()
            HStack {
                control("Back", "chevron.backward", browser.back)
                    .disabled(!browser.history.canGoBack || browser.busy)
                Spacer()
                control("Overview", "house", browser.home).disabled(browser.busy)
                Spacer()
                control("Transactions", "list.bullet.rectangle", browser.transactions)
                    .disabled(browser.busy || browser.history.current == nil)
                Spacer()
                control("Refresh", "arrow.clockwise", browser.refresh).disabled(browser.busy)
                Spacer()
                control("Open in browser", "safari") { browser.openBrowser(browser.endpoint.root) }
            }
            .padding(.horizontal, 22)
            .padding(.vertical, 4)
            .background(.bar)
        }
        .tint(teal)
        .overlay {
            if scenePhase != .active {
                ZStack {
                    teal.ignoresSafeArea()
                    Text("worth").font(.largeTitle.bold()).foregroundStyle(.white)
                }
            }
        }
        .onAppear { [browser] in
            browser.openBrowser = { [weak browser, openURL] url in
                openURL(url) { accepted in
                    if !accepted { browser?.message = "Open Worth in a browser to continue." }
                }
            }
            browser.start()
        }
        .alert("Confirm change", isPresented: Binding(
            get: { browser.question != nil },
            set: { if !$0 { browser.answer(false) } }
        )) {
            Button("Cancel", role: .cancel) { browser.answer(false) }
            Button("Continue", role: .destructive) { browser.answer(true) }
        } message: { Text(browser.question ?? "") }
        .alert("Worth", isPresented: Binding(
            get: { browser.message != nil }, set: { if !$0 { browser.message = nil } }
        )) {
            Button("OK") { browser.message = nil }
        } message: { Text(browser.message ?? "") }
        .fileExporter(isPresented: $browser.exporting, document: browser.document,
                      contentType: .commaSeparatedText, defaultFilename: "worth-transactions") { result in
            if case .failure = result { browser.message = "The CSV file couldn’t be saved." }
        }
        .onChange(of: browser.exporting) { _, showing in
            if !showing { browser.document = nil }
        }
    }

    private func control(_ label: String, _ icon: String,
                         _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon).font(.title3).frame(minWidth: 44, minHeight: 44)
        }
        .accessibilityLabel(label)
        .accessibilityIdentifier(browser.endpoint.isSimulatorTest && label == "Open in browser"
            ? "Worth QA local" : "Worth " + label)
    }
}
