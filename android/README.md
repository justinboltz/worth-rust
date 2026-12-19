# Worth for Android

This is the same Hotwire Native shell used by the Rails app, pointed at Rust on
`http://localhost:3001`. The app remains named **Worth Dev** for local debug builds
and **Worth** for release builds. Debug package ID `app.worth.mobile.rustdebug`
lets it coexist with the Rails debug app (`app.worth.mobile.debug`).

Start the server with `bin/dev`. With JDK 17 and Android SDK platform 36/build tools
36.0.0/platform-tools installed, set `ANDROID_HOME` to your SDK and run the following.

```sh
bin/android build
bin/android check
bin/android devices
bin/android install
```

`install` forwards the device's port 3001 to your Mac and installs the debug APK.
Pass a device serial if more than one device is connected. The APK is written to
`tmp/android-builds/Worth-debug.apk`. Run `bin/android connect` to restore forwarding.

The shell uses the Rust app's accounts and data. Sign in with the same credentials
as the Rust web app. Browser sessions and native sessions are separate. Bank linking
and CSV downloads open in a browser tab. Files can be uploaded through Android's
file picker. Read-only bank requests, authentication and encryption remain on the
server. Credentials are never bundled into the APK.

For a hosted build run `bin/android build -PworthBaseUrl=https://your-worth-host.example`.
Release variants require HTTPS. Release signing and Play Store publication are
separate work. Native Plaid/OAuth handling, push, biometrics and offline operation
remain outside this prototype.

## Emulator tests

[LocalWorthTest](app/src/androidTest/java/app/worth/mobile/LocalWorthTest.kt) exercises
the localhost debug app on an English-language Google APIs virtual device with
Files and Chrome. It fills the app's WebView forms and uses Android taps, system
navigation and the document picker. The tests create fictional users, transactions
and imports. Use a disposable local Worth database and a fresh, disposable
emulator. Keep bank credentials unset. Never forward to a hosted service.

The tests require a debug URL of `http://localhost:3001`. The Mac's test server
may listen on a different loopback port. Set `WORTH_ORIGIN=http://localhost:3001`
on that server to exercise account security. With the project-local SDK and an
existing `Worth_API_36` device, run from the repository root in one terminal.

```sh
export ANDROID_HOME="$PWD/tmp/android-sdk"
export ANDROID_USER_HOME="$PWD/tmp/android-user"
"$ANDROID_HOME/emulator/emulator" -avd Worth_API_36 -read-only -no-snapshot -no-audio
```

Use the serial printed by `bin/android devices` for this new emulator. In a
second terminal, set `ANDROID_SERIAL` and `WORTH_QA_PORT` to that serial and
the disposable server's port. Build and install the two debug APKs.

```sh
export ANDROID_HOME="$PWD/tmp/android-sdk"
adb="$ANDROID_HOME/platform-tools/adb"
bin/android build :app:assembleDebugAndroidTest
"$adb" -s "${ANDROID_SERIAL:?}" reverse tcp:3001 "tcp:${WORTH_QA_PORT:?}"
"$adb" -s "$ANDROID_SERIAL" install -t -r tmp/android-builds/Worth-debug.apk
"$adb" -s "$ANDROID_SERIAL" install -t -r android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
"$adb" -s "$ANDROID_SERIAL" push tests/fixtures/tiller.xlsx /sdcard/Download/worth-fixture.xlsx
"$adb" -s "$ANDROID_SERIAL" push tests/fixtures/mint.csv /sdcard/Download/worth-fixture.csv
```

Run one scenario at a time, starting signed out. Here is the import test.

```sh
"$adb" -s "$ANDROID_SERIAL" shell am instrument -w -e worthLocalQa true \
  -e class app.worth.mobile.LocalWorthTest#imports \
  app.worth.mobile.rustdebug.test/androidx.test.runner.AndroidJUnitRunner
```

Replace `imports` with `navigation`, `ledger`, `incomeAndBulkEdit`,
`duplicateReview`, `planning`, `assetUpdate`, `rules`, `authentication`,
`rotationAndBack`, `resume`, `toolbar`, `bankHandoff` or
`exportHandoff`. The last three switch to Chrome and leave the app signed in.
Use a fresh emulator session or sign out before the next scenario. Require
`OK (1 test)` in each instrumentation result. The shell exit code alone does
not confirm a test passed.

For `retryOffline`, remove just the test emulator's port forward before launch
and add `-e worthOffline true`. Restore the forward from a second terminal when
the offline screen appears. The test taps **Try again** once the server responds.

The handoff checks stop at Chrome. Chrome has its own sign-in session. A
WebView without the required passkey APIs directs the user to **Open in browser**.
Real bank authorization, real credentials and physical biometrics are outside
this suite.
