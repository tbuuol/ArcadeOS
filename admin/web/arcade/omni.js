// Token (OmniLite, nur Litecoin-Testnet): zweiter Reiter "Tokens" in der Muenzliste von tLTC (Plan
// /state/log/omni-ui-plan-2026-12-06.md v3: "alle OmniLite-Funktionen auf der Website").
//   Adresse: wie OmniLite standardmaessig Nested SegWit (p2sh-segwit), Legacy waehlbar; Native SegWit kennt Omni nicht.
//   Tokens: Liste (Name, ID, Guthaben, reserviert, eigene unbestaetigte Ausgaenge abgezogen wie OmniLite), Details.
//   History: omni_listtransactions der Adresse (unbestaetigte zuerst, gueltig/ungueltig mit Grund).
//   Send & manage: jede Sende-Funktion von OmniLite mit allen Parametern; die Box prueft wie OmniLite, baut die
//     Transaktion und laesst sie im Trockenlauf pruefen, der Browser signiert (Schluessel bleiben hier), /api/chainsend.
//   Tools: nachschlagen, dekodieren, Nutzlast, Konsens-Hash, Aktivierungen.
import * as W from './wallet.js?v=8';

let X = null;   // Helfer aus app.js (api, esc, msg, toast, confirmCard, unlock, acct, cp, cw, setBusy, txLink)
export function setup(helpers) { X = helpers; }

const NET = 'ltctest';
const st = {
  type: (() => { try { return JSON.parse(localStorage.getItem('arcade-omni-type') || 'null') || 'nested'; } catch { return 'nested'; } })(),
  sub: 'list',      // list | hist | act | tools
  fn: 'send',
  prefill: {},
  detail: null,     // Property-ID in den Details
  tool: 'tx',
};
const saveType = (t) => { st.type = t; try { localStorage.setItem('arcade-omni-type', JSON.stringify(t)); } catch { /* egal */ } };
const e = (v) => X.esc(v);
const q = (method, params = []) => X.api('/api/omni/q', { method, params });

// ------------------------------------------------------------------ Sende-Funktionen mit den Parametern von OmniLite (rpctx.cpp)
// Feldarten: to (Adresse), prop (Property-ID), amt (Menge als Text), int, text, hex, eco, ptype, mtype, bool, action, fee (eigene
// Adresse fuer die Gebuehr), date (Unix-Zeit)
const F = (k, label, kind, extra = {}) => ({ k, label, kind, ...extra });
const REDEEM = F('redeemaddress', 'Redeem address (optional)', 'to', { opt: true, help: 'Only used by Class B (multisig) encoding, which is never built here – OmniLite ignores it for Class C.' });
const REF = F('referenceamount', 'Reference amount in tLTC (optional)', 'amt', { opt: true, help: 'tLTC sent to the receiver with the tokens; default is the minimum (0.0000546 legacy / 0.000054 P2SH). At most 0.01.' });
const ISSUE = [F('ecosystem', 'Ecosystem', 'eco'), F('previousid', 'Previous property ID', 'int', { def: '0', help: 'Use 0 – appends/replaces are not supported by OmniLite.' }),
  F('category', 'Category', 'text', { opt: true, empty: true }), F('subcategory', 'Subcategory', 'text', { opt: true, empty: true }), F('name', 'Name', 'text'),
  F('url', 'URL', 'text', { opt: true, empty: true }), F('data', 'Description (data)', 'text', { opt: true, empty: true })];
const DEX = [F('propertyidforsale', 'Property for sale', 'prop'), F('amountforsale', 'Amount for sale', 'amt'), F('amountdesired', 'tLTC desired (for the whole amount)', 'amt'),
  F('paymentwindow', 'Payment window (blocks, 1–255)', 'int', { def: '20' }), F('minacceptfee', 'Minimum accept fee (tLTC)', 'amt', { def: '0.0001' })];
