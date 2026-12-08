// Adressen und Signieren fuer alle Ketten, wie die Standard-Wallets (User 2026-12-01: "Wir bauen wie die Standard
// Wallets"): je Adresstyp ein eigener BIP-Pfad und der registrierte SLIP-44-Coin-Type.
//   Legacy (P2PKH)               m/44'/coin'/0'/0/0
//   Nested SegWit (P2SH-P2WPKH)  m/49'/coin'/0'/0/0   (BIP49)
//   Native SegWit (P2WPKH)       m/84'/coin'/0'/0/0   (BIP84)
//   Taproot (P2TR, nur Litecoin, im Hintergrund fuer spaetere Inschriften, nicht waehlbar)  m/86'/coin'/0'/0/0 (BIP86)
// Coin-Type nach SLIP-44 (satoshilabs/slips slip-0044.md, Nutzer 2026-12-01): Testnetze 1, Bitcoin 0, Litecoin 2,
// Dogecoin 3, DigiByte 20, Pepecoin 3434 (von den Pepecoin-Entwicklern angemeldet), Luckycoin 790 (Nutzer: 790, nicht 743),
// Bellscoin 762, Wojakcoin 20760, Shibacoin 4474, Junkcoin 2013. Ohne Eintrag (Kotia, Flopcoin): 3. Die frueheren Adressen
// mit 3 (wie arcade-v1) gibt es nicht mehr (Nutzer: "die alten Adressen fliegen raus").
// Pepecoin-Testnet Legacy = m/44'/1'/0'/0/0 = die Konto-Adresse.
//
// Signieren: Legacy wie bisher (crypto.js signTx, mit Kotias Zeitfeld); SegWit nach BIP143 (Signatur-Hash) und BIP144
// (Serialisierung mit Witness). Die Box prueft danach, dass es die angebotene Transaktion ist; ungueltige Signaturen nimmt
// der Knoten nicht an (es geht also nichts verloren, es kommt nur ein Fehler).
import * as C from './crypto.js?v=14';

export const TYPES = ['legacy', 'nested', 'native'];
export const TYPE_NAMES = { legacy: 'Legacy', nested: 'Nested SegWit', native: 'Native SegWit', taproot: 'Taproot' };
const PURPOSE = { legacy: 44, nested: 49, native: 84, taproot: 86 };
// Schluessel = Kettenname wie in /api/chainparams ("main" = Pepecoin)
// kot 10: wie Electrum-Kotia (BIP39-Vorgabe m/44'/10'/0', erste Adresse /0/0; die 10 stammt von Blackcoin), Nutzer 2026-12-01
const SLIP44 = { btc: 0, ltc: 2, doge: 3, dgb: 20, main: 3434, lky: 790, bel: 762, wjk: 20760, shic: 4474, jkc: 2013, kot: 10 };

export function coinType(c) { return c.coin ?? (c.testnet ? 1 : SLIP44[c.chain] ?? 3); }
// Ketten mit eigenem, festem Pfad statt BIP44 (nur Legacy). Leer: Kotia nahm kurz m/0'/0'/0' (Web-Wallet des
// Kotia-Entwicklers), seit 2026-12-01 auf Wunsch des Nutzers die Electrum-Variante m/44'/10'/0'/0/0 (SLIP44.kot).
const FIXED = {};
/** Der Ableitungspfad eines Typs auf einer Kette */
export function pathOf(c, type) {
  if (!c.testnet && FIXED[c.chain]) return FIXED[c.chain];
  return `m/${PURPOSE[type]}'/${coinType(c)}'/0'/0/0`;
}
/** Welche Typen eine Kette hat (c: {chain, segwit, hrp, ...} von /api/chainparams) */
export function typesOf(c) { return c.segwit && c.hrp ? TYPES : ['legacy']; }

