# Changelog

## 2.0.0 - 2026-12-25

### Changed
- Redesigned `chipdoc` into a `dema-stack`-compliant 5-crate Rust workspace (`chipdoc-contracts`, `chipdoc-svd`, `chipdoc-pdf`, `chipdoc-store`, `chipdoc-cli`).
- Adopted SystemRDL/CMSIS-SVD compatible contracts (`#[serde(deny_unknown_fields)]`, `sw_access`, `on_write: none|woclr|woset|wot`, `source: svd|pdf|merged`, `pdf_page`, `errata_refs[]`).
- Switched to SVD-first ingestion via `roxmltree` with PDFium extraction for pin-mux alternate-function tables, electrical characteristics, errata, and PDF-only sensors (BME280, INA226).
- Replaced silent `100/100` scoring with a fail-closed SVD-vs-PDF and register-density calibration oracle.
- Moved all generated stores out-of-tree (`%LOCALAPPDATA%\chipdoc\store\v2` / `$XDG_CACHE_HOME/chipdoc/store/v2` / `--store-dir .audit/chipdoc/`) with full-file BLAKE3 fingerprinting and atomic writes.
- Prototyped and benchmarked two interchangeable storage backends (`sqlite` FTS5 + `STRICT` tables vs. `json-tsv` split schema-versioned files), defaulting to `sqlite`.
- Pinned PDFium binary staging (`scripts/fetch_pdfium.ps1` and `scripts/fetch_pdfium.sh`) to `chromium/8230` with SHA-256 verification across Windows, Linux, and macOS (x64 + ARM64).
- Added a committed real-PDF PDFium golden regression fixture and dual-OS (`ubuntu-latest`, `windows-latest`) CI workflow.

### Removed
- Removed telemetry, Sentry, analytics, Python hook scripts, stray `docs/`, intermediate IR dump persistence, and default in-repo `output/*.md` generation.