const FUNCS = [
  ['Send', [
    { fn: 'send', t: 'Send tokens', f: [F('toaddress', 'To (legacy or P2SH address)', 'to'), F('propertyid', 'Property', 'prop'), F('amount', 'Amount', 'amt'), REDEEM, REF] },
    { fn: 'funded_send', t: 'Send tokens, fee from another address', note: 'All tLTC of the sending address are spent; the fee address pays the rest and gets the change (as OmniLite does).', f: [F('toaddress', 'To', 'to'), F('propertyid', 'Property', 'prop'), F('amount', 'Amount', 'amt'), F('feeaddress', 'Fee address (yours)', 'fee')] },
    { fn: 'sendall', t: 'Send all tokens of an ecosystem', f: [F('toaddress', 'To', 'to'), F('ecosystem', 'Ecosystem', 'eco'), REDEEM, REF] },
    { fn: 'funded_sendall', t: 'Send all, fee from another address', note: 'All tLTC of the sending address are spent; the fee address pays the rest and gets the change.', f: [F('toaddress', 'To', 'to'), F('ecosystem', 'Ecosystem', 'eco'), F('feeaddress', 'Fee address (yours)', 'fee')] },
    { fn: 'sto', t: 'Send to owners (STO)', f: [F('propertyid', 'Property to distribute', 'prop'), F('amount', 'Amount', 'amt'), REDEEM, F('distributionproperty', 'Distribute to holders of (optional, default: same property)', 'prop', { opt: true })] },
  ]],
  ['Non-fungible tokens', [
    { fn: 'sendnonfungible', t: 'Send NFTs (range)', f: [F('toaddress', 'To', 'to'), F('propertyid', 'Property', 'prop'), F('tokenstart', 'First token', 'int'), F('tokenend', 'Last token', 'int'), REDEEM, REF] },
    { fn: 'setnonfungibledata', t: 'Set NFT data', note: 'OmniLite sends holder data from the owner of the first token and issuer data from the issuer – that must be the selected address.', f: [F('propertyid', 'Property', 'prop'), F('tokenstart', 'First token', 'int'), F('tokenend', 'Last token', 'int'), F('issuer', 'Issuer data (otherwise holder data)', 'bool'), F('data', 'Data', 'text', { empty: true })] },
  ]],
  ['Create property', [
    { fn: 'issuancefixed', t: 'Fixed supply', f: [...ISSUE.slice(0, 1), F('type', 'Type', 'ptype'), ...ISSUE.slice(1), F('amount', 'Number of tokens', 'amt')] },
    { fn: 'issuancemanaged', t: 'Managed supply (mint/burn later)', f: [...ISSUE.slice(0, 1), F('type', 'Type', 'mtype'), ...ISSUE.slice(1)] },
    { fn: 'issuancecrowdsale', t: 'Crowdsale', note: 'To take part in a crowdsale, send the desired property to the issuer (Send tokens).', f: [...ISSUE.slice(0, 1), F('type', 'Type', 'ptype'), ...ISSUE.slice(1),
      F('propertyiddesired', 'Desired property (same ecosystem)', 'prop'), F('tokensperunit', 'Tokens per unit invested', 'amt'), F('deadline', 'Deadline', 'date', { help: 'OmniLite compares the deadline with the block time, not the clock. Litecoin testnet block times often run hours ahead of real time, so pick a deadline well after the time of the latest block.' }),
      F('earlybonus', 'Early bird bonus (% per week, 0–255)', 'int', { def: '0' }), F('issuerpercentage', 'Percentage for the issuer (0–255)', 'int', { def: '0' })] },
    { fn: 'closecrowdsale', t: 'Close crowdsale', f: [F('propertyid', 'Crowdsale property', 'prop')] },
  ]],
  ['Manage property (issuer)', [
    { fn: 'grant', t: 'Grant (mint)', f: [F('toaddress', 'To (optional, default: yourself)', 'to', { opt: true }), F('propertyid', 'Property', 'prop'), F('amount', 'Amount', 'amt'), F('grantdata', 'Grant data (NFT only, optional)', 'text', { opt: true })] },
    { fn: 'revoke', t: 'Revoke (burn)', f: [F('propertyid', 'Property', 'prop'), F('amount', 'Amount', 'amt'), F('memo', 'Memo (optional)', 'text', { opt: true })] },
    { fn: 'changeissuer', t: 'Transfer ownership (change issuer)', f: [F('toaddress', 'New issuer', 'to'), F('propertyid', 'Property', 'prop')] },
    { fn: 'enablefreezing', t: 'Enable freezing', f: [F('propertyid', 'Property', 'prop')] },
    { fn: 'disablefreezing', t: 'Disable freezing', f: [F('propertyid', 'Property', 'prop')] },
    { fn: 'freeze', t: 'Freeze tokens of an address', f: [F('toaddress', 'Address to freeze', 'to'), F('propertyid', 'Property', 'prop'), F('amount', 'Amount', 'amt')] },
    { fn: 'unfreeze', t: 'Unfreeze tokens of an address', f: [F('toaddress', 'Address to unfreeze', 'to'), F('propertyid', 'Property', 'prop'), F('amount', 'Amount', 'amt')] },
  ]],
  ['Distributed exchange (DEx)', [
    { fn: 'newdexorder', t: 'New sell offer', f: DEX },
    { fn: 'updatedexorder', t: 'Update sell offer', f: DEX },
    { fn: 'canceldexorder', t: 'Cancel sell offer', f: [F('propertyidforsale', 'Property for sale', 'prop')] },
    { fn: 'dexsell', t: 'Sell offer with action (omni_senddexsell)', f: [...DEX, F('action', 'Action', 'action')] },
    { fn: 'dexaccept', t: 'Accept an offer', f: [F('toaddress', 'Seller', 'to'), F('propertyid', 'Property', 'prop'), F('amount', 'Amount to buy', 'amt'), F('override', 'Override the minimum-fee and payment-window checks (careful!)', 'bool')] },
    { fn: 'dexpay', t: 'Pay for an accepted offer (tLTC)', note: 'A plain tLTC payment to the seller within the payment window. On Litecoin testnet OmniLite never sees DEx payments (its Exodus address is P2SH) – the dry run refuses it, nothing is sent.', f: [F('toaddress', 'Seller', 'to'), F('propertyid', 'Property', 'prop'), F('amount', 'tLTC to pay', 'amt')] },
  ]],
  ['Other', [
    { fn: 'anydata', t: 'Any data', f: [F('data', 'Data (hex)', 'hex'), F('toaddress', 'Receiver (optional)', 'to', { opt: true })] },
  ]],
];
const FN = Object.fromEntries(FUNCS.flatMap(([, list]) => list.map((x) => [x.fn, x])));

