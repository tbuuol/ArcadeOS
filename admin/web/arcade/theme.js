// Theme der Arcade-Seite (Atlantis / OASIS, wie im Monitor): ?theme=oasis|atlantis oder gemerkt; Glitch-Titel;
// Testschalter ?x=noblur,noscan,noclip. Eigene Datei, weil die CSP der Seite keine Inline-Skripte erlaubt.
(() => {
  const root = document.documentElement;
  const q = new URLSearchParams(location.search);
  let theme = 'atlantis';
  try { theme = localStorage.getItem('scifi-theme') || theme; } catch (e) { /* gesperrter Speicher: Standard */ }
  const want = q.get('theme');
  if (want === 'oasis' || want === 'atlantis') theme = want;
  const x = (q.get('x') || '').split(',').filter((f) => /^no(blur|scan|clip)$/.test(f));
  for (const f of x) root.classList.add('x-' + f);
  function set(t) {
    theme = t;
    root.dataset.theme = t;
    try { localStorage.setItem('scifi-theme', t); } catch (e) { /* egal */ }
    document.querySelectorAll('.switch button').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.t === t)));
  }
  set(theme);
  const ready = () => {
    const h = document.getElementById('title');
    if (h) h.dataset.text = h.textContent;
    document.querySelectorAll('.switch button').forEach((b) => { b.onclick = () => set(b.dataset.t); });
    set(theme);
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', ready); else ready();
})();
