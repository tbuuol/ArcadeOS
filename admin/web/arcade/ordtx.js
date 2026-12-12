// Ord transactions in the browser (plan /state/log/ord-tool-plan-2026-12-11.md): Taproot only in the background.
//   * Inscriptions: commit to a Taproot address whose single script leaf holds the envelope (ord: OP_FALSE OP_IF "ord"
//     tags OP_0 body OP_ENDIF after <x-only key> OP_CHECKSIG), reveal spends it by the script path to the SegWit address.
//     Key = the account's BIP86 key (m/86'/coin'/0'/0/0). Address and script follow from the words plus the content,
//     so an unfinished commit can always be finished or refunded (nothing is stored).
//   * Key path of the same key (BIP86, no script tree): coins that land on the background Taproot address are brought
//     back to SegWit.
//   * Runestones (ord runes): OP_RETURN OP_13 + LEB128 integers.
// Signatures: BIP340 (crypto.js schnorr), sighash BIP341 (SIGHASH_DEFAULT). Tested against the BIP340/341 vectors.
import * as C from './crypto.js?v=16';

const te = new TextEncoder();
const hex = (b) => C.bytesToHex(b);
const unhex = (h) => C.hexToBytes(h);
const cat = (...a) => C.concatBytes(...a);

export function tagged(tag, ...msg) { const t = C.sha256(te.encode(tag)); return C.sha256(cat(t, t, ...msg)); }

// ------------------------------------------------------------------ Serialisierung
export function varint(n) {
  n = BigInt(n);
  if (n < 0xfdn) return Uint8Array.of(Number(n));
  if (n <= 0xffffn) return cat(Uint8Array.of(0xfd), le(n, 2));
  if (n <= 0xffffffffn) return cat(Uint8Array.of(0xfe), le(n, 4));
  return cat(Uint8Array.of(0xff), le(n, 8));
}
export function le(n, len) { n = BigInt(n); const b = new Uint8Array(len); for (let i = 0; i < len; i++) { b[i] = Number(n & 0xffn); n >>= 8n; } return b; }
const vbytes = (b) => cat(varint(b.length), b);
const txidLE = (txid) => unhex(txid).reverse();

/** Script push of data (minimal: OP_0, 1..75, PUSHDATA1/2/4) */
export function push(d) {
  if (d.length === 0) return Uint8Array.of(0);
  if (d.length <= 75) return cat(Uint8Array.of(d.length), d);
  if (d.length <= 0xff) return cat(Uint8Array.of(0x4c, d.length), d);
  if (d.length <= 0xffff) return cat(Uint8Array.of(0x4d), le(d.length, 2), d);
  return cat(Uint8Array.of(0x4e), le(d.length, 4), d);
}

/**
 * tx: {version, locktime, inputs: [{txid, vout, sequence?, witness?: [Uint8Array]}], outputs: [{value, script (Uint8Array)}]}
 * With witnesses (BIP144) when any input has one.
 */
export function serialize(tx, withWitness = true) {
  const w = withWitness && tx.inputs.some((i) => i.witness?.length);
  const parts = [le(tx.version ?? 2, 4)];
  if (w) parts.push(Uint8Array.of(0, 1));
  parts.push(varint(tx.inputs.length));
  for (const i of tx.inputs) parts.push(txidLE(i.txid), le(i.vout, 4), Uint8Array.of(0), le(i.sequence ?? 0xfffffffd, 4));
  parts.push(varint(tx.outputs.length));
  for (const o of tx.outputs) parts.push(le(o.value, 8), vbytes(o.script));
  if (w) for (const i of tx.inputs) { const s = i.witness || []; parts.push(varint(s.length)); for (const x of s) parts.push(vbytes(x)); }
  parts.push(le(tx.locktime ?? 0, 4));
  return cat(...parts);
}
/** Weight units (BIP141): base size x 3 + total size */
export function weight(tx) { return serialize(tx, false).length * 3 + serialize(tx, true).length; }
export function txid(tx) { return hex(C.sha256(C.sha256(serialize(tx, false))).reverse()); }