// ------------------------------------------------------------------ Adresse des Token-Bereichs
function addrs() { return (X.cw()?.addresses || []); }
function tokenAddr() { return addrs().find((a) => a.type === st.type) || null; }

/** Der Reiter "Tokens" in das Element `el` zeichnen */
export function tokensPane(el) {
  if (!el) return;
  const a = tokenAddr();
  el.innerHTML = `<div class="chips" id="otype">${['nested', 'legacy'].map((t) => `<button type="button" data-t="${t}" class="${t === st.type ? 'on' : ''}">${e(W.TYPE_NAMES[t])}</button>`).join('')}</div>
    <p class="muted small" id="onote">${X.curType() === 'native' ? 'Omni only knows legacy and P2SH addresses – Native SegWit cannot hold tokens. Tokens use the address chosen here (Nested SegWit like OmniLite, or Legacy).' : 'Tokens use the address chosen here: Nested SegWit (OmniLite’s default) or Legacy.'}${a ? ` <span class="mono brk">${e(a.address)}</span>` : ''}</p>
    <div class="tabs" id="osub">${[['list', 'Tokens'], ['hist', 'History'], ['act', 'Send & manage'], ['tools', 'Tools']].map(([k, t]) => `<button type="button" data-s="${k}" class="${k === st.sub ? 'on' : ''}">${t}</button>`).join('')}</div>
    <div id="obody"><p class="muted">Loading …</p></div>`;
  el.querySelectorAll('#otype button').forEach((b) => { b.onclick = () => { saveType(b.dataset.t); st.detail = null; tokensPane(el); }; });
  el.querySelectorAll('#osub button').forEach((b) => { b.onclick = () => { st.sub = b.dataset.s; st.detail = null; tokensPane(el); }; });
  const body = el.querySelector('#obody');
  el.dataset.addr = a ? a.address : '';
  if (!a) { body.innerHTML = `<p class="muted">${X.cw()?.needs_unlock ? 'Unlock first (in the account on the left).' : 'Loading …'}</p>`; return; }
  ({ list: drawList, hist: drawHistory, act: drawActions, tools: drawTools })[st.sub](body, a.address);
}

/** Nach einem Block / neuem Guthaben: nur die Liste neu (Formulare bleiben) */
export function tokensRefresh(el) {
  if (!el) return;
  const a = tokenAddr();
  if (!a) return;
  if (el.dataset.addr !== a.address || !el.querySelector('#obody')) { tokensPane(el); return; }
  if (st.sub === 'list' && !st.detail) drawList(el.querySelector('#obody'), tokenAddr()?.address);
  if (st.sub === 'hist') drawHistory(el.querySelector('#obody'), tokenAddr()?.address);
}

