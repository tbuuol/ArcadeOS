// Atomic Swaps – HTLC zwischen tARC, tLTC, tBTC, Kotia (eigene Knoten) und Pepecoin (geliehen) (Plan v3,
// /state/log/swap-plan-2026-12-08.md). Die Box haelt nie Schluessel oder Muenzen: sie baut Transaktionen, der Browser
// rechnet Skript, Adresse, Betraege, Ausgaben und Zeitsperren SELBST nach und signiert erst dann.
//
// Schluessel je Swap aus den 12 Woertern (nichts im Browser-Speicher, Neuladen = gesperrt):
//   m/24946'/1'/idx'  mit idx = die ersten 31 Bit von sha256(label)
//   Maker: label "maker:<x>:<n>:<y>:<m>:<dmin>:<exp>" (alles steht im Angebot auf der Kette -> wiederherstellbar)
//   Taker: label "taker:<offer txid>";  Secret S = HMAC-SHA256(Taker-Schluessel, offer txid), H = sha256(S)
// Der Taker sperrt zuerst und haelt deshalb das Secret. Texte der Seite auf Englisch (Nutzer 2026-12-08).
import * as C from './crypto.js?v=15';
import * as W from './wallet.js?v=11';

let X = null;          // Hilfen aus app.js (setup)
let ov = null;         // letzte Antwort von /api/swaps
let maskTab = 'how';
let timer = null;
const ACC = 'arctest';
const SEQ = 0xfffffffe;

export function setup(ctx) { X = ctx; }

// ------------------------------------------------------------------ Bytes, Hashes
const enc = new TextEncoder();
const hex = (b) => C.bytesToHex(b);
const unhex = (h) => C.hexToBytes(h);
const cat = (...a) => C.concatBytes(...a);
const u32 = (n) => { const b = new Uint8Array(4); new DataView(b.buffer).setUint32(0, n >>> 0, true); return b; };
const u64 = (n) => { const b = new Uint8Array(8); new DataView(b.buffer).setBigUint64(0, BigInt(n), true); return b; };
const varint = (n) => (n < 0xfd ? Uint8Array.of(n) : n <= 0xffff ? Uint8Array.of(0xfd, n & 0xff, n >> 8) : cat(Uint8Array.of(0xfe), u32(n)));
const dsha = (b) => C.sha256(C.sha256(b));
function hmac(key, msg) {
  let k = key.length > 64 ? C.sha256(key) : key;
  const pad = new Uint8Array(64); pad.set(k);
  const ip = pad.map((x) => x ^ 0x36), op = pad.map((x) => x ^ 0x5c);
  return C.sha256(cat(op, C.sha256(cat(ip, msg))));
}
function pushData(d) {
  if (d.length === 0) return Uint8Array.of(0);
  if (d.length <= 75) return cat(Uint8Array.of(d.length), d);
  if (d.length <= 255) return cat(Uint8Array.of(0x4c, d.length), d);
  return cat(Uint8Array.of(0x4d, d.length & 0xff, d.length >> 8), d);
}
function scriptnum(n) {
  const v = [];
  let x = n;
  while (x > 0) { v.push(x & 0xff); x = Math.floor(x / 256); }
  if (v.length && (v[v.length - 1] & 0x80)) v.push(0);
  return Uint8Array.from(v);
}

// ------------------------------------------------------------------ HTLC (wie admin/src/swaps.rs htlc_script)
// OP_IF OP_SIZE 32 OP_EQUALVERIFY OP_SHA256 <H> OP_EQUALVERIFY <recv> OP_ELSE <T> OP_CLTV OP_DROP <refund> OP_ENDIF OP_CHECKSIG
export function htlcScript(H, recv, refund, t) {
  const lock = t >= 1 && t <= 16 ? Uint8Array.of(0x50 + t) : pushData(scriptnum(t));
  return cat(Uint8Array.of(0x63, 0x82, 0x01, 0x20, 0x88, 0xa8), pushData(H), Uint8Array.of(0x88), pushData(recv), Uint8Array.of(0x67),
    lock, Uint8Array.of(0xb1, 0x75), pushData(refund), Uint8Array.of(0x68, 0xac));
}
const segwit = (net) => net === 'ltctest' || net === 'btctest';
const TIMED = (net) => net === 'kot';   // Kotia: jede Transaktion traegt eine Zeit, auch im Signatur-Hash
export function outScript(net, script) {
  return segwit(net) ? cat(Uint8Array.of(0x00, 0x20), C.sha256(script)) : cat(Uint8Array.of(0xa9, 0x14), C.hash160(script), Uint8Array.of(0x87));
}
function b58check(version, payload) {
  const v = cat(Uint8Array.of(version), payload);
  const all = cat(v, dsha(v).subarray(0, 4));
  const A = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
  let n = 0n;
  for (const b of all) n = n * 256n + BigInt(b);
  let s = '';
  while (n > 0n) { s = A[Number(n % 58n)] + s; n /= 58n; }
  for (const b of all) { if (b !== 0) break; s = `1${s}`; }
  return s;
}
function htlcAddress(net, script) {
  const c = params(net);
  return segwit(net) ? W.segwitAddress(c.hrp, 0, C.sha256(script)) : b58check(c.p2sh, C.hash160(script));
}
const params = (net) => {
  const c = (X.chainParams()?.chains || []).find((x) => x.chain === net);
  if (!c) throw new Error(`No parameters for ${net} yet – reload the page.`);
  return c;
};

