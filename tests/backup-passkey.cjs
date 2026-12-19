// Opt-in regression for a disposable local server. Uses Chromium's virtual
// authenticators. No device secrets or authenticator key material are exported.
const { chromium } = require('playwright');
const { randomUUID } = require('node:crypto');
const assert = require('node:assert/strict');
const origin = process.env.WORTH_QA_ORIGIN;
assert.match(origin || '', /^http:\/\/localhost:\d+$/);

async function main() {
  const browser = await chromium.launch({ channel: 'chrome', headless: true });
  const ctx = await browser.newContext({baseURL: origin, reducedMotion: 'reduce'});
  await ctx.route('**/*', route => new URL(route.request().url()).origin === origin
    ? route.continue() : route.abort());
  const page = await ctx.newPage();
  page.setDefaultTimeout(9000);
  const cdp = await ctx.newCDPSession(page);
  await cdp.send('WebAuthn.enable');
  async function attach() {
    const options = {protocol: 'ctap2', transport: 'usb', hasResidentKey: true,
      hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true};
    return (await cdp.send('WebAuthn.addVirtualAuthenticator', {options})).authenticatorId;
  }
  const email = randomUUID() + '@example.test';
  const pass = randomUUID();
  const click = name => page.getByRole('button',{name,exact:true}).click();
  const heading = name => page.getByRole('heading',{name,exact:true}).first().waitFor();
  async function enter(create=false) {
    await page.goto(create ? '/sign_up' : '/sign_in');
    await page.locator('[name=email]').fill(email);
    await page.locator('[name=password]').fill(pass);
    if (create) await page.locator('[name=password_confirmation]').fill(pass);
    await click(create ? 'Create an account' : 'Sign in');
    if (!create) {
      await heading('Verify your sign-in');
      const denied = await ctx.request.get(origin + '/transactions', {maxRedirects:0});
      assert.equal(denied.status(),303);
      assert.equal(denied.headers().location, '/sign_in');
      // iOS Safari keeps :hover after the passkey dialog closes. The retry
      // button must keep its primary surface behind the white label.
      const retry = page.getByRole('button', {name:'Use a passkey', exact:true});
      const background = () => retry.evaluate(el => getComputedStyle(el).backgroundColor);
      await page.mouse.move(0,0);
      const primary = await background();
      await retry.hover();
      assert.equal(await background(), primary, 'Passkey hover lost its primary background');
      await click('Use a passkey');
    }
    await heading('Overview');
  }
  async function add(label, first) {
    await page.locator('[data-passkey-label]').fill(label);
    await page.locator('[data-passkey-password]').fill(pass);
    await click(first ? 'Enable with a passkey' : 'Add another passkey');
    await page.locator('.key-entry strong',{hasText:label}).waitFor();
    assert.equal(await page.locator('[data-passkey=remove]').count(),0);
  }
  try {
    await enter(true);
    await page.goto('/password/edit');
    const phone=await attach();
    await add('Primary phone',true);
    // Leave only the independent backup device available for the next ceremony.
    await cdp.send('WebAuthn.removeVirtualAuthenticator',{authenticatorId:phone});
    await attach();
    await add('Backup key',false);
    console.log('Two keys enrolled. Enrollment alone cannot remove either key.');
    await page.getByText('My account',{exact:true}).filter({visible:true}).first().click();
    await click('Sign out');
    await heading('Sign in');
    await enter();
    await page.goto('/password/edit');
    await page.getByText('Used to sign in',{exact:true}).waitFor();
    assert.equal(await page.locator('[data-passkey=remove]').count(),1);
    await page.locator('[data-passkey-password]').fill(pass);
    page.once('dialog', d=>d.accept());
    await click('Remove Primary phone');
    await heading('Sign in');
    await enter();
    await page.goto('/password/edit');
    await page.getByText('Passkey removed',{exact:true}).waitFor();
    assert.equal(await page.locator('.key-entry').count(),1);
    await page.locator('.key-entry strong',{hasText:'Backup key'}).waitFor();
    assert.equal(await page.locator('[data-passkey=remove]').count(),0);
    console.log('Backup sign-in, password-only denial, lost key removal, forced logout and repeat sign-in passed.');
  } finally {
    await browser.close();
  }
}
main().catch(error=>{ console.error(error);process.exitCode=1; });