// ------------------------------------------------------------------ Liste und Details
async function drawList(body, addr) {
  if (!addr) return;
  if (st.detail) return drawDetail(body, addr, st.detail);
  let r;
  try { r = await X.api('/api/omni/wallet', { addresses: [addr] }); } catch (err) { body.innerHTML = `<p class="msg wait">${e(err.message)}</p>`; return; }
  if (!body.isConnected) return;
  const me = r.addresses[0] || {};
  const toks = me.tokens || [];
  const pend = (me.pending || []).length;
  if (!toks.length) {
    body.innerHTML = `<div class="empty"><p>No tokens on this address yet.</p><p class="muted">Receive tokens at the address above, or create your own property under “Send & manage”.${pend ? ` ${pend} unconfirmed Omni transaction(s) of this address are waiting for a block.` : ''}</p></div>`;
    return;
  }
  body.innerHTML = `<div class="list log">${toks.map((t) => `<div class="li olink" role="button" tabindex="0" data-id="${e(t.propertyid)}"><div><b>${e(t.name || 'Property')}</b> <span class="muted small mono">#${e(t.propertyid)}</span>
      <div class="muted small">${t.reserved && Number(t.reserved) ? `reserved ${e(t.reserved)} · ` : ''}${t.frozen && Number(t.frozen) ? `frozen ${e(t.frozen)} · ` : ''}${Number(t.pending_out) ? `<span class="tag wait">−${e(t.pending_out)} pending</span> · ` : ''}balance ${e(t.balance)}</div></div>
      <div class="amt pos">${e(t.available)}</div></div>`).join('')}</div>
    <p class="muted small">Available = balance minus your own unconfirmed sends (as OmniLite shows it). Click a token for all details.</p>`;
  body.querySelectorAll('.olink').forEach((b) => {
    b.onclick = () => { st.detail = Number(b.dataset.id); drawDetail(body, addr, st.detail); };
    b.onkeydown = (ev) => { if (ev.key === 'Enter') b.onclick(); };
  });
}

const kvs = (rows) => `<div class="kv">${rows.filter((x) => x[1] !== undefined && x[1] !== null && x[1] !== '').map(([k, v]) => `<b>${e(k)}</b><span class="brk">${e(typeof v === 'object' ? JSON.stringify(v) : v)}</span>`).join('')}</div>`;

async function drawDetail(body, addr, id) {
  body.innerHTML = '<p class="muted">Loading …</p>';
  let p;
  try { p = await q('omni_getproperty', [id]); } catch (err) { body.innerHTML = `<p class="msg err">${e(err.message)}</p><div class="row"><button type="button" class="alt" id="oback">Back</button></div>`; body.querySelector('#oback').onclick = () => { st.detail = null; drawList(body, addr); }; return; }
  if (!body.isConnected) return;
  const rows = Object.entries(p).map(([k, v]) => [k, v]);
  body.innerHTML = `<h3 class="oh">${e(p.name || 'Property')} <span class="muted small mono">#${e(id)}</span></h3>${kvs(rows)}
    <div id="oextra"></div>
    <div class="row"><button type="button" class="alt" id="oback">Back</button><button type="button" class="alt" id="osend">Send</button>${p.issuer === addr ? '<button type="button" class="alt" id="omanage">Manage</button>' : ''}</div>`;
  body.querySelector('#oback').onclick = () => { st.detail = null; drawList(body, addr); };
  body.querySelector('#osend').onclick = () => { st.sub = 'act'; st.fn = p['non-fungibletoken'] ? 'sendnonfungible' : 'send'; st.prefill = { propertyid: id }; st.detail = null; tokensPane(body.closest('#tokens')); };
  if (body.querySelector('#omanage')) body.querySelector('#omanage').onclick = () => { st.sub = 'act'; st.fn = p.managedissuance ? 'grant' : 'closecrowdsale'; st.prefill = { propertyid: id }; st.detail = null; tokensPane(body.closest('#tokens')); };
  const extra = body.querySelector('#oextra');
  const parts = [];
  try {
    if (p['non-fungibletoken']) {
      const mine = await q('omni_getnonfungibletokens', [addr, id]).catch(() => []);
      const ranges = (mine[0]?.tokens || []).map((r) => `#${r.tokenstart}–#${r.tokenend} (${r.amount})`).join(', ');
      parts.push(`<h4 class="oh">Your tokens</h4><p class="mono small">${e(ranges || 'none')}</p>`);
    }
    if (!p.fixedissuance && !p.managedissuance) {
      const c = await q('omni_getcrowdsale', [id]).catch(() => null);
      if (c) parts.push(`<h4 class="oh">Crowdsale</h4>${kvs(Object.entries(c).filter(([k]) => k !== 'participanttransactions'))}`);
    }
    if (p.managedissuance) {
      const g = await q('omni_getgrants', [id]).catch(() => null);
      if (g) parts.push(`<h4 class="oh">Grants and revokes</h4><p class="muted small">${e((g.issuances || []).length)} transaction(s), total tokens ${e(g.totaltokens ?? '')}</p>`);
    }
  } catch { /* Zusatz ist nur Zugabe */ }
  if (extra.isConnected) extra.innerHTML = parts.join('');
}