// Signatur-Hash SIGHASH_ALL der einen Eingabe: Legacy (P2SH, scriptCode = HTLC-Skript) bzw. BIP143 (P2WSH)
const outputsBytes = (tx) => cat(...tx.outputs.map((o) => { const s = unhex(o.script); return cat(u64(o.value), varint(s.length), s); }));
const outpoint = (i) => cat(unhex(i.txid).reverse(), u32(i.vout));
export function sighash(tx, script, seg) {
  const i = tx.inputs[0];
  if (!seg) {
    return dsha(cat(u32(tx.version), tx.time != null ? u32(tx.time) : new Uint8Array(0), varint(1), outpoint(i), varint(script.length), script, u32(i.sequence),
      varint(tx.outputs.length), outputsBytes(tx), u32(tx.locktime), u32(1)));
  }
  return dsha(cat(u32(tx.version), dsha(outpoint(i)), dsha(u32(i.sequence)), outpoint(i), varint(script.length), script,
    u64(i.amount), u32(i.sequence), dsha(outputsBytes(tx)), u32(tx.locktime), u32(1)));
}
function signHash(h, priv) {
  const sig = C.secp256k1.sign(h, priv, { prehash: false, format: 'der', lowS: true });
  return hex(cat(sig, Uint8Array.of(1)));
}

// ------------------------------------------------------------------ Schluessel je Swap
let seedCache = null;
function seed() {
  const words = X.acct()?.words;
  if (!words) throw new Error('Unlock your wallet first.');
  if (!seedCache || seedCache.words !== words) seedCache = { words, seed: C.mnemonicToSeed(C.normalizeWords(words)) };
  return seedCache.seed;
}
function swapKey(label) {
  const h = C.sha256(enc.encode(label));
  const idx = ((h[0] << 24) | (h[1] << 16) | (h[2] << 8) | h[3]) & 0x7fffffff;
  const k = C.HDKey.fromMasterSeed(seed()).derive(`m/24946'/1'/${idx}'`);
  return { priv: k.privateKey, pub: k.publicKey, pubHex: hex(k.publicKey) };
}
const makerLabel = (x, n, y, m, dmin, exp) => `maker:${x}:${n}:${y}:${m}:${dmin}:${exp}`;
const makerKey = (s) => swapKey(makerLabel(s.x, s.n, s.y, s.m, s.dmin, s.exp));
const takerKey = (id) => swapKey(`taker:${id}`);
const secretOf = (k, id) => hmac(k.priv, unhex(id));

// ------------------------------------------------------------------ Betraege, Zeiten
function toSats(s) {
  const t = String(s || '').trim().replace(',', '.');
  if (!/^\d{0,10}(\.\d{0,8})?$/.test(t) || !/\d/.test(t)) return null;
  const [w, f = ''] = t.split('.');
  return Number(BigInt(w || '0') * 100000000n + BigInt((f + '00000000').slice(0, 8)));
}
const coins = (sats) => (Number(sats || 0) / 1e8).toLocaleString('en-US', { maximumFractionDigits: 8 });
function dur(secs) {
  secs = Math.max(0, Math.round(Number(secs) || 0));
  const d = Math.floor(secs / 86400), h = Math.floor((secs % 86400) / 3600), m = Math.floor((secs % 3600) / 60);
  return d ? `${d} d ${h} h` : h ? `${h} h ${m} min` : `${m} min`;
}
const chainOf = (net) => (ov?.chains || []).find((c) => c.chain === net) || { chain: net, name: net, unit: net, spacing: 150, confs: 3 };
const blocksFor = (net, secs) => Math.ceil((secs * 5) / 4 / chainOf(net).spacing);
const tB = (d) => (2 * d + 2) * 3600;
const tA = (d) => d * 3600;
const margin = (d) => Math.max(4 * 3600, d * 1800);
function heightOf(net) {
  const h = chainOf(net).height;
  if (h == null) throw new Error(`The box does not know the height of ${chainOf(net).name} yet – try again in a minute.`);
  return h;
}

// ------------------------------------------------------------------ eigene Adressen
// Auszahlungen: Native SegWit auf tLTC/tBTC, sonst Legacy (auf ARCADE die Konto-Adresse)
function payTo(net) {
  const c = params(net);
  const type = segwit(net) && c.segwit && c.hrp ? 'native' : 'legacy';
  const key = W.keyFor(X.acct().words, c, type);
  const address = W.addressOf(c, type, key);
  const script = type === 'native' ? cat(Uint8Array.of(0x00, 0x14), key.h160) : cat(Uint8Array.of(0x76, 0xa9, 0x14), key.h160, Uint8Array.of(0x88, 0xac));
  return { address, script: hex(script) };
}
// Woher eine Sperre bezahlt wird: die eigene Adresse auf der Kette mit dem meisten bestaetigten Guthaben
function payFrom(net, need) {
  const w = (X.wallets()?.wallets || []).find((x) => x.chain === net);
  const c = params(net);
  const list = (w?.addresses || []).filter((a) => W.typesOf(c).includes(a.type)).sort((a, b) => (b.confirmed || 0) - (a.confirmed || 0));
  const a = list[0];
  if (!a || (a.confirmed || 0) < need) throw new Error(`Not enough confirmed coins on ${chainOf(net).name}: you need ${coins(need)} ${chainOf(net).unit} plus the fee on one address.`);
  const key = W.keyFor(X.acct().words, c, a.type);
  if (W.addressOf(c, a.type, key) !== a.address) throw new Error('An address does not match your words – nothing signed.');
  return { address: a.address, type: a.type, key };
}

