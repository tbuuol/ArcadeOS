// Ordinals (Plan /state/log/ord-tool-plan-2026-12-11.md, Nutzer 2026-12-11 "Ja, so bauen"): dritter Reiter
// "Ordinals" in der Muenzliste von tLTC und tBTC.
//   Adresse: nur die Native-SegWit-Adresse des Kontos (Ord ist auf SegWit beschraenkt; Taproot nur im Hintergrund fuer
//     Commit/Reveal, nie waehlbar). Bei einem anderen Typ ein Hinweis mit Knopf "Switch to Native SegWit".
//   Mitte: Inscriptions (mit Vorschau) | Tokens (LTC-20 / BRC-20) | Runes | Names.
//   Rechts: "Ord actions".
// Vorschau: Text als Text, Bilder nur als <img> aus einer data:-URL (dort laufen keine Skripte), alles andere als Download.

import * as W from './wallet.js?v=11';
import * as T from './ordtx.js?v=2';

let X = null;   // Helfer aus app.js (api, esc, msg, toast, confirmCard, unlock, cw, curType, setType, chain, chainParams, setBusy, txLink)
export function setup(helpers) { X = helpers; }

const st = {
  sub: 'insc',      // insc | tok | runes | names
  data: null,       // /api/ord/view
  chain: '',
  addr: '',
  detail: null,     // gewaehlte Inscription (id)
  loading: null,
};
const e = (v) => X.esc(v);
const api = (op, body) => X.api(`/api/ord/${op}`, { chain: X.chain(), ...body });
const SUBS = [['insc', 'Inscriptions'], ['tok', 'Tokens'], ['runes', 'Runes'], ['names', 'Names']];
const previews = new Map();   // id -> Promise der Vorschau (je Kette)

function segwitAddr() { return (X.cw()?.addresses || []).find((a) => a.type === 'native') || null; }

/** Der Reiter (Mitte) */
export function ordPane(el) {
  if (!el) return;
  const a = segwitAddr();
  if (X.chain() !== st.chain || (a?.address || '') !== st.addr) {
    st.chain = X.chain(); st.addr = a?.address || ''; st.data = null; st.detail = null; previews.clear();
  }
  // unlocked or locked since the last load: load again (the Taproot hint needs the words)
  if (st.data && st.withTap !== !!X.acct()) st.data = null;
  el.innerHTML = `<div class="tabs" id="dsub">${SUBS.map(([k, t]) => `<button type="button" data-s="${k}" class="${k === st.sub ? 'on' : ''}">${t}</button>`).join('')}</div><div id="dbody"></div>`;
  el.querySelectorAll('#dsub button').forEach((b) => { b.onclick = () => { st.sub = b.dataset.s; st.detail = null; ordPane(el); }; });
  draw(el.querySelector('#dbody'));
}

/** Nach neuem Block: Daten neu laden, nur bei Aenderung neu zeichnen */
export function ordRefresh(el) {
  if (!el || !st.data) return ordPane(el);
  const before = JSON.stringify(st.data);
  load().then(() => { if (JSON.stringify(st.data) !== before) ordPane(el); }).catch(() => {});
}

function load() {
  const a = segwitAddr();
  if (!a) return Promise.reject(new Error('no address'));
  st.withTap = !!X.acct();
  st.loading = api('view', { address: a.address, taproot: tapAddr() }).then((d) => { st.data = d; return d; }).finally(() => { st.loading = null; });
  return st.loading;
}

/** The background Taproot address (BIP86), only while unlocked: computed here from the words, kept nowhere */
function tapAddr() {
  if (!X.acct()) return '';
  try { const k = keys(); return W.addressOf(k.c, 'taproot', k.tap); } catch { return ''; }
}

