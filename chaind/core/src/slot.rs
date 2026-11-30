//! The init slot, fixed in code: only ONE chain at a time may do its first big sync (stage Init: the headers, then the
//! raw blocks up to them). The others wait. A chain takes the slot when it starts to download blocks in Init and gives
//! it back when it goes Live (or is stopped). It is the core's alone: a module's index run does not hold it, so the core
//! goes on to the next chain while a module indexes what is already on disk.

use std::sync::Mutex;

#[derive(Default)]
pub struct InitSlot {
    holder: Mutex<Option<String>>,
}

impl InitSlot {
    pub fn new() -> InitSlot {
        InitSlot::default()
    }

    /// Take the slot for `chain` if it is free (or already its): true = this chain may download now.
    pub fn try_take(&self, chain: &str) -> bool {
        let mut h = self.holder.lock().unwrap();
        match h.as_deref() {
            Some(c) => c == chain,
            None => {
                *h = Some(chain.to_string());
                true
            }
        }
    }

    pub fn holder(&self) -> Option<String> {
        self.holder.lock().unwrap().clone()
    }

    /// Chain Live, stopped or removed: the slot is free.
    pub fn release(&self, chain: &str) {
        let mut h = self.holder.lock().unwrap();
        if h.as_deref() == Some(chain) {
            *h = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_chain_in_its_first_sync() {
        let s = InitSlot::new();
        assert!(s.try_take("a"));
        assert!(!s.try_take("b")); // b waits
        assert!(s.try_take("a")); // a keeps it
        assert_eq!(s.holder().as_deref(), Some("a"));
    }

    #[test]
    fn release_frees_only_for_the_holder() {
        let s = InitSlot::new();
        assert!(s.try_take("a"));
        s.release("b"); // not the holder: nothing happens
        assert!(!s.try_take("b"));
        s.release("a");
        assert_eq!(s.holder(), None);
        assert!(s.try_take("b")); // now b may start its first sync
    }
}
