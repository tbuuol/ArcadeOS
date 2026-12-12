// LiteWorldsQuest ArcadeOS: die Nutzer-Seite (Wallet, Nachrichten, Apps, Deine Arcade). Konten wie in den Arcades: 12 Woerter, im Browser mit dem Passwort verschluesselt;
// die Box bewahrt nur dieses verschluesselte Wallet unter dem @name auf und kann es nicht oeffnen. Anmelden mit
// @name + Passwort, auch fuer Konten anderer Arcades (die Box holt das Wallet dort, wenn sie es nicht hat).
//
// Aufbau wie der SyFy-Kontrollraum: Kopfleiste mit Modus-Reitern, drei Panels (links / Mitte / rechts), Laufband unten;
// die Seite scrollt nie, nur die Panels. v10 (Plan /state/log/user-ui-plan-v10-2026-11-30.md, 2026-12-01): je Bereich
// das Wichtigste in die Mitte; eigene Bestaetigungs-Karte, Meldungen oben rechts, Werteleiste ueberall, Statuslaempchen,
// leere Zustaende fuehren weiter; Nachrichten wie ein Messenger; Handy: Panel-Reiter unten.
import * as C from './crypto.js?v=15';
import * as W from './wallet.js?v=11';
import * as O from './omni.js?v=7';
import * as S from './swap.js?v=2';
import * as D from './ord.js?v=4';
import { qrSvg } from './qr.js?v=1';
// Die Heimat ist ARCADE (Plan arcade-heimat): Konto-Adressen in ARCADE-Form, Signaturen mit dem v1-Praefix (/api/home)
const HOME = await fetch('/api/home', { cache: 'no-store' }).then((r) => (r.ok ? r.json() : null)).catch(() => null);
C.setHome(HOME);
const HU = 'tARC';                 // Einheit der Heimat
const HN = 'ARCADE';               // ihr Name
const HMONEY = 'not real money';   // ARCADE ist ein Testnet
const ACC = 'arctest';             // das Konto der Arcade in der Kettenliste (/api/wallets "account")

const $ = (s) => document.querySelector(s);
const P = { L: $('#L'), M: $('#M'), R: $('#R') };   // Inhalte der drei Panels
let acct = null;      // entsperrtes Konto (nur in diesem Tab): {words, priv, pub, address, login, msg}
let timer = null;
const draft = { to: '', tx: '' };   // halb geschriebene Nachricht ueberlebt das Auffrischen
let inbox = { next: 0, mine: [], keys: {}, seen: new Set() };   // entschluesselte Nachrichten (nur in diesem Tab)
const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const pep = (s) => (Number(s || 0) / 1e8).toLocaleString('en-US', { maximumFractionDigits: 8 });
const clean = (t) => String(t || '').trim().replace(/^@/, '').toLowerCase();
const looksAddr = (t) => /^[1-9A-HJ-NP-Za-km-z]{26,35}$/.test(String(t || '').trim());
const store = {   // nur kleine Merker dieses Browsers (zuletzt geoeffnete Apps); Fehler egal
  get(k, d) { try { return JSON.parse(localStorage.getItem(k) || 'null') ?? d; } catch { return d; } },
  set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* egal */ } },
};