// ------------------------------------------------------------------ Pruefungen vor dem Signieren
function checkLock(r, net, script, value, fromScript) {
  const l = r.lock;
  if (l.chain !== net) throw new Error('The lock is on the wrong chain – nothing signed.');
  if (l.script !== hex(script)) throw new Error('The lock script is not the one your browser computed – nothing signed.');
  if (l.address !== htlcAddress(net, script)) throw new Error('The swap address does not match the script – nothing signed.');
  if (Number(l.value) !== value) throw new Error('The locked amount is not the agreed one – nothing signed.');
  const out = hex(outScript(net, script));
  const outs = r.tx.outputs;
  if (outs.filter((o) => o.script === out).length !== 1 || outs.find((o) => o.script === out).value !== value) throw new Error('The transaction does not lock exactly the agreed amount – nothing signed.');
  if (outs.some((o) => o.script !== out && o.script !== fromScript)) throw new Error('The transaction pays somewhere else – nothing signed.');
}
function checkSpend(r, lock, script, pay, refund) {
  const tx = r.tx, i = tx.inputs?.[0], net = lock.net || lock.chain;
  const fee = chainOf(net).fee;
  if (tx.inputs.length !== 1 || i.txid !== lock.txid || Number(i.vout) !== Number(lock.vout) || Number(i.amount) !== Number(lock.value)) throw new Error('The transaction does not spend the swap lock – nothing signed.');
  if (i.script !== hex(script) || lock.script !== hex(script)) throw new Error('The lock script is not the one your browser computed – nothing signed.');
  if (Number(i.sequence) !== SEQ) throw new Error('Unexpected sequence – nothing signed.');
  if (tx.outputs.length !== 1 || tx.outputs[0].script !== pay.script) throw new Error('The transaction does not pay to your own address – nothing signed.');
  if (tx.outputs[0].value !== Number(lock.value) - fee) throw new Error('The fee is not the announced one – nothing signed.');
  if (Number(tx.locktime) !== (refund ? Number(lock.t) : 0)) throw new Error('The time lock of the transaction is wrong – nothing signed.');
  if (Number(tx.version) !== (segwit(net) ? 2 : 1)) throw new Error('Unexpected transaction version – nothing signed.');
  if (TIMED(net) ? !(Math.abs(Number(tx.time) - Date.now() / 1000) < 3600) : tx.time != null) throw new Error('Unexpected transaction time – nothing signed (is your clock right?).');
}

// eine Sperre bauen (Gebuehr wie beim Senden: messen, dann genau bezahlen) und pruefen. scriptFor(t) prueft die
// Zeitsperre, die die Box nennt, und rechnet daraus das Skript selbst. -> {r, hex(), fee}
async function buildLock(body, net, scriptFor, value) {
  if (net === ACC) {
    const r = await X.api('/api/swaps/lock', body);
    const own = r.tx.inputs[0].script;
    if (r.tx.inputs.some((x) => x.script !== own)) throw new Error('An input is not from your account – nothing signed.');
    checkLock(r, net, scriptFor(Number(r.lock.t)), value, own);
    return { r, hex: () => C.signTx(r.tx, X.acct()), fee: r.tx.fee };
  }
  const from = payFrom(net, value);
  const h = await X.api(`/api/feehint?chain=${encodeURIComponent(net)}`).catch(() => ({ min: 1 }));
  const rate = Math.max(h.min || 1, chainOf(net).rate || 0);   // Pepecoin: die empfohlene Gebuehr, nicht nur die Mindestgebuehr
  let fee = 0, r, signed;
  for (let k = 0; k < 5; k++) {
    r = await X.api('/api/swaps/lock', { ...body, from: from.address, fee });
    signed = W.signMeasured(r.tx, from.key, r.kind);
    const want = Math.ceil(signed.vsize * rate) + 1;
    if (fee >= want) break;
    fee = want;
  }
  const fromScript = r.tx.inputs[0].script;
  if (r.tx.inputs.some((x) => x.script !== fromScript)) throw new Error('An input is not from your address – nothing signed.');
  checkLock(r, net, scriptFor(Number(r.lock.t)), value, fromScript);
  return { r, hex: () => signed.hex, fee: r.tx.fee };
}

async function sendArcade(r, what) {
  if (r.tx.chain !== ACC) throw new Error('The transaction is not on ARCADE – nothing sent.');
  const own = r.tx.inputs[0].script;
  if (r.tx.outputs.some((o) => o.script !== own && o.value !== 0)) throw new Error(`The ${what} pays somewhere else – nothing sent.`);
  return X.api('/api/send', { offer: r.offer, hex: C.signTx(r.tx, X.acct()) });
}

// eine Ausgabe der Sperre vorab (bzw. beim Abholen sofort) signieren
async function presign(s, kind, key) {
  const id = s.id, H = unhex(s.H);
  const pm = unhex(s.pub_maker), pt = unhex(s.pub_taker);
  const plan = {
    refund_a: { lock: s.locks.a, recv: pt, refund: pm, pay: s.x, refund_: true },
    redeem_a: { lock: s.locks.b, recv: pm, refund: pt, pay: s.y, refund_: false },
    refund_b: { lock: s.locks.b, recv: pm, refund: pt, pay: s.y, refund_: true },
    redeem_b: { lock: s.locks.a, recv: pt, refund: pm, pay: s.x, refund_: false },
  }[kind];
  if (!plan.lock) throw new Error('That lock does not exist yet.');
  // refund_a / redeem_a signiert der Maker, refund_b / redeem_b der Taker
  if (hex(key.pub) !== hex(kind.endsWith('_a') ? pm : pt)) throw new Error('This swap key does not come from your words – nothing signed.');
  const net = plan.lock.chain;
  const script = htlcScript(H, plan.recv, plan.refund, Number(plan.lock.t));
  const pay = payTo(net);
  const r = await X.api('/api/swaps/spendtx', { offer: id, kind, to: pay.address });
  const lock = { ...r.lock, net: r.lock.net || net };
  checkSpend(r, lock, script, pay, plan.refund_);
  const sig = signHash(sighash(r.tx, script, segwit(net)), key.priv);
  const body = { offer: id, kind, sig };
  if (kind === 'redeem_b') {
    const S = secretOf(key, id);
    if (hex(C.sha256(S)) !== s.H) throw new Error('Your secret does not match this swap.');
    body.secret = hex(S);
  }
  return X.api('/api/swaps/sign', body);
}

