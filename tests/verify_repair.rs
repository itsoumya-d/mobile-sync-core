use mobile_sync_core::verify_repair::{load_rubric, repair_loop, verify};
use mobile_sync_core::{ApplyOutcome, Record, MAX_PAYLOAD_BYTES};
use std::fs;
use std::path::PathBuf;

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("mobile_sync_vr_{}_{}.tmp", std::process::id(), name))
}

fn clean_outcome() -> ApplyOutcome {
    ApplyOutcome {
        applied: true,
        duplicate: false,
        winner: Record {
            id: "rec-1".into(),
            payload: "ok".into(),
            lamport: 5,
            device_id: "ios-1".into(),
            deleted: false,
        },
        clock: 5,
    }
}

#[test]
fn clean_outcome_scores_100_without_mutation() {
    let rubric = load_rubric(std::path::Path::new("rubric.json")).unwrap();
    let report = verify(&clean_outcome(), "mut-1", &rubric);
    assert_eq!(report.score, 100);
    assert!(report.passed);
    assert!(report.failed_checks.is_empty());
    assert!(report.human_issues.is_empty());
}

#[test]
fn mechanical_broken_fixture_repairs_to_pass_and_writes_jsonl_ledger() {
    let rubric = load_rubric(std::path::Path::new("rubric.json")).unwrap();
    let broken = ApplyOutcome {
        applied: true,
        duplicate: false,
        winner: Record {
            id: "  rec-99  ".into(),
            payload: "stale".repeat(15_000),
            lamport: 10,
            device_id: "  dev-a  ".into(),
            deleted: true,
        },
        clock: 2,
    };
    let before = verify(&broken, "  mut-99  ", &rubric);
    assert_eq!(before.score, 20);
    assert!(!before.passed);

    let ledger = temp_path("ledger_mech.jsonl");
    let _ = fs::remove_file(&ledger);
    let res = repair_loop(&broken, "  mut-99  ", &rubric, &ledger).unwrap();
    println!(
        "verify_repair mechanical fixture: {} -> {} ({} round, passed={})",
        res.score_before, res.score_after, res.rounds, res.passed
    );
    assert_eq!(res.score_before, 20);
    assert_eq!(res.score_after, 100);
    assert!(res.passed);
    assert_eq!(res.rounds, 1);
    assert_eq!(res.mutation_id, "mut-99");
    assert_eq!(res.outcome.winner.id, "rec-99");
    assert_eq!(res.outcome.winner.device_id, "dev-a");
    assert_eq!(res.outcome.clock, 10);
    assert!(res.outcome.winner.payload.is_empty());
    assert!(res.human_issues.is_empty());

    let lines: Vec<String> = fs::read_to_string(&ledger).unwrap().lines().map(String::from).collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("\"score_before\":20"));
    assert!(lines[0].contains("\"score_after\":100"));
    assert!(lines[0].contains("\"passed\":true"));
    let _ = fs::remove_file(&ledger);
}

#[test]
fn non_mechanical_fault_is_reported_and_left_untouched() {
    let mut rubric = load_rubric(std::path::Path::new("rubric.json")).unwrap();
    rubric.pass_threshold = 100;
    let bad = ApplyOutcome { applied: true, duplicate: true, ..clean_outcome() };
    let ledger = temp_path("ledger_nonmech.jsonl");
    let _ = fs::remove_file(&ledger);
    let res = repair_loop(&bad, "mut-dup", &rubric, &ledger).unwrap();
    println!(
        "verify_repair non-mechanical fixture: {} -> {} (human_issues={:?})",
        res.score_before, res.score_after, res.human_issues
    );
    assert_eq!(res.score_before, 80);
    assert_eq!(res.score_after, 80);
    assert!(!res.passed);
    assert_eq!(res.human_issues, vec!["duplicate_consistency"]);
    assert!(res.outcome.applied && res.outcome.duplicate);
    let _ = fs::remove_file(&ledger);
}

#[test]
fn load_rubric_rejects_missing_file_and_bad_weight_sum() {
    assert!(load_rubric(std::path::Path::new("does_not_exist_rubric.json")).is_err());
    let bad_path = temp_path("bad_rubric.json");
    fs::write(
        &bad_path,
        r#"{"pass_threshold":80,"max_rounds":3,"checks":[{"id":"id_format","weight":50,"mechanical":true}]}"#,
    )
    .unwrap();
    assert!(load_rubric(&bad_path).is_err());
    let _ = fs::remove_file(&bad_path);
}

#[test]
fn payload_truncation_respects_utf8_char_boundary() {
    let rubric = load_rubric(std::path::Path::new("rubric.json")).unwrap();
    let oversized = "é".repeat(MAX_PAYLOAD_BYTES); // 2 bytes per char -> 128 KiB
    let mut outcome = clean_outcome();
    outcome.winner.payload = oversized;
    let ledger = temp_path("ledger_utf8.jsonl");
    let _ = fs::remove_file(&ledger);
    let res = repair_loop(&outcome, "mut-utf8", &rubric, &ledger).unwrap();
    assert_eq!(res.score_after, 100);
    assert!(res.outcome.winner.payload.len() <= MAX_PAYLOAD_BYTES);
    assert!(std::str::from_utf8(res.outcome.winner.payload.as_bytes()).is_ok());
    let _ = fs::remove_file(&ledger);
}

#[test]
fn repair_loop_respects_max_rounds_and_is_idempotent() {
    let rubric = load_rubric(std::path::Path::new("rubric.json")).unwrap();
    let ledger = temp_path("ledger_idem.jsonl");
    let _ = fs::remove_file(&ledger);
    let mut broken = clean_outcome();
    broken.clock = 0;
    let first = repair_loop(&broken, "mut-idem", &rubric, &ledger).unwrap();
    let second = repair_loop(&first.outcome, &first.mutation_id, &rubric, &ledger).unwrap();
    assert!(first.passed && second.passed);
    assert_eq!(first.score_after, 100);
    assert_eq!(second.score_before, 100);
    assert!(second.rounds <= rubric.max_rounds);
    assert_eq!(first.outcome, second.outcome);
    let _ = fs::remove_file(&ledger);
}
