use crate::logging::{current_timestamp_ms, is_sensitive_key, redact_sensitive, scrub_fields};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

static TRACE_COUNTER: AtomicU64 = AtomicU64::new(1);
static SPAN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Canonical pipeline stages instrumented across `chipdoc` conversion and query workflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStage {
    PdfLoad,
    CleanPages,
    ExtractTables,
    DedupBitboxes,
    DetectFigures,
    StitchTables,
    BuildSections,
    RenderFigures,
    EmitBundle,
    Query,
}

impl PipelineStage {
    /// Returns the canonical snake_case stage name.
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PdfLoad => "pdf_load",
            Self::CleanPages => "clean_pages",
            Self::ExtractTables => "extract_tables",
            Self::DedupBitboxes => "dedup_bitboxes",
            Self::DetectFigures => "detect_figures",
            Self::StitchTables => "stitch_tables",
            Self::BuildSections => "build_sections",
            Self::RenderFigures => "render_figures",
            Self::EmitBundle => "emit_bundle",
            Self::Query => "query",
        }
    }
}

/// W3C Trace Context (`traceparent`) compatible distributed tracing context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    pub sampled: bool,
}

impl TraceContext {
    /// Generates a new root trace context using atomic monotonic counters and timestamp entropy.
    pub fn new_root() -> Self {
        Self {
            trace_id: generate_trace_id(),
            span_id: generate_span_id(),
            parent_span_id: None,
            sampled: true,
        }
    }

    /// Parses a W3C `traceparent` header (`00-<32hex>-<16hex>-<02hex>`).
    pub fn from_traceparent(header: &str) -> Option<Self> {
        let trimmed = header.trim();
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() != 4 {
            return None;
        }
        let version = parts[0];
        let trace_id = parts[1].to_ascii_lowercase();
        let span_id = parts[2].to_ascii_lowercase();
        let flags_hex = parts[3];

        if version != "00" || !is_valid_hex_id(&trace_id, 32) || !is_valid_hex_id(&span_id, 16) {
            return None;
        }
        if flags_hex.len() != 2 || !flags_hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let flags = u8::from_str_radix(flags_hex, 16).ok()?;
        Some(Self {
            trace_id,
            span_id,
            parent_span_id: None,
            sampled: (flags & 0x01) != 0,
        })
    }

    /// Formats this context as a W3C `traceparent` header string (`00-<trace_id>-<span_id>-<flags>`).
    pub fn to_traceparent(&self) -> String {
        let flags = if self.sampled { "01" } else { "00" };
        format!("00-{}-{}-{flags}", self.trace_id, self.span_id)
    }

    /// Initializes a `TraceContext` from `TRACEPARENT`, `CHIPDOC_TRACE_ID`, or `X_REQUEST_ID`,
    /// falling back to [`Self::new_root`] when no environment correlation header is present.
    pub fn from_env() -> Self {
        if let Ok(tp) = std::env::var("TRACEPARENT") {
            if let Some(ctx) = Self::from_traceparent(&tp) {
                return ctx;
            }
        }
        for var in ["CHIPDOC_TRACE_ID", "X_REQUEST_ID"] {
            if let Ok(raw) = std::env::var(var) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    return Self {
                        trace_id: normalize_to_trace_id(trimmed),
                        span_id: generate_span_id(),
                        parent_span_id: None,
                        sampled: true,
                    };
                }
            }
        }
        Self::new_root()
    }

    /// Derives a child `TraceContext` that inherits `trace_id` and `sampled` and links
    /// `parent_span_id` to this context's `span_id`.
    pub fn child_context(&self) -> Self {
        Self {
            trace_id: self.trace_id.clone(),
            span_id: generate_span_id(),
            parent_span_id: Some(self.span_id.clone()),
            sampled: self.sampled,
        }
    }
}

fn is_valid_hex_id(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len
        && s.chars().all(|c| c.is_ascii_hexdigit())
        && s.chars().any(|c| c != '0')
}

fn generate_trace_id() -> String {
    let seq = TRACE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = current_timestamp_ms().max(1);
    let hi = (ts ^ 0x517c_c1b7_2722_0a95).max(1);
    let lo = seq.wrapping_mul(0x9e37_79b9_7f4a_7c15).max(1);
    format!("{hi:016x}{lo:016x}")
}

