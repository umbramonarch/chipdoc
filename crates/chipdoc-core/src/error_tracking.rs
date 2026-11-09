use crate::error::ChipdocError;
use crate::logging::{current_timestamp_ms, redact_sensitive, scrub_fields};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static EVENT_COUNTER: AtomicU64 = AtomicU64::new(1);
const DEFAULT_MAX_BREADCRUMBS: usize = 64;

/// Contextual breadcrumb recorded prior to an error or diagnostic checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Breadcrumb {
    pub timestamp_ms: u64,
    pub category: String,
    pub message: String,
    pub level: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, String>,
}

impl Breadcrumb {
    /// Creates a new scrubbed breadcrumb with the current epoch timestamp.
    pub fn new(
        category: impl Into<String>,
        message: impl Into<String>,
        level: impl Into<String>,
    ) -> Self {
        Self {
            timestamp_ms: current_timestamp_ms(),
            category: redact_sensitive(&category.into()),
            message: redact_sensitive(&message.into()),
            level: level.into().to_ascii_lowercase(),
            data: BTreeMap::new(),
        }
    }

    /// Attaches a scrubbed key-value datum to the breadcrumb.
    pub fn with_data(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.data.insert(key.into(), value.into());
        scrub_fields(&mut self.data);
        self
    }

    /// Ensures all fields on this breadcrumb are scrubbed of secrets and PII.
    pub fn scrubbed(mut self) -> Self {
        self.category = redact_sensitive(&self.category);
        self.message = redact_sensitive(&self.message);
        scrub_fields(&mut self.data);
        self
    }
}

/// Contextualized error envelope suitable for local persistence or Sentry ingestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorContextEnvelope {
    pub event_id: String,
    pub timestamp_ms: u64,
    pub error_type: String,
    pub message: String,
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_file: Option<String>,
    pub breadcrumbs: Vec<Breadcrumb>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    pub release: String,
}

impl ErrorContextEnvelope {
    /// Formats this error context envelope into a Sentry-compatible JSON event payload.
    pub fn to_sentry_envelope_json(&self) -> Value {
        let crumb_values: Vec<Value> = self
            .breadcrumbs
            .iter()
            .map(|b| {
                json!({
                    "timestamp": (b.timestamp_ms as f64) / 1000.0,
                    "category": b.category,
                    "message": b.message,
                    "level": b.level,
                    "data": b.data,
                })
            })
            .collect();

        json!({
            "event_id": self.event_id,
            "timestamp": (self.timestamp_ms as f64) / 1000.0,
            "platform": "rust",
            "release": self.release,
            "level": "error",
            "transaction": self.stage,
            "exception": {
                "values": [{
                    "type": self.error_type,
                    "value": self.message,
                    "mechanism": {
                        "type": "chipdoc_pipeline",
                        "handled": true
                    }
                }]
            },
            "breadcrumbs": {
                "values": crumb_values
            },
            "tags": self.tags,
            "contexts": {
                "trace": {
                    "trace_id": self.trace_id.as_deref().unwrap_or("00000000000000000000000000000000"),
                },
                "chipdoc": {
                    "stage": self.stage,
                    "source_file": self.source_file,
                }
            }
        })
    }
}

/// Contextual error tracker maintaining a ring buffer of breadcrumbs and Sentry/file sinks.
#[derive(Debug, Clone)]
pub struct ErrorTracker {
    max_breadcrumbs: usize,
    breadcrumbs: Vec<Breadcrumb>,
    tags: BTreeMap<String, String>,
    current_stage: String,
    trace_id: Option<String>,
    source_file: Option<String>,
    release: String,
    sentry_dsn: Option<String>,
    sentry_org: Option<String>,
    sentry_project: Option<String>,
    report_path: Option<PathBuf>,
    captured: Vec<ErrorContextEnvelope>,
}

impl Default for ErrorTracker {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_BREADCRUMBS)
    }
}

impl ErrorTracker {
    /// Creates a new `ErrorTracker` with the given breadcrumb ring-buffer capacity.
    pub fn new(max_breadcrumbs: usize) -> Self {
        Self {
            max_breadcrumbs: max_breadcrumbs.max(1),
            breadcrumbs: Vec::new(),
            tags: BTreeMap::new(),
            current_stage: "init".to_string(),
            trace_id: None,
            source_file: None,
            release: format!("chipdoc@{}", env!("CARGO_PKG_VERSION")),
            sentry_dsn: None,
            sentry_org: None,
            sentry_project: None,
            report_path: None,
            captured: Vec::new(),
        }
    }

