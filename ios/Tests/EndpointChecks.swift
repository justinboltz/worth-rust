import Foundation

@main
struct EndpointChecks {
    static func main() {
        let site = Endpoint(host: "worth.example.test")!
        let local = Endpoint(host: "", simulatorPort: "3001")!
        precondition(Endpoint(host: "") == nil)
        for invalid in ["0", "22", "65536", "3001/path", "+3001", ""] {
            precondition(Endpoint(host: "", simulatorPort: invalid) == nil)
        }
        for invalid in ["localhost", "://", "127.0.0.1", "my.site:3001", "user@host.test",
                        "host.test/path", ".host", "host..test", "host.test?query", "host.test."] {
            precondition(Endpoint(host: invalid) == nil)
        }
        func check(_ absolute: String, _ expected: Endpoint.Route) {
            precondition(site.route(URL(string: absolute)) == expected, absolute)
        }
        check("https://WORTH.example.test:443/transactions?source=manual", .page)
        check("https://worth.example.test/bank_connections/new", .bank)
        check("https://worth.example.test/transactions.csv?source=manual", .csv)
        check("https://worth.example.test/transactions?tag=a&format=csv", .csv)
        check("https://worth.example.test/transactions?q=format=csv", .page)
        check("http://worth.example.test/", .blocked)
        check("https://other.example.test/", .blocked)
        check("https://worth.example.test:8000/", .blocked)
        check("https://other@worth.example.test/", .blocked)
        check("file:///tmp/ledger", .blocked)
        check("about:blank", .blocked)
        precondition(local.route(URL(string: "http://localhost:3001/")) == .page)
        precondition(local.route(URL(string: "http://localhost:3002/")) == .blocked)
        precondition(local.route(URL(string: "http://127.0.0.1:3001/")) == .blocked)
        precondition(site.browserURL(for: .page) == site.root)
        func accepts(_ url: String, _ code: Int, _ type: String) -> Bool {
            site.acceptsCSV(HTTPURLResponse(url: URL(string: url)!, statusCode: code,
                httpVersion: "HTTP/1.1", headerFields: ["Content-Type":type])!)
        }
        let csv = "https://worth.example.test/transactions.csv"
        precondition(accepts(csv, 200, "text/csv; charset=utf-8"))
        precondition(!accepts(csv, 200, "text/html"))
        precondition(!accepts(csv, 401, "text/csv"))
        precondition(!accepts("https://another.example.test/transactions.csv", 200, "text/csv"))
        var history = PageHistory()
        history.record(local.root)
        let ledger = local.root.appendingPathComponent("transactions")
        history.record(ledger)
        history.record(ledger)
        precondition(history.back() == local.root)
        precondition(!history.canGoBack)
        for n in 0..<40 { history.record(ledger.appendingPathComponent(String(n))) }
        precondition(history.pages.count == 32)
        history.record(local.root.appendingPathComponent("sign_in"))
        precondition(history.current == nil && history.back() == nil)
        print("Origin, browser handoff, CSV and session history checks passed")
    }
}