// ------------------------------------------------------------------ Push (Benachrichtigungen)
const b64u = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((s.length + 3) % 4)), (c) => c.charCodeAt(0));
const pushable = () => 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;
async function subscribe(ask) {
  if (!pushable()) throw new Error('This browser cannot receive notifications.');
  if (!ov?.vapid) throw new Error('The box has no push key yet.');
  if (ask && Notification.permission !== 'granted' && await Notification.requestPermission() !== 'granted') throw new Error('Notifications were not allowed – a swap needs them.');
  if (Notification.permission !== 'granted') return false;
  const reg = await navigator.serviceWorker.register('/sw.js?v=1', { scope: '/' });
  await navigator.serviceWorker.ready;
  let sub = await reg.pushManager.getSubscription();
  const key = b64u(ov.vapid);
  if (sub && sub.options?.applicationServerKey && hex(new Uint8Array(sub.options.applicationServerKey)) !== hex(key)) { await sub.unsubscribe(); sub = null; }
  if (!sub) sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
  await X.api('/api/swaps/push', sub.toJSON());
  return true;
}
// nach dem Anmelden still erneuern (die Box kennt das Abo dann sicher)
let pushChecked = false;
async function renewPush() {
  if (pushChecked || !pushable() || Notification.permission !== 'granted') return;
  pushChecked = true;
  try { await subscribe(false); } catch { /* egal */ }
}

// ------------------------------------------------------------------ Daten
export async function load() {
  ov = await X.api('/api/swaps');
  renewPush();
  return ov;
}

// ------------------------------------------------------------------ Account-Box: Knopf + laufende Swaps
const STEP = {
  1: 'Offer open',
  2: 'Taker locked – waiting for the maker to lock',
  3: 'Both locked – the taker collects',
  4: 'Secret revealed – the maker collects',
  5: 'Finished',
};
const NEXT = {
  lock: ['Lock my side now', 'lock'],
  redeem: ['Collect my coins', 'redeem'],
  presign: ['Sign the safety transactions', 'presign'],
  take: ['Write the acceptance to ARCADE', 'take'],
  wait_b: ['Waiting for confirmations of the taker’s lock …'],
  wait_a: ['Waiting for confirmations of the maker’s lock …'],
  too_late: ['Too late for this step – the coins go back to their owners after the time lock.'],
};
const shown = (s) => s.active || ['lock', 'redeem', 'presign', 'take'].includes(s.next);

export async function accountSection(el) {
  if (!el) return;
  try { await load(); } catch (e) { el.innerHTML = ''; return; }
  if (!ov.enabled) { el.innerHTML = ''; return; }
  const live = (ov.mine || []).filter(shown);
  el.innerHTML = `<div class="swapsec"><button type="button" class="alt" id="swapopen">Atomic swap</button>
    ${live.map(card).join('')}</div>`;
  el.querySelector('#swapopen').onclick = () => openMask();
  el.querySelectorAll('[data-act]').forEach((b) => { b.onclick = () => act(b, b.dataset.id, b.dataset.act); });
  clearInterval(timer);
  if (live.length) timer = setInterval(() => { if (document.visibilityState === 'visible' && document.body.contains(el) && !X.busy()) accountSection(el); }, 30000);
}

function lockRow(label, l) {
  if (!l) return '';
  const sealed = l.state === 'locked' || l.state === 'pending';
  const st = { pending: 'sent, waiting for the first block', locked: 'sealed', spent: 'collected', refunded: 'refunded' }[l.state] || l.state;
  return `<div class="kv small"><b>${X.esc(label)}</b><span>${X.esc(l.name)}</span>
    <b>Swap address</b><span class="mono brk">${X.esc(l.address)}</span>
    <b>Sealed</b><span>${sealed ? 'yes' : 'no'} · ${X.esc(st)}</span>
    <b>Amount</b><span>${X.esc(l.amount)} ${X.esc(l.unit)}</span>
    <b>Confirmations</b><span>${l.confs ?? 0} of ${l.need_confs}</span>
    ${sealed ? `<b>Time left</b><span>${dur(l.secs_left)} (block ${l.t})</span>` : ''}</div>`;
}
function card(s) {
  const mine = s.role === 'maker' ? 'a' : 'b', theirs = mine === 'a' ? 'b' : 'a';
  const nx = NEXT[s.next];
  return `<div class="swapcard" id="sw-${X.esc(s.id)}">
    <p class="small"><b>Swap with ${X.esc(s.with)}</b> · you give ${X.esc(s.give.amount)} ${X.esc(s.give.unit)}, you get ${X.esc(s.get.amount)} ${X.esc(s.get.unit)}</p>
    <p class="muted small">Step ${s.step} of 5: ${X.esc(STEP[s.step] || '')}</p>
    ${lockRow('Your lock', s.locks[mine])}${lockRow('Their lock', s.locks[theirs])}
    ${nx ? (nx[1] ? `<div class="row"><button type="button" data-id="${X.esc(s.id)}" data-act="${nx[1]}">${X.esc(nx[0])}</button></div>` : `<p class="muted small">${X.esc(nx[0])}</p>`) : ''}</div>`;
}

async function act(btn, id, what) {
  const box = btn.closest('.box') || btn.closest('.swapcard');
  const s = (ov.mine || []).find((x) => x.id === id);
  if (!s) return;
  X.setBusy(true); btn.disabled = true;
  try {
    if (!await X.unlock(box, 'For the swap I need your password (it signs):')) return;
    if (what === 'lock') await lockA(box, s);
    else if (what === 'redeem') await redeem(box, s);
    else if (what === 'presign') await presignAll(box, s);
    else if (what === 'cancel') await cancel(box, s);
    else if (what === 'take') await takeAgain(box, s);
    X.msg(box, '', 'muted');
  } catch (e) { X.msg(box, e.message); X.toast(e.message, 'err'); } finally {
    X.setBusy(false); btn.disabled = false;
    const sec = document.getElementById('swapsec'); if (sec) accountSection(sec);
    if (document.getElementById('swapmask')) drawMask();
  }
}

