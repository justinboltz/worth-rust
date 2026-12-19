// Progressive enhancement. Core forms and navigation work without JavaScript.
document.addEventListener('submit', (event) => {
  const form = event.target;
  if (form.dataset.confirm && !window.confirm(form.dataset.confirm)) event.preventDefault();
});
function syncTransactionSelection(toggle) {
  const rows = toggle.form.querySelectorAll('input[name="ids[]"]');
  const count = Array.from(rows).filter(row => row.checked).length;
  toggle.disabled = rows.length === 0;
  toggle.checked = count > 0 && count === rows.length;
  toggle.indeterminate = count > 0 && count < rows.length;
}

function restoreTransactionSelection() {
  document.querySelectorAll('[data-select-all]').forEach(syncTransactionSelection);
}
window.addEventListener('pageshow', restoreTransactionSelection);
document.addEventListener('turbo:render', restoreTransactionSelection);
document.addEventListener('change', ({target}) => {
  if (target.matches('[data-select-all]')) {
    target.form.querySelectorAll('input[name="ids[]"]').forEach(row => { row.checked = target.checked; });
  } else if (target.matches('input[name="ids[]"]')) {
    const toggle = target.form.querySelector('[data-select-all]');
    if (toggle) syncTransactionSelection(toggle);
  }
});
document.addEventListener('click', async (event) => {
  const remove = event.target.closest('[data-remove-split]');
  if (remove) { remove.closest('.split-row').remove(); return; }
  if (event.target.closest('[data-add-split]')) {
    const container = document.querySelector('#split-rows');
    const line = document.querySelector('#split-line').content.cloneNode(true);
    const index = Number(container.dataset.nextIndex || 0);
    container.dataset.nextIndex = String(index + 1);
    line.querySelectorAll('[name]').forEach(input => {
      input.name = input.name.replace('splits[new]', `splits[new-${index}]`);
    });
    container.appendChild(line); return;
  }
  const preview = event.target.closest('[data-preview-rule]');
  if (preview) {
    const form = preview.closest('form');
    const out = form.querySelector('[data-rule-preview]');
    const data = new FormData(form); data.set('preview', '1');
    preview.disabled = true; out.textContent = 'Checking matching history…';
    try {
      const response = await fetch(form.action, { method: 'POST', body: new URLSearchParams(data), headers: { Accept: 'application/json' } });
      if (!response.ok) throw new Error('Review the rule conditions and try again.');
      const result = await response.json(); out.replaceChildren();
      const heading = document.createElement('p');
      const count = result.protected_categories;
      const matches = result.matches === 1 ? '1 match' : result.matches + ' matches';
      const choices = count === 1 ? '1 manual category choice' : count + ' manual category choices';
      heading.textContent = matches + '. ' + choices + ' will be preserved.';
      out.appendChild(heading);
      const list = document.createElement('ul'); result.transactions.forEach(t => { const li = document.createElement('li'); li.textContent = `${t.date} · ${t.name} · ${t.amount} ${t.iso_currency_code}`; list.appendChild(li); }); out.appendChild(list);
    } catch (error) { out.textContent = error.message; } finally { preview.disabled = false; }
    return;
  }
  const connect = event.target.closest('[data-connect-bank]');
  if (connect) {
    const status = document.querySelector('[data-bank-status]'); connect.disabled = true; status.textContent = 'Opening secure bank connection…';
    const request = async (path, body) => {
      const response = await fetch(path, { method:'POST', headers:{'Content-Type':'application/json','X-CSRF-Token':document.querySelector('meta[name="csrf-token"]').content}, body: JSON.stringify(body) });
      const data = await response.json(); if (!response.ok) throw new Error(data.error || 'Bank connection failed.'); return data;
    };
    try {
      if (!window.Plaid) await new Promise((resolve,reject) => { const script = document.createElement('script'); script.src='https://cdn.plaid.com/link/v2/stable/link-initialize.js'; script.onload=resolve; script.onerror=()=>reject(new Error('Could not load Plaid.')); document.head.appendChild(script); });
      const {link_token} = await request('/api/v1/plaid/link_token',{});
      const handler = window.Plaid.create({token:link_token,onSuccess:async(public_token)=>{try {status.textContent='Saving your bank connection…';await request('/api/v1/plaid/exchange_public_token',{public_token});window.location.assign('/');}catch(error){status.textContent=error.message;connect.disabled=false;}},onExit:(error)=>{status.textContent=error?.display_message||'Bank connection closed.';connect.disabled=false;handler.destroy();}});handler.open();
    } catch(error) { status.textContent=error.message; connect.disabled=false; }
  }
});
const compactAccounts = matchMedia('(max-width:700px)');
function responsiveAccounts() {
  const panel = document.querySelector('.accounts-panel');
  if (panel && compactAccounts.matches) panel.open = false;
}
compactAccounts.addEventListener('change', responsiveAccounts);
document.addEventListener('DOMContentLoaded',responsiveAccounts);
document.addEventListener('turbo:load',responsiveAccounts);

function showLocalTimes() {
  const times = document.querySelectorAll('[data-local-time]');
  if (times.length) {
    const clock = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
    for (const time of times) {
      const instant = new Date(time.dateTime);
      if (Number.isFinite(instant.valueOf())) {
        time.title = instant.toUTCString();
        time.textContent = clock.format(instant);
      }
    }
  }
}
document.addEventListener('DOMContentLoaded', showLocalTimes);
document.addEventListener('turbo:render', showLocalTimes);
document.addEventListener('turbo:load', showLocalTimes);
