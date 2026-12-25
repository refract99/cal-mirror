// Dialogs, row selection and the copy button. Everything else is plain links, forms and htmx.
document.addEventListener('htmx:afterSwap', (e) => {
  if (e.target.id === 'dialog' && e.target.innerHTML.trim() && !e.target.open) e.target.showModal();
});
document.addEventListener('click', async (e) => {
  const d = document.getElementById('dialog');
  if (e.target.closest('[data-close]') || e.target === d) return d.close();
  const c = e.target.closest('[data-copy]');
  if (c) {
    const from = document.getElementById(c.dataset.copy);
    try {
      await navigator.clipboard.writeText(from.textContent.trim());
      c.textContent = 'Copied';
    } catch {
      getSelection().selectAllChildren(from);
      c.textContent = 'Selected, press Ctrl+C';
    }
    return;
  }
  const row = e.target.closest('tr[data-href]');
  if (row && !e.target.closest('a,button')) location.href = row.dataset.href;
});
document.addEventListener('submit', (e) => {
  for (const b of e.target.querySelectorAll('button[type=submit]')) setTimeout(() => { b.disabled = true; }, 0);
});
addEventListener('pageshow', (e) => { if (e.persisted) location.reload(); });
