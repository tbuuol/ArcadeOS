// LiteWorldsQuest ArcadeOS: die Nutzer-Seite (Wallet, Nachrichten, Apps, Deine Arcade). Konten wie in den Arcades: 12 Woerter, im Browser mit dem Passwort verschluesselt;
// die Box bewahrt nur dieses verschluesselte Wallet unter dem @name auf und kann es nicht oeffnen. Anmelden mit
// @name + Passwort, auch fuer Konten anderer Arcades (die Box holt das Wallet dort, wenn sie es nicht hat).
import * as C from './crypto.js?v=6';

const $ = (s) => document.querySelector(s);
const view = $('#view');
let acct = null;      // entsperrtes Konto (nur in diesem Tab): {words, priv, pub, address, login, msg}
let timer = null;
const draft = { to: '', tx: '' };   // halb geschriebene Nachricht ueberlebt das Auffrischen
let inbox = { next: 0, mine: [], keys: {}, seen: new Set() };   // entschluesselte Nachrichten (nur in diesem Tab)
const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const pep = (s) => (Number(s || 0) / 1e8).toLocaleString('de-DE', { maximumFractionDigits: 8 });
const clean = (t) => String(t || '').trim().replace(/^@/, '').toLowerCase();

async function api(path, body) {
  const r = await fetch(path, body === undefined ? { cache: 'no-store', credentials: 'same-origin' }
    : { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const j = await r.json().catch(() => ({ error: `HTTP ${r.status}` }));
  if (!r.ok) { const e = new Error(j.error || `HTTP ${r.status}`); e.status = r.status; throw e; }
  return j;
}
function msg(el, text, cls = 'err') { const m = el.querySelector('.msg') || el.appendChild(document.createElement('p')); m.className = `msg ${cls}`; m.textContent = text; }
function busy(btn, on) { btn.disabled = on; }

// ------------------------------------------------------------------ Anmelden / neues Konto
function start(tab = 'in') {
  clearInterval(timer);
  me = null;
  if (location.hash) { try { window.history.replaceState(null, '', location.pathname); } catch { /* egal */ } }
  view.innerHTML = `<div class="tabs"><button data-t="in" class="${tab === 'in' ? 'on' : ''}">Anmelden</button><button data-t="new" class="${tab === 'new' ? 'on' : ''}">Neues Konto</button></div><div id="pane"></div>
    <div class="box guestbox"><p><b>Nur spielen?</b> Das geht auch ohne Konto, als Gast.</p><div class="row"><button class="alt" id="asguest">Apps ansehen</button></div></div>`;
  view.querySelectorAll('.tabs button').forEach((b) => { b.onclick = () => start(b.dataset.t); });
  $('#asguest').onclick = () => { location.hash = 'apps'; };
  tab === 'in' ? signinPane() : signupPane();
}

function signinPane() {
  $('#pane').innerHTML = `<div class="box"><h2>Anmelden</h2>
    <p class="muted">Mit deinem @name und Passwort – auch wenn du dein Konto in einer anderen Arcade angelegt hast.</p>
    <label for="tg">@name</label><div class="at"><input id="tg" autocomplete="username" autocapitalize="none" spellcheck="false"></div>
    <label for="pw">Passwort</label><input id="pw" type="password" autocomplete="current-password">
    <div class="row"><button id="go">Anmelden</button></div>
    <div class="row"><button class="link" id="forgot">Passwort vergessen?</button></div></div>`;
  $('#forgot').onclick = () => recoverPane(clean($('#tg').value));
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
      home();
    } catch (e) { msg(box, e.status === 404 ? `@${tag}: ${e.message}` : e.message); busy($('#go'), false); }
  };
  $('#go').onclick = go; $('#pw').onkeydown = (e) => { if (e.key === 'Enter') go(); };
  $('#tg').focus();
}

function recoverPane(tag0 = '') {
  $('#pane').innerHTML = `<div class="box"><h2>Neues Passwort</h2>
    <p class="muted">Mit deinen 12 Wörtern setzt du hier ein neues Passwort. Die Wörter bleiben in deinem Browser.</p>
    <label for="tg">@name</label><div class="at"><input id="tg" autocomplete="username" autocapitalize="none" spellcheck="false" value="${esc(tag0)}"></div>
    <label for="wd">Deine 12 Wörter</label><textarea id="wd" rows="3" autocomplete="off" autocapitalize="none" spellcheck="false"></textarea>
    <label for="pw">Neues Passwort (mindestens ${C.MIN_PASSWORD} Zeichen)</label><input id="pw" type="password" autocomplete="new-password">
    <label for="pw2">Neues Passwort wiederholen</label><input id="pw2" type="password" autocomplete="new-password">
    <div class="row"><button id="go">Passwort setzen</button><button class="alt" id="back">Zurück</button></div></div>`;
  $('#back').onclick = () => start('in');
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
      home();
    } catch (e) { msg(box, e.message); busy($('#go'), false); }
  };
  (tag0 ? $('#wd') : $('#tg')).focus();
}

