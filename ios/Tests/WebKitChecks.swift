// The same WebKit scenarios run on the simulator and in a macOS companion process.
import WebKit
#if os(iOS)
import UIKit
import XCTest
@testable import Worth

final class WorthEngineTests: XCTestCase {
    @MainActor
    func testOnlyWebKitUploadCopiesAreRemoved() throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try files.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: root) }
        let original = root.appendingPathComponent("Documents")
        let copy = root.appendingPathComponent("WKFileUploadPanel-sample")
        for directory in [original, copy] {
            try files.createDirectory(at: directory, withIntermediateDirectories: false)
            try Data("sample".utf8).write(to: directory.appendingPathComponent("mint.csv"))
        }
        let link = root.appendingPathComponent("WKFileUploadPanel-link")
        try files.createSymbolicLink(at: link, withDestinationURL: original)
        let unrelated = root.appendingPathComponent("WKFileUploadPanel-not-a-folder")
        try Data().write(to: unrelated)
        WorthBrowser.clearUploadCopies(in: root)
        XCTAssertFalse(files.fileExists(atPath: copy.path))
        XCTAssertTrue(files.fileExists(atPath: link.path))
        XCTAssertTrue(files.fileExists(atPath: unrelated.path))
        XCTAssertEqual(try Data(contentsOf: original.appendingPathComponent("mint.csv")), Data("sample".utf8))
    }

    @MainActor
    func testDisposableLedger() async throws {
        guard let endpoint = Endpoint.configured, endpoint.isSimulatorTest else {
            throw XCTSkip("Run bin/ios test to use an isolated server and simulator.")
        }
        let browser = WorthBrowser(endpoint: endpoint)
        browser.web.frame = CGRect(x: 0, y: 0, width: 390, height: 760)
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = try XCTUnwrap(scene.windows.first)
        window.addSubview(browser.web)
        defer { browser.web.removeFromSuperview() }
        try await WebKitChecks.run(browser)
    }
}
#else
import AppKit
@main
struct CheckLauncher {
    @MainActor static func main() { WebKitChecks.main() }
}
#endif
@MainActor
struct WebKitChecks {
    struct Failure: Error, CustomStringConvertible {
        let description: String
        init(_ text: String) { description = text }
    }

    #if os(macOS)
    static func main() {
        setbuf(stdout, nil)
        alarm(90)
        let app = NSApplication.shared
        app.setActivationPolicy(.prohibited)
        Task { @MainActor in
            do {
                guard CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--disposable",
                      let endpoint = Endpoint(host: "", simulatorPort: CommandLine.arguments[2])
                else { throw Failure("Expected --disposable PORT") }
                let browser = WorthBrowser(endpoint: endpoint)
                browser.web.frame = CGRect(x: 0, y: 0, width: 390, height: 760)
                try await run(browser)
                print("WebKit checks passed")
                exit(0)
            } catch {
                print("WebKit test failed: \(error)")
                exit(1)
            }
        }
        app.run()
    }
    #endif

