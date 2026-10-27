# Deployment Observability, Metrics & Release Health (`chipdoc`)

This guide documents how `chipdoc` tracks conversion quality, stage latency, build/test performance, error rates, and release impact across local agent workspaces, CI pipelines (`.github/workflows/ci.yml`), and production observability stacks.

---

## 1. Observability Pillars Overview

| Pillar | Implementation | Configuration / Output |
| :--- | :--- | :--- |
| **Structured Logging** | `chipdoc_core::logging` | `CHIPDOC_LOG=info\|debug\|trace`, `CHIPDOC_LOG_FORMAT=compact\|json\|kv` with automatic sensitive-data redaction (`redact_sensitive`). |
| **Distributed Tracing** | W3C `traceparent` / correlation IDs | `TRACEPARENT` or `CHIPDOC_TRACE_ID` propagated across CLI runs, per-stage spans, and hook invocations. |
| **Metrics & Histograms** | Prometheus / OpenTelemetry exposition | `CHIPDOC_METRICS_PATH=./out/metrics.prom` + per-bundle `output/<doc_stem>/meta.json` telemetry. |
| **Error Tracking & Triage** | Sentry + JSONL Error-to-Insight pipeline | `SENTRY_DSN`, `CHIPDOC_ERROR_REPORT_PATH=./out/error-reports.jsonl`, and `scripts/triage_errors.py`. |
| **Alerting Rules** | Prometheus Alertmanager & CI checks | [`config/alerts.yml`](../config/alerts.yml) linked to [`docs/runbooks/`](runbooks/README.md). |

---

## 2. Exported Metrics Catalog

When `CHIPDOC_METRICS_PATH` is set (or when scraping `output/*/meta.json`), `chipdoc` emits the following Prometheus-compatible metrics:

| Metric Name | Type | Labels | Description |
| :--- | :--- | :--- | :--- |
| `chipdoc_conversion_duration_ms` | `gauge` / `histogram` | `doc_stem`, `cache_hit` | End-to-end wall-clock conversion latency in milliseconds (`<2 ms` on cache hit). |
| `chipdoc_stage_duration_ms` | `gauge` | `doc_stem`, `stage` | Per-stage execution time (`pdf_load`, `cleaner`, `page_extract`, `stitch`, `xref`, `figure_render`, `emit`). |
| `chipdoc_sanity_score` | `gauge` | `doc_stem`, `version` | Structural quality score (`0..100`) computed by `sanity::compute_sanity_report`. |
| `chipdoc_pages_processed_total` | `counter` | `doc_stem` | Total PDF pages parsed and converted into section shards. |
| `chipdoc_tables_extracted_total` | `gauge` | `doc_stem` | Number of reconstructed Markdown tables (after cross-page stitching). |
| `chipdoc_registers_indexed_total` | `gauge` | `doc_stem` | Unique hardware registers indexed in `index/registers.tsv`. |
| `chipdoc_xrefs_indexed_total` | `gauge` | `doc_stem` | Total cross-reference graph edges indexed in `index/xref.tsv`. |
| `chipdoc_replacement_chars_total` | `gauge` | `doc_stem` | Count of Unicode replacement characters (`U+FFFD`) in generated Markdown. |
| `chipdoc_errors_total` | `counter` | `command`, `error_kind` | Total CLI/pipeline errors partitioned by command and `ChipdocError` variant. |

---

## 3. Release Health & CI/CD Performance Tracking

Every commit and pull request in `.github/workflows/ci.yml` validates build health, test latency, static analysis, and bundle regression invariants:

1. **Build & Test Performance Gates**:
   - `cargo fmt --all -- --check` (formatting gate)
   - `cargo clippy --workspace --all-targets -- -D warnings` (zero-warning static analysis)
   - `cargo test --workspace` (unit, integration, normalizer, table geometry, and sanity tests)
2. **Bundle Sanity & Recall Verification**:
   - Pre-built reference bundles under `output/mspm0c1105_datasheet/` and `output/mspm0c1105_trm/` are checked for:
     - `sanity.sanity_score >= 95` (target `100`)
     - `sanity.replacement_char_count == 0`
     - Non-zero `registers_indexed`, `tables_extracted`, and `xrefs_indexed`
3. **Post-Deployment Verification Checklist**:
   Run the following verification sequence after cutting a new release or updating `PDFium`:
   ```powershell
   # 1. Verify binary version and workspace bundle status
   chipdoc --version
   chipdoc status

   # 2. Verify <2ms FNV-1a cache hit path
   chipdoc ensure samples/mspm0c1105_datasheet.pdf samples/mspm0c1105_trm.pdf

   # 3. Verify 1-turn domain queries return deterministic results
   chipdoc reg 0x41C00004 --compact
   chipdoc table "Memory Map" --show
   chipdoc xref PA27
   ```

---

## 4. Alerting & Runbook Mapping

Alert thresholds are defined in [`config/alerts.yml`](../config/alerts.yml). Every alert includes a `runbook_url` pointing to the step-by-step remediation guide in [`docs/runbooks/`](runbooks/README.md):

| Alert Name | Condition | Severity | Linked Runbook |
| :--- | :--- | :--- | :--- |
| `ChipdocSanityScoreDegraded` | `chipdoc_sanity_score < 85` | `SEV-2` | [`docs/runbooks/conversion-sanity-degradation.md`](runbooks/conversion-sanity-degradation.md) |
| `ChipdocConversionFailureSpike` | `increase(chipdoc_errors_total[15m]) > 3` | `SEV-1` | [`docs/runbooks/incident-response.md`](runbooks/incident-response.md) |
| `ChipdocPdfiumBindingFailure` | `chipdoc_errors_total{error_kind="PdfiumBind"} > 0` | `SEV-1` | [`docs/runbooks/pdfium-runtime-troubleshooting.md`](runbooks/pdfium-runtime-troubleshooting.md) |
| `ChipdocStageLatencyRegression` | `chipdoc_conversion_duration_ms{cache_hit="false"} > 30000` | `SEV-2` | [`docs/runbooks/incident-response.md`](runbooks/incident-response.md) |
| `ChipdocSecurityAuditFailure` | `chipdoc_security_audit_vulnerabilities > 0` | `SEV-1` | [`docs/runbooks/incident-response.md`](runbooks/incident-response.md) |
