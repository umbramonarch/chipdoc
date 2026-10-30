use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of log records retained in the in-memory diagnostic ring buffer.
const DEFAULT_BUFFER_CAPACITY: usize = 1024;

/// Severity level for structured log records.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum LogLevel {
    Trace,
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Returns the canonical uppercase string representation.
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    /// Parses a log level string case-insensitively, defaulting to `LogLevel::Info`.
    pub fn from_str_lossy(input: &str) -> Self {
        input.parse().unwrap_or(Self::Info)
    }

    /// Resolves the minimum log level from `CHIPDOC_LOG` (or `RUST_LOG` fallback).
    pub fn from_env() -> Self {
        if let Ok(val) = std::env::var("CHIPDOC_LOG") {
            if !val.trim().is_empty() {
                return Self::from_str_lossy(&val);
            }
        }
        if let Ok(val) = std::env::var("RUST_LOG") {
            if !val.trim().is_empty() {
                return Self::from_str_lossy(&val);
            }
        }
        Self::Info
    }

    /// Converts this `LogLevel` into a `log::LevelFilter`.
    #[inline]
    pub fn to_level_filter(self) -> log::LevelFilter {
        match self {
            Self::Trace => log::LevelFilter::Trace,
            Self::Debug => log::LevelFilter::Debug,
            Self::Info => log::LevelFilter::Info,
            Self::Warn => log::LevelFilter::Warn,
            Self::Error => log::LevelFilter::Error,
        }
    }
}

impl From<log::Level> for LogLevel {
    fn from(level: log::Level) -> Self {
        match level {
            log::Level::Trace => Self::Trace,
            log::Level::Debug => Self::Debug,
            log::Level::Info => Self::Info,
            log::Level::Warn => Self::Warn,
            log::Level::Error => Self::Error,
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let token = s
            .trim()
            .rsplit('=')
            .next()
            .unwrap_or(s.trim())
            .to_ascii_lowercase();
        match token.as_str() {
            "trace" => Ok(Self::Trace),
            "debug" => Ok(Self::Debug),
            "info" => Ok(Self::Info),
            "warn" | "warning" => Ok(Self::Warn),
            "error" | "err" => Ok(Self::Error),
            other => Err(format!("unknown log level: {other}")),
        }
    }
}

/// Output wire format for structured log records.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Compact,
    Json,
    KeyValue,
}

impl LogFormat {
    /// Returns the canonical lowercase identifier for the log format.
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Json => "json",
            Self::KeyValue => "keyvalue",
        }
    }

    /// Parses a format specifier case-insensitively, defaulting to `LogFormat::Compact`.
    pub fn from_str_lossy(input: &str) -> Self {
        input.parse().unwrap_or(Self::Compact)
    }

    /// Resolves the output format from `CHIPDOC_LOG_FORMAT`.
    pub fn from_env() -> Self {
        match std::env::var("CHIPDOC_LOG_FORMAT") {
            Ok(v) => Self::from_str_lossy(&v),
            Err(_) => Self::Compact,
        }
    }
}

impl fmt::Display for LogFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LogFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" | "text" | "human" | "pretty" => Ok(Self::Compact),
            "json" | "ndjson" | "jsonl" => Ok(Self::Json),
            "kv" | "keyvalue" | "key_value" | "logfmt" => Ok(Self::KeyValue),
            other => Err(format!("unknown log format: {other}")),
        }
    }
}

/// Returns current Unix epoch timestamp in milliseconds.
pub fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct RedactionPatterns {
    url_creds: Regex,
    bearer: Regex,
    github_token: Regex,
    aws_key: Regex,
    kv_secret: Regex,
    email: Regex,
}

fn redaction_patterns() -> &'static RedactionPatterns {
    static PATTERNS: OnceLock<RedactionPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| RedactionPatterns {
        url_creds: Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://)[^\s/@:]+:[^\s/]+@")
            .expect("valid url_creds regex"),
        bearer: Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+")
            .expect("valid bearer regex"),
        github_token: Regex::new(r"\bgh[pousr]_[A-Za-z0-9_]+\b")
            .expect("valid github_token regex"),
        aws_key: Regex::new(r"\bAKIA[0-9A-Z]{16}\b").expect("valid aws_key regex"),
        kv_secret: Regex::new(
            r#"(?i)\b(api[_-]?key|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|sentry[_-]?dsn|token|secret|password|passwd|authorization)["']?\s*[:=]\s*["']?([^\s"',;\}\]]+)["']?"#,
        )
        .expect("valid kv_secret regex"),
        email: Regex::new(r"\b[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}\b")
            .expect("valid email regex"),
    })
}

