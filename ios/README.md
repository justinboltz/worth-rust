# Worth for iPhone and iPad

Open [Worth.xcodeproj](Worth.xcodeproj) in Xcode. The shared **Worth** scheme
targets iOS 17 and later. The app is SwiftUI around the same Rust web application
used by the Android client. It uses Apple's WebKit and Files interfaces and has no
third-party iOS dependencies. It requires the server to be online.

## Local development

Install [Xcode](https://apps.apple.com/us/app/xcode/id497799835) and launch it once.
Select iOS in [Xcode Settings → Components](https://developer.apple.com/documentation/xcode/downloading-and-installing-additional-xcode-components).
The command-line tools alone lack the iOS SDK and Simulator. A local simulator
build does not require a distribution signing identity.

From the repository root, run `bin/ios devices` to list devices and `bin/ios build`
to compile the debug app. For interactive use start the Rust server on loopback
with `WORTH_ORIGIN=http://localhost:3001`, then choose an iPhone simulator and
Run in Xcode. The default simulator debug build is **Worth Dev**. It connects to
the Mac's localhost on port 3001. Override the target's `WORTH_LOCAL_PORT` for
a test server on another port. Keep the server origin and app port identical.

## Tests

Use Ruby 3, the project Rust toolchain and PostgreSQL server and client programs
on PATH. Run these commands from the repository root.

| Command | Coverage |
| --- | --- |
| `bin/ios check` | Validate property lists, parse the simulator source, type-check the shared app against macOS and run the endpoint, export and history tests. The iOS parse may warn about a macOS sysroot when only command-line tools are installed. |
| `bin/ios webkit` | Run the checks and the [WebKit suite](Tests/WebKitChecks.swift) on macOS with a fresh disposable ledger. This exercises real WebKit navigation, dialogs, downloads and form submissions without opening the iOS Simulator. |
| `bin/ios test` | Create a new temporary iPhone simulator, build the app under a QA identifier, run the same WebKit suite on iOS and run [native UI tests](WorthUITests/WorthUITests.swift). The UI test targets an English-language simulator. |
| `bin/ios test-ipad` | Run the same WebKit and native UI tests on a temporary iPad simulator. |

The integration commands start their own private Unix-socket PostgreSQL
cluster and loopback server, using a new random encryption key and synthetic
accounts. They run independently of the normal development server. On exit,
the runner stops the server and cluster and deletes only the simulator it created.
Build products and Xcode results are under ignored `tmp/ios-build`. Test users
and screenshots can appear in the local test report. Use synthetic data only.

The WebKit suite checks login and error recovery, session boundaries, native
browser routing, CSV contents, split precision and correction, Excel and CSV
multipart uploads, repeat import, preview layout, mapped CSV categories and
signed amounts in the export, bulk selection and twelve signed-in screens
at 320, 390 and 844 points. It supplies files to the HTML form programmatically.
The simulator UI suite covers account creation, native toolbar navigation,
rotation during amount entry, the saved amount in the ledger, opening and
cancelling the export picker and cold launch. It attaches screenshots of the
synthetic overview and ledger to the Xcode test result.

### Interactive checks before release

Use a separate test device and synthetic ledger. Run these checks outside
the automated suite so you can interact with system prompts.

1. In Worth, choose Import data and use Files to select `tests/fixtures/tiller.xlsx`.
   Check four transactions and three daily balances. Repeat the upload and
   check that no transactions or balances are added.
2. Pick `mint.csv` and map Groceries and Salary to Worth categories. Confirm
   the two categories in the ledger. Export all six rows, save locally and
   reopen the file in Quick Look. Filter from November 1, 2026 and repeat
   under another filename. Expect only Market (25.5000) and Payroll (-2500.0000).
3. With the ledger visible, open the app switcher. Check that the Worth card
   conceals the ledger. Browser previews are controlled by the browser.
4. On a fresh Face ID simulator, use Device Hub’s Face ID controls to simulate
   enrollment. Use the compass to open Worth in Safari. Confirm enrollment
   rejects an incorrect password, then register a passkey with the correct
   password and a simulated match. Sign out and back in. Simulate a mismatch,
   cancel, verify the challenge stays visible and retry with a match. Verify
   the native app has no access through the browser session. Repeat with a
   physical device and the intended HTTPS host before release.

## Hosting and security

- Release builds open `https://worth-justinboltz.onrender.com`. Override the app
  target's `WORTH_HOST` to use your own domain without a scheme, path or port.
  Physical devices and release builds require HTTPS on port 443.
  A missing or invalid host shows a setup message. The release display name is
  **Worth**. Choose the signing team and a registered bundle ID before distribution.
- The web session lives in a nonpersistent WebKit store. Relaunching after process
  termination requires signing in again. Back and Retry request a fresh server
  page without resubmitting a previous transaction. An interrupted save may
  already have committed, so check the ledger before repeating it.
- Browser handoff uses a fixed Worth URL. Cookies, passwords and session tokens
  stay out of the URL. Use the compass button to sign in separately in the
  default browser for passkeys. With passkey enforcement, continue in that
  browser. This build does not include an associated-domain entitlement,
  a native biometric unlock or any MFA bypass. Bank linking also uses the browser.
- On iOS, Worth clears known WebKit picker copies in its private temporary
  directory on launch and when a new page commits. This is best effort and
  depends on WebKit's temporary folder naming. Original files stay in Files.
- CSV exports come from the signed-in WebKit session. The app validates the
  origin, route, status and MIME type, stages a randomly named temporary file,
  and removes it after reading the download. The user chooses where to keep
  the export. A file saved outside Worth remains private financial data.
- Verify the actual hostname, TLS, signing, physical device authentication, file
  handling and bank linking separately. Keep API keys and database settings on
  the server.