/** Hint above the view: coins on the background Taproot address (they belong on SegWit) */
function tapHint(body, d) {
  const t = d.taproot;
  if (!t || !t.outputs) return;
  const p = document.createElement('div');
  p.className = 'msg wait';
  p.innerHTML = `${(t.total / 1e8).toFixed(8)} ${e(d.unit)} in ${t.outputs} output${t.outputs === 1 ? '' : 's'} sit on your background Taproot address${t.carried ? ` (${t.carried} with inscriptions or runes)` : ''} – they belong on SegWit. <button type="button" class="link dtapback">Bring back to SegWit …</button>`;
  p.querySelector('.dtapback').onclick = () => { act.k = 'rec'; act.recAuto = true; actionsPane(act.el); act.el?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' }); };
  body.prepend(p);
}

function draw(body) {
  if (!body) return;
  const a = segwitAddr();
  if (!a || X.curType() !== 'native') {
    body.innerHTML = X.cw()?.needs_unlock
      ? '<p class="muted">Unlock first (in the account on the left).</p>'
      : `<p class="muted">Ordinals use the Native SegWit address of this account.</p><div class="row"><button type="button" class="alt dnative">Switch to Native SegWit</button></div>`;
    body.querySelector('.dnative')?.addEventListener('click', () => X.setType('native'));
    return;
  }
  if (!st.data) {
    body.innerHTML = '<p class="muted">Loading …</p>';
    load().then(() => draw(body)).catch((err) => { body.innerHTML = `<p class="msg wait">${e(err.message)}</p>`; });
    return;
  }
  ({ insc: drawInsc, tok: drawTokens, runes: drawRunes, names: drawNames })[st.sub](body, st.data);
  tapHint(body, st.data);
}

// ------------------------------------------------------------------ Inscriptions
function drawInsc(body, d) {
  if (st.detail) return drawDetail(body, d, st.detail);
  const list = d.inscriptions || [];
  if (!list.length) {
    body.innerHTML = `<div class="empty"><p>No inscriptions on this address yet.</p><p class="muted">Inscribe something with “Ord actions”, or receive one at <span class="mono brk">${e(d.address)}</span>.</p></div>`;
    return;
  }
  body.innerHTML = `<div class="dgrid">${list.map((i) => `<div class="dcard" role="button" tabindex="0" data-id="${e(i.id)}">
      <div class="dprev" data-p="${e(i.id)}"><span class="muted small">${e(i.content_type || '?')}</span></div>
      <div class="small"><b>#${e(i.number)}</b>${i.name ? ` · ${e(typeof i.name === 'string' ? i.name : i.name.name || '')}` : ''}${i.map ? ` · ${e(d.map_suffix.slice(1))}` : ''}</div>
      <div class="muted small">Block ${e(i.height)}</div></div>`).join('')}</div>
    <p class="muted small">${d.total} inscription${d.total === 1 ? '' : 's'} on ${e(d.address)}${d.more ? ` (the first ${list.length} shown)` : ''}.</p>`;
  body.querySelectorAll('.dcard').forEach((c) => {
    const open = () => { st.detail = c.dataset.id; drawInsc(body, d); };
    c.onclick = open; c.onkeydown = (ev) => { if (ev.key === 'Enter') open(); };
  });
  body.querySelectorAll('.dprev').forEach((p) => preview(p, p.dataset.p, false));
}

function drawDetail(body, d, id) {
  const i = (d.inscriptions || []).find((x) => x.id === id);
  if (!i) { st.detail = null; return drawInsc(body, d); }
  body.innerHTML = `<div class="row"><button type="button" class="link dback">← All inscriptions</button></div>
    <div class="dbig" data-p="${e(id)}"><p class="muted">Loading …</p></div>
    <dl class="kv"><dt>Number</dt><dd>#${e(i.number)}</dd><dt>ID</dt><dd class="mono brk">${e(id)}</dd>
    <dt>Type</dt><dd>${e(i.content_type || '?')}${i.content_length != null ? ` · ${e(i.content_length)} bytes` : ''}</dd>
    <dt>Block</dt><dd>${e(i.height)}</dd><dt>Location</dt><dd class="mono brk">${e(i.satpoint || '')}</dd>
    ${i.name ? `<dt>Name</dt><dd>${e(typeof i.name === 'string' ? i.name : i.name.name || '')}</dd>` : ''}</dl>
    <div class="row"><button type="button" class="alt dsend">Send this inscription …</button></div>`;
  body.querySelector('.dback').onclick = () => { st.detail = null; drawInsc(body, d); };
  body.querySelector('.dsend').onclick = () => { act.k = 'send'; act.sendId = id; actionsPane(act.el); act.el?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' }); };
  preview(body.querySelector('.dbig'), id, true);
}

/** Vorschau in `el`: Text (gekuerzt, wenn klein), Bild als <img>, sonst Download */
function preview(el, id, big) {
  if (!previews.has(id)) previews.set(id, api('content', { id }));
  previews.get(id).then((c) => {
    if (!el.isConnected) return;
    if (c.too_large) { el.innerHTML = `<span class="muted small">${e(c.content_type)} · ${e(c.size)} bytes (too large for a preview)</span>`; return; }
    if (c.text != null) {
      const t = big ? c.text : c.text.slice(0, 160);
      el.innerHTML = `<pre class="dtext">${e(t)}${!big && c.text.length > 160 ? '…' : ''}</pre>`;
      return;
    }
    const ct = String(c.content_type || '');
    if (/^image\/(png|jpeg|gif|webp|avif|svg\+xml)$/.test(ct) && !c.content_encoding) {
      const img = document.createElement('img');
      img.alt = ''; img.className = 'dimg'; img.src = `data:${ct};base64,${c.base64}`;
      el.replaceChildren(img);
      return;
    }
    el.innerHTML = `<span class="muted small">${e(ct || '?')} · ${e(c.size)} bytes</span>${big ? ` <a href="data:application/octet-stream;base64,${e(c.base64)}" download="${e(id)}">Download</a>` : ''}`;
  }).catch((err) => { if (el.isConnected) el.innerHTML = `<span class="muted small">${e(err.message)}</span>`; });
}

// ------------------------------------------------------------------ Tokens / Runes / Names
/** Betrag mit 18 Stellen (OPI-Form) auf die Stellen des Tickers */
function amt(raw, dec) {
  const s = String(raw || '0').padStart(19, '0');
  const int = s.slice(0, -18).replace(/^0+(?=\d)/, '');
  const frac = s.slice(-18).slice(0, Number(dec ?? 18)).replace(/0+$/, '');
  return frac ? `${int}.${frac}` : int;
}

function drawTokens(body, d) {
  const list = (d.tokens || []).filter((t) => t.total_balance !== '0' || t.balance !== '0');
  if (!list.length) { body.innerHTML = `<div class="empty"><p>No ${e(d.token_name)} tokens on this address yet.</p></div>`; return; }
  body.innerHTML = `<div class="list log">${list.map((t) => {
    const dec = t.ticker_decimals;
    const trans = BigInt(t.balance || '0') - BigInt(t.available_balance || '0');
    return `<div class="li"><div><b>${e(t.tick)}</b></div><div class="small">Available <b>${e(amt(t.available_balance, dec))}</b>${trans > 0n ? ` · transferable ${e(amt(trans.toString(), dec))}` : ''}${t.prog_balance && t.prog_balance !== '0' ? ` · in BRC2.0 ${e(amt(t.prog_balance, dec))}` : ''}</div></div>`;
  }).join('')}</div><p class="muted small">${e(d.token_name)}: available = can be inscribed as a transfer; transferable = waiting in transfer inscriptions.</p>`;
}

function drawRunes(body, d) {
  const list = d.runes || [];
  if (!list.length) { body.innerHTML = '<div class="empty"><p>No runes on this address yet.</p></div>'; return; }
  body.innerHTML = `<div class="list log">${list.map((r) => `<div class="li"><div><b>${e(r[0])}</b></div><div class="small">${e(r[1])} ${e(r[2] || '')}</div></div>`).join('')}</div>`;
}

function drawNames(body, d) {
  const names = d.names || [];
  const maps = d.maps || [];
  if (!names.length && !maps.length) { body.innerHTML = '<div class="empty"><p>No names and no block claims on this address yet.</p></div>'; return; }
  const nm = (n) => (typeof n === 'string' ? n : n?.name || '');
  body.innerHTML = `<div class="list log">${names.map((n) => `<div class="li"><div><b>${e(nm(n.name))}</b></div><div class="muted small mono brk">${e(n.inscription_id)}</div></div>`).join('')}
    ${maps.map((m) => `<div class="li"><div><b>${e(m.claim?.name || '')}</b></div><div class="muted small mono brk">${e(m.inscription_id)}</div></div>`).join('')}</div>`;
}

// ------------------------------------------------------------------ Aktionen (rechts)
const ACTS = [['insc', 'Inscribe'], ['send', 'Send'], ['tok', 'Tokens'], ['name', 'Names'], ['rune', 'Runes'], ['rec', 'Recover']];
const act = { k: 'insc', pending: null, sendId: '', el: null };   // pending: {offer, signed commit/reveal, content} bis der Reveal durch ist

export function actionsPane(el) {
  act.el = el;
  if (!el || el.classList.contains('hidden')) return;
  const a = segwitAddr();
  if (!a || X.curType() !== 'native') { el.innerHTML = '<p class="muted">Ord actions use the Native SegWit address (switch on the left).</p>'; return; }
  el.innerHTML = `<div class="tabs" id="dact">${ACTS.map(([k, t]) => `<button type="button" data-a="${k}" class="${k === act.k ? 'on' : ''}">${t}</button>`).join('')}</div><div id="dactbody"></div>`;
  el.querySelectorAll('#dact button').forEach((b) => { b.onclick = () => { act.k = b.dataset.a; actionsPane(el); }; });
  const body = el.querySelector('#dactbody');
  if (act.k === 'insc') drawInscribe(body, a.address);
  else if (act.k === 'send') drawSend(body, a.address);
  else if (act.k === 'tok') drawTokenAct(body, a.address);
  else if (act.k === 'name') drawNameAct(body, a.address);
  else if (act.k === 'rec') drawRecover(body, a.address);
  else drawRuneAct(body, a.address);
}

function b64(bytes) {
  let s = '';
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

function drawInscribe(box, addr) {
  const unit = X.chain() === 'btctest' ? 'tBTC' : 'tLTC';
  box.innerHTML = `<div class="obox">
    <p class="ohelp">Writes a text or a file into the chain as an inscription. It arrives at your SegWit address <span class="mono brk">${e(addr)}</span>. Two transactions: a commit (pays) and a reveal (writes); both are built by the box and checked and signed here.</p>
    <label class="ocheck"><input type="radio" name="dkind" value="text" checked> Text</label>
    <label class="ocheck"><input type="radio" name="dkind" value="file"> File</label>
    <div id="dtextin"><label for="dtext">Text</label><textarea id="dtext" rows="5" spellcheck="false"></textarea></div>
    <div id="dfilein" class="hidden"><label for="dfile">File (up to about 397,000 bytes)</label><input type="file" id="dfile"></div>
    <label for="dctype">Content type</label><input id="dctype" autocapitalize="none" spellcheck="false" value="text/plain;charset=utf-8">
    <label for="dfee">Fee (sat/vByte)</label><div class="inrow"><input id="dfee" inputmode="decimal" value=""><button type="button" class="link hidden" id="dfeeuse">Use suggestion</button></div>
    <p class="muted small feebox" id="dfeehint">Loading fee level …</p>
    <div class="row"><button type="button" id="dgo">Inscribe …</button></div><div class="oresult" id="dres"></div></div>`;
  const kind = () => box.querySelector('input[name="dkind"]:checked').value;
  box.querySelectorAll('input[name="dkind"]').forEach((r) => { r.onchange = () => {
    box.querySelector('#dtextin').classList.toggle('hidden', kind() !== 'text');
    box.querySelector('#dfilein').classList.toggle('hidden', kind() !== 'file');
    if (kind() === 'text') box.querySelector('#dctype').value = 'text/plain;charset=utf-8';
  }; });
  box.querySelector('#dfile').onchange = (ev) => { const f = ev.target.files?.[0]; if (f?.type) box.querySelector('#dctype').value = f.type; };
  let min = 1;
  X.api(`/api/feehint?chain=${X.chain()}`).then((h) => {
    const fe = box.querySelector('#dfee');
    if (!fe || !box.isConnected) return;
    min = h.min || 1;
    if (!fe.value) fe.value = String(min);
    const sug = h.suggest;
    box.querySelector('#dfeehint').textContent = `At least ${String(min)} sat/vByte.${h.note ? ` ${h.note}` : ''}${sug && sug > min ? ` Suggested: ${String(sug)} sat/vByte.` : ''}`;
    if (sug && sug > min) { const u = box.querySelector('#dfeeuse'); u.classList.remove('hidden'); u.onclick = () => { fe.value = String(sug); }; }
  }).catch(() => { const h = box.querySelector('#dfeehint'); if (h) h.textContent = 'No fee level – the minimum fee of the chain applies.'; });
  box.querySelector('#dgo').onclick = async () => {
    const res = box.querySelector('#dres');
    try {
      let body;
      if (kind() === 'text') {
        body = new TextEncoder().encode(box.querySelector('#dtext').value);
      } else {
        const f = box.querySelector('#dfile').files?.[0];
        if (!f) throw new Error('Please choose a file.');
        body = new Uint8Array(await f.arrayBuffer());
      }
      if (!body.length) throw new Error('Nothing to inscribe.');
      const ctype = box.querySelector('#dctype').value.trim();
      if (!ctype) throw new Error('Please give a content type.');
      const rate = Number((box.querySelector('#dfee').value || String(min)).trim().replace(',', '.'));
      if (!(rate >= min)) throw new Error(`The fee must be at least ${String(min)} sat/vByte (otherwise the node will not take it).`);
      await inscribe(box, res, addr, ctype, body, rate, unit);
    } catch (err) { X.msg(box, err.message); }
  };
  if (act.pending) drawPending(box.querySelector('#dres'));
}

/** Schluessel dieses Kontos nur hier im Browser: SegWit (zahlt, empfaengt) und Taproot BIP86 (nur im Hintergrund) */
function keys() {
  const c = X.cp(), words = X.acct().words;
  const seg = W.keyFor(words, c, 'native');
  const tap = W.keyFor(words, c, 'taproot');
  return { c, seg, segAddr: W.addressOf(c, 'native', seg), segScript: `0014${T.hex(seg.h160)}`, tap };
}

/** Prueft das Angebot der Box gegen die eigene Rechnung, signiert Commit und Reveal */
export function checkAndSign(o, k, ctype, body) {
  const commit = T.commitFor(k.tap.priv, ctype, body);
  const spk = T.hex(commit.scriptPubKey);
  const c = o.commit, r = o.reveal;
  const asTx = (t) => ({ version: t.version, locktime: t.locktime, inputs: t.inputs.map((i) => ({ txid: i.txid, vout: i.vout, sequence: i.sequence })), outputs: t.outputs.map((x) => ({ value: x.value, script: T.unhex(x.script) })) });
  let commitSigned = null;
  if (o.phase === 'reveal') {
    // a commit for this content waits already (found by the box at our own commit address): only the reveal
    if (r.inputs.length !== 1 || r.inputs[0].script !== spk) throw new Error('The reveal does not spend your commit for this content – nothing signed.');
  } else {
    if (!c.inputs.every((i) => i.script === k.segScript)) throw new Error('The box offered coins that are not on your SegWit address – nothing signed.');
    if (c.outputs[0]?.script !== spk) throw new Error('The commit address of the box does not match your key and content – nothing signed.');
    if (c.outputs.slice(1).some((x) => x.script !== k.segScript) || c.outputs.length > 2) throw new Error('The commit pays somewhere else – nothing signed.');
    const ctx = asTx(c);
    if (T.txid(ctx) !== o.commit_txid || r.inputs.length !== 1 || r.inputs[0].txid !== o.commit_txid || r.inputs[0].vout !== 0) throw new Error('The reveal does not spend this commit – nothing signed.');
    if (r.inputs[0].amount !== c.outputs[0].value || r.inputs[0].script !== spk) throw new Error('The reveal input does not match the commit – nothing signed.');
    commitSigned = W.signMeasured(c, k.seg, 'native');
  }
  if (r.outputs.length !== 1 || r.outputs[0].script !== k.segScript) throw new Error('The reveal does not go to your SegWit address – nothing signed.');
  const rtx = asTx(r);
  const msg = T.sighash(rtx, 0, [{ value: r.inputs[0].amount, script: commit.scriptPubKey }], 0, commit.leaf);
  rtx.inputs[0].witness = [T.signSchnorr(msg, k.tap.priv), commit.script, commit.control];
  const w = T.weight(rtx);
  if (w > T.MAX_STANDARD_TX_WEIGHT) throw new Error(`The reveal weighs ${w} WU, more than ${T.MAX_STANDARD_TX_WEIGHT} – nothing signed.`);
  return { commit: commitSigned, reveal: { hex: T.hex(T.serialize(rtx)), weight: w, txid: T.txid(rtx) } };
}

async function inscribe(box, res, addr, ctype, body, rate, unit) {
  X.setBusy(true);
  const btn = box.querySelector('#dgo'); btn.disabled = true; res.innerHTML = '';
  try {
    if (!await X.unlock(box, 'To sign, I need your password (it signs the transaction):')) return;
    const k = keys();
    if (k.segAddr !== addr) throw new Error('This address does not match your words – nothing sent.');
    X.msg(box, 'The box builds commit and reveal …', 'wait');
    const xk = T.xonly(k.tap.priv).x;
    const o = await api('inscribe', { address: addr, x: T.hex(xk), content_type: ctype, body: b64(body), rate });
    const s = checkAndSign(o, k, ctype, body);
    X.msg(box, '', 'muted');
    const coin = (v) => `${(v / 1e8).toFixed(8)} ${unit}`;
    if (o.phase === 'reveal') {
      const lines = [['What', `${ctype}, ${body.length.toLocaleString('en-GB')} bytes`], ['To', `${addr} (Native SegWit)`],
        ['Commit', `already there (${String(o.commit_txid).slice(0, 16)}…) – only the reveal is sent`], ['Reveal fee', coin(o.reveal.fee)],
        ['Inscription output', `${coin(o.postage)} (stays yours)`], ['Inscription', o.inscription_id]];
      if (!await X.confirmCard(box, 'Finish this inscription?', lines, 'Sign and send')) { X.msg(box, 'Cancelled.', 'muted'); return; }
      act.pending = { o, s, chain: X.chain(), ctype, size: body.length, commitSent: o.commit_txid };
      await sendReveal(res);
      return;
    }
    const total = o.commit.fee + o.reveal.fee + o.postage;
    const lines = [['What', `${ctype}, ${body.length.toLocaleString('en-GB')} bytes`], ['To', `${addr} (Native SegWit)`],
      ['Reveal size', `${s.reveal.weight.toLocaleString('en-GB')} WU of ${T.MAX_STANDARD_TX_WEIGHT.toLocaleString('en-GB')} (${o.reveal_vsize} vByte)`],
      ['Commit fee', `${coin(o.commit.fee)} (${s.commit.vsize} vByte)`], ['Reveal fee', coin(o.reveal.fee)],
      ['Inscription output', `${coin(o.postage)} (stays yours, carries the inscription)`],
      ['Leaving your free coins', coin(total)], ['Inscription', o.inscription_id]];
    if (!await X.confirmCard(box, 'Inscribe?', lines, 'Sign and send')) { X.msg(box, 'Cancelled.', 'muted'); return; }
    act.pending = { o, s, chain: X.chain(), ctype, size: body.length, commitSent: false };
    const r1 = await api('send', { offer: o.commit_offer, hex: s.commit.hex });
    act.pending.commitSent = r1.txid;
    await sendReveal(res);
  } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btn.disabled = false; }
}

async function sendReveal(res) {
  const p = act.pending;
  try {
    const r2 = await api('send', { offer: p.o.reveal_offer, hex: p.s.reveal.hex });
    act.pending = null;
    const link = X.txLink(p.chain, r2.txid);
    res.innerHTML = `<p class="msg ok">Inscribed – waiting for the next block. Inscription <span class="mono brk">${e(p.o.inscription_id)}</span>${link ? ` <a href="${e(link)}" target="_blank" rel="noopener noreferrer">reveal</a>` : ''}</p>`;
    X.toast('Inscription sent – waiting for the next block.');
    st.data = null;
  } catch (err) {
    drawPending(res, err.message);
  }
}

/** Commit ist draussen, der Reveal noch nicht: hier nachholen (signiert liegt er nur in diesem Tab, nichts gespeichert) */
function drawPending(res, why = '') {
  const p = act.pending;
  if (!p || !res) return;
  res.innerHTML = `<p class="msg wait">The commit was sent (<span class="mono">${e(String(p.commitSent).slice(0, 16))}…</span>), the reveal not yet${why ? `: ${e(why)}` : ''}.</p>
    <div class="row"><button type="button" id="dfinish">Finish reveal</button></div>
    <p class="muted small">Keep this tab open until the reveal is sent. The coins of the commit are not lost: with the same words and the same content the reveal can be built again.</p>`;
  res.querySelector('#dfinish').onclick = () => { if (p.o.reveal_offer) sendReveal(res); };
}

// ------------------------------------------------------------------ Send an inscription
/** Gebuehrenfeld wie beim Senden von Muenzen: Vorschlag des Knotens, selbst einstellbar. -> () => Mindestsatz */
function feeField(box, id) {
  let min = 1;
  X.api(`/api/feehint?chain=${X.chain()}`).then((h) => {
    const fe = box.querySelector(`#${id}`);
    if (!fe || !box.isConnected) return;
    min = h.min || 1;
    if (!fe.value) fe.value = String(min);
    const sug = h.suggest;
    box.querySelector(`#${id}hint`).textContent = `At least ${String(min)} sat/vByte.${h.note ? ` ${h.note}` : ''}${sug && sug > min ? ` Suggested: ${String(sug)} sat/vByte.` : ''}`;
    if (sug && sug > min) { const u = box.querySelector(`#${id}use`); u.classList.remove('hidden'); u.onclick = () => { fe.value = String(sug); }; }
  }).catch(() => { const h = box.querySelector(`#${id}hint`); if (h) h.textContent = 'No fee level – the minimum fee of the chain applies.'; });
  return () => min;
}
const feeHtml = (id) => `<label for="${id}">Fee (sat/vByte)</label><div class="inrow"><input id="${id}" inputmode="decimal" value=""><button type="button" class="link hidden" id="${id}use">Use suggestion</button></div>
    <p class="muted small feebox" id="${id}hint">Loading fee level …</p>`;
function rateOf(box, id, min) {
  const rate = Number((box.querySelector(`#${id}`).value || String(min)).trim().replace(',', '.'));
  if (!(rate >= min)) throw new Error(`The fee must be at least ${String(min)} sat/vByte (otherwise the node will not take it).`);
  return rate;
}

function drawSend(box, addr) {
  const list = st.data?.inscriptions || [];
  if (!list.length) { box.innerHTML = '<p class="muted">No inscriptions on your SegWit address to send.</p>'; return; }
  if (!list.some((i) => i.id === act.sendId)) act.sendId = list[0].id;
  box.innerHTML = `<div class="obox">
    <p class="ohelp">Sends one inscription to another address. Only the output that carries it moves (with its ${e(st.data.unit)} value); the fee comes from your free coins.</p>
    <label for="dsid">Inscription</label><select id="dsid">${list.map((i) => `<option value="${e(i.id)}"${i.id === act.sendId ? ' selected' : ''}>#${e(i.number)} · ${e(i.content_type || '?')}</option>`).join('')}</select>
    <label for="dsto">To (address)</label><input id="dsto" autocapitalize="none" spellcheck="false">
    ${feeHtml('dsfee')}
    <div class="row"><button type="button" id="dsgo">Send …</button></div><div class="oresult" id="dsres"></div></div>`;
  box.querySelector('#dsid').onchange = (ev) => { act.sendId = ev.target.value; };
  const min = feeField(box, 'dsfee');
  box.querySelector('#dsgo').onclick = () => sendInscription(box, addr, min);
}

/** Prueft das Angebot der Box (Eingang 0 = der Ausgang der Inschrift, Ziel selbst aus der Adresse gerechnet) und signiert */
export function checkSend(o, k, c, satpoint, to) {
  const tx = o.tx;
  const [stx, svout] = String(satpoint).split(':');
  if (tx.inputs[0]?.txid !== stx || String(tx.inputs[0]?.vout) !== svout) throw new Error('The box spends another output than the inscription\'s – nothing signed.');
  if (!tx.inputs.every((i) => i.script === k.segScript)) throw new Error('The box offered coins that are not on your SegWit address – nothing signed.');
  const want = T.scriptOf(c, to);
  if (tx.outputs[0]?.script !== want) throw new Error('Output 0 does not go to the address you typed – nothing signed.');
  if (tx.outputs[0].value !== tx.inputs[0].amount) throw new Error('Output 0 does not carry the whole inscription output – nothing signed.');
  if (tx.outputs.length > 2 || tx.outputs.slice(1).some((x) => x.script !== k.segScript)) throw new Error('The rest does not come back to you – nothing signed.');
  return W.signMeasured(tx, k.seg, 'native');
}

async function sendInscription(box, addr, min) {
  const res = box.querySelector('#dsres'), btn = box.querySelector('#dsgo');
  try {
    const id = act.sendId;
    const ins = (st.data?.inscriptions || []).find((i) => i.id === id);
    if (!ins) throw new Error('Please choose an inscription.');
    const to = box.querySelector('#dsto').value.trim();
    if (!to) throw new Error('Please give the recipient\'s address.');
    if (to.startsWith('@')) throw new Error('Inscriptions go to addresses only (no @name).');
    T.scriptOf(X.cp(), to);
    if (to.toLowerCase() === addr.toLowerCase()) throw new Error('That is your own address.');
    const rate = rateOf(box, 'dsfee', min());
    X.setBusy(true); btn.disabled = true; res.innerHTML = '';
    if (!await X.unlock(box, 'To sign, I need your password (it signs the transaction):')) return;
    const k = keys();
    if (k.segAddr !== addr) throw new Error('This address does not match your words – nothing sent.');
    X.msg(box, 'The box builds the transaction …', 'wait');
    const o = await api('send_offer', { address: addr, id, to, rate });
    const signed = checkSend(o, k, X.cp(), ins.satpoint, to);
    X.msg(box, '', 'muted');
    const coin = (v) => `${(v / 1e8).toFixed(8)} ${o.unit}`;
    const others = (o.inscriptions || []).filter((x) => x !== id);
    const lines = [['Inscription', `#${ins.number} (${ins.content_type || '?'})`], ['To', to], ['Goes along', coin(o.value)],
      ...(others.length ? [['Also in this output', `${others.length} more inscription${others.length === 1 ? '' : 's'} – they go along`]] : []),
      ['Fee', `${coin(o.tx.fee)} (${signed.vsize} vByte, ${(o.tx.fee / signed.vsize).toFixed(2)} sat/vByte)`]];
    if (!await X.confirmCard(box, 'Send inscription?', lines, 'Sign and send', others.length ? 'This output carries more than one inscription: all of them go to the recipient.' : '')) { X.msg(box, 'Cancelled.', 'muted'); return; }
    const r = await api('send', { offer: o.offer, hex: signed.hex });
    const link = X.txLink(X.chain(), r.txid);
    res.innerHTML = `<p class="msg ok">Sent – waiting for the next block. ${link ? `<a href="${e(link)}" target="_blank" rel="noopener noreferrer" class="mono">${e(String(r.txid).slice(0, 16))}…</a>` : `<span class="mono">${e(r.txid)}</span>`}</p>`;
    X.toast('Inscription sent – waiting for the next block.');
    st.data = null;
  } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btn.disabled = false; }
}

