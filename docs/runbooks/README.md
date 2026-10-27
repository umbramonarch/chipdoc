# `chipdoc` Operational & Incident Runbooks

This directory contains actionable operational runbooks for diagnosing, mitigating, and resolving runtime, extraction, and CI/CD incidents in `chipdoc`.

---

## Runbook Index

| Runbook | Primary Alert / Trigger | Severity | Summary |
| :--- | :--- | :--- | :--- |
| [`incident-response.md`](incident-response.md) | `ChipdocConversionFailureSpike`, `ChipdocStageLatencyRegression`, `ChipdocSecurityAuditFailure` | `SEV-1` / `SEV-2` | End-to-end incident triage, trace correlation, feature-flag rollback, and automated error-to-issue workflow. |
| [`pdfium-runtime-troubleshooting.md`](pdfium-runtime-troubleshooting.md) | `ChipdocError::PdfiumBind`, missing `pdfium.dll` / `libpdfium.so` / `libpdfium.dylib` | `SEV-1` | Resolving dynamic library discovery failures, OS/architecture mismatches, and CI artifact staging issues. |
| [`conversion-sanity-degradation.md`](conversion-sanity-degradation.md) | `ChipdocSanityScoreDegraded` (`sanity_score < 85`) | `SEV-2` / `SEV-3` | Diagnosing drops in bundle sanity scores, `U+FFFD` glyph corruption, broken table geometry, or missing registers. |

---

## Severity Definitions & Response SLOs

| Severity | Definition | Initial Response SLO | Mitigation Target |
| :--- | :--- | :--- | :--- |
| **`SEV-1` (Critical)** | Complete conversion outage, FFI crash/panic on valid PDFs, `PDFium` binding failure blocking CI/agents, or security vulnerability. | `< 15 minutes` | `< 1 hour` (via feature-flag disable or release rollback) |
| **`SEV-2` (High)** | `sanity_score < 85` on reference datasheets/TRMs, major regression in `registers.tsv` / `tables.tsv` recall, or `> 2x` stage latency regression. | `< 1 hour` | `< 4 hours` |
| **`SEV-3` (Moderate)** | Minor formatting cosmetic issues on specific PDF layouts, single figure crop inaccuracy, or non-blocking hook warning. | `< 1 business day` | Next scheduled point release |

---

## Quick Diagnostic Commands

Run these commands from the repository root to gather baseline health signals before escalating:

```powershell
# 1. Verify workspace bundle health and unconverted PDFs
cargo run --release -p chipdoc-cli -- status

# 2. Inspect a failing PDF's bookmark tree and primitive counts without full conversion
cargo run --release -p chipdoc-cli -- inspect samples/mspm0c1105_datasheet.pdf

# 3. Run conversion with JSON structured telemetry and debug logging
$env:CHIPDOC_LOG="debug"
$env:CHIPDOC_LOG_FORMAT="json"
cargo run --release -p chipdoc-cli -- convert samples/mspm0c1105_datasheet.pdf -o out/ --force
```