// ------------------------------------------------------------------ Verlauf
async function drawHistory(body, addr) {
  if (!addr) return;
  let list;
  try { list = await q('omni_listtransactions', [addr, 50, 0, 0, 999999999]); } catch (err) { body.innerHTML = `<p class="msg wait">${e(err.message)}</p>`; return; }
  if (!body.isConnected) return;
  if (!Array.isArray(list) || !list.length) { body.innerHTML = '<div class="empty"><p>No Omni transactions on this address yet.</p></div>'; return; }
  body.innerHTML = `<div class="list log">${list.map((t) => {
    const out = t.sendingaddress === addr;
    const unconf = !t.confirmations;
    const state = unconf ? '<span class="tag wait">unconfirmed</span>' : t.valid === false ? `<span class="tag warnt">invalid</span>` : '<span class="tag ok">valid</span>';
    const link = X.txLink(NET, t.txid);
    const what = t.amount !== undefined ? `${out ? '−' : '+'}${t.amount}` : '';
    const who = out ? (t.referenceaddress ? `to ${t.referenceaddress}` : '') : `from ${t.sendingaddress}`;
    return `${link ? `<a class="li" href="${e(link)}" target="_blank" rel="noopener noreferrer">` : '<div class="li">'}<div><b>${e(t.type || `type ${t.type_int}`)}</b> ${state}
      <div class="muted small">${t.propertyid !== undefined ? `<span class="mono">#${e(t.propertyid)}</span> · ` : ''}${unconf ? 'waiting for a block' : `Block ${e(Number(t.block).toLocaleString('en-US'))}`} · <span class="mono brk">${e(who)}</span></div>
      ${t.valid === false && t.invalidreason ? `<div class="msg err small">${e(t.invalidreason)}</div>` : ''}<div class="muted small mono">${e(String(t.txid).slice(0, 20))}…</div></div>
      <div class="amt ${out ? 'neg' : 'pos'}">${e(what)}</div>${link ? '</a>' : '</div>'}`;
  }).join('')}</div>`;
}

// ------------------------------------------------------------------ Senden und Verwalten
function field(f) {
  const id = `of-${f.k}`;
  const v = st.prefill[f.k] ?? f.def ?? '';
  const help = f.help ? `<p class="muted small">${e(f.help)}</p>` : '';
  const lbl = `<label for="${id}">${e(f.label)}</label>`;
  switch (f.kind) {
    case 'eco': return `${lbl}<select id="${id}"><option value="2">Test ecosystem (2)</option><option value="1">Main ecosystem (1)</option></select>${help}`;
    case 'ptype': return `${lbl}<select id="${id}"><option value="2">Divisible (2)</option><option value="1">Indivisible (1)</option></select>${help}`;
    case 'mtype': return `${lbl}<select id="${id}"><option value="2">Divisible (2)</option><option value="1">Indivisible (1)</option><option value="5">Non-fungible / unique (5)</option></select>${help}`;
    case 'action': return `${lbl}<select id="${id}"><option value="1">New (1)</option><option value="2">Update (2)</option><option value="3">Cancel (3)</option></select>${help}`;
    case 'bool': return `<label class="ocheck"><input type="checkbox" id="${id}"> ${e(f.label)}</label>${help}`;
    case 'fee': return `${lbl}<select id="${id}">${addrs().map((a) => `<option value="${e(a.address)}">${e(W.TYPE_NAMES[a.type])} · ${e(a.address)}${a.confirmed != null ? ` · ${(Number(a.confirmed) / 1e8).toLocaleString('en-US', { maximumFractionDigits: 8 })} tLTC` : ''}</option>`).join('')}</select>${help}`;
    case 'date': return `${lbl}<input id="${id}" type="datetime-local">${help}`;
    default: return `${lbl}<input id="${id}" autocapitalize="none" spellcheck="false" value="${e(v)}"${f.kind === 'prop' || f.kind === 'int' ? ' inputmode="numeric"' : f.kind === 'amt' ? ' inputmode="decimal"' : ''}>${help}`;
  }
}

