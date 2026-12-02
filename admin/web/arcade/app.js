// LiteWorldsQuest ArcadeOS: die Nutzer-Seite (Wallet, Nachrichten, Apps, Deine Arcade). Konten wie in den Arcades: 12 Woerter, im Browser mit dem Passwort verschluesselt;
// die Box bewahrt nur dieses verschluesselte Wallet unter dem @name auf und kann es nicht oeffnen. Anmelden mit
// @name + Passwort, auch fuer Konten anderer Arcades (die Box holt das Wallet dort, wenn sie es nicht hat).
//
// Aufbau wie der SyFy-Kontrollraum: Kopfleiste mit Modus-Reitern, drei Panels (links / Mitte / rechts), Laufband unten;
// die Seite scrollt nie, nur die Panels. v10 (Plan /state/log/user-ui-plan-v10-2026-11-30.md, 2026-12-01): je Bereich
// das Wichtigste in die Mitte; eigene Bestaetigungs-Karte, Meldungen oben rechts, Werteleiste ueberall, Statuslaempchen,
// leere Zustaende fuehren weiter; Nachrichten wie ein Messenger; Handy: Panel-Reiter unten.
import * as C from './crypto.js?v=11';
import * as W from './wallet.js?v=6';
import { qrSvg } from './qr.js?v=1';

const $ = (s) => document.querySelector(s);
const P = { L: $('#L'), M: $('#M'), R: $('#R') };   // Inhalte der drei Panels
let acct = null;      // entsperrtes Konto (nur in diesem Tab): {words, priv, pub, address, login, msg}
let timer = null;
const draft = { to: '', tx: '' };   // halb geschriebene Nachricht ueberlebt das Auffrischen
let inbox = { next: 0, mine: [], keys: {}, seen: new Set() };   // entschluesselte Nachrichten (nur in diesem Tab)
const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const pep = (s) => (Number(s || 0) / 1e8).toLocaleString('de-DE', { maximumFractionDigits: 8 });
const clean = (t) => String(t || '').trim().replace(/^@/, '').toLowerCase();
const looksAddr = (t) => /^[1-9A-HJ-NP-Za-km-z]{26,35}$/.test(String(t || '').trim());
const store = {   // nur kleine Merker dieses Browsers (zuletzt geoeffnete Apps); Fehler egal
  get(k, d) { try { return JSON.parse(localStorage.getItem(k) || 'null') ?? d; } catch { return d; } },
  set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* egal */ } },
};

// Kettenabhaengige Aufrufe stellen das Laempchen (A4): gelingen sie -> synchron; 5xx / "baut noch auf" -> wird geholt
const CHAINISH = /^\/(api\/(history|msgs|pay|message|key|faucet|send|claim|announce)|r\/)/;
async function api(path, body) {
  let r;
  try {
    r = await fetch(path, body === undefined ? { cache: 'no-store', credentials: 'same-origin' }
      : { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  } catch (e) { lamp('bad', 'Box nicht erreichbar'); throw new Error('Die Box ist gerade nicht erreichbar.'); }
  const j = await r.json().catch(() => ({ error: `HTTP ${r.status}` }));
  if (!r.ok) {
    const e = new Error(j.error || `HTTP ${r.status}`); e.status = r.status;
    if (CHAINISH.test(path) && (r.status >= 500 || /baut noch|wird noch geholt|geholt/i.test(e.message))) lamp('wait', 'Kette wird geholt');
    throw e;
  }
  if (CHAINISH.test(path)) lamp('ok', 'Kette synchron');
  return j;
}
function msg(el, text, cls = 'err') { const m = el.querySelector(':scope > .msg') || el.appendChild(document.createElement('p')); m.className = `msg ${cls}`; m.textContent = text; }
function busy(btn, on) { btn.disabled = on; }

// ------------------------------------------------------------------ A2: Meldungen oben rechts (+ ins Laufband)
const events = [];   // die letzten Meldungen fuers Laufband
function toast(text, kind = 'ok') {
  events.unshift({ text, kind }); events.length = Math.min(events.length, 3);
  ticker();
  const t = document.createElement('div');
  t.className = `toast ${kind}`;
  t.setAttribute('role', kind === 'err' ? 'alert' : 'status');
  t.innerHTML = `<span>${esc(text)}</span><button type="button" class="x" aria-label="Schließen">×</button>`;
  $('#toasts').prepend(t);
  const go = () => { t.classList.add('out'); setTimeout(() => t.remove(), 300); };
  t.querySelector('.x').onclick = go;
  if (kind !== 'err') setTimeout(go, 5000);   // Fehler bleiben stehen, bis man sie wegklickt
}
// A4: Statuslaempchen in der Kopfleiste
let lampKnown = false;   // hat schon ein kettenabhaengiger Aufruf etwas gesagt?
function lamp(state, text) {
  if (text !== 'verbunden' && text !== 'prüfe …') lampKnown = true;
  const l = $('#lamp');
  if (!l) return;
  l.className = `lamp ${state}`;
  l.querySelector('span').textContent = text;
  l.title = state === 'ok' ? 'Die Kette ist auf dem Stand; Guthaben und Nachrichten sind aktuell.'
    : state === 'wait' ? 'Die Box holt gerade Blöcke nach – manches geht erst gleich.' : 'Gerade keine Verbindung zur Box.';
}

// ------------------------------------------------------------------ A1: Bestaetigungs-Karte (statt confirm()) und Passwort im selben Stil
function confirmCard(box, title, lines, ok = 'Senden', warn = '') {
  box.querySelector('.ask')?.remove();
  return new Promise((resolve) => {
    const d = document.createElement('div');
    d.className = `ask confirm${warn ? ' danger' : ''}`;
    d.innerHTML = `${warn ? `<p class="warnline">${esc(warn)}</p>` : ''}<p class="askt">${esc(title)}</p>${lines.length ? `<div class="kv">${lines.map(([k, v]) => `<b>${esc(k)}</b><span>${esc(v)}</span>`).join('')}</div>` : ''}
      <div class="row"><button type="button" class="yes">${esc(ok)}</button><button type="button" class="alt no">Abbrechen</button></div>`;
    box.querySelector('h2') ? box.querySelector('h2').after(d) : box.prepend(d);
    const done = (v) => { d.remove(); document.removeEventListener('keydown', key); resolve(v); };
    const key = (e) => { if (e.key === 'Escape') done(false); };
    document.addEventListener('keydown', key);
    d.querySelector('.yes').onclick = () => done(true);
    d.querySelector('.no').onclick = () => done(false);
    d.querySelector('.yes').focus();
    d.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
  });
}
function askPassword(box, why) {
  box.querySelector('.ask')?.remove();
  return new Promise((resolve) => {
    const d = document.createElement('div');
    d.className = 'ask pwask';
    d.innerHTML = `<label>${esc(why)}</label><input type="password" autocomplete="current-password">
      <div class="row"><button type="button">OK</button><button type="button" class="alt">Abbrechen</button></div>`;
    box.querySelector('h2') ? box.querySelector('h2').after(d) : box.prepend(d);
    const i = d.querySelector('input');
    const done = (v) => { d.remove(); resolve(v); };
    d.querySelector('button').onclick = () => done(i.value);
    d.querySelector('.alt').onclick = () => done(null);
    i.onkeydown = (e) => { if (e.key === 'Enter') done(i.value); if (e.key === 'Escape') done(null); };
    i.focus();
  });
}

// ------------------------------------------------------------------ Rahmen: Modus-Reiter, Panels, Laufband, Uhr
const AREAS = [['wallet', 'Wallet'], ['msgs', 'Nachrichten'], ['apps', 'Apps'], ['arcade', 'Arcade']];
let me = null;          // letzte Antwort von /api/me
let busyNow = false;    // waehrend Senden/Entsperren nichts neu zeichnen
let unread = 0;         // neue Nachrichten seit dem letzten Blick auf "Nachrichten"
let lastBlock = 0;      // hoechster Block aus dem Verlauf (fuers Laufband)
let prefill = null;     // {to}: "Coins an @name senden" aus den Nachrichten
const area = () => { const a = location.hash.slice(1); return AREAS.some((x) => x[0] === a) ? a : 'wallet'; };

// Modus-Reiter, leere Panels, Handy-Reiter. names: Titel fuer links/Mitte/rechts; first: welches Panel das Handy zeigt (G)
function layout(active, names, first = 'M') {
  const items = me ? AREAS : [['apps', 'Apps'], ['in', 'Anmelden']];
  $('#modes').innerHTML = items.map(([k, t]) => `<button type="button" data-a="${k}" class="${k === active ? 'on' : ''}">${esc(t)}${k === 'msgs' && unread ? ` <span class="badge">${unread}</span>` : ''}</button>`).join('');
  $('#modes').querySelectorAll('button').forEach((b) => {
    b.onclick = () => {
      if (b.dataset.a === 'in') return start();
      if (location.hash.slice(1) === b.dataset.a) return me ? home() : guest();
      location.hash = b.dataset.a;   // hashchange zeichnet
    };
  });
  ['L', 'M', 'R'].forEach((k) => { P[k].innerHTML = ''; P[k].scrollTop = 0; });
  $('#MS').innerHTML = '';
  $('#MS').classList.add('hidden');
  $('#ptabs').innerHTML = ['L', 'M', 'R'].map((k, i) => `<button type="button" data-p="${k}">${esc(names[i])}</button>`).join('');
  $('#ptabs').querySelectorAll('button').forEach((b) => { b.onclick = () => showPanel(b.dataset.p); });
  showPanel(first);
  head();
}
function showPanel(k) {
  document.body.dataset.panel = k;
  $('#ptabs').querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.p === k));
}
// Kopfleiste rechts: wer, Guthaben, Abmelden klein daneben (E)
function head() {
  $('#who').innerHTML = me
    ? `<b>@${esc(me.held || (me.pending && me.pending.tag) || me.tag)}</b><small>${pep(me.confirmed)} tPEP${me.unconfirmed ? ` · +${pep(me.unconfirmed)}` : ''}</small><button type="button" class="link out" id="hdrout">Abmelden</button>`
    : '<b>Gast</b><small>nicht angemeldet</small>';
  if ($('#hdrout')) $('#hdrout').onclick = logout;
  ticker();
}
// Laufband: nur was die Seite ohnehin weiss, die letzten Meldungen vorne
function ticker() {
  const it = events.map((e) => `<b class="${e.kind}">${esc(e.text)}</b>`);
  if (me) {
    it.push(`Konto <b>@${esc(me.held || me.tag)}</b>${me.held ? '' : ' (noch nicht beansprucht)'}`);
    it.push(`Guthaben <b>${pep(me.confirmed)}</b> tPEP${me.unconfirmed ? ` · unterwegs <b>${pep(me.unconfirmed)}</b>` : ''}`);
    it.push(unread ? `Nachrichten <b>${unread}</b> neu` : 'Nachrichten: nichts Neues');
    if (lastBlock) it.push(`Letzter Block im Verlauf <b>${lastBlock.toLocaleString('de-DE')}</b>`);
  } else {
    it.push('Als Gast spielen geht ohne Konto');
  }
  if (appsCache) it.push(`Apps <b>${appsCache.length}</b>`);
  it.push('Netz <b>Pepecoin-Testnet</b> · geliehen über das Arcade-Mesh');
  it.push('Schlüssel bleiben in deinem Browser');
  const row = it.map((x) => `<span>◆ ${x}</span>`).join('');
  $('#tk').innerHTML = row + row;   // doppelt: laeuft nahtlos
}
function clock() {
  const d = new Date();
  $('#clk').textContent = d.toLocaleTimeString('de-DE');
  $('#date').textContent = d.toLocaleDateString('de-DE');
}
clock();
setInterval(clock, 1000);

window.addEventListener('hashchange', () => { if (me) home(); else if (area() === 'apps') guest(); });

// Werteleiste unten in der Mitte (A3), fuer jeden Bereich: [Titel, Wert, Einheit]
function stats(list) {
  const el = $('#MS');
  el.innerHTML = list.map(([k, v, u], i) => `<div><span class="k">${esc(k)}</span><span class="v" id="st${i}">${esc(v)}${u ? ` <small>${esc(u)}</small>` : ''}</span></div>`).join('');
  el.classList.remove('hidden');
}
function stat(i, v) { const e = $(`#st${i}`); if (e) e.textContent = v; }

// H: Pfeiltasten in Listen (Unterhaltungen, App-Karten): naechster / voriger Eintrag
document.addEventListener('keydown', (e) => {
  if (!['ArrowDown', 'ArrowUp', 'ArrowRight', 'ArrowLeft'].includes(e.key)) return;
  const cur = document.activeElement;
  const list = cur?.closest('[data-keys]');
  if (!list) return;
  const items = [...list.querySelectorAll('[data-k]')];
  const i = items.indexOf(cur);
  if (i < 0) return;
  const n = items[i + (e.key === 'ArrowDown' || e.key === 'ArrowRight' ? 1 : -1)];
  if (n) { e.preventDefault(); n.focus(); }
});

