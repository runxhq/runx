//! What this process holds of what it derives, each by the key its inputs
//! give, and let go of once nothing asked for it between two sweeps. A host
//! that runs for long sweeps as it lets go of what else it holds
//! ([`crate::sweep_held`]), so nothing held outlives its use, however many
//! workspaces, packages or documents the process met.
//!
//! A hold gives back what it was given. Whether that still stands is its
//! user's to say, from the same inputs it was derived from, and outside the
//! lock: confirming may read the file system, which no other reader waits on.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Values held by key, each marked when asked for.
pub(crate) struct Holds<K, V>(Mutex<BTreeMap<K, Held<V>>>);

struct Held<V> {
    value: V,
    asked: bool,
}

impl<K: Ord, V: Clone> Holds<K, V> {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }

    fn held(&self) -> MutexGuard<'_, BTreeMap<K, Held<V>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What's held for `key`, marked as asked for.
    pub(crate) fn get(&self, key: &K) -> Option<V> {
        self.held().get_mut(key).map(|held| {
            held.asked = true;
            held.value.clone()
        })
    }

    /// Hold `value` for `key`, in place of what was held for it.
    pub(crate) fn hold(&self, key: K, value: V) {
        self.held().insert(key, Held { value, asked: true });
    }

    /// Let go of what no one asked for since the sweep before.
    pub(crate) fn sweep(&self) {
        self.held()
            .retain(|_, held| std::mem::replace(&mut held.asked, false));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.held().len()
    }
}

/// What `document` parses to by `parse`, held by the digest of its bytes: the
/// same bytes always parse alike, so a parse is never stale.
pub(crate) fn parsed<T: Clone>(
    holds: &Holds<[u8; 32], Result<T, String>>,
    document: &str,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<T, String> {
    use sha2::Digest as _;
    let key: [u8; 32] = sha2::Sha256::digest(document.as_bytes()).into();
    if let Some(parsed) = holds.get(&key) {
        return parsed;
    }
    let parsed = parse(document);
    holds.hold(key, parsed.clone());
    parsed
}

#[cfg(test)]
mod tests {
    use super::{Holds, parsed};

    #[test]
    fn the_same_bytes_are_parsed_once() {
        let holds = Holds::new();
        let parses = std::cell::Cell::new(0);
        let parse = |document: &str| {
            parses.set(parses.get() + 1);
            Ok(document.len())
        };
        assert_eq!(parsed(&holds, "name: a", parse), Ok(7));
        assert_eq!(parsed(&holds, "name: a", parse), Ok(7));
        assert_eq!(parsed(&holds, "name: bb", parse), Ok(8));
        assert_eq!(parses.get(), 2, "each distinct document parsed once");
    }

    #[test]
    fn what_no_one_asked_for_between_two_sweeps_is_let_go() {
        let holds = Holds::<u8, u8>::new();
        holds.hold(1, 10);
        holds.hold(2, 20);
        holds.sweep();
        assert_eq!(holds.get(&1), Some(10), "a sweep keeps what was just held");
        holds.sweep();
        assert_eq!(holds.len(), 1, "what wasn't asked for since goes");
        assert_eq!(holds.get(&2), None);
        assert_eq!(holds.get(&1), Some(10));
    }
}