// ------------------------------------------------------------------ Tokens (LTC-20 / BRC-20) and names: text inscriptions
/** "12.5" with `dec` places -> BigInt in 18-place units (as the index gives balances), or throws */
export function units18(s, dec = 18) {
  const t = String(s).trim();
  if (!/^\d+(\.\d+)?$/.test(t)) throw new Error('Amounts are digits with an optional decimal point.');
  const [i, f = ''] = t.split('.');
  if (f.length > dec) throw new Error(`This token has ${dec} decimal places.`);
  if (f.length > 18) throw new Error('At most 18 decimal places.');
  return BigInt(i) * 10n ** 18n + BigInt((f + '0'.repeat(18)).slice(0, 18));
}
/** The inscription text of a token operation (same rules as chaind's index: tag, ticker bytes) */
export function tokenText(chain, op, f) {
  const p = chain === 'btctest' ? 'brc-20' : 'ltc-20';
  const tick = String(f.tick || '').trim();
  const n = new TextEncoder().encode(tick).length;
  if (chain === 'btctest' ? n !== 4 : (n < 4 || n > 5)) throw new Error(chain === 'btctest' ? 'BRC-20 tickers here have 4 bytes (5-byte self-mint and 6-byte tickers are not offered yet).' : 'LTC-20 tickers have 4 or 5 bytes.');
  if (tick.includes('\0') || tick.includes('"') || tick.includes('\\')) throw new Error('This ticker cannot be used.');
  const num = (k, v, dec) => { units18(v, dec); return String(v).trim(); };
  const o = { p, op, tick };
  if (op === 'deploy') {
    const dec = f.dec === '' || f.dec == null ? null : Number(f.dec);
    if (dec != null && !(Number.isInteger(dec) && dec >= 0 && dec <= 18)) throw new Error('Decimals: a whole number from 0 to 18.');
    o.max = num('max', f.max, dec ?? 18);
    if (units18(o.max, dec ?? 18) === 0n) throw new Error('The maximum supply must be above 0.');
    if (f.lim) { o.lim = num('lim', f.lim, dec ?? 18); if (units18(o.lim, dec ?? 18) === 0n) throw new Error('The limit per mint must be above 0.'); }
    if (dec != null) o.dec = String(dec);
  } else if (op === 'mint' || op === 'transfer') {
    o.amt = num('amt', f.amt, f.dec ?? 18);
    if (units18(o.amt, f.dec ?? 18) === 0n) throw new Error('The amount must be above 0.');
  } else throw new Error('unknown operation');
  return JSON.stringify(o);
}

