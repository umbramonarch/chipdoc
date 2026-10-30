# Repository Guidelines (`chipdoc`)

## Project Structure & Module Organization

`chipdoc` converts technical and embedded-systems PDFs (microcontroller datasheets, Technical Reference Manuals, errata, and application notes) into **Hierarchical Agent Documentation Bundles** (`INDEX.md` + chapter `.md` files + flat `.tsv` grep/xref indexes + cropped figure `.png` assets) and provides a 1-turn **Agent Document Intelligence CLI** and **Hybrid Claude Code Plugin**.

- `Cargo.toml`: Workspace manifest defining shared dependencies, lints, and release profiles.
- `clippy.toml`: Workspace Clippy thresholds for cognitive complexity (`35`), function length (`200` lines), and argument count (`8`).
- `crates/chipdoc-core/`: Core extraction, geometry, table reconstruction, register indexing, cross-reference graph, query engine, observability, and bundle emission library.
  - `src/lib.rs`: Pipeline orchestrator (`convert_pdf`, `calibrate_bundle`, `inspect_pdf`) wiring caching, stage spans, feature flags, metrics, and error tracking.
  - `src/model.rs`: Canonical domain structures (`BBox`, `TextSpan`, `TocEntry`, `ExtractedTable`, `RegisterBitfield`, `FigureRegion`, `XrefEntry`, `PageIndexEntry`, `ConvertConfig`).
  - `src/profile.rs`: Declarative document profile (`DocProfile`, `CalibrationStatus`, `CalibrationProbe`, `CachedRawIr`), vendor signature discovery (`.chipdoc/profiles/`), hardware concept aliases (`aliases.tsv`), and `<150ms` cached-IR re-calibration.
  - `src/error.rs`: Typed domain error definitions (`ChipdocError`, `Result`).
  - `src/pdf_loader.rs`: PDFium runtime binding, fast FNV-1a file fingerprinting, metadata & outline (`TOC`) extraction, internal link TOC recovery, shaded header rectangle detection, page text/path/image extraction, and parallel/on-demand figure rendering.
  - `src/cleaner.rs`: Parallel running header/footer removal, statistical margin template eviction, boilerplate stripping, Unicode normalization (`U+2013` -> `-`, `℃` -> `°C`), and subscript kerning spacing (`VIInput` -> `VI Input`).
  - `src/figures.rs`: Figure caption detection, vector/raster bounding-box clustering, prose-safe diagram text-span suppression, and cropped PNG region calculation.
  - `src/tables.rs`: Geometric vector-grid and coordinate-aligned table reconstruction, multi-row header flattening, mid-identifier wrap joining, and navigation column filtering.
  - `src/registers.rs`: Visual 16-/32-/64-bit register bit-box deduplication, flexible 3/4/5-column bitfield table schemas, grep-anchored register header formatting, and `registers.tsv` extraction.
  - `src/stitcher.rs`: Cross-page `(continued)` table stitching and bookmark-driven section sharding.
  - `src/xref.rs`: Hardware Cross-Reference Graph builder (`index/xref.tsv`) linking peripherals, registers, bitfields, table rows/pins, figures, and chapters.
  - `src/query.rs`: Multi-bundle discovery, hardware hex/symbol normalizer (`0x400` <-> `400h`, `GPIO_FSUB_0` <-> `GPIO.FSUB_0`), hardware alias expansion, multi-symbol batch queries, 1-turn domain queries (`reg`, `table`, `section`, `page`, `xref`, `figure`), and parallel SIMD (`memchr` + `rayon`) search.
  - `src/emitter.rs`: Output writer for `INDEX.md`, `sections/*.md`, `index/*.tsv` (`sections.tsv`, `tables.tsv`, `registers.tsv`, `figures.tsv`, `xref.tsv`, `pages.tsv`, `aliases.tsv`), `meta.json`, `.claudeignore`, and `--single-file`.
  - `src/sanity.rs`: Conversion sanity scoring and token-efficiency diagnostics.
  - `src/logging.rs`: Structured logger (`Compact`, `Json`, `KeyValue`) with `log::Log` facade integration and automatic PII/secret redaction (`redact_sensitive`).
  - `src/telemetry.rs`: W3C `traceparent` distributed tracing (`TraceContext`, `TraceSpan`), stage duration metrics (`MetricsRegistry` with Prometheus and OpenTelemetry JSON export), and opt-in analytics (`AnalyticsClient`).
  - `src/error_tracking.rs`: Contextual error tracker (`ErrorTracker`, `Breadcrumb`, `ErrorContextEnvelope`) with ring-buffer breadcrumbs and Sentry-compatible JSON reporting.
  - `src/features.rs`: Runtime feature flag registry (`FeatureFlag`, `FeatureFlags`) configurable via `CHIPDOC_FEATURES` and `--features`.
