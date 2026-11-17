//! Raw blocks and transactions of the arcade's chains (from arcadeos-admin utxo.rs).
use crate::dsha;

pub type Txid = [u8; 32]; // internal order (as in the block)

pub struct Rd<'a> {
    pub b: &'a [u8],
    pub p: usize,
}

impl<'a> Rd<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self.b.get(self.p..self.p + n).ok_or("Block zu kurz")?;
        self.p += n;
        Ok(s)
    }
    pub fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn var(&mut self) -> Result<usize, String> {
        Ok(match self.take(1)?[0] {
            0xfd => u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize,
            0xfe => self.u32()? as usize,
            0xff => self.u64()? as usize,
            n => n as usize,
        })
    }
    pub fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.var()?;
        self.take(n)
    }
}

pub struct TxIn<'a> {
    pub prev: (Txid, u32),
    pub sig: &'a [u8],
}

pub struct Tx<'a> {
    pub txid: Txid,
    pub ins: Vec<TxIn<'a>>,
    pub outs: Vec<(u64, &'a [u8])>,
}

/// Wie eine Kette Bloecke und Transaktionen schreibt (chaind arcade-chain format.rs)
#[derive(Clone, Copy)]
pub struct Fmt {
    /// Merged Mining: AuxPoW nach dem Kopf, wenn Version-Bit 0x100 (Pepecoin, Dogecoin)
    pub auxpow: bool,
    /// nTime nach der Version (Kotia, Blackcoin-artiges Proof of Stake); die Block-Signatur folgt den Transaktionen
    pub tx_time: bool,
    /// SegWit-/MWEB-Serialisierung (Litecoin): Marker 00 + Flags, Witness, bei MWEB ein Byte 00 (HogEx)
    pub segwit: bool,
}

pub const PEPE_FMT: Fmt = Fmt { auxpow: true, tx_time: false, segwit: false };

pub fn read_tx<'a>(r: &mut Rd<'a>) -> Result<Tx<'a>, String> {
    read_tx_with(r, &PEPE_FMT)
}

pub fn read_tx_with<'a>(r: &mut Rd<'a>, f: &Fmt) -> Result<Tx<'a>, String> {
    let start = r.p;
    r.take(if f.tx_time { 8 } else { 4 })?;
    let flags = if f.segwit && r.b.get(r.p) == Some(&0) && r.b.get(r.p + 1).is_some_and(|x| *x != 0) {
        let fl = r.take(2)?[1];
        if fl & !(0x01 | 0x08) != 0 {
            return Err("unbekannte Transaktions-Flags".into());
        }
        fl
    } else {
        0
    };
    let mut ins = Vec::new();
    for _ in 0..r.var()? {
        let prev: Txid = r.take(32)?.try_into().unwrap();
        let n = r.u32()?;
        let sig = r.bytes()?;
        r.take(4)?;
        ins.push(TxIn { prev: (prev, n), sig });
    }
    let mut outs = Vec::new();
    for _ in 0..r.var()? {
        let v = r.u64()?;
        outs.push((v, r.bytes()?));
    }
    let after_outs = r.p;
    if flags & 0x01 != 0 {
        for _ in 0..ins.len() {
            for _ in 0..r.var()? {
                r.bytes()?;
            }
        }
    }
    if flags & 0x08 != 0 && r.take(1)?[0] != 0 {
        return Err("Transaktion mit MWEB-Teil".into()); // wie chaind: nur die HogEx (00) steht so im Block
    }
    let wit_end = r.p;
    r.take(4)?;
    let txid = if flags != 0 {
        // ohne Marker, Flags, Witness und MWEB-Byte (nTime gehoert dazu, wo es eins gibt)
        let ver = if f.tx_time { 8 } else { 4 };
        let mut s = Vec::with_capacity(r.p - start);
        s.extend_from_slice(&r.b[start..start + ver]);
        s.extend_from_slice(&r.b[start + ver + 2..after_outs]);
        s.extend_from_slice(&r.b[wit_end..r.p]);
        dsha(&s)
    } else {
        dsha(&r.b[start..r.p])
    };
    Ok(Tx { txid, ins, outs })
}

/// Kopf (80 Byte, bei Merged Mining + AuxPoW) und Transaktionen
pub fn read_block(b: &[u8]) -> Result<(Txid, Txid, Vec<Tx<'_>>), String> {
    read_block_with(b, &PEPE_FMT)
}

pub fn read_block_with<'a>(b: &'a [u8], f: &Fmt) -> Result<(Txid, Txid, Vec<Tx<'a>>), String> {
    let mut r = Rd { b, p: 0 };
    let head = r.take(80)?;
    let prev: Txid = head[4..36].try_into().unwrap();
    if f.auxpow && u32::from_le_bytes(head[0..4].try_into().unwrap()) & 0x100 != 0 {
        read_tx(&mut r)?; // Coinbase des Elternblocks
        r.take(32)?;
        for _ in 0..2 {
            let n = r.var()?;
            r.take(n * 32 + 4)?;
        }
        r.take(80)?;
    }
    let mut txs = Vec::new();
    for _ in 0..r.var()? {
        txs.push(read_tx_with(&mut r, f)?);
    }
    // danach: Block-Signatur (Kotia) oder MWEB-Erweiterungsblock (Litecoin) - fuer Coins egal
    Ok((dsha(head), prev, txs))
}

pub fn shown(t: &Txid) -> String {
    let mut x = *t;
    x.reverse();
    hex::encode(x)
}

pub fn internal(s: &str) -> Result<Txid, String> {
    let mut t: Txid = hex::decode(s).ok().and_then(|v| v.try_into().ok()).ok_or("Hash unlesbar")?;
    t.reverse();
    Ok(t)
}

/// One transaction (raw, no witness), e.g. from getrawtransaction
pub fn parse_tx(b: &[u8]) -> Result<Tx<'_>, String> {
    let mut r = Rd { b, p: 0 };
    read_tx(&mut r)
}