const TEXT = 'text/plain;charset=utf-8';
/** Shared end of every text action: fee field, then the normal inscribe (offer, own check, confirm card) */
function textForm(box, help, fields, label) {
  box.innerHTML = `<div class="obox"><p class="ohelp">${help}</p>${fields}
    <p class="muted small" id="dpreview"></p>
    ${feeHtml('dfee')}
    <div class="row"><button type="button" id="dgo">${e(label)}</button></div><div class="oresult" id="dres"></div></div>`;
  return feeField(box, 'dfee');
}

function drawTokenAct(box, addr) {
  const chain = X.chain(), name = chain === 'btctest' ? 'BRC-20' : 'LTC-20';
  if (!act.tokOp) act.tokOp = 'mint';
  const min = textForm(box, `${name} tokens are text inscriptions. <b>Deploy</b> creates a ticker, <b>mint</b> takes from it, <b>transfer</b> inscribes an amount you then hand over with “Send” (the transfer counts when that inscription moves).`,
    `<label for="dtop">Operation</label><select id="dtop">${['deploy', 'mint', 'transfer'].map((o) => `<option${o === act.tokOp ? ' selected' : ''}>${o}</option>`).join('')}</select>
    <label for="dttick">Ticker</label><input id="dttick" autocapitalize="none" spellcheck="false">
    <div id="dtamt"><label for="dtamtin">Amount</label><input id="dtamtin" inputmode="decimal"></div>
    <div id="dtdep"><label for="dtmax">Maximum supply</label><input id="dtmax" inputmode="decimal">
    <label for="dtlim">Limit per mint (optional)</label><input id="dtlim" inputmode="decimal">
    <label for="dtdec">Decimals (optional, 18 if empty)</label><input id="dtdec" inputmode="numeric"></div>`, 'Check and inscribe …');
  const sync = () => {
    act.tokOp = box.querySelector('#dtop').value;
    box.querySelector('#dtamt').classList.toggle('hidden', act.tokOp === 'deploy');
    box.querySelector('#dtdep').classList.toggle('hidden', act.tokOp !== 'deploy');
  };
  box.querySelector('#dtop').onchange = sync; sync();
  box.querySelector('#dgo').onclick = async () => {
    try {
      const op = act.tokOp, tick = box.querySelector('#dttick').value.trim();
      const rate = rateOf(box, 'dfee', min());
      X.msg(box, 'Asking the index …', 'wait');
      const c = await api('check', { kind: 'ticker', key: tick });
      let text;
      if (op === 'deploy') {
        if (c.exists) throw new Error(`The ticker ${tick} exists already.`);
        text = tokenText(chain, op, { tick, max: box.querySelector('#dtmax').value, lim: box.querySelector('#dtlim').value, dec: box.querySelector('#dtdec').value.trim() });
      } else {
        if (!c.exists) throw new Error(`There is no ticker ${tick}.`);
        const t = c.ticker, dec = Number(t.ticker_decimals ?? 18);
        if (t.is_self_mint === true || t.is_self_mint === 'true') throw new Error('Self-mint tokens need a parent inscription – not offered here.');
        text = tokenText(chain, op, { tick: t.original_tick || tick, amt: box.querySelector('#dtamtin').value, dec });
        const want = units18(JSON.parse(text).amt, dec);
        if (op === 'mint') {
          if (BigInt(t.remaining_supply ?? '0') <= 0n) throw new Error('Everything of this ticker is minted.');
          if (t.limit_per_mint != null && want > BigInt(t.limit_per_mint)) throw new Error(`At most ${amt(t.limit_per_mint, dec)} per mint.`);
          if (want > BigInt(t.remaining_supply)) throw new Error(`Only ${amt(t.remaining_supply, dec)} left to mint.`);
        } else {
          const mine = (st.data?.tokens || []).find((x) => x.tick?.toLowerCase() === tick.toLowerCase());
          if (!mine || want > BigInt(mine.available_balance || '0')) throw new Error(`You have ${mine ? amt(mine.available_balance, dec) : '0'} ${tick} available.`);
        }
      }
      X.msg(box, '', 'muted');
      box.querySelector('#dpreview').textContent = `Inscription text: ${text}`;
      await inscribe(box, box.querySelector('#dres'), addr, TEXT, new TextEncoder().encode(text), rate, st.data?.unit || '');
    } catch (err) { X.msg(box, err.message); }
  };
}