// ------------------------------------------------------------------ bech32 / bech32m (BIP173 / BIP350)
const CHARSET = 'qpzry9x8gf2tvdw0s3jn54khce6mua7l';
function polymod(v) {
  const G = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
  let chk = 1;
  for (const x of v) {
    const b = chk >>> 25;
    chk = ((chk & 0x1ffffff) << 5) ^ x;
    for (let i = 0; i < 5; i++) if ((b >>> i) & 1) chk ^= G[i];
  }
  return chk >>> 0;
}
const hrpExpand = (h) => [...[...h].map((c) => c.charCodeAt(0) >> 5), 0, ...[...h].map((c) => c.charCodeAt(0) & 31)];
function convert(data, from, to, pad) {
  let acc = 0, bits = 0;
  const out = [], max = (1 << to) - 1;
  for (const v of data) {
    acc = (acc << from) | v; bits += from;
    while (bits >= to) { bits -= to; out.push((acc >> bits) & max); }
  }
  if (pad && bits) out.push((acc << (to - bits)) & max);
  return out;
}
export function segwitAddress(hrp, version, program) {
  const data = [version, ...convert(program, 8, 5, true)];
  const konst = version === 0 ? 1 : 0x2bc830a3;
  const mod = polymod([...hrpExpand(hrp), ...data, 0, 0, 0, 0, 0, 0]) ^ konst;
  const chk = [0, 1, 2, 3, 4, 5].map((i) => (mod >>> (5 * (5 - i))) & 31);
  return `${hrp}1${[...data, ...chk].map((d) => CHARSET[d]).join('')}`;
}

// ------------------------------------------------------------------ Schluessel und Adressen
const b58 = (version, payload) => {
  const v = C.concatBytes(Uint8Array.of(version), payload);
  const chk = C.sha256(C.sha256(v)).subarray(0, 4);
  const all = C.concatBytes(v, chk);
  const A = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
  let n = 0n;
  for (const b of all) n = n * 256n + BigInt(b);
  let s = '';
  while (n > 0n) { s = A[Number(n % 58n)] + s; n /= 58n; }
  for (const b of all) { if (b !== 0) break; s = `1${s}`; }
  return s;
};

/** Der Schluessel eines Typs auf einer Kette: {priv, pub (hex), h160 (bytes)} */
export function keyFor(words, c, type) {
  const seed = C.mnemonicToSeed(C.normalizeWords(words));
  const k = C.HDKey.fromMasterSeed(seed).derive(pathOf(c, type));
  return { priv: k.privateKey, pub: C.bytesToHex(k.publicKey), h160: C.hash160(k.publicKey), pubBytes: k.publicKey };
}

// BIP341/BIP86: Q = P + int(hashTapTweak(x(P)))·G (ohne Skript-Baum), Adresse = bech32m(x(Q)), Version 1
function tagged(tag, msg) { const t = C.sha256(new TextEncoder().encode(tag)); return C.sha256(C.concatBytes(t, t, msg)); }
function taprootOutputKey(pubBytes) {
  const P0 = C.secp256k1.Point.fromBytes ? C.secp256k1.Point.fromBytes(pubBytes) : C.secp256k1.Point.fromHex(C.bytesToHex(pubBytes));
  const x = pubBytes.subarray(1, 33);
  // auf gerades y bringen (BIP340: lift_x)
  const P = P0.toAffine().y % 2n === 0n ? P0 : P0.negate();
  const t = BigInt(`0x${C.bytesToHex(tagged('TapTweak', x))}`);
  const Q = P.add(C.secp256k1.Point.BASE.multiply(t));
  const q = Q.toBytes ? Q.toBytes(true) : Q.toRawBytes(true);
  return q.subarray(1, 33);
}

/** Adresse eines Typs aus dem oeffentlichen Schluessel (c: Kettenparameter von der Box) */
export function addressOf(c, type, key) {
  if (type === 'legacy') return b58(c.pkh, key.h160);
  if (type === 'nested') return b58(c.p2sh, C.hash160(C.concatBytes(Uint8Array.of(0, 20), key.h160)));
  if (type === 'native') return segwitAddress(c.hrp, 0, key.h160);
  if (type === 'taproot') return segwitAddress(c.hrp, 1, taprootOutputKey(key.pubBytes));
  throw new Error(`unknown address type ${type}`);
}

/** Alle Adressen eines Kontos: {chain: {legacy, nested?, native?, taproot?}} (nur oeffentliche Teile) */
export function allAddresses(words, chains) {
  const out = {};
  for (const c of chains) {
    const a = {};
    for (const t of typesOf(c)) a[t] = addressOf(c, t, keyFor(words, c, t));
    if (c.chain === 'ltc' || c.chain === 'ltctest') a.taproot = addressOf(c, 'taproot', keyFor(words, c, 'taproot'));
    out[c.chain] = a;
  }
  return out;
}

