import XCTest

final class WorthUITests: XCTestCase {
    @MainActor
    func testAccountAndLedger() throws {
        let app = XCUIApplication()
        app.launch()
        continueAfterFailure = false
        let web = app.webViews.firstMatch
        func tap(_ element: XCUIElement, timeout: TimeInterval = 12,
                 file: StaticString = #filePath, line: UInt = #line) {
            XCTAssertTrue(element.waitForExistence(timeout: timeout), file: file, line: line)
            element.tap()
        }

        // WebKit exposes offscreen elements. XCTest's automatic scroll can send
        // the tap to the old position, especially with the keyboard visible.
        func tapInPage(_ element: XCUIElement, file: StaticString = #filePath, line: UInt = #line) {
            XCTAssertTrue(element.waitForExistence(timeout: 12), file: file, line: line)
            for attempt in 0...5 {
                let viewport = web.frame
                let target = element.frame
                if viewport.contains(target) && element.isHittable {
                    element.tap()
                    return
                }
                guard attempt < 5 else { break }
                if target.midY > viewport.midY { web.swipeUp() } else { web.swipeDown() }
            }
            XCTFail("Could not bring \(element.label) into view", file: file, line: line)
        }

        func capture(_ name: String) {
            let attachment = XCTAttachment(screenshot: app.screenshot())
            attachment.name = name
            attachment.lifetime = .keepAlways
            add(attachment)
        }

        // A dedicated test build runs on localhost. Never create data on a configured host.
        XCTAssertTrue(app.buttons["Worth QA local"].waitForExistence(timeout: 10),
                      "Use bin/ios test with its isolated database")
        tap(web.links["Create an account"])
        let email = UUID().uuidString.lowercased() + "@example.test"
        let password = UUID().uuidString.lowercased()
        let emailField = web.textFields["Email"]
        tap(emailField)
        // On a new simulator the keyboard can queue input past typeText's
        // return. Keep focus here until WebKit has received the whole address.
        let typingTip = app.staticTexts.matching(NSPredicate(
            format: "label BEGINSWITH 'Speed up your typing by sliding your finger'"
        )).firstMatch
        if typingTip.exists { tap(app.buttons["Continue"].firstMatch) }
        emailField.typeText(email)
        let enteredEmail = web.textFields.matching(NSPredicate(format: "value == %@", email)).firstMatch
        XCTAssertTrue(enteredEmail.waitForExistence(timeout: 30), "Keyboard did not finish email entry")
        if typingTip.exists { tap(app.buttons["Continue"].firstMatch) }
        for index in 0...1 {
            let field = web.secureTextFields.element(boundBy: index)
            tap(field)
            field.typeText(password)
        }
        tapInPage(web.buttons["Create an account"])
        XCTAssertTrue(web.staticTexts["Overview"].waitForExistence(timeout: 15))
        capture("Overview")
        tap(app.buttons["Worth Transactions"])
        tap(web.links["Add transaction"])
        let description = web.textFields["Description"]
        tap(description)
        description.typeText("iPhone purchase")
        let amount = web.descendants(matching: .any).matching(NSPredicate(
            format: "label BEGINSWITH 'Amount' AND (elementType == %d OR elementType == %d)",
            XCUIElement.ElementType.textField.rawValue, XCUIElement.ElementType.other.rawValue
        )).firstMatch
        tap(amount)
        amount.typeText("12.34")
        XCUIDevice.shared.orientation = .landscapeLeft
        XCTAssertGreaterThan(app.frame.width, app.frame.height)
        XCUIDevice.shared.orientation = .portrait
        XCTAssertLessThan(app.frame.width, app.frame.height)
        XCTAssertEqual(amount.value as? String, "12.34")
        tapInPage(web.buttons["Save transaction"])
        XCTAssertTrue(web.staticTexts["Transaction details"].waitForExistence(timeout: 12))
        tap(app.buttons["Worth Transactions"])
        XCTAssertTrue(web.links["iPhone purchase"].waitForExistence(timeout: 12))
        XCTAssertTrue(web.staticTexts["$12.34"].waitForExistence(timeout: 10))
        tapInPage(web.links["Export matching CSV"])
        // Files can take longer than the web pages on a fresh simulator.
        tap(app.buttons["Cancel"].firstMatch, timeout: 30)
        XCTAssertTrue(web.links["iPhone purchase"].waitForExistence(timeout: 10))
        capture("Ledger after export cancellation")
        tap(app.buttons["Worth Overview"])
        XCTAssertTrue(web.staticTexts["Overview"].waitForExistence(timeout: 10))
        app.terminate()
        app.launch()
        XCTAssertTrue(app.webViews.firstMatch.buttons["Sign in"].waitForExistence(timeout: 12))
    }
}
