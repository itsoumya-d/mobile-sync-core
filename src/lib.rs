use std::collections::{BTreeMap, HashSet};
use std::fmt;

pub mod delta_crdt;
pub mod field_form_outbox;
pub mod platform_bridge_health;
pub mod verify_repair;

pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
pub const MAX_ID_LEN: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub id: String,
    pub payload: String,
    pub lamport: u64,
    pub device_id: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mutation {
    pub mutation_id: String,
    pub record: Record,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub applied: bool,
    pub duplicate: bool,
    pub winner: Record,
    pub clock: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    InvalidInput(String),
    PersistFailed(String),
    ClockOverflow,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::InvalidInput(msg) => write!(f, "INVALID_INPUT: {msg}"),
            SyncError::PersistFailed(msg) => write!(f, "PERSIST_FAILED: {msg}"),
            SyncError::ClockOverflow => write!(f, "CLOCK_OVERFLOW: Lamport clock saturated at u64::MAX"),
        }
    }
}

impl std::error::Error for SyncError {}

/// Deterministic total ordering for LWW conflict resolution.
/// Higher Lamport clock wins; ties break lexicographically on `device_id`,
/// then `deleted` (delete wins an exact tie to prevent zombie resurrection), then `payload`.
pub fn wins(candidate: &Record, current: &Record) -> bool {
    (
        candidate.lamport,
        candidate.device_id.as_str(),
        candidate.deleted,
        candidate.payload.as_str(),
    ) > (
        current.lamport,
        current.device_id.as_str(),
        current.deleted,
        current.payload.as_str(),
    )
}

pub fn validate_mutation(m: &Mutation) -> Result<(), SyncError> {
    if m.mutation_id.trim().is_empty() || m.mutation_id.len() > MAX_ID_LEN {
        return Err(SyncError::InvalidInput("mutation_id must be 1..=128 non-blank bytes".into()));
    }
    let r = &m.record;
    if r.id.trim().is_empty() || r.id.len() > MAX_ID_LEN {
        return Err(SyncError::InvalidInput("record.id must be 1..=128 non-blank bytes".into()));
    }
    if r.device_id.trim().is_empty() || r.device_id.len() > MAX_ID_LEN {
        return Err(SyncError::InvalidInput("record.device_id must be 1..=128 non-blank bytes".into()));
    }
    if r.payload.len() > MAX_PAYLOAD_BYTES {
        return Err(SyncError::InvalidInput("record.payload exceeds 64 KiB".into()));
    }
    if r.deleted && !r.payload.is_empty() {
        return Err(SyncError::InvalidInput("tombstone record payload must be empty".into()));
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct SyncStore {
    records: BTreeMap<String, Record>,
    seen_mutations: HashSet<String>,
    clock: u64,
}

impl SyncStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clock(&self) -> u64 {
        self.clock
    }

    pub fn get(&self, id: &str) -> Option<&Record> {
        self.records.get(id)
    }

    pub fn live_count(&self) -> usize {
        self.records.values().filter(|r| !r.deleted).count()
    }

    pub fn tombstone_count(&self) -> usize {
        self.records.values().filter(|r| r.deleted).count()
    }

    pub fn seen_count(&self) -> usize {
        self.seen_mutations.len()
    }

    /// Applies one mutation atomically with a pre-mutation persistence hook.
    /// On hook failure, no in-memory state (records, dedup set, or clock) is modified.
    pub fn apply<F>(&mut self, mutation: Mutation, persist_hook: F) -> Result<ApplyOutcome, SyncError>
    where
        F: FnOnce(&Record, u64) -> Result<(), String>,
    {
        validate_mutation(&mutation)?;

        if self.seen_mutations.contains(&mutation.mutation_id) {
            let winner = self
                .records
                .get(&mutation.record.id)
                .cloned()
                .unwrap_or(mutation.record);
            return Ok(ApplyOutcome {
                applied: false,
                duplicate: true,
                winner,
                clock: self.clock,
            });
        }

        let max_clock = self.clock.max(mutation.record.lamport);
        let next_clock = max_clock.checked_add(1).ok_or(SyncError::ClockOverflow)?;

        let (applied, winner) = match self.records.get(&mutation.record.id) {
            None => (true, mutation.record.clone()),
            Some(current) => {
                if wins(&mutation.record, current) {
                    (true, mutation.record.clone())
                } else {
                    (false, current.clone())
                }
            }
        };

        // Transaction boundary: persist BEFORE committing in-memory changes.
        if let Err(err) = persist_hook(&winner, next_clock) {
            return Err(SyncError::PersistFailed(err));
        }

        self.seen_mutations.insert(mutation.mutation_id);
        self.clock = next_clock;
        if applied {
            self.records.insert(winner.id.clone(), winner.clone());
        }

        Ok(ApplyOutcome {
            applied,
            duplicate: false,
            winner,
            clock: self.clock,
        })
    }

    /// Prunes tombstones strictly older than `min_safe_clock` so stale clients
    /// that already advanced past the watermark never resurrect deleted items.
    pub fn compact_tombstones(&mut self, min_safe_clock: u64) -> usize {
        let before = self.records.len();
        self.records
            .retain(|_, r| !(r.deleted && r.lamport < min_safe_clock));
        before - self.records.len()
    }

    /// Deterministic snapshot checksum across all keys (for cross-platform parity checks).
    pub fn state_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for (k, r) in &self.records {
            for b in k
                .bytes()
                .chain(r.payload.bytes())
                .chain(r.device_id.bytes())
                .chain(r.lamport.to_le_bytes())
                .chain([u8::from(r.deleted)])
            {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x100000001b3);
            }
        }
        h
    }
}
