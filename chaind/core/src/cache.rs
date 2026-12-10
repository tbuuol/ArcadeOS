//! A write buffer in memory over a table of the index, as Core's coins cache: while an index catches up, most coins
//! are spent within a few hundred blocks. What is made and removed again while the buffer holds it never reaches the
//! database. The buffer lives inside ONE write transaction: it is written into it (in key order) before the commit, or
//! thrown away with it, so the tables of the index never disagree on disk.
//!
//! It holds changes only. A key it does not know is asked from the database by the caller.

use std::collections::HashMap;
use std::hash::Hash;

enum Slot {
    /// the database does not have this key: removing it leaves nothing to write
    Fresh(Box<[u8]>),
    /// the database may have this key: the new value, None = delete it
    Dirty(Option<Box<[u8]>>),
}

impl Slot {
    fn value(&self) -> Option<&[u8]> {
        match self {
            Slot::Fresh(v) => Some(v),
            Slot::Dirty(v) => v.as_deref(),
        }
    }
    fn len(&self) -> u64 {
        self.value().map_or(0, |v| v.len() as u64)
    }
}

/// What the buffer says about a key.
#[derive(Debug, PartialEq)]
pub enum Found<T> {
    Value(T),
    /// removed in the buffer, whatever the database still has
    Gone,
    /// not in the buffer: ask the database
    Unknown,
}

pub struct Cache<K> {
    map: HashMap<K, Slot>,
    /// bytes of the values held
    values: u64,
}

impl<K> Default for Cache<K> {
    fn default() -> Self {
        Cache { map: HashMap::new(), values: 0 }
    }
}

impl<K: Eq + Hash + Ord> Cache<K> {
    /// What it takes in memory: the values with the allocator's share, and the map's slots (it grows by doubling).
    pub fn bytes(&self) -> u64 {
        self.values + self.map.len() as u64 * 16 + self.map.capacity() as u64 * (std::mem::size_of::<(K, Slot)>() as u64 + 1)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&self, k: &K) -> Found<&[u8]> {
        match self.map.get(k) {
            None => Found::Unknown,
            Some(s) => s.value().map_or(Found::Gone, Found::Value),
        }
    }

    fn set(&mut self, k: K, s: Slot) {
        self.values += s.len();
        if let Some(old) = self.map.insert(k, s) {
            self.values -= old.len();
        }
    }

    /// Write a key the database may already have.
    pub fn put(&mut self, k: K, v: &[u8]) {
        let s = match self.map.get(&k) {
            Some(Slot::Fresh(_)) => Slot::Fresh(v.into()),
            _ => Slot::Dirty(Some(v.into())),
        };
        self.set(k, s);
    }

    /// Write a key the caller knows the database can not have (an output of a transaction that is not a coinbase: its
    /// id is new, as Core assumes too).
    pub fn put_new(&mut self, k: K, v: &[u8]) {
        let s = match self.map.get(&k) {
            Some(Slot::Dirty(_)) => Slot::Dirty(Some(v.into())),
            _ => Slot::Fresh(v.into()),
        };
        self.set(k, s);
    }

    /// Remove a key; its value if the buffer held one. Unknown: the database may have it, it is deleted there later.
    pub fn take(&mut self, k: K) -> Found<Box<[u8]>> {
        match self.map.remove(&k) {
            Some(Slot::Fresh(v)) => {
                self.values -= v.len() as u64;
                Found::Value(v)
            }
            Some(Slot::Dirty(v)) => {
                self.map.insert(k, Slot::Dirty(None));
                match v {
                    Some(v) => {
                        self.values -= v.len() as u64;
                        Found::Value(v)
                    }
                    None => Found::Gone,
                }
            }
            None => {
                self.map.insert(k, Slot::Dirty(None));
                Found::Unknown
            }
        }
    }

    /// Everything to write, in key order: a value, or None to delete. The buffer is empty afterwards.
    pub fn drain_sorted(&mut self) -> impl Iterator<Item = (K, Option<Box<[u8]>>)> {
        self.values = 0;
        let mut all: Vec<(K, Slot)> = std::mem::take(&mut self.map).into_iter().collect();
        all.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        all.into_iter().map(|(k, s)| match s {
            Slot::Fresh(v) => (k, Some(v)),
            Slot::Dirty(v) => (k, v),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn drained(c: &mut Cache<u32>) -> Vec<(u32, Option<Vec<u8>>)> {
        c.drain_sorted().map(|(k, v)| (k, v.map(|v| v.to_vec()))).collect()
    }

    #[test]
    fn what_is_made_and_removed_in_the_buffer_leaves_nothing() {
        let mut c = Cache::default();
        c.put_new(1u32, b"abc");
        assert_eq!(c.get(&1), Found::Value(&b"abc"[..]));
        assert_eq!(c.take(1), Found::Value(b"abc"[..].into()));
        assert_eq!(c.get(&1), Found::Unknown);
        assert!(c.is_empty() && c.values == 0);
        assert!(drained(&mut c).is_empty());
    }

    #[test]
    fn what_the_database_may_have_is_deleted_there() {
        let mut c = Cache::default();
        // never seen: a mark; a second look says gone, not "ask the database"
        assert_eq!(c.take(5u32), Found::Unknown);
        assert_eq!(c.get(&5), Found::Gone);
        assert_eq!(c.take(5), Found::Gone);
        // overwritten, then removed: still a delete
        c.put(3, b"x");
        assert_eq!(c.take(3), Found::Value(b"x"[..].into()));
        // removed, made again, removed: still a delete, also through put_new
        c.take(4);
        c.put_new(4, b"y");
        c.take(4);
        c.take(2);
        c.put_new(2, b"z");
        assert_eq!(drained(&mut c), vec![(2, Some(b"z".to_vec())), (3, None), (4, None), (5, None)]);
        assert_eq!(c.values, 0);
    }

    /// Random work over a small key space: buffer + database end as the database alone
    #[test]
    fn the_same_as_without_a_buffer() {
        let mut x = 88172645463325252u64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let (mut plain, mut db) = (BTreeMap::<u32, Vec<u8>>::new(), BTreeMap::<u32, Vec<u8>>::new());
        let mut c = Cache::<u32>::default();
        for _ in 0..200_000 {
            let k = (rnd() % 300) as u32;
            let v = vec![rnd() as u8; (rnd() % 40) as usize];
            match rnd() % 100 {
                0..=39 => {
                    if plain.contains_key(&k) {
                        c.put(k, &v);
                    } else {
                        c.put_new(k, &v);
                    }
                    plain.insert(k, v);
                }
                40..=89 => {
                    let got = match c.take(k) {
                        Found::Value(v) => Some(v.to_vec()),
                        Found::Gone => None,
                        Found::Unknown => db.get(&k).cloned(),
                    };
                    assert_eq!(got, plain.remove(&k));
                }
                90..=98 => {
                    let got = match c.get(&k) {
                        Found::Value(v) => Some(v.to_vec()),
                        Found::Gone => None,
                        Found::Unknown => db.get(&k).cloned(),
                    };
                    assert_eq!(got.as_ref(), plain.get(&k));
                    assert_eq!(c.values, c.map.values().map(Slot::len).sum::<u64>());
                }
                _ if rnd() % 20 == 0 => {
                    for (k, v) in c.drain_sorted() {
                        match v {
                            Some(v) => db.insert(k, v.to_vec()),
                            None => db.remove(&k),
                        };
                    }
                    assert_eq!(db, plain);
                }
                _ => {}
            }
        }
    }
}