function drawNameAct(box, addr) {
  const chain = X.chain(), btc = chain === 'btctest';
  const suffix = st.data?.map_suffix || (btc ? '.bitmap' : '.litemap');
  if (!act.nameKind) act.nameKind = 'name';
  const min = textForm(box, btc ? 'A name (SNS, e.g. <b>alice.sats</b>) or a block (<b>N.bitmap</b>): the first inscription of it wins. Free names and blocks are checked before you sign.'
    : 'A <b>.ltc</b> name or a block (<b>N.litemap</b>): the first inscription of it wins. Free names and blocks are checked before you sign.',
  `<label class="ocheck"><input type="radio" name="dnk" value="name"${act.nameKind === 'name' ? ' checked' : ''}> Name</label>
    <label class="ocheck"><input type="radio" name="dnk" value="map"${act.nameKind === 'map' ? ' checked' : ''}> Block (${e(suffix)})</label>
    <label for="dnkey" id="dnlabel"></label><input id="dnkey" autocapitalize="none" spellcheck="false">`, 'Check and inscribe …');
  const sync = () => {
    act.nameKind = box.querySelector('input[name="dnk"]:checked').value;
    box.querySelector('#dnlabel').textContent = act.nameKind === 'map' ? 'Block height' : (btc ? 'Name (e.g. alice.sats)' : 'Name (e.g. alice.ltc)');
  };
  box.querySelectorAll('input[name="dnk"]').forEach((r) => { r.onchange = sync; }); sync();
  box.querySelector('#dgo').onclick = async () => {
    try {
      let key = box.querySelector('#dnkey').value.trim().toLowerCase();
      if (!key) throw new Error('Please fill in.');
      const rate = rateOf(box, 'dfee', min());
      let text;
      if (act.nameKind === 'map') {
        if (!/^(0|[1-9]\d{0,9})$/.test(key)) throw new Error('A block height (digits only).');
        text = `${key}${suffix}`;
      } else {
        if (!btc && !key.includes('.')) key = `${key}.ltc`;
        if (/\s/.test(key)) throw new Error('A name has no spaces.');
        text = key;
      }
      X.msg(box, 'Asking the index …', 'wait');
      const c = await api('check', { kind: act.nameKind, key: act.nameKind === 'map' ? key : text });
      if (!c.free) throw new Error(`${text} is taken already.`);
      X.msg(box, '', 'muted');
      box.querySelector('#dpreview').textContent = `Inscription text: ${text} – free right now; the first one in a block wins.`;
      await inscribe(box, box.querySelector('#dres'), addr, TEXT, new TextEncoder().encode(text), rate, st.data?.unit || '');
    } catch (err) { X.msg(box, err.message); }
  };
}

// ------------------------------------------------------------------ Runes: mint and send (one transaction each)
/** "12.5" with `div` places -> BigInt in the rune's smallest unit, or throws */
export function runeUnits(s, div) {
  const t = String(s).trim();
  if (!/^\d+(\.\d+)?$/.test(t)) throw new Error('Amounts are digits with an optional decimal point.');
  const [i, f = ''] = t.split('.');
  if (f.length > div) throw new Error(`This rune has ${div} decimal places.`);
  return BigInt(i + f.padEnd(div, '0'));
}
const idOf = (s) => { const [b, t] = String(s).split(':'); if (!/^\d+$/.test(b || '') || !/^\d+$/.test(t || '')) throw new Error('rune id'); return { block: BigInt(b), tx: BigInt(t) }; };