// Kettenabhaengige Aufrufe stellen das Laempchen (A4): gelingen sie -> synchron; 5xx / "baut noch auf" -> wird geholt
const CHAINISH = /^\/(api\/(history|msgs|pay|message|key|send|claim|announce)|r\/)/;
async function api(path, body) {
  let r;
  try {
    r = await fetch(path, body === undefined ? { cache: 'no-store', credentials: 'same-origin' }
      : { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  } catch (e) { lamp('bad', 'Box unreachable'); throw new Error('The box cannot be reached right now.'); }
  const j = await r.json().catch(() => ({ error: `HTTP ${r.status}` }));
  if (!r.ok) {
    const e = new Error(j.error || `HTTP ${r.status}`); e.status = r.status;
    if (CHAINISH.test(path) && (r.status >= 500 || /still building|being fetched/i.test(e.message))) lamp('wait', 'Fetching chain');
    throw e;
  }
  if (CHAINISH.test(path)) lamp('ok', 'Chain in sync');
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
  t.innerHTML = `<span>${esc(text)}</span><button type="button" class="x" aria-label="Close">×</button>`;
  $('#toasts').prepend(t);
  const go = () => { t.classList.add('out'); setTimeout(() => t.remove(), 300); };
  t.querySelector('.x').onclick = go;
  if (kind !== 'err') setTimeout(go, 5000);   // Fehler bleiben stehen, bis man sie wegklickt
}
// A4: Statuslaempchen in der Kopfleiste
let lampKnown = false;   // hat schon ein kettenabhaengiger Aufruf etwas gesagt?
function lamp(state, text) {
  if (text !== 'connected' && text !== 'checking …') lampKnown = true;
  const l = $('#lamp');
  if (!l) return;
  l.className = `lamp ${state}`;
  l.querySelector('span').textContent = text;
  l.title = state === 'ok' ? 'The chain is up to date; balances and messages are current.'
    : state === 'wait' ? 'The box is catching up on blocks – some things work in a moment.' : 'No connection to the box right now.';
}

// ------------------------------------------------------------------ A1: Bestaetigungs-Karte (statt confirm()) und Passwort im selben Stil
function confirmCard(box, title, lines, ok = 'Send', warn = '') {
  box.querySelector('.ask')?.remove();
  return new Promise((resolve) => {
    const d = document.createElement('div');
    d.className = `ask confirm${warn ? ' danger' : ''}`;
    d.innerHTML = `${warn ? `<p class="warnline">${esc(warn)}</p>` : ''}<p class="askt">${esc(title)}</p>${lines.length ? `<div class="kv">${lines.map(([k, v]) => `<b>${esc(k)}</b><span>${esc(v)}</span>`).join('')}</div>` : ''}
      <div class="row"><button type="button" class="yes">${esc(ok)}</button><button type="button" class="alt no">Cancel</button></div>`;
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
      <div class="row"><button type="button">OK</button><button type="button" class="alt">Cancel</button></div>`;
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
const AREAS = [['wallet', 'Wallet'], ['msgs', 'Messages'], ['apps', 'Apps'], ['arcade', 'Arcade']];
let me = null;          // letzte Antwort von /api/me
let busyNow = false;    // waehrend Senden/Entsperren nichts neu zeichnen
let unread = 0;         // neue Nachrichten seit dem letzten Blick auf "Nachrichten"
let lastBlock = 0;      // hoechster Block aus dem Verlauf (fuers Laufband)
// Senden-Entwurf, nur in diesem Tab (User 2026-12-08): ein @name gilt auf jeder Coin und bleibt beim Coin-Wechsel
// stehen (sendName); eine Adresse und der Betrag gehoeren zu ihrer Coin (drafts). "Send coins to @name" aus den
// Nachrichten setzt den @name.
const drafts = {};
let sendName = '';
const draft4 = (c) => (drafts[c] ??= { to: '', amount: '' });
const draftTo = (c) => draft4(c).to || sendName;
function setDraftTo(c, v) {
  if (v.trim().startsWith('@')) { sendName = v; draft4(c).to = ''; } else { draft4(c).to = v; sendName = ''; }
}
let focusAmount = false;
const area = () => { const a = location.hash.slice(1); return AREAS.some((x) => x[0] === a) ? a : 'wallet'; };

// Modus-Reiter, leere Panels, Handy-Reiter. names: Titel fuer links/Mitte/rechts; first: welches Panel das Handy zeigt (G)
function layout(active, names, first = 'M') {
  navMenu(active);
  ['L', 'M', 'R'].forEach((k) => { P[k].innerHTML = ''; P[k].scrollTop = 0; });
  $('#MS').innerHTML = '';
  $('#MS').classList.add('hidden');
  $('#ptabs').innerHTML = ['L', 'M', 'R'].map((k, i) => `<button type="button" data-p="${k}">${esc(names[i])}</button>`).join('');
  $('#ptabs').querySelectorAll('button').forEach((b) => { b.onclick = () => showPanel(b.dataset.p); });
  showPanel(first);
  head();
}
// Bereiche als Dropdown im Kopf (User 2026-12-08: Platz): der Knopf zeigt den aktuellen Bereich (und neue Nachrichten),
// das Menue haengt am body (der Kopf ist ein Glas-Panel mit clip-path, das schnitte es ab) und schliesst bei Klick
// daneben, Escape oder Auswahl
function navMenu(active) {
  const items = me ? AREAS : [['apps', 'Apps'], ['in', 'Sign in']];
  const cur = items.find(([k]) => k === active) || items[0];
  const badge = (k) => (k === 'msgs' && unread ? ` <span class="badge">${unread}</span>` : '');
  const anyNew = me && unread && active !== 'msgs';
  $('#modes').innerHTML = `<button type="button" class="navbtn" id="navbtn" aria-haspopup="menu" aria-expanded="false">${esc(cur[1])}${anyNew ? ` <span class="badge">${unread}</span>` : ''}<span class="caret" aria-hidden="true">▾</span></button>`;
  const btn = $('#navbtn');
  const close = () => { document.querySelector('.navmenu')?.remove(); btn.setAttribute('aria-expanded', 'false'); document.removeEventListener('pointerdown', outside, true); document.removeEventListener('keydown', esc_); };
  const outside = (e) => { if (!e.target.closest('.navmenu, #navbtn')) close(); };
  const esc_ = (e) => { if (e.key === 'Escape') { close(); btn.focus(); } };
  btn.onclick = () => {
    if (document.querySelector('.navmenu')) return close();
    const m = document.createElement('div');
    m.className = 'navmenu';
    m.setAttribute('role', 'menu');
    m.innerHTML = items.map(([k, t]) => `<button type="button" role="menuitem" data-a="${k}" class="${k === active ? 'on' : ''}">${esc(t)}${badge(k)}</button>`).join('')
      // am Handy steckt der Stil-Schalter im Menue (der im Kopf ist dort ausgeblendet); theme.js bleibt der Schalter
      + `<div class="navtheme" role="group" aria-label="Theme"><span>Style</span>${[...document.querySelectorAll('.top .switch button')]
        .map((b) => `<button type="button" data-t="${esc(b.dataset.t)}" aria-pressed="${b.getAttribute('aria-pressed')}">${esc(b.textContent)}</button>`).join('')}</div>`;
    document.body.append(m);
    const r = btn.getBoundingClientRect();
    m.style.top = `${Math.round(r.bottom + 4)}px`;
    m.style.minWidth = `${Math.round(r.width)}px`;
    m.style.left = `${Math.round(Math.max(8, Math.min(r.left, innerWidth - m.offsetWidth - 8)))}px`;
    btn.setAttribute('aria-expanded', 'true');
    m.querySelectorAll('.navtheme button').forEach((b) => {
      b.onclick = () => {
        document.querySelector(`.top .switch button[data-t="${b.dataset.t}"]`)?.click();
        m.querySelectorAll('.navtheme button').forEach((o) => o.setAttribute('aria-pressed', String(o === b)));
      };
    });
    m.querySelectorAll('button[data-a]').forEach((b) => {
      b.onclick = () => {
        close();
        if (b.dataset.a === 'in') return start();
        if (location.hash.slice(1) === b.dataset.a) return me ? home() : guest();
        location.hash = b.dataset.a;   // hashchange zeichnet
      };
    });
    m.querySelector('button.on, button[data-a]')?.focus();
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('keydown', esc_);
  };
}
function showPanel(k) {
  document.body.dataset.panel = k;
  $('#ptabs').querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.p === k));
}
// Kopfleiste rechts: wer, Guthaben, Abmelden klein daneben (E)
function head() {
  $('#who').innerHTML = me
    ? `<b>@${esc(me.held || (me.pending && me.pending.tag) || me.tag)}</b>${accOpen() ? '' : '<small>wallet locked</small>'}<button type="button" class="link out" id="hdrout">Sign out</button>`
    : '<b>Guest</b><small>not signed in</small>';
  if ($('#hdrout')) $('#hdrout').onclick = logout;
  ticker();
}
// Laufband: nur was die Seite ohnehin weiss, die letzten Meldungen vorne
function ticker() {
  const it = events.map((e) => `<b class="${e.kind}">${esc(e.text)}</b>`);
  if (me) {
    it.push(`Account <b>@${esc(me.held || me.tag)}</b>${me.held ? '' : ' (not claimed yet)'}`);
    it.push(accOpen() ? `Balance <b>${pep(me.confirmed)}</b> ${HU}${me.unconfirmed ? ` · pending <b>${pep(me.unconfirmed)}</b>` : ''}` : 'Wallet <b>locked</b> – unlock it in the wallet');
    it.push(unread ? `Messages <b>${unread}</b> new` : 'Messages: nothing new');
    if (lastBlock) it.push(`Latest block in history <b>${lastBlock.toLocaleString('en-US')}</b>`);
  } else {
    it.push('Play as a guest, no account needed');
  }
  if (appsCache) it.push(`Apps <b>${appsCache.length}</b>`);
  it.push(`Network <b>${HN}</b> · own node, every block checked here`);
  it.push('Keys stay in your browser');
  const row = it.map((x) => `<span>◆ ${x}</span>`).join('');
  $('#tk').innerHTML = row + row;   // doppelt: laeuft nahtlos
}
function clock() {
  const d = new Date();
  $('#clk').textContent = d.toLocaleTimeString('en-US', { hour12: false });
  $('#date').textContent = d.toLocaleDateString('en-US');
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

// H: Pfeiltasten in Listen (Conversations, App-Karten): naechster / voriger Eintrag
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
  layout('in', ['Info', 'Sign in', 'Apps']);
  P.L.innerHTML = `<div class="box"><h2>What is this?</h2>
      <div class="hero"><svg class="emblem big" viewBox="-50 -50 100 100" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-linejoin="round"><circle r="46" stroke-width="1.5" stroke-dasharray="3 5" class="spin"/><path d="M0-38L33-19V19L0 38L-33 19V-19Z" stroke-width="3"/><circle r="9" stroke-width="3"/><path d="M0-9V-38M0 9V38M-7.8-4.5L-33-19M7.8 4.5L33 19M7.8-4.5L33-19M-7.8 4.5L-33 19" stroke-width="2"/></g></svg></div>
      <p>Your account in the Arcade network: <b>Wallet</b>, <b>Messages</b> and <b>Apps</b> – under your @name.</p>
      <p class="muted">Your account is your 12 words. They stay in your browser; the box only keeps the encrypted wallet.</p>
      <p class="muted">Have an account from another arcade? Just sign in with @name and password.</p></div>`;
  P.M.innerHTML = '<div id="pane"></div>';
  P.R.innerHTML = '<div class="box"><h2>What is here</h2><div id="preview"><p class="muted">Loading …</p></div></div>';
  signinPane();
  appsPreview();
}

async function appsPreview() {
  const el = $('#preview');
  let apps;
  try { apps = await loadApps(); } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  ticker();
  if (!apps.length) { el.innerHTML = '<p class="muted">No app is switched on right now.</p>'; return; }
  el.innerHTML = `<div class="list prev">${apps.slice(0, 8).map((a) => `<a class="li prevapp" href="${openUrl(a)}" target="_blank" rel="noopener" data-r="${esc(appKey(a))}"><span class="mini">${a.icon || a.cover ? `<img src="${esc(a.icon || a.cover)}" alt="">` : esc(initials(a))}</span><span><b>${esc(a.name)}</b><span class="muted small brk">${esc(String(a.about || (a.card ? '' : 'runs on the box')).slice(0, 70))}</span></span></a>`).join('')}</div>
    <p class="muted small">You can also play without an account – as a guest.</p><div class="row"><button type="button" class="alt" id="asguest">See all apps</button></div>`;
  el.querySelectorAll('.prevapp').forEach((x) => { x.onclick = () => recent(x.dataset.r); });
  $('#asguest').onclick = () => { location.hash = 'apps'; };
}

function signinPane() {
  $('#pane').innerHTML = `<div class="box hero-box"><h2>Sign in</h2>
    <p class="muted">With your @name and password – even if you created your account at another arcade.</p>
    <label for="tg">@name</label><div class="at"><input id="tg" autocomplete="username" autocapitalize="none" spellcheck="false"></div>
    <label for="pw">Password</label><input id="pw" type="password" autocomplete="current-password">
    <div class="row"><button type="button" id="go" class="wide">Sign in</button></div>
    <div class="row split"><button type="button" class="link" id="forgot">Forgot password?</button></div></div>
    <div class="box"><h2>New here?</h2><p class="muted">Creating an account is quick: @name, password, write down 12 words.</p>
    <div class="row"><button type="button" class="alt" id="tosignup">Create account</button><button type="button" class="alt" id="toguest">Play as guest</button></div></div>`;
  $('#forgot').onclick = () => recoverPane(clean($('#tg').value));
  $('#tosignup').onclick = () => signupPane();
  $('#toguest').onclick = () => { location.hash = 'apps'; };
  const go = async () => {
    const box = $('#go').closest('.box'), tag = clean($('#tg').value), pw = $('#pw').value;
    if (!tag || !pw) return msg(box, 'Please enter your @name and password.');
    busy($('#go'), true);
    try {
      msg(box, 'Looking for your account …', 'wait');
      const w = await api(`/signin/${encodeURIComponent(tag)}`);
      msg(box, 'Unlocking (this takes a few seconds) …', 'wait');
      const words = await C.arcadeOpen(w.blob, pw);
      const a = C.fullAccount(words);
      if (a.login.pubkey !== w.pubkey) throw new Error('This wallet does not match the account.');
      const ch = await api('/api/challenge');
      await api('/api/login', { pubkey: a.login.pubkey, nonce: ch.nonce, sig: C.signLogin(a.login.secret, ch.message), tag });
      acct = a;
      toast(`Signed in as @${tag}`);
      home();
    } catch (e) { msg(box, e.status === 404 ? `@${tag}: ${e.message}` : e.message); busy($('#go'), false); }
  };
  $('#go').onclick = go; $('#pw').onkeydown = (e) => { if (e.key === 'Enter') go(); };
  if (matchMedia('(min-width:701px)').matches) $('#tg').focus();
}

function recoverPane(tag0 = '') {
  showPanel('M');
  $('#pane').innerHTML = `<div class="box"><h2>New password</h2>
    <p class="muted">Use your 12 words to set a new password here. The words stay in your browser.</p>
    <label for="tg">@name</label><div class="at"><input id="tg" autocomplete="username" autocapitalize="none" spellcheck="false" value="${esc(tag0)}"></div>
    <label for="wd">Your 12 words</label><textarea id="wd" rows="3" autocomplete="off" autocapitalize="none" spellcheck="false"></textarea>
    <label for="pw">New password (at least ${C.MIN_PASSWORD} characters)</label><input id="pw" type="password" autocomplete="new-password">
    <label for="pw2">Repeat new password</label><input id="pw2" type="password" autocomplete="new-password">
    <div class="row"><button type="button" id="go">Set password</button><button type="button" class="alt" id="back">Back</button></div></div>`;
  $('#back').onclick = () => signinPane();
  $('#go').onclick = async () => {
    const box = $('#go').closest('.box'), tag = clean($('#tg').value), pw = $('#pw').value;
    const w = C.normaliseWords($('#wd').value);
    if (!tag) return msg(box, 'Please enter your @name.');
    if (!C.validWords(w)) return msg(box, 'Your 12 words are not right (spelling or order).');
    if ([...pw].length < C.MIN_PASSWORD) return msg(box, `The password needs at least ${C.MIN_PASSWORD} characters.`);
    if (pw !== $('#pw2').value) return msg(box, 'The passwords do not match.');
    busy($('#go'), true);
    try {
      msg(box, 'Re-encrypting your wallet (a few seconds) …', 'wait');
      const a = C.fullAccount(w);
      const blob = await C.arcadeSeal(a.words, pw);
      if (await C.arcadeOpen(blob, pw) !== a.words) throw new Error('Encryption failed.');
      const ch = await api('/api/challenge');
      await api('/api/recover', { tag, pubkey: a.login.pubkey, address: a.address, coinpub: a.pub, blob, nonce: ch.nonce,
        sig: C.signLogin(a.login.secret, ch.message), coinsig: C.signMessage(a.priv, ch.message) });
      acct = a;
      toast('New password set');
      home();
    } catch (e) { msg(box, e.message); busy($('#go'), false); }
  };
  (tag0 ? $('#wd') : $('#tg')).focus();
}

function signupPane() {
  showPanel('M');
  $('#pane').innerHTML = `<div class="box"><h2>New account</h2>
    <p class="muted">You get 12 words – they <b>are</b> your account, in every arcade. You use the password to sign in here.</p>
    <label for="sutg">Your @name</label><div class="at"><input id="sutg" autocomplete="off" autocapitalize="none" spellcheck="false" placeholder="2–24 characters: a–z, 0–9, _"></div>
    <p class="msg muted" id="sutm"></p>
    <label for="supw">Password (at least ${C.MIN_PASSWORD} characters – a few words in a row work well)</label><input id="supw" type="password" autocomplete="new-password">
    <label for="supw2">Repeat password</label><input id="supw2" type="password" autocomplete="new-password">
    <div class="row"><button type="button" id="sugo" disabled>Next</button><button type="button" class="alt" id="suback">Back to sign in</button></div></div>`;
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
    if ([...pw].length < C.MIN_PASSWORD) return msg(box, `The password needs at least ${C.MIN_PASSWORD} characters.`);
    if (pw !== $('#supw2').value) return msg(box, 'The passwords do not match.');
    words(clean($('#sutg').value), pw, C.newWords());
  };
  $('#sutg').focus();
}

function words(tag, pw, w) {
  const list = w.split(' '), ask = [1, 5, 9];
  layout('in', ['Info', 'Your words', 'Check']);
  P.L.innerHTML = `<div class="box"><h2>@${esc(tag)}</h2><p class="muted">The account is created once you have written down and checked the words.</p></div>`;
  P.M.innerHTML = `<div class="box warnbox"><h2>Write down these 12 words</h2>
    <p>On paper. With them you get into your account at any arcade, even if you forget the password. Whoever has them has your account.</p>
    <div class="words">${list.map((x) => `<span>${esc(x)}</span>`).join('')}</div>
    <div class="row onlysmall"><button type="button" class="alt" id="tocheck">Continue to check</button></div></div>`;
  P.R.innerHTML = `<div class="box"><h2>Check</h2>${ask.map((i) => `<label>Word ${i + 1}</label><input data-i="${i}" autocomplete="off" autocapitalize="none" spellcheck="false">`).join('')}
    <div class="row"><button type="button" id="ok">Create account</button><button type="button" class="alt" id="back">Back</button></div></div>`;
  $('#tocheck').onclick = () => showPanel('R');
  $('#back').onclick = () => start();
  $('#ok').onclick = async () => {
    const box = $('#ok').closest('.box');
    for (const inp of P.R.querySelectorAll('input[data-i]')) if (inp.value.trim().toLowerCase() !== list[+inp.dataset.i]) return msg(box, `Word ${+inp.dataset.i + 1} is not right.`);
    busy($('#ok'), true);
    try {
      msg(box, 'Encrypting your wallet (a few seconds) …', 'wait');
      const a = C.fullAccount(w);
      const blob = await C.arcadeSeal(w, pw);
      if (await C.arcadeOpen(blob, pw) !== a.words) throw new Error('Encryption failed.');
      const ch = await api('/api/challenge');
      await api('/api/signup', { tag, pubkey: a.login.pubkey, address: a.address, coinpub: a.pub, blob,
        nonce: ch.nonce, sig: C.signLogin(a.login.secret, ch.message) });
      acct = a;
      toast(`Account @${tag} created`);
      home();
    } catch (e) { msg(box, e.message); busy($('#ok'), false); }
  };
}

// ------------------------------------------------------------------ Angemeldet: vier Bereiche
async function home() {
  clearInterval(timer);
  try { me = await api('/api/me'); } catch (e) {
    if (e.status === 401) { me = null; return area() === 'apps' && location.hash ? guest() : start(); }
    layout('wallet', ['Info', 'Error', '–']);
    P.M.innerHTML = `<div class="box"><h2>No connection</h2><p class="msg err">${esc(e.message)}</p><div class="row"><button type="button" id="again">Try again</button></div></div>`;
    $('#again').onclick = home;
    return;
  }
  if (!lampKnown) lamp('ok', 'connected');
  const a = area();
  if (!wallets && a !== 'wallet') loadWallets();   // Kopfzeile: Guthaben erst, wenn die Adressen abgeleitet sind
  if (a === 'msgs') unread = 0;
  ({ wallet: walletArea, msgs: msgsArea, apps: appsArea, arcade: arcadeArea })[a]();
  const sig = (m) => JSON.stringify([m.held, m.pending, m.confirmed, m.unconfirmed, m.msgkey, m.tag]);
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
// frueher hiess das Konto "test" (tPEP, heute nur noch leihbar): einmal auf ARCADE umstellen
let curChain = ((c) => (c === 'test' ? ACC : c))(store.get('arcade-chain', ACC));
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
const curUnit = () => cw()?.unit || cp()?.unit || (curChain === ACC ? HU : '');
// ARCADE (Legacy) ist die Konto-Adresse: dort Verlauf, Sammlung und Senden an @name. Wie jede Kette erst nach dem Unlock
// (Nutzer 2026-12-08: alles erst nach Unlock): der Browser hat die Adresse aus den 12 Woertern abgeleitet und sie ist die des Kontos
const isAccount = () => curChain === ACC && curType() === 'legacy' && accOpen();
let accMode = null;       // mit welcher Ansicht walletArea zuletzt gebaut hat (Konto oder Muenzen)

// Reiter der Muenzliste auf den Testnetzen mit Ord/Omni (Nutzer 2026-12-11): "Coins | Omnilayer | Ordinals".
// Omnilayer = omni.js (tLTC und tBTC), Ordinals = ord.js. Die Box rechts folgt dem Reiter: Send / Omni actions / Ord actions.
const hasTokens = () => curChain === 'ltctest' || curChain === 'btctest';
let coinTab = store.get('arcade-ltctest-tab', 'coins');
if (!['coins', 'tokens', 'ord'].includes(coinTab)) coinTab = 'coins';
let omniReady = false;
let ordReady = false;
function coinTabs() {
  if (!omniReady) {
    omniReady = true;
    O.setup({ api, esc, msg, toast, confirmCard, unlock, txLink, cw, cp, curType, setType, panel: showPanel, acct: () => acct, chain: () => curChain, setBusy: (on) => { busyNow = on; } });
  }
  if (!ordReady) {
    ordReady = true;
    D.setup({ api, esc, msg, toast, confirmCard, unlock, txLink, cw, cp, curType, setType, panel: showPanel, acct: () => acct, chain: () => curChain, chainParams: () => chainParams, setBusy: (on) => { busyNow = on; } });
  }
  const show = () => {
    const tok = coinTab === 'tokens';
    const ord = coinTab === 'ord';
    $('#ct').querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.t === coinTab));
    $('#coinspane').classList.toggle('hidden', tok || ord);
    $('#tokens').classList.toggle('hidden', !tok);
    $('#ordpane').classList.toggle('hidden', !ord);
    $('#sendh').textContent = tok ? 'Omni actions' : ord ? 'Ord actions' : 'Send';
    $('#sendform').classList.toggle('hidden', tok || ord);
    $('#tokact').classList.toggle('hidden', !tok);
    $('#ordact').classList.toggle('hidden', !ord);
    $('#sendbox').querySelector(':scope > .msg')?.remove();
    const pt = (k, t) => { const b = $('#ptabs').querySelector(`[data-p="${k}"]`); if (b) b.textContent = t; };
    pt('M', tok ? 'Omnilayer' : ord ? 'Ordinals' : 'Coins'); pt('R', tok || ord ? 'Actions' : 'Send');
    if (tok) { O.tokensPane($('#tokens')); O.actionsPane($('#tokact')); }
    if (ord) { D.ordPane($('#ordpane')); D.actionsPane($('#ordact')); }
  };
  $('#ct').querySelectorAll('button').forEach((b) => { b.onclick = () => { coinTab = b.dataset.t; store.set('arcade-ltctest-tab', coinTab); show(); }; });
  show();
}
/** Nach neuem Block / neuen Muenzen: den offenen Reiter auffrischen */
function coinTabsRefresh() {
  if (!hasTokens()) return;
  if (coinTab === 'tokens' && $('#tokens')) O.tokensRefresh($('#tokens'));
  if (coinTab === 'ord' && $('#ordpane')) D.ordRefresh($('#ordpane'));
}

// Atomic Swaps (Testnet, swap.js): in der Account-Box nur der Knopf "Atomic swap" und – solange Muenzen gesperrt
// sind – die Swap-Adressen mit Stand und naechstem Schritt; die Maske (Erklaerung, Angebote, neues Angebot) liegt darueber.
let swapReady = false;
function swapSection() {
  if (!swapReady) {
    swapReady = true;
    S.setup({ api, esc, msg, toast, confirmCard, unlock, acct: () => acct, wallets: () => wallets, chainParams: () => chainParams,
      setBusy: (on) => { busyNow = on; }, busy: () => busyNow });
  }
  if (!busyNow && !document.getElementById('swapmask')) S.accountSection($('#swapsec'));
}
// Ist das Konto (ARCADE) entsperrt: der Browser hat seine Adresse aus den Woertern abgeleitet und sie passt zum Konto?
function accOpen() {
  const w = (wallets?.wallets || []).find((x) => x.chain === ACC);
  return !!(me && w && !w.needs_unlock && (w.addresses || []).some((a) => a.type === 'legacy' && a.address === me.address));
}

function walletArea() {
  if (curChain !== ACC && wallets && !cw()) curChain = ACC;
  const acc = isAccount();
  accMode = acc;
  layout('wallet', ['Account', acc ? 'History' : 'Coins', 'Send'], 'L');
  P.L.innerHTML = `<div class="box" id="acctbox"><h2>Account</h2>
      <label id="chainlbl">Chain</label><div id="chainsel" class="csel"></div>
      <div class="chips" id="types"></div>
      <div id="kbody"></div><p class="muted small" id="offered"></p><div id="swapsec"></div></div>
    <div id="steps"></div>`;
  P.M.innerHTML = acc
    ? `<div class="box"><div class="tabs" id="wt"><button type="button" data-t="hist">History</button><button type="button" data-t="coll">Collection</button></div>
      <div id="histpane"><div class="chips" id="hf"><button type="button" data-f="all">All</button><button type="button" data-f="in">In</button><button type="button" data-f="out">Out</button></div><div id="hist"><p class="muted">Loading …</p></div></div>
      <div id="collpane"><div id="insc"><p class="muted">Loading …</p></div></div></div>`
    : `<div class="box">${hasTokens() ? `<div class="tabs" id="ct"><button type="button" data-t="coins">Coins</button><button type="button" data-t="tokens">Omnilayer</button><button type="button" data-t="ord">Ordinals</button></div>` : ''}
      <div id="coinspane"><h2 id="coinsh">Coins on this address</h2><div id="coins"><p class="muted">Loading …</p></div>
      <p class="muted small">The unspent coins of the selected address. History and collection exist only for the account address so far.</p></div>
      ${hasTokens() ? '<div id="tokens" class="hidden"></div><div id="ordpane" class="hidden"></div>' : ''}</div>`;
  P.R.innerHTML = `<div class="box" id="sendbox"><h2 id="sendh">Send</h2><div id="sendform"></div>${hasTokens() ? '<div id="tokact" class="hidden"></div><div id="ordact" class="hidden"></div>' : ''}</div>
    <div class="box"><h2>Receive</h2><div id="recv"></div></div>`;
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
    if (hasTokens()) coinTabs();
  }
  firstSteps();
  swapSection();
  loadWallets();
  if (focusAmount && $('#sendform') && ($('#pam') || $('#cam'))) {
    focusAmount = false;
    showPanel('R'); ($('#pam') || $('#cam')).focus();
  }
  if (acct) publishProofs();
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
  if ($('#coins')) loadCoins();
  firstSteps();
  swapSection();
  loadWallets();
  coinTabsRefresh();
}

// Dropdown: alle Ketten mit ihrem Total
let chainMenuOpen = false, chainMenuDoc = false;
function drawChainSelect() {
  // Eigenes Menue mit 2 Ebenen (User 2026-12-02): Eigene Knoten / Geliehene Knoten, darin Mainnet / Testnet
  const sel = $('#chainsel');
  if (!sel) return;
  const list = wallets?.wallets?.length ? wallets.wallets : [{ chain: ACC, name: `${HN} (Arcade account)`, unit: HU, needs_unlock: true, testnet: true }];
  const bal = (w) => (w.needs_unlock ? 'unlock' : w.total != null && (w.ready || w.total || (w.addresses || []).some((x) => x.confirmed != null)) ? `${pep(w.total)} ${w.unit}` : w.source === 'borrowed' ? 'being read …' : '…');
  const cur = list.find((w) => w.chain === curChain) || list[0];
  const item = (w) => `<button type="button" role="option" class="csel-item${w.chain === cur.chain ? ' on' : ''}" aria-selected="${w.chain === cur.chain}" data-chain="${esc(w.chain)}"><span>${esc(w.name)}</span><span class="csel-bal">${esc(bal(w))}</span></button>`;
  const groups = [['Own nodes', list.filter((w) => w.source !== 'borrowed')], ['Borrowed nodes', list.filter((w) => w.source === 'borrowed')]];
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
  $('#offered').textContent = off.length ? `Also offered in the mesh: ${off.map((o) => o.name).join(', ')} – not usable yet (borrowing off or not checkable here).` : '';
}

// Adresstyp (nur bei Ketten mit SegWit)
function drawTypes() {
  const el = $('#types'), c = cp();
  if (!el) return;
  const types = c ? W.typesOf(c) : ['legacy'];
  el.classList.toggle('hidden', types.length < 2);
  el.innerHTML = types.map((t) => `<button type="button" data-t="${t}" class="${t === curType() ? 'on' : ''}">${esc(W.TYPE_NAMES[t])}</button>`).join('');
  el.querySelectorAll('button').forEach((b) => { b.onclick = () => setType(b.dataset.t); });
}
// Adresstyp des Kontos umschalten (Chips oben, auch "Switch to Nested SegWit" im Reiter Tokens): alles neu zeichnen
function setType(t) { store.set(typeKey(curChain), t); walletArea(); }

// Konto: Guthaben der gewaehlten Adresse, dazu das Total der Kette (all address types)
function drawKonto() {
  const el = $('#kbody');
  if (!el) return;
  if (isAccount()) {
    const held = me.held, want = me.tag;
    const nameLine = held ? `<p class="name">@${esc(held)}</p><p class="muted small"><span class="tag ok">on the chain</span></p>`
      : me.pending ? `<p class="name want">@${esc(me.pending.tag)}</p><p class="msg wait">Being claimed – waiting for the next block …</p>`
      : `<p class="name want">@${esc(want)}</p><p class="muted small"><span class="tag">not claimed yet</span></p>`;
    el.innerHTML = `${nameLine}<p class="big">${pep(me.confirmed)} <span class="unit">${HU}</span></p>
      <p class="muted">available${me.unconfirmed ? ` · +${pep(me.unconfirmed)} pending (arrives with the next block)` : ''} · ${esc(HN)}, ${HMONEY}</p>`;
    stats([['Available', `${pep(me.confirmed)}`, HU], ['Pending', `${pep(me.unconfirmed)}`, HU], ['Collection', '…', ''], ['@name', held ? 'on the chain' : me.pending ? 'in progress' : 'open', '']]);
    return;
  }
  const w = cw(), a = curAddr();
  if (!w) { el.innerHTML = '<p class="muted">Loading …</p>'; return; }
  const src = w.source === 'borrowed' ? '<span class="tag wait">borrowed</span>' : '<span class="tag ok">own node</span>';
  const real = !w.testnet ? '<span class="tag warnt">real money</span>' : '<span class="tag">Testnet</span>';
  let body;
  if (w.needs_unlock || !a) {
    body = '<p class="muted">For this chain the page needs your key once to derive your addresses.</p><div class="row"><button type="button" class="alt" id="unl">Unlock</button></div>';
  } else if (a.ready) {
    body = `<p class="big">${pep(a.confirmed)} <span class="unit">${esc(w.unit)}</span></p>
      <p class="muted">available on this address${a.unconfirmed ? ` · +${pep(a.unconfirmed)} pending` : ''}${a.unchecked ? ` · ${a.unchecked} coin${a.unchecked === 1 ? '' : 's'} ${a.busy ? 'still being checked' : 'not checked'} (not counted)` : ''}</p>
      ${a.immature ? `<p class="muted">+${pep(a.immature)} ${esc(w.unit)} mined, not mature yet (can be sent later)</p>` : ''}`;
  } else if (a.error) {
    body = `<p class="msg err">${esc(a.error)}</p>`;
  } else if (w.source === 'borrowed') {
    body = `<p class="msg wait">${esc(a.status || 'being read …')}</p>`;
  } else {
    // Index zieht nach (User 2026-12-02): der Kontostand bleibt immer stehen, die Info darunter
    const pct = a.tip ? Math.min(100, Math.floor((100 * (a.height || 0)) / a.tip)) : 0;
    const at = esc((a.height || 0).toLocaleString('en-US'));
    const bal = a.confirmed != null ? `<p class="big">${pep(a.confirmed)} <span class="unit">${esc(w.unit)}</span></p>
      <p class="muted">available on this address${a.unconfirmed ? ` · +${pep(a.unconfirmed)} pending` : ''}</p>` : '';
    body = `${bal}<p class="muted small">Index catching up … ${pct}% · block ${at} of ${esc((a.tip || 0).toLocaleString('en-US'))}</p><progress max="100" value="${pct}"></progress>${a.confirmed != null ? `<p class="muted small">As of block ${at}, may still change.${a.sendable ? ' Coins from the latest blocks may be missing; if one is already spent, the network refuses it and nothing is lost.' : ' Sending works again once the index is at most 6 blocks behind.'}</p>` : ''}`;
  }
  const multi = (w.addresses || []).length > 1;
  const total = multi && w.total != null ? `<div class="kv total"><b>Total</b><span>${pep(w.total)} ${esc(w.unit)}${w.total_unconfirmed ? ` · +${pep(w.total_unconfirmed)}` : ''} <span class="muted small">(all address types)</span></span></div>` : '';
  el.innerHTML = `<p class="cname">${esc(w.name)} ${src} ${real}</p>${body}${total}${w.source === 'borrowed' && a?.ready ? '<p class="muted small">Borrowed: the sharer lists the coins and each one is checked here in its block; the sharer says whether it is still unspent.</p>' : ''}`;
  if ($('#unl')) $('#unl').onclick = async () => { busyNow = true; const ok = await unlock($('#acctbox'), 'Password to derive your addresses on all chains:'); busyNow = false; if (ok) { await loadWallets(); walletArea(); } };
  stats([['Available', a?.confirmed != null ? pep(a.confirmed) : '–', w.unit], ['Total', w.total != null ? pep(w.total) : '–', w.unit], ['Source', w.source === 'borrowed' ? 'borrowed' : 'own node', ''], ['Network', w.testnet ? 'Testnet' : 'Mainnet', '']]);
}

// Empfangen: die gewaehlte Adresse + QR
function drawRecv() {
  const el = $('#recv');
  if (!el) return;
  const acc = isAccount(), w = cw(), a = curAddr();
  const addr = acc ? me.address : a?.address;
  if (!addr) { el.innerHTML = `<p class="muted">${w?.needs_unlock || (w && !a) ? 'Unlock first (in the account on the left), then your address shows here.' : 'Loading …'}</p>`; return; }
  const held = acc && me.held;
  el.innerHTML = `<p class="muted">Your ${esc(acc ? HN : w.name)} address (${esc(W.TYPE_NAMES[curType()])})${held ? ' – or simply your @name' : ''}.</p>
    <div class="qrbox" id="qr"></div><p class="addr" id="myaddr">${esc(addr)}</p>
    <div class="row"><button type="button" class="alt" id="copy">Copy address</button>${held ? `<button type="button" class="alt" id="copytag">Copy @${esc(held)}</button>` : ''}</div>`;
  try { $('#qr').innerHTML = qrSvg(addr, `QR code of your address ${addr}`); } catch { $('#qr').remove(); }
  $('#copy').onclick = (e) => copy(addr, e.target);
  if ($('#copytag')) $('#copytag').onclick = (e) => copy(`@${held}`, e.target);
}

// "Erste Schritte" als Checkliste, solange nicht alles erledigt ist (je mit Knopf dorthin)
function firstSteps() {
  const el = $('#steps');
  if (!el) return;
  if (!accOpen()) { el.innerHTML = ''; return; }   // ohne Unlock kein Guthaben, also auch keine Schritte dazu
  const bal = me.confirmed + me.unconfirmed;
  const opened = store.get('arcade-recent-apps', []).length > 0;
  const steps = [
    { done: bal > 0, t: 'Get coins', how: 'copy' },
    { done: !!me.held, t: `Claim @${me.held || (me.pending && me.pending.tag) || me.tag}`, wait: !me.held && !!me.pending, how: 'claim', need: me.confirmed > 0 },
    { done: !!me.msgkey, t: 'Turn on messenger', how: 'msgs' },
    { done: opened, t: 'Open your first app', how: 'apps' },
  ];
  if (steps.every((s) => s.done)) { el.innerHTML = ''; return; }
  const n = steps.filter((s) => s.done).length;
  el.innerHTML = `<div class="box"><h2>First steps <span class="muted small">${n} of ${steps.length}</span></h2><ol class="steps">${steps.map((s, i) => `<li class="${s.done ? 'done' : s.wait ? 'wait' : ''}">
      <span class="ck" aria-hidden="true">${s.done ? '✓' : i + 1}</span><span class="st">${esc(s.t)}${s.wait ? ' <span class="tag wait">in progress</span>' : ''}</span>
      ${s.done || s.wait ? '' : `<button type="button" class="alt sm" data-how="${s.how}" ${s.how === 'claim' && !s.need ? `disabled title="Names live on the ARCADE chain: get some tARC first (they must be in a block)"` : ''}>${{ copy: 'Copy address', claim: 'Claim', msgs: 'Go to messages', apps: 'Go to apps' }[s.how]}</button>`}</li>`).join('')}</ol></div>`;
  el.querySelectorAll('button[data-how]').forEach((b) => {
    b.onclick = async () => {
      const box = b.closest('.box');
      if (b.dataset.how === 'copy') copy(me.address, b);
      else if (b.dataset.how === 'claim') claim(me.tag, b);
      else location.hash = b.dataset.how;
    };
  });
}

async function copy(text, btn, sel = $('#myaddr')) {
  const was = btn.textContent;
  try { await navigator.clipboard.writeText(text); btn.textContent = 'Copied ✓'; } catch {
    // ohne Zwischenablage (Rechte): markieren, dann Strg+C
    if (sel) { const r = document.createRange(); r.selectNodeContents(sel); getSelection().removeAllRanges(); getSelection().addRange(r); }
    btn.textContent = 'Selected – Ctrl+C';
  }
  setTimeout(() => { btn.textContent = was; }, 2000);
}

// Alle Ketten (User 2026-12-01): die Adressen leitet DIESER Browser aus den 12 Woertern ab (wallet.js, wie die Standard-
// Wallets), die Box bekommt nur die oeffentlichen Adressen. Alles erst nach Unlock (User 2026-12-08): die Adressen
// liegen nur im Speicher dieses Tabs, nach dem Neuladen ist das Wallet wieder gesperrt. Frueher im Browser gemerkte
// Adressen (arcade-addrs:*) werden geloescht.
try { Object.keys(localStorage).filter((k) => k.startsWith('arcade-addrs:')).forEach((k) => localStorage.removeItem(k)); } catch { /* egal */ }
const memAddrs = new Map();
async function loadParams() {
  if (!chainParams) chainParams = await api('/api/chainparams');
  return chainParams;
}
async function myAddrs() {
  if (!me) return {};
  await loadParams();
  let have = memAddrs.get(me.address) || {};
  const missing = (chainParams.chains || []).some((c) => !have[c.chain]);
  if (acct && missing) {
    have = W.allAddresses(acct.words, chainParams.chains || []);
    memAddrs.set(me.address, have);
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
  if (me) head();
  if (area() !== 'wallet' || !$('#chainsel')) return;
  // ARCADE gerade entsperrt (oder gesperrt): andere Ansicht (Konto <-> Muenzen), also neu aufbauen
  if (accMode !== isAccount()) return walletArea();
  drawChainSelect();
  drawTypes();
  if (!isAccount()) {
    const before = $('#kbody')?.dataset.sig, w = cw(), a = curAddr();
    const sig = JSON.stringify([w?.total, w?.needs_unlock, a?.ready, a?.confirmed, a?.immature, a?.unchecked, a?.busy, a?.status, a?.address, a?.error, a?.sendable, a?.tip ? Math.floor((100 * (a.height || 0)) / a.tip) : 0]);
    if (before !== sig) {
      drawKonto(); drawRecv();
      if ($('#kbody')) $('#kbody').dataset.sig = sig;
      if (!$('#cto')?.value && !$('#cam')?.value) sendFormChain();
      if (a?.ready || a?.sendable) loadCoins();
      coinTabsRefresh();
    }
  }
  const pending = (wallets.wallets || []).some((c) => (c.addresses || []).some((a) => (!a.ready && !a.error) || a.busy));
  if (pending) walletsTimer = setTimeout(() => { if (area() === 'wallet' && !busyNow) loadWallets(); }, 15000);
}

// Mitte: die unverbrauchten Muenzen der gewaehlten Adresse
// Muenzen der gewaehlten Adresse, live (User 2026-12-08): mit dem Mempool (unbestaetigt), alle 15 s neu, solange die
// Liste zu sehen ist und nichts gerade gesendet wird
let coinsTimer = null;
async function loadCoins() {
  clearTimeout(coinsTimer);
  const el = $('#coins');
  if (!el) return;
  coinsTimer = setTimeout(() => { if ($('#coins') && area() === 'wallet' && !busyNow && !document.hidden && !document.querySelector('.ask')) loadCoins(); }, 15000);
  const w = cw(), a = curAddr();
  if (!a) { el.innerHTML = `<p class="muted">${w?.needs_unlock ? 'Unlock first (in the account on the left).' : 'Loading …'}</p>`; return; }
  if (!a.ready && !a.sendable) { el.innerHTML = `<p class="muted">${esc(a.status || a.error || 'Loading …')}</p>`; return; }
  let r;
  try { r = await api(`/api/coins?chain=${encodeURIComponent(curChain)}&addr=${encodeURIComponent(a.address)}`); } catch (e) { el.innerHTML = `<p class="msg wait">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  const unit = curUnit();
  if (!r.coins.length) {
    el.innerHTML = `<div class="empty"><p>No coins on this address yet.</p><p class="muted">Share it (right, Receive) – or pick another address type above.</p></div>`;
    return;
  }
  const rows = [...r.coins].sort((x, y) => (y.height || Infinity) - (x.height || Infinity));
  // Klick auf eine Muenze: ihre Transaktion auf litecoinspace.org, neuer Tab (User 2026-12-01; nur die Litecoin-Ketten)
  const open = (c) => { const u = txLink(curChain, c.txid); return u ? `<a class="li" href="${esc(u)}" target="_blank" rel="noopener noreferrer" title="View transaction on litecoinspace.org">` : '<div class="li">'; };
  const close = (c) => (txLink(curChain, c.txid) ? '</a>' : '</div>');
  el.innerHTML = `<div class="list log">${rows.map((c) => `${open(c)}<div><b>Coin</b> ${c.confirmations === 0 ? '<span class="tag wait">unconfirmed</span>' : ''}<div class="muted small"><span class="mono">${c.height ? `Block ${esc(Number(c.height).toLocaleString('en-US'))}` : c.confirmations ? `${esc(c.confirmations)} confirmations` : 'waiting for the block'}</span> · <span class="mono">${esc(String(c.txid).slice(0, 16))}…:${esc(c.vout)}</span></div></div>
    <div class="amt pos">${pep(c.sats)} <small>${esc(unit)}</small></div>${close(c)}`).join('')}</div>`;
}

// Block-Explorer fuer eine Transaktion: litecoinspace.org fuer Litecoin und Litecoin-Testnet, sonst keiner.
function txLink(chain, txid) {
  if (!/^[0-9a-f]{64}$/i.test(String(txid))) return null;
  const base = { ltc: 'https://litecoinspace.org/tx/', ltctest: 'https://litecoinspace.org/testnet/tx/' }[chain];
  return base ? base + txid : null;
}

// Senden aus der gewaehlten Adresse (nur ihre Muenzen) an eine Adresse dieser Kette (jeder Typ) oder an ein @name: die Box
// loest es wie arcade-v1 auf (gleicher Schluessel, wo die Coin wie ARCADE ableitet, sonst die bewiesene Adresse).
// Gebuehr: voreingestellt die Mindestgebuehr der Kette (User 2026-12-01), im Feld anhebbar; darunter ein Vorschlag aus dem
// Mempool (eigener Knoten: Median; geliehen: Schaetzung des Teilers). "Alles senden": die ganze Adresse minus Gebuehr.
function sendFormChain() {
  const el = $('#sendform'), w = cw(), a = curAddr();
  const unit = curUnit(), name = w?.name || cp()?.name || curChain, mainnet = !(w?.testnet ?? cp()?.testnet);
  const can = (a?.ready || a?.sendable) && a.confirmed > 0;
  let all = false;
  el.innerHTML = `<p class="muted">${esc(unit)} from your ${esc(W.TYPE_NAMES[curType()])} address to a ${esc(name)} address.${mainnet ? ' <span class="tag warnt">real money</span>' : ''}</p>
    <label for="cto">To (@name or ${esc(name)} address)</label><input id="cto" autocapitalize="none" spellcheck="false" placeholder="@name or address">
    <p class="msg muted small" id="ctom"></p>
    <label for="cam">Amount (${esc(unit)})</label><div class="inrow"><input id="cam" inputmode="decimal" placeholder="e.g. 0.5"><button type="button" class="alt sm" id="call" ${can ? '' : 'disabled'}>All</button></div>
    <label for="cfee">Fee (sat/vByte)</label><div class="inrow"><input id="cfee" inputmode="decimal" value=""><button type="button" class="link hidden" id="cfeeuse">Use suggestion</button></div>
    <p class="muted small feebox" id="cfeehint">Loading fee level …</p>
    <div class="row"><button type="button" id="csend" ${can ? '' : 'disabled'}>Next</button></div>
    ${can ? '' : `<p class="muted small">${a && !a.ready && a.confirmed ? 'Sending works again once the index is at most 6 blocks behind.' : 'Sending works once this address has a balance.'}</p>`}`;
  const d = draft4(curChain), chainNow = curChain;
  $('#cto').value = draftTo(chainNow); if (d.amount) $('#cam').value = d.amount;
  let ctoTimer = null;
  const checkCto = () => {
    const el = $('#ctom'), v = $('#cto')?.value.trim();
    if (!el) return;
    clearTimeout(ctoTimer);
    if (!v.startsWith('@')) { el.textContent = ''; return; }
    ctoTimer = setTimeout(async () => {
      try {
        const r = await api(`/api/payto?chain=${encodeURIComponent(chainNow)}&to=${encodeURIComponent(v)}`);
        if ($('#cto')?.value.trim() !== v) return;
        el.className = `msg ${r.error ? 'err' : 'ok'} small`;
        el.textContent = r.error || `${v} found ✓ · ${String(r.address).slice(0, 14)}…`;
      } catch (e) { el.className = 'msg err small'; el.textContent = e.message; }
    }, 350);
  };
  $('#cto').oninput = () => { setDraftTo(chainNow, $('#cto').value); checkCto(); };
  $('#cam').oninput = () => { d.amount = $('#cam').value; };
  if ($('#cto').value) checkCto();
  let min = 1;
  api(`/api/feehint?chain=${encodeURIComponent(curChain)}`).then((h) => {
    if (!$('#cfee')) return;
    min = h.min || 1;
    if (!$('#cfee').value) $('#cfee').value = String(min);
    const sug = h.suggest;
    $('#cfeehint').textContent = `At least ${String(min)} sat/vByte.${h.note ? ` ${h.note}` : ''}${sug && sug > min ? ` Suggested: ${String(sug)} sat/vByte.` : ''}`;
    if (sug && sug > min) { $('#cfeeuse').classList.remove('hidden'); $('#cfeeuse').onclick = () => { $('#cfee').value = String(sug); }; }
  }).catch(() => { if ($('#cfeehint')) $('#cfeehint').textContent = 'No fee level – the minimum fee of the chain applies.'; });
  $('#call').onclick = () => {
    all = !all;
    $('#call').classList.toggle('on', all);
    $('#cam').disabled = all;
    $('#cam').value = all ? 'all (minus fee)' : '';
  };
  $('#csend').onclick = async () => {
    const box = $('#sendbox'), to = $('#cto').value.trim(), amount = $('#cam').value.trim().replace(',', '.');
    const rate = Number(($('#cfee').value || String(min)).trim().replace(',', '.'));
    if (!to) return msg(box, 'Please enter an @name or an address.');
    if (!all && (!/^\d*\.?\d{0,8}$/.test(amount || 'x') || !Number(amount))) return msg(box, 'Please enter an amount (with a dot, at most 8 decimal places) – or “All”.');
    if (!(rate > 0)) return msg(box, 'Please enter a fee in sat/vByte.');
    if (rate < min) return msg(box, `The fee must be at least ${String(min)} sat/vByte (otherwise the node will not take it).`);
    busyNow = true; busy($('#csend'), true);
    try {
      if (!await unlock(box, 'To send, I need your password (it signs the transaction):')) return;
      msg(box, 'Building the transaction …', 'wait');
      const from = curAddr().address, type = curType(), c = cp();
      const key = W.keyFor(acct.words, c, type);
      if (W.addressOf(c, type, key) !== from) throw new Error('This address does not match your words – nothing sent.');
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
      const whom = offer.to_tag ? `${offer.to_tag} (${offer.to})` : offer.to;
      const eff = (offer.tx.fee / signed.vsize).toFixed(2);
      const ok = await confirmCard(box, `${offer.all ? 'All: ' : ''}Send ${pep(paid)} ${offer.unit} to ${whom}?`,
        [['Chain', name], ['From', `${from} (${W.TYPE_NAMES[type]})`], ['Amount', `${pep(paid)} ${offer.unit}`],
          ['Size', `${signed.vsize} vByte`], ['Fee', `${pep(offer.tx.fee)} ${offer.unit} (${signed.vsize} × ${String(rate)} + 1 sat = ${eff} sat/vByte)`],
          ['Total', `${pep(total)} ${offer.unit}`], ...(offer.all ? [['After', offer.left || curAddr()?.immature || curAddr()?.unchecked ? `coins that are not mature or not checked stay${offer.left ? `, and ${offer.left} small ones (too many for one transaction)` : ''}` : 'the address is empty']] : [])],
        'Send', offer.testnet ? '' : `REAL MONEY on ${name}. A payment cannot be undone – check the address carefully.`);
      if (!ok) { msg(box, 'Cancelled.', 'muted'); return; }
      const r = await api('/api/chainsend', { offer: offer.offer, hex: signed.hex });
      toast(`Sent: ${pep(paid)} ${offer.unit} (${String(r.txid).slice(0, 12)}…) – arrives with the next block.`);
      $('#cto').value = ''; $('#ctom').textContent = ''; drafts[chainNow] = { to: '', amount: '' }; sendName = ''; if (all) $('#call').click(); else $('#cam').value = '';
      setTimeout(() => { if (area() === 'wallet' && !busyNow) loadWallets(); }, 5000);
    } catch (e) { msg(box, e.message); toast(e.message, 'err'); } finally { busyNow = false; busy($('#csend'), false); }
  };
}

// @name-Pruefung beim Tippen: "@bob found ✓"
let toTimer = null;
function checkTo() {
  const el = $('#ptom'), v = $('#pto')?.value.trim();
  if (!el) return;
  clearTimeout(toTimer);
  if (!v) { el.textContent = ''; return; }
  if (looksAddr(v)) { el.className = 'msg muted small'; el.textContent = 'Address – checked when sending.'; return; }
  toTimer = setTimeout(async () => {
    const tag = clean(v);
    try {
      const k = await api(`/api/key?to=${encodeURIComponent(tag)}`);
      if ($('#pto')?.value.trim() !== v) return;
      if (k.error) { el.className = 'msg err small'; el.textContent = k.error; return; }
      el.className = 'msg ok small'; el.textContent = `@${k.tag || tag} found ✓ · ${String(k.address).slice(0, 12)}…`;
    } catch (e) { el.className = 'msg err small'; el.textContent = e.message; }
  }, 350);
}

let sendInsc = null;   // {id, name}: statt Coins eine eigene Inschrift senden
function sendFormTest() {
  const bal = me.confirmed + me.unconfirmed;
  $('#sendform').innerHTML = `<p class="muted" id="sendwhat">Coins to an @name or a ${esc(HN)} address.</p>
      <label for="pto">To</label><input id="pto" autocapitalize="none" spellcheck="false" placeholder="@name or address">
      <p class="msg muted small" id="ptom"></p>
      <div id="amt"><label for="pam">Amount (${HU})</label><input id="pam" inputmode="decimal" placeholder="e.g. 0.5"></div>
      <div class="row"><button type="button" id="psend" ${bal > 0 ? '' : 'disabled'}>Next</button><button type="button" class="alt hidden" id="pcancel">Send coins instead</button></div>
      ${bal > 0 ? '' : '<p class="muted small">Sending works once you have coins – see “First steps”.</p>'}`;
  const d = draft4(ACC);
  $('#pto').value = draftTo(ACC); $('#pam').value = d.amount;
  $('#pam').oninput = () => { d.amount = $('#pam').value; };
  sendForm();
  if ($('#pto').value) checkTo();
}
function sendForm() {
  const box = $('#sendbox');
  $('#amt').classList.toggle('hidden', !!sendInsc);
  $('#pcancel').classList.toggle('hidden', !sendInsc);
  $('#sendwhat').textContent = sendInsc ? `Give away inscription “${sendInsc.name}” – it then belongs to the recipient.` : `Coins to an @name or a ${HN} address.`;
  $('#pcancel').onclick = () => { sendInsc = null; sendForm(); };
  $('#pto').oninput = () => { setDraftTo(ACC, $('#pto').value); checkTo(); };
  $('#psend').onclick = async () => {
    const to = $('#pto').value.trim(), amount = $('#pam').value.trim().replace(',', '.');
    if (!to) return msg(box, 'Please enter a recipient.');
    if (!sendInsc && !/^\d*\.?\d{0,8}$/.test(amount || 'x')) return msg(box, 'Please enter an amount (with a dot, at most 8 decimal places).');
    busyNow = true; busy($('#psend'), true);
    try {
      if (!await unlock(box, 'To send, I need your password (it signs the transaction):')) return;
      msg(box, 'Building the transaction …', 'wait');
      const offer = await api('/api/pay', sendInsc ? { to, inscription: sendInsc.id } : { to, amount });
      const whom = offer.to_tag ? `@${offer.to_tag}` : offer.to;
      const what = sendInsc ? `Send inscription “${sendInsc.name}” to ${whom}?` : `Send ${pep(offer.sats)} ${HU} to ${whom}?`;
      msg(box, '', 'muted');
      const r = await signAndSend(box, offer, what, sendInsc ? [['Inscription', sendInsc.name]] : [['Amount', `${pep(offer.sats)} ${HU}`]]);
      if (!r) return;
      msg(box, '', 'muted');
      toast(`Sent to ${whom} – arrives with the next block.`);
      $('#pto').value = ''; $('#pam').value = ''; $('#ptom').textContent = ''; drafts[ACC] = { to: '', amount: '' }; sendName = ''; sendInsc = null; sendForm();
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
// Art eines Eintrags: aeltere Eintraege im Konto-Log tragen noch die deutschen Namen
const KINDS = { Senden: 'Sent', 'Inschrift senden': 'Inscription sent', 'App-Senden': 'Sent by app', Schluessel: 'Messenger key', Nachricht: 'Message', Startguthaben: 'Starter coins', erhalten: 'Received' };
const kindText = (k) => KINDS[k] || String(k ?? '').replace(/ beansprucht$/, ' claimed');
function drawHistory() {
  const el = $('#hist');
  if (!el || !histRows) return;
  if (!histRows.length) {
    el.innerHTML = `<div class="empty"><p>Nothing has happened yet.</p><p class="muted">Share your address or your @name, and the first incoming coins show up here.</p>
      <div class="row"><button type="button" class="alt" id="hcopy">Copy address</button></div></div>`;
    $('#hcopy').onclick = (e) => copy(me.address, e.target);
    return;
  }
  const rows = histRows.filter((r) => histFilter === 'all' || (histFilter === 'out') === (r.dir === 'out'));
  if (!rows.length) { el.innerHTML = `<p class="muted">${histFilter === 'in' ? 'Nothing received yet.' : 'Nothing sent yet.'}</p>`; return; }
  el.innerHTML = `<div class="list log">${rows.slice(0, 80).map((r) => {
    const out = r.dir === 'out';
    const who = out ? (r.to_tag ? `to @${r.to_tag}` : r.to ? `to ${r.to.slice(0, 10)}…` : '') : '';
    const state = r.confirmations === 0 ? '<span class="tag wait">unconfirmed</span>' : '';
    const when = r.at ? new Date(r.at * 1000).toLocaleString('en-US') : r.height ? `Block ${r.height}` : '';
    const amount = out ? (r.inscription ? 'Inscription' : r.sats ? `−${pep(r.sats + (r.fee || 0))}` : `−${pep(r.fee || 0)}`) : `+${pep(r.sats)}`;
    return `<div class="li"><div><b>${esc(kindText(r.kind))}</b> ${esc(who)} ${state}<div class="muted small"><span class="mono">${esc(when)}</span> · <span class="mono">${esc(String(r.txid).slice(0, 16))}…</span></div></div>
      <div class="amt ${out ? 'neg' : 'pos'}">${esc(amount)}</div></div>`;
  }).join('')}</div><p class="muted small">${esc(histNote)}${rows.some((r) => r.dir === 'out' && r.sats) ? ' Sent amounts include the fee.' : ''}</p>`;
}

async function inscriptions() {
  const el = $('#insc');
  let list;
  try { list = await api(`/r/inscriptions/${encodeURIComponent(me.address)}?limit=200`); } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; stat(2, '–'); return; }
  if (!el.isConnected) return;
  stat(2, String(list.length));
  if (!list.length) {
    el.innerHTML = '<div class="empty"><p>Your collection is still empty.</p><p class="muted">Apps can give you inscriptions – take a look at the apps.</p><div class="row"><button type="button" class="alt" id="toapps">Go to apps</button></div></div>';
    $('#toapps').onclick = () => { location.hash = 'apps'; };
    return;
  }
  el.innerHTML = `<div class="grid">${list.map((i) => {
    const name = (i.json && typeof i.json.name === 'string' && i.json.name) || `#${i.number}`;
    const img = /^image\//.test(i.contenttype || '') ? `<img src="/content/${esc(i.id)}" alt="" loading="lazy">` : `<div class="ph">${esc((i.contenttype || '?').split(/[/;]/)[1] || '?')}</div>`;
    return `<div class="card">${img}<div class="ct"><b>${esc(name)}</b><div class="muted small">#${esc(i.number)} · ${esc(i.contenttype || '')}</div>
      <div class="row tight"><a class="btnlink" href="/content/${esc(i.id)}" target="_blank" rel="noopener">View</a><button type="button" class="link give" data-id="${esc(i.id)}" data-name="${esc(name)}">Give away</button></div></div></div>`;
  }).join('')}</div><p class="muted small">${list.length} inscription${list.length === 1 ? '' : 's'} on ${esc(HN)}.</p>`;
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
  layout('apps', ['Search', 'Apps', 'Details'], 'M');
  P.L.innerHTML = `<div class="box"><h2>Search</h2>
      <input id="aq" type="search" placeholder="Name or description" value="${esc(appQuery)}" aria-label="Search apps">
      <div class="chips" id="af"><button type="button" data-f="all">All</button><button type="button" data-f="wallet">With wallet</button><button type="button" data-f="box">On the box</button></div></div>
    <div class="box"><h2>Recently opened</h2><div id="recent"><p class="muted small">Loading …</p></div></div>
    <div class="box"><p class="muted small">${me ? 'You play as @name. ' : 'You can also play without an account – as a guest. '}An app only sees your wallet once you agree; sending still asks every time.</p></div>`;
  P.M.innerHTML = '<div class="box"><h2>Apps</h2><div id="applist"><p class="muted">Loading …</p></div></div>';
  P.R.innerHTML = '<div class="box" id="appinfo"><h2>Details</h2><p class="muted">Pick an app.</p></div>';
  let apps, given = {};
  try { apps = await loadApps(); } catch (e) { $('#applist').innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (me) { try { given = (await api('/api/access')).wallet || {}; } catch { /* ohne Freigaben */ } }
  ticker();
  stats([['Apps', String(apps.length), ''], ['With wallet', String(apps.filter((a) => a.wallet).length), ''], ['Shared by you', me ? String(Object.keys(given).length) : '–', '']]);
  const draw = () => {
    const q = appQuery.toLowerCase();
    const shown = apps.filter((a) => (appFilter === 'all' || (appFilter === 'wallet' ? a.wallet : !a.card))
      && (!q || `${a.name} ${a.about || ''} ${a.by || ''}`.toLowerCase().includes(q)));
    if (!apps.length) { $('#applist').innerHTML = '<div class="empty"><p>No app is switched on right now.</p><p class="muted">Check back later.</p></div>'; return; }
    if (!shown.length) { $('#applist').innerHTML = '<p class="muted">No app matches the search.</p>'; return; }
    $('#applist').innerHTML = `<div class="grid apps big" data-keys>${shown.map((a) => `<button type="button" class="card appcard ${appSel === a ? 'on' : ''}" data-k="${esc(appKey(a))}">${art(a, 'cover')}
        <div class="ct"><b>${esc(a.name)}</b><div class="muted small">${a.by ? `by @${esc(a.by)}` : !a.card ? 'runs on the box' : '&nbsp;'}</div>
        <p class="desc">${esc(String(a.about || '').slice(0, 110)) || '<span class="muted">No description.</span>'}</p></div></button>`).join('')}</div>`;
    $('#applist').querySelectorAll('.appcard').forEach((c) => {
      const a = apps.find((x) => appKey(x) === c.dataset.k);
      c.onclick = () => { info(a); if (matchMedia('(max-width:700px)').matches) showPanel('R'); };
      c.ondblclick = () => { recent(appKey(a)); window.open(a.url || `/app/?id=${a.card}`, "_blank", "noopener"); };
      c.onkeydown = (e) => { if (e.key === 'Enter' && e.shiftKey) { e.preventDefault(); c.ondblclick(); } };
    });
  };
  const drawRecent = () => {
    const keys = store.get('arcade-recent-apps', []);
    const list = keys.map((k) => apps.find((a) => appKey(a) === k)).filter(Boolean);
    $('#recent').innerHTML = list.length
      ? `<div class="list">${list.map((a) => `<button type="button" class="li conv rec" data-k="${esc(appKey(a))}"><span><b>${esc(a.name)}</b></span><span class="tag">open</span></button>`).join('')}</div>`
      : '<p class="muted small">None yet – open an app and it shows up here (remembered only in this browser).</p>';
    $('#recent').querySelectorAll('.rec').forEach((b) => { b.onclick = () => info(apps.find((a) => appKey(a) === b.dataset.k)); });
  };
  const info = (a) => {
    appSel = a;
    const k = a.card && given[a.card];
    $('#appinfo').innerHTML = `<div class="apphead"><h2>${esc(a.name)}</h2>${a.version ? `<span class="muted small">v${esc(a.version)}</span>` : ''}</div>
      <div class="appart">${a.cover || a.icon ? `<img src="${esc(a.cover || a.icon)}" alt="">` : `<span>${esc(initials(a))}</span>`}</div>
      ${a.by ? `<p class="muted small">by @${esc(a.by)}</p>` : !a.card ? '<p class="muted small">runs here on the box</p>' : ''}
      <p class="about">${esc(String(a.about || '').slice(0, 600)) || '<span class="muted">No description.</span>'}</p>
      <div class="row"><a class="btn wide" id="openapp" href="${openUrl(a)}" target="_blank" rel="noopener">Open</a></div>
      ${me && a.card ? `<div class="kv access"><b>Wallet</b><span>${k ? `This app sees your wallet <span class="tag ok">yes</span> <button type="button" class="link" id="revoke">revoke</button>` : `This app sees your wallet <span class="tag">no</span>${a.wallet ? '<br><span class="muted small">It asks for it when you open it.</span>' : ''}`}</span></div>`
        : a.wallet ? '<p class="muted small">May ask for your wallet – only with your consent.</p>' : ''}`;
    $('#openapp').onclick = () => recent(appKey(a));
    if ($('#revoke')) $('#revoke').onclick = async () => {
      try { await api(`/api/access/${a.card}`, { wallet: false }); delete given[a.card]; toast(`${a.name} no longer sees your wallet.`); stat(2, String(Object.keys(given).length)); info(a); } catch (e) { toast(e.message, 'err'); }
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
  layout('arcade', ['Account', 'Access', 'Security'], 'M');
  const held = me.held;
  const src = me.source === 'here' ? 'created here' : me.source === 'words' ? 'brought here with your 12 words' : me.source ? `taken over from ${me.source}` : '–';
  P.L.innerHTML = `<div class="box"><h2>Account</h2>
      <div class="kv"><b>@name</b><span>${held ? `@${esc(held)} <span class="tag ok">on the chain</span>` : me.pending ? `@${esc(me.pending.tag)} <span class="tag wait">being claimed</span>` : `@${esc(me.tag)} <span class="tag">not claimed yet</span>`}</span>
      <b>Address</b><span class="mono small brk">${esc(me.address)}</span>
      <b>Account</b><span>${esc(src)}</span>
      <b>Sign-in key</b><span class="mono small brk">${esc(me.pubkey.slice(0, 16))}…</span>
      <b>Messenger</b><span>${me.msgkey ? `Key published (block ${esc(me.msgkey.height)})` : 'not turned on yet'}</span></div>
      <p class="muted small">Your account is your 12 words. The box only keeps them, encrypted with your password – so you can sign in with @name and password on any device and at other arcades too. The box cannot open them.</p></div>`;
  P.M.innerHTML = `<div class="box" id="accbox"><h2>Wallet access</h2><p class="muted">Apps you show your wallet to (address, balance, inscriptions). Sending still asks every time.</p><div id="acc"><p class="muted">Loading …</p></div></div>
    <div class="box"><h2>This arcade</h2>
      <div class="kv"><b>Address</b><span class="mono">${esc(location.host)}</span>
      <b>System</b><span>ArcadeOS</span>
      <b>Network</b><span>${HN} · own node, every block checked here</span>
      <b>Apps</b><span id="arcapps">…</span></div></div>`;
  P.R.innerHTML = `<div class="box" id="pwbox"><h2>Change password</h2>
      <p class="muted">Your wallet is re-encrypted here in the browser with the new password. Your 12 words stay the same.</p>
      <label for="opw">Current password</label><input id="opw" type="password" autocomplete="current-password">
      <label for="npw">New password (at least ${C.MIN_PASSWORD} characters)</label><input id="npw" type="password" autocomplete="new-password">
      <label for="npw2">Repeat new password</label><input id="npw2" type="password" autocomplete="new-password">
      <div class="row"><button type="button" id="pwgo">Change password</button></div>
      <p class="muted small">Forgot your password? Sign out, then “Forgot password?” – with your 12 words.</p></div>
    <div class="box" id="wordsbox"><h2>Your 12 words</h2><p class="muted">Only after your password, and only here in the browser. Make sure nobody is watching.</p>
      <div class="row"><button type="button" class="alt" id="showw">Show your 12 words</button></div></div>
    <div class="box"><h2>Sign out</h2><p class="muted">Ends the session on the box and forgets the keys in this browser.</p><div class="row"><button type="button" class="alt" id="out">Sign out</button></div></div>`;
  stats([['Account', me.source === 'here' ? 'created here' : me.source === 'words' ? 'from 12 words' : me.source ? 'taken over' : '–', ''], ['@name', held ? 'on the chain' : me.pending ? 'in progress' : 'open', ''], ['Access', '…', '']]);
  $('#out').onclick = logout;
  $('#pwgo').onclick = changePassword;
  $('#showw').onclick = showWords;
  loadApps().then((a) => { if ($('#arcapps')) $('#arcapps').textContent = `${a.length} enabled`; ticker(); }).catch(() => {});
  access();
}

// "12 Woerter anzeigen" nur nach dem Passwort (auch wenn das Konto schon entsperrt ist)
async function showWords() {
  const box = $('#wordsbox');
  const pw = await askPassword(box, 'Password to show your 12 words:');
  if (!pw) return;
  try {
    msg(box, 'Opening …', 'wait');
    const w = await api(`/signin/${encodeURIComponent(me.tag)}`);
    let words;
    try { words = await C.arcadeOpen(w.blob, pw); } catch { throw new Error('The password is wrong.'); }
    msg(box, '', 'muted');
    box.querySelector('.shown')?.remove();
    const d = document.createElement('div');
    d.className = 'shown warnbox';
    d.innerHTML = `<div class="words">${words.split(' ').map((x) => `<span>${esc(x)}</span>`).join('')}</div><div class="row"><button type="button" class="alt" id="hidew">Hide again</button></div>`;
    box.appendChild(d);
    const hide = () => d.remove();
    $('#hidew').onclick = hide;
    setTimeout(hide, 120000);   // spaetestens nach 2 Minuten wieder weg
  } catch (e) { msg(box, e.message); }
}

async function changePassword() {
  const box = $('#pwbox'), old = $('#opw').value, pw = $('#npw').value;
  if (!old) return msg(box, 'Please enter your current password.');
  if ([...pw].length < C.MIN_PASSWORD) return msg(box, `The new password needs at least ${C.MIN_PASSWORD} characters.`);
  if (pw !== $('#npw2').value) return msg(box, 'The new passwords do not match.');
  busyNow = true; busy($('#pwgo'), true);
  try {
    msg(box, 'Opening your wallet with the current password …', 'wait');
    const w = await api(`/signin/${encodeURIComponent(me.tag)}`);
    let words;
    try { words = await C.arcadeOpen(w.blob, old); } catch { throw new Error('The current password is wrong.'); }
    const a = C.fullAccount(words);
    if (a.login.pubkey !== me.pubkey) throw new Error('This wallet does not match your account.');
    msg(box, 'Re-encrypting (a few seconds) …', 'wait');
    const blob = await C.arcadeSeal(a.words, pw);
    if (await C.arcadeOpen(blob, pw) !== a.words) throw new Error('Encryption failed.');
    const ch = await api('/api/challenge');
    await api('/api/password', { blob, nonce: ch.nonce, sig: C.signLogin(a.login.secret, ch.message) });
    acct = a;
    $('#opw').value = $('#npw').value = $('#npw2').value = '';
    msg(box, '', 'muted');
    toast('Password changed – from now on you sign in with the new one.');
  } catch (e) { msg(box, e.message); } finally { busyNow = false; busy($('#pwgo'), false); }
}

async function access() {
  const el = $('#acc');
  let given, apps = [];
  try { given = (await api('/api/access')).wallet || {}; } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; stat(2, '–'); return; }
  try { apps = await loadApps(); } catch { /* Namen fehlen dann */ }
  const cards = Object.keys(given);
  stat(2, String(cards.length));
  if (!cards.length) { el.innerHTML = '<div class="empty"><p class="muted">No app sees your wallet. If an app asks for it, you decide when you open it.</p></div>'; return; }
  el.innerHTML = `<div class="list">${cards.map((c) => {
    const a = apps.find((x) => x.card === c);
    return `<div class="li"><div><b>${esc(a ? a.name : `App ${c.slice(0, 12)}…`)}</b>${a ? '' : ' <span class="tag">no longer offered</span>'}<div class="muted small">allowed on ${esc(new Date(given[c] * 1000).toLocaleString('en-US'))}</div></div>
      <button type="button" class="alt rv" data-c="${esc(c)}">Revoke</button></div>`;
  }).join('')}</div>`;
  el.querySelectorAll('.rv').forEach((b) => {
    b.onclick = async () => {
      busy(b, true);
      try { await api(`/api/access/${b.dataset.c}`, { wallet: false }); toast('Access revoked.'); access(); } catch (e) { msg($('#accbox'), e.message); busy(b, false); }
    };
  });
}

async function logout() {
  await api('/api/logout', {}).catch(() => {});
  acct = null; me = null; forgetKeys(); inbox = { next: 0, mine: [], keys: {}, seen: new Set() };
  sentMem.length = 0; unread = 0; conv = null; unseen.clear();
  try { window.history.replaceState(null, '', location.pathname); } catch { /* egal */ }
  toast('Signed out.');
  start();
}

// Nach dem Neuladen sind die Schluessel weg (nur die Sitzung bleibt): einmal mit dem Passwort entsperren
async function unlock(box, why = 'To sign, I need your password once more:') {
  if (acct) return true;
  const pw = await askPassword(box, why);
  if (!pw) return false;
  try {
    msg(box, 'Unlocking …', 'wait');
    const m = await api('/api/me');
    const w = await api(`/signin/${encodeURIComponent(m.tag)}`);
    acct = C.fullAccount(await C.arcadeOpen(w.blob, pw));
    msg(box, '', 'muted');
    publishProofs();
    return true;
  } catch (e) { msg(box, e.message); return false; }
}

// Wallet-Beweise wie arcade-v1 (walletproofs.rs, A:// op 7): je Coin signiert die Legacy-Adresse des ersten Schluessels
// (m/44'/<Coin-Type>'/0'/0/0), dass sie zur ARCADE-Adresse des Kontos gehoert; so zahlen andere an @name auf jeder Coin.
// Nur nach dem Unlock (die Schluessel sind dann im Tab) und nur, wenn der Satz auf der Kette ein anderer ist; danach
// hoechstens einmal je Stunde nachgesehen (v1 RESEND_AFTER). Die Box baut je Datensatz die Transaktion, der Browser
// prueft, dass sie nur den Datensatz und das eigene Wechselgeld enthaelt, und signiert. Fehlt tARC: still, beim
// naechsten Unlock wieder.
let proofsAt = 0, proofsBusy = false;
async function publishProofs() {
  if (!acct || proofsBusy || Date.now() - proofsAt < 3600e3) return;
  proofsBusy = true;
  try {
    const st = await api('/api/walletproofs');
    if (st.known_from == null || st.tip + 1 < st.known_from) return;
    const want = st.coins.map((c) => {
      const cc = { chain: c.key, coin: c.coin, pkh: c.pkh, testnet: false };
      const k = W.keyFor(acct.words, cc, 'legacy');
      return { coin: c.key, address: W.addressOf(cc, 'legacy', k), priv: k.priv };
    });
    const have = new Set(st.proven.map((x) => `${x[0]} ${x[1]}`));
    if (want.length === have.size && want.every((x) => have.has(`${x.coin} ${x.address}`))) { proofsAt = Date.now(); return; }
    const te = new TextEncoder(), dsha = (b) => C.sha256(C.sha256(b)), magic = te.encode(st.magic);
    const set = Math.max(Math.floor(Date.now() / 1000), st.set + 1);
    const setBytes = new Uint8Array(8); new DataView(setBytes.buffer).setBigUint64(0, BigInt(set));
    const parts = [];
    for (let i = 0; i < want.length; i += st.max) parts.push(want.slice(i, i + st.max));
    let used = new Set(), sent = 0;
    for (const part of parts) {
      const entries = part.map((x) => {
        const m = te.encode(`ARCADE wallet proof: ${st.owner} holds ${x.coin} ${x.address}`);
        const s = C.secp256k1.sign(dsha(C.concatBytes(Uint8Array.of(magic.length), magic, Uint8Array.of(m.length), m)), x.priv, { prehash: false, format: 'recovered' });
        const coin = te.encode(x.coin), addr = te.encode(x.address);
        return C.concatBytes(Uint8Array.of(coin.length), coin, Uint8Array.of(addr.length), addr, Uint8Array.of(31 + s[0]), s.subarray(1));
      });
      const body = C.bytesToHex(C.concatBytes(setBytes, ...entries));
      let offer = null;
      for (let n = 0; n < 20; n++) {
        offer = await api('/api/walletproofs', { body });
        if (!offer.tx.inputs.some((i) => used.has(`${i.txid}:${i.vout}`))) break;
        offer = null;
        await new Promise((res) => setTimeout(res, 3000));
      }
      if (!offer) throw new Error('the box does not know the previous record yet');
      // nur der Datensatz (OP_RETURN mit genau diesem Koerper) und Wechselgeld an das eigene Konto
      const own = offer.tx.inputs[0].script, other = offer.tx.outputs.filter((o) => o.script !== own);
      if (offer.tx.chain !== ACC || other.length !== 1 || other[0].value !== 0 || !other[0].script.startsWith('6a') || !other[0].script.endsWith(body)) throw new Error('unexpected offer – nothing signed');
      await api('/api/send', { offer: offer.offer, hex: C.signTx(offer.tx, acct) });
      offer.tx.inputs.forEach((i) => used.add(`${i.txid}:${i.vout}`));
      sent += 1;
    }
    proofsAt = Date.now();
    toast(`Published proofs of your ${want.length} coin addresses on ARCADE (${sent} records) – others can now pay you by @name on every coin.`);
  } catch (e) { console.warn('wallet proofs:', e.message); } finally { proofsBusy = false; }
}

// Angebot der Box pruefen lassen, in der eigenen Karte bestaetigen, signieren, senden.
// Kosten = alles, was nicht an uns zurueckgeht.
async function signAndSend(box, offer, what, lines = [], note = '') {
  const own = offer.tx.inputs[0].script;
  const spent = offer.tx.inputs.reduce((a, i) => a + i.amount, 0) - offer.tx.outputs.filter((o) => o.script === own).reduce((a, o) => a + o.value, 0);
  if (offer.tx.chain !== ACC) throw new Error('The offer is not on ARCADE – nothing sent.');
  const rows = [...lines, ['Fee', `${pep(offer.tx.fee)} ${HU}`], ['Total', `${pep(spent)} ${HU} (Testnet)`]];
  if (note) rows.push(['Note', note]);
  if (!await confirmCard(box, what, rows)) { msg(box, 'Cancelled.', 'muted'); return null; }
  const hex = C.signTx(offer.tx, acct);
  return api('/api/send', { offer: offer.offer, hex });
}

async function claim(tag, btn) {
  const box = btn.closest('.box');
  if (!await unlock(box)) return;
  busy(btn, true);
  try {
    msg(box, 'Building the transaction …', 'wait');
    const offer = await api('/api/claim', { tag });
    msg(box, '', 'muted');
    if (offer.tx.chain !== ACC) throw new Error('The offer is not on ARCADE – nothing sent.');
    const crow = [['Chain', 'ARCADE – names live there for the whole network'], ['Fee', `${pep(offer.tx.fee)} ${HU} (Testnet)`]];
    if (!await confirmCard(box, `Claim @${offer.tag}?`, crow, 'Claim')) { busy(btn, false); return msg(box, 'Cancelled.', 'muted'); }
    const hex = C.signTx(offer.tx, acct);
    await api('/api/send', { offer: offer.offer, hex });
    toast(`@${offer.tag} is being claimed – done with the next block.`);
    home();
  } catch (e) { msg(box, e.message); busy(btn, false); }
}

// ------------------------------------------------------------------ C: Nachrichten wie ein Messenger – Conversations · Chat + Schreiben · Gegenueber
// Nachrichten liegen verschluesselt auf der Chain (auf ARCADE, der Heimat, bezahlt in tARC). Der Browser probiert jede, ob sie an dich geht;
// die Box sieht nie, was drinsteht oder an wen. Gesendetes zeigt die eigene Kopie IN DER CHAIN (an den eigenen Schluessel,
// wie arcade-v1); weder die Box noch der Browser speichern Kopien (User 2026-12-01). Alte Browser-Kopien werden geloescht.
try { Object.keys(localStorage).filter((k) => k.startsWith('arcade-sent:')).forEach((k) => localStorage.removeItem(k)); } catch { /* egal */ }
// Der Messenger-Schluessel liegt nur im Speicher dieses Tabs (acct, User 2026-12-08: alles erst nach Unlock); nach dem
// Neuladen braucht auch das Lesen wieder das Passwort. Frueher im Browser gemerkte Schluessel werden geloescht.
try { Object.keys(localStorage).filter((k) => k.startsWith('arcade-msgkey:')).forEach((k) => localStorage.removeItem(k)); } catch { /* egal */ }
function msgKey() { return acct ? acct.msg : null; }
function forgetKeys() { try { Object.keys(localStorage).filter((k) => k.startsWith('arcade-msgkey:') || k.startsWith('arcade-main:') || k.startsWith('arcade-addrs:')).forEach((k) => localStorage.removeItem(k)); } catch { /* egal */ } }
// Gerade Gesendetes, nur in diesem Tab und nur bis seine Ketten-Kopie im Block ist (nirgends gespeichert)
const sentMem = [];
function sentList() {
  const have = new Set(inbox.mine.filter((x) => x.own).map((x) => x.txid));
  return sentMem.filter((m) => !(m.copy && have.has(m.copy)));
}
const unseen = new Set();   // txids, die in diesem Tab neu ankamen und noch nicht angesehen wurden
const who = (pub) => { const k = inbox.keys[pub]; return k ? (k.tag ? `@${k.tag}` : (k.name || `${k.address.slice(0, 10)}…`)) : `unknown (${pub.slice(0, 8)})`; };
let conv = null;      // gewaehlte Unterhaltung (Name wie in der Liste) oder null = Inbox (alle)
let convQuery = '';
let composeNew = false;   // "+ New conversation": Mitte zeigt das Schreibfeld mit "An"

function allMessages() {
  return [
    ...inbox.mine.map((x) => ({ in: !x.own, txid: x.txid, who: x.own ? (x.to ? (inbox.keys[x.to] || !x.toAddress ? who(x.to) : `${x.toAddress.slice(0, 10)}…`) : 'Note to yourself') : who(x.sender), text: x.text, file: x.file, when: `Block ${x.h}`, sort: x.h * 1e13 })),
    ...sentList().map((x) => ({ in: false, txid: x.txid, who: `@${x.to}`, text: x.text, when: 'just now · waiting for the block', sort: Infinity })),
  ].sort((a, b) => b.sort - a.sort);
}

async function msgsArea() {
  layout('msgs', ['Conversations', 'Chat', 'Contact'], conv ? 'M' : 'L');
  // Nachrichten kosten tARC auf der Konto-Adresse (ARCADE)
  const bal = me.confirmed + me.unconfirmed;
  const mk = msgKey(me);
  if (!mk) {
    P.L.innerHTML = '<div class="box"><h2>Conversations</h2><p class="muted">Visible once opened.</p></div>';
    P.M.innerHTML = `<div class="box" id="msgbox"><h2>Messages</h2><p class="muted">To read them you need your key – it stays in your browser.</p><div class="row"><button type="button" id="un">Open messages</button></div></div>`;
    showPanel('M');
    $('#un').onclick = async () => { busyNow = true; const ok = await unlock($('#msgbox'), 'Password to open your messages:'); busyNow = false; if (ok) msgsArea(); };
    return;
  }
  const mine = mk.pubkey, on = me.msgkey && me.msgkey.pubkey === mine;
  P.L.innerHTML = `<div class="box"><h2>Conversations</h2>
      <input id="cq" type="search" placeholder="Search" value="${esc(convQuery)}" aria-label="Search conversations">
      <div class="row tight"><button type="button" class="alt wide" id="newc">+ New conversation</button></div>
      <div id="convs"><p class="muted">Searching …</p></div></div>`;
  P.M.innerHTML = `<div class="box chatbox"><h2 id="chath">Inbox</h2><div id="list" class="chat"><p class="muted">Looking for your messages …</p></div></div>
    <div class="box composer" id="msgbox">
      <div id="towrap"><label for="to">To</label><div class="at"><input id="to" autocapitalize="none" spellcheck="false" placeholder="name"></div><p class="msg muted small" id="tom"></p></div>
      <label for="tx" class="sr">Message</label><textarea id="tx" rows="3" maxlength="7000" placeholder="Write a message …"></textarea>
      <div class="row"><button type="button" id="snd" ${bal > 0 ? '' : 'disabled'}>Send</button><span class="muted small grow">Encrypted on the chain; only the recipient can read it. Small testnet fee.</span></div>
      ${bal > 0 ? '' : '<p class="muted small">Messages are written on the ARCADE chain. To send you need some tARC (Wallet → First steps).</p>'}</div>`;
  P.R.innerHTML = `<div id="peer"></div>
    <div class="box" id="annbox"><h2>Messenger</h2>${on ? `<p class="msg ok">On – your key is published${me.msgkey ? ` (block ${esc(me.msgkey.height)})` : ''}.</p>`
      : `${me.msgkey ? '<p class="msg wait">A different messenger key is published for your address (e.g. from another arcade). This browser cannot read messages sent to the old one.</p>'
        : '<p class="muted">So that people can write to you, publish your messenger key on the chain once (small testnet fee).</p>'}
        <div class="row"><button type="button" id="ann" ${bal > 0 ? '' : 'disabled'}>${me.msgkey ? 'Publish my key again' : 'Turn on messenger'}</button></div>`}</div>`;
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
      msg(box, 'Building the transaction …', 'wait');
      const offer = await api('/api/announce', { pubkey: mine });
      msg(box, '', 'muted');
      if (await signAndSend(box, offer, 'Publish messenger key?')) toast('Sent – from the next block on, people can write to you.');
    } catch (e) { msg(box, e.message); }
  };
  $('#snd').onclick = async () => { busyNow = true; try { await sendNow(); } finally { busyNow = false; } };
  const sendNow = async () => {
    const box = $('#msgbox');
    const to = conv && conv.startsWith('@') && !composeNew ? conv.slice(1) : clean($('#to').value), text = $('#tx').value.trim();
    if (!to) return msg(box, 'To whom? Please enter an @name.');
    if (!text) return msg(box, 'Please write a message.');
    try {
      msg(box, `Looking up the key of @${to} …`, 'wait');
      const k = await api(`/api/key?to=${encodeURIComponent(to)}`);
      if (k.error) return msg(box, k.error);
      if (!k.pubkey) return msg(box, `@${to} has not published a messenger key yet.`);
      if (!await unlock(box, 'To send, I need your password (it signs the transaction):')) return;
      const payload = C.arcmSeal(acct.msg, k.pubkey, text);
      const offer = await api('/api/message', { payload, coinpub: acct.pub });
      msg(box, '', 'muted');
      const self = k.pubkey === acct.msg.pubkey;
      const r = await signAndSend(box, offer, `Send message to @${k.tag || to}?`, [['Length', `${[...text].length} characters`]],
        self ? '' : 'Plus your own copy on the chain (like arcade-v1) – a second small fee.');
      if (!r) return;
      msg(box, self ? '' : 'Sent – putting your copy on the chain …', self ? 'muted' : 'wait');
      let copyId = null;
      // an sich selbst: die Nachricht IST schon die eigene Kopie (wie arcade-v1)
      if (!self) try { copyId = await copyToChain(k, text, offer.tx); } catch (e) { toast(`Sent, but your copy on the chain did not go out: ${e.message} – only this tab shows it as sent.`, 'err'); }
      sentMem.push({ to: k.tag || to, text, txid: r.txid, copy: copyId, at: Date.now() });
      $('#tx').value = ''; draft.tx = '';
      msg(box, '', 'muted');
      toast(copyId || self ? `Sent to @${k.tag || to} – arrives with the next block.` : `Sent to @${k.tag || to}.`);
      if (composeNew) { composeNew = false; conv = `@${k.tag || to}`; }
      showList(me);
    } catch (e) { msg(box, e.message); }
  };
  await pollMsgs(me, true);
}

// "An" beim Neuen pruefen: "@bob found ✓" bzw. "hat noch keinen Messenger"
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
      el.textContent = k.pubkey ? `@${k.tag || tag} found ✓` : `@${k.tag || tag} has not turned on the messenger yet.`;
    } catch (e) { el.className = 'msg err small'; el.textContent = e.message; }
  }, 350);
}

// Eigene Kopie des Gesendeten in die Chain, wie arcade-v1 (msgsvc::send): an den EIGENEN Schluessel versiegelt, als
// ARCB-Body (content.rs) mit "to" (Schluessel des Empfaengers) und "to_address" - so zeigt jede Arcade sie als gesendet.
// Eine zweite Transaktion: sie darf keine Coins der ersten nehmen; bis die Box die erste im Pool kennt, wird gewartet.
async function copyToChain(k, text, firstTx) {
  const json = new TextEncoder().encode(JSON.stringify({ text, to: k.pubkey, to_address: k.address }));
  if (json.length > 0xffff) throw new Error('too long');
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
  throw new Error('the box still does not know the first transaction after 60 s');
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
      navMenu(area());   // der Knopf zeigt die Zahl neuer Nachrichten
    }
    toast(fresh === 1 ? 'New message' : `${fresh} new messages`);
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
  if (m[1]) return `left the group “${name}”.`;
  return `Invitation to the group “${name}” (${(g.members || []).length} members) – this arcade cannot open groups yet.`;
}

function showList(m) {
  const el = $('#list');
  if (!el) return;
  const all = allMessages();
  // Conversations links: je Gegenueber, neueste zuerst, ungelesene markiert, Suche
  const byWho = new Map();
  for (const r of all) { const c = byWho.get(r.who) || { n: 0, last: r, unseen: 0 }; c.n++; if (unseen.has(r.txid)) c.unseen++; byWho.set(r.who, c); }
  if (conv) for (const r of all) if (r.who === conv) unseen.delete(r.txid);   // angesehen
  const cv = $('#convs');
  if (cv) {
    const q = convQuery.trim().toLowerCase();
    const list = [...byWho].filter(([w, c]) => !q || w.toLowerCase().includes(q) || shown(c.last.text).toLowerCase().includes(q));
    cv.innerHTML = byWho.size
      ? `<div class="list convs" data-keys><button type="button" class="li conv ${conv || composeNew ? '' : 'on'}" data-k="" data-w=""><span><b>Inbox</b><span class="muted small">all messages</span></span><span class="tag">${all.length}</span></button>${list.map(([w, c]) => `<button type="button" class="li conv ${conv === w ? 'on' : ''} ${c.unseen && conv !== w ? 'new' : ''}" data-k="${esc(w)}" data-w="${esc(w)}"><span><b>${esc(w)}</b><span class="muted small brk">${c.last.in ? '' : 'You: '}${esc(shown(c.last.text).slice(0, 48))}</span></span><span class="tag">${c.unseen && conv !== w ? `${c.unseen} new` : c.n}</span></button>`).join('')}</div>
        ${list.length ? '' : '<p class="muted small">No conversation matches the search.</p>'}`
      : '<div class="empty"><p class="muted">No conversations yet.</p><p class="muted small">Write to someone – with “+ New conversation”.</p></div>';
    cv.querySelectorAll('.conv').forEach((b) => {
      b.onclick = () => { conv = b.dataset.w || null; composeNew = false; showList(m); showPanel('M'); if (conv) $('#tx')?.focus(); };
    });
  }
  // Mitte: gewaehlte Unterhaltung als Chat (neueste unten), sonst der Inbox (neueste oben)
  const chat = conv && !composeNew;
  $('#chath').textContent = composeNew ? 'New conversation' : chat ? conv : 'Inbox';
  $('#towrap').classList.toggle('hidden', chat);
  const rows = chat ? all.filter((r) => r.who === conv).reverse() : composeNew ? [] : all;
  el.classList.toggle('thread', chat);
  if (composeNew) el.innerHTML = '<p class="muted">To whom? Enter an @name below and start writing.</p>';
  else if (!rows.length) el.innerHTML = '<div class="empty"><p>No messages yet.</p><p class="muted">Write to someone – with “+ New conversation” on the left. When someone writes to you, it shows up here.</p></div>';
  else {
    el.innerHTML = rows.map((r) => `<div class="m ${r.in ? 'in' : 'out'}">${chat ? '' : `<div class="mh"><b>${r.in ? 'from' : 'to'} ${esc(r.who)}</b></div>`}
      <div class="mt">${esc(shown(r.text))}${r.file ? `<p class="muted">[Attachment: ${esc(r.file.name)} – not supported yet]</p>` : ''}</div>
      <div class="mw">${esc(r.when)}${!chat && r.who.startsWith('@') ? ` · <button type="button" class="link op" data-w="${esc(r.who)}">${r.in ? 'Reply' : 'Open'}</button>` : ''}</div></div>`).join('');
    el.querySelectorAll('.op').forEach((b) => { b.onclick = () => { conv = b.dataset.w; showList(m); $('#tx')?.focus(); }; });
  }
  if (chat) requestAnimationFrame(() => { P.M.scrollTop = P.M.scrollHeight; });
  peerInfo(byWho);
  const n = byWho.size, newN = [...byWho.values()].reduce((a, c) => a + c.unseen, 0);
  const on = me.msgkey && msgKey(me) && me.msgkey.pubkey === msgKey(me).pubkey;
  stats([['Conversations', String(n), ''], ['Unread', String(newN), ''], ['Messenger', on ? 'on' : 'off', '']]);
}

// Rechts: das Gegenueber (@name, Adresse, Schluessel), "Coins an @name senden"
function peerInfo() {
  const el = $('#peer');
  if (!el) return;
  if (!conv || composeNew) {
    el.innerHTML = '<div class="box"><h2>Contact</h2><p class="muted">Pick a conversation on the left – this shows who you are writing with.</p></div>';
    return;
  }
  const k = conv.startsWith('@') ? Object.values(inbox.keys).find((x) => x.tag && `@${x.tag}` === conv) : null;
  el.innerHTML = `<div class="box"><h2>Contact</h2><p class="name small-name">${esc(conv)}</p>
    <div class="kv">${k ? `<b>Address</b><span class="mono small brk">${esc(k.address)}</span><b>Messenger</b><span><span class="tag ok">Key published</span></span>`
      : conv.startsWith('@') ? '<b>Messenger</b><span class="muted small">Key is looked up when sending</span>' : '<b>Note</b><span class="muted small">No @name – you can only reply to an @name.</span>'}</div>
    ${conv.startsWith('@') ? '<div class="row"><button type="button" class="alt" id="paypeer">Send coins to ' + esc(conv) + '</button><p class="muted small">On the coin chosen in the wallet; on other coins than ARCADE when ' + esc(conv) + ' has proven an address there.</p></div>' : ''}</div>`;
  if ($('#paypeer')) $('#paypeer').onclick = () => { sendName = conv; draft4(curChain).to = ''; focusAmount = true; location.hash = 'wallet'; };
}

// Beim Laden: angemeldet (Sitzung) -> Konto; sonst Anmelden, oder die Apps, wenn #apps in der Adresse steht
lamp('wait', 'checking …');
api('/api/me').then(() => home()).catch((e) => { if (e.status === 401 || e.status === 404) lamp('ok', 'ready'); return location.hash === '#apps' ? guest() : start(); });