/// Checks whether a structured field key represents sensitive authentication or secret material.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    const SENSITIVE_MARKERS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "api-key",
        "dsn",
        "authorization",
        "cookie",
        "private_key",
        "access_key",
        "credential",
    ];
    SENSITIVE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Redacts sensitive tokens, credentials, keys, and PII from an arbitrary string.
///
/// Specifically scrubs:
/// - URL user:password credentials (`https://user:pass@host` -> `https://[REDACTED]@host`)
/// - Bearer tokens (`Bearer <token>` -> `Bearer [REDACTED]`)
/// - GitHub tokens (`gh[pousr]_...` -> `[REDACTED_GH_TOKEN]`)
/// - AWS access keys (`AKIA[0-9A-Z]{16}` -> `[REDACTED_AWS_KEY]`)
/// - Key/value and JSON secret assignments (`api_key=...`, `password: ...` -> `$1=[REDACTED]`)
/// - Email addresses (`user@example.com` -> `[REDACTED_EMAIL]`)
pub fn redact_sensitive(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let patterns = redaction_patterns();
    let step1 = patterns.url_creds.replace_all(input, "${1}[REDACTED]@");
    let step2 = patterns.bearer.replace_all(&step1, "Bearer [REDACTED]");
    let step3 = patterns
        .github_token
        .replace_all(&step2, "[REDACTED_GH_TOKEN]");
    let step4 = patterns.aws_key.replace_all(&step3, "[REDACTED_AWS_KEY]");
    let step5 = patterns
        .kv_secret
        .replace_all(&step4, |caps: &regex::Captures<'_>| {
            let key = &caps[1];
            let val = &caps[2];
            if val.eq_ignore_ascii_case("bearer") || val.starts_with("[REDACTED") {
                caps[0].to_string()
            } else {
                format!("{key}=[REDACTED]")
            }
        });
    patterns
        .email
        .replace_all(&step5, "[REDACTED_EMAIL]")
        .into_owned()
}

/// Scrubs a map of structured log or telemetry fields in place.
///
/// Keys matching [`is_sensitive_key`] have their values replaced with `"[REDACTED]"`.
/// All other field values are passed through [`redact_sensitive`].
pub fn scrub_fields(fields: &mut BTreeMap<String, String>) {
    for (key, value) in fields.iter_mut() {
        if is_sensitive_key(key) {
            *value = "[REDACTED]".to_string();
        } else {
            *value = redact_sensitive(value);
        }
    }
}

/// Canonical structured log event record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    pub timestamp_ms: u64,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
}

impl LogRecord {
    /// Creates a new log record stamped with the current epoch time.
    pub fn new(level: LogLevel, target: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            timestamp_ms: current_timestamp_ms(),
            level,
            target: target.into(),
            message: message.into(),
            trace_id: None,
            fields: BTreeMap::new(),
        }
    }

    /// Attaches a distributed trace correlation identifier.
    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    /// Inserts a structured key-value field into the record.
    pub fn with_field(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.fields.insert(key.into(), value.into());
        self
    }

    /// Attaches a batch of structured key-value fields.
    pub fn with_fields(mut self, fields: BTreeMap<String, String>) -> Self {
        self.fields.extend(fields);
        self
    }

    /// Returns a copy of this record with all sensitive patterns and keys redacted.
    pub fn scrubbed(mut self) -> Self {
        self.message = redact_sensitive(&self.message);
        if let Some(ref tid) = self.trace_id {
            self.trace_id = Some(redact_sensitive(tid));
        }
        scrub_fields(&mut self.fields);
        self
    }

    /// Formats the log record according to the specified [`LogFormat`].
    pub fn format(&self, fmt: LogFormat) -> String {
        match fmt {
            LogFormat::Json => self.format_json(),
            LogFormat::KeyValue => self.format_key_value(),
            LogFormat::Compact => self.format_compact(),
        }
    }

    fn format_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"timestamp_ms":{},"level":"{}","target":"{}","message":"{}"}}"#,
                self.timestamp_ms,
                self.level.as_str(),
                escape_value(&self.target),
                escape_value(&self.message)
            )
        })
    }

    fn format_key_value(&self) -> String {
        let mut parts = Vec::with_capacity(5 + self.fields.len());
        parts.push(format!("ts={}", self.timestamp_ms));
        parts.push(format!("level={}", self.level.as_str()));
        parts.push(format!("target={}", format_kv_token(&self.target)));
        if let Some(ref tid) = self.trace_id {
            parts.push(format!("trace_id={}", format_kv_token(tid)));
        }
        parts.push(format!("msg=\"{}\"", escape_value(&self.message)));
        for (k, v) in &self.fields {
            parts.push(format!("{k}={}", format_kv_token(v)));
        }
        parts.join(" ")
    }

    fn format_compact(&self) -> String {
        let mut out = format!(
            "[{}] {:<5} {}: {}",
            self.timestamp_ms,
            self.level.as_str(),
            self.target,
            self.message
        );
        if let Some(ref tid) = self.trace_id {
            out.push_str(&format!(" (trace_id={tid})"));
        }
        if !self.fields.is_empty() {
            let pairs: Vec<String> = self
                .fields
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            out.push_str(&format!(" {{{}}}", pairs.join(", ")));
        }
        out
    }
}

