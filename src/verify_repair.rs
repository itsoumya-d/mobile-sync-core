use crate::{ApplyOutcome, SyncError, MAX_ID_LEN, MAX_PAYLOAD_BYTES};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RubricCheck {
    pub id: String,
    pub weight: u32,
    pub mechanical: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rubric {
    pub pass_threshold: u32,
    pub max_rounds: u32,
    pub checks: Vec<RubricCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    pub score: u32,
    pub passed: bool,
    pub failed_checks: Vec<String>,
    pub human_issues: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairResult {
    pub outcome: ApplyOutcome,
    pub mutation_id: String,
    pub score_before: u32,
    pub score_after: u32,
    pub rounds: u32,
    pub passed: bool,
    pub fixes: Vec<String>,
    pub human_issues: Vec<String>,
}

fn find_val<'a>(src: &'a str, key: &str) -> Result<&'a str, SyncError> {
    let needle = format!("\"{key}\"");
    let pos = src.find(&needle).ok_or_else(|| SyncError::InvalidInput(format!("missing rubric key: {key}")))?;
    let after = src[pos + needle.len()..].trim_start();
    let rest = after.strip_prefix(':').ok_or_else(|| SyncError::InvalidInput(format!("missing ':' for key: {key}")))?;
    Ok(rest.trim_start())
}

fn parse_u32(src: &str, key: &str) -> Result<u32, SyncError> {
    let rest = find_val(src, key)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().map_err(|_| SyncError::InvalidInput(format!("invalid integer for key: {key}")))
}

fn parse_str(src: &str, key: &str) -> Result<String, SyncError> {
    let rest = find_val(src, key)?.strip_prefix('"').ok_or_else(|| SyncError::InvalidInput(format!("expected string for {key}")))?;
    let end = rest.find('"').ok_or_else(|| SyncError::InvalidInput(format!("unterminated string for {key}")))?;
    Ok(rest[..end].to_string())
}

fn parse_bool(src: &str, key: &str) -> Result<bool, SyncError> {
    let rest = find_val(src, key)?;
    if rest.starts_with("true") { Ok(true) }
    else if rest.starts_with("false") { Ok(false) }
    else { Err(SyncError::InvalidInput(format!("expected bool for {key}"))) }
}

pub fn load_rubric(path: &Path) -> Result<Rubric, SyncError> {
    let raw = fs::read_to_string(path).map_err(|e| SyncError::InvalidInput(format!("cannot read rubric {}: {e}", path.display())))?;
    let pass_threshold = parse_u32(&raw, "pass_threshold")?;
    let max_rounds = parse_u32(&raw, "max_rounds")?;
    if pass_threshold > 100 || !(1..=3).contains(&max_rounds) {
        return Err(SyncError::InvalidInput("pass_threshold must be 0..=100 and max_rounds in 1..=3".into()));
    }
    let arr_start = find_val(&raw, "checks")?.strip_prefix('[').ok_or_else(|| SyncError::InvalidInput("checks must be an array".into()))?;
    let arr_end = arr_start.rfind(']').ok_or_else(|| SyncError::InvalidInput("unterminated checks array".into()))?;
    let body = &arr_start[..arr_end];
    let mut checks = Vec::new();
    let mut seen = HashSet::new();
    let mut total_weight = 0u32;
    let mut rest = body;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let close = after.find('}').ok_or_else(|| SyncError::InvalidInput("unterminated check object".into()))?;
        let obj = &after[..close];
        let id = parse_str(obj, "id")?;
        if id.trim().is_empty() || !seen.insert(id.clone()) {
            return Err(SyncError::InvalidInput(format!("invalid or duplicate check id: {id}")));
        }
        let weight = parse_u32(obj, "weight")?;
        let mechanical = parse_bool(obj, "mechanical")?;
        total_weight = total_weight.saturating_add(weight);
        checks.push(RubricCheck { id, weight, mechanical });
        rest = &after[close + 1..];
    }
    if checks.is_empty() || total_weight != 100 {
        return Err(SyncError::InvalidInput(format!("rubric weights must sum to 100 (got {total_weight})")));
    }
    Ok(Rubric { pass_threshold, max_rounds, checks })
}

fn check_passes(id: &str, outcome: &ApplyOutcome, mutation_id: &str) -> bool {
    let r = &outcome.winner;
    match id {
        "id_format" => {
            [mutation_id, r.id.as_str(), r.device_id.as_str()]
                .iter()
                .all(|s| !s.is_empty() && *s == s.trim() && s.len() <= MAX_ID_LEN)
        }
        "clock_monotonic" => outcome.clock >= r.lamport,
        "tombstone_empty_payload" => !r.deleted || r.payload.is_empty(),
        "payload_size_bounds" => r.payload.len() <= MAX_PAYLOAD_BYTES,
        "duplicate_consistency" => !(outcome.duplicate && outcome.applied),
        _ => false,
    }
}

