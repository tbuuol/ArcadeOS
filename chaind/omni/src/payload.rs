//! Die Felder einer Omni-Nutzlast je Typ (interpret_* in omnicore/tx.cpp), Spezifikation omni-decoder-spec.md §5.
//! Alle Zahlen big-endian. Jede Version wird gelesen (welche gilt, entscheidet erst die Logik). Bytes hinter der
//! Nutzlast zaehlen als 0 (wie das genullte pkt-Feld im C++); zusaetzliche Bytes am Ende sind erlaubt. Ein Typ, den der
//! Regelsatz nicht kennt, oder eine zu kurze Nutzlast: None (= im C++ -9002, gar nicht verbucht).

use crate::params::{OmniNet, Rules};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    SimpleSend { property: u32, amount: u64 },
    SendToOwners { property: u32, amount: u64, distribution_property: Option<u32> },
    SendAll { ecosystem: u8 },
    SendNonFungible { property: u32, token_start: u64, token_end: u64 },
    DexSellOffer { property: u32, amount_for_sale: u64, amount_desired: u64, block_time_limit: u8, min_fee: u64, subaction: Option<u8> },
    DexAccept { property: u32, amount: u64 },
    MetaDexTrade { property: u32, amount: u64, desired_property: u32, desired_amount: u64 },
    MetaDexCancelPrice { property: u32, amount: u64, desired_property: u32, desired_amount: u64 },
    MetaDexCancelPair { property: u32, desired_property: u32 },
    MetaDexCancelEcosystem { ecosystem: u8 },
    CreateFixed { sp: Sp, amount: u64 },
    CreateCrowdsale { sp: Sp, property_desired: u32, tokens_per_unit: u64, deadline: u64, early_bird: u8, issuer_percentage: u8 },
    CloseCrowdsale { property: u32 },
    CreateManaged { sp: Sp },
    Grant { property: u32, amount: u64, data: Vec<u8> },
    Revoke { property: u32, amount: u64 },
    ChangeIssuer { property: u32 },
    EnableFreezing { property: u32 },
    DisableFreezing { property: u32 },
    AddDelegate { property: u32 },
    RemoveDelegate { property: u32 },
    /// Freeze/Unfreeze: die Adresse steht in der Nutzlast (sie wird der Empfaenger)
    Freeze { property: u32, amount: u64, address: String },
    Unfreeze { property: u32, amount: u64, address: String },
    AnyData { data: Vec<u8> },
    SetNonFungibleData { property: u32, token_start: u64, token_end: u64, issuer_data: bool, data: Vec<u8> },
    Deactivation { feature: u16 },
    Activation { feature: u16, activation_block: u32, min_client_version: u32 },
    Alert { alert_type: u16, expiry: u32, message: Vec<u8> },
}

/// Die gemeinsamen Felder einer neuen Property (50, 51, 54)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sp {
    pub ecosystem: u8,
    pub prop_type: u16,
    pub prev_prop_id: u32,
    pub category: Vec<u8>,
    pub subcategory: Vec<u8>,
    pub name: Vec<u8>,
    pub url: Vec<u8>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub version: u16,
    pub tx_type: u16,
    pub body: Body,
}

/// Die Nutzlast lesen wie das C++ (pkt mit Nullen dahinter)
struct Reader<'a> {
    p: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&self, i: usize) -> u8 {
        self.p.get(i).copied().unwrap_or(0)
    }
    fn u8_at(&self, i: usize) -> u8 {
        self.byte(i)
    }
    fn u16_at(&self, i: usize) -> u16 {
        u16::from_be_bytes([self.byte(i), self.byte(i + 1)])
    }
    fn u32_at(&self, i: usize) -> u32 {
        u32::from_be_bytes([self.byte(i), self.byte(i + 1), self.byte(i + 2), self.byte(i + 3)])
    }
    fn u64_at(&self, i: usize) -> u64 {
        let mut b = [0u8; 8];
        for (k, x) in b.iter_mut().enumerate() {
            *x = self.byte(i + k);
        }
        u64::from_be_bytes(b)
    }
    /// std::string(p): bis zur ersten 0 (hinter der Nutzlast sind alle Bytes 0); gespeichert hoechstens 255 Bytes,
    /// weiter geht es um die volle Laenge + 1
    fn cstring(&mut self) -> Vec<u8> {
        let start = self.at;
        let mut end = start;
        while end < self.p.len() && self.p[end] != 0 {
            end += 1;
        }
        let s = self.p.get(start..end).unwrap_or(&[]).to_vec();
        self.at = end + 1;
        s.into_iter().take(255).collect()
    }
    /// isOverrun: (p - pkt) > pkt_size
    fn overrun(&self) -> bool {
        self.at > self.p.len()
    }
}

/// HashToAddress: nur die P2PKH-Version oder die P2SH-Version der Nutzlast (OmniLite: 5/196), sonst nichts
fn hash_to_address(net: &OmniNet, version: u8, hash: &[u8]) -> Option<String> {
    if version == net.p2pkh {
        Some(crate::base58::encode_check(net.p2pkh, hash))
    } else if version == net.p2sh_payload {
        Some(crate::base58::encode_check(net.p2sh, hash))
    } else {
        None
    }
}

fn sp(r: &mut Reader) -> Sp {
    let (ecosystem, prop_type, prev_prop_id) = (r.u8_at(4), r.u16_at(5), r.u32_at(7));
    r.at = 11;
    let category = r.cstring();
    let subcategory = r.cstring();
    let name = r.cstring();
    let url = r.cstring();
    let data = r.cstring();
    Sp { ecosystem, prop_type, prev_prop_id, category, subcategory, name, url, data }
}