fn escape_value(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn format_kv_token(val: &str) -> String {
    if val.is_empty()
        || val
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '=')
    {
        format!("\"{}\"", escape_value(val))
    } else {
        val.to_string()
    }
}

/// Thread-safe structured logger with automatic PII/secret scrubbing and ring-buffer capture.
#[derive(Debug)]
pub struct StructuredLogger {
    min_level: LogLevel,
    format: LogFormat,
    default_trace_id: Option<String>,
    default_fields: BTreeMap<String, String>,
    emit_stderr: bool,
    buffer_capacity: usize,
    buffer: Mutex<Vec<LogRecord>>,
}

impl StructuredLogger {
    /// Creates a new logger with the given minimum severity and output format.
    pub fn new(min_level: LogLevel, format: LogFormat) -> Self {
        Self {
            min_level,
            format,
            default_trace_id: None,
            default_fields: BTreeMap::new(),
            emit_stderr: false,
            buffer_capacity: DEFAULT_BUFFER_CAPACITY,
            buffer: Mutex::new(Vec::new()),
        }
    }

    /// Creates an in-memory buffered logger suitable for diagnostics and testing.
    pub fn new_buffered(min_level: LogLevel, format: LogFormat) -> Self {
        Self::new(min_level, format)
    }

    /// Initializes a logger configured from `CHIPDOC_LOG` and `CHIPDOC_LOG_FORMAT`.
    pub fn from_env() -> Self {
        let min_level = LogLevel::from_env();
        let format = LogFormat::from_env();
        let emit_stderr = match std::env::var("CHIPDOC_LOG_STDERR") {
            Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
            Err(_) => {
                std::env::var_os("CHIPDOC_LOG").is_some()
                    || std::env::var_os("CHIPDOC_LOG_FORMAT").is_some()
            }
        };
        Self {
            min_level,
            format,
            default_trace_id: None,
            default_fields: BTreeMap::new(),
            emit_stderr,
            buffer_capacity: DEFAULT_BUFFER_CAPACITY,
            buffer: Mutex::new(Vec::new()),
        }
    }