function signupPane() {
  $('#pane').innerHTML = `<div class="box"><h2>Neues Konto</h2>
    <p class="muted">Du bekommst 12 Wörter – sie <b>sind</b> dein Konto, in jeder Arcade. Mit dem Passwort meldest du dich hier an.</p>
    <label for="tg">Dein @name</label><div class="at"><input id="tg" autocomplete="username" autocapitalize="none" spellcheck="false" placeholder="2–24 Zeichen: a–z, 0–9, _"></div>
    <p class="msg muted" id="tm"></p>
    <label for="pw">Passwort (mindestens ${C.MIN_PASSWORD} Zeichen – ein paar Wörter hintereinander sind gut)</label><input id="pw" type="password" autocomplete="new-password">
    <label for="pw2">Passwort wiederholen</label><input id="pw2" type="password" autocomplete="new-password">
    <div class="row"><button id="go" disabled>Weiter</button></div></div>`;
  let free = false, t = null;
  $('#tg').oninput = () => {
    clearTimeout(t); free = false; $('#go').disabled = true;
    const q = clean($('#tg').value); if (!q) { $('#tm').textContent = ''; return; }
    t = setTimeout(async () => {
      try {
        const r = await api(`/api/name?tag=${encodeURIComponent(q)}`);
        free = !!r.ok;
        $('#tm').className = `msg ${r.ok ? 'ok' : 'err'}`;
        $('#tm').textContent = r.tag ? `@${r.tag}: ${r.reason}` : r.reason;
        $('#go').disabled = !free;
      } catch (e) { $('#tm').textContent = e.message; }
    }, 350);
  };
  $('#go').onclick = () => {
    const box = $('#go').closest('.box'), pw = $('#pw').value;
    if ([...pw].length < C.MIN_PASSWORD) return msg(box, `Das Passwort braucht mindestens ${C.MIN_PASSWORD} Zeichen.`);
    if (pw !== $('#pw2').value) return msg(box, 'Die Passwörter sind nicht gleich.');
    words(clean($('#tg').value), pw, C.newWords());
  };
}

function words(tag, pw, w) {
  const list = w.split(' '), ask = [1, 5, 9];
  view.innerHTML = `<div class="box warnbox"><h2>Schreib diese 12 Wörter auf</h2>
    <p>Auf Papier. Mit ihnen kommst du in jeder Arcade an dein Konto, auch wenn du das Passwort vergisst. Wer sie hat, hat dein Konto.</p>
    <div class="words">${list.map((x) => `<span>${esc(x)}</span>`).join('')}</div></div>
    <div class="box"><h2>Kontrolle</h2>${ask.map((i) => `<label>Wort ${i + 1}</label><input data-i="${i}" autocomplete="off" autocapitalize="none" spellcheck="false">`).join('')}
    <div class="row"><button id="ok">Konto anlegen</button><button class="alt" id="back">Zurück</button></div></div>`;
  $('#back').onclick = () => start('new');
  $('#ok').onclick = async () => {
    const box = $('#ok').closest('.box');
    for (const inp of view.querySelectorAll('input[data-i]')) if (inp.value.trim().toLowerCase() !== list[+inp.dataset.i]) return msg(box, `Wort ${+inp.dataset.i + 1} stimmt nicht.`);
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
      home();
    } catch (e) { msg(box, e.message); busy($('#ok'), false); }
  };
}

// ------------------------------------------------------------------ Angemeldet: vier Bereiche
// Wallet · Nachrichten · Apps · Deine Arcade. Der Bereich steht in der Adresse (#wallet …), Neuladen bleibt dort.
const AREAS = [['wallet', 'Wallet'], ['msgs', 'Nachrichten'], ['apps', 'Apps'], ['arcade', 'Deine Arcade']];
let me = null;          // letzte Antwort von /api/me
let busyNow = false;    // waehrend Senden/Entsperren nichts neu zeichnen
let unread = 0;         // neue Nachrichten seit dem letzten Blick auf "Nachrichten"
const area = () => { const a = location.hash.slice(1); return AREAS.some((x) => x[0] === a) ? a : 'wallet'; };

function nav(active, signedIn) {
  const items = signedIn ? AREAS : [['apps', 'Apps'], ['in', 'Anmelden']];
  return `<nav class="nav">${items.map(([k, t]) => `<button data-a="${k}" class="${k === active ? 'on' : ''}">${esc(t)}${k === 'msgs' && unread ? ` <span class="badge">${unread}</span>` : ''}</button>`).join('')}</nav>`;
}
function wireNav() {
  view.querySelectorAll('.nav button').forEach((b) => {
    b.onclick = () => {
      if (b.dataset.a === 'in') return start('in');
      if (location.hash.slice(1) === b.dataset.a) return home();
      location.hash = b.dataset.a;   // hashchange zeichnet
    };
  });
}
window.addEventListener('hashchange', () => { if (me) home(); else if (area() === 'apps') guest(); });

