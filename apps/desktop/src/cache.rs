//! Bounded FIFO cache for background queries.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

pub(crate) struct Bounded<K, V> {
    pub(crate) items: HashMap<K, V>,
    pub(crate) order: VecDeque<K>,
    limit: usize,
}

impl<K: Eq + Hash + Clone, V> Bounded<K, V> {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            items: HashMap::new(),
            order: VecDeque::new(),
            limit,
        }
    }

    pub(crate) fn insert(&mut self, key: K, value: V) {
        if !self.items.contains_key(&key) {
            if self.items.len() >= self.limit
                && let Some(old) = self.order.pop_front()
            {
                self.items.remove(&old);
            }
            self.order.push_back(key.clone());
        }
        self.items.insert(key, value);
    }
}