    /// Configures a default `trace_id` attached to records that do not specify one.
    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.default_trace_id = Some(trace_id.into());
        self
    }

    /// Adds a default key-value field attached to every emitted record.
    pub fn with_field(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.default_fields.insert(key.into(), value.into());
        self
    }

    /// Controls whether formatted lines are also written to standard error.
    pub fn with_stderr(mut self, emit_stderr: bool) -> Self {
        self.emit_stderr = emit_stderr;
        self
    }

    /// Returns the configured minimum [`LogLevel`].
    #[inline]
    pub fn min_level(&self) -> LogLevel {
        self.min_level
    }

    /// Returns the configured [`LogFormat`].
    #[inline]
    pub fn format(&self) -> LogFormat {
        self.format
    }

    /// Returns `true` if a record at `level` meets the minimum severity threshold.
    #[inline]
    pub fn should_log(&self, level: LogLevel) -> bool {
        level >= self.min_level
    }

    /// Scrubs, records, and formats a [`LogRecord`] if its level passes filtering.
    pub fn log(&self, mut record: LogRecord) -> Option<String> {
        if !self.should_log(record.level) {
            return None;
        }
        if record.trace_id.is_none() {
            record.trace_id = self.default_trace_id.clone();
        }
        for (k, v) in &self.default_fields {
            record.fields.entry(k.clone()).or_insert_with(|| v.clone());
        }
        let scrubbed = record.scrubbed();
        let formatted = scrubbed.format(self.format);

        if self.emit_stderr {
            eprintln!("{formatted}");
        }

        if let Ok(mut guard) = self.buffer.lock() {
            if guard.len() >= self.buffer_capacity {
                guard.remove(0);
            }
            guard.push(scrubbed);
        }

        Some(formatted)
    }

    /// Emits a structured log message with explicit key-value fields.
    pub fn log_msg(
        &self,
        level: LogLevel,
        target: &str,
        message: &str,
        fields: BTreeMap<String, String>,
    ) -> Option<String> {
        self.log(LogRecord::new(level, target, message).with_fields(fields))
    }

    /// Logs a `TRACE` record.
    pub fn trace(&self, target: &str, message: &str) -> Option<String> {
        self.log(LogRecord::new(LogLevel::Trace, target, message))
    }

    /// Logs a `DEBUG` record.
    pub fn debug(&self, target: &str, message: &str) -> Option<String> {
        self.log(LogRecord::new(LogLevel::Debug, target, message))
    }

    /// Logs an `INFO` record.
    pub fn info(&self, target: &str, message: &str) -> Option<String> {
        self.log(LogRecord::new(LogLevel::Info, target, message))
    }

    /// Logs a `WARN` record.
    pub fn warn(&self, target: &str, message: &str) -> Option<String> {
        self.log(LogRecord::new(LogLevel::Warn, target, message))
    }

    /// Logs an `ERROR` record.
    pub fn error(&self, target: &str, message: &str) -> Option<String> {
        self.log(LogRecord::new(LogLevel::Error, target, message))
    }

    /// Returns a snapshot of all scrubbed [`LogRecord`]s currently in the buffer.
    pub fn records(&self) -> Vec<LogRecord> {
        self.buffer.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Returns all buffered records rendered in the logger's active [`LogFormat`].
    pub fn formatted_lines(&self) -> Vec<String> {
        self.records()
            .into_iter()
            .map(|r| r.format(self.format))
            .collect()
    }

    /// Clears the in-memory log buffer.
    pub fn clear_buffer(&self) {
        if let Ok(mut guard) = self.buffer.lock() {
            guard.clear();
        }
    }
}

/// Returns the process-wide default [`StructuredLogger`] initialized from environment variables.
pub fn global_logger() -> &'static StructuredLogger {
    static LOGGER: OnceLock<StructuredLogger> = OnceLock::new();
    LOGGER.get_or_init(StructuredLogger::from_env)
}

/// Initializes the process-wide [`StructuredLogger`] and registers it as the standard `log` crate facade.
pub fn init_global_logger() -> &'static StructuredLogger {
    let logger = global_logger();
    let _ = log::set_logger(logger);
    log::set_max_level(logger.min_level().to_level_filter());
    logger
}