pub fn verify(outcome: &ApplyOutcome, mutation_id: &str, rubric: &Rubric) -> VerifyReport {
    let mut score = 0u32;
    let mut failed_checks = Vec::new();
    let mut human_issues = Vec::new();
    for check in &rubric.checks {
        if check_passes(&check.id, outcome, mutation_id) {
            score += check.weight;
        } else {
            failed_checks.push(check.id.clone());
            if !check.mechanical {
                human_issues.push(check.id.clone());
            }
        }
    }
    VerifyReport { score, passed: score >= rubric.pass_threshold, failed_checks, human_issues }
}

fn clamp_id(s: &mut String, label: &str, fixes: &mut Vec<String>) {
    let trimmed = s.trim();
    if trimmed != s.as_str() {
        *s = trimmed.to_string();
        fixes.push(format!("trim:{label}"));
    }
    if s.len() > MAX_ID_LEN {
        let mut end = MAX_ID_LEN;
        while !s.is_char_boundary(end) { end -= 1; }
        s.truncate(end);
        fixes.push(format!("truncate:{label}"));
    }
}

fn json_list(items: &[String]) -> String {
    let escaped: Vec<String> = items.iter().map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))).collect();
    format!("[{}]", escaped.join(","))
}

pub fn repair_loop(outcome: &ApplyOutcome, mutation_id: &str, rubric: &Rubric, ledger_path: &Path) -> Result<RepairResult, SyncError> {
    let mut cur = outcome.clone();
    let mut cur_mut_id = mutation_id.to_string();
    let initial = verify(&cur, &cur_mut_id, rubric);
    let mut all_fixes = Vec::new();
    let mut latest = initial.clone();
    let mut rounds = 0u32;
    let mut file = OpenOptions::new().create(true).append(true).open(ledger_path)
        .map_err(|e| SyncError::InvalidInput(format!("cannot open ledger {}: {e}", ledger_path.display())))?;

    let has_mechanical_fail = rubric.checks.iter().any(|c| c.mechanical && !check_passes(&c.id, &cur, &cur_mut_id));
    if !initial.passed || has_mechanical_fail {
        for round in 1..=rubric.max_rounds {
            rounds = round;
            let before = latest.score;
            let mut round_fixes = Vec::new();
            for check in &rubric.checks {
                if !check.mechanical || check_passes(&check.id, &cur, &cur_mut_id) { continue; }
                match check.id.as_str() {
                    "id_format" => {
                        clamp_id(&mut cur_mut_id, "mutation_id", &mut round_fixes);
                        clamp_id(&mut cur.winner.id, "record.id", &mut round_fixes);
                        clamp_id(&mut cur.winner.device_id, "record.device_id", &mut round_fixes);
                    }
                    "clock_monotonic" => {
                        cur.clock = cur.winner.lamport;
                        round_fixes.push("clamp:clock_monotonic".into());
                    }
                    "tombstone_empty_payload" => {
                        cur.winner.payload.clear();
                        round_fixes.push("clear:tombstone_payload".into());
                    }
                    "payload_size_bounds" => {
                        let mut end = MAX_PAYLOAD_BYTES;
                        while !cur.winner.payload.is_char_boundary(end) { end -= 1; }
                        cur.winner.payload.truncate(end);
                        round_fixes.push("truncate:payload".into());
                    }
                    _ => {}
                }
            }
            latest = verify(&cur, &cur_mut_id, rubric);
            writeln!(
                file,
                "{{\"round\":{round},\"score_before\":{before},\"score_after\":{},\"passed\":{},\"fixes\":{},\"human_issues\":{}}}",
                latest.score, latest.passed, json_list(&round_fixes), json_list(&latest.human_issues)
            ).map_err(|e| SyncError::InvalidInput(format!("ledger write failed: {e}")))?;
            all_fixes.extend(round_fixes.clone());
            if latest.passed || round_fixes.is_empty() { break; }
        }
    }

    Ok(RepairResult {
        outcome: cur,
        mutation_id: cur_mut_id,
        score_before: initial.score,
        score_after: latest.score,
        rounds,
        passed: latest.passed,
        fixes: all_fixes,
        human_issues: latest.human_issues,
    })
}
