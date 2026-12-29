use mobile_sync_core::delta_crdt::{
    decode_delta, encode_delta, DeltaBatch, ReplicaNode, VersionVector, DELTA_VERSION, MAX_DELTA_RECORDS,
};
use mobile_sync_core::{Record, SyncError};

fn rec(id: &str, payload: &str, lamport: u64, device: &str, deleted: bool) -> Record {
    Record { id: id.into(), payload: payload.into(), lamport, device_id: device.into(), deleted }
}

#[test]
fn normal_three_platform_delta_sync_converges() {
    let (mut desktop, mut mobile, mut backend) = (
        ReplicaNode::new("desktop").unwrap(),
        ReplicaNode::new("mobile").unwrap(),
        ReplicaNode::new("backend").unwrap(),
    );
    desktop.write_local("host-1", "prod.example.com", |_, _| Ok(())).unwrap();
    mobile.write_local("host-2", "staging.example.com", |_, _| Ok(())).unwrap();
    desktop.write_local("snippet-1", "kubectl get pods", |_, _| Ok(())).unwrap();

    let d_in = decode_delta(&encode_delta(&desktop.export_delta_since(backend.vector()).unwrap()).unwrap()).unwrap();
    let m_in = decode_delta(&encode_delta(&mobile.export_delta_since(backend.vector()).unwrap()).unwrap()).unwrap();
    assert_eq!(backend.merge_delta(&d_in, |_| Ok(())).unwrap().applied, 2);
    assert_eq!(backend.merge_delta(&m_in, |_| Ok(())).unwrap().applied, 1);

    desktop.merge_delta(&backend.export_delta_since(desktop.vector()).unwrap(), |_| Ok(())).unwrap();
    mobile.merge_delta(&backend.export_delta_since(mobile.vector()).unwrap(), |_| Ok(())).unwrap();
    assert_eq!(desktop.state_fingerprint(), backend.state_fingerprint());
    assert_eq!(mobile.state_fingerprint(), backend.state_fingerprint());
    assert_eq!(desktop.live_count(), 3);
}

#[test]
fn empty_delta_and_blank_id_handled() {
    assert!(matches!(ReplicaNode::new("   "), Err(SyncError::InvalidInput(_))));
    let mut node = ReplicaNode::new("desktop").unwrap();
    let wire = encode_delta(&node.export_delta_since(&VersionVector::new()).unwrap()).unwrap();
    let r = node.merge_delta(&decode_delta(&wire).unwrap(), |_| Ok(())).unwrap();
    assert_eq!((r.received, r.applied), (0, 0));
}

#[test]
fn malformed_frames_and_bad_tombstone_rejected() {
    let base = encode_delta(&DeltaBatch {
        version: DELTA_VERSION, origin_replica: "a".into(), vector: VersionVector::new(), records: vec![],
    }).unwrap();
    let mut bad_magic = base.clone();
    bad_magic[0] = b'X';
    assert!(matches!(decode_delta(&bad_magic), Err(SyncError::InvalidInput(_))));
    assert!(matches!(decode_delta(&base[..5]), Err(SyncError::InvalidInput(_))));
    let mut trailing = base;
    trailing.push(1);
    assert!(matches!(decode_delta(&trailing), Err(SyncError::InvalidInput(_))));
    let bad_tomb = DeltaBatch { version: DELTA_VERSION, origin_replica: "a".into(), vector: VersionVector::new(), records: vec![rec("k", "body", 1, "a", true)] };
    assert!(matches!(encode_delta(&bad_tomb), Err(SyncError::InvalidInput(_))));
    let dup = DeltaBatch { version: DELTA_VERSION, origin_replica: "a".into(), vector: VersionVector::new(), records: vec![rec("k", "1", 1, "a", false), rec("k", "2", 2, "a", false)] };
    assert!(matches!(encode_delta(&dup), Err(SyncError::InvalidInput(_))));
}

