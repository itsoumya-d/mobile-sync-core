use std::collections::BTreeMap;

use mobile_sync_core::field_form_outbox::{
    compute_line_total_minor, submission_checksum, validate_submission, AttachmentKind,
    AttachmentRef, FieldFormOutbox, FormError, FormSchema, FormSubmission, GpsFix, LineTotal,
    NumericRule, OutboxStatus, MAX_SYNC_ATTEMPTS,
};

const HEX_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const HEX_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn sample_schema() -> FormSchema {
    let mut numeric_rules = BTreeMap::new();
    numeric_rules.insert("quantity".into(), NumericRule { min: 1, max: 500 });
    FormSchema {
        form_id: "site-delivery-v2".into(),
        schema_version: 2,
        required_fields: vec!["site_code".into(), "quantity".into()],
        numeric_rules,
        require_signature: true,
        min_photos: 1,
        require_gps: true,
        max_gps_accuracy_m: 50,
    }
}

fn sample_submission(id: &str) -> FormSubmission {
    let mut fields = BTreeMap::new();
    fields.insert("site_code".into(), "AKL-04".into());
    fields.insert("quantity".into(), "12".into());
    FormSubmission {
        submission_id: id.into(),
        form_id: "site-delivery-v2".into(),
        schema_version: 2,
        device_id: "tablet-07".into(),
        captured_epoch_s: 1_797_900_000,
        fields,
        attachments: vec![
            AttachmentRef {
                attachment_id: "sig-1".into(),
                kind: AttachmentKind::Signature,
                byte_len: 14_200,
                sha256_hex: HEX_A.into(),
                captured_epoch_s: 1_797_900_010,
            },
            AttachmentRef {
                attachment_id: "photo-1".into(),
                kind: AttachmentKind::Photo,
                byte_len: 412_000,
                sha256_hex: HEX_B.into(),
                captured_epoch_s: 1_797_900_005,
            },
        ],
        gps: Some(GpsFix {
            lat_e6: -45_878_800,
            lon_e6: 170_502_800,
            accuracy_m: 12,
        }),
    }
}

#[test]
fn validates_evidence_rules_and_bounds() {
    let schema = sample_schema();
    let ok = sample_submission("sub-1");
    assert!(validate_submission(&schema, &ok).is_ok());

    let mut wrong_ver = ok.clone();
    wrong_ver.schema_version = 1;
    assert_eq!(
        validate_submission(&schema, &wrong_ver),
        Err(FormError::SchemaMismatch {
            expected: 2,
            actual: 1
        })
    );

    let mut bad_qty = ok.clone();
    bad_qty.fields.insert("quantity".into(), "999".into());
    assert!(matches!(
        validate_submission(&schema, &bad_qty),
        Err(FormError::InvalidNumeric { field, .. }) if field == "quantity"
    ));

    let mut no_sig = ok.clone();
    no_sig.attachments.retain(|a| a.kind != AttachmentKind::Signature);
    assert_eq!(
        validate_submission(&schema, &no_sig),
        Err(FormError::MissingSignature)
    );

    let mut no_photo = ok.clone();
    no_photo.attachments.retain(|a| a.kind != AttachmentKind::Photo);
    assert_eq!(
        validate_submission(&schema, &no_photo),
        Err(FormError::InsufficientPhotos {
            required: 1,
            actual: 0
        })
    );

    let mut bad_hash = ok.clone();
    bad_hash.attachments[0].sha256_hex = "NOT-HEX".into();
    assert!(matches!(
        validate_submission(&schema, &bad_hash),
        Err(FormError::InvalidAttachment(_))
    ));

    let mut poor_gps = ok.clone();
    poor_gps.gps = Some(GpsFix {
        lat_e6: -45_878_800,
        lon_e6: 170_502_800,
        accuracy_m: 120,
    });
    assert!(matches!(
        validate_submission(&schema, &poor_gps),
        Err(FormError::InvalidGps(_))
    ));
}

#[test]
fn computes_exact_minor_unit_line_totals() {
    let total = compute_line_total_minor(3, 1999, 1500).unwrap();
    assert_eq!(
        total,
        LineTotal {
            subtotal_minor: 5997,
            tax_minor: 900, // 5997 * 0.15 = 899.55 -> half-up 900
            total_minor: 6897,
        }
    );
    assert!(compute_line_total_minor(1, 100, 12_000).is_err());
}

#[test]
fn checksum_is_order_independent_for_attachments() {
    let a = sample_submission("sub-chk");
    let mut b = a.clone();
    b.attachments.reverse();
    assert_eq!(submission_checksum(&a), submission_checksum(&b));

    b.fields.insert("site_code".into(), "CHC-02".into());
    assert_ne!(submission_checksum(&a), submission_checksum(&b));
}

#[test]
fn outbox_handles_idempotency_backoff_and_human_checkpoint() {
    let schema = sample_schema();
    let mut outbox = FieldFormOutbox::new();

    assert_eq!(outbox.enqueue(&schema, sample_submission("sub-10")).unwrap(), true);
    assert_eq!(outbox.enqueue(&schema, sample_submission("sub-10")).unwrap(), false);
    assert_eq!(outbox.len(), 1);

    // Attempt 1..4 enter RetryWait with exponential backoff (30, 60, 120, 240s)
    let mut now = 1_000u64;
    for attempt in 1..MAX_SYNC_ATTEMPTS {
        assert_eq!(outbox.claim_next_ready(now).unwrap(), Some("sub-10".into()));
        let status = outbox
            .mark_retryable_failure("sub-10", now, "offline tunnel timeout")
            .unwrap();
        let expected_wait = 30u64 * (1u64 << (attempt - 1));
        assert_eq!(
            status,
            OutboxStatus::RetryWait {
                next_attempt_epoch_s: now + expected_wait
            }
        );
        // Too early -> not ready
        assert_eq!(outbox.claim_next_ready(now + expected_wait - 1).unwrap(), None);
        now += expected_wait;
    }

    // Attempt 5 exhausts retries -> escalates to NeedsReview human checkpoint
    assert_eq!(outbox.claim_next_ready(now).unwrap(), Some("sub-10".into()));
    let final_status = outbox
        .mark_retryable_failure("sub-10", now, "upstream 503")
        .unwrap();
    assert!(matches!(final_status, OutboxStatus::NeedsReview { .. }));
    assert_eq!(outbox.count_by_state(), (0, 0, 0, 0, 1));

    // Operator approves resubmit -> re-queued and synced cleanly
    outbox.approve_resubmit("sub-10").unwrap();
    assert_eq!(outbox.claim_next_ready(now + 1).unwrap(), Some("sub-10".into()));
    outbox.mark_synced("sub-10", now + 2).unwrap();
    assert_eq!(outbox.count_by_state(), (0, 0, 0, 1, 0));
}