fn generate_span_id() -> String {
    let seq = SPAN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed = seq
        .wrapping_mul(0xbf58_476d_1ce4_e5b9)
        .wrapping_add(current_timestamp_ms());
    let non_zero = if mixed == 0 { 1 } else { mixed };
    format!("{non_zero:016x}")
}

fn normalize_to_trace_id(raw: &str) -> String {
    let hex_only: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if is_valid_hex_id(&hex_only, 32) {
        return hex_only;
    }
    let mut hash: u128 = 0xcbf2_9ce4_8422_2325_cbf2_9ce4_8422_2325;
    for b in raw.as_bytes() {
        hash ^= u128::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    if hash == 0 {
        hash = 1;
    }
    format!("{hash:032x}")
}

/// Completed span record suitable for structured export and performance diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanRecord {
    pub name: String,
    pub trace_id: String,
    pub span_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    pub start_offset_ms: u64,
    pub duration_ms: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
}

/// Active timing span for a pipeline stage or query operation.
#[derive(Debug, Clone)]
pub struct TraceSpan {
    name: String,
    context: TraceContext,
    trace_origin: Instant,
    start_instant: Instant,
    start_offset_ms: u64,
    attributes: BTreeMap<String, String>,
}

impl TraceSpan {
    /// Starts a root span from a new or existing [`TraceContext`].
    pub fn start_with_context(name: impl Into<String>, context: TraceContext) -> Self {
        let now = Instant::now();
        Self {
            name: name.into(),
            context,
            trace_origin: now,
            start_instant: now,
            start_offset_ms: 0,
            attributes: BTreeMap::new(),
        }
    }

    /// Starts a new root span with a freshly generated [`TraceContext`].
    pub fn start_root(name: impl Into<String>) -> Self {
        Self::start_with_context(name, TraceContext::from_env())
    }

    /// Starts a child span linked to this span's context.
    pub fn start_child(&self, name: impl Into<String>) -> Self {
        let now = Instant::now();
        let offset = now
            .checked_duration_since(self.trace_origin)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            name: name.into(),
            context: self.context.child_context(),
            trace_origin: self.trace_origin,
            start_instant: now,
            start_offset_ms: offset,
            attributes: BTreeMap::new(),
        }
    }

    /// Starts a child span for a canonical [`PipelineStage`].
    pub fn start_stage(&self, stage: PipelineStage) -> Self {
        self.start_child(stage.as_str())
    }

    /// Returns the underlying [`TraceContext`] of this span.
    #[inline]
    pub fn context(&self) -> &TraceContext {
        &self.context
    }

    /// Attaches a key-value attribute to the span (builder style).
    pub fn with_attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.set_attribute(key, value);
        self
    }

    /// Inserts or updates a key-value attribute on the span.
    pub fn set_attribute(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.attributes.insert(key.into(), value.into());
    }

    /// Completes the span, scrubbing any sensitive attributes, and returns a [`SpanRecord`].
    pub fn finish(self) -> SpanRecord {
        let duration_ms = self.start_instant.elapsed().as_secs_f64() * 1000.0;
        self.finish_with_duration_ms(duration_ms)
    }

    /// Completes the span with an explicit duration in milliseconds.
    pub fn finish_with_duration_ms(mut self, duration_ms: f64) -> SpanRecord {
        scrub_fields(&mut self.attributes);
        SpanRecord {
            name: self.name,
            trace_id: self.context.trace_id,
            span_id: self.context.span_id,
            parent_span_id: self.context.parent_span_id,
            start_offset_ms: self.start_offset_ms,
            duration_ms,
            attributes: self.attributes,
        }
    }
}

/// Registry for counters, gauges, and stage duration summaries with Prometheus & OTel export.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetricsRegistry {
    pub counters: BTreeMap<String, u64>,
    pub gauges: BTreeMap<String, f64>,
    pub timings_ms: BTreeMap<String, Vec<f64>>,
}

impl MetricsRegistry {
    /// Creates an empty metrics registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Increments a named counter by `delta`.
    pub fn inc_counter(&mut self, name: &str, delta: u64) {
        let entry = self.counters.entry(sanitize_metric_name(name)).or_insert(0);
        *entry = entry.saturating_add(delta);
    }