/** Mint: checks the box's offer (own inputs, output 0 = own POSTAGE, runestone = mint of this id) and signs */
export function checkMint(o, k, id) {
  const tx = o.tx, outs = tx.outputs;
  if (!tx.inputs.every((i) => i.script === k.segScript)) throw new Error('The box offered coins that are not on your SegWit address – nothing signed.');
  const want = T.hex(T.runestone({ mint: idOf(id) }));
  if (outs[outs.length - 1]?.script !== want || outs[outs.length - 1].value !== 0) throw new Error('The runestone of the box is not a mint of this rune – nothing signed.');
  if (outs[0]?.script !== k.segScript || !outs.slice(0, -1).every((x) => x.script === k.segScript)) throw new Error('The minted runes or the change do not stay with you – nothing signed.');
  return W.signMeasured(tx, k.seg, 'native');
}

/** Send: output 0 = the typed address, runestone = edict(id, amount -> 0) (+ pointer 1 to an own output), rest own */
export function checkRuneSend(o, k, c, id, units, to) {
  const tx = o.tx, outs = tx.outputs;
  if (!tx.inputs.every((i) => i.script === k.segScript)) throw new Error('The box offered coins that are not on your SegWit address – nothing signed.');
  if (outs[0]?.script !== T.scriptOf(c, to)) throw new Error('Output 0 does not go to the address you typed – nothing signed.');
  const { block, tx: n } = idOf(id);
  const want = T.hex(T.runestone({ edicts: [{ block, tx: n, amount: units, output: 0 }], ...(o.rest ? { pointer: 1 } : {}) }));
  if (outs[outs.length - 1]?.script !== want || outs[outs.length - 1].value !== 0) throw new Error('The runestone of the box does not send exactly this amount – nothing signed.');
  if (o.rest && outs[1]?.script !== k.segScript) throw new Error('The rest of your runes would not come back to you – nothing signed.');
  if (!outs.slice(1, -1).every((x) => x.script === k.segScript)) throw new Error('The change does not come back to you – nothing signed.');
  return W.signMeasured(tx, k.seg, 'native');
}

function drawRuneAct(box, addr) {
  if (!act.runeOp) act.runeOp = 'mint';
  const mine = st.data?.runes || [];
  const min = textForm(box, 'Runes are fungible tokens in a transaction’s runestone. <b>Mint</b> takes one portion of an open rune; <b>send</b> moves an amount of yours to an address (the rest stays with you). Each rune output holds a small amount of coins of its own.',
    `<label class="ocheck"><input type="radio" name="drop" value="mint"${act.runeOp === 'mint' ? ' checked' : ''}> Mint</label>
    <label class="ocheck"><input type="radio" name="drop" value="send"${act.runeOp === 'send' ? ' checked' : ''}> Send</label>
    <label class="ocheck"><input type="radio" name="drop" value="etch"${act.runeOp === 'etch' ? ' checked' : ''}> Etch (create a rune)</label>
    <label for="drname">Rune (name or id)</label><input id="drname" autocapitalize="characters" spellcheck="false" list="drlist"><datalist id="drlist">${mine.map((r) => `<option value="${e(r[0])}">`).join('')}</datalist>
    <div id="drsend"><label for="dramt">Amount</label><input id="dramt" inputmode="decimal"><label for="drto">To (address)</label><input id="drto" autocapitalize="none" spellcheck="false"></div>
    <div id="dretch"><p class="muted small">Name: letters A–Z, • or . between words. Etching takes two steps: a commit now, the reveal after 6 blocks (this form finds the commit again by the name – nothing is stored).</p>
    <label for="drdiv">Decimals (0–38)</label><input id="drdiv" inputmode="numeric" value="0"><label for="drsym">Symbol (one character, optional)</label><input id="drsym" maxlength="2">
    <label for="drpre">Premine (to you)</label><input id="drpre" inputmode="decimal"><label for="drper">Open minting: amount per mint</label><input id="drper" inputmode="decimal"><label for="drcap">Open minting: number of mints (cap)</label><input id="drcap" inputmode="numeric"></div>`,
  'Check …');
  const sync = () => {
    act.runeOp = box.querySelector('input[name="drop"]:checked').value;
    box.querySelector('#drsend').classList.toggle('hidden', act.runeOp !== 'send');
    box.querySelector('#dretch').classList.toggle('hidden', act.runeOp !== 'etch');
    box.querySelector('#dgo').textContent = act.runeOp === 'etch' ? 'Check / continue …' : 'Check …';
  };
  box.querySelectorAll('input[name="drop"]').forEach((r) => { r.onchange = sync; }); sync();
  box.querySelector('#dgo').onclick = () => (act.runeOp === 'etch' ? etchGo(box, addr, min) : runeGo(box, addr, min));
}

async function runeGo(box, addr, min) {
  const res = box.querySelector('#dres'), btn = box.querySelector('#dgo');
  try {
    const name = box.querySelector('#drname').value.trim();
    if (!name) throw new Error('Please give the rune.');
    const rate = rateOf(box, 'dfee', min());
    const op = act.runeOp;
    let to = '', amountText = '';
    if (op === 'send') {
      to = box.querySelector('#drto').value.trim();
      amountText = box.querySelector('#dramt').value.trim();
      if (!to) throw new Error('Please give the recipient\'s address.');
      if (to.startsWith('@')) throw new Error('Runes go to addresses only (no @name).');
      T.scriptOf(X.cp(), to);
    }
    X.setBusy(true); btn.disabled = true; res.innerHTML = '';
    X.msg(box, 'Asking the index …', 'wait');
    const info = await api('check', { kind: 'rune', key: name });
    const ent = info.entry || {}, div = Number(ent.divisibility || 0), sym = ent.symbol && ent.symbol !== '\u0000' ? ent.symbol : '';
    if (op === 'mint' && info.mintable !== true) throw new Error(`${ent.spaced_rune || name} cannot be minted now.`);
    const units = op === 'send' ? runeUnits(amountText, div) : 0n;
    if (op === 'send' && units === 0n) throw new Error('The amount must be above 0.');
    if (!await X.unlock(box, 'To sign, I need your password (it signs the transaction):')) return;
    const k = keys();
    if (k.segAddr !== addr) throw new Error('This address does not match your words – nothing sent.');
    X.msg(box, 'The box builds the transaction …', 'wait');
    const coin = (v) => `${(v / 1e8).toFixed(8)} ${st.data?.unit || ''}`;
    let o, signed, lines, title;
    if (op === 'mint') {
      o = await api('rune_mint', { address: addr, rune: info.id, rate });
      if (o.id !== info.id) throw new Error('The box offered another rune – nothing signed.');
      signed = checkMint(o, k, info.id);
      const per = fmtRune(ent.terms?.amount, div);
      title = 'Mint rune?';
      lines = [['Rune', `${ent.spaced_rune} ${sym} (${info.id})`], ['You get', `${per} ${ent.spaced_rune}`], ['To', `${addr} (Native SegWit)`],
        ['Rune output', `${coin(o.postage)} (stays yours, carries the runes)`], ['Fee', `${coin(o.tx.fee)} (${signed.vsize} vByte)`]];
    } else {
      o = await api('rune_send', { address: addr, rune: info.id, amount: amountText, to, rate });
      if (o.id !== info.id || o.amount !== units.toString()) throw new Error('The box offered another rune or amount – nothing signed.');
      signed = checkRuneSend(o, k, X.cp(), info.id, units, to);
      title = 'Send runes?';
      lines = [['Rune', `${ent.spaced_rune} ${sym} (${info.id})`], ['Amount', `${amountText} ${ent.spaced_rune}`], ['To', to],
        ['Coins along', `${coin(o.postage)} to the recipient${o.rest ? `, ${coin(o.postage)} with your rest` : ''}`], ['Fee', `${coin(o.tx.fee)} (${signed.vsize} vByte)`]];
    }
    X.msg(box, '', 'muted');
    if (!await X.confirmCard(box, title, lines, 'Sign and send')) { X.msg(box, 'Cancelled.', 'muted'); return; }
    const r = await api('send', { offer: o.offer, hex: signed.hex });
    const link = X.txLink(X.chain(), r.txid);
    res.innerHTML = `<p class="msg ok">Sent – waiting for the next block. ${link ? `<a href="${e(link)}" target="_blank" rel="noopener noreferrer" class="mono">${e(String(r.txid).slice(0, 16))}…</a>` : `<span class="mono">${e(r.txid)}</span>`}</p>`;
    X.toast(`${op === 'mint' ? 'Mint' : 'Runes'} sent – waiting for the next block.`);
    st.data = null;
  } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btn.disabled = false; }
}

