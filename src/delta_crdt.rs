//! Zero-dependency delta-state CRDT sync layer for desktop, mobile, and backend replicas.

use crate::{validate_mutation, Mutation, Record, SyncError, SyncStore, MAX_ID_LEN, MAX_PAYLOAD_BYTES};
use std::collections::{BTreeMap, BTreeSet};

pub const DELTA_MAGIC: &[u8; 4] = b"MSCD";
pub const DELTA_VERSION: u8 = 1;
pub const MAX_DELTA_RECORDS: usize = 1024;
pub const MAX_VECTOR_ENTRIES: usize = 256;
pub const MAX_WIRE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionVector {
    entries: BTreeMap<String, u64>,
}

impl VersionVector {
    pub fn new() -> Self { Self::default() }
    pub fn get(&self, replica_id: &str) -> u64 { self.entries.get(replica_id).copied().unwrap_or(0) }

    pub fn observe(&mut self, replica_id: &str, clock: u64) -> Result<(), SyncError> {
        validate_id("replica_id", replica_id)?;
        if !self.entries.contains_key(replica_id) && self.entries.len() >= MAX_VECTOR_ENTRIES {
            return Err(SyncError::InvalidInput("version vector exceeds MAX_VECTOR_ENTRIES".into()));
        }
        let entry = self.entries.entry(replica_id.to_string()).or_insert(0);
        if clock > *entry { *entry = clock; }
        Ok(())
    }