async function presignAll(box, s) {
  if (s.role === 'maker') {
    const k = makerKey(s);
    if (hex(k.pub) !== s.pub_maker) throw new Error('This swap key does not come from your words.');
    if (s.locks.a && !s.presigned.refund_a) { X.msg(box, 'Signing your refund …', 'wait'); await presign(s, 'refund_a', k); }
    if (s.locks.b && !s.presigned.redeem_a) { X.msg(box, 'Signing your collection …', 'wait'); await presign(s, 'redeem_a', k); }
  } else {
    const k = takerKey(s.id);
    if (s.locks.b && !s.presigned.refund_b) { X.msg(box, 'Signing your refund …', 'wait'); await presign(s, 'refund_b', k); }
  }
  X.toast('Safety transactions signed – the box sends them at the right time.');
}

async function lockA(box, s) {
  const k = makerKey(s);
  if (hex(k.pub) !== s.pub_maker) throw new Error('This swap key does not come from your words.');
  await load();   // frische Hoehen: Pepecoin hat jede Minute einen Block
  const d = Number(s.d), net = s.x;
  const b = s.locks.b;
  const hy = heightOf(s.y), hx = heightOf(net);
  // die Regel selbst nachrechnen: bis T_B bleibt mindestens T_A + Abstand
  if ((Number(b.t) - hy) * chainOf(s.y).spacing < blocksFor(net, tA(d)) * chainOf(net).spacing + margin(d)) throw new Error('Too late: the taker’s lock would end too soon after yours.');
  X.msg(box, 'Building your lock …', 'wait');
  const H = unhex(s.H), pt = unhex(s.pub_taker);
  const scriptFor = (t) => {
    if (Math.abs(t - (hx + blocksFor(net, tA(d)))) > 3) throw new Error('The time lock the box proposes is not the agreed one – nothing signed.');
    return htlcScript(H, pt, k.pub, t);   // B holt mit S ab, A bekommt nach T_A zurueck
  };
  const built = await buildLock({ offer: s.id, side: 'a' }, net, scriptFor, s.n);
  const r = built.r;
  X.msg(box, '', 'muted');
  const okc = await X.confirmCard(box, `Lock ${coins(s.n)} ${chainOf(net).unit} for ${s.with}?`, [
    ['You give', `${s.give.amount} ${s.give.unit} (${chainOf(net).name})`], ['You get', `${s.get.amount} ${s.get.unit} (${chainOf(s.y).name})`],
    ['Swap address', r.lock.address], ['Refund from block', `${r.lock.t} (about ${dur(tA(d) * 1.25)})`],
    ['Lock fee', `${coins(built.fee)} ${chainOf(net).unit}`], ...realRow(net, s.y)], 'Lock');
  if (!okc) { X.msg(box, 'Cancelled – nothing locked.', 'muted'); return; }
  X.msg(box, 'Sending your lock …', 'wait');
  await X.api('/api/swaps/locksend', { offer: r.offer, hex: built.hex() });
  await load();
  const s2 = (ov.mine || []).find((x) => x.id === s.id);
  if (s2) await presignAll(box, s2);
  X.toast('Locked. The taker collects with the secret, then the box completes your side automatically.');
}

async function redeem(box, s) {
  const k = takerKey(s.id);
  if (hex(k.pub) !== s.pub_taker) throw new Error('This swap key does not come from your words.');
  X.msg(box, 'Collecting with your secret …', 'wait');
  const r = await presign(s, 'redeem_b', k);
  X.toast(`Collected (${String(r.txid).slice(0, 12)}…). The secret is public now – the maker’s side completes automatically.`);
}


async function takeAgain(box, s) {
  X.msg(box, 'Writing the acceptance to ARCADE …', 'wait');
  const tk = await X.api('/api/swaps/take', { offer: s.id });
  if (!await X.confirmCard(box, 'Write the acceptance to ARCADE?', [['Fee', `${coins(tk.tx.fee)} tARC (Testnet)`]], 'Write')) return;
  await sendArcade(tk, 'acceptance');
  X.toast('Acceptance sent – the maker gets a notification with the next block.');
}
async function cancel(box, s) {
  X.msg(box, 'Building the withdrawal …', 'wait');
  const r = await X.api('/api/swaps/cancel', { offer: s.id });
  if (!await X.confirmCard(box, 'Withdraw your swap offer?', [['Fee', `${coins(r.tx.fee)} tARC (Testnet)`]], 'Withdraw')) return;
  await sendArcade(r, 'withdrawal');
  X.toast('Offer withdrawn – gone with the next block.');
}

// ------------------------------------------------------------------ Maske (ueber der ganzen Seite)
export function openMask(tab) {
  if (tab) maskTab = tab;
  if (!document.getElementById('swapmask')) {
    const m = document.createElement('div');
    m.id = 'swapmask';
    m.setAttribute('role', 'dialog'); m.setAttribute('aria-modal', 'true'); m.setAttribute('aria-label', 'Atomic swap');
    document.body.appendChild(m);
    document.addEventListener('keydown', escClose);
  }
  drawMask();
}
function escClose(e) { if (e.key === 'Escape' && !document.querySelector('#swapmask .ask')) closeMask(); }
function closeMask() {
  document.getElementById('swapmask')?.remove();
  document.removeEventListener('keydown', escClose);
  const sec = document.getElementById('swapsec'); if (sec) accountSection(sec);
}

async function drawMask() {
  const m = document.getElementById('swapmask');
  if (!m) return;
  const tabs = [['how', 'How it works'], ['offers', 'Offers'], ['new', 'New offer']];
  m.innerHTML = `<div class="swapwin"><div class="swaphead"><h2>Atomic swap</h2>
      <button type="button" class="x" id="swapx" aria-label="Close">✕</button></div>
    <div class="tabs" id="swaptabs">${tabs.map(([k, t]) => `<button type="button" data-t="${k}" class="${k === maskTab ? 'on' : ''}">${t}</button>`).join('')}</div>
    <div class="swapbody box" id="swapbody"><p class="muted">Loading …</p></div></div>`;
  m.querySelector('#swapx').onclick = closeMask;
  m.querySelectorAll('#swaptabs button').forEach((b) => { b.onclick = () => { maskTab = b.dataset.t; drawMask(); }; });
  const body = m.querySelector('#swapbody');
  try { await load(); } catch (e) { body.innerHTML = `<p class="msg err">${X.esc(e.message)}</p>`; return; }
  if (!document.getElementById('swapmask')) return;
  if (!ov.enabled) { body.innerHTML = '<p class="muted">Atomic swaps are switched off on this arcade.</p>'; return; }
  if (maskTab === 'how') body.innerHTML = howText();
  else if (maskTab === 'offers') drawOffers(body);
  else drawNew(body);
}

