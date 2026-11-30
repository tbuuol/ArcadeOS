//! Who an output belongs to, as the index groups it: the address the script pays to, as a fixed 33 bytes (one kind
//! byte, then a 20- or 32-byte hash or key, zero-padded). The same owner is the same key, whatever its UTXOs: the
//! index keeps an owner ONCE and its UTXOs together under it.

use arcade_chain::hash::sha256;

pub const OWNER_LEN: usize = 33;
pub type Owner = [u8; OWNER_LEN];

pub const P2PKH: u8 = 0;
pub const P2SH: u8 = 1;
// 2 and 3: a compressed public key (its first byte is the kind), 32 bytes of x follow
pub const P2WPKH: u8 = 4;
pub const P2WSH: u8 = 5;
pub const TAPROOT: u8 = 6;
/// any other script: the first 32 bytes of its sha256
pub const OTHER: u8 = 0xfe;

fn make(kind: u8, data: &[u8]) -> Owner {
    let mut o = [0u8; OWNER_LEN];
    o[0] = kind;
    o[1..1 + data.len()].copy_from_slice(data);
    o
}

/// The owner of an output script; None for what nobody can spend (OP_RETURN).
pub fn owner_of(s: &[u8]) -> Option<Owner> {
    if s.first() == Some(&0x6a) {
        return None;
    }
    Some(match s {
        [0x76, 0xa9, 20, rest @ ..] if s.len() == 25 && rest[20..] == [0x88, 0xac] => make(P2PKH, &s[3..23]),
        [0xa9, 20, rest @ ..] if s.len() == 23 && rest[20] == 0x87 => make(P2SH, &s[2..22]),
        [33, p, rest @ ..] if s.len() == 35 && (*p == 2 || *p == 3) && rest[32] == 0xac => make(*p, &s[2..34]),
        [0x00, 20, ..] if s.len() == 22 => make(P2WPKH, &s[2..22]),
        [0x00, 32, ..] if s.len() == 34 => make(P2WSH, &s[2..34]),
        [0x51, 32, ..] if s.len() == 34 => make(TAPROOT, &s[2..34]),
        _ => make(OTHER, &sha256(s)),
    })
}

/// The script an owner stands for, made again (so the index never stores a standard script); None for OTHER (its
/// script is kept whole beside it).
pub fn script_of_owner(o: &Owner) -> Option<Vec<u8>> {
    let (h20, h32) = (&o[1..21], &o[1..33]);
    let mut s = Vec::with_capacity(35);
    match o[0] {
        P2PKH => {
            s.extend([0x76, 0xa9, 20]);
            s.extend_from_slice(h20);
            s.extend([0x88, 0xac]);
        }
        P2SH => {
            s.extend([0xa9, 20]);
            s.extend_from_slice(h20);
            s.push(0x87);
        }
        2 | 3 => {
            s.extend([33, o[0]]);
            s.extend_from_slice(h32);
            s.push(0xac);
        }
        P2WPKH => {
            s.extend([0x00, 20]);
            s.extend_from_slice(h20);
        }
        P2WSH => {
            s.extend([0x00, 32]);
            s.extend_from_slice(h32);
        }
        TAPROOT => {
            s.extend([0x51, 32]);
            s.extend_from_slice(h32);
        }
        _ => return None,
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_scripts() {
        let mut p2pkh = vec![0x76, 0xa9, 20];
        p2pkh.extend([7u8; 20]);
        p2pkh.extend([0x88, 0xac]);
        let o = owner_of(&p2pkh).unwrap();
        assert_eq!(o[0], P2PKH);
        assert_eq!(&o[1..21], &[7u8; 20]);
        assert_eq!(&o[21..], &[0u8; 12]);

        let mut p2sh = vec![0xa9, 20];
        p2sh.extend([8u8; 20]);
        p2sh.push(0x87);
        assert_eq!(owner_of(&p2sh).unwrap()[0], P2SH);

        let mut wpkh = vec![0x00, 20];
        wpkh.extend([9u8; 20]);
        assert_eq!(owner_of(&wpkh).unwrap()[0], P2WPKH);

        let mut tr = vec![0x51, 32];
        tr.extend([1u8; 32]);
        let o = owner_of(&tr).unwrap();
        assert_eq!(o[0], TAPROOT);
        assert_eq!(&o[1..], &[1u8; 32]);
    }

    #[test]
    fn same_script_same_owner_different_script_different_owner() {
        let a = [0x51u8, 0x52, 0x93];
        let b = [0x51u8, 0x52, 0x94];
        assert_eq!(owner_of(&a), owner_of(&a));
        assert_ne!(owner_of(&a), owner_of(&b));
        assert_eq!(owner_of(&a).unwrap()[0], OTHER);
    }

    #[test]
    fn a_standard_script_is_made_again_from_its_owner() {
        let mut v = vec![];
        let mut p2pkh = vec![0x76, 0xa9, 20];
        p2pkh.extend([7u8; 20]);
        p2pkh.extend([0x88, 0xac]);
        v.push(p2pkh);
        let mut p2sh = vec![0xa9, 20];
        p2sh.extend([8u8; 20]);
        p2sh.push(0x87);
        v.push(p2sh);
        let mut pk = vec![33, 3];
        pk.extend([5u8; 32]);
        pk.push(0xac);
        v.push(pk);
        let mut wpkh = vec![0x00, 20];
        wpkh.extend([9u8; 20]);
        v.push(wpkh);
        let mut wsh = vec![0x00, 32];
        wsh.extend([4u8; 32]);
        v.push(wsh);
        let mut tr = vec![0x51, 32];
        tr.extend([1u8; 32]);
        v.push(tr);
        for s in v {
            assert_eq!(script_of_owner(&owner_of(&s).unwrap()).unwrap(), s);
        }
        assert_eq!(script_of_owner(&owner_of(&[0x51, 0x52, 0x93]).unwrap()), None); // OTHER: kept whole instead
    }

    #[test]
    fn op_return_has_no_owner() {
        assert_eq!(owner_of(&[0x6a, 4, 1, 2, 3, 4]), None);
    }
}