// ------------------------------------------------------------------ BIP341
/**
 * Signature message hash (BIP341 SigMsg + TapSighash), hash type 0 (SIGHASH_DEFAULT) or ALL (1) and the other
 * non-ANYONECANPAY types. prevouts: [{value, script}] of every input. leaf: tapleaf hash for a script path spend.
 */
export function sighash(tx, index, prevouts, hashType = 0, leaf = null, annex = null) {
  const outType = hashType === 0 ? 1 : hashType & 3;
  const acp = (hashType & 0x80) !== 0;
  const m = [Uint8Array.of(0), Uint8Array.of(hashType), le(tx.version ?? 2, 4), le(tx.locktime ?? 0, 4)];
  if (!acp) {
    m.push(C.sha256(cat(...tx.inputs.map((i) => cat(txidLE(i.txid), le(i.vout, 4))))));
    m.push(C.sha256(cat(...prevouts.map((p) => le(p.value, 8)))));
    m.push(C.sha256(cat(...prevouts.map((p) => vbytes(p.script)))));
    m.push(C.sha256(cat(...tx.inputs.map((i) => le(i.sequence ?? 0xfffffffd, 4)))));
  }
  if (outType === 1) m.push(C.sha256(cat(...tx.outputs.map((o) => cat(le(o.value, 8), vbytes(o.script))))));
  m.push(Uint8Array.of((leaf ? 2 : 0) + (annex ? 1 : 0)));
  if (acp) {
    const i = tx.inputs[index]; const p = prevouts[index];
    m.push(txidLE(i.txid), le(i.vout, 4), le(p.value, 8), vbytes(p.script), le(i.sequence ?? 0xfffffffd, 4));
  } else {
    m.push(le(index, 4));
  }
  if (annex) m.push(C.sha256(vbytes(annex)));
  if (outType === 3) {
    const o = tx.outputs[index];
    if (!o) throw new Error('SIGHASH_SINGLE without a matching output');
    m.push(C.sha256(cat(le(o.value, 8), vbytes(o.script))));
  }
  if (leaf) m.push(leaf, Uint8Array.of(0), le(0xffffffff, 4));
  return tagged('TapSighash', ...m);
}

export function tapLeaf(script, version = 0xc0) { return tagged('TapLeaf', Uint8Array.of(version), vbytes(script)); }

const P = () => C.secp256k1.Point;
const N = () => C.secp256k1.Point.CURVE ? C.secp256k1.Point.CURVE().n : C.secp256k1.CURVE.n;
const bn = (b) => BigInt(`0x${hex(b)}`);
const b32 = (n) => unhex(n.toString(16).padStart(64, '0'));
/** The point with even y for an x-only key (lift_x) */
function liftX(x) { return P().fromHex(`02${hex(x)}`); }
/** x-only key of a private key, and whether its point has odd y */
export function xonly(priv) { const p = P().BASE.multiply(bn(priv)); const a = p.toAffine(); return { x: b32(a.x), odd: (a.y & 1n) === 1n }; }

/** Q = P + t·G with t = hashTapTweak(x(P) || merkleRoot?) -> {x, parity, t} */
export function tweak(internalX, merkleRoot = null) {
  const t = bn(tagged('TapTweak', internalX, ...(merkleRoot ? [merkleRoot] : [])));
  if (t >= N()) throw new Error('tweak out of range');
  const Q = liftX(internalX).add(P().BASE.multiply(t)).toAffine();
  return { x: b32(Q.x), parity: Number(Q.y & 1n), t };
}
/** Private key for the tweaked output key (key path spend) */
export function tweakPriv(priv, merkleRoot = null) {
  const { x, odd } = xonly(priv);
  let d = bn(priv);
  if (odd) d = N() - d;
  const { t } = tweak(x, merkleRoot);
  return b32((d + t) % N());
}
export function signSchnorr(msg, priv) { return C.schnorr.sign(msg, priv); }

