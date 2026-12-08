//! Speicher auf der NVMe (Plan K3: /state/arcnode/data):
//!   blocks.log   jeder angenommene Block, auf jedem Zweig, in der Reihenfolge der Annahme (arcade_arc::log::BlockLog:
//!                Laenge, Bytes, Pruefbytes; ein abgeschnittener Schreibvorgang wird beim Oeffnen gekuerzt). Bloecke
//!                so, wie die Kette sie haelt: die Blobs nur mit Kennung, ihre Bytes liegen in blobs/.
//!   blobs/       je Blob seine Bytes (<kennung>) und was die Kette ueber ihn sagt (<kennung>.meta)
//! Beim Start wird alles erneut gegen die Regeln gelesen (wie v1 "read back and checked again at start"); ein Umbau
//! ist damit nur die Kette selbst (sie kennt alle Zweige), nichts in der Datei wird umgeschrieben.

use std::path::{Path, PathBuf};

use arcade_arc::block::Block;
use arcade_arc::log::BlockLog;
use arcade_chain::Hash256;

pub struct Store {
    log: BlockLog,
    pub dir: PathBuf,
}

impl Store {
    /// Den Speicher in `dir` oeffnen (anlegen, wenn er fehlt): die gespeicherten Bloecke, aeltester zuerst
    pub fn open(dir: &Path, zero: &Hash256) -> Result<(Store, Vec<Block>), String> {
        std::fs::create_dir_all(dir.join("blobs")).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join("blocks.log");
        let (log, blocks) = BlockLog::open(&path, zero).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok((Store { log, dir: dir.to_path_buf() }, blocks))
    }

    /// Einen angenommenen Block anhaengen (ohne Blob-Bytes); auf der Platte, wenn es zurueckkommt
    pub fn append(&mut self, block: &Block) -> Result<(), String> {
        self.log.append(block).map_err(|e| format!("blocks.log: {e}"))
    }

    pub fn bytes(&self) -> u64 {
        dir_bytes(&self.dir)
    }
}

