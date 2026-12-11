// ArcadeOS · Arcade einrichten. Schluessel und Woerter bleiben in diesem Browser; zur Box gehen nur
// oeffentlicher Schluessel, Adresse und fertige Signaturen. Assistent wie in den Arcades: Konto -> Guthaben -> @name -> fertig.
import * as C from './crypto.js';

const API = 'api';
const VAULT = 'arcadeos-admin-vault';
const $ = (s) => document.querySelector(s);
const view = $('#view');
let S = null;          // letzter Status der Box
let acct = null;       // entsperrtes Konto (nur im Speicher dieses Tabs)
let draft = null;      // neue Woerter waehrend der Einrichtung
let timer = null;
let tab = 'setup';     // Reiter: setup (Arcade), chains, apps, miner

const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const pep = (s) => (Number(s || 0) / 1e8).toLocaleString('de-DE', { maximumFractionDigits: 8 });

async function api(path, body) {
  const r = await fetch(`${API}${path}`, body === undefined ? { cache: 'no-store' }
    : { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const j = await r.json().catch(() => ({ error: `HTTP ${r.status}` }));
  if (!r.ok) throw new Error(j.error || `HTTP ${r.status}`);
  return j;
}

function steps(now) {
  document.querySelectorAll('#steps li').forEach((li, i) => { li.className = i < now ? 'done' : i === now ? 'now' : ''; });
}
function msg(el, text, cls = 'err') { const m = el.querySelector('.msg') || el.appendChild(document.createElement('p')); m.className = `msg ${cls}`; m.textContent = text; }

// ------------------------------------------------------------------ Woerter verschluesselt in diesem Browser
// (crypto.js: PBKDF2 + AES-GCM ohne WebCrypto, das es ueber http im LAN nicht gibt)
async function seal(words, password, address) {
  const sealed = await C.sealWords(words, password);
  localStorage.setItem(VAULT, JSON.stringify({ ...sealed, address }));
  // gleich wieder oeffnen: nur was sich entschluesseln laesst, gilt als gesichert
  if (await C.openWords(savedVault(), password) !== words) throw new Error('Speichern im Browser fehlgeschlagen.');
}
async function unseal(password) {
  const v = savedVault();
  if (!v) throw new Error('In diesem Browser ist kein Konto gespeichert.');
  return C.openWords(v, password);
}
// Kopieren: navigator.clipboard gibt es nur auf https-Seiten, sonst das alte execCommand
function copy(text) {
  if (navigator.clipboard && window.isSecureContext) return navigator.clipboard.writeText(text);
  const t = document.createElement('textarea'); t.value = text; t.style.position = 'fixed'; t.style.opacity = '0';
  document.body.appendChild(t); t.select();
  const ok = document.execCommand('copy'); t.remove();
  return ok ? Promise.resolve() : Promise.reject(new Error('Kopieren nicht moeglich, bitte von Hand markieren.'));
}
const savedVault = () => { try { return JSON.parse(localStorage.getItem(VAULT) || 'null'); } catch { return null; } };

// ------------------------------------------------------------------ Ablauf
async function refresh() {
  try { S = await api('/status'); } catch (e) { view.innerHTML = `<div class="box"><p class="msg err">Box nicht erreichbar: ${esc(e.message)}</p></div>`; return; }
  C.setHome(S.home);   // Adressen und Signaturen in der Form der Heimat ARCADE (V1_SIGN_MAGIC wie arcade-v1)
  arcBanner();
  $('#foot').textContent = `${S.version} · Knoten ${S.node_id ? S.node_id.slice(0, 12) + '…' : '?'} · ARCADE Block ${S.names && S.names.height != null ? S.names.height : '?'}`;
  render();
}

function render() {
  clearInterval(timer);
  // Reiter Chains und Apps nur fuer den angemeldeten Betreiber (Aenderungen signiert sein Konto)
  const me = !!(S.operator && acct && acct.address === S.operator.address);
  $('#tabs').hidden = !me;
  $('#steps').hidden = me && tab !== 'setup';
  document.querySelectorAll('#tabs button').forEach((b) => { b.className = b.dataset.tab === tab ? 'on' : ''; });
  if (me && tab === 'chains') return chainsView();
  if (me && tab === 'apps') return appsView();
  if (me && tab === 'miner') return minerView();
  if (!S.operator) return draft ? confirmWords() : start();
  if (!acct) return unlock();
  if (acct.address !== S.operator.address) {
    steps(0);
    view.innerHTML = `<div class="box warnbox"><h2>Nicht der Betreiber</h2><p>Dieses Konto (<span class="addr">${esc(acct.address)}</span>) ist nicht das Admin-Konto dieser Arcade.</p>
      <div class="row"><button class="alt" id="out">Abmelden</button></div></div>`;
    $('#out').onclick = () => { acct = null; render(); };
    return;
  }
  if (S.tag && S.owner) return done();
  if (S.pending && !S.tag) return pending();
  return fundAndName();
}

function start() {
  steps(0);
  view.innerHTML = `<div class="box"><h2>Admin-Konto anlegen</h2>
    <p>Dein Admin-Konto sind <b>12 Wörter</b>. Sie entstehen hier im Browser und verlassen ihn nie. Mit denselben Wörtern ist es auch in jeder Arcade-Wallet dein Konto.</p>
    <label for="nm">Name der Arcade (frei wählbar, z.B. „LiteWorlds Arcade“)</label><input id="nm" maxlength="60" placeholder="optional">
    <div class="row"><button id="new">Neues Konto erzeugen</button><button class="alt" id="have">Ich habe schon 12 Wörter</button></div></div>`;
  $('#new').onclick = () => { draft = { words: C.newWords(), name: $('#nm').value.trim() }; render(); };
  $('#have').onclick = () => restore($('#nm').value.trim());
}

function confirmWords() {
  steps(0);
  const w = draft.words.split(' ');
  const ask = [2, 6, 10];   // Wort 3, 7, 11
  view.innerHTML = `<div class="box warnbox"><h2>Schreib diese 12 Wörter auf</h2>
    <p>Auf Papier, nicht als Foto, nicht in eine Cloud. Wer sie hat, hat dein Admin-Konto – und ohne sie kommst du nicht mehr hinein.</p>
    <div class="words">${w.map((x) => `<span>${esc(x)}</span>`).join('')}</div></div>
    <div class="box"><h2>Kontrolle</h2>${ask.map((i) => `<label>Wort ${i + 1}</label><input data-i="${i}" autocomplete="off" autocapitalize="none" spellcheck="false">`).join('')}
    <label for="pw">Passwort für diesen Browser (mindestens 10 Zeichen; damit meldest du dich hier wieder an)</label><input id="pw" type="password" autocomplete="new-password">
    <div class="row"><button id="ok">Konto anlegen</button><button class="alt" id="back">Zurück</button></div></div>`;
  $('#back').onclick = () => { draft = null; render(); };
  $('#ok').onclick = async () => {
    const box = $('#ok').closest('.box');
    for (const inp of view.querySelectorAll('input[data-i]')) if (inp.value.trim().toLowerCase() !== w[+inp.dataset.i]) return msg(box, `Wort ${+inp.dataset.i + 1} stimmt nicht.`);
    if ($('#pw').value.length < 10) return msg(box, 'Das Passwort braucht mindestens 10 Zeichen.');
    await createOperator(draft.words, $('#pw').value, draft.name, box);
  };
}

function restore(name) {
  steps(0);
  view.innerHTML = `<div class="box"><h2>Mit 12 Wörtern</h2><label for="wd">Deine 12 Wörter</label><textarea id="wd" autocomplete="off" autocapitalize="none" spellcheck="false"></textarea>
    <label for="pw">Passwort für diesen Browser (mindestens 10 Zeichen)</label><input id="pw" type="password" autocomplete="new-password">
    <div class="row"><button id="ok">Weiter</button><button class="alt" id="back">Zurück</button></div></div>`;
  $('#back').onclick = () => render();
  $('#ok').onclick = async () => {
    const box = $('#ok').closest('.box'), words = $('#wd').value;
    if (!C.validWords(words)) return msg(box, 'Diese Wörter ergeben kein gültiges Konto (Rechtschreibung oder Reihenfolge).');
    if ($('#pw').value.length < 10) return msg(box, 'Das Passwort braucht mindestens 10 Zeichen.');
    if (S.operator) {   // Anmelden auf einem neuen Browser
      const a = C.account(words);
      if (a.address !== S.operator.address) return msg(box, 'Das ist nicht das Admin-Konto dieser Arcade.');
      await seal(words.trim().toLowerCase().split(/\s+/).join(' '), $('#pw').value, a.address);
      acct = a; return refresh();
    }
    await createOperator(words, $('#pw').value, name, box);
  };
}

async function createOperator(words, password, name, box) {
  try {
    msg(box, 'Richte ein …', 'wait');
    const a = C.account(words);
    // erst im Browser sichern, dann die Box einrichten: scheitert das Sichern, ist auf der Box nichts passiert
    await seal(words.trim().toLowerCase().split(/\s+/).join(' '), password, a.address);
    const ch = await api('/challenge');
    try {
      await api('/setup', { pubkey: a.pub, address: a.address, nonce: ch.nonce, sig: C.signMessage(a.priv, ch.message), name });
    } catch (e) { localStorage.removeItem(VAULT); throw e; }
    acct = a; draft = null;
    await refresh();
  } catch (e) { msg(box, e.message); }
}

function unlock() {
  steps(0);
  const v = savedVault();
  if (!v || v.address !== S.operator.address) return restore('');
  view.innerHTML = `<div class="box"><h2>Anmelden</h2><p class="muted">Admin-Konto <span class="addr">${esc(S.operator.address)}</span></p>
    <label for="pw">Passwort</label><input id="pw" type="password" autocomplete="current-password">
    <div class="row"><button id="ok">Entsperren</button><button class="alt" id="words">Mit 12 Wörtern</button></div></div>`;
  const go = async () => {
    const box = $('#ok').closest('.box');
    try { acct = C.account(await unseal($('#pw').value)); refresh(); } catch (e) { msg(box, e.message); }
  };
  $('#ok').onclick = go; $('#pw').onkeydown = (e) => { if (e.key === 'Enter') go(); };
  $('#words').onclick = () => restore('');
  $('#pw').focus();
}

function fundAndName() {
  steps(1);
  view.innerHTML = `<div class="box"><h2>Guthaben (ARCADE)</h2>
      <p>Ein @name wird mit einer kleinen Transaktion beansprucht. Schick dafür etwas tARC (0,01 reicht) an deine Admin-Adresse:</p>
      <p class="addr" id="ad">${esc(acct.address)}</p><div class="row"><button class="alt" id="cp">Adresse kopieren</button></div>
      <div class="kv" style="margin-top:12px"><b>Bestätigt</b><span id="bc">…</span><b>Unterwegs</b><span id="bu">…</span></div></div>
    <div class="box"><h2>Dein @name</h2>
      <p class="muted">2–24 Zeichen: Kleinbuchstaben, Ziffern, _. Wer zuerst beansprucht, bekommt ihn.</p>
      <label for="tg">@name</label><input id="tg" autocomplete="off" autocapitalize="none" spellcheck="false" placeholder="z.B. liteworlds">
      <p class="msg muted" id="tm">${S.names_ready ? '' : 'Der Namens-Index wird noch aus der Chain aufgebaut …'}</p>
      <label for="nm">Name der Arcade</label><input id="nm" maxlength="60" value="${esc(S.name || '')}">
      <div class="row"><button id="claim" disabled>Beanspruchen &amp; veröffentlichen</button></div></div>`;
  $('#cp').onclick = () => copy(acct.address).then(() => { $('#cp').textContent = 'Kopiert'; }, (e) => { $('#cp').textContent = e.message; });
  let bal = 0, free = false, t = null;
  const upd = () => { $('#claim').disabled = !(free && bal > 0); };
  const loadBal = async () => {
    try { const b = await api('/balance'); bal = b.confirmed + b.unconfirmed; $('#bc').textContent = `${pep(b.confirmed)} tARC`; $('#bu').textContent = `${pep(b.unconfirmed)} tARC`; upd(); } catch (e) { $('#bc').textContent = e.message; }
  };
  loadBal(); timer = setInterval(loadBal, 10000);
  $('#tg').oninput = () => {
    clearTimeout(t); free = false; upd();
    const q = $('#tg').value.trim(); if (!q) { $('#tm').textContent = ''; return; }
    t = setTimeout(async () => {
      try {
        const r = await api(`/name?tag=${encodeURIComponent(q)}`);
        free = !!r.ok && !r.mine;
        $('#tm').className = `msg ${r.ok ? 'ok' : 'err'}`;
        $('#tm').textContent = r.tag ? `@${r.tag}: ${r.reason}${r.by && !r.mine ? ` (${r.by})` : ''}` : r.reason;
        upd();
      } catch (e) { $('#tm').textContent = e.message; }
    }, 350);
  };
  $('#claim').onclick = async () => {
    const box = $('#claim').closest('.box');
    $('#claim').disabled = true;
    try {
      msg(box, 'Baue die Transaktion …', 'wait');
      const offer = await api('/claim', { tag: $('#tg').value });
      if (offer.tx.chain !== 'arctest') throw new Error('Angebot nicht auf ARCADE - nichts gesendet');
      if (!confirm(`@${offer.tag} beanspruchen?\nKette: ARCADE (Namen gelten dort im ganzen Netz), bezahlt von ${offer.tx.from}\nGebühr: ${pep(offer.tx.fee)} tARC (Testnet)`)) { msg(box, 'Abgebrochen.', 'muted'); upd(); return; }
      const hex = C.signTx(offer.tx, acct);                 // signiert hier im Browser
      const sent = await api('/send', { offer: offer.offer, hex });
      await publishOwner($('#nm').value);
      msg(box, `Gesendet: ${sent.txid}`, 'ok');
      await refresh();
    } catch (e) { msg(box, e.message); upd(); }
  };
}

// Besitz-Nachweis (dogecoin-arcade owner.py): "arcade-owner\n<netz>\n<knoten>\n<adresse>\n<ablauf>", signiert wie signmessage
async function publishOwner(name) {
  const expires = Math.floor(Date.now() / 1000) + 400 * 86400 - 3600;
  const words = `arcade-owner\n${(S.home && S.home.net) || 'arctest'}\n${S.node_id}\n${acct.address}\n${expires}`;
  await api('/owner', { expires, sig: C.signMessage(acct.priv, words), name });
}

function pending() {
  steps(2);
  view.innerHTML = `<div class="box"><h2>@${esc(S.pending.tag)} ist unterwegs</h2>
    <p>Die Transaktion ist gesendet und wartet auf den nächsten Block (meist wenige Minuten).</p>
    <div class="kv"><b>Transaktion</b><span>${esc(S.pending.txid)}</span></div>
    <p class="msg wait">Warte auf Bestätigung …</p></div>`;
  timer = setInterval(refresh, 15000);
}

function done() {
  steps(4);
  const exp = new Date(S.owner.x * 1000).toLocaleDateString('de-DE');
  view.innerHTML = `<div class="box"><h2>Fertig</h2><p class="big">@${esc(S.tag)}</p>
    <div class="kv"><b>Arcade</b><span>${esc(S.name || '–')}</span><b>Admin-Konto</b><span>${esc(S.operator.address)}</span>
      <b>Knoten</b><span>${esc(S.node_id)}</span><b>Besitz-Nachweis</b><span>gültig bis ${esc(exp)}</span></div>
    <p class="muted">Die anderen Arcades sehen diese Arcade ab jetzt als <b>@${esc(S.tag)}</b> (beim nächsten Austausch, spätestens nach einer Minute).</p>
    <div class="row"><button class="alt" id="ren">Besitz-Nachweis erneuern</button><button class="alt" id="out">Abmelden</button></div></div>`;
  $('#ren').onclick = async () => { try { await publishOwner(S.name); await refresh(); } catch (e) { msg($('#ren').closest('.box'), e.message); } };
  $('#out').onclick = () => { acct = null; render(); };
}

// ------------------------------------------------------------------ Reiter: Chains (teilen, leihen) und Apps

document.querySelectorAll('#tabs button').forEach((b) => { b.onclick = () => { tab = b.dataset.tab; render(); }; });

const nf = (n) => Number(n || 0).toLocaleString('de-DE');

/** Eine signierte Aenderung: Zufallszahl der Box holen, die Nachricht (wie die Box sie nachbaut) signieren, senden */
async function signed(path, head, lines, body) {
  const ch = await api('/challenge');
  const text = `${head}\n${S.node_id}\n${ch.nonce}\n${lines.join('\n')}`;
  return api(path, { ...body, nonce: ch.nonce, sig: C.signMessage(acct.priv, text) });
}

function sw(id, on, disabled = false) {
  return `<label class="sw"><input type="checkbox" id="${esc(id)}" ${on ? 'checked' : ''} ${disabled ? 'disabled' : ''}><span></span></label>`;
}

// ARCADE: der eigene Knoten (arcnode). Banner ueber allem, wenn er nicht antwortet oder andere Arcades schon neuere
// Regeln sprechen (dann braucht diese Box ein Update, VOR dem angekuendigten Block)
function arcBanner() {
  const a = S.arcade || {}, n = a.node, u = n && n.rules && n.rules.update;
  let h = '';
  if (u) h = `<div class="box warnbox"><h2>ARCADE: Regel-Update nötig</h2><p>Andere Arcades sprechen Regel-Version ${nf(u.version)} ab Block ${nf(u.from_block)} (noch ${nf(u.blocks_left)} Blöcke). Der Knoten dieser Box kennt bis Version ${nf(n.rules.known)} und bleibt ab diesem Block stehen, bis die Box ein Update hat.</p></div>`;
  else if (!n) h = `<div class="box warnbox"><p>ARCADE-Knoten nicht erreichbar${a.error ? ': ' + esc(a.error) : ''} – ARCADE-Wallet, Namen und Apps warten auf ihn.</p></div>`;
  setHtml('arcban', h);
}

function nodeInfo(n) {
  if (!n || !n.running) return '<span class="bad">kein Knoten hier erreichbar</span>';
  // nur ARCADE (arcnode) nennt Arcades, Regel-Warnung und worauf ein Zweig wartet
  const peers = n.peers != null ? ` · ${nf(n.peers)} Arcade${n.peers === 1 ? '' : 's'} sprechen ARCADE` : '';
  const arc = n.rules_update ? ` · <span class="bad">Regel-Update nötig: Version ${nf(n.rules_update.version)} ab Block ${nf(n.rules_update.from_block)}</span>` : '';
  const wait = n.waiting ? ` · <span class="warn">wartet: ${esc(n.waiting)}</span>` : '';
  const more = `${peers}${arc}${wait}`;
  if (!n.synced) return `<span class="warn">Knoten synchronisiert noch · Block ${nf(n.blocks)} von ${nf(n.headers)}</span>${more}`;
  return `<span class="ok">Knoten läuft · synchron · Block ${nf(n.blocks)}</span>${more}`;
}

// Chains-Reiter: einmal aufbauen; danach frischt EIN Timer nur an Ort und Stelle auf (kein "Lade …", Schalter, Eingaben
// und Scroll-Position bleiben). Eine neue Chain wird unten angehaengt; eine, die der Box nicht mehr bekannt ist, bleibt
// stehen und sagt das. Speichern nimmt immer den neuesten Stand (dieselbe Liste und Reihenfolge, die die Box signiert
// sehen will), daher lassen sich angehaengte Chains ohne Neu laden an- und abwaehlen.
let chainsCur = null;
const sharePills = (x) => x.offered ? '<span class="pill on">wird angeboten</span>' : '';
const borrowPills = (x, here) => `${x.borrow ? '<span class="pill on">geliehen</span>' : ''}${here[x.net] ? '<span class="pill">läuft hier</span>' : ''}`;
function borrowInfo(x) {
  const best = x.sharers[0];
  const agree = x.sharers_agree ? (x.sharers_agree.agree
    ? `<span class="ok">${Object.keys(x.sharers_agree.hashes).length} Teiler einig bei Block ${nf(x.sharers_agree.height)}</span>`
    : `<span class="bad">Teiler uneinig bei Block ${nf(x.sharers_agree.height)}</span>`) : '';
  const who = x.sharers.length
    ? `${x.sharers.length} Arcade${x.sharers.length > 1 ? 's' : ''} teilen sie${best && best.rtt_ms != null ? ` · schnellste ${nf(Math.round(best.rtt_ms))} ms` : ''}`
    : '<span class="warn">gerade teilt sie keine verbundene Arcade</span>';
  return `${who}${agree ? ' · ' + agree : ''}${x.borrow && x.mempool ? ` · ${nf(x.mempool)} Transaktionen im Mempool` : ''}`;
}
const shareCount = (c) => `Bisher ${nf(c.answers)} Antworten an andere Arcades, ${nf(c.refused)} abgelehnt, ${nf(c.mempool_pushed)} Mempool-Transaktionen weitergegeben.${c.mesh ? '' : ' <span style="color:var(--warn)">meshd nicht verbunden.</span>'}`;
const borrowCount = (c) => `Bisher ${nf(c.borrow.asked)} Anfragen, ${nf(c.borrow.wrong_answers)} falsche Antworten abgewiesen.`;
const setHtml = (id, html) => { const e = document.getElementById(id); if (e && e.innerHTML !== html) e.innerHTML = html; };
const shareRow = (x) => `<div class="chain" id="shr-${esc(x.net)}">
      <div class="name">${esc(x.name)}<span id="shp-${esc(x.net)}">${sharePills(x)}</span></div>${sw(`sh-${x.net}`, x.share, !(x.node && x.node.running) && !x.share)}
      <div class="info" id="shi-${esc(x.net)}">${nodeInfo(x.node)}</div>
      <div class="info" id="shn-${esc(x.net)}"></div>
      <input class="pay" id="pt-${esc(x.net)}" placeholder="Zahladresse für den Anteil der Leiher (optional)" value="${esc(x.payto || '')}" autocomplete="off" spellcheck="false">
    </div>`;
// Leihen-Zeile. Die Liste kommt aus den Angeboten der verbundenen Arcades; eine Chain, deren Regeln diese Box nicht hat
// (checkable false), steht nur zur Ansicht da: ohne Schalter, mit Hinweis, warum.
const noRules = (x) => x.genesis
  ? 'Leihen geht hier noch nicht: ARCADE hat keinen Proof of Work, für die Prüfung ihrer Blöcke fehlt dieser Box noch der eigene Header-Check.'
  : 'Leihen geht hier nicht: diese Box kennt die Regeln dieser Chain nicht und könnte ihre Blöcke nicht prüfen.';
const borrowRow = (x, here) => `<div class="chain" id="brr-${esc(x.net)}">
      <div class="name">${esc(x.name)}<span id="brp-${esc(x.net)}">${borrowPills(x, here)}</span></div>${x.checkable ? sw(`br-${x.net}`, x.borrow) : ''}
      <div class="info" id="bri-${esc(x.net)}">${borrowInfo(x)}</div>
      <div class="info" id="brn-${esc(x.net)}">${x.checkable ? '' : `<span class="warn">${noRules(x)}</span>`}</div>
    </div>`;
// eine Zeile, die die Box nicht mehr fuehrt: Schalter aus und gesperrt, Hinweis in ihrer Box
// (kommt sie wieder: Sperre und Hinweis weg, der Schalter bleibt aus, bis du ihn waehlst)
function back(kind, net) {
  const s = document.getElementById(`${kind}-${net}`);
  if (s && s.dataset.gone) { s.disabled = false; delete s.dataset.gone; setHtml(`${kind}n-${net}`, ""); }
}
function gone(kind, net) {
  const s = document.getElementById(`${kind}-${net}`);
  if (s && !s.dataset.gone) { s.checked = false; s.disabled = true; s.dataset.gone = 1; }
  setHtml(`${kind}n-${net}`, '<span class="warn">Nicht mehr in der Liste der Box – wird beim Speichern nicht mitgeschickt. Verschwindet mit „Neu laden“.</span>');
}

async function chainsView(quiet = false) {
  if (!quiet) view.innerHTML = '<div class="box"><p class="muted">Lade …</p></div>';
  let c;
  try { c = await api('/chains'); } catch (e) { if (!quiet) view.innerHTML = `<div class="box"><p class="msg err">${esc(e.message)}</p></div>`; return; }
  if (tab !== 'chains') return;
  const here = Object.fromEntries(c.chains.map((x) => [x.net, x.node && x.node.running]));
  if (quiet && $('#save')) {
    // vorhandene Zeilen: nur Statuszeilen und Zaehler (Schalter und Zahladressen bleiben, wie sie sind); neue: anhaengen
    c.chains.forEach((x) => {
      if (!document.getElementById(`shr-${x.net}`)) $('#sh-list').insertAdjacentHTML('beforeend', shareRow(x));
      back("sh", x.net);       setHtml(`shp-${x.net}`, sharePills(x)); setHtml(`shi-${x.net}`, nodeInfo(x.node));
    });
    c.borrow.chains.forEach((x) => {
      if (!document.getElementById(`brr-${x.net}`)) $('#br-list').insertAdjacentHTML('beforeend', borrowRow(x, here));
      back("br", x.net);       setHtml(`brp-${x.net}`, borrowPills(x, here)); setHtml(`bri-${x.net}`, borrowInfo(x));
    });
    chainsCur.chains.filter((o) => !c.chains.some((x) => x.net === o.net)).forEach((o) => gone('sh', o.net));
    chainsCur.borrow.chains.filter((o) => !c.borrow.chains.some((x) => x.net === o.net)).forEach((o) => gone('br', o.net));
    setHtml('sh-count', shareCount(c)); setHtml('br-count', borrowCount(c));
    chainsCur = c;
    return;
  }
  chainsCur = c;
  view.innerHTML = `<div class="box"><h2>Teilen</h2>
      <p class="muted">Andere Arcades dürfen die Knoten dieser Box fragen: nur Blöcke, Transaktionen und Mempool lesen und fertig signierte Transaktionen weitergeben – nie die Wallet. Angeboten wird eine Chain nur, wenn ihr Knoten synchron ist.</p>
      <div id="sh-list">${c.chains.map(shareRow).join('')}</div>
      <p class="muted" id="sh-count">${shareCount(c)}</p></div>
    <div class="box"><h2>Leihen</h2>
      <p class="muted">Chains, die verbundene Arcades gerade anbieten: eine, deren Knoten hier nicht läuft, bei einer Arcade lesen, die sie teilt. Blöcke und Transaktionen werden geprüft (Hash, Merkle-Wurzel, Arbeit, bei Kotia die Signatur); Höhe und Mempool sind das Wort des Teilers.</p>
      <div id="br-list">${c.borrow.chains.map((x) => borrowRow(x, here)).join('')}</div>
      <p class="muted" id="br-count">${borrowCount(c)}</p></div>
    <div class="box"><div class="row" style="margin-top:0"><button id="save">Speichern</button><button class="alt" id="reload">Neu laden</button></div>
      <p class="muted">Speichern signiert die Einstellungen mit deinem Admin-Konto.</p></div>`;
  $('#reload').onclick = () => chainsView();
  $('#save').onclick = async () => {
    const box = $('#save').closest('.box');
    const cur = chainsCur;   // der neueste Stand: genau die Liste, die die Box jetzt fuehrt
    const on = (id) => { const e = document.getElementById(id); return !!(e && e.checked && !e.disabled); };
    const sh = {}, br = {}, pt = {};
    cur.chains.forEach((x) => { sh[x.net] = on(`sh-${x.net}`); const e = document.getElementById(`pt-${x.net}`); const a = e ? e.value.trim() : ''; if (a) pt[x.net] = a; });
    cur.borrow.chains.filter((x) => x.checkable).forEach((x) => { br[x.net] = on(`br-${x.net}`); });
    const brOn = Object.keys(br).filter((n) => br[n]).sort();
    const lines = [
      'share ' + cur.chains.map((x) => `${x.net}=${sh[x.net] ? 1 : 0}`).join(' '),
      'borrow ' + (brOn.length ? brOn.join(' ') : '-'),   // nur die eingeschalteten, sortiert (wie main.rs chains_message)
      'payto ' + cur.chains.map((x) => `${x.net}=${pt[x.net] || '-'}`).join(' '),
    ];
    try {
      msg(box, 'Signiere und speichere …', 'wait');
      await signed('/chains', 'arcadeos-chains', lines, { share: sh, borrow: br, payto: pt });
      msg(box, 'Gespeichert. Angebote ändern sich innerhalb von 20 Sekunden.', 'ok');
      setTimeout(() => { if (tab === 'chains') chainsView(true); }, 1500);
    } catch (e) { msg(box, e.message); }
  };
  // EIN Timer (der alte wird ersetzt, nicht vermehrt): Stand alle 30 s, leise
  clearInterval(timer);
  timer = setInterval(() => { if (tab === 'chains') chainsView(true); }, 30000);
}

async function appsView() {
  view.innerHTML = '<div class="box"><p class="muted">Lade …</p></div>';
  let a;
  try { a = await api('/apps'); } catch (e) { view.innerHTML = `<div class="box"><p class="msg err">${esc(e.message)}</p></div>`; return; }
  if (tab !== 'apps') return;
  const own = a.apps.filter((x) => x.builtin), chain = a.apps.filter((x) => !x.builtin);
  const flags = (x) => [x.wallet && 'nutzt die Wallet', x.media && 'Kamera/Mikrofon', x.multiplayer && 'Mehrspieler'].filter(Boolean).join(' · ');
  const row = (x) => `<div class="chain"><div class="name">${esc(x.name)}${x.version ? ` <span class="pill">${esc(x.version)}</span>` : ''}${x.builtin ? '<span class="pill">von dieser Box</span>' : ''}</div>${sw(`ap-${x.id}`, x.on)}
      <div class="info">${x.builtin ? '' : `von ${x.tag ? '@' + esc(x.tag) : esc(x.creator)}${x.genre ? ' · ' + esc(x.genre) : ''}${flags(x) ? ' · ' + flags(x) : ''}<br>`}${esc(x.about || '')}</div></div>`;
  // je Chain ein Kasten: Stand des Index (eigener Knoten / geliehen, bis Block, Fehler) und ihre Apps
  const chains = a.chains || [];
  const chainBox = (c) => {
    const list = chain.filter((x) => (x.chain || 'test') === c.chain);
    const behind = c.tip != null && c.height < c.tip ? ` von ${nf(c.tip)}` : '';
    return `<div class="box"><h2>${esc(c.name)} <span class="pill">${list.length}</span> <span class="pill">${c.source === 'own' ? 'eigener Knoten' : 'geliehen'}</span></h2>
      <p class="muted">Gelesen bis Block ${nf(c.height)}${behind}, ${nf(c.inscriptions)} Inschriften.${c.error ? ` <span class="msg err">${esc(c.error)}</span>` : ''}</p>
      ${list.length ? list.map(row).join('') : '<p class="muted">Noch keine Apps gefunden.</p>'}</div>`;
  };
  view.innerHTML = `<div class="box"><h2>Apps dieser Box</h2>${own.map(row).join('')}</div>
    <div class="box"><h2>Eingeschriebene Apps <span class="pill">${chain.length}</span></h2>
      <p class="muted">Aus allen Chains gelesen: eigene Knoten und jede Chain, deren Leihen unter „Chains“ an ist. Jede App ist zuerst aus.</p></div>
    ${chains.map(chainBox).join('')}
    <div class="box"><div class="row" style="margin-top:0"><button id="save">Speichern</button><button class="alt" id="reload">Neu laden</button></div>
      <p class="muted">Speichern signiert die Schalter mit deinem Admin-Konto.</p></div>`;
  $('#reload').onclick = () => appsView();
  $('#save').onclick = async () => {
    const box = $('#save').closest('.box');
    const on = {};
    a.apps.forEach((x) => { on[x.id] = $(`#ap-${CSS.escape(x.id)}`).checked; });
    const keys = Object.keys(on).sort();
    const sorted = Object.fromEntries(keys.map((k) => [k, on[k]]));
    try {
      msg(box, 'Signiere und speichere …', 'wait');
      await signed('/apps', 'arcadeos-apps', ['apps ' + keys.map((k) => `${k}=${on[k] ? 1 : 0}`).join(' ')], { apps: sorted });
      msg(box, 'Gespeichert.', 'ok');
    } catch (e) { msg(box, e.message); }
  };
}

// ------------------------------------------------------------------ Reiter: Miner (Merge-Mining mit der GPU)
const NAMES = { pep: 'Pepecoin', doge: 'Dogecoin', flop: 'Flopcoin', shic: 'Shibacoin', lky: 'Luckycoin', jkc: 'Junkcoin' };
function since(t) {
  const s = Math.max(0, Math.floor(Date.now() / 1000) - t);
  return s < 120 ? `vor ${s} s` : s < 7200 ? `vor ${Math.round(s / 60)} min` : `vor ${Math.round(s / 3600)} h`;
}
async function minerView(quiet) {
  if (!quiet) view.innerHTML = '<div class="box"><p class="muted">Lade …</p></div>';
  let a;
  try { a = await api('/miner'); } catch (e) { view.innerHTML = `<div class="box"><p class="msg err">${esc(e.message)}</p></div>`; return; }
  if (tab !== 'miner') return;
  const m = a.miner;
  const state = !a.watcher ? '<span class="bad">Wächter läuft nicht – der Schalter wirkt erst, wenn er wieder läuft</span>'
    : a.running ? (m ? '<span class="ok">läuft</span>' : '<span class="warn">startet …</span>') : a.switch ? '<span class="warn">startet …</span>' : 'aus';
  const blk = (x) => x ? `${nf(x.h)} (${since(x.t)})` : '–';
  let body = '';
  if (m) {
    const rows = m.riders.map((r) => `<div class="chain"><div class="name">${esc(NAMES[r.chain] || r.chain)}</div><div>${r.h != null ? 'Block ' + nf(r.h + 1) : '<span class="muted">wartet</span>'}</div>
      <div class="info">${r.tx != null ? nf(r.tx) + ' Transaktionen' : 'noch keine Vorlage'} · ${nf(r.peers)} Knoten</div></div>`).join('');
    body = `<div class="box"><h2>Testnetze</h2>
      <div class="chain"><div class="name">Litecoin Testnet</div><div>Block ${nf(m.ltc.h + 1)}${m.ltc.pause ? ' <span class="pill">Pause</span>' : ''}</div>
        <div class="info">eigene in Folge ${nf(m.ltc.row)} · letzter eigener ${blk(m.last1)} · ${nf(m.ltc.peers)} Knoten${m.chain1 != null ? ` · ${nf(m.chain1)} von ${nf(m.sent1)} gesendeten in der Kette` : ''}</div></div>
      <div class="chain"><div class="name">Pepecoin Testnet</div><div>Block ${nf(m.pep.h + 1)}</div>
        <div class="info">letzter eigener ${blk(m.last2)} · ${nf(m.pep.peers)} Knoten · ${nf(m.sent2)} gesendet</div></div></div>
      <div class="box"><h2>Mainnet <span class="pill${m.won ? ' on' : ''}">${nf(m.won)} Treffer</span></h2>${rows}
      ${m.hits.length ? `<p>${m.hits.map((h) => `${esc(NAMES[h.chain] || h.chain)} Block ${nf(h.h)} ${since(h.t)}`).join('<br>')}</p>` : ''}</div>`;
  }
  view.innerHTML = `<div class="box"><h2>Merge-Miner</h2>
      <div class="chain"><div class="name">Miner an</div>${sw('mn-on', a.switch, !a.watcher)}
        <div class="info">${state}${m ? ` · ${nf(m.rate)} H/s · seit ${since(m.start)}` : ''}<br>Nach einem Neustart der Box ist er aus. Schalten signiert dein Admin-Konto.</div></div></div>${body}`;
  $('#mn-on').onchange = async (ev) => {
    const on = ev.target.checked, box = ev.target.closest('.box');
    try {
      msg(box, 'Signiere …', 'wait');
      await signed('/miner', 'arcadeos-miner', ['miner ' + (on ? 'on' : 'off')], { on });
      msg(box, on ? 'An – startet in wenigen Sekunden.' : 'Aus – stoppt in wenigen Sekunden.', 'ok');
      setTimeout(() => { if (tab === 'miner') minerView(true); }, 5000);
    } catch (e) { ev.target.checked = !on; msg(box, e.message); }
  };
  clearInterval(timer);
  timer = setInterval(() => { if (tab === 'miner' && !document.querySelector('.msg.wait')) minerView(true); }, 10000);
}

refresh();