// ------------------------------------------------------------------ Inscriptions (ord envelope)
/**
 * The reveal script: <x(P)> OP_CHECKSIG OP_FALSE OP_IF "ord" 01 <content type> [extra tags] 00 <body in 520 chunks> OP_ENDIF.
 * tags: [[tagNumber, Uint8Array]] in order (e.g. 3 parent, 5 metadata, 7 metaprotocol, 9 content encoding).
 */
export function envelope(xKey, contentType, body, tags = []) {
  const parts = [push(xKey), Uint8Array.of(0xac), Uint8Array.of(0x00, 0x63), push(te.encode('ord'))];
  if (contentType) parts.push(push(Uint8Array.of(1)), push(te.encode(contentType)));
  for (const [t, v] of tags) {
    for (let i = 0; i < v.length || i === 0; i += 520) { parts.push(push(Uint8Array.of(t)), push(v.subarray(i, i + 520))); if (!v.length) break; }
  }
  if (body && body.length) { parts.push(Uint8Array.of(0)); for (let i = 0; i < body.length; i += 520) parts.push(push(body.subarray(i, i + 520))); }
  parts.push(Uint8Array.of(0x68));
  return cat(...parts);
}

/** The commit: address program, script, control block (key = account BIP86 private key) */
export function commitFor(priv, contentType, body, tags = []) {
  const { x } = xonly(priv);
  const script = envelope(x, contentType, body, tags);
  const leaf = tapLeaf(script);
  const q = tweak(x, leaf);
  const control = cat(Uint8Array.of(0xc0 | q.parity), x);
  return { script, leaf, program: q.x, control, scriptPubKey: cat(Uint8Array.of(0x51, 0x20), q.x) };
}

/**
 * The reveal: spends the commit output (txid:vout, value) to `toScript` (the SegWit address) with `postage` sats; the rest
 * minus the fee is the miner's (a standard reveal has one output). Returns {tx, raw, weight}.
 */
export function reveal(priv, commit, outpoint, value, toScript, fee, postage) {
  const out = postage ?? value - fee;
  if (out < 294) throw new Error('reveal output below dust');
  const tx = { version: 2, locktime: 0, inputs: [{ txid: outpoint.txid, vout: outpoint.vout, sequence: 0xfffffffd }], outputs: [{ value: out, script: toScript }] };
  const msg = sighash(tx, 0, [{ value, script: commit.scriptPubKey }], 0, commit.leaf);
  const sig = signSchnorr(msg, priv);
  tx.inputs[0].witness = [sig, commit.script, commit.control];
  return { tx, raw: hex(serialize(tx)), weight: weight(tx), txid: txid(tx) };
}

/** Weight of the reveal for this content without signing (64-byte signature, one P2WPKH output) */
export function revealWeight(commit) {
  const tx = { version: 2, locktime: 0, inputs: [{ txid: '00'.repeat(32), vout: 0, witness: [new Uint8Array(64), commit.script, commit.control] }], outputs: [{ value: 330, script: new Uint8Array(22) }] };
  return weight(tx);
}
/** Bitcoin Core / Litecoin Core policy: MAX_STANDARD_TX_WEIGHT */
export const MAX_STANDARD_TX_WEIGHT = 400000;

