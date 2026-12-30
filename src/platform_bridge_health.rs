use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlatformTarget {
    Flutter,
    IosSwift,
    AndroidKotlin,
}

impl PlatformTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flutter => "flutter",
            Self::IosSwift => "ios-swift",
            Self::AndroidKotlin => "android-kotlin",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginContract {
    pub plugin_id: String,
    pub contract_version: String,
    pub required_methods: Vec<String>,
    pub max_p95_frame_ms: f64,
    pub min_crash_free_pct: f64,
    pub max_sync_lag_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlatformReport {
    pub platform: PlatformTarget,
    pub plugin_id: String,
    pub reported_version: String,
    pub implemented_methods: Vec<String>,
    pub p95_frame_ms: f64,
    pub crash_free_pct: f64,
    pub sync_lag_ms: u64,
    pub state_fingerprint: u64,
    pub unhandled_crashes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeSeverity {
    Warning,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeFinding {
    pub code: &'static str,
    pub severity: BridgeSeverity,
    pub platform: String,
    pub message: String,
    pub remediation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeHealthReport {
    pub healthy: bool,
    pub fingerprint_match: bool,
    pub critical_count: usize,
    pub warning_count: usize,
    pub findings: Vec<BridgeFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeHealthError {
    EmptyInput(String),
    InvalidContract(String),
    MalformedReport(String),
    ProbeFailed(String),
}

impl fmt::Display for BridgeHealthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput(m) => write!(f, "EMPTY_INPUT: {m}"),
            Self::InvalidContract(m) => write!(f, "INVALID_CONTRACT: {m}"),
            Self::MalformedReport(m) => write!(f, "MALFORMED_REPORT: {m}"),
            Self::ProbeFailed(m) => write!(f, "PROBE_FAILED: {m}"),
        }
    }
}

impl std::error::Error for BridgeHealthError {}

fn finding(code: &'static str, severity: BridgeSeverity, plat: &str, msg: String, fix: &str) -> BridgeFinding {
    BridgeFinding { code, severity, platform: plat.into(), message: msg, remediation: fix.into() }
}

fn validate_contract(c: &PluginContract) -> Result<(), BridgeHealthError> {
    let bad = c.plugin_id.trim().is_empty()
        || c.contract_version.trim().is_empty()
        || c.required_methods.is_empty()
        || c.required_methods.iter().any(|m| m.trim().is_empty())
        || !c.max_p95_frame_ms.is_finite() || c.max_p95_frame_ms <= 0.0
        || !c.min_crash_free_pct.is_finite() || !(0.0 < c.min_crash_free_pct && c.min_crash_free_pct <= 100.0)
        || c.max_sync_lag_ms == 0;
    if bad {
        return Err(BridgeHealthError::InvalidContract("invalid plugin contract fields or bounds".into()));
    }
    Ok(())
}

fn validate_report(r: &PlatformReport) -> Result<(), BridgeHealthError> {
    let bad = r.plugin_id.trim().is_empty()
        || r.reported_version.trim().is_empty()
        || !r.p95_frame_ms.is_finite() || r.p95_frame_ms < 0.0
        || !r.crash_free_pct.is_finite() || !(0.0..=100.0).contains(&r.crash_free_pct);
    if bad {
        return Err(BridgeHealthError::MalformedReport(format!("{} report has malformed fields", r.platform.as_str())));
    }
    Ok(())
}

/// Validates Flutter, iOS (Swift), and Android (Kotlin) plugin contract parity,
/// runtime frame/crash health, and `SyncStore` fingerprint agreement.
pub fn evaluate_platform_bridge_health<F>(
    contract: &PluginContract,
    reports: &[PlatformReport],
    mut probe: F,
) -> Result<BridgeHealthReport, BridgeHealthError>
where
    F: FnMut(PlatformTarget) -> Result<(), String>,
{
    validate_contract(contract)?;
    if reports.is_empty() {
        return Err(BridgeHealthError::EmptyInput("at least one platform report is required".into()));
    }

    let (mut findings, mut fps, mut seen) = (Vec::new(), BTreeSet::new(), BTreeSet::new());
    for r in reports {
        validate_report(r)?;
        let plat = r.platform.as_str();
        if !seen.insert(r.platform) {
            return Err(BridgeHealthError::MalformedReport(format!("duplicate report for {plat}")));
        }
        probe(r.platform).map_err(|e| BridgeHealthError::ProbeFailed(format!("{plat}: {e}")))?;
        fps.insert(r.state_fingerprint);

        if r.plugin_id != contract.plugin_id {
            findings.push(finding("PLUGIN_ID_MISMATCH", BridgeSeverity::Critical, plat,
                format!("plugin '{}' != '{}'", r.plugin_id, contract.plugin_id),
                "bind the native adapter to the expected plugin contract id"));
        }
        if r.reported_version != contract.contract_version {
            findings.push(finding("VERSION_DRIFT", BridgeSeverity::Critical, plat,
                format!("version '{}' != '{}'", r.reported_version, contract.contract_version),
                "regenerate the platform shim to match contract_version"));
        }
        let impls: BTreeSet<&str> = r.implemented_methods.iter().map(String::as_str).collect();
        for req in &contract.required_methods {
            if !impls.contains(req.as_str()) {
                findings.push(finding("MISSING_METHOD", BridgeSeverity::Critical, plat,
                    format!("missing required bridge method '{req}'"),
                    "implement the missing method in the platform adapter"));
            }
        }
        if r.p95_frame_ms > contract.max_p95_frame_ms {
            let sev = if r.p95_frame_ms > contract.max_p95_frame_ms * 2.0 { BridgeSeverity::Critical } else { BridgeSeverity::Warning };
            findings.push(finding("FRAME_BUDGET_EXCEEDED", sev, plat,
                format!("p95 frame {:.2} ms > {:.2} ms", r.p95_frame_ms, contract.max_p95_frame_ms),
                "move sync serialization off the UI thread"));
        }
        if r.crash_free_pct < contract.min_crash_free_pct {
            findings.push(finding("CRASH_RATE_BREACH", BridgeSeverity::Critical, plat,
                format!("crash-free {:.2}% < {:.2}% ({} unhandled)", r.crash_free_pct, contract.min_crash_free_pct, r.unhandled_crashes),
                "inspect crash stack traces and halt rollout"));
        }
        if r.sync_lag_ms > contract.max_sync_lag_ms {
            findings.push(finding("SYNC_LAG_EXCEEDED", BridgeSeverity::Warning, plat,
                format!("sync lag {} ms > {} ms", r.sync_lag_ms, contract.max_sync_lag_ms),
                "check background sync queue backoff and connectivity probes"));
        }
    }

    let fingerprint_match = fps.len() <= 1;
    if !fingerprint_match {
        findings.push(finding("FINGERPRINT_MISMATCH", BridgeSeverity::Critical, "cross-platform",
            format!("divergent SyncStore fingerprints across platforms ({} distinct)", fps.len()),
            "replay delta sync batches and verify LWW tie-break parity"));
    }
    let critical_count = findings.iter().filter(|f| f.severity == BridgeSeverity::Critical).count();
    let warning_count = findings.iter().filter(|f| f.severity == BridgeSeverity::Warning).count();
    Ok(BridgeHealthReport {
        healthy: critical_count == 0 && fingerprint_match,
        fingerprint_match,
        critical_count,
        warning_count,
        findings,
    })
}
