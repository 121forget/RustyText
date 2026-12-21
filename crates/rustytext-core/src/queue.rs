//! Bounded event queue with drop-oldest overflow accounting.
//!
//! The hook callback pushes into this queue and must never block or grow
//! memory; when full, the oldest pending event is dropped and counted so the
//! loss is observable in diagnostics.

use std::collections::VecDeque;

/// Fixed-capacity FIFO queue. A capacity of zero is treated as one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedQueue<T> {
    capacity: usize,
    items: VecDeque<T>,
    dropped_oldest: u64,
}

impl<T> BoundedQueue<T> {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            capacity,
            items: VecDeque::with_capacity(capacity),
            dropped_oldest: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Number of events dropped because the queue was full.
    pub fn dropped_oldest(&self) -> u64 {
        self.dropped_oldest
    }

    /// Pushes an item. Returns the evicted oldest item when the queue was
    /// already at capacity, and increments the drop counter.
    pub fn push(&mut self, item: T) -> Option<T> {
        let evicted = if self.items.len() >= self.capacity {
            let oldest = self.items.pop_front();
            if oldest.is_some() {
                self.dropped_oldest = self.dropped_oldest.saturating_add(1);
            }
            oldest
        } else {
            None
        };
        self.items.push_back(item);
        evicted
    }

    pub fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_and_pop_preserve_fifo_order() {
        let mut queue = BoundedQueue::new(3);
        assert!(queue.push(1).is_none());
        assert!(queue.push(2).is_none());
        assert!(queue.push(3).is_none());
        assert_eq!(queue.len(), 3);
        assert_eq!(queue.dropped_oldest(), 0);
        assert_eq!(queue.pop(), Some(1));
        assert_eq!(queue.pop(), Some(2));
        assert_eq!(queue.pop(), Some(3));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn full_queue_drops_oldest_and_counts_each_eviction() {
        let mut queue = BoundedQueue::new(3);
        assert!(queue.push(1).is_none());
        assert!(queue.push(2).is_none());
        assert!(queue.push(3).is_none());
        assert_eq!(queue.push(4), Some(1));
        assert_eq!(queue.push(5), Some(2));
        assert_eq!(queue.len(), 3);
        assert_eq!(queue.dropped_oldest(), 2);
        assert_eq!(queue.pop(), Some(3));
        assert_eq!(queue.pop(), Some(4));
        assert_eq!(queue.pop(), Some(5));
    }

    #[test]
    fn capacity_zero_is_clamped_to_one_and_never_grows() {
        let mut queue = BoundedQueue::new(0);
        assert_eq!(queue.capacity(), 1);
        assert!(queue.push("a").is_none());
        assert_eq!(queue.push("b"), Some("a"));
        assert_eq!(queue.push("c"), Some("b"));
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.dropped_oldest(), 2);
        assert_eq!(queue.pop(), Some("c"));
    }

    #[test]
    fn clear_empties_queue_but_preserves_drop_counter() {
        let mut queue = BoundedQueue::new(2);
        queue.push(1);
        queue.push(2);
        queue.push(3);
        assert_eq!(queue.dropped_oldest(), 1);
        queue.clear();
        assert!(queue.is_empty());
        assert_eq!(queue.dropped_oldest(), 1);
        assert!(queue.push(4).is_none());
        assert_eq!(queue.pop(), Some(4));
    }
}