// ------------------------------------------------------------------ Runes (ord runestone)
export function leb128(n) { n = BigInt(n); const o = []; do { let b = Number(n & 0x7fn); n >>= 7n; if (n > 0n) b |= 0x80; o.push(b); } while (n > 0n); return Uint8Array.from(o); }
export const TAG = { Body: 0, Flags: 2, Rune: 4, Premine: 6, Cap: 8, Amount: 10, HeightStart: 12, HeightEnd: 14, OffsetStart: 16, OffsetEnd: 18, Mint: 20, Pointer: 22, Cenotaph: 126, Divisibility: 1, Spacers: 3, Symbol: 5, Nop: 127 };
export const FLAG = { Etching: 0, Terms: 1, Turbo: 2 };
/** Rune name -> number (A = 0, ..., Z = 25, AA = 26) */
export function runeNumber(name) {
  let n = 0n;
  const s = name.toUpperCase();
  for (let i = 0; i < s.length; i++) { const c = s.charCodeAt(i) - 65; if (c < 0 || c > 25) throw new Error('rune names are letters A–Z'); if (i > 0) n += 1n; n = n * 26n + BigInt(c); }
  return n;
}
/** "A•B" -> {rune number, spacers bit field} */
export function spacedRune(text) {
  let name = ''; let spacers = 0;
  for (const ch of text) {
    if (ch === '•' || ch === '.') { if (!name.length) throw new Error('a spacer cannot come first'); spacers |= 1 << (name.length - 1); continue; }
    name += ch;
  }
  if (spacers >= 1 << (name.length - 1)) throw new Error('a spacer cannot come last');
  return { rune: runeNumber(name), spacers, name };
}
/**
 * Runestone script. r: {edicts: [{block, tx, amount, output}], etching: {divisibility, premine, rune, spacers, symbol,
 * terms: {amount, cap, height: [s, e], offset: [s, e]}, turbo}, mint: {block, tx}, pointer}
 */
export function runestone(r) {
  const f = [];
  const put = (tag, v) => { f.push(leb128(tag), leb128(v)); };
  if (r.etching) {
    const e = r.etching;
    let flags = 1n << BigInt(FLAG.Etching);
    if (e.terms) flags |= 1n << BigInt(FLAG.Terms);
    if (e.turbo) flags |= 1n << BigInt(FLAG.Turbo);
    put(TAG.Flags, flags);
    if (e.rune != null) put(TAG.Rune, e.rune);
    if (e.divisibility) put(TAG.Divisibility, e.divisibility);
    if (e.spacers) put(TAG.Spacers, e.spacers);
    if (e.symbol) put(TAG.Symbol, e.symbol.codePointAt(0));
    if (e.premine) put(TAG.Premine, e.premine);
    if (e.terms) {
      const t = e.terms;
      if (t.amount != null) put(TAG.Amount, t.amount);
      if (t.cap != null) put(TAG.Cap, t.cap);
      if (t.height?.[0] != null) put(TAG.HeightStart, t.height[0]);
      if (t.height?.[1] != null) put(TAG.HeightEnd, t.height[1]);
      if (t.offset?.[0] != null) put(TAG.OffsetStart, t.offset[0]);
      if (t.offset?.[1] != null) put(TAG.OffsetEnd, t.offset[1]);
    }
  }
  if (r.mint) { put(TAG.Mint, r.mint.block); put(TAG.Mint, r.mint.tx); }
  if (r.pointer != null) put(TAG.Pointer, r.pointer);
  if (r.edicts?.length) {
    f.push(leb128(TAG.Body));
    const cmp = (a, b) => { const x = BigInt(a.block) - BigInt(b.block) || BigInt(a.tx) - BigInt(b.tx); return x < 0n ? -1 : x > 0n ? 1 : 0; };
    const ed = [...r.edicts].sort(cmp);
    let pb = 0n; let pt = 0n;
    for (const x of ed) {
      const b = BigInt(x.block); const t = BigInt(x.tx);
      const db = b - pb; const dt = db === 0n ? t - pt : t;
      f.push(leb128(db), leb128(dt), leb128(x.amount), leb128(x.output));
      pb = b; pt = t;
    }
  }
  const payload = cat(...f);
  const parts = [Uint8Array.of(0x6a, 0x5d)];
  for (let i = 0; i < payload.length; i += 520) parts.push(push(payload.subarray(i, i + 520)));
  if (!payload.length) parts.push(Uint8Array.of(0));
  return cat(...parts);
}
/** The etching commitment: the rune number in little endian without trailing zero bytes (pushed in the reveal's tapscript) */
export function runeCommitment(rune) { let n = BigInt(rune); const o = []; while (n > 0n) { o.push(Number(n & 0xffn)); n >>= 8n; } return Uint8Array.from(o); }