    /// Returns the current value of a counter (`0` if not yet recorded).
    pub fn get_counter(&self, name: &str) -> u64 {
        self.counters
            .get(&sanitize_metric_name(name))
            .copied()
            .unwrap_or(0)
    }

    /// Sets a named floating-point gauge metric.
    pub fn set_gauge(&mut self, name: &str, value: f64) {
        if value.is_finite() {
            self.gauges.insert(sanitize_metric_name(name), value);
        }
    }

    /// Returns the current value of a gauge if present.
    pub fn get_gauge(&self, name: &str) -> Option<f64> {
        self.gauges.get(&sanitize_metric_name(name)).copied()
    }

    /// Records a latency or stage timing sample in milliseconds.
    pub fn record_timing_ms(&mut self, stage: &str, duration_ms: f64) {
        if duration_ms.is_finite() && duration_ms >= 0.0 {
            self.timings_ms
                .entry(sanitize_metric_name(stage))
                .or_default()
                .push(duration_ms);
        }
    }

    /// Records a completed [`SpanRecord`] into the timing summary and increments `<stage>_spans_total`.
    pub fn record_span(&mut self, span: &SpanRecord) {
        self.record_timing_ms(&span.name, span.duration_ms);
        self.inc_counter(&format!("{}_spans_total", span.name), 1);
    }

    /// Renders all metrics in standard Prometheus text exposition format (`# TYPE ...`).
    pub fn to_prometheus_text(&self) -> String {
        let mut out = String::new();

        for (name, val) in &self.counters {
            out.push_str(&format!("# HELP {name} Chipdoc counter metric\n"));
            out.push_str(&format!("# TYPE {name} counter\n"));
            out.push_str(&format!("{name} {val}\n"));
        }

        for (name, val) in &self.gauges {
            out.push_str(&format!("# HELP {name} Chipdoc gauge metric\n"));
            out.push_str(&format!("# TYPE {name} gauge\n"));
            out.push_str(&format!("{name} {val:.4}\n"));
        }

        for (stage, samples) in &self.timings_ms {
            if samples.is_empty() {
                continue;
            }
            let metric = format!("{stage}_duration_ms");
            let stats = compute_summary_stats(samples);
            out.push_str(&format!(
                "# HELP {metric} Chipdoc stage duration in milliseconds\n"
            ));
            out.push_str(&format!("# TYPE {metric} summary\n"));
            out.push_str(&format!("{metric}{{quantile=\"0.5\"}} {:.4}\n", stats.p50));
            out.push_str(&format!("{metric}{{quantile=\"0.95\"}} {:.4}\n", stats.p95));
            out.push_str(&format!("{metric}{{quantile=\"0.99\"}} {:.4}\n", stats.p99));
            out.push_str(&format!("{metric}_sum {:.4}\n", stats.sum));
            out.push_str(&format!("{metric}_count {}\n", stats.count));
        }

        out
    }

    /// Renders all metrics as an OpenTelemetry Metrics JSON payload (`resourceMetrics`).
    pub fn to_otel_json(&self) -> Value {
        let mut metrics = Vec::new();
        let ts_nanos = u128::from(current_timestamp_ms()) * 1_000_000;

        for (name, val) in &self.counters {
            metrics.push(json!({
                "name": name,
                "unit": "1",
                "sum": {
                    "isMonotonic": true,
                    "aggregationTemporality": 2,
                    "dataPoints": [{
                        "timeUnixNano": ts_nanos.to_string(),
                        "asInt": val.to_string()
                    }]
                }
            }));
        }

        for (name, val) in &self.gauges {
            metrics.push(json!({
                "name": name,
                "unit": "1",
                "gauge": {
                    "dataPoints": [{
                        "timeUnixNano": ts_nanos.to_string(),
                        "asDouble": val
                    }]
                }
            }));
        }

        for (stage, samples) in &self.timings_ms {
            if samples.is_empty() {
                continue;
            }
            let stats = compute_summary_stats(samples);
            metrics.push(json!({
                "name": format!("{stage}_duration_ms"),
                "unit": "ms",
                "summary": {
                    "dataPoints": [{
                        "timeUnixNano": ts_nanos.to_string(),
                        "count": stats.count,
                        "sum": stats.sum,
                        "quantileValues": [
                            { "quantile": 0.5, "value": stats.p50 },
                            { "quantile": 0.95, "value": stats.p95 },
                            { "quantile": 0.99, "value": stats.p99 }
                        ]
                    }]
                }
            }));
        }

        json!({
            "resourceMetrics": [{
                "resource": {
                    "attributes": [
                        { "key": "service.name", "value": { "stringValue": "chipdoc" } },
                        { "key": "service.version", "value": { "stringValue": env!("CARGO_PKG_VERSION") } }
                    ]
                },
                "scopeMetrics": [{
                    "scope": { "name": "chipdoc-core" },
                    "metrics": metrics
                }]
            }]
        })
    }