async function home() {
  clearInterval(timer);
  try { me = await api('/api/me'); } catch (e) {
    if (e.status === 401) { me = null; return area() === 'apps' && location.hash ? guest() : start(); }
    view.innerHTML = `<div class="box"><p class="msg err">${esc(e.message)}</p></div>`; return;
  }
  const a = area();
  if (a === 'msgs') unread = 0;
  view.innerHTML = `${nav(a, true)}<div id="area"></div>`;
  wireNav();
  ({ wallet: walletArea, msgs: msgsArea, apps: appsArea, arcade: arcadeArea })[a]();
  const sig = (m) => JSON.stringify([m.held, m.pending, m.confirmed, m.unconfirmed, m.faucet, m.msgkey, m.tag]);
  const was = sig(me);
  timer = setInterval(async () => {
    if (document.hidden || document.querySelector('.pwask') || busyNow) return;
    try {
      const now = await api('/api/me');
      if (sig(now) !== was && area() === 'wallet' && !document.activeElement?.matches('input,textarea')) return home();
      me = now;
      pollMsgs(now);
    } catch (e) { if (e.status === 401) { me = null; start(); } }
  }, 30000);
}

// Gast: nur die Apps (Spielen geht ohne Konto)
function guest() {
  clearInterval(timer);
  view.innerHTML = `${nav('apps', false)}<div id="area"></div>`;
  wireNav();
  appsArea();
}

// ------------------------------------------------------------------ Wallet
function walletArea() {
  const held = me.held, want = me.tag, bal = me.confirmed + me.unconfirmed;
  const nameLine = held ? `<p class="name">@${esc(held)}</p>`
    : me.pending ? `<p class="name want">@${esc(me.pending.tag)}</p><p class="msg wait">Wird gerade beansprucht – wartet auf den nächsten Block …</p>`
    : `<p class="name want">@${esc(want)}</p><p class="muted">Noch nicht auf der Chain beansprucht.</p>`;
  $('#area').innerHTML = `<div class="box">${nameLine}
      <p class="big">${pep(me.confirmed)} <span class="unit">tPEP</span></p>
      <p class="muted">verfügbar${me.unconfirmed ? ` · +${pep(me.unconfirmed)} unterwegs (kommt mit dem nächsten Block)` : ''} · Pepecoin-Testnet, kein echtes Geld</p>
      <div class="row" id="acts"></div></div>
    <div class="box"><h2>Empfangen</h2>
      <p class="muted">Deine Adresse – gib sie weiter, oder einfach deinen @name.</p>
      <p class="addr" id="myaddr">${esc(me.address)}</p>
      <div class="row"><button class="alt" id="copy">Adresse kopieren</button>${held ? `<button class="alt" id="copytag">@${esc(held)} kopieren</button>` : ''}</div></div>
    <div class="box"><h2>Deine Ketten</h2><div id="chains"><p class="muted">Lade …</p></div></div>
    <div class="box" id="sendbox"><h2>Senden</h2>
      <p class="muted" id="sendwhat">Coins an einen @name oder eine Pepecoin-Testnet-Adresse.</p>
      <label for="pto">An</label><input id="pto" autocapitalize="none" spellcheck="false" placeholder="@name oder Adresse">
      <div id="amt"><label for="pam">Betrag (tPEP)</label><input id="pam" inputmode="decimal" placeholder="z. B. 0.5"></div>
      <div class="row"><button id="psend" ${bal > 0 ? '' : 'disabled'}>Weiter</button><button class="alt hidden" id="pcancel">Doch Coins senden</button></div></div>
    <div class="box"><h2>Verlauf</h2><div id="hist"><p class="muted">Lade …</p></div></div>
    <div class="box"><h2>Deine Inschriften</h2><div id="insc"><p class="muted">Lade …</p></div></div>`;
  const acts = $('#acts');
  if (!me.faucet && bal === 0) {
    const b = document.createElement('button'); b.textContent = `Startguthaben holen (${me.faucet_amount} tPEP)`; acts.appendChild(b);
    b.onclick = async () => { busy(b, true); try { await api('/api/faucet', {}); msg(acts.parentNode, 'Unterwegs – kommt mit dem nächsten Block.', 'ok'); setTimeout(home, 3000); } catch (e) { msg(acts.parentNode, e.message); busy(b, false); } };
  } else if (me.faucet) {
    const p = document.createElement('p'); p.className = 'muted'; p.textContent = 'Startguthaben: schon abgeholt (einmal je Konto).'; acts.appendChild(p);
  }
  if (!held && !me.pending && bal > 0) {
    const b = document.createElement('button'); b.textContent = `@${want} beanspruchen`; acts.appendChild(b);
    b.onclick = () => claim(want, b);
  }
  $('#copy').onclick = (e) => copy(me.address, e.target);
  if ($('#copytag')) $('#copytag').onclick = (e) => copy(`@${held}`, e.target);
  sendForm();
  chains();
  loadHistory();
  inscriptions();
}

async function copy(text, btn, sel = $('#myaddr')) {
  const was = btn.textContent;
  try { await navigator.clipboard.writeText(text); btn.textContent = 'Kopiert ✓'; } catch {
    // ohne Zwischenablage (Rechte): die Adresse markieren, dann Strg+C
    const r = document.createRange(); r.selectNodeContents(sel); getSelection().removeAllRanges(); getSelection().addRange(r);
    btn.textContent = 'Markiert – Strg+C';
  }
  setTimeout(() => { btn.textContent = was; }, 2000);
}