function drawActions(body, addr) {
  const def = FN[st.fn] || FN.send;
  body.innerHTML = `<label for="ofn">Function</label><select id="ofn">${FUNCS.map(([g, list]) => `<optgroup label="${e(g)}">${list.map((x) => `<option value="${x.fn}"${x.fn === def.fn ? ' selected' : ''}>${e(x.t)}</option>`).join('')}</optgroup>`).join('')}</select>
    <div class="box obox" id="obox"><p class="muted small">From your ${e(W.TYPE_NAMES[st.type])} address <span class="mono brk">${e(addr)}</span> · OmniLite: <span class="mono">omni_${def.fn.startsWith('funded_') ? def.fn : `send${def.fn}`}</span></p>
      ${def.note ? `<p class="muted small">${e(def.note)}</p>` : ''}
      ${def.f.map(field).join('')}
      <label for="ofee">Fee (sat/vByte)</label><div class="inrow"><input id="ofee" inputmode="decimal" value=""><button type="button" class="link hidden" id="ofeeuse">Use suggestion</button></div>
      <p class="muted small feebox" id="ofeehint">Loading fee level …</p>
      <div class="row"><button type="button" id="ogo">Next</button></div><div id="oresult"></div></div>`;
  for (const f of def.f) {
    const el = body.querySelector(`#of-${f.k}`);
    const v = st.prefill[f.k] ?? f.def;
    if (el && v !== undefined && el.tagName === 'SELECT') el.value = String(v);
  }
  st.prefill = {};
  body.querySelector('#ofn').onchange = (ev) => { st.fn = ev.target.value; drawActions(body, addr); };
  let min = 1;
  X.api(`/api/feehint?chain=${NET}`).then((h) => {
    const fe = body.querySelector('#ofee');
    if (!fe) return;
    min = h.min || 1;
    if (!fe.value) fe.value = String(min);
    const sug = h.suggest;
    body.querySelector('#ofeehint').textContent = `At least ${String(min)} sat/vByte.${h.note ? ` ${h.note}` : ''}${sug && sug > min ? ` Suggested: ${String(sug)} sat/vByte.` : ''}`;
    if (sug && sug > min) { const u = body.querySelector('#ofeeuse'); u.classList.remove('hidden'); u.onclick = () => { fe.value = String(sug); }; }
  }).catch(() => { const h = body.querySelector('#ofeehint'); if (h) h.textContent = 'No fee level – the minimum fee of the chain applies.'; });
  body.querySelector('#ogo').onclick = () => submit(body, addr, def, () => min);
}

/** Die Werte des Formulars mit den Namen von OmniLite */
function values(body, def) {
  const out = {};
  for (const f of def.f) {
    const el = body.querySelector(`#of-${f.k}`);
    if (!el) continue;
    if (f.kind === 'bool') { out[f.k] = el.checked; continue; }
    if (f.kind === 'date') {
      if (!el.value) throw new Error(`${f.label}: please pick a date and time.`);
      out[f.k] = Math.floor(new Date(el.value).getTime() / 1000);
      continue;
    }
    const v = String(el.value).trim();
    if (!v) {
      if (f.empty) { out[f.k] = ''; continue; }
      if (f.opt) continue;
      throw new Error(`${f.label}: please fill in.`);
    }
    out[f.k] = f.kind === 'amt' ? v.replace(',', '.') : v;
  }
  return out;
}

