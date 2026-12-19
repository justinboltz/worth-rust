// The authenticator performs local verification. Only the public WebAuthn response leaves it.
function supportsPasskeys() {
  // This iOS build has no associated sign-in domain. A WebKit API alone
  // cannot establish that the host is authorized for this app.
  if (navigator.userAgent.includes('Worth iOS')) return false;
  return typeof window.PublicKeyCredential?.parseCreationOptionsFromJSON === 'function' &&
    typeof window.PublicKeyCredential?.parseRequestOptionsFromJSON === 'function' &&
    typeof window.PublicKeyCredential?.prototype?.toJSON === 'function' &&
    typeof navigator.credentials?.create === 'function' &&
    typeof navigator.credentials?.get === 'function';
}

function showPasskeyAvailability() {
  const panel = document.querySelector('[data-passkey-panel]');
  if (!panel?.querySelector('[data-passkey]') || supportsPasskeys()) return;
  // Do not prompt for a password when this view cannot start a ceremony.
  panel.querySelector('[data-passkey-label]')?.closest('label')?.remove();
  panel.querySelector('[data-passkey-password]')?.closest('label')?.remove();
  panel.querySelectorAll('[data-passkey]').forEach(button => button.remove());
  if (navigator.userAgent.includes('Worth iOS')) {
    panel.querySelector('[role=status]').textContent =
      'Use the compass button in the bottom bar to open Worth in your browser. Sign in there to use passkeys. The app and browser have separate sessions.';
    return;
  }
  panel.querySelector('[role=status]').textContent =
    'Passkeys are unavailable in this view. ' +
    (navigator.userAgent.includes('Worth Android')
      ? 'Choose Open in browser from the Android toolbar menu and sign in there with a passkey-capable browser.'
      : 'Open Worth in a browser with passkey support and sign in again.');
}
document.addEventListener('DOMContentLoaded', showPasskeyAvailability);
document.addEventListener('turbo:render', showPasskeyAvailability);
document.addEventListener('turbo:load', showPasskeyAvailability);

document.addEventListener('click', async event => {
  const button = event.target.closest('[data-passkey]');
  if (!button) return;
  if (!supportsPasskeys()) return showPasskeyAvailability();
  const panel = button.closest('[data-passkey-panel]');
  const status = panel.querySelector('[role=status]');
  const input = panel.querySelector('[data-passkey-password]');
  const action = button.dataset.passkey;
  if (input && !input.value) {
    status.textContent = 'Enter your current password first.';
    input.focus();
    return;
  }
  if (action === 'remove' && !window.confirm('Remove this passkey and sign out everywhere? Make sure you can use another passkey.')) return;
  const post = async (path, body) => {
    const response = await fetch('/api/passkeys/' + path, {
      method: 'POST', mode: 'same-origin', redirect: 'error', credentials: 'same-origin',
      headers: {'Content-Type': 'application/json', 'X-CSRF-Token': document.querySelector('meta[name="csrf-token"]').content},
      body: JSON.stringify(body)
    });
    const result = await response.json().catch(() => ({}));
    if (!response.ok) {
      status.textContent = result.error || (response.status === 429 ? 'Too many attempts. Try again in 10 minutes.' : 'Reload Worth and sign in again.');
      return null;
    }
    return result;
  };
  const buttons = panel.querySelectorAll('button');
  buttons.forEach(b => { b.disabled = true; });
  status.textContent = 'Verifying…';
  try {
    const values = input ? {current_password: input.value} : {};
    if (input) input.value = '';
    if (action === 'remove') {
      const result = await post('remove', {...values, id: button.dataset.id});
      if (result) window.location.replace('/sign_in');
      return;
    }
    const options = await post(action + '/start', values);
    if (!options) return;
    const credential = action === 'register'
      ? await navigator.credentials.create({publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(options.publicKey)})
      : await navigator.credentials.get({publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(options.publicKey)});
    const proof = {credential: credential.toJSON()};
    if (action === 'register') proof.label = panel.querySelector('[data-passkey-label]').value.trim();
    const result = await post(action + '/finish', proof);
    if (result) window.location.replace(action === 'register' ? '/password/edit' : '/');
  } catch {
    status.textContent = 'Could not complete verification. Try your passkey again or restart sign-in.';
  } finally {
    buttons.forEach(b => { b.disabled = false; });
  }
});
