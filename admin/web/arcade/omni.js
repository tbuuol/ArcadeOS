// Token (OmniLite, nur Litecoin-Testnet): zweiter Reiter "Tokens" in der Muenzliste von tLTC.
// Umbau 2026-12-06 (vom User abgenommenes Design): token-zentriert und einfacher.
//   Adresse: genau die im Konto (links) gewaehlte; Omni kennt nur Legacy und P2SH – bei Native SegWit ein Hinweis mit
//     Knopf "Switch to Nested SegWit" (schaltet das Konto um, alles zeichnet neu).
//   Mitte: Tokens (Liste -> Details mit Haltern, Grants, Crowdsale, NFT-Bereichen, DEx-Angeboten), History, Tools.
//   Rechts: die Box "Send" wird zu "Token actions" – mit gewaehltem Token nur die Aktionen, die zu Token und Rolle passen
//     (Halter / Herausgeber), Property fest eingestellt; ohne Token: Token anlegen, alles senden, auf dem DEx kaufen, Daten.
//   Senden wie bisher: die Box prueft wie OmniLite, baut die Transaktion und laesst sie im Trockenlauf pruefen, der
//   Browser signiert (Schluessel bleiben hier), /api/chainsend.
import * as W from './wallet.js?v=11';

let X = null;   // Helfer aus app.js (api, esc, msg, toast, confirmCard, unlock, acct, cp, cw, curType, setType, panel, setBusy, txLink)
export function setup(helpers) { X = helpers; }

// Omnilayer auf tLTC und tBTC (Nutzer 2026-12-11): die Kette kommt aus dem Konto (X.chain()). Die Texte sind fuer tLTC
// geschrieben; auf tBTC tauscht loc() Einheit, Name der Implementierung und Kette aus und nimmt die Saetze heraus, die nur
// fuer Litecoin gelten (dort ist die Exodus-Adresse P2SH, auf unserem testnet4-Omni P2PKH).
const SITES = {
  ltctest: { unit: 'tLTC', engine: 'OmniLite', chain: 'Litecoin testnet' },
  btctest: { unit: 'tBTC', engine: 'Omni Core', chain: 'Bitcoin testnet4' },
};
let NET = 'ltctest';
const site = () => SITES[NET] || SITES.ltctest;
const LTC_ONLY = [
  / On Litecoin testnet OmniLite never sees DEx payments \(its Exodus address is P2SH\) – the dry run refuses it, nothing is sent\./g,
  / On Litecoin testnet that payment is always refused \(see Pay\)\./g,
];
function loc(s) {
  if (NET === 'ltctest' || typeof s !== 'string') return s;
  const t = site();
  for (const r of LTC_ONLY) s = s.replace(r, '');
  return s.replace(/Litecoin testnet/g, t.chain).replace(/OmniLite/g, t.engine).replace(/\btLTC\b/g, t.unit).replace(/\bLTC\b/g, t.unit.slice(1));
}
// alles, was in den Reiter und die Aktionen-Box gezeichnet wird, laeuft durch loc() (Textknoten und Platzhalter)
function locTree(root) {
  if (NET === 'ltctest' || !root) return;
  const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let n = w.nextNode(); n; n = w.nextNode()) { const v = loc(n.nodeValue); if (v !== n.nodeValue) n.nodeValue = v; }
  root.querySelectorAll?.('[placeholder],[title]').forEach((x) => {
    for (const a of ['placeholder', 'title']) { const v = x.getAttribute(a); if (v) { const l = loc(v); if (l !== v) x.setAttribute(a, l); } }
  });
}
const watched = new WeakSet();
function watch(el) {
  if (!el || watched.has(el)) return;
  watched.add(el);
  new MutationObserver((ms) => { for (const m of ms) m.addedNodes.forEach((n) => (n.nodeType === 3 ? (n.nodeValue = loc(n.nodeValue)) : locTree(n))); })
    .observe(el, { childList: true, subtree: true });
}
/** Vor dem Zeichnen: die Kette des Kontos uebernehmen */
function useChain(el) { NET = X.chain?.() || 'ltctest'; watch(el); }
const st = {
  sub: 'list',      // list | hist | tools
  detail: null,     // Property-ID in den Details
  info: null,       // die geladenen Daten dieses Tokens (fuer die Aktionen rechts)
  act: null,        // gewaehlte Aktion rechts
  pre: {},          // Vorbelegung der naechsten Aktion (Kaufen: offer, Bezahlen: seller)
  addr: '',         // Adresse, fuer die gezeichnet wurde
  sig: '',          // welche Aktionen rechts stehen (beim Auffrischen nur bei Aenderung neu zeichnen)
  plist: null,      // omni_listproperties (fuer die Auswahl einer anderen Property)
  tool: 'tx',
};
const e = (v) => X.esc(v);
const q = (method, params = []) => X.api('/api/omni/q', { method, params, chain: NET });
const num = (v) => Number(v || 0);
// Test-Oekosystem wie OmniLite (2 = TOMN und ab 2147483651)
const isTestEco = (id) => Number(id) === 2 || Number(id) >= 0x80000003;
const tokEl = () => document.getElementById('tokens');
const actEl = () => document.getElementById('tokact');

let propsP = null;
function props() {
  if (!propsP) propsP = q('omni_listproperties').then((l) => { st.plist = Array.isArray(l) ? l : []; return st.plist; }).catch((err) => { propsP = null; throw err; });
  return propsP;
}

// ------------------------------------------------------------------ Adresse: die des Kontos (nur Legacy / Nested SegWit)
function addrs() { return (X.cw()?.addresses || []); }
const tokenType = () => (['legacy', 'nested'].includes(X.curType()) ? X.curType() : null);
function tokenAddr() { const t = tokenType(); return t ? addrs().find((a) => a.type === t) || null : null; }
function noAddr(el) {
  el.innerHTML = tokenType()
    ? `<p class="muted">${X.cw()?.needs_unlock ? 'Unlock first (in the account on the left).' : 'Loading …'}</p>`
    : `<p class="muted">Tokens need a Legacy or Nested SegWit address.</p><div class="row"><button type="button" class="alt onested">Switch to Nested SegWit</button></div>`;
  el.querySelector('.onested')?.addEventListener('click', () => X.setType('nested'));
}

function resetToken() { st.detail = null; st.info = null; st.act = null; st.pre = {}; }
function backToAll() { resetToken(); st.sub = 'list'; tokensPane(tokEl()); actionsPane(actEl()); }