// ------------------------------------------------------------------ Signieren
const u32 = (n) => { const b = new Uint8Array(4); new DataView(b.buffer).setUint32(0, n >>> 0, true); return b; };
const u64 = (n) => { const b = new Uint8Array(8); new DataView(b.buffer).setBigUint64(0, BigInt(n), true); return b; };
const varint = (n) => (n < 0xfd ? Uint8Array.of(n) : n <= 0xffff ? Uint8Array.of(0xfd, n & 0xff, n >> 8) : C.concatBytes(Uint8Array.of(0xfe), u32(n)));
const push = (b) => C.concatBytes(varint(b.length), b);
const dsha = (b) => C.sha256(C.sha256(b));
const txidLE = (hex) => C.hexToBytes(hex).reverse();
const outpoint = (i) => C.concatBytes(txidLE(i.txid), u32(i.vout));
const outputsBytes = (tx) => C.concatBytes(...tx.outputs.map((o) => { const s = C.hexToBytes(o.script); return C.concatBytes(u64(o.value), varint(s.length), s); }));

// BIP143: der Signatur-Hash einer SegWit-Eingabe (P2WPKH, auch in P2SH verpackt)
const seqOf = (i) => u32(i.sequence ?? 0xffffffff);
function bip143(tx, idx, h160, amount) {
  const hashPrevouts = dsha(C.concatBytes(...tx.inputs.map(outpoint)));
  const hashSequence = dsha(C.concatBytes(...tx.inputs.map(seqOf)));
  const hashOutputs = dsha(outputsBytes(tx));
  const scriptCode = C.concatBytes(Uint8Array.of(0x19, 0x76, 0xa9, 0x14), h160, Uint8Array.of(0x88, 0xac));
  return dsha(C.concatBytes(u32(tx.version), hashPrevouts, hashSequence, outpoint(tx.inputs[idx]), scriptCode, u64(amount), seqOf(tx.inputs[idx]), hashOutputs, u32(tx.locktime || 0), u32(1)));
}
export { bip143 as _bip143 };

/** Eine Transaktion der Box signieren: alle Eingaenge gehoeren zu EINER Adresse des Typs `type` (Senden nimmt nur die
 *  Muenzen der gewaehlten Adresse). Gibt das Hex der fertigen Transaktion. */
export function signFor(tx, key, type) {
  if (type === 'legacy') return C.signTx(tx, { priv: key.priv, pub: key.pub });
  const h = key.h160;
  // scriptSig: Laenge 0x17, darin EIN Push (0x16) des Redeem-Scripts 0014{h160} (BIP49/BIP141 P2SH-P2WPKH). Bis 2026-12-01 fehlte
  // das Laengenbyte: das Script war dann OP_0 <h160> statt des Pushes -> "mandatory-script-verify-flag-failed".
  const nestedSig = Uint8Array.of(0x17, 0x16, 0x00, 0x14, ...h);
  const witnesses = tx.inputs.map((inp, i) => {
    const sig = C.secp256k1.sign(bip143(tx, i, h, inp.amount), key.priv, { prehash: false, format: 'der' });
    return C.concatBytes(varint(2), push(C.concatBytes(sig, Uint8Array.of(1))), push(key.pubBytes));
  });
  const ins = C.concatBytes(...tx.inputs.map((inp) => C.concatBytes(outpoint(inp), type === 'nested' ? nestedSig : Uint8Array.of(0), seqOf(inp))));
  const body = C.concatBytes(u32(tx.version), Uint8Array.of(0x00, 0x01), varint(tx.inputs.length), ins, varint(tx.outputs.length), outputsBytes(tx), ...witnesses, u32(tx.locktime || 0));
  return C.bytesToHex(body);
}

/** Signieren und messen: {hex, vsize}. vsize wie die Knoten (BIP141): (Basisgroesse x 3 + Gesamtgroesse) / 4, aufgerundet;
 *  Basisgroesse = ohne Marker/Flag und ohne Witness. Damit rechnet die Seite die Gebuehr (vByte x Satz + 1), statt zu schaetzen. */