fn dir_bytes(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            _ => e.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_store_is_empty_and_belongs_to_its_chain() {
        let dir = std::env::temp_dir().join(format!("arcnode-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let zero = Hash256([7; 32]);
        let (_, b) = Store::open(&dir, &zero).unwrap();
        assert!(b.is_empty());
        assert!(dir.join("blobs").is_dir());
        // eine andere Kette liest diese Datei nicht
        assert!(Store::open(&dir, &Hash256([8; 32])).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Eine kleine Testkette (Stand-in-Zeitbeweis, drei eigene Halter): jeder Block so gespeichert, wie node::take es
    /// tut (wie die Kette ihn haelt), und nach dem erneuten Oeffnen derselbe Kopf, dieselben Coins, derselbe Index.
    #[test]
    fn stored_blocks_come_back_as_the_same_chain() {
        use arcade_arc::chain::{Accepted, Chain, FixedHolders, Genesis};
        use arcade_arc::params::{EPOCH_BLOCKS, TESTNET};
        use arcade_arc::time::StandIn;
        let net = arcade_arc::params::Net { rules: &[(1, 0), (2, 1_065)], ..TESTNET };
        let genesis = Genesis { time: 1_797_000_000, closed_list: [1; 32], final_list: [2; 32], beacon_1: [3; 32], beacon_2: [4; 32], difficulty: 1 << 40, code: None, ledger: None };
        let holders = || {
            let l: Vec<_> = [1u8, 2, 3].iter().map(|&w| (arcade_arc::vrf::public_key(&[w; 32]), (w as u64) << 30, [net.p2pkh_version; 21])).collect();
            FixedHolders::new(&net, &l).unwrap()
        };
        let mut c = Chain::new(net, &genesis, StandIn, holders(), &[]);
        let dir = std::env::temp_dir().join(format!("arcnode-replay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let zero = c.tip().id;
        let (mut s, _) = Store::open(&dir, &zero).unwrap();
        let late = genesis.time + 10_000_000;
        let mut ix = crate::index::Index::open(&dir.join("ix1")).unwrap();
        for _ in 0..120 {
            let tip = c.tip().clone();
            let seed = ((tip.height + 1) % EPOCH_BLOCKS == 0).then(|| {
                let (ch, steps) = c.draw_seed_task(&tip.id).unwrap();
                StandIn.prove(&ch, steps)
            });
            let best = [1u8, 2, 3].into_iter().min_by_key(|w| c.ticket(&[*w; 32], seed.as_ref()).unwrap().score).unwrap();
            let t = c.ticket(&[best; 32], seed.as_ref()).unwrap();
            let cb = arcade_arc::coins::coinbase(t.height, &t.prev, b"", &c.payouts());
            let b = t.seal(&net, &[best; 32], tip.time + 150, vec![cb], Vec::new(), StandIn.prove(&t.challenge, t.steps), seed);
            let id = b.id();
            assert!(matches!(c.accept(b, late), Ok(Accepted::Tip { .. })));
            let kept = c.block(&id).unwrap().clone();
            s.append(&kept).unwrap();
            ix.join(id, kept.header.height, kept.header.prev, &kept.txs).unwrap();
        }
        drop(s);
        let (_, blocks) = Store::open(&dir, &zero).unwrap();
        assert_eq!(blocks.len(), 120);
        let mut again = Chain::new(net, &genesis, StandIn, holders(), &[]);
        assert_eq!(arcade_arc::log::replay(&mut again, blocks), 0);
        assert_eq!(again.tip(), c.tip());
        assert_eq!(again.coins(), c.coins());
        let mut ix2 = crate::index::Index::open(&dir.join("ix2")).unwrap();
        for h in 1..=again.tip().height {
            let b = again.block(&again.id_at(h).unwrap()).unwrap();
            ix2.join(b.id(), h, b.header.prev, &b.txs).unwrap();
        }
        assert_eq!(ix2.txs(), ix.txs());
        assert!(dir.join("blocks.log").metadata().unwrap().len() > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Der Index auf der Platte folgt einem Umbau: er steht auf dem alten Zweig (wie nach einem Neustart, waehrend
    /// die Kette einen anderen nahm), node::catch_up nimmt ihn bis zur Gabelung zurueck und haengt den neuen an;
    /// danach gleicht er einem frisch gebauten Index.
    #[test]
    fn the_index_on_disk_follows_a_reorg() {
        use arcade_arc::chain::{Chain, FixedHolders, Genesis};
        use arcade_arc::params::{EPOCH_BLOCKS, TESTNET};
        use arcade_arc::time::StandIn;
        let net = arcade_arc::params::Net { rules: &[(1, 0), (2, 1_065)], ..TESTNET };
        let genesis = Genesis { time: 1_797_000_000, closed_list: [1; 32], final_list: [2; 32], beacon_1: [3; 32], beacon_2: [4; 32], difficulty: 1 << 40, code: None, ledger: None };
        let holders = || {
            let l: Vec<_> = [1u8, 2, 3].iter().map(|&w| (arcade_arc::vrf::public_key(&[w; 32]), (w as u64) << 30, [net.p2pkh_version; 21])).collect();
            FixedHolders::new(&net, &l).unwrap()
        };
        let late = genesis.time + 10_000_000;
        // n Bloecke auf den Kopf von c; `gap` verschiebt die Zeit (anderer Block, anderer Zweig)
        let grow = |c: &mut Chain<StandIn, FixedHolders>, n: u64, gap: u64| -> Vec<arcade_arc::block::Block> {
            let mut out = Vec::new();
            for _ in 0..n {
                let tip = c.tip().clone();
                let seed = ((tip.height + 1) % EPOCH_BLOCKS == 0).then(|| {
                    let (ch, steps) = c.draw_seed_task(&tip.id).unwrap();
                    StandIn.prove(&ch, steps)
                });
                let best = [1u8, 2, 3].into_iter().min_by_key(|w| c.ticket(&[*w; 32], seed.as_ref()).unwrap().score).unwrap();
                let t = c.ticket(&[best; 32], seed.as_ref()).unwrap();
                let cb = arcade_arc::coins::coinbase(t.height, &t.prev, b"", &c.payouts());
                let b = t.seal(&net, &[best; 32], tip.time + 150 + gap, vec![cb], Vec::new(), StandIn.prove(&t.challenge, t.steps), seed);
                c.accept(b.clone(), late).unwrap();
                out.push(b);
            }
            out
        };
        let dir = std::env::temp_dir().join(format!("arcnode-reorg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut a = Chain::new(net, &genesis, StandIn, holders(), &[]);
        let common = grow(&mut a, 40, 0);
        grow(&mut a, 20, 0);
        let mut ix = crate::index::Index::open(&dir.join("ix")).unwrap();
        assert_eq!(crate::node::catch_up(&a, &mut ix).unwrap(), (0, 60));
        assert_eq!(ix.tip(), Some((60, a.tip().id)));
        // ein anderer, laengerer Zweig ab Block 40
        let mut b = Chain::new(net, &genesis, StandIn, holders(), &[]);
        for x in &common {
            b.accept(x.clone(), late).unwrap();
        }
        let other = grow(&mut b, 30, 7);
        for x in other {
            a.accept(x, late).unwrap();
        }
        assert_eq!(a.tip().id, b.tip().id);
        // neu geoeffnet (wie nach einem Neustart): 20 Bloecke zurueck, 30 dazu
        drop(ix);
        let mut ix = crate::index::Index::open(&dir.join("ix")).unwrap();
        assert_eq!(crate::node::catch_up(&a, &mut ix).unwrap(), (20, 30));
        assert_eq!(ix.tip(), Some((70, a.tip().id)));
        let mut fresh = crate::index::Index::open(&dir.join("fresh")).unwrap();
        crate::node::catch_up(&a, &mut fresh).unwrap();
        assert_eq!(ix.txs(), fresh.txs());
        for h in 1..=a.tip().height {
            let blk = a.block(&a.id_at(h).unwrap()).unwrap();
            for t in &blk.txs {
                assert_eq!(ix.tx(&t.txid), Some((h, blk.id())));
                for o in &t.outputs {
                    assert_eq!(ix.history(&o.script_pubkey), fresh.history(&o.script_pubkey));
                }
            }
        }
        // die unverbrauchten Coins des Index sind genau die Coin-Menge der Kette
        let mut mine = ix.all_coins();
        mine.sort_by_key(|x| (x.0.txid.0, x.0.vout));
        let mut theirs: Vec<_> = a.coins().iter().map(|(op, c)| (*op, c.value)).collect();
        theirs.sort_by_key(|x| (x.0.txid.0, x.0.vout));
        assert_eq!(mine, theirs);
        // nichts mehr zu tun
        assert_eq!(crate::node::catch_up(&a, &mut ix).unwrap(), (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