function howText() {
  const lim = ov.limits || {};
  const ch = (ov.chains || []).map((c) => `${X.esc(c.name)} (${X.esc(c.unit)}, ${c.confs} confirmations${c.real ? ', <b>real coins</b>' : ''}${c.borrowed ? ', borrowed node' : ''})`).join(', ');
  const lent = (ov.chains || []).filter((c) => c.borrowed).map((c) => X.esc(c.name)).join(', ');
  return `<h3>What this is</h3>
  <p>An atomic swap trades coins of one chain for coins of another chain directly between two people – <b>without anyone in the middle holding the coins</b>. Either both sides get their coins, or both get their own back. Chains on this arcade: ${ch}. Coins of test networks are not real money; the others are – start with small amounts.</p>
  <h3>The idea: a lock with a secret and a clock</h3>
  <p>Each side puts its coins on a <b>swap address</b> (an HTLC – hash time locked contract). The coins there can leave in exactly two ways:</p>
  <ul><li><b>Collect:</b> the other side takes them, but only by showing a <b>secret S</b> whose fingerprint H = SHA-256(S) is written into the lock.</li>
  <li><b>Refund:</b> after a fixed block height (the time lock) the owner takes them back.</li></ul>
  <p>The taker of an offer creates the secret. Whoever collects first has to publish S on the chain – and with that S the other side can collect too. That is what makes it atomic.</p>
  <h3>Who does what</h3>
  <ol class="timeline">
    <li><b>Maker (A) posts an offer</b> on the ARCADE chain: “I give n of coin x for m of coin y”, a minimum time d<sub>min</sub> (${lim.dmin}–${lim.dmax} h) and how long the offer is valid (at most 7 days). One open offer per person for now. A needs an @name and notifications switched on.</li>
    <li><b>Taker (B) accepts</b> – the box first sends A a silent check notification; only if A’s browser answers within 30 seconds (or A is online right now) can B go on. In one step B picks the time d ≥ d<sub>min</sub>, <b>locks m of coin y</b> on a swap address for A (time lock T<sub>B</sub> ≈ 2·d + 2 hours), signs the refund in advance, and writes the acceptance to the ARCADE chain. B’s browser computes the secret S from B’s words; it never leaves the browser before B collects.</li>
    <li><b>A locks n of coin x</b> on a swap address for B (time lock T<sub>A</sub> ≈ d hours) after B’s lock has its confirmations – within 2 hours of the acceptance, otherwise the swap lapses and B gets a refund. A’s browser signs in advance: A’s refund, and A’s collection of B’s coins (still without S).</li>
    <li><b>B collects</b> A’s coins with S (at least one hour before T<sub>A</sub>). The box sees S.</li>
    <li><b>The box completes A’s side:</b> it inserts S into A’s pre-signed collection and sends it. If anything stops, the box sends the pre-signed refunds once the time locks run out.</li>
  </ol>
  <h3>Why the times are ordered this way</h3>
  <p>B locks first and holds the secret, so B’s lock must last longer: T<sub>B</sub> ends at least max(4 h, d/2) after T<sub>A</sub>. If B collects late, A still has hours left to collect. Every time lock gets 25 % extra blocks in case a chain is slow.</p>
  <h3>What the box can and cannot do</h3>
  <ul><li>It <b>never holds your keys or coins</b>. Each swap has its own key, derived from your 12 words (path m/24946'/1'/…); nothing is stored in this browser – reloading locks again.</li>
  <li>Your browser checks every transaction before signing: script, swap address, amount, outputs, fee and time lock. A signature only covers exactly those outputs – the box cannot redirect anything.</li>
  <li>The pre-signed transactions only let the box <i>send</i> what you already signed: your refund to your own address, your collection to your own address.</li></ul>
  ${lent ? `<h3>Borrowed chains</h3>
  <p>This arcade runs no node of its own for ${lent}: the blocks come from other arcades. The box does not take their word for it – it checks the work, the difficulty, the order and the age of every block itself and finds the locks in them. If nobody delivers fresh blocks, no new lock is possible on that chain, and collections and refunds have to wait until an arcade that shares it is reachable again.</p>` : ''}
  <h3>Reachable</h3>
  <p>Only offers of makers that are reachable show up: notifications are on and their arcade has seen them within the last ${Math.round((lim.reach_secs || 10800) / 3600)} hours. Notifications carry no amounts, addresses or names.</p>
  <h3>Costs</h3>
  <p>No fee for the arcade. You pay the normal network fees: the lock on your chain, the offer/acceptance on ARCADE (tARC), and the fee of the collection or refund, which is taken from the coins you receive.</p>`;
}

function pushLine() {
  if (ov.push) return '<p class="msg ok small">Notifications are on for this account.</p>';
  return `<p class="msg muted small">Notifications are off. A swap needs them – you must be reachable.</p>
    <div class="row"><button type="button" id="pushon">Turn on notifications</button></div>`;
}
function wirePush(body) {
  const b = body.querySelector('#pushon');
  if (!b) return;
  b.onclick = async () => {
    b.disabled = true;
    try { await subscribe(true); X.toast('Notifications are on.'); drawMask(); } catch (e) { X.msg(body, e.message); b.disabled = false; }
  };
}