- `crates/chipdoc-cli/`: Command-line interface binary (`chipdoc`) implementing `convert`, `ensure`, `calibrate`, `status`, `inspect`, `reg`, `table`, `section`, `page`, `xref`, `figure`, and `search`.
  - `src/main.rs`: CLI entry point supporting global `--pdfium-dir`, `--features <SPEC>`, and `--log-format <FORMAT>` flags.
- `.claude-plugin/`, `hooks/`, `scripts/`, `skills/chipdoc/`: Hybrid Claude Code plugin (`SessionStart` bundle discovery hook, `PreToolUse` raw PDF read guard, and `SKILL.md`).
- `docs/`: Architecture and operational documentation, including [Architecture Overview](docs/architecture.md), [Pipeline Flow Diagram](docs/diagrams/pipeline-flow.mermaid), [Query Architecture Diagram](docs/diagrams/query-architecture.mermaid), [Deployment & Observability](docs/deployment-observability.md), and [Operational Runbooks](docs/runbooks/README.md).
- `samples/`: Local PDF test corpus (`samples/*.pdf` is gitignored; `samples/README.md` is tracked).
- `bin/`: Local runtime location for `pdfium.dll` / `libpdfium.so` / `libpdfium.dylib` (gitignored).
- `scripts/fetch_pdfium.ps1`: PowerShell helper to download or copy the platform PDFium dynamic library into `bin/`.
- `scripts/check_repo_hygiene.py`, `scripts/check_workspace_deps.py`, `scripts/validate_agents_md.py`: Automated repository hygiene, dependency drift, and documentation consistency validators.

## Build, Test, and Development Commands

- `pwsh scripts/fetch_pdfium.ps1`: Ensure `bin/pdfium.dll` is present locally.
- `cargo build --release`: Build optimized `chipdoc` binary (`target/release/chipdoc.exe`).
- `cargo test --workspace`: Run all unit and integration tests across the workspace.
- `cargo fmt --all -- --check`: Check Rust formatting.
- `cargo clippy --workspace --all-targets -- -D warnings`: Run strict static analysis with zero warnings permitted.
- `cargo run --release -p chipdoc-cli -- ensure samples/mspm0c1105_datasheet.pdf samples/mspm0c1105_trm.pdf -o output/`: Ensure PDFs are converted and cached.
- `cargo run --release -p chipdoc-cli -- status`: Show ready bundles and unconverted PDFs in the workspace.
- `cargo run --release -p chipdoc-cli -- reg 0x41C00004`: Query register by C hex offset, vendor hex offset, or peripheral/register name.
- `cargo run --release -p chipdoc-cli -- table "Memory Map" --show`: Search tables and render inline Markdown.
- `cargo run --release -p chipdoc-cli -- xref PA27`: Query the Hardware Cross-Reference Graph across all bundles.

## Environment Variables

Copy `.env.example` to `.env` for local overrides (`.env` is gitignored; see [SECURITY.md](SECURITY.md) for secret-handling rules):