impl log::Log for StructuredLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.should_log(LogLevel::from(metadata.level()))
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut log_rec = LogRecord::new(
            LogLevel::from(record.level()),
            record.target(),
            record.args().to_string(),
        );
        if let Some(module) = record.module_path() {
            log_rec = log_rec.with_field("module", module);
        }
        let _ = StructuredLogger::log(self, log_rec);
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_redact_sensitive_patterns() {
        let raw = "Auth: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9 \
                   gh=ghp_1234567890abcdefABCDEF \
                   aws=AKIAIOSFODNN7EXAMPLE \
                   api_key=sk_live_99887766 \
                   url=https://admin:s3cr3tP@ss@db.internal.example.com/prod \
                   contact=engineer.lead@ti.com";
        let scrubbed = redact_sensitive(raw);

        assert!(scrubbed.contains("Bearer [REDACTED]"), "got: {scrubbed}");
        assert!(scrubbed.contains("[REDACTED_GH_TOKEN]"), "got: {scrubbed}");
        assert!(scrubbed.contains("[REDACTED_AWS_KEY]"), "got: {scrubbed}");
        assert!(scrubbed.contains("api_key=[REDACTED]"), "got: {scrubbed}");
        assert!(
            scrubbed.contains("https://[REDACTED]@db.internal.example.com/prod"),
            "got: {scrubbed}"
        );
        assert!(scrubbed.contains("[REDACTED_EMAIL]"), "got: {scrubbed}");
        assert!(!scrubbed.contains("s3cr3tP"));
        assert!(!scrubbed.contains("sk_live_99887766"));
        assert!(!scrubbed.contains("engineer.lead@ti.com"));
    }

    #[test]
    fn test_scrub_fields_masks_keys_and_values() {
        let mut fields = BTreeMap::new();
        fields.insert("api_key".to_string(), "plain_value_123".to_string());
        fields.insert("user_password".to_string(), "hunter2".to_string());
        fields.insert(
            "sentry_dsn".to_string(),
            "https://abc@sentry.io/1".to_string(),
        );
        fields.insert(
            "note".to_string(),
            "Uploaded by dev@company.org with token=xyz987".to_string(),
        );
        fields.insert("pages".to_string(), "42".to_string());

        scrub_fields(&mut fields);

        assert_eq!(fields.get("api_key").unwrap(), "[REDACTED]");
        assert_eq!(fields.get("user_password").unwrap(), "[REDACTED]");
        assert_eq!(fields.get("sentry_dsn").unwrap(), "[REDACTED]");
        assert_eq!(
            fields.get("note").unwrap(),
            "Uploaded by [REDACTED_EMAIL] with token=[REDACTED]"
        );
        assert_eq!(fields.get("pages").unwrap(), "42");
    }

    #[test]
    fn test_json_and_keyvalue_formatting_with_scrubbing() {
        let logger = StructuredLogger::new_buffered(LogLevel::Debug, LogFormat::Json)
            .with_trace_id("4bf92f3577b34da6a3ce929d0e0e4736")
            .with_field("service", "chipdoc");

        let record = LogRecord::new(
            LogLevel::Info,
            "chipdoc::convert",
            "Loaded PDF for user@domain.com with secret=topsecret",
        )
        .with_field("authorization", "Bearer secret-jwt")
        .with_field("doc_stem", "mspm0c1105");

        let json_line = logger.log(record).expect("info should be logged");
        let parsed: LogRecord = serde_json::from_str(&json_line).expect("valid JSON log record");

        assert_eq!(parsed.level, LogLevel::Info);
        assert_eq!(parsed.target, "chipdoc::convert");
        assert_eq!(
            parsed.message,
            "Loaded PDF for [REDACTED_EMAIL] with secret=[REDACTED]"
        );
        assert_eq!(
            parsed.trace_id.as_deref(),
            Some("4bf92f3577b34da6a3ce929d0e0e4736")
        );
        assert_eq!(
            parsed.fields.get("authorization").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(
            parsed.fields.get("doc_stem").map(String::as_str),
            Some("mspm0c1105")
        );
        assert_eq!(
            parsed.fields.get("service").map(String::as_str),
            Some("chipdoc")
        );

        let kv_line = parsed.format(LogFormat::KeyValue);
        assert!(kv_line.contains("level=INFO"));
        assert!(kv_line.contains("target=chipdoc::convert"));
        assert!(kv_line.contains("trace_id=4bf92f3577b34da6a3ce929d0e0e4736"));
        assert!(kv_line.contains("authorization=[REDACTED]"));
        assert!(kv_line.contains("doc_stem=mspm0c1105"));
    }

    #[test]
    fn test_level_filtering_and_buffer_capture() {
        let logger = StructuredLogger::new_buffered(LogLevel::Warn, LogFormat::Compact);

        assert!(logger.trace("chipdoc::test", "trace msg").is_none());
        assert!(logger.debug("chipdoc::test", "debug msg").is_none());
        assert!(logger.info("chipdoc::test", "info msg").is_none());

        let warn_line = logger
            .warn("chipdoc::test", "warn msg ghp_abc123XYZ")
            .expect("warn should pass filter");
        let err_line = logger
            .error("chipdoc::test", "error msg AKIA1234567890ABCDEF")
            .expect("error should pass filter");

        assert!(warn_line.contains("[REDACTED_GH_TOKEN]"));
        assert!(err_line.contains("[REDACTED_AWS_KEY]"));

        let buffered = logger.records();
        assert_eq!(buffered.len(), 2);
        assert_eq!(buffered[0].level, LogLevel::Warn);
        assert_eq!(buffered[1].level, LogLevel::Error);

        logger.clear_buffer();
        assert!(logger.records().is_empty());
    }

    #[test]
    fn test_level_and_format_parsing() {
        assert_eq!(LogLevel::from_str_lossy("trace"), LogLevel::Trace);
        assert_eq!(LogLevel::from_str_lossy("DEBUG"), LogLevel::Debug);
        assert_eq!(LogLevel::from_str_lossy("chipdoc=warn"), LogLevel::Warn);
        assert_eq!(LogLevel::from_str_lossy("ERROR"), LogLevel::Error);
        assert_eq!(LogLevel::from_str_lossy("invalid"), LogLevel::Info);

        assert_eq!(LogFormat::from_str_lossy("json"), LogFormat::Json);
        assert_eq!(LogFormat::from_str_lossy("kv"), LogFormat::KeyValue);
        assert_eq!(LogFormat::from_str_lossy("key_value"), LogFormat::KeyValue);
        assert_eq!(LogFormat::from_str_lossy("compact"), LogFormat::Compact);
    }
}
