// Local disposable server only. See docs/security.md for the fixture blocklist.
const assert = require('node:assert/strict');
const {randomUUID} = require('node:crypto');
const {readFileSync} = require('node:fs');
const {join} = require('node:path');
const {chromium} = require('playwright');

const origin = process.env.WORTH_QA_ORIGIN;
assert.match(origin || '', /^http:\/\/localhost:\d+$/);
const fixture = name => join(__dirname, 'fixtures', name);

async function main() {
  const browser = await chromium.launch({channel:'chrome', headless:true});
  try {
    const ctx = await browser.newContext({baseURL:origin});
    await ctx.route('**/*', route => new URL(route.request().url()).origin === origin
      ? route.continue() : route.abort());
    const page = await ctx.newPage();
    page.setDefaultTimeout(9000);
    const email = randomUUID() + '@example.test';
    async function submit(path, password, confirmation) {
      await page.goto(path);
      await page.locator('[name=email]').fill(email);
      await page.locator('[name=password]').fill(password);
      if (confirmation) await page.locator('[name=password_confirmation]').fill(confirmation);
      await page.getByRole('button',{name:confirmation ? 'Create an account' : 'Sign in',exact:true}).click();
    }

    const blocked = readFileSync(fixture('blocked-example.txt'),'utf8').trim().toUpperCase();
    await submit('/sign_up',blocked,blocked);
    await page.getByText('Choose a less common password').first().waitFor();
    assert(!(await page.content()).includes(blocked));
    const pass = 'café ' + randomUUID();
    const overview = page.getByRole('heading',{name:'Overview',exact:true}).first();
    await submit('/sign_up',pass.normalize('NFD'),pass);
    await overview.waitFor();
    await ctx.clearCookies();
    await submit('/sign_in',pass);
    await overview.waitFor();
    console.log('Password screening, redaction and Unicode sign-in passed.');

    for (const repeat of [false,true]) {
      await page.goto('/imports/new');
      await page.locator('[type=file]').setInputFiles(fixture('tiller.xlsx'));
      await page.locator('form[action="/imports"] button').first().click();
      await page.locator('button[name=commit_import]').click();
      await page.getByRole('heading',{name:'Import completed'}).waitFor();
      const results = await page.locator('.receipt').evaluate(el =>
        Object.fromEntries([...el.querySelectorAll('dt')].map(dt =>
          [dt.textContent.trim(), Number(dt.nextElementSibling.textContent)])));
      assert.equal(results.Transactions, repeat ? 0 : 4);
      assert.equal(results.Balances, repeat ? 0 : 3);
      assert.equal(results['Already Imported'], repeat ? 4 : 0);
      assert.equal(results['Existing Daily Balances Preserved'], repeat ? 3 : 0);
    }
    await page.goto('/transactions');
    const [download] = await Promise.all([
      page.waitForEvent('download'),
      page.getByRole('link',{name:'Export matching CSV'}).click()
    ]);
    assert.equal(download.suggestedFilename(),'worth-transactions.csv');
    const content = readFileSync(await download.path(),'utf8');
    await download.delete();
    assert.match(content,/^Date,Description,Amount,Currency,/);
    assert.match(content,/,Market,25\.50*,USD,/);
    assert.equal(content.trim().split(/\r?\n/).length,5);
    console.log('Excel import, duplicate prevention, balance preservation and Chrome CSV download passed.');
  } finally {
    await browser.close();
  }
}
main().catch(error => { console.error(error.message); process.exitCode=1; });
