package app.worth.mobile

import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.webkit.WebView
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiSelector
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit

/** Opt-in, disposable Android emulator and local QA database only. */
class LocalWorthTest {
    private val runner = InstrumentationRegistry.getInstrumentation()
    private val device = UiDevice.getInstance(runner)
    private val context = runner.targetContext
    private val email = "mobile-${UUID.randomUUID()}@example.test"
    private val password = UUID.randomUUID().toString()

    private var runningLocally = false

    @get:org.junit.Rule val diagnostics = object : org.junit.rules.TestWatcher() {
        override fun failed(e: Throwable, description: org.junit.runner.Description) {
            if (runningLocally) device.takeScreenshot(java.io.File(context.cacheDir, "test-failure.png"))
        }
    }

    @Before fun launch() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("worthLocalQa") == "true")
        check(BuildConfig.DEBUG && BuildConfig.BASE_URL == "http://localhost:3001")
        check(android.os.Build.HARDWARE.startsWith("ranchu") || android.os.Build.MODEL.contains("sdk_gphone"))
        runningLocally = true
        // Use the launcher intent so returning from Home targets this same task.
        runner.startActivitySync(launcherIntent().addFlags(Intent.FLAG_ACTIVITY_CLEAR_TASK))
    }

    private fun launcherIntent() =
        checkNotNull(context.packageManager.getLaunchIntentForPackage(context.packageName))

    private fun step(message: String) {
        runner.sendStatus(0, Bundle().apply { putString("stream", "Worth: $message\n") })
    }

    private fun View.web(): WebView? {
        if (!isShown) return null
        if (this is WebView) return this
        if (this is ViewGroup) for (i in childCount - 1 downTo 0) getChildAt(i).web()?.let { return it }
        return null
    }

    private fun inspect(expression: String): String {
        val result = ArrayBlockingQueue<String>(1)
        runner.runOnMainSync {
            val activity = ActivityLifecycleMonitorRegistry.getInstance()
                .getActivitiesInStage(Stage.RESUMED).filterIsInstance<MainActivity>().singleOrNull()
            val view = activity?.window?.decorView?.web()
            val url = view?.url
            if (view == null || url == null || !url.startsWith(BuildConfig.BASE_URL + "/")) {
                result.offer("")
            } else {
                val point = IntArray(2)
                view.getLocationOnScreen(point)
                val script = "(()=>{const left=${point[0]},topY=${point[1]};return String($expression)})()"
                view.evaluateJavascript(script) { value ->
                    result.offer(if (value.startsWith('"')) JSONArray("[$value]").getString(0) else "")
                }
            }
        }
        return result.poll(2, TimeUnit.SECONDS).orEmpty()
    }

    private fun awaitState(label: String, timeout: Long = 12000, condition: () -> Boolean) {
        val deadline = SystemClock.uptimeMillis() + timeout
        while (!condition()) {
            if (SystemClock.uptimeMillis() >= deadline) {
                val page = inspect("document.querySelector('h1')?.innerText")
                val warning = inspect("document.querySelector('[role=alert]')?.innerText")
                error("Waiting for $label. Current page: $page. Alert: $warning. Foreground: ${device.currentPackageName}")
            }
            SystemClock.sleep(120)
        }
    }

    private fun heading(title: String) {
        awaitState(title) { inspect("document.querySelector('h1')?.innerText") == title }
        device.waitForIdle(750)
        step(title)
    }

    private fun see(text: String) {
        awaitState(text) { inspect("document.querySelector('main')?.innerText").contains(text) }
    }

    private fun field(name: String, value: String) {
        val selector = JSONObject.quote("[name='$name']:not([type=hidden])")
        check(inspect("""(() => {
            const input = document.querySelector($selector)
            if (!input) return false
            input.value = ${JSONObject.quote(value)}
            for (const event of ['input', 'change']) input.dispatchEvent(new Event(event, {bubbles:true}))
            return input.value === ${JSONObject.quote(value)}
        })()""") == "true") { "Cannot fill $name" }
    }

    // Use a real Android tap after centering the target. This also exercises
    // hit testing, the system document picker and Hotwire link handling.
    private fun tap(label: String, selector: String = "a,button,summary") {
        val find = """Array.from(document.querySelectorAll(${JSONObject.quote(selector)}))
            .find(e => e.getBoundingClientRect().width && !e.disabled &&
                (!${JSONObject.quote(label)} || e.innerText.trim() === ${JSONObject.quote(label)}))"""
        awaitState("visible $label $selector") {
            inspect("(() => {const e=$find;if(!e)return false;e.scrollIntoView({block:'center'});return true})()") == "true"
        }
        var point = ""
        awaitState("tap target $label") {
            val previous = point
            point = inspect("""(() => {
                const e=$find
                if (!e || document.readyState === 'loading') return ''
                const r=e.getBoundingClientRect(), x=r.left+r.width/2, y=r.top+r.height/2
                if(!e.contains(document.elementFromPoint(x, y))) return ''
                return [Math.round(left+x*devicePixelRatio),Math.round(topY+y*devicePixelRatio)].join(',')
            })()""")
            // Wait for the WebView and toolbar to finish moving on cold start.
            point.contains(',') && point == previous
        }
        val (x, y) = point.split(',').map { it.toInt() }
        check(device.click(x, y))
    }

    private fun nav(name: String, title: String = name) {
        if (inspect("document.querySelector('.mobile-navigation')?.offsetWidth > 0") == "true") {
            tap("Menu")
        }
        tap(name, "nav a")
        heading(title)
    }

    private fun signup() {
        heading("Sign in")
        tap("Create an account")
        heading("Create an account")
        field("email", email)
        field("password", password)
        field("password_confirmation", password)
        tap("Create an account", "button")
        heading("Overview")
    }

    private fun logout() {
        tap("My account")
        tap("Sign out")
        heading("Sign in")
    }

    @Test fun navigation() {
        signup()
        nav("Transactions")
        nav("Categories")
        nav("Budgets", "Monthly budgets")
        nav("Recurring", "Bills and subscriptions")
        nav("Trends")
        nav("Assets", "My assets")
        nav("Import data")
        nav("Overview")
        logout()
    }

    private fun chooseFile(filename: String) {
        tap("", "input[type=file]")
        val picker = "com.google.android.documentsui"
        check(device.wait(Until.hasObject(By.pkg(picker)), 7000)) {
            "Document picker did not open: ${device.currentPackageName}"
        }
        if (!device.wait(Until.hasObject(By.text(filename)), 1500)) {
            if (!device.hasObject(By.text("Open from"))) {
                device.findObject(By.descContains("Show roots"))?.click()
            }
            check(device.wait(Until.hasObject(By.text("Open from")), 3000))
            val downloads = UiSelector().text("Downloads")
            awaitState("Downloads folder", 6000) {
                if (device.hasObject(By.text("Open from"))) {
                    device.findObject(downloads).click()
                    device.waitForIdle(1000)
                }
                !device.hasObject(By.text("Open from"))
            }
        }
        val doc = device.findObject(UiSelector().text(filename))
        check(doc.waitForExists(4000)) { "Fixture missing from Downloads: $filename" }
        // DocumentsUI can close before UiAutomator acknowledges the tap.
        // Require the WebView to receive this exact file before proceeding.
        doc.click()
        awaitState("selected $filename") {
            inspect("document.querySelector('input[type=file]')?.files[0]?.name") == filename
        }
        step("Picker selected $filename")
        tap("Preview import")
        heading("Review import")
    }

    private fun confirmImport(transactions: Int) {
        tap("Confirm import")
        heading("Import receipt")
        val count = inspect("Array.from(document.querySelectorAll('.receipt dt')).find(e=>e.innerText.toLowerCase()==='transactions')?.nextElementSibling.innerText")
        check(count == transactions.toString()) { "Expected $transactions transactions, got $count" }
        step("Receipt: $count transactions")
    }

    @Test fun imports() {
        signup()
        nav("Import data")
        chooseFile("worth-fixture.xlsx")
        see("Market")
        confirmImport(4)
        nav("Overview")
        see("$150.00")
        nav("Import data")
        chooseFile("worth-fixture.xlsx")
        see("Already imported")
        confirmImport(0)
        tap("Upload another file")
        heading("Import data")
        chooseFile("worth-fixture.csv")
        see("Payroll")
        field("profile_name", "Checking CSV")
        tap("Update preview")
        see("Import preview updated.")
        confirmImport(2)
        tap("View transactions")
        heading("Transactions")
        see("6 transactions")
        logout()
    }

    @Test fun ledger() {
        signup()
        nav("Transactions")
        tap("Add transaction")
        heading("Add transaction")
        field("name", "Lunch")
        field("amount", "32.1234")
        field("source_account_name", "Wallet")
        tap("Save transaction")
        heading("Transaction details")
        field("splits[0][name]", "Soup")
        field("splits[0][amount]", "20")
        field("splits[1][name]", "Bread")
        field("splits[1][amount]", "12")
        tap("Save splits")
        see("Splits must add up")
        field("splits[1][amount]", "12.1234")
        tap("Save splits")
        see("Splits saved.")
        nav("Transactions")
        see("2 transactions")
        see("$12.1234")
        field("q", "Soup")
        tap("Apply filters")
        see("1 transaction")
        see("$20.00")
        nav("Overview")
        see("$32.1234")
        nav("Trends")
        see("$32.1234")
        nav("Transactions")
        tap("Soup", "tbody a")
        heading("Transaction details")
        tap("Restore original transaction")
        val confirm = UiSelector().textMatches("(?i)ok")
        check(device.findObject(confirm).waitForExists(4000))
        device.findObject(confirm).click()
        see("Original transaction restored.")
        nav("Transactions")
        see("1 transaction")
        see("Lunch")
        see("$32.1234")
        logout()
    }

    @Test fun exportHandoff() {
        signup()
        nav("Transactions")
        tap("Export matching CSV")
        check(device.wait(Until.hasObject(By.pkg("com.android.chrome")), 6000)) {
            "No browser for export: ${device.currentPackageName}"
        }
    }

    private fun option(name: String, label: String) {
        val select = JSONObject.quote("select[name='$name']")
        field(name, inspect("Array.from(document.querySelector($select).options).find(o=>o.text===${JSONObject.quote(label)}).value"))
    }

    @Test fun planning() {
        signup()
        nav("Categories")
        field("name", "Conferences")
        tap("Save category")
        see("Category saved.")
        nav("Budgets", "Monthly budgets")
        option("category_id", "Conferences")
        field("amount", "100.17")
        tap("Save budget")
        see("Recurring budget saved.")
        see("$100.17")
        nav("Recurring", "Bills and subscriptions")
        field("name", "Monthly pass")
        field("amount", "9.1256")
        tap("Save recurring item")
        see("Recurring item saved")
        see("$9.1256")
        tap("Pause")
        see("Resume")
        tap("Resume")
        see("Pause")
        nav("Assets", "My assets")
        field("name", "Scooter")
        field("value", "525.30")
        tap("Save asset")
        see("Asset valuation saved.")
        nav("Overview")
        see("$525.30")
        nav("Trends")
        see("$525.30")
        logout()
    }

    @Test fun rules() {
        signup()
        nav("Transactions")
        tap("Rules")
        heading("Transaction rules")
        field("match_text", "Smoothie")
        field("tags", "fruit")
        option("category_id", "Food & Dining")
        tap("Preview matching history")
        see("0 matches")
        tap("Save rule")
        see("Rule saved.")
        nav("Transactions")
        tap("Add transaction")
        heading("Add transaction")
        field("name", "Smoothie")
        field("amount", "8.25")
        tap("Save transaction")
        heading("Transaction details")
        see("Your saved rule")
        nav("Transactions")
        see("Food & Dining")
        tap("More filters")
        field("tag", "fruit")
        tap("Apply filters")
        awaitState("tag filter") { inspect("new URLSearchParams(location.search).get('tag')") == "fruit" }
        see("1 transaction")
        logout()
    }

    @Test fun bankHandoff() {
        signup()
        tap("Connect a bank")
        check(device.wait(Until.hasObject(By.pkg("com.android.chrome")), 8000)) {
            "No browser for bank connection: ${device.currentPackageName}"
        }
    }

    @Test fun authentication() {
        signup()
        tap("My account")
        tap("Account security")
        heading("Account security")
        if (inspect("typeof window.PublicKeyCredential?.parseCreationOptionsFromJSON") == "undefined") {
            see("Passkeys are unavailable in this view.")
            see("Open in browser")
            check(inspect("document.querySelector('[data-passkey-password]') === null") == "true")
        } else {
            tap("Enable with a passkey")
            see("Enter your current password first.")
        }
        val replacement = UUID.randomUUID().toString()
        field("current_password", password)
        field("password", replacement)
        field("password_confirmation", replacement)
        tap("Change password", "button")
        heading("Overview")
        see("Password changed")
        logout()
        field("email", email)
        field("password", password)
        tap("Sign in", "button")
        see("Email or password is incorrect")
        check(!device.hasObject(By.res(context.packageName, "retry"))) {
            "Validation error covered by the connection error view"
        }
        field("password", replacement)
        tap("Sign in", "button")
        heading("Overview")
        nav("Transactions")
        logout()
        device.pressBack()
        device.waitForIdle(1500)
        if (device.currentPackageName == context.packageName) heading("Sign in")
    }

    @Test fun rotationAndBack() {
        signup()
        nav("Transactions")
        tap("Add transaction")
        heading("Add transaction")
        device.pressBack()
        heading("Transactions")
        try {
            device.setOrientationLeft()
            awaitState("landscape") { device.displayWidth > device.displayHeight }
            device.waitForIdle(1500)
            heading("Transactions")
            check(inspect("document.documentElement.scrollWidth <= innerWidth") == "true")
        } finally {
            device.setOrientationNatural()
            device.unfreezeRotation()
        }
        awaitState("portrait") { device.displayWidth < device.displayHeight }
        heading("Transactions")
        logout()
    }

    @Test fun toolbar() {
        signup()
        nav("Transactions")
        fun menu(action: String) {
            device.findObject(UiSelector().description("More options")).click()
            device.findObject(UiSelector().text(action)).click()
        }
        menu("Refresh")
        device.waitForIdle(1300)
        heading("Transactions")
        menu("Open in browser")
        check(device.wait(Until.hasObject(By.pkg("com.android.chrome")), 8000))
    }

    @Test fun retryOffline() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("worthOffline") == "true")
        val retry = UiSelector().resourceId("${context.packageName}:id/retry")
        check(device.findObject(retry).waitForExists(12000))
        step("Offline screen visible")
        awaitState("loopback restored", 25000) {
            runCatching {
                val health = java.net.URL("${BuildConfig.BASE_URL}/up").openConnection() as java.net.HttpURLConnection
                health.connectTimeout = 1000
                health.readTimeout = 1000
                try { health.responseCode == 200 } finally { health.disconnect() }
            }.getOrDefault(false)
        }
        device.findObject(retry).click()
        heading("Sign in")
        check(!device.findObject(retry).exists())
    }

    @Test fun duplicateReview() {
        signup()
        repeat(2) {
            nav("Transactions")
            tap("Add transaction")
            heading("Add transaction")
            field("name", "Train fare")
            field("amount", "12.3456")
            field("source_account_name", "Wallet")
            tap("Save transaction")
            heading("Transaction details")
        }
        nav("Overview")
        see("$24.6912")
        nav("Transactions")
        tap("Review duplicates")
        heading("Review duplicates")
        tap("", "[data-select-all]")
        tap("Mark selected copies as duplicates")
        see("leave at least one transaction unselected")
        check(inspect("document.querySelectorAll('tbody input:checked').length") == "2")
        tap("", "tbody input[type=checkbox]")
        tap("Mark selected copies as duplicates")
        heading("Transactions")
        see("Selected transactions updated.")
        nav("Overview")
        see("$12.3456")
        logout()
    }

    @Test fun incomeAndBulkEdit() {
        signup()
        nav("Transactions")
        tap("Add transaction")
        heading("Add transaction")
        field("name", "Deposit")
        field("amount", "-171.99")
        tap("Save transaction")
        heading("Transaction details")
        field("name", "Workshop")
        field("amount", "-170.4567")
        tap("Save transaction")
        see("Transaction saved")
        nav("Overview")
        val income = "document.querySelector('.metric .income')?.innerText"
        check(inspect(income) == "$170.4567")
        nav("Transactions")
        field("q", "Workshop")
        tap("Apply filters")
        awaitState("search") { inspect("new URLSearchParams(location.search).get('q')") == "Workshop" }
        see("1 transaction")
        tap("", "[data-select-all]")
        tap("Edit selected transactions")
        option("bulk[transfer]", "Yes")
        field("bulk[tags]", "internal")
        tap("Apply to selected")
        see("Selected transactions updated.")
        check(inspect("document.querySelector('[name=q]').value") == "Workshop")
        see("transfer")
        nav("Overview")
        check(inspect(income) == "$0.00")
        logout()
    }

    @Test fun assetUpdate() {
        signup()
        nav("Assets", "My assets")
        field("name", "Camera")
        field("value", "943.10")
        tap("Save asset")
        see("$943.10")
        tap("Update valuation")
        see("Valuation history")
        field("value", "825.05")
        tap("Save asset")
        see("$825.05")
        nav("Overview")
        check(inspect("document.querySelector('.metric strong')?.innerText") == "$825.05")
        nav("Assets", "My assets")
        field("q", "Missing")
        tap("Search")
        awaitState("no matching assets") { inspect("document.querySelectorAll('.metric').length") == "0" }
        field("q", "Camera")
        tap("Search")
        see("$825.05")
        logout()
    }

    @Test fun resume() {
        signup()
        nav("Categories")
        field("name", "Travel allowance")
        tap("Save category")
        see("Category saved.")
        device.pressHome()
        check(device.wait(Until.gone(By.pkg(context.packageName)), 5000))
        context.startActivity(launcherIntent())
        heading("Categories")
        see("Travel allowance")
        logout()
    }
}