// ------------------------------------------------------------------ F: Abgemeldet – Mitte Anmelden, links "Was ist das?", rechts die Apps
function start() {
  clearInterval(timer);
  me = null;
  if (location.hash) { try { window.history.replaceState(null, '', location.pathname); } catch { /* egal */ } }
  layout('in', ['Info', 'Anmelden', 'Apps']);
  P.L.innerHTML = `<div class="box"><h2>Was ist das?</h2>
      <div class="hero"><svg class="emblem big" viewBox="-50 -50 100 100" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-linejoin="round"><circle r="46" stroke-width="1.5" stroke-dasharray="3 5" class="spin"/><path d="M0-38L33-19V19L0 38L-33 19V-19Z" stroke-width="3"/><circle r="9" stroke-width="3"/><path d="M0-9V-38M0 9V38M-7.8-4.5L-33-19M7.8 4.5L33 19M7.8-4.5L33-19M-7.8 4.5L-33 19" stroke-width="2"/></g></svg></div>
      <p>Dein Konto im Arcade-Netz: <b>Wallet</b>, <b>Nachrichten</b> und <b>Apps</b> – unter deinem @name.</p>
      <p class="muted">Dein Konto sind 12 Wörter. Sie bleiben in deinem Browser; die Box bewahrt nur das verschlüsselte Wallet auf.</p>
      <p class="muted">Ein Konto aus einer anderen Arcade? Einfach mit @name und Passwort anmelden.</p></div>`;
  P.M.innerHTML = '<div id="pane"></div>';
  P.R.innerHTML = '<div class="box"><h2>Das gibt es hier</h2><div id="preview"><p class="muted">Lade …</p></div></div>';
  signinPane();
  appsPreview();
}

async function appsPreview() {
  const el = $('#preview');
  let apps;
  try { apps = await loadApps(); } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  ticker();
  if (!apps.length) { el.innerHTML = '<p class="muted">Gerade ist keine App eingeschaltet.</p>'; return; }
  el.innerHTML = `<div class="list prev">${apps.slice(0, 8).map((a) => `<a class="li prevapp" href="${openUrl(a)}" data-r="${esc(appKey(a))}"><span class="mini">${a.icon || a.cover ? `<img src="${esc(a.icon || a.cover)}" alt="">` : esc(initials(a))}</span><span><b>${esc(a.name)}</b><span class="muted small brk">${esc(String(a.about || (a.card ? '' : 'läuft auf der Box')).slice(0, 70))}</span></span></a>`).join('')}</div>
    <p class="muted small">Spielen geht auch ohne Konto – als Gast.</p><div class="row"><button type="button" class="alt" id="asguest">Alle Apps ansehen</button></div>`;
  el.querySelectorAll('.prevapp').forEach((x) => { x.onclick = () => recent(x.dataset.r); });
  $('#asguest').onclick = () => { location.hash = 'apps'; };
}

function signinPane() {
  $('#pane').innerHTML = `<div class="box hero-box"><h2>Anmelden</h2>
    <p class="muted">Mit deinem @name und Passwort – auch wenn du dein Konto in einer anderen Arcade angelegt hast.</p>
    <label for="tg">@name</label><div class="at"><input id="tg" autocomplete="username" autocapitalize="none" spellcheck="false"></div>
    <label for="pw">Passwort</label><input id="pw" type="password" autocomplete="current-password">
    <div class="row"><button type="button" id="go" class="wide">Anmelden</button></div>
    <div class="row split"><button type="button" class="link" id="forgot">Passwort vergessen?</button></div></div>
    <div class="box"><h2>Neu hier?</h2><p class="muted">Ein Konto ist schnell angelegt: @name, Passwort, 12 Wörter aufschreiben.</p>
    <div class="row"><button type="button" class="alt" id="tosignup">Konto anlegen</button><button type="button" class="alt" id="toguest">Als Gast spielen</button></div></div>`;
  $('#forgot').onclick = () => recoverPane(clean($('#tg').value));
  $('#tosignup').onclick = () => signupPane();
  $('#toguest').onclick = () => { location.hash = 'apps'; };
  const go = async () => {
    const box = $('#go').closest('.box'), tag = clean($('#tg').value), pw = $('#pw').value;
    if (!tag || !pw) return msg(box, 'Bitte @name und Passwort eingeben.');
    busy($('#go'), true);
    try {
      msg(box, 'Suche dein Konto …', 'wait');
      const w = await api(`/signin/${encodeURIComponent(tag)}`);
      msg(box, 'Entsperre (das dauert ein paar Sekunden) …', 'wait');
      const words = await C.arcadeOpen(w.blob, pw);
      const a = C.fullAccount(words);
      if (a.login.pubkey !== w.pubkey) throw new Error('Dieses Wallet passt nicht zu dem Konto.');
      const ch = await api('/api/challenge');
      await api('/api/login', { pubkey: a.login.pubkey, nonce: ch.nonce, sig: C.signLogin(a.login.secret, ch.message), tag });
      acct = a;
      toast(`Angemeldet als @${tag}`);
      home();
    } catch (e) { msg(box, e.status === 404 ? `@${tag}: ${e.message}` : e.message); busy($('#go'), false); }
  };
  $('#go').onclick = go; $('#pw').onkeydown = (e) => { if (e.key === 'Enter') go(); };
  if (matchMedia('(min-width:701px)').matches) $('#tg').focus();
}

function recoverPane(tag0 = '') {
  showPanel('M');
  $('#pane').innerHTML = `<div class="box"><h2>Neues Passwort</h2>
    <p class="muted">Mit deinen 12 Wörtern setzt du hier ein neues Passwort. Die Wörter bleiben in deinem Browser.</p>
    <label for="tg">@name</label><div class="at"><input id="tg" autocomplete="username" autocapitalize="none" spellcheck="false" value="${esc(tag0)}"></div>
    <label for="wd">Deine 12 Wörter</label><textarea id="wd" rows="3" autocomplete="off" autocapitalize="none" spellcheck="false"></textarea>
    <label for="pw">Neues Passwort (mindestens ${C.MIN_PASSWORD} Zeichen)</label><input id="pw" type="password" autocomplete="new-password">
    <label for="pw2">Neues Passwort wiederholen</label><input id="pw2" type="password" autocomplete="new-password">
    <div class="row"><button type="button" id="go">Passwort setzen</button><button type="button" class="alt" id="back">Zurück</button></div></div>`;
  $('#back').onclick = () => signinPane();
  $('#go').onclick = async () => {
    const box = $('#go').closest('.box'), tag = clean($('#tg').value), pw = $('#pw').value;
    const w = C.normaliseWords($('#wd').value);
    if (!tag) return msg(box, 'Bitte deinen @name eingeben.');
    if (!C.validWords(w)) return msg(box, 'Die 12 Wörter stimmen nicht (Rechtschreibung oder Reihenfolge).');
    if ([...pw].length < C.MIN_PASSWORD) return msg(box, `Das Passwort braucht mindestens ${C.MIN_PASSWORD} Zeichen.`);
    if (pw !== $('#pw2').value) return msg(box, 'Die Passwörter sind nicht gleich.');
    busy($('#go'), true);
    try {
      msg(box, 'Verschlüssle dein Wallet neu (ein paar Sekunden) …', 'wait');
      const a = C.fullAccount(w);
      const blob = await C.arcadeSeal(a.words, pw);
      if (await C.arcadeOpen(blob, pw) !== a.words) throw new Error('Verschlüsseln fehlgeschlagen.');
      const ch = await api('/api/challenge');
      await api('/api/recover', { tag, pubkey: a.login.pubkey, address: a.address, coinpub: a.pub, blob, nonce: ch.nonce,
        sig: C.signLogin(a.login.secret, ch.message), coinsig: C.signMessage(a.priv, ch.message) });
      acct = a;
      toast('Neues Passwort gesetzt');
      home();
    } catch (e) { msg(box, e.message); busy($('#go'), false); }
  };
  (tag0 ? $('#wd') : $('#tg')).focus();
}

function signupPane() {
  showPanel('M');
  $('#pane').innerHTML = `<div class="box"><h2>Neues Konto</h2>
    <p class="muted">Du bekommst 12 Wörter – sie <b>sind</b> dein Konto, in jeder Arcade. Mit dem Passwort meldest du dich hier an.</p>
    <label for="sutg">Dein @name</label><div class="at"><input id="sutg" autocomplete="off" autocapitalize="none" spellcheck="false" placeholder="2–24 Zeichen: a–z, 0–9, _"></div>
    <p class="msg muted" id="sutm"></p>
    <label for="supw">Passwort (mindestens ${C.MIN_PASSWORD} Zeichen – ein paar Wörter hintereinander sind gut)</label><input id="supw" type="password" autocomplete="new-password">
    <label for="supw2">Passwort wiederholen</label><input id="supw2" type="password" autocomplete="new-password">
    <div class="row"><button type="button" id="sugo" disabled>Weiter</button><button type="button" class="alt" id="suback">Zurück zum Anmelden</button></div></div>`;
  $('#suback').onclick = () => signinPane();
  let free = false, t = null;
  $('#sutg').oninput = () => {
    clearTimeout(t); free = false; $('#sugo').disabled = true;
    const q = clean($('#sutg').value); if (!q) { $('#sutm').textContent = ''; return; }
    t = setTimeout(async () => {
      try {
        const r = await api(`/api/name?tag=${encodeURIComponent(q)}`);
        free = !!r.ok;
        $('#sutm').className = `msg ${r.ok ? 'ok' : 'err'}`;
        $('#sutm').textContent = r.tag ? `@${r.tag}: ${r.reason}` : r.reason;
        $('#sugo').disabled = !free;
      } catch (e) { $('#sutm').textContent = e.message; }
    }, 350);
  };
  $('#sugo').onclick = () => {
    const box = $('#sugo').closest('.box'), pw = $('#supw').value;
    if ([...pw].length < C.MIN_PASSWORD) return msg(box, `Das Passwort braucht mindestens ${C.MIN_PASSWORD} Zeichen.`);
    if (pw !== $('#supw2').value) return msg(box, 'Die Passwörter sind nicht gleich.');
    words(clean($('#sutg').value), pw, C.newWords());
  };
  $('#sutg').focus();
}

function words(tag, pw, w) {
  const list = w.split(' '), ask = [1, 5, 9];
  layout('in', ['Info', 'Deine Wörter', 'Kontrolle']);
  P.L.innerHTML = `<div class="box"><h2>@${esc(tag)}</h2><p class="muted">Das Konto wird angelegt, sobald du die Wörter aufgeschrieben und geprüft hast.</p></div>`;
  P.M.innerHTML = `<div class="box warnbox"><h2>Schreib diese 12 Wörter auf</h2>
    <p>Auf Papier. Mit ihnen kommst du in jeder Arcade an dein Konto, auch wenn du das Passwort vergisst. Wer sie hat, hat dein Konto.</p>
    <div class="words">${list.map((x) => `<span>${esc(x)}</span>`).join('')}</div>
    <div class="row onlysmall"><button type="button" class="alt" id="tocheck">Weiter zur Kontrolle</button></div></div>`;
  P.R.innerHTML = `<div class="box"><h2>Kontrolle</h2>${ask.map((i) => `<label>Wort ${i + 1}</label><input data-i="${i}" autocomplete="off" autocapitalize="none" spellcheck="false">`).join('')}
    <div class="row"><button type="button" id="ok">Konto anlegen</button><button type="button" class="alt" id="back">Zurück</button></div></div>`;
  $('#tocheck').onclick = () => showPanel('R');
  $('#back').onclick = () => start();
  $('#ok').onclick = async () => {
    const box = $('#ok').closest('.box');
    for (const inp of P.R.querySelectorAll('input[data-i]')) if (inp.value.trim().toLowerCase() !== list[+inp.dataset.i]) return msg(box, `Wort ${+inp.dataset.i + 1} stimmt nicht.`);
    busy($('#ok'), true);
    try {
      msg(box, 'Verschlüssle dein Wallet (ein paar Sekunden) …', 'wait');
      const a = C.fullAccount(w);
      const blob = await C.arcadeSeal(w, pw);
      if (await C.arcadeOpen(blob, pw) !== a.words) throw new Error('Verschlüsseln fehlgeschlagen.');
      const ch = await api('/api/challenge');
      await api('/api/signup', { tag, pubkey: a.login.pubkey, address: a.address, coinpub: a.pub, blob,
        nonce: ch.nonce, sig: C.signLogin(a.login.secret, ch.message) });
      acct = a;
      toast(`Konto @${tag} angelegt`);
      home();
    } catch (e) { msg(box, e.message); busy($('#ok'), false); }
  };
}

// ------------------------------------------------------------------ Angemeldet: vier Bereiche
async function home() {
  clearInterval(timer);
  try { me = await api('/api/me'); } catch (e) {
    if (e.status === 401) { me = null; return area() === 'apps' && location.hash ? guest() : start(); }
    layout('wallet', ['Info', 'Fehler', '–']);
    P.M.innerHTML = `<div class="box"><h2>Keine Verbindung</h2><p class="msg err">${esc(e.message)}</p><div class="row"><button type="button" id="again">Nochmal versuchen</button></div></div>`;
    $('#again').onclick = home;
    return;
  }
  if (!lampKnown) lamp('ok', 'verbunden');
  const a = area();
  if (a === 'msgs') unread = 0;
  ({ wallet: walletArea, msgs: msgsArea, apps: appsArea, arcade: arcadeArea })[a]();
  const sig = (m) => JSON.stringify([m.held, m.pending, m.confirmed, m.unconfirmed, m.faucet, m.msgkey, m.tag]);
  let was = sig(me);
  timer = setInterval(async () => {
    if (document.hidden || document.querySelector('.ask') || busyNow) return;
    try {
      const now = await api('/api/me');
      const changed = sig(now) !== was;
      me = now;
      was = sig(now);
      head();
      pollMsgs(now);
      // neuer Block / neues Guthaben: nur die Zahlen und Listen, nicht die ganze Seite (User 2026-12-01: "laedt die halbe Seite neu")
      if (changed && area() === 'wallet') walletRefresh();
    } catch (e) { if (e.status === 401) { me = null; start(); } }
  }, 30000);
}

// Gast: nur die Apps (Spielen geht ohne Konto)
function guest() {
  clearInterval(timer);
  appsArea();
}

