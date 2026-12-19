import XCTest

final class WorthUITests: XCTestCase {
    @MainActor
    func testAccountAndLedger() throws {
        let app = XCUIApplication()
        app.launch()
        continueAfterFailure = false
        let web = app.webViews.firstMatch
        func tap(_ element: XCUIElement, file: StaticString = #filePath, line: UInt = #line) {
            XCTAssertTrue(element.waitForExistence(timeout: 12), file: file, line: line)
            element.tap()
        }

        // A dedicated test build runs on localhost. Never create data on a configured host.
        XCTAssertTrue(app.buttons["Worth QA local"].waitForExistence(timeout: 10),
                      "Use bin/ios test with its isolated database")
        tap(web.links["Create an account"])
        let email = UUID().uuidString.lowercased() + "@example.test"
        let password = UUID().uuidString.lowercased()
        tap(web.textFields.firstMatch)
        web.textFields.firstMatch.typeText(email)
        for index in 0...1 {
            let field = web.secureTextFields.element(boundBy: index)
            tap(field)
            field.typeText(password)
        }
        tap(web.buttons["Create an account"])
        XCTAssertTrue(web.staticTexts["Overview"].waitForExistence(timeout: 15))
        tap(app.buttons["Worth Transactions"])
        tap(web.links["Add transaction"])
        tap(web.textFields.firstMatch)
        web.textFields.firstMatch.typeText("iPhone purchase")
        let amount = web.descendants(matching: .any).matching(NSPredicate(
            format: "label BEGINSWITH 'Amount' AND (elementType == %d OR elementType == %d)",
            XCUIElement.ElementType.textField.rawValue, XCUIElement.ElementType.other.rawValue
        )).firstMatch
        tap(amount)
        amount.typeText("12.34")
        tap(web.buttons["Save transaction"])
        XCTAssertTrue(web.links["← Transactions"].waitForExistence(timeout: 12))
        tap(app.buttons["Worth Transactions"])
        XCTAssertTrue(web.links["iPhone purchase"].waitForExistence(timeout: 12))
        tap(web.links["Export matching CSV"])
        tap(app.buttons["Cancel"].firstMatch)
        XCTAssertTrue(web.links["iPhone purchase"].waitForExistence(timeout: 10))
        tap(app.buttons["Worth Overview"])
        XCTAssertTrue(web.staticTexts["Overview"].waitForExistence(timeout: 10))
        app.terminate()
        app.launch()
        XCTAssertTrue(app.webViews.firstMatch.buttons["Sign in"].waitForExistence(timeout: 12))
    }
}