/** Der Reiter "Tokens" (Mitte) in das Element `el` zeichnen */
export function tokensPane(el) {
  if (!el) return;
  const was = NET; useChain(el); if (was !== NET) { propsP = null; st.addr = ''; st.sig = ''; }
  const a = tokenAddr();
  if ((a?.address || '') !== st.addr) { st.addr = a?.address || ''; resetToken(); }
  el.innerHTML = `<div class="tabs" id="osub">${[['list', 'Tokens'], ['hist', 'History'], ['tools', 'Tools']].map(([k, t]) => `<button type="button" data-s="${k}" class="${k === st.sub ? 'on' : ''}">${t}</button>`).join('')}</div>
    <div id="obody"><p class="muted">Loading …</p></div>`;
  el.querySelectorAll('#osub button').forEach((b) => {
    b.onclick = () => { st.sub = b.dataset.s; const had = st.detail; resetToken(); tokensPane(el); if (had) actionsPane(actEl()); };
  });
  const body = el.querySelector('#obody');
  el.dataset.addr = st.addr;
  if (!a) { noAddr(body); return; }
  ({ list: drawList, hist: drawHistory, tools: drawTools })[st.sub](body, a.address);
}

/** Nach einem Block / neuem Guthaben: Liste bzw. Details still neu (Formulare rechts bleiben, wenn sich nichts aendert) */
export function tokensRefresh(el) {
  if (!el) return;
  useChain(el);
  propsP = null;
  const a = tokenAddr();
  if ((a?.address || '') !== st.addr || !el.querySelector('#obody')) { tokensPane(el); actionsPane(actEl()); return; }
  if (!a) return;
  const body = el.querySelector('#obody');
  if (st.sub === 'list') { if (st.detail) drawDetail(body, a.address, st.detail, true); else drawList(body, a.address); }
  if (st.sub === 'hist') drawHistory(body, a.address);
}

// ------------------------------------------------------------------ Liste
async function drawList(body, addr) {
  if (!addr) return;
  if (st.detail) return drawDetail(body, addr, st.detail);
  let r;
  try { r = await X.api('/api/omni/wallet', { addresses: [addr], chain: NET }); } catch (err) { body.innerHTML = `<p class="msg wait">${e(err.message)}</p>`; return; }
  if (!body.isConnected || st.detail) return;
  const me = r.addresses[0] || {};
  const toks = me.tokens || [];
  const pend = (me.pending || []).length;
  if (!toks.length) {
    body.innerHTML = `<div class="empty"><p>No tokens on this address yet.</p><p class="muted">Receive tokens at this address (Coins tab, right: Receive), or create your own token with “Create token” on the right.${pend ? ` ${pend} unconfirmed Omni transaction(s) of this address are waiting for a block.` : ''}</p></div>`;
    return;
  }
  body.innerHTML = `<div class="list log">${toks.map((t) => `<div class="li olink" role="button" tabindex="0" data-id="${e(t.propertyid)}"><div><b>${e(t.name || 'Property')}</b> <span class="muted small mono">#${e(t.propertyid)}</span>
      <div class="muted small">${num(t.reserved) ? `reserved ${e(t.reserved)} · ` : ''}${num(t.frozen) ? `frozen ${e(t.frozen)} · ` : ''}${num(t.pending_out) ? `<span class="tag wait">−${e(t.pending_out)} pending</span> · ` : ''}balance ${e(t.balance)}</div></div>
      <div class="amt pos">${e(t.available)}</div></div>`).join('')}</div>
    <p class="muted small">Available = balance minus your own unconfirmed sends (as OmniLite shows it). Click a token for its details and actions.</p>`;
  body.querySelectorAll('.olink').forEach((b) => {
    b.onclick = () => { resetToken(); st.detail = Number(b.dataset.id); drawDetail(body, addr, st.detail); actionsPane(actEl()); };
    b.onkeydown = (ev) => { if (ev.key === 'Enter') b.onclick(); };
  });
}

// ------------------------------------------------------------------ Details eines Tokens
/** Alles, was Details und Aktionen ueber den Token brauchen */
async function loadInfo(addr, id) {
  const p = await q('omni_getproperty', [id]);
  const nft = !!p['non-fungibletoken'];
  const crowd = !p.fixedissuance && !p.managedissuance;
  const [w, offers, ranges, c, g, holders] = await Promise.all([
    X.api('/api/omni/wallet', { addresses: [addr], chain: NET }).catch(() => null),
    q('omni_getactivedexsells').catch(() => []),
    nft ? q('omni_getnonfungibletokens', [addr, id]).then((r) => r?.[0]?.tokens || []).catch(() => []) : [],
    crowd ? q('omni_getcrowdsale', [id]).catch(() => null) : null,
    p.managedissuance ? q('omni_getgrants', [id]).catch(() => null) : null,
    q('omni_getallbalancesforid', [id]).catch(() => []),
  ]);
  const tok = (w?.addresses?.[0]?.tokens || []).find((t) => Number(t.propertyid) === id) || null;
  const off = (Array.isArray(offers) ? offers : []).filter((o) => Number(o.propertyid) === id);
  return {
    id, p, tok, nft, crowd, ranges, c, g, holders: Array.isArray(holders) ? holders : [], offers: off,
    mine: off.find((o) => o.seller === addr) || null,
    accepts: off.flatMap((o) => (o.accepts || []).filter((x) => x.buyer === addr).map((x) => ({ ...x, seller: o.seller }))),
    holder: (!!tok && (num(tok.balance) > 0 || num(tok.available) > 0)) || ranges.length > 0,
    issuer: p.issuer === addr,
  };
}

const kvh = (rows) => `<div class="kv">${rows.filter((x) => x[1] !== undefined && x[1] !== null && x[1] !== '').map(([k, v]) => `<b>${e(k)}</b><span class="brk">${v}</span>`).join('')}</div>`;
const txa = (txid) => { const u = X.txLink(NET, txid); return u ? `<a href="${e(u)}" target="_blank" rel="noopener noreferrer" class="mono">${e(String(txid).slice(0, 16))}…</a>` : `<span class="mono">${e(txid)}</span>`; };
const when = (t) => (num(t) > 0 ? new Date(num(t) * 1000).toLocaleString('en-US') : '–');
const typeName = (p) => (p['non-fungibletoken'] ? 'NFT (non-fungible)' : p.fixedissuance ? 'Fixed supply' : p.managedissuance ? 'Managed supply' : 'Crowdsale');