function drawOffers(body) {
  const list = ov.offers || [];
  const row = (o) => `<div class="swapoffer"><p><b>${X.esc(o.give.amount)} ${X.esc(o.give.unit)}</b> for <b>${X.esc(o.get.amount)} ${X.esc(o.get.unit)}</b>
      <span class="muted small">· ${X.esc(o.maker || 'unnamed')}${o.online ? ' · online now' : ''} · min. ${o.dmin} h · valid ${dur(o.exp_secs)}</span></p>
      <div class="row">${o.mine ? `<button type="button" class="alt" data-w="${X.esc(o.id)}">Withdraw</button>` : `<button type="button" data-k="${X.esc(o.id)}">Take</button>`}</div>
      <div class="takecard" id="tk-${X.esc(o.id)}"></div></div>`;
  body.innerHTML = `${pushLine()}<h3>Offers of reachable makers</h3>
    ${list.length ? list.map(row).join('') : '<p class="muted">No offers right now. Post one under “New offer”.</p>'}`;
  wirePush(body);
  body.querySelectorAll('[data-k]').forEach((b) => { b.onclick = () => takeCard(body, list.find((o) => o.id === b.dataset.k)); });
  body.querySelectorAll('[data-w]').forEach((b) => {
    b.onclick = async () => {
      X.setBusy(true); b.disabled = true;
      try {
        if (!await X.unlock(body)) return;
        await cancel(body, { id: b.dataset.w });
        X.msg(body, '', 'muted');
      } catch (e) { X.msg(body, e.message); } finally { X.setBusy(false); b.disabled = false; }
    };
  });
}

function takeCard(body, o) {
  const el = body.querySelector(`#tk-${CSS.escape(o.id)}`);
  const lim = ov.limits;
  const opts = [];
  for (let h = o.dmin; h <= lim.dmax; h++) opts.push(`<option value="${h}">${h} h</option>`);
  const gx = chainOf(o.give.chain), gy = chainOf(o.get.chain);
  const show = () => {
    const d = Number(el.querySelector('#tkd').value);
    el.querySelector('#tkinfo').innerHTML = `You lock <b>${X.esc(o.get.amount)} ${X.esc(o.get.unit)}</b> on ${X.esc(gy.name)} for about ${dur(tB(d) * 1.25)} at most.
      You receive <b>${X.esc(o.give.amount)} ${X.esc(o.give.unit)}</b> minus ${coins(gx.fee)} ${X.esc(gx.unit)} collection fee.
      The maker has 2 hours to lock their side, then about ${dur(tA(d) * 1.25)} for you to collect.
      Fees: your lock on ${X.esc(gy.name)} (shown before signing) and about ${X.esc(ov.tarc_fees)} tARC for the acceptance on ARCADE.`;
  };
  el.innerHTML = `<label>Time d (hours, at least the maker’s ${o.dmin})</label><select id="tkd">${opts.join('')}</select>
    <p class="small" id="tkinfo"></p><div class="row"><button type="button" id="tkgo">Accept and lock</button><button type="button" class="alt" id="tkno">Cancel</button></div>`;
  el.querySelector('#tkd').onchange = show; show();
  el.querySelector('#tkno').onclick = () => { el.innerHTML = ''; };
  el.querySelector('#tkgo').onclick = async () => {
    const btn = el.querySelector('#tkgo');
    X.setBusy(true); btn.disabled = true;
    try {
      await take(el, o, Number(el.querySelector('#tkd').value));
    } catch (e) { X.msg(el, e.message); X.toast(e.message, 'err'); } finally { X.setBusy(false); if (btn.isConnected) btn.disabled = false; }
  };
}

async function take(el, o, d) {
  if (!ov.push) throw new Error('Turn on notifications first: a swap needs you to be reachable.');
  if (!await X.unlock(el, 'To take the offer I need your password (it signs):')) return;
  const net = o.get.chain, value = o.get.value;
  const k = takerKey(o.id);
  const S = secretOf(k, o.id), H = C.sha256(S);
  // 1. ist der Maker erreichbar? (stille Benachrichtigung, Antwort des Service Workers)
  X.msg(el, 'Asking the maker’s browser …', 'wait');
  const p = await X.api('/api/swaps/probe', { offer: o.id });
  let ok = p.online;
  for (let i = 0; i < 15 && !ok; i++) {
    await new Promise((r) => setTimeout(r, 2000));
    ok = (await X.api(`/api/swaps/probe?id=${encodeURIComponent(p.id)}`)).acked;
  }
  if (!ok) throw new Error('The maker did not answer within 30 seconds – they are not reachable right now. Nothing was locked.');
  // 2. Sperre bauen und selbst pruefen
  X.msg(el, 'Building your lock …', 'wait');
  await load();   // frische Hoehen: Pepecoin hat jede Minute einen Block
  const hy = heightOf(net);
  const scriptFor = (t) => {
    if (Math.abs(t - (hy + blocksFor(net, tB(d)))) > 3) throw new Error('The time lock the box proposes is not the agreed one – nothing signed.');
    return htlcScript(H, unhex(o.pub), k.pub, t);   // A holt mit S ab, B bekommt nach T_B zurueck
  };
  const built = await buildLock({ offer: o.id, side: 'b', d, pub: k.pubHex, h: hex(H) }, net, scriptFor, value);
  const r = built.r;
  X.msg(el, '', 'muted');
  const okc = await X.confirmCard(el, `Lock ${coins(value)} ${chainOf(net).unit} and take the offer?`, [
    ['You give', `${o.get.amount} ${o.get.unit} (${chainOf(net).name})`], ['You get', `${o.give.amount} ${o.give.unit} (${chainOf(o.give.chain).name})`],
    ['Swap address', r.lock.address], ['Refund from block', `${r.lock.t} (about ${dur(tB(d) * 1.25)})`], ['Time d', `${d} h`],
    ['Lock fee', `${coins(built.fee)} ${chainOf(net).unit}`], ['Acceptance fee', `about ${ov.tarc_fees} tARC`], ...realRow(net, o.give.chain)], 'Lock and take');
  if (!okc) { X.msg(el, 'Cancelled – nothing locked.', 'muted'); return; }
  // 3. senden, Refund vorab signieren, Annahme auf ARCADE
  X.msg(el, 'Sending your lock …', 'wait');
  await X.api('/api/swaps/locksend', { offer: r.offer, hex: built.hex() });
  await load();
  const s = (ov.mine || []).find((x) => x.id === o.id);
  if (s) { X.msg(el, 'Signing your refund …', 'wait'); await presign(s, 'refund_b', k); }
  X.msg(el, 'Writing the acceptance to ARCADE …', 'wait');
  const tk = await X.api('/api/swaps/take', { offer: o.id });
  await sendArcade(tk, 'acceptance');
  X.msg(el, '', 'muted');
  X.toast('Locked and taken. The maker has up to 2 hours to lock – you get a notification. Your refund is signed in case they do not.');
  closeMask();
}