    /// Writes the metrics snapshot to `path` (JSON when `.json`, Prometheus text otherwise).
    pub fn export_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let is_json = matches!(
            path.extension().and_then(|e| e.to_str()),
            Some(ext) if ext.eq_ignore_ascii_case("json")
        );
        let payload = if is_json {
            serde_json::to_string_pretty(&self.to_otel_json()).unwrap_or_default()
        } else {
            self.to_prometheus_text()
        };
        std::fs::write(path, payload)
    }

    /// Exports metrics to `CHIPDOC_METRICS_PATH` if the environment variable is configured.
    pub fn export_if_configured(&self) -> std::io::Result<bool> {
        if let Ok(raw_path) = std::env::var("CHIPDOC_METRICS_PATH") {
            let trimmed = raw_path.trim();
            if !trimmed.is_empty() {
                self.export_to_path(Path::new(trimmed))?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

struct SummaryStats {
    count: usize,
    sum: f64,
    p50: f64,
    p95: f64,
    p99: f64,
}

fn compute_summary_stats(samples: &[f64]) -> SummaryStats {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let count = sorted.len();
    let sum: f64 = sorted.iter().sum();
    let quantile = |q: f64| -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let idx = ((count.saturating_sub(1) as f64) * q).round() as usize;
        sorted[idx.min(count - 1)]
    };
    SummaryStats {
        count,
        sum,
        p50: quantile(0.50),
        p95: quantile(0.95),
        p99: quantile(0.99),
    }
}

fn sanitize_metric_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for (idx, ch) in raw.chars().enumerate() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == ':' {
            if idx == 0 && ch.is_ascii_digit() {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "chipdoc_metric".to_string()
    } else {
        out
    }
}

/// Product analytics event compatible with PostHog and Amplitude batch schemas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalyticsEvent {
    pub event: String,
    pub distinct_id: String,
    pub timestamp_ms: u64,
    pub properties: BTreeMap<String, Value>,
}

/// Opt-in product analytics client with strict no-op default and automatic path/PII scrubbing.
#[derive(Debug, Clone)]
pub struct AnalyticsClient {
    enabled: bool,
    distinct_id: String,
    api_key: Option<String>,
    output_path: Option<PathBuf>,
    events: Vec<AnalyticsEvent>,
}

impl AnalyticsClient {
    /// Creates an analytics client with explicit opt-in state and anonymous `distinct_id`.
    pub fn new(enabled: bool, distinct_id: impl Into<String>) -> Self {
        Self {
            enabled,
            distinct_id: redact_sensitive(&distinct_id.into()),
            api_key: None,
            output_path: None,
            events: Vec::new(),
        }
    }

    /// Initializes the client from `CHIPDOC_ANALYTICS_ENABLED`, `POSTHOG_API_KEY`, and `CHIPDOC_ANALYTICS_OUT`.
    pub fn from_env() -> Self {
        let flag_enabled = match std::env::var("CHIPDOC_ANALYTICS_ENABLED") {
            Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
            Err(_) => false,
        };
        let api_key = std::env::var("POSTHOG_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let output_path = std::env::var("CHIPDOC_ANALYTICS_OUT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let enabled = flag_enabled;

        Self {
            enabled,
            distinct_id: "chipdoc-anonymous-agent".to_string(),
            api_key,
            output_path,
            events: Vec::new(),
        }
    }

    /// Configures a local file sink path for captured analytics events.
    pub fn with_output_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.output_path = Some(path.into());
        self
    }

    /// Returns `true` if analytics collection is opted-in.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Records a product analytics event if enabled; strictly no-ops and returns `None` when disabled.
    pub fn track(
        &mut self,
        event: impl Into<String>,
        properties: BTreeMap<String, Value>,
    ) -> Option<AnalyticsEvent> {
        if !self.enabled {
            return None;
        }
        let scrubbed_props = scrub_analytics_properties(properties);
        let record = AnalyticsEvent {
            event: redact_sensitive(&event.into()),
            distinct_id: self.distinct_id.clone(),
            timestamp_ms: current_timestamp_ms(),
            properties: scrubbed_props,
        };
        self.events.push(record.clone());
        Some(record)
    }

    /// Returns all analytics events captured in this session.
    pub fn events(&self) -> &[AnalyticsEvent] {
        &self.events
    }

    /// Formats captured events as a PostHog-compatible `/batch` JSON payload.
    pub fn to_posthog_batch_json(&self) -> Value {
        let batch: Vec<Value> = self
            .events
            .iter()
            .map(|ev| {
                json!({
                    "event": ev.event,
                    "distinct_id": ev.distinct_id,
                    "timestamp": ev.timestamp_ms,
                    "properties": ev.properties,
                })
            })
            .collect();
        let api_key_label = if self.api_key.is_some() {
            "[REDACTED]"
        } else {
            "local"
        };
        json!({
            "api_key": api_key_label,
            "batch": batch,
        })
    }

    /// Flushes captured events to `output_path` (or `CHIPDOC_ANALYTICS_OUT`) when enabled and configured.
    pub fn flush_if_configured(&self) -> std::io::Result<bool> {
        if !self.enabled || self.events.is_empty() {
            return Ok(false);
        }
        if let Some(ref path) = self.output_path {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let payload =
                serde_json::to_string_pretty(&self.to_posthog_batch_json()).unwrap_or_default();
            std::fs::write(path, payload)?;
            return Ok(true);
        }
        Ok(false)
    }
}

fn filesystem_path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:[a-z]:\\[\\\S]+|/(?:home|users|root|private|var|tmp|mnt|projects)/[^\s,;]+)",
        )
        .expect("valid filesystem path regex")
    })
}

