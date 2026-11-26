//! Bounded cumulative-ACK windows; reserved sequence IDs never enter the ring.
use crate::{Error, Result, protocol::SEQUENCE_MODULUS};
use std::collections::{BTreeMap, VecDeque};

pub const WINDOW_SIZE: usize = 62;
fn distance(from: u16, to: u16) -> usize {
    (to as usize + SEQUENCE_MODULUS as usize - from as usize) % SEQUENCE_MODULUS as usize
}
fn advance(seq: u16) -> u16 {
    ((seq as u32 + 1) % SEQUENCE_MODULUS as u32) as u16
}

#[derive(Debug)]
pub struct SendWindow<T> {
    first: u16,
    next: u16,
    queue: VecDeque<T>,
}
impl<T> Default for SendWindow<T> {
    fn default() -> Self {
        Self {
            first: 0,
            next: 0,
            queue: VecDeque::new(),
        }
    }
}
impl<T> SendWindow<T> {
    pub fn is_full(&self) -> bool {
        self.queue.len() >= WINDOW_SIZE
    }
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
    pub fn len(&self) -> usize {
        self.queue.len()
    }
    pub fn push(&mut self, value: T) -> Result<u16> {
        if self.is_full() {
            return Err(Error::WindowFull);
        }
        let seq = self.next;
        self.next = advance(self.next);
        self.queue.push_back(value);
        Ok(seq)
    }
    /// Ignore stale, future and reserved acknowledgments.
    pub fn acknowledge(&mut self, seq: u16) -> usize {
        if seq >= SEQUENCE_MODULUS {
            return 0;
        }
        let count = distance(self.first, seq) + 1;
        if count > self.queue.len() {
            return 0;
        }
        self.queue.drain(..count);
        self.first = advance(seq);
        count
    }
    pub fn iter(&self) -> impl Iterator<Item = (u16, &T)> {
        self.queue.iter().enumerate().map(|(i, value)| {
            (
                ((self.first as usize + i) % SEQUENCE_MODULUS as usize) as u16,
                value,
            )
        })
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug)]
pub struct ReceiveWindow<T> {
    expected: u16,
    entries: BTreeMap<u16, T>,
}
impl<T> Default for ReceiveWindow<T> {
    fn default() -> Self {
        Self {
            expected: 0,
            entries: BTreeMap::new(),
        }
    }
}
impl<T> ReceiveWindow<T> {
    pub fn expected(&self) -> u16 {
        self.expected
    }
    pub fn last_ack(&self) -> u16 {
        if self.expected == 0 {
            SEQUENCE_MODULUS - 1
        } else {
            self.expected - 1
        }
    }
    pub fn push(&mut self, seq: u16, value: T) -> bool {
        if seq >= SEQUENCE_MODULUS || distance(self.expected, seq) >= WINDOW_SIZE {
            return false;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = self.entries.entry(seq) {
            entry.insert(value);
            true
        } else {
            false
        }
    }
    pub fn pop(&mut self) -> Option<T> {
        let value = self.entries.remove(&self.expected)?;
        self.expected = advance(self.expected);
        Some(value)
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