/// Die Felder lesen (interpret_Transaction)
pub fn interpret(net: &OmniNet, payload: &[u8]) -> Option<Packet> {
    let size = payload.len();
    if size < 4 {
        return None;
    }
    let mut r = Reader { p: payload, at: 0 };
    let version = r.u16_at(0);
    let tx_type = r.u16_at(2);
    let core = net.rules == Rules::OmniCore;
    let need = |n: usize| (size >= n).then_some(());
    let body = match tx_type {
        0 => {
            need(16)?;
            Body::SimpleSend { property: r.u32_at(4), amount: r.u64_at(8) }
        }
        3 => {
            need(if version == 0 { 16 } else { 20 })?;
            Body::SendToOwners { property: r.u32_at(4), amount: r.u64_at(8), distribution_property: (version > 0).then(|| r.u32_at(16)) }
        }
        4 => {
            need(5)?;
            Body::SendAll { ecosystem: r.u8_at(4) }
        }
        5 => {
            need(24)?;
            Body::SendNonFungible { property: r.u32_at(4), token_start: r.u64_at(8), token_end: r.u64_at(16) }
        }
        20 => {
            need(if version == 0 { 33 } else { 34 })?;
            Body::DexSellOffer {
                property: r.u32_at(4),
                amount_for_sale: r.u64_at(8),
                amount_desired: r.u64_at(16),
                block_time_limit: r.u8_at(24),
                min_fee: r.u64_at(25),
                subaction: (version > 0).then(|| r.u8_at(33)),
            }
        }
        22 => {
            need(16)?;
            Body::DexAccept { property: r.u32_at(4), amount: r.u64_at(8) }
        }
        25 if core => {
            need(28)?;
            Body::MetaDexTrade { property: r.u32_at(4), amount: r.u64_at(8), desired_property: r.u32_at(16), desired_amount: r.u64_at(20) }
        }
        26 if core => {
            need(28)?;
            Body::MetaDexCancelPrice { property: r.u32_at(4), amount: r.u64_at(8), desired_property: r.u32_at(16), desired_amount: r.u64_at(20) }
        }
        27 if core => {
            need(12)?;
            Body::MetaDexCancelPair { property: r.u32_at(4), desired_property: r.u32_at(8) }
        }
        28 if core => {
            need(5)?;
            Body::MetaDexCancelEcosystem { ecosystem: r.u8_at(4) }
        }
        50 => {
            need(25)?;
            let sp = sp(&mut r);
            let amount = r.u64_at(r.at);
            r.at += 8;
            if r.overrun() {
                return None;
            }
            Body::CreateFixed { sp, amount }
        }
        51 => {
            need(39)?;
            let sp = sp(&mut r);
            let at = r.at;
            let b = Body::CreateCrowdsale {
                sp,
                property_desired: r.u32_at(at),
                tokens_per_unit: r.u64_at(at + 4),
                deadline: r.u64_at(at + 12),
                early_bird: r.u8_at(at + 20),
                issuer_percentage: r.u8_at(at + 21),
            };
            r.at = at + 22;
            if r.overrun() {
                return None;
            }
            b
        }
        53 => {
            need(8)?;
            Body::CloseCrowdsale { property: r.u32_at(4) }
        }
        54 => {
            need(17)?;
            let sp = sp(&mut r);
            if r.overrun() {
                return None;
            }
            Body::CreateManaged { sp }
        }
        55 => {
            need(16)?;
            r.at = 16;
            let data = r.cstring();
            Body::Grant { property: r.u32_at(4), amount: r.u64_at(8), data }
        }
        56 => {
            need(16)?;
            Body::Revoke { property: r.u32_at(4), amount: r.u64_at(8) }
        }
        70 => {
            need(8)?;
            Body::ChangeIssuer { property: r.u32_at(4) }
        }
        71 => {
            need(8)?;
            Body::EnableFreezing { property: r.u32_at(4) }
        }
        72 => {
            need(8)?;
            Body::DisableFreezing { property: r.u32_at(4) }
        }
        73 if core => {
            need(8)?;
            Body::AddDelegate { property: r.u32_at(4) }
        }
        74 if core => {
            need(8)?;
            Body::RemoveDelegate { property: r.u32_at(4) }
        }
        185 | 186 => {
            need(37)?;
            let address = hash_to_address(net, r.u8_at(16), &payload[17..37])?;
            let (property, amount) = (r.u32_at(4), r.u64_at(8));
            if tx_type == 185 {
                Body::Freeze { property, amount, address }
            } else {
                Body::Unfreeze { property, amount, address }
            }
        }
        200 => Body::AnyData { data: payload[4..].to_vec() },
        201 => {
            need(25)?;
            r.at = 25;
            let data = r.cstring();
            Body::SetNonFungibleData { property: r.u32_at(4), token_start: r.u64_at(8), token_end: r.u64_at(16), issuer_data: r.u8_at(24) != 0, data }
        }
        65533 => {
            need(6)?;
            Body::Deactivation { feature: r.u16_at(4) }
        }
        65534 => {
            need(14)?;
            Body::Activation { feature: r.u16_at(4), activation_block: r.u32_at(6), min_client_version: r.u32_at(10) }
        }
        65535 => {
            need(11)?;
            r.at = 10;
            let message = r.cstring();
            Body::Alert { alert_type: r.u16_at(4), expiry: r.u32_at(6), message }
        }
        _ => return None,
    };
    Some(Packet { version, tx_type, body })
}
