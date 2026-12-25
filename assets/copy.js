// chestcraft copy buttons: <button data-js="copy" data-copy="<id of an input or textarea>">,
// rendered hidden (they need script) and shown here; `cc.copyButtons(root)` shows the ones in
// markup a script inserts (forms.js puts "shown once" boxes into dialogs), and
// `data-t-copied` on a button is shown for two seconds as its label once it worked (icon
// buttons: a check mark, the text as label and tooltip).
// `cc.copyText(text, field)` copies for scripts (the share dialog). The clipboard needs a
// secure context (HTTPS or localhost); elsewhere, or without clipboard access, the field is
// selected so it can be copied by hand. Without JS the fields stay selectable as they are.
(() => {
  'use strict';
  // Resolves to 'copied', or 'select' when the field had to be selected instead.
  async function copyText(text, field) {
    try {
      await navigator.clipboard.writeText(text);
      return 'copied';
    } catch (e) {
      if (field) {
        field.hidden = false;
        field.focus();
        field.select();
      }
      return 'select';
    }
  }
  function copyButtons(root) {
    for (const btn of root.querySelectorAll('[data-js="copy"][data-copy]')) btn.hidden = false;
  }
  function confirmCopied(btn) {
    const text = btn.dataset.tCopied;
    if (!text || btn.ccCopied) return;
    btn.ccCopied = true;
    const label = btn.querySelector('.btn__label');
    const icon = btn.querySelector('.icon');
    const before = label ? label.textContent : btn.getAttribute('aria-label');
    const say = (t) => {
      if (label) { label.textContent = t; return; }
      btn.setAttribute('aria-label', t);
      btn.title = t;
    };
    const check = window.cc.icon('check');
    if (icon) icon.replaceWith(check);
    say(text);
    setTimeout(() => {
      if (icon) check.replaceWith(icon);
      say(before);
      delete btn.dataset.state;
      btn.ccCopied = false;
    }, 2000);
  }
  document.addEventListener('click', async (e) => {
    const btn = e.target.closest && e.target.closest('[data-js="copy"][data-copy]');
    if (!btn) return;
    const field = document.getElementById(btn.dataset.copy);
    if (!field) return;
    btn.dataset.state = await copyText(field.value, field);
    if (btn.dataset.state === 'copied') confirmCopied(btn);
  });
  copyButtons(document);
  window.cc = Object.assign(window.cc || {}, { copyText, copyButtons });
})();