// ------------------------------------------------------------------ B: Wallet – Konto + Erste Schritte · Verlauf | Sammlung · Senden + Empfangen
let walletTab = 'hist';   // hist | coll
let histFilter = 'all';   // all | in | out
// Gewaehlte Kette und Adresse (User 2026-12-01): Dropdown fuer die Kette, darunter der Adresstyp (Legacy / Nested SegWit /
// Native SegWit, wo die Kette SegWit hat). Konto, Mitte, Senden und Empfangen gelten fuer genau diese Adresse.
let curChain = store.get('arcade-chain', 'test');
let wallets = null;       // letzte Antwort von /api/wallets
let chainParams = null;   // /api/chainparams
// Testnet oder echtes Geld: sagt die Box je Kette ("testnet", aus TESTNETS in admin/src/wallets.rs); unbekannt = echtes Geld
const cw = () => (wallets?.wallets || []).find((w) => w.chain === curChain) || null;
const cp = () => (chainParams?.chains || []).find((c) => c.chain === curChain) || null;
const typeKey = (c) => `arcade-type:${c}`;
function curType() {
  const c = cp();
  const types = c ? W.typesOf(c) : ['legacy'];
  const t = store.get(typeKey(curChain), types.includes('native') ? 'native' : 'legacy');
  return types.includes(t) ? t : types[0];
}
const curAddr = () => (cw()?.addresses || []).find((a) => a.type === curType()) || null;
const curUnit = () => cw()?.unit || cp()?.unit || (curChain === 'test' ? 'tPEP' : '');
// tPEP Legacy ist die Konto-Adresse: dort Verlauf, Sammlung und Senden an @name wie bisher
const isAccount = () => curChain === 'test' && curType() === 'legacy';

function walletArea() {
  if (curChain !== 'test' && wallets && !cw()) curChain = 'test';
  const acc = isAccount();
  layout('wallet', ['Konto', acc ? 'Verlauf' : 'Münzen', 'Senden'], 'L');
  P.L.innerHTML = `<div class="box" id="acctbox"><h2>Konto</h2>
      <label id="chainlbl">Kette</label><div id="chainsel" class="csel"></div>
      <div class="chips" id="types"></div>
      <div id="kbody"></div><p class="muted small" id="offered"></p></div>
    <div id="steps"></div>`;
  P.M.innerHTML = acc
    ? `<div class="box"><div class="tabs" id="wt"><button type="button" data-t="hist">Verlauf</button><button type="button" data-t="coll">Sammlung</button></div>
      <div id="histpane"><div class="chips" id="hf"><button type="button" data-f="all">Alle</button><button type="button" data-f="in">Rein</button><button type="button" data-f="out">Raus</button></div><div id="hist"><p class="muted">Lade …</p></div></div>
      <div id="collpane"><div id="insc"><p class="muted">Lade …</p></div></div></div>`
    : `<div class="box"><h2 id="coinsh">Münzen dieser Adresse</h2><div id="coins"><p class="muted">Lade …</p></div>
      <p class="muted small">Die unverbrauchten Münzen der gewählten Adresse. Einen Verlauf und die Sammlung gibt es bisher nur für die Konto-Adresse auf Pepecoin-Testnet.</p></div>`;
  P.R.innerHTML = `<div class="box" id="sendbox"><h2>Senden</h2><div id="sendform"></div></div>
    <div class="box"><h2>Empfangen</h2><div id="recv"></div></div>`;
  drawChainSelect();
  drawTypes();
  drawKonto();
  drawRecv();
  if (acc) {
    sendFormTest();
    const tabs = () => {
      $('#wt').querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.t === walletTab));
      $('#histpane').classList.toggle('hidden', walletTab !== 'hist');
      $('#collpane').classList.toggle('hidden', walletTab !== 'coll');
    };
    $('#wt').querySelectorAll('button').forEach((b) => { b.onclick = () => { walletTab = b.dataset.t; tabs(); }; });
    $('#hf').querySelectorAll('button').forEach((b) => {
      b.classList.toggle('on', b.dataset.f === histFilter);
      b.onclick = () => { histFilter = b.dataset.f; $('#hf').querySelectorAll('button').forEach((x) => x.classList.toggle('on', x === b)); drawHistory(); };
    });
    tabs();
    loadHistory();
    inscriptions();
  } else {
    sendFormChain();
    loadCoins();
  }
  firstSteps();
  loadWallets();
  if (prefill && acc) {
    $('#pto').value = prefill.to; prefill = null; checkTo();
    showPanel('R'); $('#pam').focus();
  }
}

// Wallet nach einem neuen Block auffrischen, ohne die Bereiche neu aufzubauen: Konto, Verlauf/Sammlung bzw. Muenzen und die
// ersten Schritte werden an Ort und Stelle ersetzt; Senden (samt Eingaben), Empfangen, Tabs, Filter und Scroll bleiben.
function walletRefresh() {
  if (!$('#chainsel')) return home();
  if (isAccount()) {
    drawKonto();
    if ($('#hist')) loadHistory();
    if ($('#insc')) inscriptions();
  }
  firstSteps();
  loadWallets();
}

// Dropdown: alle Ketten mit ihrem Total
let chainMenuOpen = false, chainMenuDoc = false;
function drawChainSelect() {
  // Eigenes Menue mit 2 Ebenen (User 2026-12-02): Eigene Knoten / Geliehene Knoten, darin Mainnet / Testnet
  const sel = $('#chainsel');
  if (!sel) return;
  const list = wallets?.wallets?.length ? wallets.wallets : [{ chain: 'test', name: 'Pepecoin Testnet', unit: 'tPEP', ready: true, total: me.confirmed, testnet: true }];
  const bal = (w) => (w.needs_unlock ? 'entsperren' : w.total != null && (w.ready || w.total || (w.addresses || []).some((x) => x.confirmed != null)) ? `${pep(w.total)} ${w.unit}` : w.source === 'borrowed' ? 'wird gelesen …' : '…');
  const cur = list.find((w) => w.chain === curChain) || list[0];
  const item = (w) => `<button type="button" role="option" class="csel-item${w.chain === cur.chain ? ' on' : ''}" aria-selected="${w.chain === cur.chain}" data-chain="${esc(w.chain)}"><span>${esc(w.name)}</span><span class="csel-bal">${esc(bal(w))}</span></button>`;
  const groups = [['Eigene Knoten', list.filter((w) => w.source !== 'borrowed')], ['Geliehene Knoten', list.filter((w) => w.source === 'borrowed')]];
  const panel = groups.filter(([, ws]) => ws.length).map(([title, ws]) => `<div class="csel-h1">${title}</div>${[['Mainnet', ws.filter((w) => !w.testnet)], ['Testnet', ws.filter((w) => w.testnet)]]
    .filter(([, xs]) => xs.length).map(([sub, xs]) => `<div class="csel-h2">${sub}</div>${xs.map(item).join('')}`).join('')}`).join('');
  sel.innerHTML = `<button type="button" class="csel-btn" aria-haspopup="listbox" aria-expanded="${chainMenuOpen}" aria-labelledby="chainlbl"><span>${esc(cur.name)}</span><span class="csel-bal">${esc(bal(cur))}</span></button>
    <div class="csel-panel${chainMenuOpen ? '' : ' hidden'}" role="listbox" aria-labelledby="chainlbl">${panel}</div>`;
  const open = (on) => { chainMenuOpen = on; sel.querySelector('.csel-panel').classList.toggle('hidden', !on); sel.querySelector('.csel-btn').setAttribute('aria-expanded', String(on)); };
  sel.querySelector('.csel-btn').onclick = () => { open(!chainMenuOpen); if (chainMenuOpen) sel.querySelector('.csel-item.on')?.focus(); };
  sel.querySelectorAll('.csel-item').forEach((b) => { b.onclick = () => { chainMenuOpen = false; curChain = b.dataset.chain; store.set('arcade-chain', curChain); walletArea(); }; });
  sel.onkeydown = (e) => {
    if (e.key === 'Escape' && chainMenuOpen) { open(false); sel.querySelector('.csel-btn').focus(); }
    if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && chainMenuOpen) {
      const its = [...sel.querySelectorAll('.csel-item')], i = its.indexOf(document.activeElement);
      its[(i + (e.key === 'ArrowDown' ? 1 : its.length - 1)) % its.length]?.focus(); e.preventDefault();
    }
  };
  if (!chainMenuDoc) {
    chainMenuDoc = true;   // einmal: ein Klick ausserhalb schliesst das Menue
    document.addEventListener('click', (e) => { const s = $('#chainsel'); if (chainMenuOpen && s && !s.contains(e.target)) { chainMenuOpen = false; drawChainSelect(); } });
  }
  const off = wallets?.offered || [];
  $('#offered').textContent = off.length ? `Im Mesh außerdem angeboten: ${off.map((o) => o.name).join(', ')} – noch nicht nutzbar (Leihen aus oder hier nicht prüfbar).` : '';
}

// Adresstyp (nur bei Ketten mit SegWit)
function drawTypes() {
  const el = $('#types'), c = cp();
  if (!el) return;
  const types = c ? W.typesOf(c) : ['legacy'];
  el.classList.toggle('hidden', types.length < 2);
  el.innerHTML = types.map((t) => `<button type="button" data-t="${t}" class="${t === curType() ? 'on' : ''}">${esc(W.TYPE_NAMES[t])}</button>`).join('');
  el.querySelectorAll('button').forEach((b) => { b.onclick = () => { store.set(typeKey(curChain), b.dataset.t); walletArea(); }; });
}

// Konto: Guthaben der gewaehlten Adresse, dazu das Total der Kette (alle Adresstypen)
function drawKonto() {
  const el = $('#kbody');
  if (!el) return;
  if (isAccount()) {
    const held = me.held, want = me.tag;
    const nameLine = held ? `<p class="name">@${esc(held)}</p><p class="muted small"><span class="tag ok">auf der Chain</span></p>`
      : me.pending ? `<p class="name want">@${esc(me.pending.tag)}</p><p class="msg wait">Wird gerade beansprucht – wartet auf den nächsten Block …</p>`
      : `<p class="name want">@${esc(want)}</p><p class="muted small"><span class="tag">noch nicht beansprucht</span></p>`;
    el.innerHTML = `${nameLine}<p class="big">${pep(me.confirmed)} <span class="unit">tPEP</span></p>
      <p class="muted">verfügbar${me.unconfirmed ? ` · +${pep(me.unconfirmed)} unterwegs (kommt mit dem nächsten Block)` : ''} · Pepecoin-Testnet, kein echtes Geld</p>`;
    stats([['Verfügbar', `${pep(me.confirmed)}`, 'tPEP'], ['Unterwegs', `${pep(me.unconfirmed)}`, 'tPEP'], ['Sammlung', '…', ''], ['@name', held ? 'auf der Chain' : me.pending ? 'läuft' : 'offen', '']]);
    return;
  }
  const w = cw(), a = curAddr();
  if (!w) { el.innerHTML = '<p class="muted">Lade …</p>'; return; }
  const src = w.source === 'borrowed' ? '<span class="tag wait">geliehen</span>' : '<span class="tag ok">eigener Knoten</span>';
  const real = !w.testnet ? '<span class="tag warnt">echtes Geld</span>' : '<span class="tag">Testnet</span>';
  let body;
  if (w.needs_unlock || !a) {
    body = '<p class="muted">Für diese Kette braucht die Seite einmal deinen Schlüssel, um deine Adressen abzuleiten.</p><div class="row"><button type="button" class="alt" id="unl">Entsperren</button></div>';
  } else if (a.ready) {
    body = `<p class="big">${pep(a.confirmed)} <span class="unit">${esc(w.unit)}</span></p>
      <p class="muted">verfügbar auf dieser Adresse${a.unconfirmed ? ` · +${pep(a.unconfirmed)} unterwegs` : ''}${a.unchecked ? ` · ${a.unchecked} Münze${a.unchecked === 1 ? '' : 'n'} nicht geprüft (nicht mitgezählt)` : ''}</p>`;
  } else if (a.error) {
    body = `<p class="msg err">${esc(a.error)}</p>`;
  } else if (w.source === 'borrowed') {
    body = `<p class="msg wait">${esc(a.status || 'wird gelesen …')}</p>`;
  } else {
    // Index zieht nach (User 2026-12-02): der Kontostand bleibt immer stehen, die Info darunter
    const pct = a.tip ? Math.min(100, Math.floor((100 * (a.height || 0)) / a.tip)) : 0;
    const at = esc((a.height || 0).toLocaleString('de-DE'));
    const bal = a.confirmed != null ? `<p class="big">${pep(a.confirmed)} <span class="unit">${esc(w.unit)}</span></p>
      <p class="muted">verfügbar auf dieser Adresse${a.unconfirmed ? ` · +${pep(a.unconfirmed)} unterwegs` : ''}</p>` : '';
    body = `${bal}<p class="muted small">Index zieht nach … ${pct}% · Block ${at} von ${esc((a.tip || 0).toLocaleString('de-DE'))}</p><progress max="100" value="${pct}"></progress>${a.confirmed != null ? `<p class="muted small">Stand bis Block ${at}, kann sich noch ändern.${a.sendable ? ' Münzen der letzten Blöcke fehlen evtl.; ist eine schon ausgegeben, lehnt das Netz ab, verloren geht nichts.' : ' Senden geht wieder, sobald der Index höchstens 6 Blöcke zurückliegt.'}</p>` : ''}`;
  }
  const multi = (w.addresses || []).length > 1;
  const total = multi && w.total != null ? `<div class="kv total"><b>Total</b><span>${pep(w.total)} ${esc(w.unit)}${w.total_unconfirmed ? ` · +${pep(w.total_unconfirmed)}` : ''} <span class="muted small">(alle Adresstypen)</span></span></div>` : '';
  el.innerHTML = `<p class="cname">${esc(w.name)} ${src} ${real}</p>${body}${total}${w.source === 'borrowed' && a?.ready ? '<p class="muted small">Geliehen: der Teiler nennt die Münzen, jede wird hier in ihrem Block geprüft; ob sie noch unverbraucht ist, sagt der Teiler.</p>' : ''}`;
  if ($('#unl')) $('#unl').onclick = async () => { busyNow = true; const ok = await unlock($('#acctbox'), 'Passwort, um deine Adressen auf allen Ketten abzuleiten:'); busyNow = false; if (ok) { await loadWallets(); walletArea(); } };
  stats([['Verfügbar', a?.confirmed != null ? pep(a.confirmed) : '–', w.unit], ['Total', w.total != null ? pep(w.total) : '–', w.unit], ['Herkunft', w.source === 'borrowed' ? 'geliehen' : 'eigener Knoten', ''], ['Netz', w.testnet ? 'Testnet' : 'Mainnet', '']]);
}

