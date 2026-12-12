//! What ended here, kept for a while after: the orders, with how much each
//! counted as filled, and the fills counted. A report of one replayed after
//! a reconnect is checked against these, not assumed already counted.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// How many entries each ledger keeps; the oldest go first.
const LEDGER_CAPACITY: usize = 4096;

/// A map that keeps only its newest `LEDGER_CAPACITY` entries.
#[derive(Clone, Debug)]
pub(super) struct Ledger<K, V> {
    entries: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Clone + Eq + Hash, V> Default for Ledger<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: Clone + Eq + Hash, V> Ledger<K, V> {
    pub(super) fn insert(&mut self, key: K, value: V) {
        if self.entries.insert(key.clone(), value).is_some() {
            return;
        }
        self.order.push_back(key);
        if self.order.len() > LEDGER_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
    }

    pub(super) fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    pub(super) fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }
}