function drawNew(body) {
  const ch = ov.chains || [];
  const sel = (id, def) => `<select id="${id}">${ch.map((c) => `<option value="${X.esc(c.chain)}"${c.chain === def ? ' selected' : ''}>${X.esc(c.name)} (${X.esc(c.unit)}${c.real ? ', real coins' : ''})</option>`).join('')}</select>`;
  if (ov.open_offer) {
    body.innerHTML = `${pushLine()}<p class="muted">You already have an open offer (one at a time for now). Withdraw it under “Offers” to post a new one.</p>`;
    wirePush(body);
    return;
  }
  body.innerHTML = `${pushLine()}<div class="swapform">
    <label>You give</label><div class="row2">${sel('nwx', 'arctest')}<input id="nwn" inputmode="decimal" placeholder="amount"></div>
    <label>You get</label><div class="row2">${sel('nwy', 'ltctest')}<input id="nwm" inputmode="decimal" placeholder="amount"></div>
    <label>Minimum time d<sub>min</sub> (hours, ${ov.limits.dmin}–${ov.limits.dmax})</label><input id="nwd" inputmode="numeric" value="6">
    <label>Offer valid for (hours, at most 168)</label><input id="nwv" inputmode="numeric" value="24">
    <p class="muted small">The taker picks a time d ≥ d<sub>min</sub>: your coins are locked up to about d hours plus 25 %, the taker’s about 2·d + 2 hours. Writing the offer costs a small tARC fee, so does withdrawing it.</p>
    <div class="row"><button type="button" id="nwgo">Post offer</button></div></div>`;
  wirePush(body);
  body.querySelector('#nwgo').onclick = async () => {
    const btn = body.querySelector('#nwgo');
    X.setBusy(true); btn.disabled = true;
    try { await postOffer(body); } catch (e) { X.msg(body, e.message); X.toast(e.message, 'err'); } finally { X.setBusy(false); if (btn.isConnected) btn.disabled = false; }
  };
}

// Warnzeile der Bestaetigung: echte Coins, und echte gegen Test-Coins (give: was ICH gebe)
function realRow(give, get) {
  const a = chainOf(give).real, b = chainOf(get).real;
  if (a && !b) return [['Warning', `You give REAL coins (${chainOf(give).unit}) and get test coins without value (${chainOf(get).unit}).`]];
  if (a || b) return [['Real coins', [give, get].filter((n) => chainOf(n).real).map((n) => chainOf(n).unit).join(' and ')]];
  return [];
}

async function postOffer(body) {
  const x = body.querySelector('#nwx').value, y = body.querySelector('#nwy').value;
  const na = body.querySelector('#nwn').value.trim(), ma = body.querySelector('#nwm').value.trim();
  const n = toSats(na), m = toSats(ma);
  const dmin = Number(body.querySelector('#nwd').value), hours = Number(body.querySelector('#nwv').value);
  if (x === y) throw new Error('Pick two different chains.');
  if (!n || !m) throw new Error('Please enter both amounts (with a dot, at most 8 decimal places).');
  if (!(dmin >= ov.limits.dmin && dmin <= ov.limits.dmax && Number.isInteger(dmin))) throw new Error(`The minimum time must be a whole number of hours from ${ov.limits.dmin} to ${ov.limits.dmax}.`);
  if (!(hours >= 1 && hours <= 168 && Number.isInteger(hours))) throw new Error('Validity: 1 to 168 whole hours.');
  if (!ov.push) throw new Error('Turn on notifications first: a swap needs you to be reachable.');
  if (!await X.unlock(body, 'To post the offer I need your password (it signs):')) return;
  const exp = Number(ov.arc_height) + Math.ceil((hours * 3600) / 150);
  const k = swapKey(makerLabel(x, n, y, m, dmin, exp));
  X.msg(body, 'Building the offer …', 'wait');
  const r = await X.api('/api/swaps/offer', { give: { chain: x, amount: na.replace(',', '.') }, get: { chain: y, amount: ma.replace(',', '.') }, dmin, valid_hours: hours, exp, pub: k.pubHex });
  X.msg(body, '', 'muted');
  const okc = await X.confirmCard(body, 'Post this swap offer on ARCADE?', [
    ['You give', `${coins(n)} ${chainOf(x).unit} (${chainOf(x).name})`], ['You get', `${coins(m)} ${chainOf(y).unit} (${chainOf(y).name})`],
    ['Minimum time', `${dmin} h`], ['Valid', `${hours} h (until ARCADE block ${exp})`], ['Fee', `${coins(r.tx.fee)} tARC (Testnet)`], ...realRow(x, y)], 'Post offer');
  if (!okc) { X.msg(body, 'Cancelled.', 'muted'); return; }
  await sendArcade(r, 'offer');
  X.toast('Offer posted – it shows up with the next ARCADE block. Keep notifications on.');
  maskTab = 'offers';
  setTimeout(drawMask, 300);
}