    /// Initializes an `ErrorTracker` from `SENTRY_DSN`, `SENTRY_ORG`, `SENTRY_PROJECT`,
    /// and `CHIPDOC_ERROR_REPORT_PATH`.
    pub fn from_env() -> Self {
        let mut tracker = Self::new(DEFAULT_MAX_BREADCRUMBS);
        tracker.sentry_dsn = non_empty_env("SENTRY_DSN");
        tracker.sentry_org = non_empty_env("SENTRY_ORG");
        tracker.sentry_project = non_empty_env("SENTRY_PROJECT");
        tracker.report_path = non_empty_env("CHIPDOC_ERROR_REPORT_PATH").map(PathBuf::from);
        if let Some(ref org) = tracker.sentry_org {
            tracker
                .tags
                .insert("sentry.org".to_string(), redact_sensitive(org));
        }
        if let Some(ref proj) = tracker.sentry_project {
            tracker
                .tags
                .insert("sentry.project".to_string(), redact_sensitive(proj));
        }
        tracker
    }

    /// Sets the active pipeline stage for subsequent breadcrumbs and error captures.
    pub fn set_stage(&mut self, stage: impl Into<String>) {
        self.current_stage = redact_sensitive(&stage.into());
    }

    /// Associates a distributed `trace_id` with this tracker.
    pub fn set_trace_id(&mut self, trace_id: impl Into<String>) {
        self.trace_id = Some(redact_sensitive(&trace_id.into()));
    }

    /// Sets the source document identifier or path (automatically scrubbed).
    pub fn set_source_file(&mut self, source_file: impl Into<String>) {
        self.source_file = Some(redact_sensitive(&source_file.into()));
    }

    /// Inserts a scrubbed diagnostic tag attached to all generated error envelopes.
    pub fn set_tag(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.tags.insert(key.into(), value.into());
        scrub_fields(&mut self.tags);
    }

    /// Configures a local file path for persisting captured error reports.
    pub fn set_report_path(&mut self, path: impl Into<PathBuf>) {
        self.report_path = Some(path.into());
    }

    /// Appends a breadcrumb to the bounded ring buffer, evicting the oldest entry if at capacity.
    pub fn add_breadcrumb(
        &mut self,
        category: impl Into<String>,
        message: impl Into<String>,
        level: impl Into<String>,
    ) {
        self.push_breadcrumb(Breadcrumb::new(category, message, level));
    }

    /// Appends a breadcrumb with structured key-value metadata to the ring buffer.
    pub fn add_breadcrumb_with_data(
        &mut self,
        category: impl Into<String>,
        message: impl Into<String>,
        level: impl Into<String>,
        mut data: BTreeMap<String, String>,
    ) {
        scrub_fields(&mut data);
        let mut crumb = Breadcrumb::new(category, message, level);
        crumb.data = data;
        self.push_breadcrumb(crumb);
    }

    fn push_breadcrumb(&mut self, crumb: Breadcrumb) {
        if self.breadcrumbs.len() >= self.max_breadcrumbs {
            self.breadcrumbs.remove(0);
        }
        self.breadcrumbs.push(crumb.scrubbed());
    }

    /// Returns the slice of currently buffered breadcrumbs in chronological order.
    pub fn breadcrumbs(&self) -> &[Breadcrumb] {
        &self.breadcrumbs
    }

    /// Captures a [`ChipdocError`] with full stage, trace, tag, and breadcrumb context.
    pub fn capture_error(&mut self, err: &ChipdocError) -> ErrorContextEnvelope {
        let error_type = classify_chipdoc_error(err);
        let message = err.to_string();
        self.capture_custom_error(error_type, &message)
    }

    /// Captures a custom typed error message into a scrubbed [`ErrorContextEnvelope`].
    pub fn capture_custom_error(
        &mut self,
        error_type: &str,
        message: &str,
    ) -> ErrorContextEnvelope {
        let mut tags = self.tags.clone();
        scrub_fields(&mut tags);

        let envelope = ErrorContextEnvelope {
            event_id: generate_event_id(),
            timestamp_ms: current_timestamp_ms(),
            error_type: redact_sensitive(error_type),
            message: redact_sensitive(message),
            stage: self.current_stage.clone(),
            trace_id: self.trace_id.clone(),
            source_file: self.source_file.clone(),
            breadcrumbs: self.breadcrumbs.clone(),
            tags,
            release: self.release.clone(),
        };
        self.captured.push(envelope.clone());
        envelope
    }

    /// Formats the given [`ErrorContextEnvelope`] (or the latest captured envelope) as Sentry JSON.
    pub fn to_sentry_envelope_json(&self, envelope: &ErrorContextEnvelope) -> Value {
        let mut payload = envelope.to_sentry_envelope_json();
        if let Some(obj) = payload.as_object_mut() {
            if self.sentry_dsn.is_some() {
                obj.insert("dsn_configured".to_string(), json!(true));
            }
            if let Some(ref org) = self.sentry_org {
                obj.insert("organization".to_string(), json!(redact_sensitive(org)));
            }
            if let Some(ref project) = self.sentry_project {
                obj.insert("project".to_string(), json!(redact_sensitive(project)));
            }
        }
        payload
    }