    pub fn merge(&mut self, other: &VersionVector) -> Result<(), SyncError> {
        for (replica, clock) in &other.entries { self.observe(replica, *clock)?; }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaBatch {
    pub version: u8,
    pub origin_replica: String,
    pub vector: VersionVector,
    pub records: Vec<Record>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReport {
    pub received: usize,
    pub applied: usize,
    pub ignored: usize,
    pub duplicates: usize,
    pub fingerprint: u64,
}

#[derive(Debug)]
pub struct ReplicaNode {
    replica_id: String,
    store: SyncStore,
    vector: VersionVector,
    history: BTreeMap<String, Record>,
}

impl ReplicaNode {
    pub fn new(replica_id: impl Into<String>) -> Result<Self, SyncError> {
        let id = replica_id.into();
        validate_id("replica_id", &id)?;
        Ok(Self { replica_id: id, store: SyncStore::new(), vector: VersionVector::new(), history: BTreeMap::new() })
    }

    pub fn vector(&self) -> &VersionVector { &self.vector }
    pub fn get(&self, id: &str) -> Option<&Record> { self.store.get(id) }
    pub fn state_fingerprint(&self) -> u64 { self.store.state_fingerprint() }
    pub fn live_count(&self) -> usize { self.store.live_count() }

    pub fn write_local<F>(&mut self, id: &str, payload: &str, hook: F) -> Result<Record, SyncError>
    where F: FnOnce(&Record, u64) -> Result<(), String> {
        self.commit_local(id, payload, false, hook)
    }

    pub fn delete_local<F>(&mut self, id: &str, hook: F) -> Result<Record, SyncError>
    where F: FnOnce(&Record, u64) -> Result<(), String> {
        self.commit_local(id, "", true, hook)
    }

    fn commit_local<F>(&mut self, id: &str, payload: &str, deleted: bool, hook: F) -> Result<Record, SyncError>
    where F: FnOnce(&Record, u64) -> Result<(), String> {
        let next = self.store.clock().checked_add(1).ok_or(SyncError::ClockOverflow)?;
        let record = Record { id: id.into(), payload: payload.into(), lamport: next, device_id: self.replica_id.clone(), deleted };
        let out = self.store.apply(Mutation { mutation_id: format!("local:{}:{next}", self.replica_id), record: record.clone() }, hook)?;
        if out.applied { self.history.insert(record.id.clone(), record.clone()); }
        self.vector.observe(&self.replica_id, record.lamport)?;
        Ok(out.winner)
    }

    /// Exports only records strictly newer than `peer_vector` has observed.
    pub fn export_delta_since(&self, peer_vector: &VersionVector) -> Result<DeltaBatch, SyncError> {
        let mut records = Vec::new();
        for record in self.history.values() {
            if record.lamport > peer_vector.get(&record.device_id) {
                if records.len() >= MAX_DELTA_RECORDS {
                    return Err(SyncError::InvalidInput("delta batch exceeds MAX_DELTA_RECORDS".into()));
                }
                records.push(record.clone());
            }
        }
        Ok(DeltaBatch { version: DELTA_VERSION, origin_replica: self.replica_id.clone(), vector: self.vector.clone(), records })
    }

    /// Atomically merges a remote delta; on hook failure, state and clock remain untouched.
    pub fn merge_delta<F>(&mut self, batch: &DeltaBatch, mut hook: F) -> Result<MergeReport, SyncError>
    where F: FnMut(&DeltaBatch) -> Result<(), String> {
        validate_delta_batch(batch)?;
        if let Err(err) = hook(batch) { return Err(SyncError::PersistFailed(err)); }
        let (mut applied, mut ignored, mut duplicates) = (0usize, 0usize, 0usize);
        for rec in &batch.records {
            let mid = format!("delta:{}:{}:{}", rec.device_id, rec.lamport, rec.id);
            let out = self.store.apply(Mutation { mutation_id: mid, record: rec.clone() }, |_, _| Ok(()))?;
            if out.duplicate { duplicates += 1; }
            else if out.applied { applied += 1; self.history.insert(rec.id.clone(), rec.clone()); }
            else { ignored += 1; }
            self.vector.observe(&rec.device_id, rec.lamport)?;
        }
        self.vector.merge(&batch.vector)?;
        Ok(MergeReport { received: batch.records.len(), applied, ignored, duplicates, fingerprint: self.store.state_fingerprint() })
    }
}

pub fn validate_delta_batch(batch: &DeltaBatch) -> Result<(), SyncError> {
    if batch.version != DELTA_VERSION {
        return Err(SyncError::InvalidInput(format!("unsupported delta version {}", batch.version)));
    }
    validate_id("origin_replica", &batch.origin_replica)?;
    if batch.vector.entries.len() > MAX_VECTOR_ENTRIES {
        return Err(SyncError::InvalidInput("version vector exceeds MAX_VECTOR_ENTRIES".into()));
    }
    if batch.records.len() > MAX_DELTA_RECORDS {
        return Err(SyncError::InvalidInput("delta batch exceeds MAX_DELTA_RECORDS".into()));
    }
    let mut seen = BTreeSet::new();
    for r in &batch.records {
        if !seen.insert(&r.id) {
            return Err(SyncError::InvalidInput(format!("duplicate record id '{}' in delta batch", r.id)));
        }
        validate_mutation(&Mutation { mutation_id: format!("chk:{}:{}", r.device_id, r.lamport), record: r.clone() })?;
    }
    Ok(())
}

pub fn encode_delta(batch: &DeltaBatch) -> Result<Vec<u8>, SyncError> {
    validate_delta_batch(batch)?;
    let mut buf = Vec::from(*DELTA_MAGIC);
    buf.push(batch.version);
    write_str(&mut buf, &batch.origin_replica)?;
    buf.extend_from_slice(&(batch.vector.entries.len() as u32).to_le_bytes());
    for (rep, clk) in &batch.vector.entries {
        write_str(&mut buf, rep)?;
        buf.extend_from_slice(&clk.to_le_bytes());
    }
    buf.extend_from_slice(&(batch.records.len() as u32).to_le_bytes());
    for r in &batch.records {
        write_str(&mut buf, &r.id)?;
        write_str(&mut buf, &r.payload)?;
        buf.extend_from_slice(&r.lamport.to_le_bytes());
        write_str(&mut buf, &r.device_id)?;
        buf.push(u8::from(r.deleted));
    }
    if buf.len() > MAX_WIRE_BYTES {
        return Err(SyncError::InvalidInput("encoded delta exceeds MAX_WIRE_BYTES".into()));
    }
    Ok(buf)
}

pub fn decode_delta(bytes: &[u8]) -> Result<DeltaBatch, SyncError> {
    if bytes.len() > MAX_WIRE_BYTES {
        return Err(SyncError::InvalidInput("wire frame exceeds MAX_WIRE_BYTES".into()));
    }
    let mut cur = Cursor { bytes, pos: 0 };
    if cur.read_exact(4)? != DELTA_MAGIC {
        return Err(SyncError::InvalidInput("invalid delta magic header".into()));
    }
    let version = cur.read_u8()?;
    if version != DELTA_VERSION {
        return Err(SyncError::InvalidInput(format!("unsupported delta version {version}")));
    }
    let origin_replica = cur.read_str(MAX_ID_LEN)?;
    let vc = cur.read_u32()? as usize;
    if vc > MAX_VECTOR_ENTRIES {
        return Err(SyncError::InvalidInput("vector exceeds MAX_VECTOR_ENTRIES".into()));
    }
    let mut vector = VersionVector::new();
    for _ in 0..vc {
        let rep = cur.read_str(MAX_ID_LEN)?;
        let clk = cur.read_u64()?;
        if vector.entries.contains_key(&rep) {
            return Err(SyncError::InvalidInput(format!("duplicate vector entry '{rep}'")));
        }
        vector.observe(&rep, clk)?;
    }
    let rc = cur.read_u32()? as usize;
    if rc > MAX_DELTA_RECORDS {
        return Err(SyncError::InvalidInput("record count exceeds MAX_DELTA_RECORDS".into()));
    }
    let mut records = Vec::with_capacity(rc);
    for _ in 0..rc {
        let id = cur.read_str(MAX_ID_LEN)?;
        let payload = cur.read_str(MAX_PAYLOAD_BYTES)?;
        let lamport = cur.read_u64()?;
        let device_id = cur.read_str(MAX_ID_LEN)?;
        let deleted = match cur.read_u8()? {
            0 => false,
            1 => true,
            _ => return Err(SyncError::InvalidInput("invalid deleted flag byte".into())),
        };
        records.push(Record { id, payload, lamport, device_id, deleted });
    }
    if cur.pos != cur.bytes.len() {
        return Err(SyncError::InvalidInput("unexpected trailing bytes in delta frame".into()));
    }
    let batch = DeltaBatch { version, origin_replica, vector, records };
    validate_delta_batch(&batch)?;
    Ok(batch)
}

fn validate_id(label: &str, v: &str) -> Result<(), SyncError> {
    if v.trim().is_empty() || v.len() > MAX_ID_LEN {
        return Err(SyncError::InvalidInput(format!("{label} must be 1..={MAX_ID_LEN} non-blank bytes")));
    }
    Ok(())
}

fn write_str(buf: &mut Vec<u8>, s: &str) -> Result<(), SyncError> {
    let len = u32::try_from(s.len()).map_err(|_| SyncError::InvalidInput("string length overflow".into()))?;
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    Ok(())
}

struct Cursor<'a> { bytes: &'a [u8], pos: usize }
impl<'a> Cursor<'a> {
    fn read_exact(&mut self, n: usize) -> Result<&'a [u8], SyncError> {
        let end = self.pos.checked_add(n).ok_or_else(|| SyncError::InvalidInput("cursor overflow".into()))?;
        if end > self.bytes.len() { return Err(SyncError::InvalidInput("truncated delta frame".into())); }
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn read_u8(&mut self) -> Result<u8, SyncError> { Ok(self.read_exact(1)?[0]) }
    fn read_u32(&mut self) -> Result<u32, SyncError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn read_u64(&mut self) -> Result<u64, SyncError> {
        let b = self.read_exact(8)?;
        Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    fn read_str(&mut self, max_len: usize) -> Result<String, SyncError> {
        let len = self.read_u32()? as usize;
        if len > max_len { return Err(SyncError::InvalidInput("string exceeds maximum length".into())); }
        String::from_utf8(self.read_exact(len)?.to_vec()).map_err(|_| SyncError::InvalidInput("invalid UTF-8".into()))
    }
}