- `PDFIUM_DYNAMIC_LIB_PATH` / `PDFIUM_LIB_PATH`: Directory containing `pdfium.dll`, `libpdfium.so`, or `libpdfium.dylib` (defaults to `./bin`).
- `CHIPDOC_ALLOW_RAW_PDF`: Set to `1` to bypass the `PreToolUse` raw PDF guard hook (`scripts/pre_read_pdf_hook.py`) when binary inspection is explicitly needed.
- `CHIPDOC_LOG`: Minimum structured log level (`trace`, `debug`, `info`, `warn`, `error`; default `info`).
- `CHIPDOC_LOG_FORMAT`: Structured log wire format (`compact`, `json`, or `kv`; default `compact`).
- `CHIPDOC_FEATURES`: Comma-separated runtime feature flag overrides (e.g. `+strict_table_grid,-visual_bitbox_dedup`).
- `TRACEPARENT`: W3C Trace Context header (`00-<trace-id>-<span-id>-<flags>`) for distributed trace correlation.
- `CHIPDOC_METRICS_PATH`: Optional file path where Prometheus (`*.prom`) or OpenTelemetry JSON (`*.json`) stage metrics are exported.
- `SENTRY_DSN` / `CHIPDOC_ERROR_REPORT_PATH`: Optional Sentry DSN and local JSON error envelope sink for contextualized error reporting.
- `CHIPDOC_ANALYTICS_ENABLED`: Opt-in product analytics toggle (`0` by default; strictly no-op unless enabled).

## Testing & Test Naming Conventions

- **Unit Tests**: Placed inline inside each module under `#[cfg(test)] mod tests` using descriptive `test_<behavior>` function names.
- **Integration Tests**: Placed in `crates/chipdoc-core/tests/pipeline_integration_test.rs` and `crates/chipdoc-cli/tests/cli_integration_test.rs`. Every integration test file under `crates/*/tests/` must match `*_test.rs` or `*_tests.rs` (enforced by `scripts/check_repo_hygiene.py`).
- **Benchmarks**: Synthetic 50-page datasheet pipeline benchmark in `crates/chipdoc-core/benches/pipeline_bench.rs` (`cargo bench -p chipdoc-core -- --quick`).
- **Flaky Test Detection & Retries**: Configured in `.config/nextest.toml` with JUnit XML timing reports and automatic retry detection under the `ci` profile.
- **Coverage Thresholds**: Minimum `70%` line coverage enforced in CI via `cargo llvm-cov` and configured in `tarpaulin.toml`.

## Coding Style & Naming Conventions

- **Rust Edition 2021+**: Follow `rustfmt` defaults (4-space indentation, `snake_case` functions/modules, `PascalCase` types/traits, `SCREAMING_SNAKE_CASE` constants).
- **Complexity & Hygiene Limits**: Functions must stay within `clippy.toml` thresholds (`cognitive-complexity-threshold = 35`, `too-many-lines-threshold = 200`), files must stay under `1500` non-test SLOC, and any technical debt comment must link an issue (`TODO(#123): description`).
- **Vendor-Neutral Rules**: Keep all extraction heuristics 100% vendor-neutral. Never hardcode specific chip part numbers or vendor strings to pass a single test document; rely on structural patterns (vector geometry, bookmark hierarchy, bit-range patterns `31..0`, hex offset syntax `0x...` / `...h`, caption conventions `Figure X-Y` / `Table X-Y`).
- **Error Handling**: Use typed errors (`thiserror`) in `chipdoc-core` and contextual reporting (`anyhow`) in `chipdoc-cli`. Never `unwrap()` untrusted PDF content streams when graceful fallback is possible.

## Commit & Pull Request Guidelines

- **Branch workflow**: Work on dedicated feature or fix branches (`feat/<topic>`, `fix/<topic>`, `docs/<topic>`, `chore/<topic>`) and merge to `main`. See [CONTRIBUTING.md](CONTRIBUTING.md) for full contributor workflow.
- **Verification before commit**: Every commit must pass `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `python scripts/check_repo_hygiene.py`, `python scripts/check_workspace_deps.py`, and `python scripts/validate_agents_md.py`.
- Update `CHANGELOG.md` under `[Unreleased]` for user-visible features or fixes.