// Empfangen: die gewaehlte Adresse + QR
function drawRecv() {
  const el = $('#recv');
  if (!el) return;
  const acc = isAccount(), w = cw(), a = curAddr();
  const addr = acc ? me.address : a?.address;
  if (!addr) { el.innerHTML = `<p class="muted">${w?.needs_unlock || (w && !a) ? 'Erst entsperren (links im Konto), dann steht hier deine Adresse.' : 'Lade …'}</p>`; return; }
  const held = acc && me.held;
  el.innerHTML = `<p class="muted">Deine ${esc(acc ? 'Pepecoin-Testnet' : w.name)}-Adresse (${esc(W.TYPE_NAMES[curType()])})${held ? ' – oder einfach dein @name' : ''}.</p>
    <div class="qrbox" id="qr"></div><p class="addr" id="myaddr">${esc(addr)}</p>
    <div class="row"><button type="button" class="alt" id="copy">Adresse kopieren</button>${held ? `<button type="button" class="alt" id="copytag">@${esc(held)} kopieren</button>` : ''}</div>`;
  try { $('#qr').innerHTML = qrSvg(addr, `QR-Code deiner Adresse ${addr}`); } catch { $('#qr').remove(); }
  $('#copy').onclick = (e) => copy(addr, e.target);
  if ($('#copytag')) $('#copytag').onclick = (e) => copy(`@${held}`, e.target);
}

// "Erste Schritte" als Checkliste, solange nicht alles erledigt ist (je mit Knopf dorthin)
function firstSteps() {
  const el = $('#steps');
  if (!el) return;
  const bal = me.confirmed + me.unconfirmed;
  const opened = store.get('arcade-recent-apps', []).length > 0;
  const steps = [
    { done: bal > 0 || !!me.faucet, t: 'Guthaben bekommen', how: !me.faucet && bal === 0 ? 'faucet' : 'copy' },
    { done: !!me.held, t: `@${me.held || (me.pending && me.pending.tag) || me.tag} beanspruchen`, wait: !!me.pending, how: 'claim', need: bal > 0 },
    { done: !!me.msgkey, t: 'Messenger einschalten', how: 'msgs' },
    { done: opened, t: 'Erste App öffnen', how: 'apps' },
  ];
  if (steps.every((s) => s.done)) { el.innerHTML = ''; return; }
  const n = steps.filter((s) => s.done).length;
  el.innerHTML = `<div class="box"><h2>Erste Schritte <span class="muted small">${n} von ${steps.length}</span></h2><ol class="steps">${steps.map((s, i) => `<li class="${s.done ? 'done' : s.wait ? 'wait' : ''}">
      <span class="ck" aria-hidden="true">${s.done ? '✓' : i + 1}</span><span class="st">${esc(s.t)}${s.wait ? ' <span class="tag wait">läuft</span>' : ''}</span>
      ${s.done || s.wait ? '' : `<button type="button" class="alt sm" data-how="${s.how}" ${s.how === 'claim' && !s.need ? 'disabled title="Erst Guthaben bekommen"' : ''}>${{ faucet: `Startguthaben (${esc(me.faucet_amount)} tPEP)`, copy: 'Adresse kopieren', claim: 'Beanspruchen', msgs: 'Zu den Nachrichten', apps: 'Zu den Apps' }[s.how]}</button>`}</li>`).join('')}</ol></div>`;
  el.querySelectorAll('button[data-how]').forEach((b) => {
    b.onclick = async () => {
      const box = b.closest('.box');
      if (b.dataset.how === 'faucet') {
        busy(b, true);
        try { await api('/api/faucet', {}); toast('Startguthaben unterwegs – kommt mit dem nächsten Block.'); setTimeout(home, 3000); } catch (e) { msg(box, e.message); busy(b, false); }
      } else if (b.dataset.how === 'copy') copy(me.address, b);
      else if (b.dataset.how === 'claim') claim(me.tag, b);
      else location.hash = b.dataset.how;
    };
  });
}

async function copy(text, btn, sel = $('#myaddr')) {
  const was = btn.textContent;
  try { await navigator.clipboard.writeText(text); btn.textContent = 'Kopiert ✓'; } catch {
    // ohne Zwischenablage (Rechte): markieren, dann Strg+C
    if (sel) { const r = document.createRange(); r.selectNodeContents(sel); getSelection().removeAllRanges(); getSelection().addRange(r); }
    btn.textContent = 'Markiert – Strg+C';
  }
  setTimeout(() => { btn.textContent = was; }, 2000);
}

// Alle Ketten (User 2026-12-01): die Adressen leitet DIESER Browser aus den 12 Woertern ab (wallet.js, wie die Standard-
// Wallets), die Box bekommt nur die oeffentlichen Adressen. Gemerkt in diesem Browser (oeffentlich), damit die Anzeige
// nach dem Neuladen ohne Passwort geht; beim Abmelden geloescht.
// v2: Coin-Types nach SLIP-44 (2026-12-01); die frueher gemerkten Adressen (alle Mainnets mit 3) werden verworfen
// v4: Kotia auf m/44'/10'/0'/0/0 (Electrum-Kotia, 2026-12-01)
const addrsName = (a) => `arcade-addrs:v4:${a}`;
async function loadParams() {
  if (!chainParams) chainParams = await api('/api/chainparams');
  return chainParams;
}
async function myAddrs() {
  if (!me) return {};
  await loadParams();
  try { for (const v of ['', 'v2:', 'v3:']) localStorage.removeItem(`arcade-addrs:${v}${me.address}`); } catch { /* egal */ }
  let have = store.get(addrsName(me.address), {});
  const missing = (chainParams.chains || []).some((c) => !have[c.chain]);
  if (acct && missing) {
    have = W.allAddresses(acct.words, chainParams.chains || []);
    store.set(addrsName(me.address), have);
  }
  // nur die waehlbaren Typen gehen an die Box (Taproot bleibt im Browser, fuer spaeter)
  const send = {};
  for (const [k, v] of Object.entries(have)) send[k] = { legacy: v.legacy, nested: v.nested, native: v.native };
  return send;
}
let walletsTimer = null;
async function loadWallets() {
  clearTimeout(walletsTimer);
  let addrs;
  try { addrs = await myAddrs(); wallets = await api('/api/wallets', { addrs }); } catch { return; }
  if (area() !== 'wallet' || !$('#chainsel')) return;
  drawChainSelect();
  drawTypes();
  if (!isAccount()) {
    const before = $('#kbody')?.dataset.sig, w = cw(), a = curAddr();
    const sig = JSON.stringify([w?.total, w?.needs_unlock, a?.ready, a?.confirmed, a?.status, a?.address, a?.error, a?.sendable, a?.tip ? Math.floor((100 * (a.height || 0)) / a.tip) : 0]);
    if (before !== sig) {
      drawKonto(); drawRecv();
      if ($('#kbody')) $('#kbody').dataset.sig = sig;
      if (!$('#cto')?.value && !$('#cam')?.value) sendFormChain();
      if (a?.ready || a?.sendable) loadCoins();
    }
  }
  const pending = (wallets.wallets || []).some((c) => (c.addresses || []).some((a) => (!a.ready && !a.error) || a.busy));
  if (pending) walletsTimer = setTimeout(() => { if (area() === 'wallet' && !busyNow) loadWallets(); }, 15000);
}

