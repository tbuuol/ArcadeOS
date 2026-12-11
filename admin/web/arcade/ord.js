// Ordinals (Plan /state/log/ord-tool-plan-2026-12-11.md, Nutzer 2026-12-11 "Ja, so bauen"): dritter Reiter
// "Ordinals" in der Muenzliste von tLTC und tBTC.
//   Adresse: nur die Native-SegWit-Adresse des Kontos (Ord ist auf SegWit beschraenkt; Taproot nur im Hintergrund fuer
//     Commit/Reveal, nie waehlbar). Bei einem anderen Typ ein Hinweis mit Knopf "Switch to Native SegWit".
//   Mitte: Inscriptions (mit Vorschau) | Tokens (LTC-20 / BRC-20) | Runes | Names.
//   Rechts: "Ord actions".
// Vorschau: Text als Text, Bilder nur als <img> aus einer data:-URL (dort laufen keine Skripte), alles andere als Download.

import * as W from './wallet.js?v=11';
import * as T from './ordtx.js?v=1';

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
  st.loading = api('view', { address: a.address }).then((d) => { st.data = d; return d; }).finally(() => { st.loading = null; });
  return st.loading;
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
    ${i.name ? `<dt>Name</dt><dd>${e(typeof i.name === 'string' ? i.name : i.name.name || '')}</dd>` : ''}</dl>`;
  body.querySelector('.dback').onclick = () => { st.detail = null; drawInsc(body, d); };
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
const ACTS = [['insc', 'Inscribe'], ['soon', 'More']];
const act = { k: 'insc', pending: null };   // pending: {offer, signed commit/reveal, content} bis der Reveal durch ist

export function actionsPane(el) {
  if (!el || el.classList.contains('hidden')) return;
  const a = segwitAddr();
  if (!a || X.curType() !== 'native') { el.innerHTML = '<p class="muted">Ord actions use the Native SegWit address (switch on the left).</p>'; return; }
  el.innerHTML = `<div class="tabs" id="dact">${ACTS.map(([k, t]) => `<button type="button" data-a="${k}" class="${k === act.k ? 'on' : ''}">${t}</button>`).join('')}</div><div id="dactbody"></div>`;
  el.querySelectorAll('#dact button').forEach((b) => { b.onclick = () => { act.k = b.dataset.a; actionsPane(el); }; });
  const body = el.querySelector('#dactbody');
  if (act.k === 'insc') drawInscribe(body, a.address);
  else body.innerHTML = '<p class="muted">Send inscription, tokens, names and runes follow step by step.</p>';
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
  if (!c.inputs.every((i) => i.script === k.segScript)) throw new Error('The box offered coins that are not on your SegWit address – nothing signed.');
  if (c.outputs[0]?.script !== spk) throw new Error('The commit address of the box does not match your key and content – nothing signed.');
  if (c.outputs.slice(1).some((x) => x.script !== k.segScript) || c.outputs.length > 2) throw new Error('The commit pays somewhere else – nothing signed.');
  const asTx = (t) => ({ version: t.version, locktime: t.locktime, inputs: t.inputs.map((i) => ({ txid: i.txid, vout: i.vout, sequence: i.sequence })), outputs: t.outputs.map((x) => ({ value: x.value, script: T.unhex(x.script) })) });
  const ctx = asTx(c);
  if (T.txid(ctx) !== o.commit_txid || r.inputs.length !== 1 || r.inputs[0].txid !== o.commit_txid || r.inputs[0].vout !== 0) throw new Error('The reveal does not spend this commit – nothing signed.');
  if (r.inputs[0].amount !== c.outputs[0].value || r.inputs[0].script !== spk) throw new Error('The reveal input does not match the commit – nothing signed.');
  if (r.outputs.length !== 1 || r.outputs[0].script !== k.segScript) throw new Error('The reveal does not go to your SegWit address – nothing signed.');
  const commitSigned = W.signMeasured(c, k.seg, 'native');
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
