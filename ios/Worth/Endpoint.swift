import Foundation

/// The installed build determines the server. Pages and links cannot change it.
struct Endpoint {
    let root: URL

    init?(host: String, simulatorPort: String? = nil) {
        if host.isEmpty, let text = simulatorPort, let port = Int(text),
           String(port) == text, (1024...65535).contains(port) {
            root = URL(string: "http://localhost:\(port)/")!
            return
        }
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        guard labels.count >= 2, host.utf8.count <= 253,
              labels.last?.contains(where: { $0.isLetter }) == true,
              labels.allSatisfy({ label in
                  (1...63).contains(label.count) && label.first != "-" && label.last != "-" &&
                  label.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }
              }),
              let url = URL(string: "https://\(host.lowercased())/") else { return nil }
        root = url
    }

    var isSimulatorTest: Bool {
        #if DEBUG && targetEnvironment(simulator)
        return root.host == "localhost" &&
            Bundle.main.bundleIdentifier == "app.worth.mobile.ios.qa"
        #else
        return false
        #endif
    }

    static var configured: Self? {
        let info = Bundle.main.infoDictionary ?? [:]
        let host = info["WorthHost"] as? String ?? ""
        #if DEBUG && targetEnvironment(simulator)
        return Self(host: host, simulatorPort: info["WorthLocalPort"] as? String)
        #else
        return Self(host: host)
        #endif
    }

    enum Route { case page, bank, csv, blocked }

    func route(_ url: URL?) -> Route {
        guard let url, url.user == nil, url.password == nil,
              url.scheme?.lowercased() == root.scheme, url.host?.lowercased() == root.host,
              (url.port ?? 443) == (root.port ?? 443),
              let parts = URLComponents(url: url, resolvingAgainstBaseURL: false)
        else { return .blocked }
        let path = parts.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        if path == "bank_connections/new" { return .bank }
        if path == "transactions.csv" ||
            (path == "transactions" && parts.queryItems?.contains(
                where: { $0.name == "format" && $0.value == "csv" }) == true) { return .csv }
        return .page
    }

    func browserURL(for route: Route) -> URL {
        route == .bank ? root.appendingPathComponent("bank_connections/new") : root
    }

    func acceptsCSV(_ response: URLResponse) -> Bool {
        guard let http = response as? HTTPURLResponse else { return false }
        return route(http.url) == .csv && http.statusCode == 200 && http.mimeType == "text/csv"
    }
}

/// Back loads a fresh GET, never a WebKit page snapshot or a submitted form.
struct PageHistory {
    private(set) var pages: [URL] = []
    var canGoBack: Bool { pages.count > 1 }
    var current: URL? { pages.last }

    mutating func record(_ url: URL) {
        if ["/sign_up", "/sign_in", "/sign_in/passkey", "/sign_out"].contains(url.path) {
            pages.removeAll()
            return
        }
        if pages.last != url { pages.append(url) }
        if pages.count > 32 { pages.removeFirst() }
    }

    mutating func back() -> URL? {
        guard canGoBack else { return nil }
        pages.removeLast()
        return current
    }
}
