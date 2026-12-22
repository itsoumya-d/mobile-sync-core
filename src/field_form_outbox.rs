use std::collections::{BTreeMap, VecDeque};
use std::fmt;

pub const MAX_ATTACHMENTS_PER_FORM: usize = 32;
pub const MAX_ATTACHMENT_BYTES: u64 = 15 * 1024 * 1024;
pub const MAX_GPS_ACCURACY_M: u32 = 250;
pub const MAX_SYNC_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentKind {
    Photo,
    Signature,
}

impl AttachmentKind {
    fn tag(&self) -> u8 {
        match self {
            AttachmentKind::Photo => 1,
            AttachmentKind::Signature => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRef {
    pub attachment_id: String,
    pub kind: AttachmentKind,
    pub byte_len: u64,
    pub sha256_hex: String,
    pub captured_epoch_s: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpsFix {
    /// Latitude scaled by 1e6 (-90_000_000 ..= 90_000_000).
    pub lat_e6: i32,
    /// Longitude scaled by 1e6 (-180_000_000 ..= 180_000_000).
    pub lon_e6: i32,
    /// Horizontal accuracy radius in metres.
    pub accuracy_m: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumericRule {
    pub min: i64,
    pub max: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormSchema {
    pub form_id: String,
    pub schema_version: u32,
    pub required_fields: Vec<String>,
    pub numeric_rules: BTreeMap<String, NumericRule>,
    pub require_signature: bool,
    pub min_photos: usize,
    pub require_gps: bool,
    pub max_gps_accuracy_m: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormSubmission {
    pub submission_id: String,
    pub form_id: String,
    pub schema_version: u32,
    pub device_id: String,
    pub captured_epoch_s: u64,
    pub fields: BTreeMap<String, String>,
    pub attachments: Vec<AttachmentRef>,
    pub gps: Option<GpsFix>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineTotal {
    pub subtotal_minor: i64,
    pub tax_minor: i64,
    pub total_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxStatus {
    Queued,
    InFlight,
    RetryWait { next_attempt_epoch_s: u64 },
    Synced { synced_epoch_s: u64 },
    NeedsReview { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEnvelope {
    pub submission: FormSubmission,
    pub checksum_fnv64: u64,
    pub attempts: u32,
    pub status: OutboxStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormError {
    SchemaMismatch { expected: u32, actual: u32 },
    FormIdMismatch { expected: String, actual: String },
    MissingField(String),
    InvalidNumeric { field: String, reason: String },
    MissingSignature,
    InsufficientPhotos { required: usize, actual: usize },
    InvalidAttachment(String),
    MissingGps,
    InvalidGps(String),
    InvalidIdentifier(String),
    ArithmeticOverflow,
    ChecksumMismatch,
    NotFound(String),
    InvalidTransition(String),
}

impl fmt::Display for FormError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormError::SchemaMismatch { expected, actual } => {
                write!(f, "SCHEMA_MISMATCH: expected v{expected}, got v{actual}")
            }
            FormError::FormIdMismatch { expected, actual } => {
                write!(f, "FORM_ID_MISMATCH: expected {expected}, got {actual}")
            }
            FormError::MissingField(k) => write!(f, "MISSING_FIELD: {k}"),
            FormError::InvalidNumeric { field, reason } => {
                write!(f, "INVALID_NUMERIC({field}): {reason}")
            }
            FormError::MissingSignature => write!(f, "MISSING_SIGNATURE"),
            FormError::InsufficientPhotos { required, actual } => {
                write!(f, "INSUFFICIENT_PHOTOS: required {required}, got {actual}")
            }
            FormError::InvalidAttachment(msg) => write!(f, "INVALID_ATTACHMENT: {msg}"),
            FormError::MissingGps => write!(f, "MISSING_GPS"),
            FormError::InvalidGps(msg) => write!(f, "INVALID_GPS: {msg}"),
            FormError::InvalidIdentifier(msg) => write!(f, "INVALID_IDENTIFIER: {msg}"),
            FormError::ArithmeticOverflow => write!(f, "ARITHMETIC_OVERFLOW"),
            FormError::ChecksumMismatch => write!(f, "CHECKSUM_MISMATCH"),
            FormError::NotFound(id) => write!(f, "NOT_FOUND: {id}"),
            FormError::InvalidTransition(msg) => write!(f, "INVALID_TRANSITION: {msg}"),
        }
    }
}

impl std::error::Error for FormError {}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Computes an exact minor-unit subtotal, tax, and total with checked integer arithmetic.
/// `tax_bps` is basis points (e.g., `1500` = 15.00% GST), rounded half-up.
pub fn compute_line_total_minor(
    quantity: i64,
    unit_price_minor: i64,
    tax_bps: i64,
) -> Result<LineTotal, FormError> {
    if quantity < 0 || unit_price_minor < 0 || !(0..=10_000).contains(&tax_bps) {
        return Err(FormError::InvalidNumeric {
            field: "line_total".into(),
            reason: "quantity/price must be non-negative and tax_bps within 0..=10000".into(),
        });
    }
    let subtotal_i128 = i128::from(quantity)
        .checked_mul(i128::from(unit_price_minor))
        .ok_or(FormError::ArithmeticOverflow)?;
    let tax_i128 = subtotal_i128
        .checked_mul(i128::from(tax_bps))
        .and_then(|v| v.checked_add(5_000))
        .map(|v| v / 10_000)
        .ok_or(FormError::ArithmeticOverflow)?;
    let total_i128 = subtotal_i128
        .checked_add(tax_i128)
        .ok_or(FormError::ArithmeticOverflow)?;

    Ok(LineTotal {
        subtotal_minor: i64::try_from(subtotal_i128).map_err(|_| FormError::ArithmeticOverflow)?,
        tax_minor: i64::try_from(tax_i128).map_err(|_| FormError::ArithmeticOverflow)?,
        total_minor: i64::try_from(total_i128).map_err(|_| FormError::ArithmeticOverflow)?,
    })
}

pub fn validate_submission(schema: &FormSchema, sub: &FormSubmission) -> Result<(), FormError> {
    if sub.submission_id.trim().is_empty() || sub.device_id.trim().is_empty() {
        return Err(FormError::InvalidIdentifier(
            "submission_id and device_id must be non-blank".into(),
        ));
    }
    if sub.form_id != schema.form_id {
        return Err(FormError::FormIdMismatch {
            expected: schema.form_id.clone(),
            actual: sub.form_id.clone(),
        });
    }
    if sub.schema_version != schema.schema_version {
        return Err(FormError::SchemaMismatch {
            expected: schema.schema_version,
            actual: sub.schema_version,
        });
    }

    for req in &schema.required_fields {
        match sub.fields.get(req) {
            Some(v) if !v.trim().is_empty() => {}
            _ => return Err(FormError::MissingField(req.clone())),
        }
    }

    for (field, rule) in &schema.numeric_rules {
        let raw = sub
            .fields
            .get(field)
            .ok_or_else(|| FormError::MissingField(field.clone()))?;
        let parsed = raw.trim().parse::<i64>().map_err(|_| FormError::InvalidNumeric {
            field: field.clone(),
            reason: format!("'{raw}' is not a valid integer"),
        })?;
        if parsed < rule.min || parsed > rule.max {
            return Err(FormError::InvalidNumeric {
                field: field.clone(),
                reason: format!("{parsed} outside [{}..={}]", rule.min, rule.max),
            });
        }
    }

    if sub.attachments.len() > MAX_ATTACHMENTS_PER_FORM {
        return Err(FormError::InvalidAttachment(format!(
            "exceeds maximum of {MAX_ATTACHMENTS_PER_FORM} attachments"
        )));
    }

    let mut photo_count = 0usize;
    let mut has_signature = false;
    for att in &sub.attachments {
        if att.attachment_id.trim().is_empty() {
            return Err(FormError::InvalidAttachment("blank attachment_id".into()));
        }
        if att.byte_len == 0 || att.byte_len > MAX_ATTACHMENT_BYTES {
            return Err(FormError::InvalidAttachment(format!(
                "attachment {} byte_len {} out of range",
                att.attachment_id, att.byte_len
            )));
        }
        if !is_valid_sha256_hex(&att.sha256_hex) {
            return Err(FormError::InvalidAttachment(format!(
                "attachment {} has invalid sha256 hex digest",
                att.attachment_id
            )));
        }
        match att.kind {
            AttachmentKind::Photo => photo_count += 1,
            AttachmentKind::Signature => has_signature = true,
        }
    }

    if schema.require_signature && !has_signature {
        return Err(FormError::MissingSignature);
    }
    if photo_count < schema.min_photos {
        return Err(FormError::InsufficientPhotos {
            required: schema.min_photos,
            actual: photo_count,
        });
    }

    let max_acc = if schema.max_gps_accuracy_m == 0 {
        MAX_GPS_ACCURACY_M
    } else {
        schema.max_gps_accuracy_m
    };

    match (&schema.require_gps, &sub.gps) {
        (true, None) => return Err(FormError::MissingGps),
        (_, Some(fix)) => {
            if !(-90_000_000..=90_000_000).contains(&fix.lat_e6)
                || !(-180_000_000..=180_000_000).contains(&fix.lon_e6)
            {
                return Err(FormError::InvalidGps("coordinates out of WGS84 bounds".into()));
            }
            if fix.accuracy_m == 0 || fix.accuracy_m > max_acc {
                return Err(FormError::InvalidGps(format!(
                    "accuracy {}m outside 1..={}m",
                    fix.accuracy_m, max_acc
                )));
            }
        }
        (false, None) => {}
    }

    Ok(())
}

fn fnv_feed(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x100000001b3);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(0x100000001b3);
}

/// Computes a deterministic tamper-evident FNV-1a 64-bit checksum for offline storage integrity.
pub fn submission_checksum(sub: &FormSubmission) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    fnv_feed(&mut h, sub.submission_id.as_bytes());
    fnv_feed(&mut h, sub.form_id.as_bytes());
    fnv_feed(&mut h, &sub.schema_version.to_le_bytes());
    fnv_feed(&mut h, sub.device_id.as_bytes());
    fnv_feed(&mut h, &sub.captured_epoch_s.to_le_bytes());
    for (k, v) in &sub.fields {
        fnv_feed(&mut h, k.as_bytes());
        fnv_feed(&mut h, v.as_bytes());
    }
    let mut atts: Vec<&AttachmentRef> = sub.attachments.iter().collect();
    atts.sort_by(|a, b| a.attachment_id.cmp(&b.attachment_id));
    for att in atts {
        fnv_feed(&mut h, att.attachment_id.as_bytes());
        fnv_feed(&mut h, &[att.kind.tag()]);
        fnv_feed(&mut h, &att.byte_len.to_le_bytes());
        fnv_feed(&mut h, att.sha256_hex.as_bytes());
        fnv_feed(&mut h, &att.captured_epoch_s.to_le_bytes());
    }
    if let Some(gps) = &sub.gps {
        fnv_feed(&mut h, &[1]);
        fnv_feed(&mut h, &gps.lat_e6.to_le_bytes());
        fnv_feed(&mut h, &gps.lon_e6.to_le_bytes());
        fnv_feed(&mut h, &gps.accuracy_m.to_le_bytes());
    } else {
        fnv_feed(&mut h, &[0]);
    }
    h
}

/// Offline-first store-and-forward outbox with idempotency, integrity verification,
/// exponential backoff retries, and explicit human-review checkpoints.
#[derive(Debug, Default)]
pub struct FieldFormOutbox {
    envelopes: BTreeMap<String, OutboxEnvelope>,
    order: VecDeque<String>,
}

impl FieldFormOutbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.envelopes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.envelopes.is_empty()
    }

    pub fn get(&self, submission_id: &str) -> Option<&OutboxEnvelope> {
        self.envelopes.get(submission_id)
    }

    /// Validates and enqueues a submission idempotently.
    /// Returns `Ok(true)` if newly queued, `Ok(false)` if already present.
    pub fn enqueue(&mut self, schema: &FormSchema, sub: FormSubmission) -> Result<bool, FormError> {
        validate_submission(schema, &sub)?;
        if self.envelopes.contains_key(&sub.submission_id) {
            return Ok(false);
        }
        let checksum_fnv64 = submission_checksum(&sub);
        let id = sub.submission_id.clone();
        self.envelopes.insert(
            id.clone(),
            OutboxEnvelope {
                submission: sub,
                checksum_fnv64,
                attempts: 0,
                status: OutboxStatus::Queued,
            },
        );
        self.order.push_back(id);
        Ok(true)
    }

    /// Claims the next queued or retry-eligible submission at `now_epoch_s`,
    /// verifying its stored checksum before dispatching to the network.
    pub fn claim_next_ready(&mut self, now_epoch_s: u64) -> Result<Option<String>, FormError> {
        let len = self.order.len();
        for _ in 0..len {
            let Some(id) = self.order.pop_front() else {
                break;
            };
            self.order.push_back(id.clone());

            let eligible = match self.envelopes.get(&id).map(|e| &e.status) {
                Some(OutboxStatus::Queued) => true,
                Some(OutboxStatus::RetryWait {
                    next_attempt_epoch_s,
                }) => *next_attempt_epoch_s <= now_epoch_s,
                _ => false,
            };
            if !eligible {
                continue;
            }

            let env = self.envelopes.get_mut(&id).unwrap();
            let actual = submission_checksum(&env.submission);
            if actual != env.checksum_fnv64 {
                env.status = OutboxStatus::NeedsReview {
                    reason: "offline payload integrity checksum mismatch".into(),
                };
                return Err(FormError::ChecksumMismatch);
            }
            env.attempts += 1;
            env.status = OutboxStatus::InFlight;
            return Ok(Some(id));
        }
        Ok(None)
    }

    pub fn mark_synced(&mut self, submission_id: &str, synced_epoch_s: u64) -> Result<(), FormError> {
        let env = self
            .envelopes
            .get_mut(submission_id)
            .ok_or_else(|| FormError::NotFound(submission_id.into()))?;
        if env.status != OutboxStatus::InFlight {
            return Err(FormError::InvalidTransition("only InFlight items can be marked Synced".into()));
        }
        env.status = OutboxStatus::Synced { synced_epoch_s };
        Ok(())
    }

    /// Schedules an exponential backoff retry (30s, 60s, 120s, 240s...),
    /// escalating to `NeedsReview` once `MAX_SYNC_ATTEMPTS` is reached.
    pub fn mark_retryable_failure(
        &mut self,
        submission_id: &str,
        now_epoch_s: u64,
        reason: impl Into<String>,
    ) -> Result<OutboxStatus, FormError> {
        let env = self
            .envelopes
            .get_mut(submission_id)
            .ok_or_else(|| FormError::NotFound(submission_id.into()))?;
        if env.status != OutboxStatus::InFlight {
            return Err(FormError::InvalidTransition(
                "only InFlight items can transition on delivery failure".into(),
            ));
        }
        let reason_s = reason.into();
        let next_status = if env.attempts >= MAX_SYNC_ATTEMPTS {
            OutboxStatus::NeedsReview {
                reason: format!("exhausted {MAX_SYNC_ATTEMPTS} attempts: {reason_s}"),
            }
        } else {
            let backoff_s = 30u64.saturating_mul(1u64 << (env.attempts.saturating_sub(1).min(6)));
            OutboxStatus::RetryWait {
                next_attempt_epoch_s: now_epoch_s.saturating_add(backoff_s),
            }
        };
        env.status = next_status.clone();
        Ok(next_status)
    }

    /// Explicit human checkpoint escalation (e.g., downstream schema drift or missing attachment).
    pub fn flag_needs_review(
        &mut self,
        submission_id: &str,
        reason: impl Into<String>,
    ) -> Result<(), FormError> {
        let env = self
            .envelopes
            .get_mut(submission_id)
            .ok_or_else(|| FormError::NotFound(submission_id.into()))?;
        env.status = OutboxStatus::NeedsReview {
            reason: reason.into(),
        };
        Ok(())
    }

    /// Allows an operator to release a reviewed item back into the queue after remediation.
    pub fn approve_resubmit(&mut self, submission_id: &str) -> Result<(), FormError> {
        let env = self
            .envelopes
            .get_mut(submission_id)
            .ok_or_else(|| FormError::NotFound(submission_id.into()))?;
        if !matches!(env.status, OutboxStatus::NeedsReview { .. }) {
            return Err(FormError::InvalidTransition(
                "only NeedsReview items can be approved for resubmit".into(),
            ));
        }
        env.attempts = 0;
        env.status = OutboxStatus::Queued;
        Ok(())
    }

    pub fn count_by_state(&self) -> (usize, usize, usize, usize, usize) {
        let (mut q, mut inf, mut rw, mut syn, mut nr) = (0, 0, 0, 0, 0);
        for e in self.envelopes.values() {
            match e.status {
                OutboxStatus::Queued => q += 1,
                OutboxStatus::InFlight => inf += 1,
                OutboxStatus::RetryWait { .. } => rw += 1,
                OutboxStatus::Synced { .. } => syn += 1,
                OutboxStatus::NeedsReview { .. } => nr += 1,
            }
        }
        (q, inf, rw, syn, nr)
    }
}
