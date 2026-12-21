use mobile_sync_core::{
    validate_mutation, Mutation, Record, SyncError, SyncStore, MAX_PAYLOAD_BYTES,
};
use std::collections::BTreeMap;
use std::time::Instant;

fn rec(id: &str, payload: &str, lamport: u64, device: &str, deleted: bool) -> Record {
    Record {
        id: id.into(),
        payload: payload.into(),
        lamport,
        device_id: device.into(),
        deleted,
    }
}

fn mut_op(mid: &str, r: Record) -> Mutation {
    Mutation {
        mutation_id: mid.into(),
        record: r,
    }
}

#[test]
fn normal_apply_and_idempotent_duplicate_replay() {
    let mut store = SyncStore::new();
    let op = mut_op("m-1", rec("doc-1", "hello", 1, "ios-a", false));
    let first = store.apply(op.clone(), |_, _| Ok(())).unwrap();
    let replay = store.apply(op, |_, _| panic!("hook must not run on duplicate")).unwrap();

    assert!(first.applied && !first.duplicate);
    assert!(!replay.applied && replay.duplicate);
    assert_eq!(store.live_count(), 1);
    assert_eq!(store.seen_count(), 1);
    assert_eq!(store.clock(), 2);
}

#[test]
fn empty_and_blank_identifiers_rejected_without_mutation() {
    let mut store = SyncStore::new();
    let cases = [
        mut_op("  ", rec("doc-1", "x", 1, "ios-a", false)),
        mut_op("m-2", rec("", "x", 1, "ios-a", false)),
        mut_op("m-3", rec("doc-1", "x", 1, "   ", false)),
    ];
    for c in cases {
        assert!(matches!(
            store.apply(c, |_, _| Ok(())),
            Err(SyncError::InvalidInput(_))
        ));
    }
    assert_eq!(store.live_count(), 0);
    assert_eq!(store.clock(), 0);
}

#[test]
fn malformed_tombstone_and_oversized_payload_rejected() {
    let bad_tomb = mut_op("m-tomb", rec("doc-1", "stale-body", 5, "ios-a", true));
    assert!(matches!(validate_mutation(&bad_tomb), Err(SyncError::InvalidInput(_))));

    let big = "a".repeat(MAX_PAYLOAD_BYTES + 1);
    let too_big = mut_op("m-big", rec("doc-1", &big, 5, "android-b", false));
    assert!(matches!(validate_mutation(&too_big), Err(SyncError::InvalidInput(_))));
}

#[test]
fn boundary_payload_limit_clock_overflow_and_compaction_watermark() {
    let mut store = SyncStore::new();
    let exact = "x".repeat(MAX_PAYLOAD_BYTES);
    store
        .apply(mut_op("m-exact", rec("d1", &exact, 10, "ios-a", false)), |_, _| Ok(()))
        .unwrap();
    store
        .apply(mut_op("m-del-old", rec("d2", "", 9, "ios-a", true)), |_, _| Ok(()))
        .unwrap();
    store
        .apply(mut_op("m-del-eq", rec("d3", "", 10, "ios-a", true)), |_, _| Ok(()))
        .unwrap();
    assert_eq!(store.compact_tombstones(10), 1);
    assert_eq!(store.tombstone_count(), 1);
    assert!(store.get("d3").is_some());

    let overflow = store.apply(
        mut_op("m-max", rec("d4", "ok", u64::MAX, "ios-a", false)),
        |_, _| Ok(()),
    );
    assert_eq!(overflow, Err(SyncError::ClockOverflow));
}

#[test]
fn persist_failure_rolls_back_all_state_and_allows_retry() {
    let mut store = SyncStore::new();
    let op = mut_op("m-fail", rec("doc-9", "important", 3, "ios-a", false));
    let err = store.apply(op.clone(), |_, _| Err("disk full".into()));
    assert_eq!(err, Err(SyncError::PersistFailed("disk full".into())));
    assert_eq!(store.live_count(), 0);
    assert_eq!(store.seen_count(), 0);
    assert_eq!(store.clock(), 0);

    let ok = store.apply(op, |_, _| Ok(())).unwrap();
    assert!(ok.applied && !ok.duplicate);
    assert_eq!(store.get("doc-9").unwrap().payload, "important");
}

