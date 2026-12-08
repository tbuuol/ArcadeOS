// Service Worker der Arcade: nur Benachrichtigungen fuer Atomic Swaps (swap.js, admin/src/swaps.rs).
// Ein Push zeigt eine Meldung (ohne Betraege, Adressen oder Namen) und quittiert der Box die Zustellung: so weiss sie,
// dass der Browser erreichbar ist (Probe vor dem Annehmen, Lebenszeichen fuer den Markt). Kein Cache, keine Schluessel.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

self.addEventListener('push', (e) => {
  let d = {};
  try { d = e.data ? e.data.json() : {}; } catch { d = {}; }
  const ack = d.id ? fetch('/api/push/ack', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: String(d.id) }) }).catch(() => {}) : Promise.resolve();
  const show = self.registration.showNotification(String(d.title || 'Arcade'), {
    body: String(d.body || ''),
    tag: d.offer ? `swap-${d.offer}` : 'arcade',
    renotify: d.t !== 'probe',
    silent: d.t === 'probe',
    data: { url: typeof d.url === 'string' && d.url.startsWith('/') ? d.url : '/#wallet' },
  });
  e.waitUntil(Promise.all([ack, show]));
});

self.addEventListener('notificationclick', (e) => {
  e.notification.close();
  const url = new URL(e.notification.data?.url || '/#wallet', self.location.origin).href;
  e.waitUntil((async () => {
    const all = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    for (const c of all) {
      if (new URL(c.url).origin === self.location.origin) { await c.focus(); if ('navigate' in c) c.navigate(url).catch(() => {}); return; }
    }
    await self.clients.openWindow(url);
  })());
});