async function submit(body, addr, def, minRate) {
  const box = body.querySelector('#obox'), btn = body.querySelector('#ogo'), res = body.querySelector('#oresult');
  let vals;
  try { vals = values(body, def); } catch (err) { return X.msg(box, err.message); }
  const rate = Number((body.querySelector('#ofee').value || String(minRate())).trim().replace(',', '.'));
  if (!(rate > 0)) return X.msg(box, 'Please enter a fee in sat/vByte.');
  if (rate < minRate()) return X.msg(box, `The fee must be at least ${String(minRate())} sat/vByte (otherwise the node will not take it).`);
  X.setBusy(true); btn.disabled = true; res.innerHTML = '';
  try {
    if (!await X.unlock(box, 'To sign, I need your password (it signs the transaction):')) return;
    X.msg(box, 'Checking like OmniLite and building the transaction …', 'wait');
    // die Schluessel aller tLTC-Adressen dieses Kontos (Absender, Gebuehren-Adresse): nur hier im Browser
    const c = X.cp(), acct = X.acct(), keys = {};
    for (const t of W.typesOf(c)) {
      const k = W.keyFor(acct.words, c, t);
      keys[W.addressOf(c, t, k)] = { key: k, type: t };
    }
    if (!keys[addr]) throw new Error('This address does not match your words – nothing sent.');
    const req = { fn: def.fn, fromaddress: addr, ...vals };
    // Gebuehr wie beim Senden von Muenzen: mit 0 bauen, signieren, vByte messen, mit vByte x Satz + 1 neu bauen
    let fee = 0, offer, signed;
    for (let n = 0; n < 5; n++) {
      offer = await X.api('/api/omni/offer', { ...req, fee });
      signed = W.signInputs(offer.tx, keys);
      const want = Math.ceil(signed.vsize * rate) + 1;
      if (offer.tx.fee >= want) break;
      fee = want;
    }
    X.msg(box, '', 'muted');
    const d = offer.decoded || {};
    const spent = offer.tx.inputs.reduce((a, i) => a + i.amount, 0) - offer.tx.outputs.filter((o) => offer.tx.inputs.some((i) => i.script === o.script)).reduce((a, o) => a + o.value, 0);
    const lines = [['Function', `${def.t} (type ${d.type_int ?? '?'})`], ...offer.lines, ['From', `${offer.from} (${W.TYPE_NAMES[offer.kind] || offer.kind})`],
      ['Dry run', d.valid ? `valid – ${d.type || ''}` : 'not checked'], ['Size', `${signed.vsize} vByte`],
      ['Fee', `${(offer.tx.fee / 1e8).toFixed(8)} tLTC (${(offer.tx.fee / signed.vsize).toFixed(2)} sat/vByte${offer.min_fee ? `, offer minimum ${(offer.min_fee / 1e8).toFixed(8)}` : ''})`],
      ['tLTC leaving your addresses', `${(Math.max(0, spent) / 1e8).toFixed(8)} tLTC (fee + reference output)`]];
    if (!await X.confirmCard(box, `${def.t}?`, lines, 'Sign and send')) { X.msg(box, 'Cancelled.', 'muted'); return; }
    const r = await X.api('/api/chainsend', { offer: offer.offer, hex: signed.hex });
    const link = X.txLink(NET, r.txid);
    res.innerHTML = `<p class="msg ok">Sent – waiting for the next block. ${link ? `<a href="${e(link)}" target="_blank" rel="noopener noreferrer" class="mono">${e(String(r.txid).slice(0, 16))}…</a>` : `<span class="mono">${e(r.txid)}</span>`}</p>`;
    X.toast(`${def.t}: sent (${String(r.txid).slice(0, 12)}…) – waiting for the next block.`);
  } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btn.disabled = false; }
}

