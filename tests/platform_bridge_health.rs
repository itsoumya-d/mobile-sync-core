use mobile_sync_core::platform_bridge_health::{
    evaluate_platform_bridge_health, BridgeHealthError, PlatformReport, PlatformTarget,
    PluginContract,
};
use mobile_sync_core::{Mutation, Record, SyncStore};

fn contract() -> PluginContract {
    PluginContract {
        plugin_id: "sync-bridge".into(),
        contract_version: "1.2.0".into(),
        required_methods: vec!["apply".into(), "compactTombstones".into(), "stateFingerprint".into()],
        max_p95_frame_ms: 16.0,
        min_crash_free_pct: 99.5,
        max_sync_lag_ms: 2_000,
    }
}

fn rep(p: PlatformTarget, fp: u64) -> PlatformReport {
    PlatformReport {
        platform: p,
        plugin_id: "sync-bridge".into(),
        reported_version: "1.2.0".into(),
        implemented_methods: vec!["apply".into(), "compactTombstones".into(), "stateFingerprint".into()],
        p95_frame_ms: 11.2,
        crash_free_pct: 99.92,
        sync_lag_ms: 420,
        state_fingerprint: fp,
        unhandled_crashes: 0,
    }
}

fn seed_fp() -> u64 {
    let mut s = SyncStore::new();
    s.apply(Mutation {
        mutation_id: "m-1".into(),
        record: Record { id: "wo-42".into(), payload: "{\"status\":\"open\"}".into(), lamport: 1, device_id: "ios-1".into(), deleted: false },
    }, |_, _| Ok(())).unwrap();
    s.state_fingerprint()
}

#[test]
fn normal_all_platforms_healthy_and_in_sync() {
    let fp = seed_fp();
    let reps = [rep(PlatformTarget::Flutter, fp), rep(PlatformTarget::IosSwift, fp), rep(PlatformTarget::AndroidKotlin, fp)];
    let res = evaluate_platform_bridge_health(&contract(), &reps, |_| Ok(())).unwrap();
    assert!(res.healthy && res.fingerprint_match && res.critical_count == 0 && res.warning_count == 0);
}

#[test]
fn empty_reports_rejected() {
    assert!(matches!(evaluate_platform_bridge_health(&contract(), &[], |_| Ok(())), Err(BridgeHealthError::EmptyInput(_))));
}

#[test]
fn malformed_contract_and_report_rejected() {
    let mut bc = contract();
    bc.max_p95_frame_ms = f64::NAN;
    let fp = seed_fp();
    assert!(matches!(evaluate_platform_bridge_health(&bc, &[rep(PlatformTarget::Flutter, fp)], |_| Ok(())), Err(BridgeHealthError::InvalidContract(_))));
    let mut br = rep(PlatformTarget::IosSwift, fp);
    br.crash_free_pct = 101.0;
    assert!(matches!(evaluate_platform_bridge_health(&contract(), &[br], |_| Ok(())), Err(BridgeHealthError::MalformedReport(_))));
}

#[test]
fn boundary_exact_budgets_pass() {
    let mut r = rep(PlatformTarget::AndroidKotlin, seed_fp());
    r.p95_frame_ms = 16.0;
    r.crash_free_pct = 99.5;
    r.sync_lag_ms = 2_000;
    let res = evaluate_platform_bridge_health(&contract(), &[r], |_| Ok(())).unwrap();
    assert!(res.healthy && res.warning_count == 0);
}

#[test]
fn probe_failure_returns_clear_error() {
    let err = evaluate_platform_bridge_health(&contract(), &[rep(PlatformTarget::IosSwift, seed_fp())], |_| Err("channel timeout".into())).unwrap_err();
    assert!(matches!(err, BridgeHealthError::ProbeFailed(m) if m.contains("ios-swift")));
}

#[test]
fn divergence_version_drift_and_missing_method_detected() {
    let fp = seed_fp();
    let f = rep(PlatformTarget::Flutter, fp);
    let mut i = rep(PlatformTarget::IosSwift, fp);
    i.reported_version = "1.1.0".into();
    let mut a = rep(PlatformTarget::AndroidKotlin, fp ^ 0xFF);
    a.implemented_methods.pop();
    a.p95_frame_ms = 36.0;
    a.crash_free_pct = 98.1;
    a.sync_lag_ms = 4_500;
    let res = evaluate_platform_bridge_health(&contract(), &[f, i, a], |_| Ok(())).unwrap();
    let codes: Vec<&str> = res.findings.iter().map(|x| x.code).collect();
    assert!(!res.healthy && !res.fingerprint_match);
    for c in ["VERSION_DRIFT", "MISSING_METHOD", "FRAME_BUDGET_EXCEEDED", "CRASH_RATE_BREACH", "SYNC_LAG_EXCEEDED", "FINGERPRINT_MISMATCH"] {
        assert!(codes.contains(&c), "missing {c} in {codes:?}");
    }
}

#[test]
fn invariant_and_fixed_10_case_eval() {
    let fp = seed_fp();
    let cases = vec![
        (vec![rep(PlatformTarget::Flutter, fp), rep(PlatformTarget::IosSwift, fp)], true),
        (vec![{ let mut r = rep(PlatformTarget::Flutter, fp); r.p95_frame_ms = 16.0; r }], true),
        (vec![rep(PlatformTarget::AndroidKotlin, fp)], true),
        (vec![{ let mut r = rep(PlatformTarget::IosSwift, fp); r.reported_version = "0.9.0".into(); r }], false),
        (vec![{ let mut r = rep(PlatformTarget::Flutter, fp); r.implemented_methods.clear(); r }], false),
        (vec![{ let mut r = rep(PlatformTarget::Flutter, fp); r.plugin_id = "other".into(); r }], false),
        (vec![{ let mut r = rep(PlatformTarget::AndroidKotlin, fp); r.crash_free_pct = 97.0; r.unhandled_crashes = 9; r }], false),
        (vec![{ let mut r = rep(PlatformTarget::IosSwift, fp); r.p95_frame_ms = 40.0; r }], false),
        (vec![rep(PlatformTarget::Flutter, fp), rep(PlatformTarget::AndroidKotlin, fp + 1)], false),
        (vec![rep(PlatformTarget::Flutter, fp), { let mut r = rep(PlatformTarget::IosSwift, fp + 2); r.crash_free_pct = 95.0; r }], false),
    ];
    let naive_pass = cases.iter().filter(|(_, w)| *w).count();
    let mut actual_pass = 0;
    for (reps, want) in cases {
        let out = evaluate_platform_bridge_health(&contract(), &reps, |_| Ok(())).unwrap();
        assert_eq!(out.healthy, out.critical_count == 0 && out.fingerprint_match);
        if out.healthy == want { actual_pass += 1; }
    }
    println!("platform_bridge_health eval: naive {naive_pass}/10 -> guarded {actual_pass}/10");
    assert_eq!(actual_pass, 10);
}