/** Smallest units -> text with `div` places (display only; a JSON number above 2^53 is shown as the index sent it) */
export function fmtRune(v, div) {
  if (v == null) return '?';
  const s = String(v);
  if (!/^\d+$/.test(s)) return s;
  if (!div) return s;
  const p = s.padStart(div + 1, '0');
  const f = p.slice(-div).replace(/0+$/, '');
  return f ? `${p.slice(0, -div)}.${f}` : p.slice(0, -div);
}

// ------------------------------------------------------------------ Runes: etch (commit, 6 blocks, reveal)
/** The form as the box reads it, plus what the page computes itself (spaced name, commitment, runestone) */
export function etchPlan(f) {
  const text = String(f.rune || '').trim().toUpperCase();
  if (!text) throw new Error('Please give a name.');
  const s = T.spacedRune(text);
  if (!/^[A-Z]+$/.test(s.name)) throw new Error('Rune names are letters A–Z (spacers • or . between them).');
  let spaced = '';
  [...s.name].forEach((c, i) => { spaced += c; if (s.spacers & (1 << i)) spaced += '•'; });
  const div = f.divisibility === '' || f.divisibility == null ? 0 : Number(f.divisibility);
  if (!(Number.isInteger(div) && div >= 0 && div <= 38)) throw new Error('Decimals: 0 to 38');
  const sym = String(f.symbol || '').trim();
  if ([...sym].length > 1) throw new Error('The symbol is one character.');
  const u = (v, d) => (String(v || '').trim() ? runeUnits(v, d) : 0n);
  const premine = u(f.premine, div), amount = u(f.amount, div), cap = u(f.cap, 0);
  if ((amount > 0n) !== (cap > 0n)) throw new Error('Open minting needs both: an amount per mint and a number of mints (cap).');
  if (premine === 0n && amount === 0n) throw new Error('Without premine and without open minting there would be nothing of this rune.');
  const etching = { rune: s.rune, spacers: s.spacers, divisibility: div, symbol: sym || undefined, premine, ...(amount > 0n ? { terms: { amount, cap } } : {}) };
  return { spaced, rune: s.rune, body: new TextEncoder().encode(spaced), commitment: T.runeCommitment(s.rune), stone: T.hex(T.runestone({ etching })) };
}

/** Commit: own inputs, output 0 = our own commit script for this name, rest own. Reveal: that commit -> own POSTAGE + our runestone */
export function checkEtch(o, k, plan) {
  const commit = T.commitFor(k.tap.priv, 'text/plain;charset=utf-8', plan.body, [[13, plan.commitment]]);
  const spk = T.hex(commit.scriptPubKey);
  if (o.commit_script !== spk || o.runestone !== plan.stone || o.rune !== plan.spaced) throw new Error('The box computed another commit or runestone – nothing signed.');
  const tx = o.tx;
  if (o.phase === 'commit') {
    if (!tx.inputs.every((i) => i.script === k.segScript)) throw new Error('The box offered coins that are not on your SegWit address – nothing signed.');
    if (tx.outputs[0]?.script !== spk || tx.outputs.length > 2 || tx.outputs.slice(1).some((x) => x.script !== k.segScript)) throw new Error('The commit pays somewhere else – nothing signed.');
    return W.signMeasured(tx, k.seg, 'native');
  }
  if (tx.inputs.length !== 1 || tx.inputs[0].script !== spk) throw new Error('The reveal does not spend this commit – nothing signed.');
  if (tx.outputs.length !== 2 || tx.outputs[0].script !== k.segScript || tx.outputs[1].script !== plan.stone || tx.outputs[1].value !== 0) throw new Error('The reveal does not pay to you with this runestone – nothing signed.');
  const rtx = { version: tx.version, locktime: tx.locktime, inputs: [{ txid: tx.inputs[0].txid, vout: tx.inputs[0].vout, sequence: tx.inputs[0].sequence }], outputs: tx.outputs.map((x) => ({ value: x.value, script: T.unhex(x.script) })) };
  const msg = T.sighash(rtx, 0, [{ value: tx.inputs[0].amount, script: commit.scriptPubKey }], 0, commit.leaf);
  rtx.inputs[0].witness = [T.signSchnorr(msg, k.tap.priv), commit.script, commit.control];
  const w = T.weight(rtx);
  if (w > T.MAX_STANDARD_TX_WEIGHT) throw new Error('The reveal is too large – nothing signed.');
  return { hex: T.hex(T.serialize(rtx)), vsize: Math.ceil(w / 4), txid: T.txid(rtx) };
}

function etchGo(box, addr, min) {
  const v = (id) => box.querySelector(id).value;
  return etchRun(box, addr, { rune: v('#drname'), divisibility: v('#drdiv').trim(), symbol: v('#drsym'), premine: v('#drpre'), amount: v('#drper'), cap: v('#drcap') }, min);
}

/** Etch with this form (from the Runes tab, or from a note of an unfinished etching in Recover) */
async function etchRun(box, addr, form, min) {
  const res = box.querySelector('#dres'), btn = box.querySelector('#dgo');
  try {
    const plan = etchPlan(form);
    const rate = rateOf(box, 'dfee', min());
    X.setBusy(true); btn.disabled = true; res.innerHTML = '';
    if (!await X.unlock(box, 'To sign, I need your password (it signs the transaction):')) return;
    const k = keys();
    if (k.segAddr !== addr) throw new Error('This address does not match your words – nothing sent.');
    X.msg(box, 'Asking the box …', 'wait');
    const o = await api('etch', { address: addr, x: T.hex(T.xonly(k.tap.priv).x), ...form, rate });
    const coin = (n) => `${(n / 1e8).toFixed(8)} ${o.unit}`;
    if (o.phase === 'wait') {
      X.msg(box, '', 'muted');
      res.innerHTML = `<p class="msg wait">The commit for ${e(o.rune)} is sent (<span class="mono">${e(String(o.commit_txid).slice(0, 16))}…</span>): ${o.confirmations} of 6 blocks – about ${o.blocks_left} more. Then press “Check / continue” again (also after a reload: same name).</p>`;
      return;
    }
    const signed = checkEtch(o, k, plan);
    X.msg(box, '', 'muted');
    const terms = form.amount.trim() ? `${form.amount.trim()} per mint, ${form.cap.trim()} mints` : 'none (fixed supply)';
    const lines = [['Rune', `${o.rune}${form.symbol.trim() ? ` ${form.symbol.trim()}` : ''}`], ['Decimals', String(form.divisibility || 0)], ['Premine to you', form.premine.trim() || '0'], ['Open minting', terms]];
    let title;
    if (o.phase === 'commit') {
      title = 'Etch – step 1 of 2: commit?';
      lines.push(['Commit', `${coin(o.tx.outputs[0].value)} (pays the reveal later; stays recoverable)`], ['Commit fee', `${coin(o.tx.fee)} (${signed.vsize} vByte)`], ['Then', 'wait 6 blocks, then step 2 (reveal) with this form']);
    } else {
      title = 'Etch – step 2 of 2: reveal?';
      lines.push(['Commit', `${o.confirmations} blocks old`], ['Reveal fee', coin(o.tx.fee)], ['Rune output', `${coin(o.postage)} to ${addr} (premine + the name inscription)`]);
    }
    if (!await X.confirmCard(box, title, lines, 'Sign and send')) { X.msg(box, 'Cancelled.', 'muted'); return; }
    const r = await api('send', { offer: o.offer, hex: signed.hex });
    const link = X.txLink(X.chain(), r.txid);
    const txl = link ? `<a href="${e(link)}" target="_blank" rel="noopener noreferrer" class="mono">${e(String(r.txid).slice(0, 16))}…</a>` : `<span class="mono">${e(r.txid)}</span>`;
    res.innerHTML = o.phase === 'commit'
      ? `<p class="msg wait">Commit sent ${txl}. In 6 blocks press “Check / continue” again with the same name for step 2.</p>`
      : `<p class="msg ok">Etching sent ${txl} – ${e(o.rune)} exists after the next block.</p>`;
    X.toast(o.phase === 'commit' ? 'Commit sent – step 2 after 6 blocks.' : 'Etching sent – waiting for the next block.');
    st.data = null;
  } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btn.disabled = false; }
}