// Guthaben je Kette: dieselben 12 Woerter, derselbe Schluessel - je Kette die eigene Adresse. Nur tPEP laesst sich
// hier senden; Kotia und Litecoin-Testnet werden nur angezeigt.
async function chains() {
  const el = $('#chains');
  if (!el || !el.isConnected) return;
  let w;
  try { w = (await api('/api/wallets')).wallets || []; } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  el.innerHTML = `<div class="chains">${w.map((c, i) => {
    const pct = c.tip ? Math.floor((100 * c.height) / c.tip) : 0;
    const bal = c.ready
      ? `<p class="cbal">${pep(c.confirmed)} <span class="unit">${esc(c.unit)}</span></p>${c.unconfirmed ? `<p class="muted small">+${pep(c.unconfirmed)} unterwegs</p>` : ''}`
      : `<p class="muted">Index baut auf … ${pct}%</p><progress max="100" value="${pct}"></progress><p class="muted small">Block ${esc(c.height)} von ${esc(c.tip || '?')}</p>`;
    return `<div class="chain"><div class="apphead"><b>${esc(c.name)}</b>${c.send ? '<span class="tag ok">senden möglich</span>' : '<span class="tag">nur Anzeige</span>'}</div>
      ${bal}<p class="addr small" id="ca${i}">${esc(c.address)}</p>
      <div class="row tight"><button class="alt cc" data-i="${i}">Adresse kopieren</button></div></div>`;
  }).join('')}</div><p class="muted small">Dieselben 12 Wörter, auf jeder Kette eine eigene Adresse. Kotia ist kein Testnet – hier wird es nur angezeigt.</p>`;
  el.querySelectorAll('.cc').forEach((b) => { b.onclick = () => copy(w[+b.dataset.i].address, b, $(`#ca${b.dataset.i}`)); });
  if (w.some((c) => !c.ready)) setTimeout(chains, 20000);
}
let sendInsc = null;   // {id, name}: statt Coins eine eigene Inschrift senden
function sendForm() {
  const box = $('#sendbox');
  $('#amt').classList.toggle('hidden', !!sendInsc);
  $('#pcancel').classList.toggle('hidden', !sendInsc);
  $('#sendwhat').textContent = sendInsc ? `Inschrift „${sendInsc.name}“ weitergeben – sie gehört danach dem Empfänger.` : 'Coins an einen @name oder eine Pepecoin-Testnet-Adresse.';
  $('#pcancel').onclick = () => { sendInsc = null; sendForm(); };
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
      const r = await signAndSend(box, offer, what);
      if (!r) return;
      msg(box, `Gesendet – kommt mit dem nächsten Block an. (${r.txid.slice(0, 12)}…)`, 'ok');
      $('#pto').value = ''; $('#pam').value = ''; sendInsc = null; sendForm();
      setTimeout(() => { if (area() === 'wallet' && !busyNow) home(); }, 4000);
    } catch (e) { msg(box, e.message); } finally { busyNow = false; busy($('#psend'), false); }
  };
}

async function loadHistory() {
  const el = $('#hist');
  let h;
  try { h = await api('/api/history'); } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  // nach Blockhoehe (Gesendetes bekommt sie aus den Bestaetigungen), unbestaetigt zuerst, sonst nach Zeitpunkt
  const key = (r) => (r.confirmations === 0 ? Infinity : r.height ?? -1);
  const rows = [...h.rows].sort((a, b) => key(b) - key(a) || (b.at || 0) - (a.at || 0));
  if (!rows.length) { el.innerHTML = '<p class="muted">Noch nichts.</p>'; return; }
  el.innerHTML = `<div class="list">${rows.slice(0, 60).map((r) => {
    const out = r.dir === 'out';
    const who = out ? (r.to_tag ? `an @${r.to_tag}` : r.to ? `an ${r.to.slice(0, 10)}…` : '') : '';
    const state = r.confirmations === 0 ? '<span class="tag wait">unbestätigt</span>' : '';
    const when = r.at ? new Date(r.at * 1000).toLocaleString('de-DE') : r.height ? `Block ${r.height}` : '';
    const amount = out ? (r.inscription ? 'Inschrift' : r.sats ? `−${pep(r.sats + (r.fee || 0))}` : `−${pep(r.fee || 0)}`) : `+${pep(r.sats)}`;
    return `<div class="li"><div><b>${esc(r.kind)}</b> ${esc(who)} ${state}<div class="muted small">${esc(when)} · <span class="mono">${esc(String(r.txid).slice(0, 16))}…</span></div></div>
      <div class="amt ${out ? 'neg' : 'pos'}">${esc(amount)}</div></div>`;
  }).join('')}</div><p class="muted small">${esc(h.note)}${rows.some((r) => r.dir === 'out' && r.sats) ? ' Bei Gesendetem ist die Gebühr eingerechnet.' : ''}</p>`;
}