fn is_path_like_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    lower.contains("path")
        || lower.contains("file")
        || lower.contains("dir")
        || lower.contains("root")
        || lower.contains("pdf")
}

fn scrub_path_string(raw: &str, force_path_key: bool) -> String {
    let redacted = redact_sensitive(raw);
    if force_path_key {
        let file_name = Path::new(&redacted)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("[REDACTED_PATH]");
        if redacted.contains('/') || redacted.contains('\\') {
            return format!("<scrubbed_path>/{file_name}");
        }
    }
    filesystem_path_regex()
        .replace_all(&redacted, "[REDACTED_PATH]")
        .into_owned()
}

fn scrub_json_value(val: Value, path_key: bool) -> Value {
    match val {
        Value::String(s) => Value::String(scrub_path_string(&s, path_key)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| scrub_json_value(v, path_key))
                .collect(),
        ),
        Value::Object(map) => {
            let mut scrubbed_obj = serde_json::Map::new();
            for (k, v) in map {
                if is_sensitive_key(&k) {
                    scrubbed_obj.insert(k, Value::String("[REDACTED]".to_string()));
                } else {
                    let sub_path_key = path_key || is_path_like_key(&k);
                    scrubbed_obj.insert(k, scrub_json_value(v, sub_path_key));
                }
            }
            Value::Object(scrubbed_obj)
        }
        other => other,
    }
}