// Mitte: die unverbrauchten Muenzen der gewaehlten Adresse
async function loadCoins() {
  const el = $('#coins');
  if (!el) return;
  const w = cw(), a = curAddr();
  if (!a) { el.innerHTML = `<p class="muted">${w?.needs_unlock ? 'Erst entsperren (links im Konto).' : 'Lade …'}</p>`; return; }
  if (!a.ready && !a.sendable) { el.innerHTML = `<p class="muted">${esc(a.status || a.error || 'Lade …')}</p>`; return; }
  let r;
  try { r = await api(`/api/coins?chain=${encodeURIComponent(curChain)}&addr=${encodeURIComponent(a.address)}`); } catch (e) { el.innerHTML = `<p class="msg wait">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  const unit = curUnit();
  if (!r.coins.length) {
    el.innerHTML = `<div class="empty"><p>Noch keine Münzen auf dieser Adresse.</p><p class="muted">Gib sie weiter (rechts, Empfangen) – oder wähle oben einen anderen Adresstyp.</p></div>`;
    return;
  }
  const rows = [...r.coins].sort((x, y) => (y.height || Infinity) - (x.height || Infinity));
  // Klick auf eine Muenze: ihre Transaktion auf litecoinspace.org, neuer Tab (User 2026-12-01; nur die Litecoin-Ketten)
  const open = (c) => { const u = txLink(curChain, c.txid); return u ? `<a class="li" href="${esc(u)}" target="_blank" rel="noopener noreferrer" title="Transaktion auf litecoinspace.org ansehen">` : '<div class="li">'; };
  const close = (c) => (txLink(curChain, c.txid) ? '</a>' : '</div>');
  el.innerHTML = `<div class="list log">${rows.map((c) => `${open(c)}<div><b>Münze</b> ${c.confirmations === 0 ? '<span class="tag wait">unbestätigt</span>' : ''}<div class="muted small"><span class="mono">${c.height ? `Block ${esc(Number(c.height).toLocaleString('de-DE'))}` : c.confirmations ? `${esc(c.confirmations)} Bestätigungen` : 'wartet auf den Block'}</span> · <span class="mono">${esc(String(c.txid).slice(0, 16))}…:${esc(c.vout)}</span></div></div>
    <div class="amt pos">${pep(c.sats)} <small>${esc(unit)}</small></div>${close(c)}`).join('')}</div>`;
}

// Block-Explorer fuer eine Transaktion: litecoinspace.org fuer Litecoin und Litecoin-Testnet, sonst keiner.
function txLink(chain, txid) {
  if (!/^[0-9a-f]{64}$/i.test(String(txid))) return null;
  const base = { ltc: 'https://litecoinspace.org/tx/', ltctest: 'https://litecoinspace.org/testnet/tx/' }[chain];
  return base ? base + txid : null;
}

// Senden aus der gewaehlten Adresse (nur ihre Muenzen) an eine Adresse dieser Kette (jeder Typ; kein @name).
// Gebuehr: voreingestellt die Mindestgebuehr der Kette (User 2026-12-01), im Feld anhebbar; darunter ein Vorschlag aus dem
// Mempool (eigener Knoten: Median; geliehen: Schaetzung des Teilers). "Alles senden": die ganze Adresse minus Gebuehr.
function sendFormChain() {
  const el = $('#sendform'), w = cw(), a = curAddr();
  const unit = curUnit(), name = w?.name || cp()?.name || curChain, mainnet = !(w?.testnet ?? cp()?.testnet);
  const can = (a?.ready || a?.sendable) && a.confirmed > 0;
  let all = false;
  el.innerHTML = `<p class="muted">${esc(unit)} von deiner ${esc(W.TYPE_NAMES[curType()])}-Adresse an eine ${esc(name)}-Adresse.${mainnet ? ' <span class="tag warnt">echtes Geld</span>' : ''}</p>
    <label for="cto">An (${esc(name)}-Adresse)</label><input id="cto" autocapitalize="none" spellcheck="false" placeholder="Adresse">
    <label for="cam">Betrag (${esc(unit)})</label><div class="inrow"><input id="cam" inputmode="decimal" placeholder="z. B. 0.5"><button type="button" class="alt sm" id="call" ${can ? '' : 'disabled'}>Alles</button></div>
    <label for="cfee">Gebühr (sat/vByte)</label><div class="inrow"><input id="cfee" inputmode="decimal" value=""><button type="button" class="link hidden" id="cfeeuse">Vorschlag übernehmen</button></div>
    <p class="muted small feebox" id="cfeehint">Lade Gebührenstand …</p>
    <div class="row"><button type="button" id="csend" ${can ? '' : 'disabled'}>Weiter</button></div>
    ${can ? '' : `<p class="muted small">${a && !a.ready && a.confirmed ? 'Senden geht wieder, sobald der Index höchstens 6 Blöcke zurückliegt.' : 'Senden geht, sobald auf dieser Adresse Guthaben steht.'}</p>`}`;
  let min = 1;
  api(`/api/feehint?chain=${encodeURIComponent(curChain)}`).then((h) => {
    if (!$('#cfee')) return;
    min = h.min || 1;
    if (!$('#cfee').value) $('#cfee').value = String(min).replace('.', ',');
    const sug = h.suggest;
    $('#cfeehint').textContent = `Mindestens ${String(min).replace('.', ',')} sat/vByte.${h.note ? ` ${h.note}` : ''}${sug && sug > min ? ` Vorschlag: ${String(sug).replace('.', ',')} sat/vByte.` : ''}`;
    if (sug && sug > min) { $('#cfeeuse').classList.remove('hidden'); $('#cfeeuse').onclick = () => { $('#cfee').value = String(sug).replace('.', ','); }; }
  }).catch(() => { if ($('#cfeehint')) $('#cfeehint').textContent = 'Kein Gebührenstand – die Mindestgebühr der Kette gilt.'; });
  $('#call').onclick = () => {
    all = !all;
    $('#call').classList.toggle('on', all);
    $('#cam').disabled = all;
    $('#cam').value = all ? 'alles (minus Gebühr)' : '';
  };
  $('#csend').onclick = async () => {
    const box = $('#sendbox'), to = $('#cto').value.trim(), amount = $('#cam').value.trim().replace(',', '.');
    const rate = Number(($('#cfee').value || String(min)).trim().replace(',', '.'));
    if (!to) return msg(box, 'Bitte eine Adresse eingeben.');
    if (!all && (!/^\d*\.?\d{0,8}$/.test(amount || 'x') || !Number(amount))) return msg(box, 'Bitte einen Betrag eingeben (Punkt oder Komma, höchstens 8 Nachkommastellen) – oder „Alles“.');
    if (!(rate > 0)) return msg(box, 'Bitte eine Gebühr in sat/vByte eingeben.');
    if (rate < min) return msg(box, `Die Gebühr muss mindestens ${String(min).replace('.', ',')} sat/vByte sein (sonst nimmt der Knoten sie nicht).`);
    busyNow = true; busy($('#csend'), true);
    try {
      if (!await unlock(box, 'Zum Senden brauche ich dein Passwort (es signiert die Transaktion):')) return;
      msg(box, 'Baue die Transaktion …', 'wait');
      const from = curAddr().address, type = curType(), c = cp();
      const key = W.keyFor(acct.words, c, type);
      if (W.addressOf(c, type, key) !== from) throw new Error('Diese Adresse passt nicht zu deinen Wörtern – nichts gesendet.');
      // Gebuehr ohne Schaetzung (User 2026-12-01): 1. Durchlauf ohne Gebuehr bauen und signieren, die echte Groesse in vByte
      // ablesen; Gebuehr = vByte x Satz + 1 sat; 2. Durchlauf mit dieser Gebuehr neu bauen und signieren. Aendert sich die
      // Groesse dabei (z. B. Wechselgeld faellt weg), wird noch einmal gemessen. Erst die fertige sieht der Nutzer.
      const build = (fee) => api('/api/chainpay', all ? { chain: curChain, from, to, all: true, fee } : { chain: curChain, from, to, amount, fee });
      let fee = 0, offer, signed;
      for (let n = 0; n < 5; n++) {
        offer = await build(fee);
        signed = W.signMeasured(offer.tx, key, offer.kind);
        const want = Math.ceil(signed.vsize * rate) + 1;
        if (fee >= want) break;
        fee = want;
      }
      msg(box, '', 'muted');
      const paid = offer.tx.outputs[0].value, total = paid + offer.tx.fee;
      const eff = (offer.tx.fee / signed.vsize).toFixed(2).replace('.', ',');
      const ok = await confirmCard(box, `${offer.all ? 'Alles: ' : ''}${pep(paid)} ${offer.unit} an ${to} senden?`,
        [['Kette', name], ['Von', `${from} (${W.TYPE_NAMES[type]})`], ['Betrag', `${pep(paid)} ${offer.unit}`],
          ['Größe', `${signed.vsize} vByte`], ['Gebühr', `${pep(offer.tx.fee)} ${offer.unit} (${signed.vsize} × ${String(rate).replace('.', ',')} + 1 sat = ${eff} sat/vByte)`],
          ['Zusammen', `${pep(total)} ${offer.unit}`], ...(offer.all ? [['Danach', 'die Adresse ist leer']] : [])],
        'Senden', offer.testnet ? '' : `ECHTES GELD auf ${name}. Eine Zahlung lässt sich nicht zurückholen – prüfe die Adresse genau.`);
      if (!ok) { msg(box, 'Abgebrochen.', 'muted'); return; }
      const r = await api('/api/chainsend', { offer: offer.offer, hex: signed.hex });
      toast(`Gesendet: ${pep(paid)} ${offer.unit} (${String(r.txid).slice(0, 12)}…) – kommt mit dem nächsten Block an.`);
      $('#cto').value = ''; if (all) $('#call').click(); else $('#cam').value = '';
      setTimeout(() => { if (area() === 'wallet' && !busyNow) loadWallets(); }, 5000);
    } catch (e) { msg(box, e.message); toast(e.message, 'err'); } finally { busyNow = false; busy($('#csend'), false); }
  };
}

// @name-Pruefung beim Tippen: "@bob gefunden ✓"
let toTimer = null;
function checkTo() {
  const el = $('#ptom'), v = $('#pto')?.value.trim();
  if (!el) return;
  clearTimeout(toTimer);
  if (!v) { el.textContent = ''; return; }
  if (looksAddr(v)) { el.className = 'msg muted small'; el.textContent = 'Adresse – wird beim Senden geprüft.'; return; }
  toTimer = setTimeout(async () => {
    const tag = clean(v);
    try {
      const k = await api(`/api/key?to=${encodeURIComponent(tag)}`);
      if ($('#pto')?.value.trim() !== v) return;
      if (k.error) { el.className = 'msg err small'; el.textContent = k.error; return; }
      el.className = 'msg ok small'; el.textContent = `@${k.tag || tag} gefunden ✓ · ${String(k.address).slice(0, 12)}…`;
    } catch (e) { el.className = 'msg err small'; el.textContent = e.message; }
  }, 350);
}

let sendInsc = null;   // {id, name}: statt Coins eine eigene Inschrift senden
function sendFormTest() {
  const bal = me.confirmed + me.unconfirmed;
  $('#sendform').innerHTML = `<p class="muted" id="sendwhat">Coins an einen @name oder eine Pepecoin-Testnet-Adresse.</p>
      <label for="pto">An</label><input id="pto" autocapitalize="none" spellcheck="false" placeholder="@name oder Adresse">
      <p class="msg muted small" id="ptom"></p>
      <div id="amt"><label for="pam">Betrag (tPEP)</label><input id="pam" inputmode="decimal" placeholder="z. B. 0.5"></div>
      <div class="row"><button type="button" id="psend" ${bal > 0 ? '' : 'disabled'}>Weiter</button><button type="button" class="alt hidden" id="pcancel">Doch Coins senden</button></div>
      ${bal > 0 ? '' : '<p class="muted small">Senden geht, sobald du Guthaben hast – siehe „Erste Schritte“.</p>'}`;
  sendForm();
}
function sendForm() {
  const box = $('#sendbox');
  $('#amt').classList.toggle('hidden', !!sendInsc);
  $('#pcancel').classList.toggle('hidden', !sendInsc);
  $('#sendwhat').textContent = sendInsc ? `Inschrift „${sendInsc.name}“ weitergeben – sie gehört danach dem Empfänger.` : 'Coins an einen @name oder eine Pepecoin-Testnet-Adresse.';
  $('#pcancel').onclick = () => { sendInsc = null; sendForm(); };
  $('#pto').oninput = checkTo;
  $('#psend').onclick = async () => {
    const to = $('#pto').value.trim(), amount = $('#pam').value.trim().replace(',', '.');
    if (!to) return msg(box, 'Bitte einen Empfänger eingeben.');
    if (!sendInsc && !/^\d*\.?\d{0,8}$/.test(amount || 'x')) return msg(box, 'Bitte einen Betrag eingeben (Punkt oder Komma, höchstens 8 Nachkommastellen).');
    busyNow = true; busy($('#psend'), true);
    try {
      if (!await unlock(box, 'Zum Senden brauche ich dein Passwort (es signiert die Transaktion):')) return;
      msg(box, 'Baue die Transaktion …', 'wait');
      const offer = await api('/api/pay', sendInsc ? { to, inscription: sendInsc.id } : { to, amount });
      const whom = offer.to_tag ? `@${offer.to_tag}` : offer.to;
      const what = sendInsc ? `Inschrift „${sendInsc.name}“ an ${whom} senden?` : `${pep(offer.sats)} tPEP an ${whom} senden?`;
      msg(box, '', 'muted');
      const r = await signAndSend(box, offer, what, sendInsc ? [['Inschrift', sendInsc.name]] : [['Betrag', `${pep(offer.sats)} tPEP`]]);
      if (!r) return;
      msg(box, '', 'muted');
      toast(`Gesendet an ${whom} – kommt mit dem nächsten Block an.`);
      $('#pto').value = ''; $('#pam').value = ''; $('#ptom').textContent = ''; sendInsc = null; sendForm();
      setTimeout(() => { if (area() === 'wallet' && !busyNow) home(); }, 4000);
    } catch (e) { msg(box, e.message); toast(e.message, 'err'); } finally { busyNow = false; busy($('#psend'), false); }
  };
}

let histRows = null, histNote = '';
async function loadHistory() {
  const el = $('#hist');
  let h;
  try { h = await api('/api/history'); } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  // nach Blockhoehe (Gesendetes bekommt sie aus den Bestaetigungen), unbestaetigt zuerst, sonst nach Zeitpunkt
  const key = (r) => (r.confirmations === 0 ? Infinity : r.height ?? -1);
  histRows = [...h.rows].sort((a, b) => key(b) - key(a) || (b.at || 0) - (a.at || 0));
  histNote = h.note || '';
  lastBlock = Math.max(lastBlock, ...histRows.map((r) => Number(r.height) || 0));
  ticker();
  drawHistory();
}
function drawHistory() {
  const el = $('#hist');
  if (!el || !histRows) return;
  if (!histRows.length) {
    el.innerHTML = `<div class="empty"><p>Noch nichts passiert.</p><p class="muted">${me.faucet ? 'Gib deine Adresse oder deinen @name weiter, dann kommt hier der erste Eingang an.' : 'Hol dir das Startguthaben (links, „Erste Schritte“) oder gib deine Adresse weiter.'}</p>
      <div class="row"><button type="button" class="alt" id="hcopy">Adresse kopieren</button></div></div>`;
    $('#hcopy').onclick = (e) => copy(me.address, e.target);
    return;
  }
  const rows = histRows.filter((r) => histFilter === 'all' || (histFilter === 'out') === (r.dir === 'out'));
  if (!rows.length) { el.innerHTML = `<p class="muted">${histFilter === 'in' ? 'Noch kein Eingang.' : 'Noch nichts gesendet.'}</p>`; return; }
  el.innerHTML = `<div class="list log">${rows.slice(0, 80).map((r) => {
    const out = r.dir === 'out';
    const who = out ? (r.to_tag ? `an @${r.to_tag}` : r.to ? `an ${r.to.slice(0, 10)}…` : '') : '';
    const state = r.confirmations === 0 ? '<span class="tag wait">unbestätigt</span>' : '';
    const when = r.at ? new Date(r.at * 1000).toLocaleString('de-DE') : r.height ? `Block ${r.height}` : '';
    const amount = out ? (r.inscription ? 'Inschrift' : r.sats ? `−${pep(r.sats + (r.fee || 0))}` : `−${pep(r.fee || 0)}`) : `+${pep(r.sats)}`;
    return `<div class="li"><div><b>${esc(r.kind)}</b> ${esc(who)} ${state}<div class="muted small"><span class="mono">${esc(when)}</span> · <span class="mono">${esc(String(r.txid).slice(0, 16))}…</span></div></div>
      <div class="amt ${out ? 'neg' : 'pos'}">${esc(amount)}</div></div>`;
  }).join('')}</div><p class="muted small">${esc(histNote)}${rows.some((r) => r.dir === 'out' && r.sats) ? ' Bei Gesendetem ist die Gebühr eingerechnet.' : ''}</p>`;
}

async function inscriptions() {
  const el = $('#insc');
  let list;
  try { list = await api(`/r/inscriptions/${encodeURIComponent(me.address)}?limit=200`); } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; stat(2, '–'); return; }
  if (!el.isConnected) return;
  stat(2, String(list.length));
  if (!list.length) {
    el.innerHTML = '<div class="empty"><p>Deine Sammlung ist noch leer.</p><p class="muted">Apps können dir Inschriften geben – schau bei den Apps vorbei.</p><div class="row"><button type="button" class="alt" id="toapps">Zu den Apps</button></div></div>';
    $('#toapps').onclick = () => { location.hash = 'apps'; };
    return;
  }
  el.innerHTML = `<div class="grid">${list.map((i) => {
    const name = (i.json && typeof i.json.name === 'string' && i.json.name) || `#${i.number}`;
    const img = /^image\//.test(i.contenttype || '') ? `<img src="/content/${esc(i.id)}" alt="" loading="lazy">` : `<div class="ph">${esc((i.contenttype || '?').split(/[/;]/)[1] || '?')}</div>`;
    return `<div class="card">${img}<div class="ct"><b>${esc(name)}</b><div class="muted small">#${esc(i.number)} · ${esc(i.contenttype || '')}</div>
      <div class="row tight"><a class="btnlink" href="/content/${esc(i.id)}" target="_blank" rel="noopener">Ansehen</a><button type="button" class="link give" data-id="${esc(i.id)}" data-name="${esc(name)}">Weitergeben</button></div></div></div>`;
  }).join('')}</div><p class="muted small">${list.length} Inschrift${list.length === 1 ? '' : 'en'} auf dem Pepecoin-Testnet.</p>`;
  el.querySelectorAll('.give').forEach((b) => {
    b.onclick = () => { sendInsc = { id: b.dataset.id, name: b.dataset.name }; sendForm(); showPanel('R'); $('#sendbox').scrollIntoView({ behavior: 'smooth' }); $('#pto').focus(); };
  });
}

// ------------------------------------------------------------------ D: Apps (auch fuer Gaeste) – Suche/Filter/Zuletzt · Karten · Details
let appsCache = null;
let appFilter = 'all', appQuery = '', appSel = null;
async function loadApps() { if (!appsCache) appsCache = (await api('/api/apps')).apps || []; return appsCache; }
const appKey = (a) => String(a.card || a.url || a.name);
const openUrl = (a) => esc(a.url || `/app/?id=${a.card}`);
// Bild einer App (cover fuer Karten, icon fuer kleine Stellen; vom Admin aus der App-Karte), sonst die Initialen
const art = (a, want) => { const src = want === 'cover' ? a.cover || a.icon : a.icon || a.cover; return src ? `<div class="ph img"><img src="${esc(src)}" alt="" loading="lazy"></div>` : `<div class="ph">${esc(initials(a))}</div>`; };
const initials = (a) => String(a.name || '?').replace(/[^\p{L}\p{N}]+/gu, ' ').trim().split(' ').map((w) => w[0]).join('').slice(0, 2).toUpperCase() || '?';
// zuletzt geoeffnet: nur in diesem Browser gemerkt
function recent(k) { const l = store.get('arcade-recent-apps', []).filter((x) => x !== k); l.unshift(k); store.set('arcade-recent-apps', l.slice(0, 5)); }

async function appsArea() {
  layout('apps', ['Suche', 'Apps', 'Details'], 'M');
  P.L.innerHTML = `<div class="box"><h2>Suchen</h2>
      <input id="aq" type="search" placeholder="Name oder Beschreibung" value="${esc(appQuery)}" aria-label="Apps suchen">
      <div class="chips" id="af"><button type="button" data-f="all">Alle</button><button type="button" data-f="wallet">Mit Wallet</button><button type="button" data-f="box">Auf der Box</button></div></div>
    <div class="box"><h2>Zuletzt geöffnet</h2><div id="recent"><p class="muted small">Lade …</p></div></div>
    <div class="box"><p class="muted small">${me ? 'Du spielst als @name. ' : 'Spielen geht auch ohne Konto – als Gast. '}Eine App sieht deine Wallet erst, wenn du zustimmst; Senden fragt trotzdem jedes Mal.</p></div>`;
  P.M.innerHTML = '<div class="box"><h2>Apps</h2><div id="applist"><p class="muted">Lade …</p></div></div>';
  P.R.innerHTML = '<div class="box" id="appinfo"><h2>Details</h2><p class="muted">Wähle eine App aus.</p></div>';
  let apps, given = {};
  try { apps = await loadApps(); } catch (e) { $('#applist').innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (me) { try { given = (await api('/api/access')).wallet || {}; } catch { /* ohne Freigaben */ } }
  ticker();
  stats([['Apps', String(apps.length), ''], ['Mit Wallet', String(apps.filter((a) => a.wallet).length), ''], ['Von dir freigegeben', me ? String(Object.keys(given).length) : '–', '']]);
  const draw = () => {
    const q = appQuery.toLowerCase();
    const shown = apps.filter((a) => (appFilter === 'all' || (appFilter === 'wallet' ? a.wallet : !a.card))
      && (!q || `${a.name} ${a.about || ''} ${a.by || ''}`.toLowerCase().includes(q)));
    if (!apps.length) { $('#applist').innerHTML = '<div class="empty"><p>Gerade ist keine App eingeschaltet.</p><p class="muted">Schau später wieder vorbei.</p></div>'; return; }
    if (!shown.length) { $('#applist').innerHTML = '<p class="muted">Keine App passt zur Suche.</p>'; return; }
    $('#applist').innerHTML = `<div class="grid apps big" data-keys>${shown.map((a) => `<button type="button" class="card appcard ${appSel === a ? 'on' : ''}" data-k="${esc(appKey(a))}">${art(a, 'cover')}
        <div class="ct"><b>${esc(a.name)}</b><div class="muted small">${a.by ? `von @${esc(a.by)}` : !a.card ? 'läuft auf der Box' : '&nbsp;'}</div>
        <p class="desc">${esc(String(a.about || '').slice(0, 110)) || '<span class="muted">Keine Beschreibung.</span>'}</p></div></button>`).join('')}</div>`;
    $('#applist').querySelectorAll('.appcard').forEach((c) => {
      const a = apps.find((x) => appKey(x) === c.dataset.k);
      c.onclick = () => { info(a); if (matchMedia('(max-width:700px)').matches) showPanel('R'); };
      c.ondblclick = () => { recent(appKey(a)); location.href = a.url || `/app/?id=${a.card}`; };
      c.onkeydown = (e) => { if (e.key === 'Enter' && e.shiftKey) { e.preventDefault(); c.ondblclick(); } };
    });
  };
  const drawRecent = () => {
    const keys = store.get('arcade-recent-apps', []);
    const list = keys.map((k) => apps.find((a) => appKey(a) === k)).filter(Boolean);
    $('#recent').innerHTML = list.length
      ? `<div class="list">${list.map((a) => `<button type="button" class="li conv rec" data-k="${esc(appKey(a))}"><span><b>${esc(a.name)}</b></span><span class="tag">öffnen</span></button>`).join('')}</div>`
      : '<p class="muted small">Noch keine – öffne eine App, dann steht sie hier (nur in diesem Browser gemerkt).</p>';
    $('#recent').querySelectorAll('.rec').forEach((b) => { b.onclick = () => info(apps.find((a) => appKey(a) === b.dataset.k)); });
  };
  const info = (a) => {
    appSel = a;
    const k = a.card && given[a.card];
    $('#appinfo').innerHTML = `<div class="apphead"><h2>${esc(a.name)}</h2>${a.version ? `<span class="muted small">v${esc(a.version)}</span>` : ''}</div>
      <div class="appart">${a.cover || a.icon ? `<img src="${esc(a.cover || a.icon)}" alt="">` : `<span>${esc(initials(a))}</span>`}</div>
      ${a.by ? `<p class="muted small">von @${esc(a.by)}</p>` : !a.card ? '<p class="muted small">läuft hier auf der Box</p>' : ''}
      <p class="about">${esc(String(a.about || '').slice(0, 600)) || '<span class="muted">Keine Beschreibung.</span>'}</p>
      <div class="row"><a class="btn wide" id="openapp" href="${openUrl(a)}">Öffnen</a></div>
      ${me && a.card ? `<div class="kv access"><b>Wallet</b><span>${k ? `Diese App sieht deine Wallet <span class="tag ok">ja</span> <button type="button" class="link" id="revoke">zurücknehmen</button>` : `Diese App sieht deine Wallet <span class="tag">nein</span>${a.wallet ? '<br><span class="muted small">Sie fragt danach, wenn du sie öffnest.</span>' : ''}`}</span></div>`
        : a.wallet ? '<p class="muted small">Kann nach deiner Wallet fragen – erst wenn du zustimmst.</p>' : ''}`;
    $('#openapp').onclick = () => recent(appKey(a));
    if ($('#revoke')) $('#revoke').onclick = async () => {
      try { await api(`/api/access/${a.card}`, { wallet: false }); delete given[a.card]; toast(`${a.name} sieht deine Wallet nicht mehr.`); stat(2, String(Object.keys(given).length)); info(a); } catch (e) { toast(e.message, 'err'); }
    };
    $('#applist').querySelectorAll('.appcard').forEach((c) => c.classList.toggle('on', c.dataset.k === appKey(a)));
  };
  $('#aq').oninput = () => { appQuery = $('#aq').value; draw(); };
  $('#af').querySelectorAll('button').forEach((b) => {
    b.classList.toggle('on', b.dataset.f === appFilter);
    b.onclick = () => { appFilter = b.dataset.f; $('#af').querySelectorAll('button').forEach((x) => x.classList.toggle('on', x === b)); draw(); };
  });
  draw();
  drawRecent();
  if (apps.length) info(apps.find((a) => appSel && appKey(a) === appKey(appSel)) || apps[0]);
}

// ------------------------------------------------------------------ E: Arcade – Konto · Freigaben + Diese Arcade · Sicherheit
async function arcadeArea() {
  layout('arcade', ['Konto', 'Freigaben', 'Sicherheit'], 'M');
  const held = me.held;
  const src = me.source === 'here' ? 'hier angelegt' : me.source === 'words' ? 'mit den 12 Wörtern hierher geholt' : me.source ? `übernommen von ${me.source}` : '–';
  P.L.innerHTML = `<div class="box"><h2>Konto</h2>
      <div class="kv"><b>@name</b><span>${held ? `@${esc(held)} <span class="tag ok">auf der Chain</span>` : me.pending ? `@${esc(me.pending.tag)} <span class="tag wait">wird beansprucht</span>` : `@${esc(me.tag)} <span class="tag">noch nicht beansprucht</span>`}</span>
      <b>Adresse</b><span class="mono small brk">${esc(me.address)}</span>
      <b>Konto</b><span>${esc(src)}</span>
      <b>Anmeldung</b><span class="mono small brk">${esc(me.pubkey.slice(0, 16))}…</span>
      <b>Messenger</b><span>${me.msgkey ? `Schlüssel veröffentlicht (Block ${esc(me.msgkey.height)})` : 'noch nicht eingeschaltet'}</span></div>
      <p class="muted small">Dein Konto sind deine 12 Wörter. Die Box bewahrt nur sie auf, mit deinem Passwort verschlüsselt – damit du dich mit @name und Passwort anmelden kannst, auf jedem Gerät und auch in anderen Arcades. Öffnen kann die Box sie nicht.</p></div>`;
  P.M.innerHTML = `<div class="box" id="accbox"><h2>Wallet-Freigaben</h2><p class="muted">Apps, denen du deine Wallet zeigst (Adresse, Guthaben, Inschriften). Senden fragt trotzdem jedes Mal.</p><div id="acc"><p class="muted">Lade …</p></div></div>
    <div class="box"><h2>Diese Arcade</h2>
      <div class="kv"><b>Adresse</b><span class="mono">${esc(location.host)}</span>
      <b>System</b><span>ArcadeOS</span>
      <b>Netz</b><span>Pepecoin-Testnet · geliehen über das Arcade-Mesh, jeder Block hier geprüft</span>
      <b>Apps</b><span id="arcapps">…</span></div></div>`;
  P.R.innerHTML = `<div class="box" id="pwbox"><h2>Passwort ändern</h2>
      <p class="muted">Dein Wallet wird hier im Browser mit dem neuen Passwort neu verschlüsselt. Die 12 Wörter bleiben gleich.</p>
      <label for="opw">Jetziges Passwort</label><input id="opw" type="password" autocomplete="current-password">
      <label for="npw">Neues Passwort (mindestens ${C.MIN_PASSWORD} Zeichen)</label><input id="npw" type="password" autocomplete="new-password">
      <label for="npw2">Neues Passwort wiederholen</label><input id="npw2" type="password" autocomplete="new-password">
      <div class="row"><button type="button" id="pwgo">Passwort ändern</button></div>
      <p class="muted small">Passwort vergessen? Abmelden, dann „Passwort vergessen?“ – mit den 12 Wörtern.</p></div>
    <div class="box" id="wordsbox"><h2>Deine 12 Wörter</h2><p class="muted">Nur nach deinem Passwort, und nur hier im Browser. Achte darauf, dass niemand mitliest.</p>
      <div class="row"><button type="button" class="alt" id="showw">12 Wörter anzeigen</button></div></div>
    <div class="box"><h2>Abmelden</h2><p class="muted">Beendet die Sitzung auf der Box und vergisst die Schlüssel in diesem Browser.</p><div class="row"><button type="button" class="alt" id="out">Abmelden</button></div></div>`;
  stats([['Konto', me.source === 'here' ? 'hier angelegt' : me.source === 'words' ? 'aus 12 Wörtern' : me.source ? 'übernommen' : '–', ''], ['@name', held ? 'auf der Chain' : me.pending ? 'läuft' : 'offen', ''], ['Freigaben', '…', '']]);
  $('#out').onclick = logout;
  $('#pwgo').onclick = changePassword;
  $('#showw').onclick = showWords;
  loadApps().then((a) => { if ($('#arcapps')) $('#arcapps').textContent = `${a.length} freigeschaltet`; ticker(); }).catch(() => {});
  access();
}

// "12 Woerter anzeigen" nur nach dem Passwort (auch wenn das Konto schon entsperrt ist)
async function showWords() {
  const box = $('#wordsbox');
  const pw = await askPassword(box, 'Passwort, um deine 12 Wörter zu zeigen:');
  if (!pw) return;
  try {
    msg(box, 'Öffne …', 'wait');
    const w = await api(`/signin/${encodeURIComponent(me.tag)}`);
    let words;
    try { words = await C.arcadeOpen(w.blob, pw); } catch { throw new Error('Das Passwort stimmt nicht.'); }
    msg(box, '', 'muted');
    box.querySelector('.shown')?.remove();
    const d = document.createElement('div');
    d.className = 'shown warnbox';
    d.innerHTML = `<div class="words">${words.split(' ').map((x) => `<span>${esc(x)}</span>`).join('')}</div><div class="row"><button type="button" class="alt" id="hidew">Wieder verbergen</button></div>`;
    box.appendChild(d);
    const hide = () => d.remove();
    $('#hidew').onclick = hide;
    setTimeout(hide, 120000);   // spaetestens nach 2 Minuten wieder weg
  } catch (e) { msg(box, e.message); }
}

async function changePassword() {
  const box = $('#pwbox'), old = $('#opw').value, pw = $('#npw').value;
  if (!old) return msg(box, 'Bitte dein jetziges Passwort eingeben.');
  if ([...pw].length < C.MIN_PASSWORD) return msg(box, `Das neue Passwort braucht mindestens ${C.MIN_PASSWORD} Zeichen.`);
  if (pw !== $('#npw2').value) return msg(box, 'Die neuen Passwörter sind nicht gleich.');
  busyNow = true; busy($('#pwgo'), true);
  try {
    msg(box, 'Öffne dein Wallet mit dem jetzigen Passwort …', 'wait');
    const w = await api(`/signin/${encodeURIComponent(me.tag)}`);
    let words;
    try { words = await C.arcadeOpen(w.blob, old); } catch { throw new Error('Das jetzige Passwort stimmt nicht.'); }
    const a = C.fullAccount(words);
    if (a.login.pubkey !== me.pubkey) throw new Error('Dieses Wallet passt nicht zu deinem Konto.');
    msg(box, 'Verschlüssle neu (ein paar Sekunden) …', 'wait');
    const blob = await C.arcadeSeal(a.words, pw);
    if (await C.arcadeOpen(blob, pw) !== a.words) throw new Error('Verschlüsseln fehlgeschlagen.');
    const ch = await api('/api/challenge');
    await api('/api/password', { blob, nonce: ch.nonce, sig: C.signLogin(a.login.secret, ch.message) });
    acct = a;
    $('#opw').value = $('#npw').value = $('#npw2').value = '';
    msg(box, '', 'muted');
    toast('Passwort geändert – ab jetzt meldest du dich mit dem neuen an.');
  } catch (e) { msg(box, e.message); } finally { busyNow = false; busy($('#pwgo'), false); }
}

async function access() {
  const el = $('#acc');
  let given, apps = [];
  try { given = (await api('/api/access')).wallet || {}; } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; stat(2, '–'); return; }
  try { apps = await loadApps(); } catch { /* Namen fehlen dann */ }
  const cards = Object.keys(given);
  stat(2, String(cards.length));
  if (!cards.length) { el.innerHTML = '<div class="empty"><p class="muted">Keine App sieht deine Wallet. Fragt eine App danach, entscheidest du beim Öffnen.</p></div>'; return; }
  el.innerHTML = `<div class="list">${cards.map((c) => {
    const a = apps.find((x) => x.card === c);
    return `<div class="li"><div><b>${esc(a ? a.name : `App ${c.slice(0, 12)}…`)}</b>${a ? '' : ' <span class="tag">nicht mehr angeboten</span>'}<div class="muted small">erlaubt am ${esc(new Date(given[c] * 1000).toLocaleString('de-DE'))}</div></div>
      <button type="button" class="alt rv" data-c="${esc(c)}">Zurücknehmen</button></div>`;
  }).join('')}</div>`;
  el.querySelectorAll('.rv').forEach((b) => {
    b.onclick = async () => {
      busy(b, true);
      try { await api(`/api/access/${b.dataset.c}`, { wallet: false }); toast('Freigabe zurückgenommen.'); access(); } catch (e) { msg($('#accbox'), e.message); busy(b, false); }
    };
  });
}

async function logout() {
  await api('/api/logout', {}).catch(() => {});
  acct = null; me = null; forgetKeys(); inbox = { next: 0, mine: [], keys: {}, seen: new Set() };
  sentMem.length = 0; unread = 0; conv = null; unseen.clear();
  try { window.history.replaceState(null, '', location.pathname); } catch { /* egal */ }
  toast('Abgemeldet.');
  start();
}

// Nach dem Neuladen sind die Schluessel weg (nur die Sitzung bleibt): einmal mit dem Passwort entsperren
async function unlock(box, why = 'Zum Signieren brauche ich dein Passwort noch einmal:') {
  if (acct) return true;
  const pw = await askPassword(box, why);
  if (!pw) return false;
  try {
    msg(box, 'Entsperre …', 'wait');
    const m = await api('/api/me');
    const w = await api(`/signin/${encodeURIComponent(m.tag)}`);
    acct = C.fullAccount(await C.arcadeOpen(w.blob, pw));
    msg(box, '', 'muted');
    return true;
  } catch (e) { msg(box, e.message); return false; }
}

// Angebot der Box pruefen lassen, in der eigenen Karte bestaetigen, signieren, senden.
// Kosten = alles, was nicht an uns zurueckgeht.
async function signAndSend(box, offer, what, lines = [], note = '') {
  const own = offer.tx.inputs[0].script;
  const spent = offer.tx.inputs.reduce((a, i) => a + i.amount, 0) - offer.tx.outputs.filter((o) => o.script === own).reduce((a, o) => a + o.value, 0);
  const rows = [...lines, ['Gebühr', `${pep(offer.tx.fee)} tPEP`], ['Zusammen', `${pep(spent)} tPEP (Testnet)`]];
  if (note) rows.push(['Hinweis', note]);
  if (!await confirmCard(box, what, rows)) { msg(box, 'Abgebrochen.', 'muted'); return null; }
  const hex = C.signTx(offer.tx, acct);
  return api('/api/send', { offer: offer.offer, hex });
}

async function claim(tag, btn) {
  const box = btn.closest('.box');
  if (!await unlock(box)) return;
  busy(btn, true);
  try {
    msg(box, 'Baue die Transaktion …', 'wait');
    const offer = await api('/api/claim', { tag });
    msg(box, '', 'muted');
    if (!await confirmCard(box, `@${offer.tag} beanspruchen?`, [['Gebühr', `${pep(offer.tx.fee)} tPEP (Testnet)`]], 'Beanspruchen')) { busy(btn, false); return msg(box, 'Abgebrochen.', 'muted'); }
    const hex = C.signTx(offer.tx, acct);
    await api('/api/send', { offer: offer.offer, hex });
    toast(`@${offer.tag} wird beansprucht – kommt mit dem nächsten Block.`);
    home();
  } catch (e) { msg(box, e.message); busy(btn, false); }
}

// ------------------------------------------------------------------ C: Nachrichten wie ein Messenger – Unterhaltungen · Chat + Schreiben · Gegenueber
// Nachrichten liegen verschluesselt auf der Pepecoin-Testnet-Chain. Der Browser probiert jede, ob sie an dich geht;
// die Box sieht nie, was drinsteht oder an wen. Gesendetes zeigt die eigene Kopie IN DER CHAIN (an den eigenen Schluessel,
// wie arcade-v1); weder die Box noch der Browser speichern Kopien (User 2026-12-01). Alte Browser-Kopien werden geloescht.
try { Object.keys(localStorage).filter((k) => k.startsWith('arcade-sent:')).forEach((k) => localStorage.removeItem(k)); } catch { /* egal */ }
// Nur der Messenger-Schluessel wird im Browser gemerkt (Lesen ohne Passwort). Coins ausgeben braucht weiter das Passwort.
const msgKeyName = (a) => `arcade-msgkey:${a}`;
function msgKey(m) {
  if (acct) {
    try { localStorage.setItem(msgKeyName(m.address), JSON.stringify({ secret: C.bytesToHex(acct.msg.secret), pubkey: acct.msg.pubkey })); } catch { /* egal */ }
    return acct.msg;
  }
  try {
    const k = JSON.parse(localStorage.getItem(msgKeyName(m.address)) || 'null');
    return k && { secret: C.hexToBytes(k.secret), pubkey: k.pubkey };
  } catch { return null; }
}
function forgetKeys() { try { Object.keys(localStorage).filter((k) => k.startsWith('arcade-msgkey:') || k.startsWith('arcade-main:') || k.startsWith('arcade-addrs:')).forEach((k) => localStorage.removeItem(k)); } catch { /* egal */ } }
// Gerade Gesendetes, nur in diesem Tab und nur bis seine Ketten-Kopie im Block ist (nirgends gespeichert)
const sentMem = [];
function sentList() {
  const have = new Set(inbox.mine.filter((x) => x.own).map((x) => x.txid));
  return sentMem.filter((m) => !(m.copy && have.has(m.copy)));
}
const unseen = new Set();   // txids, die in diesem Tab neu ankamen und noch nicht angesehen wurden
const who = (pub) => { const k = inbox.keys[pub]; return k ? (k.tag ? `@${k.tag}` : (k.name || `${k.address.slice(0, 10)}…`)) : `unbekannt (${pub.slice(0, 8)})`; };
let conv = null;      // gewaehlte Unterhaltung (Name wie in der Liste) oder null = Posteingang (alle)
let convQuery = '';
let composeNew = false;   // "+ Neue Unterhaltung": Mitte zeigt das Schreibfeld mit "An"

function allMessages() {
  return [
    ...inbox.mine.map((x) => ({ in: !x.own, txid: x.txid, who: x.own ? (x.to ? (inbox.keys[x.to] || !x.toAddress ? who(x.to) : `${x.toAddress.slice(0, 10)}…`) : 'Notiz an dich') : who(x.sender), text: x.text, file: x.file, when: `Block ${x.h}`, sort: x.h * 1e13 })),
    ...sentList().map((x) => ({ in: false, txid: x.txid, who: `@${x.to}`, text: x.text, when: 'gerade eben · wartet auf den Block', sort: Infinity })),
  ].sort((a, b) => b.sort - a.sort);
}

async function msgsArea() {
  layout('msgs', ['Unterhaltungen', 'Chat', 'Kontakt'], conv ? 'M' : 'L');
  const bal = me.confirmed + me.unconfirmed;
  const mk = msgKey(me);
  if (!mk) {
    P.L.innerHTML = '<div class="box"><h2>Unterhaltungen</h2><p class="muted">Erst nach dem Öffnen sichtbar.</p></div>';
    P.M.innerHTML = `<div class="box" id="msgbox"><h2>Nachrichten</h2><p class="muted">Zum Lesen brauchst du deinen Schlüssel – der bleibt in deinem Browser.</p><div class="row"><button type="button" id="un">Nachrichten öffnen</button></div></div>`;
    showPanel('M');
    $('#un').onclick = async () => { busyNow = true; const ok = await unlock($('#msgbox'), 'Passwort, um deine Nachrichten zu öffnen:'); busyNow = false; if (ok) msgsArea(); };
    return;
  }
  const mine = mk.pubkey, on = me.msgkey && me.msgkey.pubkey === mine;
  P.L.innerHTML = `<div class="box"><h2>Unterhaltungen</h2>
      <input id="cq" type="search" placeholder="Suchen" value="${esc(convQuery)}" aria-label="Unterhaltungen suchen">
      <div class="row tight"><button type="button" class="alt wide" id="newc">+ Neue Unterhaltung</button></div>
      <div id="convs"><p class="muted">Suche …</p></div></div>`;
  P.M.innerHTML = `<div class="box chatbox"><h2 id="chath">Posteingang</h2><div id="list" class="chat"><p class="muted">Suche deine Nachrichten …</p></div></div>
    <div class="box composer" id="msgbox">
      <div id="towrap"><label for="to">An</label><div class="at"><input id="to" autocapitalize="none" spellcheck="false" placeholder="name"></div><p class="msg muted small" id="tom"></p></div>
      <label for="tx" class="sr">Nachricht</label><textarea id="tx" rows="3" maxlength="7000" placeholder="Nachricht schreiben …"></textarea>
      <div class="row"><button type="button" id="snd" ${bal > 0 ? '' : 'disabled'}>Senden</button><span class="muted small grow">Verschlüsselt auf der Chain; nur der Empfänger kann sie lesen. Kleine Testnet-Gebühr.</span></div>
      ${bal > 0 ? '' : '<p class="muted small">Zum Senden brauchst du etwas Guthaben (Wallet → Erste Schritte).</p>'}</div>`;
  P.R.innerHTML = `<div id="peer"></div>
    <div class="box" id="annbox"><h2>Messenger</h2>${on ? `<p class="msg ok">Eingeschaltet – dein Schlüssel ist veröffentlicht${me.msgkey ? ` (Block ${esc(me.msgkey.height)})` : ''}.</p>`
      : `${me.msgkey ? '<p class="msg wait">Für deine Adresse ist ein anderer Messenger-Schlüssel veröffentlicht (z. B. aus einer anderen Arcade). Nachrichten an den alten kann dieser Browser nicht lesen.</p>'
        : '<p class="muted">Damit man dir schreiben kann, veröffentlichst du einmal deinen Messenger-Schlüssel auf der Chain (kleine Testnet-Gebühr).</p>'}
        <div class="row"><button type="button" id="ann" ${bal > 0 ? '' : 'disabled'}>${me.msgkey ? 'Meinen Schlüssel neu veröffentlichen' : 'Messenger einschalten'}</button></div>`}</div>`;
  $('#to').value = draft.to; $('#tx').value = draft.tx;
  $('#to').oninput = () => { draft.to = $('#to').value; checkMsgTo(); };
  $('#tx').oninput = () => { draft.tx = $('#tx').value; };
  $('#tx').onkeydown = (e) => { if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); $('#snd').click(); } };
  $('#cq').oninput = () => { convQuery = $('#cq').value; showList(me); };
  $('#newc').onclick = () => { conv = null; composeNew = true; showList(me); showPanel('M'); $('#to').value = draft.to = ''; $('#to').focus(); };
  if ($('#ann')) $('#ann').onclick = async () => {
    const box = $('#annbox');
    try {
      if (!await unlock(box)) return;
      msg(box, 'Baue die Transaktion …', 'wait');
      const offer = await api('/api/announce', { pubkey: mine });
      msg(box, '', 'muted');
      if (await signAndSend(box, offer, 'Messenger-Schlüssel veröffentlichen?')) toast('Gesendet – ab dem nächsten Block kann man dir schreiben.');
    } catch (e) { msg(box, e.message); }
  };
  $('#snd').onclick = async () => { busyNow = true; try { await sendNow(); } finally { busyNow = false; } };
  const sendNow = async () => {
    const box = $('#msgbox');
    const to = conv && conv.startsWith('@') && !composeNew ? conv.slice(1) : clean($('#to').value), text = $('#tx').value.trim();
    if (!to) return msg(box, 'An wen? Bitte einen @name eingeben.');
    if (!text) return msg(box, 'Bitte eine Nachricht schreiben.');
    try {
      msg(box, `Suche den Schlüssel von @${to} …`, 'wait');
      const k = await api(`/api/key?to=${encodeURIComponent(to)}`);
      if (k.error) return msg(box, k.error);
      if (!k.pubkey) return msg(box, `@${to} hat noch keinen Messenger-Schlüssel veröffentlicht.`);
      if (!await unlock(box, 'Zum Senden brauche ich dein Passwort (es signiert die Transaktion):')) return;
      const payload = C.arcmSeal(acct.msg, k.pubkey, text);
      const offer = await api('/api/message', { payload, coinpub: acct.pub });
      msg(box, '', 'muted');
      const self = k.pubkey === acct.msg.pubkey;
      const r = await signAndSend(box, offer, `Nachricht an @${k.tag || to} senden?`, [['Länge', `${[...text].length} Zeichen`]],
        self ? '' : 'Dazu kommt deine Kopie in die Chain (wie arcade-v1) – eine zweite kleine Gebühr.');
      if (!r) return;
      msg(box, self ? '' : 'Gesendet – lege deine Kopie in der Chain an …', self ? 'muted' : 'wait');
      let copyId = null;
      // an sich selbst: die Nachricht IST schon die eigene Kopie (wie arcade-v1)
      if (!self) try { copyId = await copyToChain(k, text, offer.tx); } catch (e) { toast(`Gesendet, aber deine Kopie in der Chain ging nicht raus: ${e.message} – als gesendet zeigt sie dir nur dieser Tab.`, 'err'); }
      sentMem.push({ to: k.tag || to, text, txid: r.txid, copy: copyId, at: Date.now() });
      $('#tx').value = ''; draft.tx = '';
      msg(box, '', 'muted');
      toast(copyId || self ? `Gesendet an @${k.tag || to} – kommt mit dem nächsten Block an.` : `Gesendet an @${k.tag || to}.`);
      if (composeNew) { composeNew = false; conv = `@${k.tag || to}`; }
      showList(me);
    } catch (e) { msg(box, e.message); }
  };
  await pollMsgs(me, true);
}

// "An" beim Neuen pruefen: "@bob gefunden ✓" bzw. "hat noch keinen Messenger"
let msgToTimer = null;
function checkMsgTo() {
  const el = $('#tom'), tag = clean($('#to')?.value);
  if (!el) return;
  clearTimeout(msgToTimer);
  if (!tag) { el.textContent = ''; return; }
  msgToTimer = setTimeout(async () => {
    try {
      const k = await api(`/api/key?to=${encodeURIComponent(tag)}`);
      if (clean($('#to')?.value) !== tag) return;
      if (k.error) { el.className = 'msg err small'; el.textContent = k.error; return; }
      el.className = `msg ${k.pubkey ? 'ok' : 'wait'} small`;
      el.textContent = k.pubkey ? `@${k.tag || tag} gefunden ✓` : `@${k.tag || tag} hat den Messenger noch nicht eingeschaltet.`;
    } catch (e) { el.className = 'msg err small'; el.textContent = e.message; }
  }, 350);
}

// Eigene Kopie des Gesendeten in die Chain, wie arcade-v1 (msgsvc::send): an den EIGENEN Schluessel versiegelt, als
// ARCB-Body (content.rs) mit "to" (Schluessel des Empfaengers) und "to_address" - so zeigt jede Arcade sie als gesendet.
// Eine zweite Transaktion: sie darf keine Coins der ersten nehmen; bis die Box die erste im Pool kennt, wird gewartet.
async function copyToChain(k, text, firstTx) {
  const json = new TextEncoder().encode(JSON.stringify({ text, to: k.pubkey, to_address: k.address }));
  if (json.length > 0xffff) throw new Error('zu lang');
  const body = new Uint8Array(8 + json.length);
  body.set([1, 0x41, 0x52, 0x43, 0x42, 1, json.length >> 8, json.length & 0xff]);
  body.set(json, 8);
  const payload = C.arcmSeal(acct.msg, acct.msg.pubkey, body);
  const used = new Set(firstTx.inputs.map((i) => `${i.txid}:${i.vout}`));
  for (let n = 0; n < 20; n++) {
    const offer = await api('/api/message', { payload, coinpub: acct.pub });
    if (!offer.tx.inputs.some((i) => used.has(`${i.txid}:${i.vout}`))) {
      const r = await api('/api/send', { offer: offer.offer, hex: C.signTx(offer.tx, acct) });
      return r.txid;
    }
    await new Promise((res) => setTimeout(res, 3000));
  }
  throw new Error('die Box kennt die erste Transaktion nach 60 s noch nicht');
}

// Neue Nachrichten holen und probieren (auch in den anderen Bereichen, fuer die Zahl am Reiter)
async function pollMsgs(m, draw = false) {
  const mk = msgKey(m);
  if (!mk) return;
  const first = inbox.next === 0;
  let fresh = 0;
  try {
    const r = await api(`/api/msgs?from=${inbox.next}`);
    for (const k of r.keys) inbox.keys[k.pubkey] = k;
    for (const it of r.items) {
      if (inbox.seen.has(it.txid)) continue;
      inbox.seen.add(it.txid);
      const x = C.arcmOpen(mk, it.p);
      // vom eigenen Schluessel: die Kopie von etwas, das wir (auf irgendeiner Arcade) gesendet haben - ausgehend, nicht neu
      if (x && !x.forged) {
        const own = x.sender === mk.pubkey;
        inbox.mine.push({ ...x, own, h: it.h, txid: it.txid });
        draw = true;
        if (!own && !first) { fresh++; unseen.add(it.txid); }
      }
    }
    inbox.next = r.next;
  } catch (e) { if ($('#list')) $('#list').innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (fresh) {
    if (area() !== 'msgs') {
      unread += fresh;
      const b = $('#modes button[data-a="msgs"]');
      if (b) b.innerHTML = `Nachrichten <span class="badge">${unread}</span>`;
    }
    toast(fresh === 1 ? 'Neue Nachricht' : `${fresh} neue Nachrichten`);
  }
  if (draw && $('#list')) showList(m);
}

// Einladungen in Gruppen (dogecoin-arcade group.py) kommen als "arcade-group/1" + JSON mit dem Gruppen-Geheimnis:
// nicht roh zeigen, nur wer einlaedt und wohin. Gruppen selbst kommen spaeter.
function shown(text) {
  const m = /^\u0000?arcade-group(-left)?\/1\s*\n([\s\S]*)$/.exec(text || '');
  if (!m) return String(text || '').replace(/[\u0000-\u0008\u000b-\u001f]/g, '');
  let g = {};
  try { g = JSON.parse(m[2]); } catch { /* unlesbar */ }
  const name = String(g.name || '?').slice(0, 60);
  if (m[1]) return `hat die Gruppe „${name}“ verlassen.`;
  return `Einladung in die Gruppe „${name}“ (${(g.members || []).length} Mitglieder) – Gruppen kann diese Arcade noch nicht öffnen.`;
}

function showList(m) {
  const el = $('#list');
  if (!el) return;
  const all = allMessages();
  // Unterhaltungen links: je Gegenueber, neueste zuerst, ungelesene markiert, Suche
  const byWho = new Map();
  for (const r of all) { const c = byWho.get(r.who) || { n: 0, last: r, unseen: 0 }; c.n++; if (unseen.has(r.txid)) c.unseen++; byWho.set(r.who, c); }
  if (conv) for (const r of all) if (r.who === conv) unseen.delete(r.txid);   // angesehen
  const cv = $('#convs');
  if (cv) {
    const q = convQuery.trim().toLowerCase();
    const list = [...byWho].filter(([w, c]) => !q || w.toLowerCase().includes(q) || shown(c.last.text).toLowerCase().includes(q));
    cv.innerHTML = byWho.size
      ? `<div class="list convs" data-keys><button type="button" class="li conv ${conv || composeNew ? '' : 'on'}" data-k="" data-w=""><span><b>Posteingang</b><span class="muted small">alle Nachrichten</span></span><span class="tag">${all.length}</span></button>${list.map(([w, c]) => `<button type="button" class="li conv ${conv === w ? 'on' : ''} ${c.unseen && conv !== w ? 'new' : ''}" data-k="${esc(w)}" data-w="${esc(w)}"><span><b>${esc(w)}</b><span class="muted small brk">${c.last.in ? '' : 'Du: '}${esc(shown(c.last.text).slice(0, 48))}</span></span><span class="tag">${c.unseen && conv !== w ? `${c.unseen} neu` : c.n}</span></button>`).join('')}</div>
        ${list.length ? '' : '<p class="muted small">Keine Unterhaltung passt zur Suche.</p>'}`
      : '<div class="empty"><p class="muted">Noch keine Unterhaltung.</p><p class="muted small">Schreib jemandem – mit „+ Neue Unterhaltung“.</p></div>';
    cv.querySelectorAll('.conv').forEach((b) => {
      b.onclick = () => { conv = b.dataset.w || null; composeNew = false; showList(m); showPanel('M'); if (conv) $('#tx')?.focus(); };
    });
  }
  // Mitte: gewaehlte Unterhaltung als Chat (neueste unten), sonst der Posteingang (neueste oben)
  const chat = conv && !composeNew;
  $('#chath').textContent = composeNew ? 'Neue Unterhaltung' : chat ? conv : 'Posteingang';
  $('#towrap').classList.toggle('hidden', chat);
  const rows = chat ? all.filter((r) => r.who === conv).reverse() : composeNew ? [] : all;
  el.classList.toggle('thread', chat);
  if (composeNew) el.innerHTML = '<p class="muted">An wen? Gib unten einen @name ein und schreib los.</p>';
  else if (!rows.length) el.innerHTML = '<div class="empty"><p>Noch keine Nachrichten.</p><p class="muted">Schreib jemandem – mit „+ Neue Unterhaltung“ links. Sobald dir jemand schreibt, steht es hier.</p></div>';
  else {
    el.innerHTML = rows.map((r) => `<div class="m ${r.in ? 'in' : 'out'}">${chat ? '' : `<div class="mh"><b>${r.in ? 'von' : 'an'} ${esc(r.who)}</b></div>`}
      <div class="mt">${esc(shown(r.text))}${r.file ? `<p class="muted">[Anhang: ${esc(r.file.name)} – noch nicht unterstützt]</p>` : ''}</div>
      <div class="mw">${esc(r.when)}${!chat && r.who.startsWith('@') ? ` · <button type="button" class="link op" data-w="${esc(r.who)}">${r.in ? 'Antworten' : 'Öffnen'}</button>` : ''}</div></div>`).join('');
    el.querySelectorAll('.op').forEach((b) => { b.onclick = () => { conv = b.dataset.w; showList(m); $('#tx')?.focus(); }; });
  }
  if (chat) requestAnimationFrame(() => { P.M.scrollTop = P.M.scrollHeight; });
  peerInfo(byWho);
  const n = byWho.size, newN = [...byWho.values()].reduce((a, c) => a + c.unseen, 0);
  const on = me.msgkey && msgKey(me) && me.msgkey.pubkey === msgKey(me).pubkey;
  stats([['Unterhaltungen', String(n), ''], ['Ungelesen', String(newN), ''], ['Messenger', on ? 'an' : 'aus', '']]);
}

// Rechts: das Gegenueber (@name, Adresse, Schluessel), "Coins an @name senden"
function peerInfo() {
  const el = $('#peer');
  if (!el) return;
  if (!conv || composeNew) {
    el.innerHTML = '<div class="box"><h2>Kontakt</h2><p class="muted">Wähle links eine Unterhaltung – hier steht dann, mit wem du schreibst.</p></div>';
    return;
  }
  const k = conv.startsWith('@') ? Object.values(inbox.keys).find((x) => x.tag && `@${x.tag}` === conv) : null;
  el.innerHTML = `<div class="box"><h2>Kontakt</h2><p class="name small-name">${esc(conv)}</p>
    <div class="kv">${k ? `<b>Adresse</b><span class="mono small brk">${esc(k.address)}</span><b>Messenger</b><span><span class="tag ok">Schlüssel veröffentlicht</span></span>`
      : conv.startsWith('@') ? '<b>Messenger</b><span class="muted small">Schlüssel wird beim Senden gesucht</span>' : '<b>Hinweis</b><span class="muted small">Ohne @name – Antworten geht nur an einen @name.</span>'}</div>
    ${conv.startsWith('@') ? '<div class="row"><button type="button" class="alt" id="paypeer">Coins an ' + esc(conv) + ' senden</button></div>' : ''}</div>`;
  if ($('#paypeer')) $('#paypeer').onclick = () => { prefill = { to: conv }; location.hash = 'wallet'; };
}

// Beim Laden: angemeldet (Sitzung) -> Konto; sonst Anmelden, oder die Apps, wenn #apps in der Adresse steht
lamp('wait', 'prüfe …');
api('/api/me').then(() => home()).catch((e) => { if (e.status === 401 || e.status === 404) lamp('ok', 'bereit'); return location.hash === '#apps' ? guest() : start(); });