#[test]
fn boundary_record_limit_and_exact_watermark() {
    let over: Vec<Record> = (0..=MAX_DELTA_RECORDS).map(|i| rec(&format!("k-{i}"), "v", (i + 1) as u64, "a", false)).collect();
    assert!(matches!(encode_delta(&DeltaBatch { version: DELTA_VERSION, origin_replica: "a".into(), vector: VersionVector::new(), records: over }), Err(SyncError::InvalidInput(_))));
    let mut src = ReplicaNode::new("a").unwrap();
    src.write_local("k-1", "v1", |_, _| Ok(())).unwrap();
    src.write_local("k-2", "v2", |_, _| Ok(())).unwrap();
    let mut peer = VersionVector::new();
    peer.observe("a", 1).unwrap();
    let d = src.export_delta_since(&peer).unwrap();
    assert_eq!(d.records.len(), 1);
    assert_eq!(d.records[0].id, "k-2");
}

#[test]
fn persist_hook_failure_rolls_back_and_retries() {
    let mut src = ReplicaNode::new("desktop").unwrap();
    src.write_local("cfg-1", "ssh host", |_, _| Ok(())).unwrap();
    let delta = src.export_delta_since(&VersionVector::new()).unwrap();
    let mut dst = ReplicaNode::new("mobile").unwrap();
    let before = dst.state_fingerprint();
    assert_eq!(dst.merge_delta(&delta, |_| Err("sqlite busy".into())), Err(SyncError::PersistFailed("sqlite busy".into())));
    assert_eq!((dst.state_fingerprint(), dst.vector().get("desktop")), (before, 0));
    assert_eq!(dst.merge_delta(&delta, |_| Ok(())).unwrap().applied, 1);
}

#[test]
fn crdt_aci_properties_and_delta_byte_savings() {
    let (mut r1, mut r2, mut r3) = (ReplicaNode::new("desktop").unwrap(), ReplicaNode::new("mobile").unwrap(), ReplicaNode::new("backend").unwrap());
    for i in 0..100 { r1.write_local(&format!("item-{i}"), "initial-config-payload", |_, _| Ok(())).unwrap(); }
    let full = r1.export_delta_since(&VersionVector::new()).unwrap();
    let full_bytes = encode_delta(&full).unwrap().len();
    r2.merge_delta(&full, |_| Ok(())).unwrap();
    r3.merge_delta(&full, |_| Ok(())).unwrap();

    r1.write_local("item-42", "updated-config-payload", |_, _| Ok(())).unwrap();
    let delta = r1.export_delta_since(r2.vector()).unwrap();
    let delta_bytes = encode_delta(&delta).unwrap().len();
    assert!(delta_bytes * 10 < full_bytes);
    println!("delta_bytes={delta_bytes} full_bytes={full_bytes}");

    assert_eq!(r2.merge_delta(&delta, |_| Ok(())).unwrap().applied, 1);
    assert_eq!(r2.merge_delta(&delta, |_| Ok(())).unwrap().duplicates, 1);
    r2.delete_local("item-42", |_, _| Ok(())).unwrap();
    let del = r2.export_delta_since(r3.vector()).unwrap();
    r3.merge_delta(&delta, |_| Ok(())).unwrap();
    r3.merge_delta(&del, |_| Ok(())).unwrap();

    let mut alt = ReplicaNode::new("alt").unwrap();
    alt.merge_delta(&full, |_| Ok(())).unwrap();
    alt.merge_delta(&del, |_| Ok(())).unwrap();
    alt.merge_delta(&delta, |_| Ok(())).unwrap();
    assert_eq!(r3.state_fingerprint(), alt.state_fingerprint());
    assert!(r3.get("item-42").unwrap().deleted);
}

#[test]
fn wire_roundtrip_preserves_unicode_and_delimiters() {
    let batch = DeltaBatch {
        version: DELTA_VERSION, origin_replica: "desktop:01".into(), vector: VersionVector::new(),
        records: vec![rec("snip:1", "echo \"a|b\"\nline2\r\n日本語🚀\0end", 7, "desktop:01", false)],
    };
    assert_eq!(decode_delta(&encode_delta(&batch).unwrap()).unwrap(), batch);
}
