//! Work on the next blocks ahead of the one that is being indexed: several threads read, parse and look things up, the
//! indexer takes the results strictly in height order. What is held is bounded in bytes. Heights are claimed and handed
//! over in pieces: with millions of tiny blocks one lock and one wake-up per block would cost more than the work.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Condvar, Mutex};

/// heights a worker claims at once
const PIECE: u32 = 64;
/// how far ahead of the indexer a worker may claim
const FAR: u32 = 4096;

struct Piece<T> {
    made: VecDeque<Option<T>>,
    bytes: usize,
}

struct State<T> {
    /// the next height a worker claims
    claim: u32,
    /// the next height the indexer has not got yet
    want: u32,
    /// by the first height
    ready: BTreeMap<u32, Piece<T>>,
    bytes: usize,
    closed: bool,
}

struct Shared<T> {
    s: Mutex<State<T>>,
    /// the indexer waits here for `want`
    made: Condvar,
    /// the workers wait here for room
    room: Condvar,
}

/// The results, in height order
pub struct Next<'a, T> {
    shared: &'a Shared<T>,
    to: u32,
    have: VecDeque<Option<T>>,
}

impl<T> Next<'_, T> {
    /// The result for the next height; None = the range is done, or `make` gave nothing for it
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<T> {
        if let Some(v) = self.have.pop_front() {
            return v;
        }
        let mut g = self.shared.s.lock().unwrap();
        if g.want > self.to {
            return None;
        }
        loop {
            let want = g.want;
            if let Some(p) = g.ready.remove(&want) {
                g.bytes -= p.bytes;
                g.want += p.made.len() as u32;
                drop(g);
                self.shared.room.notify_all();
                self.have = p.made;
                return self.have.pop_front().flatten();
            }
            g = self.shared.made.wait(g).unwrap();
        }
    }
}

/// Ends the workers, also when the indexer leaves early or panics
struct Close<'a, T>(&'a Shared<T>);

impl<T> Drop for Close<'_, T> {
    fn drop(&mut self) {
        self.0.s.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.0.room.notify_all();
    }
}

/// `make` for every height from..=to on `threads` threads (its result and about how many bytes it holds), at most about
/// `max_bytes` waiting; `body` takes the results in order.
pub fn run<T: Send, R>(from: u32, to: u32, threads: usize, max_bytes: usize, make: impl Fn(u32) -> Option<(T, usize)> + Sync, body: impl FnOnce(&mut Next<T>) -> R) -> R {
    let shared = Shared { s: Mutex::new(State { claim: from, want: from, ready: BTreeMap::new(), bytes: 0, closed: false }), made: Condvar::new(), room: Condvar::new() };
    let (shared, make) = (&shared, &make);
    std::thread::scope(|scope| {
        let _close = Close(shared);
        for _ in 0..threads.max(1) {
            scope.spawn(move || loop {
                let (mut h, last) = {
                    let mut g = shared.s.lock().unwrap();
                    while !g.closed && g.claim <= to && g.claim != g.want && (g.bytes >= max_bytes || g.claim - g.want >= FAR) {
                        g = shared.room.wait(g).unwrap();
                    }
                    if g.closed || g.claim > to {
                        return;
                    }
                    let h = g.claim;
                    let last = h.saturating_add(PIECE - 1).min(to);
                    g.claim = last + 1;
                    (h, last)
                };
                while h <= last {
                    // big blocks: handed over in smaller pieces
                    let (first, mut p) = (h, Piece { made: VecDeque::new(), bytes: 0 });
                    while h <= last && p.bytes <= max_bytes / 16 {
                        // a panic must not leave the indexer waiting: it gets nothing for this height
                        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(h))).ok().flatten();
                        let (v, n) = made.map_or((None, 0), |(v, n)| (Some(v), n));
                        p.made.push_back(v);
                        p.bytes += n;
                        h += 1;
                    }
                    let mut g = shared.s.lock().unwrap();
                    g.bytes += p.bytes;
                    g.ready.insert(first, p);
                    if g.want == first {
                        shared.made.notify_one();
                    }
                    // no room: waits, but never with the height the indexer needs next
                    while h <= last && !g.closed && g.want != h && g.bytes >= max_bytes {
                        g = shared.room.wait(g).unwrap();
                    }
                    if g.closed {
                        return;
                    }
                }
            });
        }
        body(&mut Next { shared, to, have: VecDeque::new() })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_order_whatever_finishes_first() {
        let got = run(5, 3000, 4, 5_000, |h| {
            if h % 7 == 0 {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            Some((h * 2, 100))
        }, |n| std::iter::from_fn(|| n.next()).collect::<Vec<_>>());
        assert_eq!(got, (5..=3000).map(|h| h * 2).collect::<Vec<_>>());
    }

    #[test]
    fn ends_when_the_indexer_leaves_or_a_height_is_missing() {
        assert_eq!(run(1, u32::MAX - 1, 3, 1_000, |h| Some((h, 10)), |n| (n.next(), n.next())), (Some(1), Some(2)));
        assert_eq!(run(1, 10, 3, 1_000, |h| (h < 3).then_some((h, 10)), |n| (n.next(), n.next(), n.next())), (Some(1), Some(2), None));
        assert_eq!(run(1, 3, 2, 1_000, |h| if h == 2 { panic!("test") } else { Some((h, 1)) }, |n| (n.next(), n.next(), n.next())), (Some(1), None, Some(3)));
        // one result larger than the bound still passes
        assert_eq!(run(1, 4, 2, 10, |h| Some((h, 1_000_000)), |n| std::iter::from_fn(|| n.next()).count()), 4);
    }
}
