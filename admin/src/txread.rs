//! Rohe Transaktionen lesen (Plan arcade-heimat Schritt 5: aus dem frueheren Pepecoin-Testnet-UTXO-Index utxo.rs
//! herausgezogen, was die Inschrift-Regeln, der Messenger und der Tausch auf jeder Chain brauchen): Tx-Typen,
//! parse_tx, Bloecke im Bitcoin-Format, txid-Schreibweisen und Adress-Kennungen der Heimat.

use crate::{dsha, home};

/// 0 = P2PKH / 1 = P2SH, dann hash160
pub type Key = [u8; 21];
/// interne Reihenfolge (wie im Block)
pub type Txid = [u8; 32];

pub struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self.b.get(self.p..self.p + n).ok_or("Block zu kurz")?;
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn var(&mut self) -> Result<usize, String> {
        Ok(match self.take(1)?[0] {
            0xfd => u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize,
            0xfe => self.u32()? as usize,
            0xff => self.u64()? as usize,
            n => n as usize,
        })
    }
    fn bytes(&mut self) -> Result<&'a [u8], String> {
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

fn read_tx<'a>(r: &mut Rd<'a>) -> Result<Tx<'a>, String> {
    let start = r.p;
    r.take(4)?;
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
    r.take(4)?;
    Ok(Tx { txid: dsha(&r.b[start..r.p]), ins, outs })
}

/// Eine einzelne Transaktion (roh, ohne Witness und ohne Zeitfeld; so wie ARCADE sie schreibt)
pub fn parse_tx(b: &[u8]) -> Result<Tx<'_>, String> {
    let mut r = Rd { b, p: 0 };
    read_tx(&mut r)
}

/// Die Kennung einer Adresse der Heimat (P2PKH oder P2SH); andere Netze: None
pub fn key_of(addr: &str) -> Option<Key> {
    let (v, h) = home::decode(addr)?;
    let mut k = [0u8; 21];
    k[0] = match v {
        v if v == home::home().pkh => 0,
        v if v == home::home().p2sh => 1,
        _ => return None,
    };
    k[1..].copy_from_slice(&h);
    Some(k)
}

pub fn script_of(k: &Key) -> String {
    if k[0] == 0 {
        format!("76a914{}88ac", hex::encode(&k[1..]))
    } else {
        format!("a914{}87", hex::encode(&k[1..]))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_the_home_chain_only() {
        let h = [7u8; 20];
        let a = crate::b58check(home::home().pkh, &h);
        let k = key_of(&a).unwrap();
        assert_eq!(k[0], 0);
        assert_eq!(script_of(&k), format!("76a914{}88ac", hex::encode(h)));
        let s = crate::b58check(home::home().p2sh, &h);
        assert_eq!(key_of(&s).unwrap()[0], 1);
        assert_eq!(key_of(&crate::b58check(113, &h)), None);
        let t = [1u8; 32];
        assert_eq!(internal(&shown(&t)).unwrap(), t);
    }
}
