//! Exact native registration lifetimes and independently disconnectable aliases.
use super::tracker_protocol::{invalid, Key, Record};
use super::*;
use std::collections::BTreeSet;
#[derive(Clone)]
pub struct Lease {
    pub key: Key,
    pub base: String,
    pub incarnation: u64,
}
struct Registration {
    record: Record,
    incarnation: u64,
    arrival: Option<String>,
    owned: bool,
}
pub struct Registry {
    live: BTreeMap<Key, Registration>,
    closed: BTreeSet<Key>,
    leases: BTreeMap<Handle, Lease>,
    sequence: u64,
    exhausted: bool,
    pub complete: bool,
}
impl Registry {
    pub fn new() -> Self {
        Self {
            live: BTreeMap::new(),
            closed: BTreeSet::new(),
            leases: BTreeMap::new(),
            sequence: 0,
            exhausted: false,
            complete: false,
        }
    }
    pub fn keys(&self) -> BTreeSet<Key> {
        self.live.keys().cloned().collect()
    }
    pub fn add(&mut self, record: Record) -> Result<(), Failure> {
        if self.exhausted {
            return Err(busy());
        }
        if self.closed.contains(&record.key) {
            return Err(invalid());
        }
        if let Some(old) = self.live.get(&record.key) {
            return if old.record == record {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        if self.live.len() + self.closed.len() >= MAX_DEVICES + MAX_MOUNTS {
            return Err(busy());
        }
        self.sequence = self.sequence.checked_add(1).ok_or_else(invalid)?;
        self.live.insert(
            record.key.clone(),
            Registration {
                record,
                incarnation: self.sequence,
                arrival: None,
                owned: false,
            },
        );
        Ok(())
    }
    pub fn remove(&mut self, key: &Key) -> Result<Vec<Handle>, Failure> {
        // Retain a tombstone while this bus unique owner lives: late snapshots
        // and re-registration cannot revive this exact owner/path pair.
        if !self.live.contains_key(key)
            && !self.closed.contains(key)
            && self.live.len() + self.closed.len() >= MAX_DEVICES + MAX_MOUNTS
        {
            // Never evict retirement authority to make room. The actor exits
            // on this error; even a later complete receipt cannot reopen it.
            self.exhausted = true;
            self.complete = false;
            return Err(busy());
        }
        self.live.remove(key);
        self.closed.insert(key.clone());
        let retired = self
            .leases
            .iter()
            .filter(|(_, l)| &l.key == key)
            .map(|(h, _)| h.clone())
            .collect::<Vec<_>>();
        for h in &retired {
            self.leases.remove(h);
        }
        Ok(retired)
    }
    pub fn owner_lost(&mut self, owner: &str) -> Result<Vec<Handle>, Failure> {
        let keys = self
            .live
            .keys()
            .filter(|k| k.owner == owner)
            .cloned()
            .collect::<Vec<_>>();
        let mut retired = Vec::new();
        for key in keys {
            retired.extend(self.remove(&key)?);
        }
        self.closed.retain(|k| k.owner != owner);
        Ok(retired)
    }
    pub fn reconcile(&mut self, records: Vec<Record>) -> Result<Vec<Handle>, Failure> {
        if self.exhausted {
            return Err(busy());
        }
        let mut next = BTreeSet::new();
        for record in &records {
            if !next.insert(record.key.clone()) {
                return Err(invalid());
            }
            if let Some(old) = self.live.get(&record.key) {
                if old.record != *record {
                    return Err(invalid());
                }
            }
        }
        let removed = self
            .live
            .keys()
            .filter(|k| !next.contains(*k))
            .cloned()
            .collect::<Vec<_>>();
        let mut retired = Vec::new();
        for key in removed {
            retired.extend(self.remove(&key)?);
        }
        for record in records {
            if !self.closed.contains(&record.key) {
                self.add(record)?;
            }
        }
        self.complete = true;
        Ok(retired)
    }
    pub fn claim(
        &mut self,
        handle: Handle,
        selector: &str,
        transport: Transport,
        arrival: Option<&str>,
        baseline: &BTreeSet<Key>,
    ) -> Result<Lease, Failure> {
        if self.exhausted || !self.complete || self.leases.len() >= MAX_MOUNTS {
            return Err(busy());
        }
        let selected = self
            .live
            .values()
            .filter_map(|r| {
                r.record
                    .selected(selector, transport)
                    .map(|path| (r.record.key.clone(), path))
            })
            .collect::<Vec<_>>();
        let [(key, base)] = selected.as_slice() else {
            return Err(invalid());
        };
        let registration = self.live.get_mut(key).ok_or_else(stale)?;
        if registration.owned {
            if registration.arrival.as_deref() != arrival {
                return Err(stale());
            }
        } else if baseline.contains(key) {
            return Err(stale());
        }
        registration.owned = true;
        registration.arrival = arrival.map(str::to_owned);
        let lease = Lease {
            key: key.clone(),
            base: base.clone(),
            incarnation: registration.incarnation,
        };
        self.leases.insert(handle, lease.clone());
        Ok(lease)
    }
    pub fn lease(&self, handle: &Handle) -> Result<Lease, Failure> {
        let lease = self.leases.get(handle).ok_or_else(stale)?;
        self.live
            .get(&lease.key)
            .filter(|r| r.incarnation == lease.incarnation)
            .ok_or_else(stale)?;
        Ok(lease.clone())
    }
    pub fn valid(&self, lease: &Lease) -> bool {
        self.live
            .get(&lease.key)
            .is_some_and(|r| r.incarnation == lease.incarnation)
    }
    pub fn current(&self, handle: &Handle) -> bool {
        self.lease(handle).is_ok()
    }
    pub fn detach(&mut self, handle: &Handle) {
        self.leases.remove(handle);
    }
    pub fn members(&self, handle: &Handle) -> Vec<Handle> {
        self.leases
            .get(handle)
            .map(|lease| {
                self.leases
                    .iter()
                    .filter(|(_, l)| l.key == lease.key && l.incarnation == lease.incarnation)
                    .map(|(h, _)| h.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn retire_arrival(&mut self, arrival: &str) -> Result<Vec<Handle>, Failure> {
        let keys = self
            .live
            .iter()
            .filter(|(_, r)| r.arrival.as_deref() == Some(arrival))
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        let mut retired = Vec::new();
        for key in keys {
            retired.extend(self.remove(&key)?);
        }
        Ok(retired)
    }
}