#[test]
fn commutativity_property_converges_across_delivery_orders() {
    let ops = vec![
        mut_op("a", rec("k1", "v1", 5, "ios-a", false)),
        mut_op("b", rec("k1", "v2", 5, "android-b", false)),
        mut_op("c", rec("k1", "", 5, "ios-a", true)),
        mut_op("d", rec("k2", "fresh", 8, "android-b", false)),
        mut_op("e", rec("k2", "", 3, "ios-a", true)),
    ];

    let mut forward = SyncStore::new();
    for op in ops.clone() {
        forward.apply(op, |_, _| Ok(())).unwrap();
    }
    let mut reverse = SyncStore::new();
    for op in ops.into_iter().rev() {
        reverse.apply(op, |_, _| Ok(())).unwrap();
    }
    assert_eq!(forward.state_fingerprint(), reverse.state_fingerprint());
    assert_eq!(forward.get("k1"), reverse.get("k1"));
    assert_eq!(forward.get("k2"), reverse.get("k2"));
}

#[test]
fn fixed_12_case_sync_eval_vs_naive_overwrite_and_throughput() {
    // (mutations, expected final (payload, deleted))
    let scenarios: Vec<(Vec<Mutation>, (&str, bool))> = vec![
        (vec![mut_op("1", rec("r", "a", 1, "i", false))], ("a", false)),
        (vec![mut_op("1", rec("r", "new", 5, "i", false)), mut_op("2", rec("r", "old", 2, "a", false))], ("new", false)),
        (vec![mut_op("1", rec("r", "a", 5, "a", false)), mut_op("2", rec("r", "b", 5, "b", false))], ("b", false)),
        (vec![mut_op("1", rec("r", "b", 5, "b", false)), mut_op("2", rec("r", "a", 5, "a", false))], ("b", false)),
        (vec![mut_op("1", rec("r", "v", 5, "i", false)), mut_op("2", rec("r", "", 5, "i", true))], ("", true)),
        (vec![mut_op("1", rec("r", "", 5, "i", true)), mut_op("2", rec("r", "v", 5, "i", false))], ("", true)),
        (vec![mut_op("1", rec("r", "", 6, "i", true)), mut_op("2", rec("r", "stale", 4, "a", false))], ("", true)),
        (vec![mut_op("1", rec("r", "", 2, "i", true)), mut_op("2", rec("r", "recreated", 7, "a", false))], ("recreated", false)),
        (vec![mut_op("1", rec("r", "keep", 9, "i", false)), mut_op("1", rec("r", "dup", 99, "a", false))], ("keep", false)),
        (vec![mut_op("1", rec("r", "base", 3, "a", false)), mut_op("2", rec("r", "", 4, "a", true)), mut_op("3", rec("r", "old", 1, "b", false))], ("", true)),
        (vec![mut_op("1", rec("r", "x", 10, "z", false)), mut_op("2", rec("r", "y", 10, "a", false))], ("x", false)),
        (vec![mut_op("1", rec("r", "v1", 1, "a", false)), mut_op("2", rec("r", "v2", 2, "a", false)), mut_op("3", rec("r", "v3", 3, "a", false))], ("v3", false)),
    ];

    let mut naive_pass = 0usize;
    let mut core_pass = 0usize;
    for (ops, expected) in &scenarios {
        let mut naive: BTreeMap<String, (String, bool)> = BTreeMap::new();
        for op in ops {
            naive.insert(op.record.id.clone(), (op.record.payload.clone(), op.record.deleted));
        }
        if naive.get("r").map(|(p, d)| (p.as_str(), *d)) == Some(*expected) {
            naive_pass += 1;
        }
        let mut core = SyncStore::new();
        for op in ops {
            core.apply(op.clone(), |_, _| Ok(())).unwrap();
        }
        if core.get("r").map(|r| (r.payload.as_str(), r.deleted)) == Some(*expected) {
            core_pass += 1;
        }
    }
    assert_eq!(naive_pass, 5);
    assert_eq!(core_pass, 12);

    // Lightweight offline replay throughput measurement (2,000 mutations)
    let mut bench_store = SyncStore::new();
    let start = Instant::now();
    for i in 0..2_000u64 {
        let op = mut_op(
            &format!("bm-{i}"),
            rec(&format!("rec-{}", i % 100), "payload", i, "ios-a", false),
        );
        bench_store.apply(op, |_, _| Ok(())).unwrap();
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    println!("bench: 2000 mutations applied in {elapsed_ms:.2} ms (eval naive={naive_pass}/12 core={core_pass}/12)");
    assert!(elapsed_ms >= 0.0);
}