async function inscriptions() {
  const el = $('#insc');
  let list;
  try { list = await api(`/r/inscriptions/${encodeURIComponent(me.address)}?limit=200`); } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!el.isConnected) return;
  if (!list.length) { el.innerHTML = '<p class="muted">Du hast noch keine Inschriften. Apps können dir welche geben oder du schreibst selbst eine ein.</p>'; return; }
  el.innerHTML = `<div class="grid">${list.map((i) => {
    const name = (i.json && typeof i.json.name === 'string' && i.json.name) || `#${i.number}`;
    const img = /^image\//.test(i.contenttype || '') ? `<img src="/content/${esc(i.id)}" alt="" loading="lazy">` : `<div class="ph">${esc((i.contenttype || '?').split(/[/;]/)[1] || '?')}</div>`;
    return `<div class="card">${img}<div class="ct"><b>${esc(name)}</b><div class="muted small">#${esc(i.number)} · ${esc(i.contenttype || '')}</div>
      <div class="row tight"><a class="btnlink" href="/content/${esc(i.id)}" target="_blank" rel="noopener">Ansehen</a><button class="link give" data-id="${esc(i.id)}" data-name="${esc(name)}">Weitergeben</button></div></div></div>`;
  }).join('')}</div><p class="muted small">${list.length} Inschrift${list.length === 1 ? '' : 'en'} auf dem Pepecoin-Testnet.</p>`;
  el.querySelectorAll('.give').forEach((b) => {
    b.onclick = () => { sendInsc = { id: b.dataset.id, name: b.dataset.name }; sendForm(); $('#sendbox').scrollIntoView({ behavior: 'smooth' }); $('#pto').focus(); };
  });
}

// ------------------------------------------------------------------ Apps (auch fuer Gaeste)
let appsCache = null;
async function loadApps() { if (!appsCache) appsCache = (await api('/api/apps')).apps || []; return appsCache; }
async function appsArea() {
  const el = $('#area');
  el.innerHTML = `<div class="box"><h2>Apps</h2><p class="muted">${me ? 'Die Apps, die diese Arcade anbietet.' : 'Spielen geht auch ohne Konto – als Gast. Mit Konto spielst du als @name.'}</p></div><div id="applist"><p class="muted">Lade …</p></div>`;
  let apps;
  try { apps = await loadApps(); } catch (e) { $('#applist').innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!apps.length) { $('#applist').innerHTML = '<div class="box"><p class="muted">Gerade ist keine App eingeschaltet.</p></div>'; return; }
  $('#applist').innerHTML = apps.map((a) => `<div class="box app"><div class="apphead"><h2>${esc(a.name)}</h2>${a.version ? `<span class="muted small">v${esc(a.version)}</span>` : ''}</div>
      ${a.by ? `<p class="muted small">von @${esc(a.by)}</p>` : !a.card ? '<p class="muted small">läuft hier auf der Box</p>' : ''}
      <p class="about">${esc(String(a.about || '').slice(0, 280))}</p>
      ${a.wallet ? '<p class="muted small">Kann nach deiner Wallet fragen – erst wenn du zustimmst.</p>' : ''}
      <div class="row"><a class="btn" href="${esc(a.url || `/app/?id=${a.card}`)}">Öffnen</a></div></div>`).join('');
}

// ------------------------------------------------------------------ Deine Arcade (Einstellungen)
async function arcadeArea() {
  const held = me.held;
  const src = me.source === 'here' ? 'hier angelegt' : me.source === 'words' ? 'mit den 12 Wörtern hierher geholt' : me.source ? `übernommen von ${me.source}` : '–';
  $('#area').innerHTML = `<div class="box"><h2>Konto</h2>
      <div class="kv"><b>@name</b><span>${held ? `@${esc(held)} <span class="tag ok">auf der Chain</span>` : me.pending ? `@${esc(me.pending.tag)} <span class="tag wait">wird beansprucht</span>` : `@${esc(me.tag)} <span class="tag">noch nicht beansprucht</span>`}</span>
      <b>Adresse</b><span class="mono small brk">${esc(me.address)}</span>
      <b>Konto</b><span>${esc(src)}</span>
      <b>Anmelde-Schlüssel</b><span class="mono small brk">${esc(me.pubkey.slice(0, 16))}…</span>
      <b>Messenger</b><span>${me.msgkey ? `Schlüssel veröffentlicht (Block ${esc(me.msgkey.height)})` : 'noch nicht eingeschaltet'}</span>
      <b>Netz</b><span>Pepecoin-Testnet</span></div>
      <p class="muted small">Dein Konto sind deine 12 Wörter. Die Box bewahrt nur das mit deinem Passwort verschlüsselte Wallet auf und kann es nicht öffnen.</p></div>
    <div class="box" id="pwbox"><h2>Passwort ändern</h2>
      <p class="muted">Dein Wallet wird hier im Browser mit dem neuen Passwort neu verschlüsselt. Die 12 Wörter bleiben gleich.</p>
      <label for="opw">Jetziges Passwort</label><input id="opw" type="password" autocomplete="current-password">
      <label for="npw">Neues Passwort (mindestens ${C.MIN_PASSWORD} Zeichen)</label><input id="npw" type="password" autocomplete="new-password">
      <label for="npw2">Neues Passwort wiederholen</label><input id="npw2" type="password" autocomplete="new-password">
      <div class="row"><button id="pwgo">Passwort ändern</button></div>
      <p class="muted small">Passwort vergessen? Abmelden, dann „Passwort vergessen?“ – mit den 12 Wörtern.</p></div>
    <div class="box" id="accbox"><h2>Wallet-Freigaben</h2><p class="muted">Apps, denen du deine Wallet zeigst (Adresse, Guthaben, Inschriften). Senden fragt trotzdem jedes Mal.</p><div id="acc"><p class="muted">Lade …</p></div></div>
    <div class="box"><h2>Abmelden</h2><p class="muted">Beendet die Sitzung auf der Box und vergisst die Schlüssel in diesem Browser.</p><div class="row"><button class="alt" id="out">Abmelden</button></div></div>`;
  $('#out').onclick = logout;
  $('#pwgo').onclick = changePassword;
  access();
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
    msg(box, 'Passwort geändert. Ab jetzt meldest du dich mit dem neuen an.', 'ok');
  } catch (e) { msg(box, e.message); } finally { busyNow = false; busy($('#pwgo'), false); }
}

async function access() {
  const el = $('#acc');
  let given, apps = [];
  try { given = (await api('/api/access')).wallet || {}; } catch (e) { el.innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  try { apps = await loadApps(); } catch { /* Namen fehlen dann */ }
  const cards = Object.keys(given);
  if (!cards.length) { el.innerHTML = '<p class="muted">Keine App sieht deine Wallet.</p>'; return; }
  el.innerHTML = `<div class="list">${cards.map((c) => {
    const a = apps.find((x) => x.card === c);
    return `<div class="li"><div><b>${esc(a ? a.name : `App ${c.slice(0, 12)}…`)}</b>${a ? '' : ' <span class="tag">nicht mehr angeboten</span>'}<div class="muted small">erlaubt am ${esc(new Date(given[c] * 1000).toLocaleString('de-DE'))}</div></div>
      <button class="alt rv" data-c="${esc(c)}">Zurücknehmen</button></div>`;
  }).join('')}</div>`;
  el.querySelectorAll('.rv').forEach((b) => {
    b.onclick = async () => {
      busy(b, true);
      try { await api(`/api/access/${b.dataset.c}`, { wallet: false }); access(); } catch (e) { msg($('#accbox'), e.message); busy(b, false); }
    };
  });
}

async function logout() {
  await api('/api/logout', {}).catch(() => {});
  acct = null; me = null; forgetKeys(); inbox = { next: 0, mine: [], keys: {}, seen: new Set() };
  sentMem.length = 0; sentSrv.clear(); sentLoaded = false; unread = 0;
  try { window.history.replaceState(null, "", location.pathname); } catch { /* egal */ }
  start();
}

// Passwort im Kasten abfragen (verdeckt, nicht ueber prompt())
function askPassword(box, why) {
  box.querySelector('.pwask')?.remove();
  return new Promise((resolve) => {
    const d = document.createElement('div');
    d.className = 'pwask';
    d.innerHTML = `<label>${esc(why)}</label><input type="password" autocomplete="current-password">
      <div class="row"><button>OK</button><button class="alt">Abbrechen</button></div>`;
    box.prepend(d);
    const i = d.querySelector('input');
    const done = (v) => { d.remove(); resolve(v); };
    d.querySelector('button').onclick = () => done(i.value);
    d.querySelector('.alt').onclick = () => done(null);
    i.onkeydown = (e) => { if (e.key === 'Enter') done(i.value); if (e.key === 'Escape') done(null); };
    i.focus();
  });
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

// Angebot der Box pruefen lassen, signieren, senden. Kosten = alles, was nicht an uns zurueckgeht.
async function signAndSend(box, offer, what) {
  const own = offer.tx.inputs[0].script;
  const spent = offer.tx.inputs.reduce((a, i) => a + i.amount, 0) - offer.tx.outputs.filter((o) => o.script === own).reduce((a, o) => a + o.value, 0);
  if (!confirm(`${what}\nKosten insgesamt: ${pep(spent)} tPEP, davon Gebühr ${pep(offer.tx.fee)} (Testnet)`)) { msg(box, 'Abgebrochen.', 'muted'); return null; }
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
    if (!confirm(`@${offer.tag} beanspruchen?\nGebühr: ${pep(offer.tx.fee)} tPEP (Testnet)`)) { busy(btn, false); return msg(box, 'Abgebrochen.', 'muted'); }
    const hex = C.signTx(offer.tx, acct);
    await api('/api/send', { offer: offer.offer, hex });
    home();
  } catch (e) { msg(box, e.message); busy(btn, false); }
}

// Beim Laden: angemeldet (Sitzung) -> Konto; sonst Anmelden, oder die Apps, wenn #apps in der Adresse steht
api('/api/me').then(() => home()).catch(() => (location.hash === '#apps' ? guest() : start()));

// ------------------------------------------------------------------ Nachrichten
// Nachrichten liegen verschluesselt auf der Pepecoin-Testnet-Chain. Der Browser probiert jede, ob sie an dich geht;
// die Box sieht nie, was drinsteht oder an wen. Gesendetes kann man selbst nicht mehr entschluesseln - eine Kopie
// bleibt deshalb im Browser und versiegelt an den eigenen Schluessel auf der Box.
const sentKey = (a) => `arcade-sent:${a}`;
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
function forgetKeys() { try { Object.keys(localStorage).filter((k) => k.startsWith('arcade-msgkey:')).forEach((k) => localStorage.removeItem(k)); } catch { /* egal */ } }
const sentMem = [], sentSrv = new Map();
let sentLoaded = false;
const sentLocal = (a) => { try { return JSON.parse(localStorage.getItem(sentKey(a)) || '[]'); } catch { return []; } };
function sentList(a) {
  const all = new Map();
  for (const m of [...sentSrv.values(), ...sentLocal(a), ...sentMem]) all.set(m.txid, m);
  return [...all.values()];
}
async function loadSent(mk) {
  if (sentLoaded) return;
  try {
    const r = await api('/api/sent');
    for (const x of r.sent || []) {
      try { const m = JSON.parse(new TextDecoder().decode(C.boxSealOpen(C.hexToBytes(x.box), mk.secret, C.hexToBytes(mk.pubkey)))); sentSrv.set(x.txid, { ...m, txid: x.txid }); } catch { /* fremd/kaputt */ }
    }
    sentLoaded = true;
  } catch { /* spaeter nochmal */ }
}
const who = (pub) => { const k = inbox.keys[pub]; return k ? (k.tag ? `@${k.tag}` : (k.name || `${k.address.slice(0, 10)}…`)) : `unbekannt (${pub.slice(0, 8)})`; };
let filter = 'all';   // all | in | out

async function msgsArea() {
  const el = $('#area'), bal = me.confirmed + me.unconfirmed;
  const mk = msgKey(me);
  if (!mk) {
    el.innerHTML = `<div class="box" id="msgbox"><h2>Nachrichten</h2><p class="muted">Zum Lesen brauchst du deinen Schlüssel – der bleibt in deinem Browser.</p><div class="row"><button id="un">Nachrichten öffnen</button></div></div>`;
    $('#un').onclick = async () => { busyNow = true; const ok = await unlock($('#msgbox'), 'Passwort, um deine Nachrichten zu öffnen:'); busyNow = false; if (ok) msgsArea(); };
    return;
  }
  const mine = mk.pubkey, on = me.msgkey && me.msgkey.pubkey === mine;
  let head = '';
  if (!on) {
    head = me.msgkey
      ? `<p class="msg wait">Für deine Adresse ist ein anderer Messenger-Schlüssel veröffentlicht (z. B. aus einer anderen Arcade). Nachrichten an den alten kann dieser Browser nicht lesen.</p>`
      : `<p class="muted">Damit man dir schreiben kann, veröffentlichst du einmal deinen Messenger-Schlüssel auf der Chain (kostet eine kleine Testnet-Gebühr).</p>`;
    head += `<div class="row"><button id="ann" ${bal > 0 ? '' : 'disabled'}>${me.msgkey ? 'Meinen Schlüssel neu veröffentlichen' : 'Messenger einschalten'}</button></div>`;
  }
  el.innerHTML = `${head ? `<div class="box" id="annbox"><h2>Messenger</h2>${head}</div>` : ''}
    <div class="box" id="msgbox"><h2>Neue Nachricht</h2>
    <label for="to">An</label><div class="at"><input id="to" autocapitalize="none" spellcheck="false" placeholder="name"></div>
    <label for="tx">Nachricht</label><textarea id="tx" rows="3" maxlength="7000"></textarea>
    <div class="row"><button id="snd" ${bal > 0 ? '' : 'disabled'}>Senden</button></div>
    <p class="muted small">Verschlüsselt auf der Chain; nur der Empfänger kann sie lesen. Jede Nachricht kostet eine kleine Testnet-Gebühr.</p></div>
    <div class="box"><div class="tabs" id="mf"><button data-f="all">Alle</button><button data-f="in">Eingang</button><button data-f="out">Gesendet</button></div>
    <div id="list"><p class="muted">Suche deine Nachrichten …</p></div></div>`;
  $('#mf').querySelectorAll('button').forEach((b) => { b.classList.toggle('on', b.dataset.f === filter); b.onclick = () => { filter = b.dataset.f; $('#mf').querySelectorAll('button').forEach((x) => x.classList.toggle('on', x === b)); showList(me); }; });
  $('#to').value = draft.to; $('#tx').value = draft.tx;
  $('#to').oninput = () => { draft.to = $('#to').value; }; $('#tx').oninput = () => { draft.tx = $('#tx').value; };
  if ($('#ann')) $('#ann').onclick = async () => {
    const box = $('#annbox');
    try {
      if (!await unlock(box)) return;
      msg(box, 'Baue die Transaktion …', 'wait');
      const offer = await api('/api/announce', { pubkey: mine });
      if (await signAndSend(box, offer, 'Messenger-Schlüssel veröffentlichen?')) msg(box, 'Gesendet – ab dem nächsten Block kann man dir schreiben.', 'ok');
    } catch (e) { msg(box, e.message); }
  };
  $('#snd').onclick = async () => { busyNow = true; try { await sendNow(); } finally { busyNow = false; } };
  const sendNow = async () => {
    const box = $('#msgbox');
    const to = clean($('#to').value), text = $('#tx').value.trim();
    if (!to || !text) return msg(box, 'Bitte Empfänger und Text eingeben.');
    try {
      msg(box, `Suche den Schlüssel von @${to} …`, 'wait');
      const k = await api(`/api/key?to=${encodeURIComponent(to)}`);
      if (k.error) return msg(box, k.error);
      if (!k.pubkey) return msg(box, `@${to} hat noch keinen Messenger-Schlüssel veröffentlicht.`);
      if (!await unlock(box, 'Zum Senden brauche ich dein Passwort (es signiert die Transaktion):')) return;
      const payload = C.arcmSeal(acct.msg, k.pubkey, text);
      const offer = await api('/api/message', { payload, coinpub: acct.pub });
      const r = await signAndSend(box, offer, `Nachricht an @${k.tag || to} senden?`);
      if (!r) return;
      const entry = { to: k.tag || to, text, txid: r.txid, at: Date.now() };
      sentMem.push(entry);
      try { const l = sentLocal(me.address); l.push(entry); localStorage.setItem(sentKey(me.address), JSON.stringify(l.slice(-200))); } catch { /* Browser speichert nichts */ }
      const sealed = C.boxSeal(new TextEncoder().encode(JSON.stringify({ to: entry.to, text, at: entry.at })), C.hexToBytes(acct.msg.pubkey));
      api('/api/sent', { txid: r.txid, box: C.bytesToHex(sealed) }).catch(() => {});
      $('#tx').value = ''; draft.tx = '';
      msg(box, 'Gesendet – kommt mit dem nächsten Block an.', 'ok');
      showList(me);
    } catch (e) { msg(box, e.message); }
  };
  await pollMsgs(me, true);
}

// Neue Nachrichten holen und probieren (auch in den anderen Bereichen, fuer die Zahl am Reiter)
async function pollMsgs(m, draw = false) {
  const mk = msgKey(m);
  if (!mk) return;
  if (!sentLoaded) { await loadSent(mk); draw = true; }
  const first = inbox.next === 0;
  let fresh = 0;
  try {
    const r = await api(`/api/msgs?from=${inbox.next}`);
    for (const k of r.keys) inbox.keys[k.pubkey] = k;
    for (const it of r.items) {
      if (inbox.seen.has(it.txid)) continue;
      inbox.seen.add(it.txid);
      const x = C.arcmOpen(mk, it.p);
      if (x && !x.forged) { inbox.mine.push({ ...x, h: it.h, txid: it.txid }); draw = true; fresh++; }
    }
    inbox.next = r.next;
  } catch (e) { if ($('#list')) $('#list').innerHTML = `<p class="msg err">${esc(e.message)}</p>`; return; }
  if (!first && fresh && area() !== 'msgs') {
    unread += fresh;
    const b = view.querySelector('.nav button[data-a="msgs"]');
    if (b) b.innerHTML = `Nachrichten <span class="badge">${unread}</span>`;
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
  const all = [
    ...inbox.mine.map((x) => ({ in: true, who: who(x.sender), text: x.text, file: x.file, when: `Block ${x.h}`, sort: x.h * 1e13 })),
    ...sentList(m.address).map((x) => ({ in: false, who: `@${x.to}`, text: x.text, when: new Date(x.at).toLocaleString('de-DE'), sort: x.at })),
  ].sort((a, b) => b.sort - a.sort);
  const rows = all.filter((r) => filter === 'all' || (filter === 'in') === r.in);
  if (!rows.length) { el.innerHTML = `<p class="muted">${filter === 'out' ? 'Noch nichts gesendet.' : filter === 'in' ? 'Noch keine Nachricht an dich.' : 'Noch keine Nachrichten.'}</p>`; return; }
  el.innerHTML = rows.map((r) => `<div class="m ${r.in ? 'in' : 'out'}"><div class="mh"><b>${r.in ? 'von' : 'an'} ${esc(r.who)}</b><span>${esc(r.when)}</span></div>
    <div class="mt">${esc(shown(r.text))}${r.file ? `<p class="muted">[Anhang: ${esc(r.file.name)} – noch nicht unterstützt]</p>` : ''}</div>
    ${r.in && r.who.startsWith('@') ? `<button class="link rp" data-to="${esc(r.who.slice(1))}">Antworten</button>` : ''}</div>`).join('');
  el.querySelectorAll('.rp').forEach((b) => { b.onclick = () => { $('#to').value = draft.to = b.dataset.to; $('#tx').focus(); $('#msgbox').scrollIntoView({ behavior: 'smooth' }); }; });
}