    static func run(_ browser: WorthBrowser) async throws {
        let web = browser.web
        let endpoint = browser.endpoint
        let email = UUID().uuidString + "@example.test"
        let pass = UUID().uuidString
        var external: URL?
        browser.openBrowser = { external = $0 }
        func js(_ script: String) async throws {
            _ = try await web.evaluateJavaScript("(() => { \(script) })()")
        }
        func wait(_ label: String, _ ready: () async throws -> Bool) async throws {
            for _ in 0..<160 {
                if try await ready() { return }
                try await Task.sleep(for: .milliseconds(75))
            }
            throw Failure("\(label) timed out on \(web.url?.path ?? "no page"), busy \(browser.busy), offline \(browser.unavailable)")
        }
        func page(_ path: String, _ condition: String = "true") async throws {
            try await wait(path) {
                guard web.url?.path == path && !browser.busy && !browser.unavailable else { return false }
                return try await web.evaluateJavaScript("Boolean(\(condition))") as? Bool == true
            }
        }
        func visit(_ path: String) async throws {
            try await js("location.assign('\(path)')")
            try await page(path)
        }
        func enter(_ creating: Bool, _ password: String) async throws {
            try await js("""
              document.querySelector('[name=email]').value = '\(email)';
              document.querySelector('[name=password]').value = '\(password)';
              if (\(creating)) document.querySelector('[name=password_confirmation]').value = '\(password)';
              document.querySelector('.auth-card form').requestSubmit();
              """)
        }
        print("Starting local Worth WebView")
        browser.start()
        try await page("/sign_in")
        try await visit("/sign_up")
        try await enter(true, pass)
        try await page("/", "document.querySelector('.profile')")
        try await js("document.querySelector('a[href=\"/bank_connections/new\"]').click()")
        try await wait("Browser handoff") { external == endpoint.browserURL(for: .bank) }
        print("Signed in and opened the bank link in the test handler")
        try await visit("/password/edit")
        try await page("/password/edit", "!document.querySelector('[data-passkey-password]') && document.body.innerText.includes('compass button')")
        try await js("setTimeout(() => document.querySelector('form[action=\"/sessions/revoke\"]').requestSubmit(), 0)")
        try await wait("Native confirmation") { browser.question != nil }
        browser.answer(false)
        browser.back()
        try await page("/")
        print("Signup, bank handoff, passkey guidance, confirmation and Back passed")
        try await visit("/transactions/new")
        try await js("""
          document.querySelector('[name=name]').value = 'Swift fixture';
          document.querySelector('[name=date]').value = '2026-06-01';
          document.querySelector('[name=amount]').value = '12.1234';
          document.querySelector('form[action="/transactions"]').requestSubmit();
          """)
        try await wait("Transaction saved") {
            !browser.busy && web.url?.path.hasPrefix("/transactions/") == true &&
              Int(web.url?.lastPathComponent ?? "") != nil
        }
        try await visit("/transactions")
        try await page("/transactions", "document.body.innerText.includes('Swift fixture')")
        try await js("document.querySelector('a[download]').click()")
        try await wait("CSV") { browser.exporting || browser.message != nil }
        guard let data = browser.document?.contents,
              String(decoding: data, as: UTF8.self).contains("Swift fixture,12.1234,USD"),
              !browser.unavailable else { throw Failure("CSV did not preserve transaction") }
        browser.exporting = false
        browser.document = nil
        print("Transaction and native CSV download passed")
        try await js("document.querySelector('form[action=\"/sign_out\"]').requestSubmit()")
        try await page("/sign_in")
        guard !browser.history.canGoBack else { throw Failure("Signed-out history still accessible") }
        try await enter(false, "deliberately incorrect")
        try await page("/sign_in", "document.querySelector('[role=alert]') && !document.querySelector('[name=password]').value")
        try await enter(false, pass)
        try await page("/")
        try await visit("/transactions")
        try await page("/transactions", "document.body.innerText.includes('Swift fixture')")
        let separate = WorthBrowser(endpoint: endpoint)
        separate.start()
        try await wait("Independent private store") {
            !separate.busy && separate.web.url?.path == "/sign_in"
        }
        print("Logout, 422 form recovery, login, ledger and isolated WebKit session passed")

        try await js("document.querySelector('td a[href^=\"/transactions/\"]').click()")
        try await wait("Split form") {
            guard !browser.busy else { return false }
            return try await web.evaluateJavaScript("Boolean(document.querySelector('#split-rows'))") as? Bool == true
        }
        func split(_ second: String) async throws {
            try await js("""
                const rows = document.querySelectorAll('#split-rows .split-row');
                rows[0].querySelector('input[type=text]').value = 'First';
                rows[0].querySelector('input[type=number]').value = '10.1200';
                rows[1].querySelector('input[type=text]').value = 'Second';
                rows[1].querySelector('input[type=number]').value = '\(second)';
                rows[0].closest('form').requestSubmit();
                """)
        }
        try await split("2.0035")
        try await wait("Incorrect split rejected") {
            try await web.evaluateJavaScript("Boolean(document.querySelector('[role=alert]'))") as? Bool == true
        }
        try await split("2.0034")
        try await wait("Corrected split") {
            try await web.evaluateJavaScript("document.body.innerText.includes('Splits saved')") as? Bool == true
        }
        print("Split validation, exact correction and resubmission passed")

        func upload(_ filename: String) async throws {
            #if os(iOS)
            let file = try XCTUnwrap(Bundle(for: WorthEngineTests.self).url(forResource: filename, withExtension: nil))
            #else
            let file = URL(fileURLWithPath: "tests/fixtures/" + filename)
            #endif
            let data = try Data(contentsOf: file)
            let mime = filename.hasSuffix(".xlsx")
                ? "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" : "text/csv"
            try await visit("/imports/new")
            // Exercise WebKit multipart submission, separate from iOS's Files UI.
            try await js("""
              const input = document.querySelector('input[type=file]');
              const bytes = Uint8Array.from(atob('\(data.base64EncodedString())'), c => c.charCodeAt(0));
              const transfer = new DataTransfer();
              transfer.items.add(new File([bytes], '\(filename)', {type: '\(mime)'}));
              input.files = transfer.files;
              input.form.requestSubmit();
              """)
            try await wait("Import preview") {
                try await web.evaluateJavaScript("Boolean(document.querySelector('[name=commit_import]'))") as? Bool == true
            }
            try await js("const balances = document.querySelector('#observations'); if (balances) balances.open = true")
            for width in [320, 390] {
                web.frame.size.width = CGFloat(width)
                try await wait("Readable import preview at \(width)") {
                    try await web.evaluateJavaScript("""
                      (() => {
                        if (window.innerWidth !== \(width)) return false;
                        const previews = document.querySelectorAll('.import-preview');
                        if (previews.length !== \(filename.hasSuffix(".xlsx") ? 2 : 1)) return false;
                        return [...previews].every(table => {
                          const row = table.querySelector('tbody tr');
                          const status = row?.querySelector('.preview-status');
                          const date = row?.querySelector('.preview-date');
                          return status && date && status.clientWidth > 160 && date.clientWidth > 70 &&
                            table.scrollWidth <= table.clientWidth + 1;
                        });
                      })()
                      """) as? Bool == true
                }
            }
            if filename == "mint.csv" {
                try await js("""
                  for (const [source, target] of [['Groceries', 'Food & Dining > Groceries'], ['Salary', 'Income > Salary']]) {
                    const field = document.getElementsByName('categories[' + source + ']')[0];
                    const choice = [...field.options].find(option => option.textContent.trim() === target);
                    field.value = choice.value;
                  }
                  """)
            }
            try await js("document.querySelector('[name=commit_import]').click()")
            try await wait("Receipt") {
                guard !browser.busy else { return false }
                return try await web.evaluateJavaScript("""
                  document.readyState === 'complete' && document.querySelector('h1')?.textContent === 'Import receipt'
                    && Boolean(document.querySelector('.receipt dt'))
                  """) as? Bool == true
            }
            guard try await web.evaluateJavaScript("""
              [...document.querySelectorAll('.receipt dt')].every(label =>
                Math.abs(label.getBoundingClientRect().top - label.nextElementSibling.getBoundingClientRect().top) < 5)
              """) as? Bool == true else { throw Failure("Misaligned receipt counts") }
        }
        for expected in [4, 0] {
            try await upload("tiller.xlsx")
            let receipts = try await web.evaluateJavaScript("""
              Object.fromEntries([...document.querySelectorAll('.receipt dt')].map(dt =>
                [dt.textContent.trim(), Number(dt.nextElementSibling.textContent)]))
              """) as? [String: Any]
            guard receipts?["Transactions"] as? Int == expected,
                  receipts?["Balances"] as? Int == (expected == 4 ? 3 : 0) else { throw Failure("Wrong workbook totals") }
        }
        try await upload("mint.csv")
        guard try await web.evaluateJavaScript("""
          [...document.querySelectorAll('.receipt dt')].some(dt =>
            dt.textContent.trim() === 'Transactions' && dt.nextElementSibling.textContent === '2')
          """) as? Bool == true else { throw Failure("Wrong CSV transaction count") }
        try await visit("/transactions")
        try await js("document.querySelector('a[download]').click()")
        try await wait("Mapped CSV") { browser.exporting || browser.message != nil }
        let exported = String(decoding: browser.document?.contents ?? Data(), as: UTF8.self)
        guard exported.contains("2026-11-01,Market,25.5000,USD,Food & Dining > Groceries,Checking,weekly,"),
              exported.contains("2026-11-02,Payroll,-2500.0000,USD,Income > Salary,Checking,pay,")
        else { throw Failure("CSV import lost category, account, notes or signed amount") }
        browser.exporting = false
        browser.document = nil
        print("Excel, duplicate replay, balance counts, mapped CSV import and export passed")
        let routes = ["/", "/transactions", "/transactions/new", "/transactions/duplicates",
                      "/categories", "/transaction_rules", "/budgets", "/my-assets",
                      "/recurring", "/trends", "/imports/new", "/password/edit"]
        for path in routes {
            try await visit(path)
            try await page(path, "document.querySelector('h1') && !document.querySelector('[role=alert]')")
            for width in [390, 320, 844] {
                web.frame.size.width = CGFloat(width)
                try await wait("Viewport \(width)") {
                    try await web.evaluateJavaScript("window.innerWidth === \(width)") as? Bool == true
                }
                if width == 390 {
                    try await wait("Collapse accounts on portrait rotation") {
                        try await web.evaluateJavaScript("document.querySelector('.accounts-panel')?.open === false") as? Bool == true
                    }
                    if path == "/transactions" {
                        let matched = try await web.evaluateJavaScript("""
                          (() => {
                            const row = document.querySelector('.ledger-rows tbody tr')
                            const toggle = document.querySelector('[data-select-all]')
                            toggle.click()
                            const checked = document.querySelectorAll('.select-row input:checked').length
                            toggle.click()
                            return getComputedStyle(row).display === 'grid' && checked > 1 &&
                                !document.querySelector('.select-row input:checked')
                          })()
                          """)
                        guard matched as? Bool == true else { throw Failure("Phone row or bulk selection") }
                    }
                }
                let overflow = try await web.evaluateJavaScript(
                    "document.documentElement.scrollWidth - window.innerWidth") as? Int
                if let overflow, overflow > 1 { throw Failure("Horizontal overflow of \(overflow) on \(path) at \(width)") }
                guard try await web.evaluateJavaScript("""
                  [...document.querySelectorAll('.field input[type=date]')].every(input =>
                    input.getBoundingClientRect().right <= input.parentElement.getBoundingClientRect().right + 1)
                  """) as? Bool == true else { throw Failure("Clipped date field on \(path) at \(width)") }
            }
        }
        print("12 signed-in screens passed at three WebKit widths")
    }
}