fn scrub_analytics_properties(props: BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for (key, value) in props {
        if is_sensitive_key(&key) {
            out.insert(key, Value::String("[REDACTED]".to_string()));
            continue;
        }
        let path_key = is_path_like_key(&key);
        out.insert(key, scrub_json_value(value, path_key));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_w3c_traceparent_round_trip() {
        let header = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let ctx = TraceContext::from_traceparent(header).expect("valid traceparent");
        assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(ctx.span_id, "00f067aa0ba902b7");
        assert_eq!(ctx.parent_span_id, None);
        assert!(ctx.sampled);
        assert_eq!(ctx.to_traceparent(), header);

        // Invalid headers should return None
        assert!(TraceContext::from_traceparent("invalid").is_none());
        assert!(TraceContext::from_traceparent(
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01"
        )
        .is_none());

        // Generated root contexts must always produce valid 32-char trace_ids across multiple invocations
        for _ in 0..5 {
            let root = TraceContext::new_root();
            assert_eq!(root.trace_id.len(), 32);
            assert_eq!(root.span_id.len(), 16);
            let tp = root.to_traceparent();
            assert_eq!(
                TraceContext::from_traceparent(&tp),
                Some(root),
                "generated traceparent should round-trip: {tp}"
            );
        }
    }

    #[test]
    fn test_span_hierarchy_and_attribute_scrubbing() {
        let root_ctx = TraceContext::from_traceparent(
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .expect("valid root context");
        let root_span = TraceSpan::start_with_context("convert_pdf", root_ctx.clone())
            .with_attribute("doc_stem", "mspm0c1105")
            .with_attribute("api_key", "super_secret");

        let child_span = root_span
            .start_stage(PipelineStage::ExtractTables)
            .with_attribute("pages", "24")
            .with_attribute("user_note", "contact engineer@ti.com");

        let child_record = child_span.finish_with_duration_ms(12.5);
        let root_record = root_span.finish_with_duration_ms(45.0);

        assert_eq!(child_record.trace_id, root_record.trace_id);
        assert_eq!(
            child_record.parent_span_id.as_deref(),
            Some(root_record.span_id.as_str())
        );
        assert_eq!(child_record.name, "extract_tables");
        assert_eq!(
            root_record.attributes.get("api_key").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(
            child_record.attributes.get("user_note").map(String::as_str),
            Some("contact [REDACTED_EMAIL]")
        );
    }

    #[test]
    fn test_metrics_prometheus_and_otel_export() {
        let mut registry = MetricsRegistry::new();
        registry.inc_counter("chipdoc_pages_converted_total", 88);
        registry.inc_counter("chipdoc_pages_converted_total", 12);
        registry.set_gauge("chipdoc_sanity_score", 98.5);
        registry.record_timing_ms("pdf_load", 10.0);
        registry.record_timing_ms("pdf_load", 20.0);
        registry.record_timing_ms("pdf_load", 30.0);

        assert_eq!(registry.get_counter("chipdoc_pages_converted_total"), 100);
        assert_eq!(registry.get_gauge("chipdoc_sanity_score"), Some(98.5));

        let prom = registry.to_prometheus_text();
        assert!(prom.contains("# TYPE chipdoc_pages_converted_total counter"));
        assert!(prom.contains("chipdoc_pages_converted_total 100"));
        assert!(prom.contains("# TYPE chipdoc_sanity_score gauge"));
        assert!(prom.contains("chipdoc_sanity_score 98.5000"));
        assert!(prom.contains("# TYPE pdf_load_duration_ms summary"));
        assert!(prom.contains("pdf_load_duration_ms_count 3"));
        assert!(prom.contains("pdf_load_duration_ms_sum 60.0000"));

        let otel = registry.to_otel_json();
        let metrics_arr = &otel["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
        assert!(metrics_arr.is_array());
        assert_eq!(metrics_arr.as_array().unwrap().len(), 3);
    }

    #[test]
    fn test_analytics_client_noop_and_optin_scrubbing() {
        let mut disabled_client = AnalyticsClient::new(false, "agent-1");
        let mut props = BTreeMap::new();
        props.insert("command".to_string(), json!("convert"));
        assert!(disabled_client
            .track("cli_command", props.clone())
            .is_none());
        assert!(disabled_client.events().is_empty());

        let mut enabled_client = AnalyticsClient::new(true, "user@company.com");
        props.insert(
            "input_pdf".to_string(),
            json!(r"C:\Users\alice\Documents\secret_chip.pdf"),
        );
        props.insert("auth_token".to_string(), json!("ghp_secret123456"));
        props.insert(
            "description".to_string(),
            json!("Run by alice@company.com from /Users/alice/work/repo"),
        );

        let ev = enabled_client
            .track("bundle_converted", props)
            .expect("enabled client should record event");

        assert_eq!(ev.distinct_id, "[REDACTED_EMAIL]");
        assert_eq!(
            ev.properties.get("input_pdf").and_then(Value::as_str),
            Some("<scrubbed_path>/secret_chip.pdf")
        );
        assert_eq!(
            ev.properties.get("auth_token").and_then(Value::as_str),
            Some("[REDACTED]")
        );
        let desc = ev
            .properties
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(desc.contains("[REDACTED_EMAIL]"), "got: {desc}");
        assert!(desc.contains("[REDACTED_PATH]"), "got: {desc}");
        assert!(!desc.contains("/Users/alice"));
    }
}
