//! Packet-ID filtering compatible with PyCozmo's allow/deny sets.
use std::collections::BTreeSet;
#[derive(Debug, Default)]
pub struct Filter {
    allowed: BTreeSet<u16>,
    denied: BTreeSet<u16>,
}
impl Filter {
    pub fn allow_ids(&mut self, ids: impl IntoIterator<Item = u16>) {
        self.allowed.extend(ids);
    }
    pub fn deny_ids(&mut self, ids: impl IntoIterator<Item = u16>) {
        self.denied.extend(ids);
    }
    pub fn filter(&self, id: u16) -> bool {
        self.denied.contains(&id) || (!self.allowed.is_empty() && !self.allowed.contains(&id))
    }
}