export { hex, unhex };

// ------------------------------------------------------------------ Adressen -> Skript (die Seite prueft das Ziel selbst)
const CHARSET = 'qpzry9x8gf2tvdw0s3jn54khce6mua7l';
function polymod(v) {
  const G = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
  let chk = 1;
  for (const x of v) { const b = chk >>> 25; chk = ((chk & 0x1ffffff) << 5) ^ x; for (let i = 0; i < 5; i++) if ((b >>> i) & 1) chk ^= G[i]; }
  return chk >>> 0;
}
const hrpExpand = (h) => [...[...h].map((c) => c.charCodeAt(0) >> 5), 0, ...[...h].map((c) => c.charCodeAt(0) & 31)];
function convertBits(data, from, to) {
  let acc = 0, bits = 0; const out = [], max = (1 << to) - 1;
  for (const v of data) { acc = (acc << from) | v; bits += from; while (bits >= to) { bits -= to; out.push((acc >> bits) & max); } }
  if (bits >= from || ((acc << (to - bits)) & max)) return null;
  return out;
}
/** BIP173/BIP350: hrp1... -> {version, program} or null */
export function decodeSegwit(addr, hrp) {
  const a = addr.toLowerCase();
  if (addr !== a && addr !== addr.toUpperCase()) return null;
  const pos = a.lastIndexOf('1');
  if (pos < 1 || a.slice(0, pos) !== hrp || a.length > 90) return null;
  const data = [...a.slice(pos + 1)].map((c) => CHARSET.indexOf(c));
  if (data.length < 6 || data.some((d) => d < 0)) return null;
  const pm = polymod([...hrpExpand(hrp), ...data]);
  const version = data[0];
  if (pm !== (version === 0 ? 1 : 0x2bc830a3)) return null;
  const prog = convertBits(data.slice(1, -6), 5, 8);
  if (!prog || prog.length < 2 || prog.length > 40 || version > 16) return null;
  if (version === 0 && prog.length !== 20 && prog.length !== 32) return null;
  return { version, program: Uint8Array.from(prog) };
}
const B58 = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
function base58check(s) {
  let n = 0n;
  for (const ch of s) { const i = B58.indexOf(ch); if (i < 0) return null; n = n * 58n + BigInt(i); }
  const bytes = []; while (n > 0n) { bytes.unshift(Number(n & 0xffn)); n >>= 8n; }
  for (const ch of s) { if (ch !== '1') break; bytes.unshift(0); }
  const b = Uint8Array.from(bytes);
  if (b.length < 5) return null;
  const body = b.subarray(0, -4), chk = C.sha256(C.sha256(body)).subarray(0, 4);
  return chk.every((x, i) => x === b[b.length - 4 + i]) ? body : null;
}
/** Address of chain `c` ({hrp, pkh, p2sh} from /api/chainparams) -> scriptPubKey (hex), or throws */
export function scriptOf(c, addr) {
  const a = String(addr).trim();
  const w = c.hrp ? decodeSegwit(a, c.hrp) : null;
  if (w) return hex(cat(Uint8Array.of(w.version ? 0x50 + w.version : 0, w.program.length), w.program));
  const b = base58check(a);
  if (b && b.length === 21) {
    if (b[0] === c.pkh) return hex(cat(Uint8Array.of(0x76, 0xa9, 0x14), b.subarray(1), Uint8Array.of(0x88, 0xac)));
    if (b[0] === c.p2sh) return hex(cat(Uint8Array.of(0xa9, 0x14), b.subarray(1), Uint8Array.of(0x87)));
  }
  throw new Error('This is not an address of this chain.');
}