export function signMeasured(tx, key, type) {
  const hex = signFor(tx, key, type);
  const total = hex.length / 2;
  if (type === 'legacy') return { hex, vsize: total };
  // Witness-Bytes: vorwaerts bis hinter die Ausgaenge lesen, dann jede Witness (Anzahl, je Element Laenge + Bytes)
  const b = C.hexToBytes(hex);
  let witness = 0;
  let p = 4 + 2;                       // Version, Marker, Flag
  const vi = () => { const x = b[p]; if (x < 0xfd) { p += 1; return x; } if (x === 0xfd) { const v = b[p + 1] | (b[p + 2] << 8); p += 3; return v; } const v = new DataView(b.buffer, b.byteOffset + p + 1, 4).getUint32(0, true); p += 5; return v; };
  const nIn = vi();
  for (let k = 0; k < nIn; k++) { p += 36; const sl = vi(); p += sl + 4; }
  const nOut = vi();
  for (let k = 0; k < nOut; k++) { p += 8; const sl = vi(); p += sl; }
  const wStart = p;
  for (let k = 0; k < nIn; k++) { const items = vi(); for (let j = 0; j < items; j++) { const l = vi(); p += l; } }
  witness = p - wStart;
  const base = total - 2 - witness;
  return { hex, vsize: Math.ceil((base * 3 + total) / 4) };
}

/** Eine Transaktion signieren, deren Eingaenge verschiedenen eigenen Adressen gehoeren koennen (Omni, omni.js: Absender und
 *  bei omni_funded_send die Gebuehren-Adresse). Jeder Eingang der Box nennt `address` und `kind`; keys: {Adresse: {key,
 *  type}}. Legacy: Signatur-Hash wie Core (SIGHASH_ALL, scriptCode = das ausgegebene Skript); Nested/Native: BIP143.
 *  Mit einem SegWit-Eingang wird mit Witness serialisiert (Legacy-Eingaenge haben dann eine leere Witness).
 *  -> {hex, vsize} (vsize wie BIP141). */
export function signInputs(tx, keys) {
  const who = tx.inputs.map((inp) => {
    const k = keys[inp.address];
    if (!k || k.type !== inp.kind) throw new Error('An input does not belong to this wallet – nothing signed.');
    return k;
  });
  const segwit = who.some((k) => k.type !== 'legacy');
  const outs = C.concatBytes(varint(tx.outputs.length), outputsBytes(tx));
  const scripts = [], witnesses = [];
  tx.inputs.forEach((inp, i) => {
    const { key, type } = who[i];
    if (type === 'legacy') {
      const want = C.bytesToHex(C.concatBytes(Uint8Array.of(0x76, 0xa9, 0x14), key.h160, Uint8Array.of(0x88, 0xac)));
      if (inp.script !== want) throw new Error('An input does not belong to this key – nothing signed.');
      const pre = C.concatBytes(u32(tx.version), varint(tx.inputs.length),
        ...tx.inputs.map((x, j) => C.concatBytes(outpoint(x), j === i ? push(C.hexToBytes(x.script)) : Uint8Array.of(0), seqOf(x))),
        outs, u32(tx.locktime || 0), u32(1));
      const sig = C.secp256k1.sign(dsha(pre), key.priv, { prehash: false, format: 'der' });
      scripts.push(C.concatBytes(push(C.concatBytes(sig, Uint8Array.of(1))), push(key.pubBytes)));
      witnesses.push(Uint8Array.of(0));
    } else {
      const sig = C.secp256k1.sign(bip143(tx, i, key.h160, inp.amount), key.priv, { prehash: false, format: 'der' });
      scripts.push(type === 'nested' ? Uint8Array.of(0x16, 0x00, 0x14, ...key.h160) : new Uint8Array(0));
      witnesses.push(C.concatBytes(varint(2), push(C.concatBytes(sig, Uint8Array.of(1))), push(key.pubBytes)));
    }
  });
  const ins = C.concatBytes(varint(tx.inputs.length), ...tx.inputs.map((inp, i) => C.concatBytes(outpoint(inp), push(scripts[i]), seqOf(inp))));
  const base = C.concatBytes(u32(tx.version), ins, outs, u32(tx.locktime || 0));
  if (!segwit) return { hex: C.bytesToHex(base), vsize: base.length };
  const full = C.concatBytes(u32(tx.version), Uint8Array.of(0x00, 0x01), ins, outs, ...witnesses, u32(tx.locktime || 0));
  return { hex: C.bytesToHex(full), vsize: Math.ceil((base.length * 3 + full.length) / 4) };
}