// ------------------------------------------------------------------ Recover: one button, the box finds what is on Taproot
/**
 * Checks the box's recovery and signs it by the key path: every input must be exactly our Taproot key tweaked with its
 * leaf (none = the background address) - so a wrong leaf or foreign coins are refused - and the one output our SegWit.
 */
export function checkRecover(o, k) {
  const tx = o.tx, { x } = T.xonly(k.tap.priv);
  if (!tx.inputs.length) throw new Error('Nothing to sign.');
  const roots = tx.inputs.map((i) => {
    const root = i.leaf ? T.unhex(i.leaf) : null;
    if (root && root.length !== 32) throw new Error('A leaf of the box is not 32 bytes – nothing signed.');
    if (`5120${T.hex(T.tweak(x, root).x)}` !== i.script) throw new Error('The box offered coins that are not on your Taproot key – nothing signed.');
    return root;
  });
  if (tx.outputs.length !== 1 || tx.outputs[0].script !== k.segScript) throw new Error('The coins would not come back to your SegWit address – nothing signed.');
  const rtx = { version: tx.version, locktime: tx.locktime, inputs: tx.inputs.map((i) => ({ txid: i.txid, vout: i.vout, sequence: i.sequence })), outputs: tx.outputs.map((y) => ({ value: y.value, script: T.unhex(y.script) })) };
  const prev = tx.inputs.map((i) => ({ value: i.amount, script: T.unhex(i.script) }));
  rtx.inputs.forEach((inp, i) => { inp.witness = [T.signSchnorr(T.sighash(rtx, i, prev, 0, null), T.tweakPriv(k.tap.priv, roots[i]))]; });
  const w = T.weight(rtx);
  return { hex: T.hex(T.serialize(rtx)), vsize: Math.ceil(w / 4), txid: T.txid(rtx) };
}

function drawRecover(box, addr) {
  const min = textForm(box, 'No coins should stay on Taproot (it is only used in the background). “Check Taproot” looks at your background Taproot address and at commits the box started for you (inscriptions, etchings) whose second step never came – and offers what can be done.',
    '', 'Check Taproot');
  const res = box.querySelector('#dres'), btn = box.querySelector('#dgo');
  const coin = (n, unit) => `${(n / 1e8).toFixed(8)} ${e(unit)}`;
  const check = async () => {
    try {
      X.setBusy(true); btn.disabled = true; res.innerHTML = '';
      if (!await X.unlock(box, 'To look at your Taproot key, I need your password:')) return;
      const k = keys();
      if (k.segAddr !== addr) throw new Error('This address does not match your words – nothing sent.');
      X.msg(box, 'Looking …', 'wait');
      const o = await api('taproot', { address: addr, x: T.hex(T.xonly(k.tap.priv).x) });
      X.msg(box, '', 'muted');
      drawFound(o, k);
    } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btn.disabled = false; }
  };
  const drawFound = (o, k) => {
    const rows = [];
    const ready = [];
    if (o.key.outputs) {
      ready.push('key');
      rows.push(`<div class="dfound"><p><b>Background Taproot address</b>: ${coin(o.key.total, o.unit)} in ${o.key.outputs} output${o.key.outputs === 1 ? '' : 's'}${o.key.carried ? ` (${o.key.carried} with inscriptions or runes – they come along)` : ''}.</p>
        <div class="row"><button type="button" class="alt" data-back="key">Bring back to SegWit</button></div></div>`);
    }
    for (const c of o.commits) {
      const what = c.kind === 'etch' ? `Unfinished etching <b>${e(c.form?.rune || '?')}</b>` : `Unfinished inscription: ${e(c.content_type || '?')}, ${Number(c.size || 0).toLocaleString('en-GB')} bytes`;
      const short = e(String(c.id).slice(0, 12));
      if (c.state !== 'ready') { rows.push(`<div class="dfound"><p>${what} – commit <span class="mono">${short}…</span> waits for its block. Check again after the next block.</p></div>`); continue; }
      ready.push(c.id);
      let note = '', finish = '';
      if (c.kind === 'etch') {
        if (c.name_taken) note = ' The name was etched by someone else meanwhile – only bringing back is left.';
        else if (c.blocks_left > 0) note = ` ${c.confirmations} of 6 blocks – finishing is possible in ${c.blocks_left} more block${c.blocks_left === 1 ? '' : 's'}.`;
        else finish = `<button type="button" data-etch="${e(c.id)}">Finish etching …</button>`;
      } else {
        finish = `<button type="button" data-ins="${e(c.id)}">Finish inscription … (choose the file)</button>`;
      }
      rows.push(`<div class="dfound"><p>${what} – ${coin(c.value, o.unit)} in commit <span class="mono">${short}…</span>.${note}</p>
        <div class="row">${finish}<button type="button" class="alt" data-back="${e(c.id)}">Bring back to SegWit</button></div></div>`);
    }
    if (!rows.length) { res.innerHTML = '<p class="msg ok">Nothing on Taproot – all on SegWit.</p>'; return; }
    if (ready.length > 1) rows.push(`<div class="row"><button type="button" class="alt" data-all="1">Bring all back to SegWit</button></div>`);
    res.innerHTML = rows.join('') + '<input type="file" id="dinsfile" class="hidden">';
    res.querySelectorAll('[data-back]').forEach((b) => { b.onclick = () => bringBack([b.dataset.back], o); });
    res.querySelector('[data-all]')?.addEventListener('click', () => bringBack(ready, o));
    res.querySelectorAll('[data-etch]').forEach((b) => { b.onclick = () => { const c = o.commits.find((x) => x.id === b.dataset.etch); etchRun(box, addr, c.form, min); }; });
    res.querySelectorAll('[data-ins]').forEach((b) => {
      b.onclick = () => {
        const c = o.commits.find((x) => x.id === b.dataset.ins), fi = res.querySelector('#dinsfile');
        fi.value = '';
        fi.onchange = async () => {
          const file = fi.files?.[0]; if (!file) return;
          try {
            const body = new Uint8Array(await file.arrayBuffer());
            if (T.hex(T.commitFor(k.tap.priv, c.content_type, body).scriptPubKey) !== c.script) throw new Error(`That file is not the content of this commit (it was ${c.content_type}, ${c.size} bytes).`);
            await inscribe(box, res, addr, c.content_type, body, rateOf(box, 'dfee', min()), o.unit);
          } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); }
        };
        fi.click();
      };
    });
  };
  const bringBack = async (items, found) => {
    try {
      const rate = rateOf(box, 'dfee', min());
      X.setBusy(true); btn.disabled = true;
      if (!await X.unlock(box, 'To sign, I need your password (it signs the transaction):')) return;
      const k = keys();
      X.msg(box, 'Asking the box …', 'wait');
      const o = await api('recover', { address: addr, x: T.hex(T.xonly(k.tap.priv).x), items, rate });
      const s = checkRecover(o, k);
      X.msg(box, '', 'muted');
      const lines = [['From', `${o.tx.inputs.length} Taproot output${o.tx.inputs.length === 1 ? '' : 's'}`], ['Back to', `${addr} (Native SegWit)`],
        ['Amount', coin(o.tx.outputs[0].value, found.unit)], ['Fee', `${coin(o.tx.fee, found.unit)} (${s.vsize} vByte)`],
        ...(o.carried ? [['Carried along', `${o.carried} output${o.carried === 1 ? '' : 's'} with inscriptions or runes – they come to your SegWit address too`]] : [])];
      if (!await X.confirmCard(box, 'Bring back to SegWit?', lines, 'Sign and send')) { X.msg(box, 'Cancelled.', 'muted'); return; }
      const r = await api('send', { offer: o.offer, hex: s.hex });
      const link = X.txLink(X.chain(), r.txid);
      res.innerHTML = `<p class="msg ok">Sent back to SegWit – waiting for the next block. ${link ? `<a href="${e(link)}" target="_blank" rel="noopener noreferrer" class="mono">${e(String(r.txid).slice(0, 16))}…</a>` : `<span class="mono">${e(r.txid)}</span>`}</p>`;
      X.toast('Coins sent back to SegWit – waiting for the next block.');
      st.data = null;
    } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btn.disabled = false; }
  };
  btn.onclick = check;
  if (act.recAuto) { act.recAuto = false; check(); }
}