// ------------------------------------------------------------------ Werkzeuge
const TOOLS = [
  { k: 'tx', t: 'Look up a transaction', m: 'omni_gettransaction', p: [['txid', 'Transaction ID']] },
  { k: 'addr', t: 'Look up an address (all balances)', m: 'omni_getallbalancesforaddress', p: [['addr', 'Address']] },
  { k: 'prop', t: 'Look up a property', m: 'omni_getproperty', p: [['int', 'Property ID']] },
  { k: 'holders', t: 'Holders of a property', m: 'omni_getallbalancesforid', p: [['int', 'Property ID']] },
  { k: 'decode', t: 'Decode a raw transaction', m: 'omni_decodetransaction', p: [['hex', 'Raw transaction (hex)']] },
  { k: 'payload', t: 'Show the payload of a transaction', m: 'omni_getpayload', p: [['txid', 'Transaction ID']] },
  { k: 'sto', t: 'Send-to-owners recipients', m: 'omni_getsto', p: [['txid', 'Transaction ID'], ['str', 'Recipient filter (* = all)', '*']] },
  { k: 'grants', t: 'Grants and revokes of a property', m: 'omni_getgrants', p: [['int', 'Property ID']] },
  { k: 'crowd', t: 'Crowdsale details', m: 'omni_getcrowdsale', p: [['int', 'Property ID'], ['bool', 'Verbose']] },
  { k: 'crowds', t: 'Active crowdsales', m: 'omni_getactivecrowdsales', p: [] },
  { k: 'dex', t: 'Active DEx sell offers', m: 'omni_getactivedexsells', p: [['optaddr', 'Seller (optional)']] },
  { k: 'nftr', t: 'NFT ranges of a property', m: 'omni_getnonfungibletokenranges', p: [['int', 'Property ID']] },
  { k: 'nftd', t: 'NFT data', m: 'omni_getnonfungibletokendata', p: [['int', 'Property ID'], ['optint', 'First token (optional)'], ['optint', 'Last token (optional)']] },
  { k: 'nfta', t: 'NFTs of an address', m: 'omni_getnonfungibletokens', p: [['addr', 'Address'], ['optint', 'Property ID (optional)']] },
  { k: 'props', t: 'All properties', m: 'omni_listproperties', p: [] },
  { k: 'block', t: 'Omni transactions in a block', m: 'omni_listblocktransactions', p: [['int', 'Block height']] },
  { k: 'blocks', t: 'Omni transactions in a block range', m: 'omni_listblockstransactions', p: [['int', 'First block'], ['int', 'Last block']] },
  { k: 'pending', t: 'Unconfirmed Omni transactions', m: 'omni_listpendingtransactions', p: [['optaddr', 'Address filter (optional)']] },
  { k: 'hash', t: 'Consensus hash', m: 'omni_getcurrentconsensushash', p: [] },
  { k: 'bhash', t: 'Balances hash of a property', m: 'omni_getbalanceshash', p: [['int', 'Property ID']] },
  { k: 'act', t: 'Feature activations', m: 'omni_getactivations', p: [] },
  { k: 'info', t: 'Omni info', m: 'omni_getinfo', p: [] },
];

function drawTools(body) {
  const tool = TOOLS.find((x) => x.k === st.tool) || TOOLS[0];
  body.innerHTML = `<label for="otool">Tool</label><select id="otool">${TOOLS.map((x) => `<option value="${x.k}"${x.k === tool.k ? ' selected' : ''}>${e(x.t)}</option>`).join('')}</select>
    ${tool.p.map(([kind, label, def], i) => kind === 'bool' ? `<label class="ocheck"><input type="checkbox" id="ot-${i}"> ${e(label)}</label>`
      : `<label for="ot-${i}">${e(label)}</label>${kind === 'hex' ? `<textarea id="ot-${i}" rows="4" spellcheck="false"></textarea>` : `<input id="ot-${i}" autocapitalize="none" spellcheck="false" value="${e(def || '')}">`}`).join('')}
    <div class="row"><button type="button" id="otgo">Show</button></div><p class="muted small">OmniLite: <span class="mono">${e(tool.m)}</span></p><pre class="opre" id="otout"></pre>`;
  body.querySelector('#otool').onchange = (ev) => { st.tool = ev.target.value; drawTools(body); };
  const go = async () => {
    const out = body.querySelector('#otout');
    const params = [];
    try {
      tool.p.forEach(([kind, label], i) => {
        const el = body.querySelector(`#ot-${i}`);
        const v = kind === 'bool' ? el.checked : String(el.value).trim();
        if (kind === 'bool') { params.push(v); return; }
        if (!v) { if (kind.startsWith('opt')) return; throw new Error(`${label}: please fill in.`); }
        params.push(kind === 'int' || kind === 'optint' ? Number(v) : v);
      });
      out.textContent = 'Loading …';
      const r = await q(tool.m, params);
      out.textContent = typeof r === 'string' ? r : JSON.stringify(r, null, 2);
    } catch (err) { out.textContent = err.message; }
  };
  body.querySelector('#otgo').onclick = go;
  if (!tool.p.length) go();
}