async function drawDetail(body, addr, id, quiet = false) {
  const back = '<div class="row"><button type="button" class="alt" id="oback">Back to all tokens</button></div>';
  if (!quiet) body.innerHTML = '<p class="muted">Loading …</p>';
  let info;
  try { info = await loadInfo(addr, id); } catch (err) {
    if (quiet || !body.isConnected) return;
    body.innerHTML = `<p class="msg err">${e(err.message)}</p>${back}`;
    body.querySelector('#oback').onclick = backToAll;
    return;
  }
  if (!body.isConnected || st.detail !== id || st.addr !== addr) return;
  st.info = info;
  const { p, tok } = info;
  const url = /^https?:\/\//i.test(p.url || '') ? `<a href="${e(p.url)}" target="_blank" rel="noopener noreferrer">${e(p.url)}</a>` : e(p.url || '');
  const parts = [`<h3 class="oh">${e(p.name || 'Property')} <span class="muted small mono">#${e(id)}</span></h3>`,
    kvh([['Issuer', `<span class="mono">${e(p.issuer)}</span>${info.issuer ? ' <span class="tag ok">you</span>' : ''}`], ['Type', e(typeName(p))],
      ['Divisible', p.divisible ? 'yes' : 'no'], ['Total supply', e(p.totaltokens)], ['Category', e(p.category || '')], ['Subcategory', e(p.subcategory || '')],
      ['URL', url], ['Description', e(p.data || '')], ['Created in tx', p.creationtxid ? txa(p.creationtxid) : ''],
      ['Freezing', p.managedissuance ? (p.freezingenabled ? 'enabled' : 'disabled') : '']])];
  parts.push('<h4 class="oh">Your balance</h4>', tok
    ? kvh([['Available', e(tok.available)], ['Balance', e(tok.balance)], ['Reserved', num(tok.reserved) ? e(tok.reserved) : ''], ['Frozen', num(tok.frozen) ? e(tok.frozen) : ''],
      ['Pending', num(tok.pending_out) ? `<span class="tag wait">−${e(tok.pending_out)}</span>` : '']])
    : '<p class="muted small">You hold none of this token.</p>');
  if (info.nft) parts.push(`<h4 class="oh">Your tokens</h4><p class="mono small">${e(info.ranges.map((r) => `#${r.tokenstart}–#${r.tokenend} (${r.amount})`).join(', ') || 'none')}</p>`);
  if (info.c) {
    const c = info.c;
    parts.push('<h4 class="oh">Crowdsale</h4>', kvh([['State', c.active ? '<span class="tag ok">active</span>' : `closed${c.closedearly ? ' early' : ''}${c.maxtokens ? ' (max tokens reached)' : ''}`],
      ['Desired property', `<span class="mono">#${e(c.propertyiddesired)}</span>`], ['Tokens per unit', e(c.tokensperunit)], ['Deadline', e(when(c.deadline))],
      ['Early bird bonus', `${e(c.earlybonus)} % per week`], ['Issuer percentage', `${e(c.percenttoissuer)} %`], ['Raised', e(c.amountraised)], ['Tokens issued', e(c.tokensissued)]]));
  }
  if (info.g) {
    const list = info.g.issuances || [];
    parts.push(`<h4 class="oh">Grants and revokes (${e(list.length)})</h4>`, list.length
      ? `<div class="list">${list.map((x) => `<div class="li"><span>${txa(x.txid)}</span><span class="amt ${x.grant ? 'pos' : 'neg'}">${x.grant ? `+${e(x.grant)}` : `−${e(x.revoke)}`}</span></div>`).join('')}</div>`
      : '<p class="muted small">None yet.</p>');
  }
  parts.push(`<h4 class="oh">Holders (${e(info.holders.length)})</h4>`, info.holders.length
    ? `<div class="list">${info.holders.slice(0, 100).map((h) => `<div class="li"><span class="mono small brk">${e(h.address)}${h.address === addr ? ' <span class="tag ok">you</span>' : ''}</span><span class="amt">${e(h.balance)}</span></div>`).join('')}</div>${info.holders.length > 100 ? '<p class="muted small">The first 100 are shown.</p>' : ''}`
    : '<p class="muted small">Nobody holds it.</p>');
  parts.push('<h4 class="oh">DEx offers</h4>', info.offers.length
    ? `<div class="list">${info.offers.map((o) => {
      const acc = (o.accepts || []).find((x) => x.buyer === addr);
      return `<div class="li"><div><b>${e(o.amountavailable)}</b> for <b>${e(o.litecoindesired)} tLTC</b> <span class="muted small">(${e(o.unitprice)} tLTC each)</span>
        <div class="muted small">Seller <span class="mono brk">${e(o.seller)}</span> · window ${e(o.timelimit)} blocks · min. fee ${e(o.minimumfee)} tLTC</div>
        ${acc ? `<div class="small">Your accept: ${e(acc.amount)} tokens, pay ${e(acc.amounttopay)} tLTC, ${e(acc.blocksleft)} blocks left <button type="button" class="link opay" data-s="${e(o.seller)}">Pay …</button></div>` : ''}</div>
        ${o.seller === addr ? '<span class="tag">your offer</span>' : `<button type="button" class="alt sm obuy" data-t="${e(o.txid)}">Buy</button>`}</div>`;
    }).join('')}</div>`
    : '<p class="muted small">No active offers.</p>');
  parts.push(`<details class="omore"><summary>All fields</summary><pre class="opre">${e(JSON.stringify(p, null, 2))}</pre></details>`,
    '<div class="row"><button type="button" class="alt" id="oback">Back to all tokens</button><button type="button" class="alt onlymob" id="oacts">Actions</button></div>');
  body.innerHTML = parts.join('');
  body.querySelector('#oback').onclick = backToAll;
  const toRight = () => { X.panel('R'); actEl()?.scrollIntoView({ behavior: 'smooth', block: 'nearest' }); };
  body.querySelector('#oacts').onclick = toRight;
  body.querySelectorAll('.obuy').forEach((b) => { b.onclick = () => { st.act = 'buy'; st.pre = { offer: b.dataset.t }; st.sig = ''; actionsPane(actEl()); toRight(); }; });
  body.querySelectorAll('.opay').forEach((b) => { b.onclick = () => { st.act = 'dexpay'; st.pre = { seller: b.dataset.s }; st.sig = ''; actionsPane(actEl()); toRight(); }; });
  actionsPane(actEl(), quiet);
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

// ------------------------------------------------------------------ Aktionen (rechts)
// Feld: k = Parametername von OmniLite (mit "_" vorne nur fuer die Seite), kind: to, amt, int, text, hex, eco, bool, sel, prop
// (Auswahl einer Property), fee (eigene Adresse fuer die Gebuehr), date (Unix-Zeit), note (nur Text).
// Weitere: def, opt, empty (leer = ''), help, more (unter "More options"), show(v) (nur sichtbar, wenn), opts, filter, none.
const F = (k, label, kind, extra = {}) => ({ k, label, kind, ...extra });
const REF = F('referenceamount', 'Reference amount in tLTC (optional)', 'amt', { opt: true, more: true, help: 'tLTC sent to the receiver with the tokens; default is the minimum (0.0000546 legacy / 0.000054 P2SH). At most 0.01.' });
const FUNDED = F('_funded', 'Pay the fee from another of my addresses', 'bool');
const FEEADDR = F('feeaddress', 'Fee address (yours)', 'fee', { show: (v) => v._funded });
const FUNDNOTE = F('_fnote', '', 'note', { show: (v) => v._funded, html: 'All tLTC of the sending address are spent; the fee address pays the rest and gets the change (as OmniLite does).' });
const NOFUND = (f) => ({ ...f, show: (v) => !v._funded });

/** Kurze Erklaerung "Was macht das?" je Aktion (oben im Formular) */
const HELP = {
  create: 'Creates a new token (an Omni “property”) on Litecoin testnet. Your address becomes its issuer. The kind decides how the supply works – see the note below the kind.',
  sendall: 'Moves every token you hold in the chosen ecosystem to one address in a single transaction (Omni type 4). tLTC itself is not moved, only Omni tokens.',
  buy: 'Takes a sell offer from the Omni DEx (decentralized exchange): tokens are traded directly against tLTC, without a middleman.',
  anydata: 'Writes any data you like permanently into the blockchain as an Omni transaction (type 200) – for example a note, a hash of a document as proof of existence, or a message to another address. No tokens and no balances change. Enter the data as hex (e.g. “48656c6c6f” = “Hello”). Without a receiver the sender itself counts as receiver.',
  send: 'Sends tokens of this property from your address to another address (Omni type 0 “simple send”; NFTs: type 5). The receiver needs no special wallet – any legacy or P2SH address works.',
  dex: 'Offers tokens for tLTC on the Omni DEx. The tokens are reserved while the offer is open. A buyer first “accepts” (reserves a part), then pays you tLTC within the payment window; only then do the tokens move.',
  hdata: 'Stores text on NFTs you own (holder data), e.g. a name or a note. The issuer cannot change it. It stays on the token when you send it on; the next owner can overwrite it.',
  grant: 'Creates new tokens of this managed property (“mint”) and gives them to you or another address. Only the issuer can do this.',
  revoke: 'Destroys tokens of this managed property from your own balance (“burn”). They are gone for good; the total supply shrinks.',
  issuer: 'Hands the issuer role of this token to another address. From then on only the new issuer can mint, burn, freeze or change issuer data.',
  freezing: 'Freezing lets the issuer block single addresses from moving this token (useful e.g. for regulated tokens). Turning it on takes effect only after a waiting period; turning it off unfreezes all frozen addresses at once.',
  freeze: 'Freeze blocks an address: it can no longer send this token until it is unfrozen. Unfreeze lifts the block. The amount field is required by OmniLite but ignored – freezing always applies to the whole balance of that address.',
  idata: 'Stores text on a range of NFTs as issuer data (e.g. serial number, link to an image). Only the issuer can set it; holders cannot change it.',
  close: 'Ends the crowdsale right now, before its deadline. Nobody can buy in afterwards; this cannot be undone.',
  sto: 'Send to owners (STO): distributes an amount of this token to all holders of a property, in proportion to their balance – like a dividend. OmniLite charges a small fee in OMNI/TOMNI per receiver; nobody holds OMNI on Litecoin testnet, so OmniLite refuses this here.',
  dexpay: 'Second step of a DEx purchase: pay the seller the tLTC for the tokens you accepted, within the payment window. If the window runs out, the reservation lapses.',
};
const KIND_HELP = {
  fixed: 'Fixed supply: all tokens are created now and go to you. Nobody can create more later.',
  managed: 'Managed: starts with 0 tokens. As issuer you can mint (create) and burn (destroy) tokens at any time, and optionally freeze addresses.',
  nft: 'NFT: managed property whose tokens are unique and numbered (#1, #2, …). Each token can carry issuer data and holder data.',
  crowd: 'Crowdsale: others send you a desired property (e.g. TOMNI or another token) and automatically get new tokens of this property in return, until the deadline.',
};
const DEXF = (o) => [F('amountforsale', 'Amount for sale', 'amt', { def: o?.amountavailable }), F('amountdesired', 'tLTC desired (for the whole amount)', 'amt', { def: o?.litecoindesired }),
  F('paymentwindow', 'Payment window (blocks, 1–255)', 'int', { def: o?.timelimit ?? '20' }), F('minacceptfee', 'Minimum accept fee (tLTC)', 'amt', { def: o?.minimumfee ?? '0.0001' })];
const DEXPAY_NOTE = 'A plain tLTC payment to the seller within the payment window. On Litecoin testnet OmniLite never sees DEx payments (its Exodus address is P2SH) – the dry run refuses it, nothing is sent.';
const ranges = (info) => info.ranges.map((r) => `#${r.tokenstart}–#${r.tokenend}`).join(', ');
const offerLabel = (o) => `${(st.info?.id === Number(o.propertyid) ? st.info.p.name : (st.plist || []).find((x) => Number(x.propertyid) === Number(o.propertyid))?.name) || 'Property'} #${o.propertyid} · ${o.amountavailable} for ${o.litecoindesired} tLTC · ${String(o.seller).slice(0, 10)}…`;

/** Kaufen auf dem DEx: Angebote anderer (aus den Details, sonst alle frisch geladen) */
function actBuy(addr, given) {
  const a = { k: 'buy', t: 'Buy on DEx', btns: [{ t: 'Accept offer', fn: 'dexaccept' }], offers: null,
    note: 'Accepting reserves the tokens for you; then you pay the seller in tLTC within the payment window (“Pay” in the token details). On Litecoin testnet that payment is always refused (see Pay).' };
  const setup = (list) => {
    a.offers = list.filter((o) => o.seller !== addr);
    const pick = a.offers.find((o) => o.txid === st.pre.offer) || a.offers[0];
    if (!pick) { a.empty = 'No active DEx offers from other addresses right now.'; return; }
    a.f = [F('_offer', 'Offer', 'sel', { opts: a.offers.map((o) => [o.txid, offerLabel(o)]), def: pick.txid }),
      F('amount', 'Amount to buy', 'amt', { def: pick.amountavailable }),
      F('override', 'Override the minimum-fee and payment-window checks (careful!)', 'bool', { more: true })];
  };
  a.f = [];
  if (given) setup(given);
  else a.prep = async () => { const [list] = await Promise.all([q('omni_getactivedexsells').catch(() => []), props().catch(() => [])]); setup(Array.isArray(list) ? list : []); };
  a.onchange = (box, ev) => { if (ev.target.id === 'of-_offer') { const o = a.offers.find((x) => x.txid === ev.target.value); if (o) box.querySelector('#of-amount').value = o.amountavailable; } };
  a.map = (v) => { const o = a.offers.find((x) => x.txid === v._offer); if (!o) throw new Error('Please pick an offer.'); return { toaddress: o.seller, propertyid: Number(o.propertyid), amount: v.amount, override: !!v.override }; };
  return a;
}

/** Ohne gewaehlten Token */
function generalActions(addr) {
  const K = (v) => v._kind;
  const notNft = (v) => K(v) !== 'nft';
  return [
    { k: 'create', t: 'Create token', btns: [{ t: 'Next', fn: (v) => ({ fixed: 'issuancefixed', managed: 'issuancemanaged', nft: 'issuancemanaged', crowd: 'issuancecrowdsale' })[v._kind] }],
      f: [F('_kind', 'Kind', 'sel', { opts: [['fixed', 'Fixed supply'], ['managed', 'Managed (mint/burn later)'], ['nft', 'NFT (non-fungible, managed)'], ['crowd', 'Crowdsale']] }),
        ...Object.entries(KIND_HELP).map(([k, h]) => F(`_kh${k}`, '', 'note', { show: (v) => K(v) === k, html: h })),
        F('ecosystem', 'Ecosystem', 'eco'), F('name', 'Name', 'text'),
        F('_div', 'Divisible (8 decimal places)', 'bool', { def: true, show: notNft }),
        F('amount', 'Number of tokens', 'amt', { show: (v) => K(v) === 'fixed' }),
        F('propertyiddesired', 'Desired property (same ecosystem)', 'prop', { show: (v) => K(v) === 'crowd', filter: (v, x) => isTestEco(x.propertyid) === (String(v.ecosystem) === '2') }),
        F('tokensperunit', 'Tokens per unit invested', 'amt', { show: (v) => K(v) === 'crowd' }),
        F('deadline', 'Deadline', 'date', { show: (v) => K(v) === 'crowd', help: 'OmniLite compares the deadline with the block time, not the clock. Litecoin testnet block times often run hours ahead of real time, so pick a deadline well after the time of the latest block.' }),
        F('earlybonus', 'Early bird bonus (% per week, 0–255)', 'int', { def: '0', show: (v) => K(v) === 'crowd' }),
        F('issuerpercentage', 'Percentage for the issuer (0–255)', 'int', { def: '0', show: (v) => K(v) === 'crowd' }),
        F('_cnote', '', 'note', { show: (v) => K(v) === 'crowd', html: 'To take part in a crowdsale, others send the desired property to the issuer.' }),
        F('category', 'Category', 'text', { empty: true }), F('subcategory', 'Subcategory', 'text', { empty: true }),
        F('url', 'URL', 'text', { empty: true }), F('data', 'Description', 'text', { empty: true })],
      map: (v) => {
        const out = strip(v);
        out.type = v._kind === 'nft' ? 5 : v._div ? 2 : 1;
        out.previousid = 0;
        return out;
      } },
    { k: 'sendall', t: 'Send all tokens', btns: [{ t: 'Next', fn: (v) => (v._funded ? 'funded_sendall' : 'sendall') }],
      f: [F('toaddress', 'To (legacy or P2SH address)', 'to'), F('ecosystem', 'All tokens of the ecosystem', 'eco'), FUNDED, FEEADDR, FUNDNOTE, NOFUND(REF)] },
    actBuy(addr, null),
    { k: 'anydata', t: 'Send data', btns: [{ t: 'Next', fn: 'anydata' }], f: [F('data', 'Data (hex)', 'hex'), F('toaddress', 'Receiver (optional)', 'to', { opt: true })] },
  ];
}

/** Mit gewaehltem Token: nur was zu Token und Rolle passt */
function tokenActions(info, addr) {
  const { id, p } = info;
  const managed = !!p.managedissuance;
  const fixed = { propertyid: id };
  const nftRange = (extra = []) => [F('tokenstart', 'First token', 'int', { def: info.ranges[0]?.tokenstart, help: info.ranges.length ? `Your tokens: ${ranges(info)}` : '' }),
    F('tokenend', 'Last token', 'int', { def: info.ranges[0]?.tokenend }), ...extra];
  const A = [];
  if (info.holder) {
    A.push(info.nft
      ? { k: 'send', t: 'Send NFTs', fixed, btns: [{ t: 'Next', fn: 'sendnonfungible' }], f: [F('toaddress', 'To (legacy or P2SH address)', 'to'), ...nftRange([REF])] }
      : { k: 'send', t: 'Send', fixed, btns: [{ t: 'Next', fn: (v) => (v._funded ? 'funded_send' : 'send') }],
        f: [F('toaddress', 'To (legacy or P2SH address)', 'to'), F('amount', 'Amount', 'amt', { help: info.tok ? `Available: ${info.tok.available}` : '' }), FUNDED, FEEADDR, FUNDNOTE, NOFUND(REF)] });
  }
  if (info.holder || info.mine) {
    const o = info.mine;
    A.push({ k: 'dex', t: 'Sell on DEx', fixed: { propertyidforsale: id }, f: DEXF(o),
      note: o ? `Your active offer: <b>${e(o.amountavailable)}</b> for <b>${e(o.litecoindesired)} tLTC</b>, window ${e(o.timelimit)} blocks, min. fee ${e(o.minimumfee)} tLTC${num(o.amountaccepted) ? `, ${e(o.amountaccepted)} accepted` : ''}.`
        : 'One active offer per address (OmniLite rule). Buyers accept it and then pay in tLTC.',
      btns: o ? [{ t: 'Update', fn: 'updatedexorder', title: 'Update sell offer' }, { t: 'Cancel offer', fn: 'canceldexorder', alt: true, bare: true, title: 'Cancel sell offer' }]
        : [{ t: 'Create offer', fn: 'newdexorder', title: 'New sell offer' }] });
  }
  if (info.nft && info.holder) {
    A.push({ k: 'hdata', t: 'Set holder data', fixed: { ...fixed, issuer: false }, btns: [{ t: 'Next', fn: 'setnonfungibledata' }],
      note: 'Holder data is sent from the owner of the first token – that must be this address.', f: nftRange([F('data', 'Data', 'text', { empty: true })]) });
  }
  if (info.issuer) {
    if (managed) {
      A.push({ k: 'grant', t: 'Mint', fixed, btns: [{ t: 'Next', fn: 'grant', title: 'Mint (grant)' }],
        f: [F('toaddress', 'To (optional, default: yourself)', 'to', { opt: true }), F('amount', info.nft ? 'Number of tokens' : 'Amount', 'amt'),
          ...(info.nft ? [F('grantdata', 'Data for the new tokens (optional)', 'text', { opt: true })] : [])] });
      A.push({ k: 'revoke', t: 'Burn', fixed, btns: [{ t: 'Next', fn: 'revoke', title: 'Burn (revoke)' }], f: [F('amount', 'Amount', 'amt'), F('memo', 'Memo (optional)', 'text', { opt: true })] });
    }
    A.push({ k: 'issuer', t: 'Transfer ownership', fixed, btns: [{ t: 'Next', fn: 'changeissuer', title: 'Transfer ownership' }],
      note: 'The new issuer can manage the token from then on – you cannot take it back.', f: [F('toaddress', 'New issuer', 'to')] });
    if (managed) {
      const on = !!p.freezingenabled;
      A.push({ k: 'freezing', t: on ? 'Disable freezing' : 'Enable freezing', fixed, f: [],
        note: on ? 'Freezing is enabled: you can freeze tokens of an address.' : 'Freezing is disabled. Once enabled, it takes effect after a waiting period of blocks (OmniLite rule).',
        btns: [{ t: on ? 'Disable freezing' : 'Enable freezing', fn: on ? 'disablefreezing' : 'enablefreezing' }] });
      A.push({ k: 'freeze', t: 'Freeze / Unfreeze', fixed, f: [F('toaddress', 'Address', 'to'), F('amount', 'Amount', 'amt')],
        note: on ? '' : 'Freezing is not enabled for this token – enable it first, otherwise the transaction is invalid.',
        btns: [{ t: 'Freeze', fn: 'freeze', title: 'Freeze tokens of an address' }, { t: 'Unfreeze', fn: 'unfreeze', alt: true, title: 'Unfreeze tokens of an address' }] });
    }
    if (info.nft) {
      A.push({ k: 'idata', t: 'Set issuer data', fixed: { ...fixed, issuer: true }, btns: [{ t: 'Next', fn: 'setnonfungibledata' }],
        f: [F('tokenstart', 'First token', 'int', { def: '1' }), F('tokenend', 'Last token', 'int', { def: p.totaltokens }), F('data', 'Data', 'text', { empty: true })] });
    }
    if (info.c?.active) A.push({ k: 'close', t: 'Close crowdsale', fixed, f: [], btns: [{ t: 'Close crowdsale', fn: 'closecrowdsale' }] });
  }
  if (info.holder && !info.nft) {
    A.push({ k: 'sto', t: 'Send to owners', fixed, btns: [{ t: 'Next', fn: 'sto', title: 'Send to owners (STO)' }],
      f: [F('amount', 'Amount to distribute', 'amt'), F('distributionproperty', 'Distribute to holders of', 'prop', { opt: true, none: 'This token (default)' })] });
  }
  if (info.offers.some((o) => o.seller !== addr)) A.push(actBuy(addr, info.offers));
  if (info.accepts.length) {
    const pick = info.accepts.find((x) => x.seller === st.pre.seller) || info.accepts[0];
    A.push({ k: 'dexpay', t: 'Pay for accept', note: DEXPAY_NOTE, btns: [{ t: 'Next', fn: 'dexpay', title: 'Pay for an accepted offer' }],
      f: [F('_seller', 'Seller', 'sel', { opts: info.accepts.map((x) => [x.seller, `${x.seller} · ${x.amount} tokens · ${x.blocksleft} blocks left`]), def: pick.seller }),
        F('amount', 'tLTC to pay', 'amt', { def: pick.amounttopay })],
      map: (v) => ({ toaddress: v._seller, propertyid: id, amount: v.amount }) });
  }
  return A;
}

/** Die Box rechts (in "Send", wenn der Reiter "Tokens" offen ist) */
export function actionsPane(el, quiet = false) {
  if (!el || el.classList.contains('hidden')) return;
  useChain(el);
  const a = tokenAddr();
  if (!a) { st.sig = ''; noAddr(el); return; }
  const addr = a.address;
  let head, list;
  if (st.detail) {
    head = `<p class="otok"><span>Token: <b>${e(st.info?.p?.name || 'Property')}</b> <span class="muted mono">#${e(st.detail)}</span></span><button type="button" class="link" id="oall">Back to all tokens</button></p>`;
    if (!st.info || st.info.id !== st.detail) {
      st.sig = '';
      el.innerHTML = `${head}<p class="muted">Loading …</p>`;
      el.querySelector('#oall').onclick = backToAll;
      return;
    }
    list = tokenActions(st.info, addr);
  } else {
    head = '<p class="muted small">Choose a token in the middle for its actions, or:</p>';
    list = generalActions(addr);
  }
  const i = st.info;
  const sig = JSON.stringify([addr, st.detail, list.map((x) => x.k), i?.mine?.txid, i?.p?.freezingenabled, i?.accepts?.length, i?.offers?.length]);
  if (quiet && sig === st.sig) return;
  st.sig = sig;
  const cur = list.find((x) => x.k === st.act) || list[0];
  el.innerHTML = `${head}${list.length ? `<div class="chips oacts">${list.map((x) => `<button type="button" data-a="${x.k}" class="${x === cur ? 'on' : ''}">${e(x.t)}</button>`).join('')}</div><div id="oform"></div>`
    : '<p class="muted">Nothing to do with this token from this address: you neither hold nor issued it, and nobody offers it on the DEx.</p>'}`;
  el.querySelector('#oall')?.addEventListener('click', backToAll);
  el.querySelectorAll('.oacts button').forEach((b) => { b.onclick = () => { st.act = b.dataset.a; st.pre = {}; st.sig = ''; actionsPane(el); }; });
  if (cur) drawForm(el.querySelector('#oform'), addr, cur);
}

function field(f, addr) {
  const id = `of-${f.k}`;
  const v = f.def ?? '';
  const help = f.help ? `<p class="muted small">${e(f.help)}</p>` : '';
  const lbl = `<label for="${id}">${e(f.label)}</label>`;
  const opt = (val, t) => `<option value="${e(val)}"${String(val) === String(v) ? ' selected' : ''}>${e(t)}</option>`;
  let h;
  switch (f.kind) {
    case 'note': h = `<p class="muted small">${e(f.html)}</p>`; break;
    case 'eco': h = `${lbl}<select id="${id}">${opt(2, 'Test ecosystem (2)')}${opt(1, 'Main ecosystem (1)')}</select>${help}`; break;
    case 'sel': h = `${lbl}<select id="${id}">${f.opts.map(([k, t]) => opt(k, t)).join('')}</select>${help}`; break;
    case 'prop': h = `${lbl}<select id="${id}"><option value="">${e(f.none || 'Loading …')}</option></select>${help}`; break;
    case 'bool': h = `<label class="ocheck"><input type="checkbox" id="${id}"${f.def ? ' checked' : ''}> ${e(f.label)}</label>${help}`; break;
    case 'fee': h = `${lbl}<select id="${id}">${addrs().filter((a) => a.address !== addr).map((a) => `<option value="${e(a.address)}">${e(W.TYPE_NAMES[a.type])} · ${e(a.address)}${a.confirmed != null ? ` · ${(Number(a.confirmed) / 1e8).toLocaleString('en-US', { maximumFractionDigits: 8 })} tLTC` : ''}</option>`).join('')}</select>${help}`; break;
    case 'date': h = `${lbl}<input id="${id}" type="datetime-local">${help}`; break;
    case 'hex': h = `${lbl}<textarea id="${id}" rows="3" autocapitalize="none" spellcheck="false"></textarea>${help}`; break;
    default: h = `${lbl}<input id="${id}" autocapitalize="none" spellcheck="false" value="${e(v)}"${f.kind === 'int' ? ' inputmode="numeric"' : f.kind === 'amt' ? ' inputmode="decimal"' : ''}>${help}`;
  }
  return `<div class="ofld" data-k="${f.k}">${h}</div>`;
}

/** die rohen Werte (fuer show/filter) */
function raw(box, act) {
  const v = {};
  for (const f of act.f) { const el = box.querySelector(`#of-${f.k}`); if (el) v[f.k] = f.kind === 'bool' ? el.checked : el.value; }
  return v;
}
function fillProps(box, act, v) {
  if (!st.plist) return;
  for (const f of act.f.filter((x) => x.kind === 'prop')) {
    const el = box.querySelector(`#of-${f.k}`);
    if (!el) continue;
    const list = st.plist.filter((x) => !f.filter || f.filter(v, x));
    const key = list.map((x) => x.propertyid).join(',');
    if (el.dataset.key === key) continue;
    el.dataset.key = key;
    const keep = el.value;
    el.innerHTML = `${f.none ? `<option value="">${e(f.none)}</option>` : list.length ? '' : '<option value="">No property in this ecosystem</option>'}${list.map((x) => `<option value="${e(x.propertyid)}">${e(x.name || 'Property')} #${e(x.propertyid)}</option>`).join('')}`;
    if ([...el.options].some((o) => o.value === keep)) el.value = keep;
  }
}
function sync(box, act) {
  const v = raw(box, act);
  for (const f of act.f) if (f.show) box.querySelector(`.ofld[data-k="${f.k}"]`)?.classList.toggle('hidden', !f.show(v));
  const more = box.querySelector('.omore');
  if (more) more.classList.toggle('hidden', ![...more.querySelectorAll('.ofld')].some((x) => !x.classList.contains('hidden')));
  fillProps(box, act, v);
}

async function drawForm(host, addr, act) {
  if (act.prep) {
    host.innerHTML = '<p class="muted">Loading …</p>';
    try { await act.prep(); } catch (err) { host.innerHTML = `<p class="msg wait">${e(err.message)}</p>`; return; }
    if (!host.isConnected) return;
  }
  st.pre = {};
  const tokLine = st.detail && st.info ? `<p class="muted small">${e(act.t)} · <b>${e(st.info.p.name || 'Property')}</b> <span class="mono">#${e(st.detail)}</span> from your ${e(W.TYPE_NAMES[tokenType()])} address <span class="mono brk">${e(addr)}</span></p>`
    : `<p class="muted small">From your ${e(W.TYPE_NAMES[tokenType()])} address <span class="mono brk">${e(addr)}</span></p>`;
  const help = HELP[act.k] ? `<p class="ohelp">${e(HELP[act.k])}</p>` : '';
  if (act.empty) { host.innerHTML = `<div class="obox">${tokLine}${help}${act.note ? `<p class="muted small">${e(act.note)}</p>` : ''}<p class="muted">${e(act.empty)}</p></div>`; return; }
  const main = act.f.filter((f) => !f.more), more = act.f.filter((f) => f.more);
  host.innerHTML = `<div class="obox">${tokLine}${help}${act.note ? `<p class="muted small">${act.note.includes('<') ? act.note : e(act.note)}</p>` : ''}
    ${main.map((f) => field(f, addr)).join('')}
    ${more.length ? `<details class="omore"><summary>More options</summary>${more.map((f) => field(f, addr)).join('')}</details>` : ''}
    <label for="ofee">Fee (sat/vByte)</label><div class="inrow"><input id="ofee" inputmode="decimal" value=""><button type="button" class="link hidden" id="ofeeuse">Use suggestion</button></div>
    <p class="muted small feebox" id="ofeehint">Loading fee level …</p>
    <div class="row">${act.btns.map((b, i) => `<button type="button" data-b="${i}"${b.alt ? ' class="alt"' : ''}>${e(b.t)}</button>`).join('')}</div><div class="oresult"></div></div>`;
  const box = host.querySelector('.obox');
  const change = (ev) => { if (act.onchange) act.onchange(box, ev); sync(box, act); };
  box.addEventListener('change', change);
  sync(box, act);
  if (act.f.some((f) => f.kind === 'prop')) props().then(() => { if (box.isConnected) sync(box, act); }).catch(() => { /* Auswahl bleibt leer */ });
  let min = 1;
  X.api(`/api/feehint?chain=${NET}`).then((h) => {
    const fe = box.querySelector('#ofee');
    if (!fe || !box.isConnected) return;
    min = h.min || 1;
    if (!fe.value) fe.value = String(min);
    const sug = h.suggest;
    box.querySelector('#ofeehint').textContent = `At least ${String(min)} sat/vByte.${h.note ? ` ${h.note}` : ''}${sug && sug > min ? ` Suggested: ${String(sug)} sat/vByte.` : ''}`;
    if (sug && sug > min) { const u = box.querySelector('#ofeeuse'); u.classList.remove('hidden'); u.onclick = () => { fe.value = String(sug); }; }
  }).catch(() => { const h = box.querySelector('#ofeehint'); if (h) h.textContent = 'No fee level – the minimum fee of the chain applies.'; });
  box.querySelectorAll('button[data-b]').forEach((b) => { b.onclick = () => submit(box, addr, act, act.btns[Number(b.dataset.b)], () => min); });
}

const strip = (v) => Object.fromEntries(Object.entries(v).filter(([k]) => !k.startsWith('_')));

/** Die Werte des Formulars (nur sichtbare Felder) mit den Namen von OmniLite */
function values(box, act) {
  const out = {};
  for (const f of act.f) {
    if (f.kind === 'note' || box.querySelector(`.ofld[data-k="${f.k}"]`)?.classList.contains('hidden')) continue;
    const el = box.querySelector(`#of-${f.k}`);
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

async function submit(box, addr, act, b, minRate) {
  const btns = [...box.querySelectorAll('button[data-b]')], res = box.querySelector('.oresult');
  const title = b.title || act.t;
  let fn, params;
  try {
    const v = b.bare ? {} : values(box, act);
    fn = typeof b.fn === 'function' ? b.fn(v) : b.fn;
    params = { ...(b.bare ? {} : act.map ? act.map(v) : strip(v)), ...(act.fixed || {}) };
  } catch (err) { return X.msg(box, err.message); }
  const rate = Number((box.querySelector('#ofee').value || String(minRate())).trim().replace(',', '.'));
  if (!(rate > 0)) return X.msg(box, 'Please enter a fee in sat/vByte.');
  if (rate < minRate()) return X.msg(box, `The fee must be at least ${String(minRate())} sat/vByte (otherwise the node will not take it).`);
  X.setBusy(true); btns.forEach((x) => { x.disabled = true; }); res.innerHTML = '';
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
    const req = { ...params, fn, fromaddress: addr };
    // Gebuehr wie beim Senden von Muenzen: mit 0 bauen, signieren, vByte messen, mit vByte x Satz + 1 neu bauen
    let fee = 0, offer, signed;
    for (let n = 0; n < 5; n++) {
      offer = await X.api('/api/omni/offer', { ...req, fee, chain: NET });
      signed = W.signInputs(offer.tx, keys);
      const want = Math.ceil(signed.vsize * rate) + 1;
      if (offer.tx.fee >= want) break;
      fee = want;
    }
    X.msg(box, '', 'muted');
    const d = offer.decoded || {};
    const spent = offer.tx.inputs.reduce((a, i) => a + i.amount, 0) - offer.tx.outputs.filter((o) => offer.tx.inputs.some((i) => i.script === o.script)).reduce((a, o) => a + o.value, 0);
    const lines = [['Function', `${title} (type ${d.type_int ?? '?'})`], ...offer.lines, ['From', `${offer.from} (${W.TYPE_NAMES[offer.kind] || offer.kind})`],
      ['Dry run', d.valid ? `valid – ${d.type || ''}` : 'not checked'], ['Size', `${signed.vsize} vByte`],
      ['Fee', `${(offer.tx.fee / 1e8).toFixed(8)} tLTC (${(offer.tx.fee / signed.vsize).toFixed(2)} sat/vByte${offer.min_fee ? `, offer minimum ${(offer.min_fee / 1e8).toFixed(8)}` : ''})`],
      ['tLTC leaving your addresses', `${(Math.max(0, spent) / 1e8).toFixed(8)} tLTC (fee + reference output)`]];
    if (!await X.confirmCard(box, `${title}?`, lines, 'Sign and send')) { X.msg(box, 'Cancelled.', 'muted'); return; }
    const r = await X.api('/api/chainsend', { offer: offer.offer, hex: signed.hex });
    const link = X.txLink(NET, r.txid);
    res.innerHTML = `<p class="msg ok">Sent – waiting for the next block. ${link ? `<a href="${e(link)}" target="_blank" rel="noopener noreferrer" class="mono">${e(String(r.txid).slice(0, 16))}…</a>` : `<span class="mono">${e(r.txid)}</span>`}</p>`;
    X.toast(`${title}: sent (${String(r.txid).slice(0, 12)}…) – waiting for the next block.`);
  } catch (err) { X.msg(box, err.message); X.toast(err.message, 'err'); } finally { X.setBusy(false); btns.forEach((x) => { x.disabled = false; }); }
}

// ------------------------------------------------------------------ Werkzeuge (nur was es sonst nirgends gibt)
const TOOLS = [
  { k: 'tx', t: 'Look up a transaction', m: 'omni_gettransaction', p: [['txid', 'Transaction ID']], h: 'Shows everything about one Omni transaction: type, sender, receiver, amount, and whether it is valid (and if not, why).' },
  { k: 'addr', t: 'Look up an address (all balances)', m: 'omni_getallbalancesforaddress', p: [['addr', 'Address']], h: 'Lists all Omni tokens an address holds, with available, reserved (e.g. in DEx offers) and frozen amounts.' },
  { k: 'decode', t: 'Decode a raw transaction', m: 'omni_decodetransaction', p: [['hex', 'Raw transaction (hex)']], h: 'Reads a raw, not yet sent transaction (hex) and shows what it would do as an Omni transaction – useful to check something before broadcasting.' },
  { k: 'payload', t: 'Show the payload of a transaction', m: 'omni_getpayload', p: [['txid', 'Transaction ID']], h: 'Shows the raw Omni payload (the hidden data part) of a transaction in hex.' },
  { k: 'sto', t: 'Send-to-owners recipients', m: 'omni_getsto', p: [['txid', 'Transaction ID'], ['str', 'Recipient filter (* = all)', '*']], h: 'Lists who received how much from a send-to-owners transaction. Filter by address or use * for all.' },
  { k: 'props', t: 'All properties', m: 'omni_listproperties', p: [], h: 'Lists every token (property) that exists on Litecoin testnet, with its ID and name.' },
  { k: 'crowds', t: 'Active crowdsales', m: 'omni_getactivecrowdsales', p: [], h: 'Lists all crowdsales that are still running, with price and deadline.' },
  { k: 'nftdata', t: 'NFT data', m: 'omni_getnonfungibletokendata', p: [['int', 'Property ID'], ['optint', 'First token (optional)'], ['optint', 'Last token (optional)']], h: 'Shows owner, issuer data and holder data of the NFTs of a property – all or only a range of token numbers.' },
  { k: 'pending', t: 'Unconfirmed Omni transactions', m: 'omni_listpendingtransactions', p: [['optstr', 'Address filter (optional)', '']], h: 'Lists Omni transactions that were sent but are not yet in a block. Optionally only those of one address.' },
  { k: 'info', t: 'Omni state info', m: 'omni_getinfo', p: [], h: 'Shows the state of the Omni layer: version, current block, last transactions, alerts.' },
  { k: 'bhash', t: 'Balances hash of a property', m: 'omni_getbalanceshash', p: [['int', 'Property ID']], h: 'A checksum over all balances of one property at the current block. Two nodes with the same hash agree on all balances.' },
  { k: 'hash', t: 'Consensus hash', m: 'omni_getcurrentconsensushash', p: [], h: 'A checksum over the whole Omni state at the current block – used to check that two nodes (e.g. ours and OmniLite) agree completely.' },
  { k: 'act', t: 'Feature activations', m: 'omni_getactivations', p: [], h: 'Lists which Omni features are enabled and from which block on (e.g. NFTs, freezing).' },
  { k: 'block', t: 'Omni transactions in a block', m: 'omni_listblocktransactions', p: [['int', 'Block height']], h: 'Lists the IDs of all Omni transactions in one block.' },
  { k: 'blocks', t: 'Omni transactions in a block range', m: 'omni_listblockstransactions', p: [['int', 'First block'], ['int', 'Last block']], h: 'Lists the IDs of all Omni transactions in a range of blocks.' },
];

function drawTools(body) {
  const tool = TOOLS.find((x) => x.k === st.tool) || TOOLS[0];
  body.innerHTML = `<label for="otool">Tool</label><select id="otool">${TOOLS.map((x) => `<option value="${x.k}"${x.k === tool.k ? ' selected' : ''}>${e(x.t)}</option>`).join('')}</select>${tool.h ? `<p class="ohelp">${e(tool.h)}</p>` : ''}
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