    /// Writes a single [`ErrorContextEnvelope`] as Sentry-compatible JSON to `path`.
    pub fn write_report(
        &self,
        envelope: &ErrorContextEnvelope,
        path: &Path,
    ) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let payload = serde_json::to_string_pretty(&self.to_sentry_envelope_json(envelope))
            .unwrap_or_default();
        std::fs::write(path, payload)
    }

    /// Writes all captured error envelopes to `CHIPDOC_ERROR_REPORT_PATH` (or `self.report_path`) if configured.
    pub fn flush_if_configured(&self) -> std::io::Result<bool> {
        let Some(latest) = self.captured.last() else {
            return Ok(false);
        };
        let target_path = self
            .report_path
            .clone()
            .or_else(|| non_empty_env("CHIPDOC_ERROR_REPORT_PATH").map(PathBuf::from));
        if let Some(path) = target_path {
            self.write_report(latest, &path)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Returns all error envelopes captured by this tracker instance.
    pub fn captured_envelopes(&self) -> &[ErrorContextEnvelope] {
        &self.captured
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn classify_chipdoc_error(err: &ChipdocError) -> &'static str {
    match err {
        ChipdocError::PdfNotFound(_) => "PdfNotFoundError",
        ChipdocError::BundleNotFound(_) => "BundleNotFoundError",
        ChipdocError::PdfiumBind(_) => "PdfiumBindError",
        ChipdocError::Pdfium { .. } => "PdfiumExtractionError",
        ChipdocError::InvalidPageRange(_) => "InvalidPageRangeError",
        ChipdocError::InvalidRegex { .. } => "InvalidRegexError",
        ChipdocError::Io { .. } => "IoError",
        ChipdocError::Json(_) => "JsonSerializationError",
        ChipdocError::Image { .. } => "ImageEncodingError",
    }
}

fn generate_event_id() -> String {
    let seq = EVENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = current_timestamp_ms().max(1);
    let hi = (ts ^ 0x6a09_e667_f3bc_c908).max(1);
    let lo = seq.wrapping_mul(0xbb67_ae85_84ca_a73b).max(1);
    format!("{hi:016x}{lo:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_breadcrumb_ring_buffer_eviction() {
        let mut tracker = ErrorTracker::new(3);
        tracker.add_breadcrumb("pdf_load", "step 1", "info");
        tracker.add_breadcrumb("clean_pages", "step 2", "info");
        tracker.add_breadcrumb("extract_tables", "step 3", "info");
        tracker.add_breadcrumb("stitch_tables", "step 4", "warn");

        let crumbs = tracker.breadcrumbs();
        assert_eq!(crumbs.len(), 3);
        assert_eq!(crumbs[0].message, "step 2");
        assert_eq!(crumbs[1].message, "step 3");
        assert_eq!(crumbs[2].message, "step 4");
    }

    #[test]
    fn test_error_envelope_and_sentry_json_with_scrubbing() {
        let mut tracker = ErrorTracker::new(10);
        tracker.set_stage("pdf_load");
        tracker.set_trace_id("4bf92f3577b34da6a3ce929d0e0e4736");
        tracker.set_source_file("samples/mspm0c1105_trm.pdf");
        tracker.set_tag("api_key", "sk_live_secret_value");
        tracker.set_tag("arch", "cortex-m0plus");

        let mut data = BTreeMap::new();
        data.insert("token".to_string(), "ghp_secretToken999".to_string());
        data.insert("page".to_string(), "14".to_string());
        tracker.add_breadcrumb_with_data(
            "pdfium",
            "Opening file for user@ti.com with password=supersecret",
            "debug",
            data,
        );

        let err = ChipdocError::Pdfium {
            path: "https://user:pass@internal.host/doc.pdf".to_string(),
            message: "Corrupt xref table (Bearer secret-jwt-token)".to_string(),
        };
        let env = tracker.capture_error(&err);
        let env2 = tracker.capture_error(&err);

        assert_eq!(env.event_id.len(), 32);
        assert_eq!(env2.event_id.len(), 32);
        assert_ne!(env.event_id, env2.event_id);
        assert_eq!(env.error_type, "PdfiumExtractionError");
        assert_eq!(env.stage, "pdf_load");
        assert!(env
            .message
            .contains("https://[REDACTED]@internal.host/doc.pdf"));
        assert!(env.message.contains("Bearer [REDACTED]"));
        assert_eq!(
            env.tags.get("api_key").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(
            env.tags.get("arch").map(String::as_str),
            Some("cortex-m0plus")
        );
        assert_eq!(env.breadcrumbs.len(), 1);
        assert!(env.breadcrumbs[0].message.contains("[REDACTED_EMAIL]"));
        assert!(env.breadcrumbs[0].message.contains("password=[REDACTED]"));
        assert_eq!(
            env.breadcrumbs[0].data.get("token").map(String::as_str),
            Some("[REDACTED]")
        );

        let sentry_json = tracker.to_sentry_envelope_json(&env);
        assert_eq!(sentry_json["platform"], "rust");
        assert_eq!(sentry_json["transaction"], "pdf_load");
        assert_eq!(
            sentry_json["exception"]["values"][0]["type"],
            "PdfiumExtractionError"
        );
        assert_eq!(
            sentry_json["contexts"]["trace"]["trace_id"],
            "4bf92f3577b34da6a3ce929d0e0e4736"
        );
    }
}
