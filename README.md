# `chipdoc` v2

`chipdoc` is a `dema-stack`-compliant, offline Rust CLI for embedded Hardware-Software Interface (HSI) truth. It ingests **CMSIS-SVD XML** as primary register truth when available and uses **PDFium** extraction for pin-mux alternate-function tables, electrical characteristics, silicon errata, and PDF-only sensors (such as BME280 and INA226).

All generated stores live out-of-tree under OS local app data (`%LOCALAPPDATA%\chipdoc\store\v2`, `~/Library/Caches/chipdoc/store/v2`, `$XDG_CACHE_HOME/chipdoc/store/v2`) or `--store-dir .audit/chipdoc/`.

## Architecture

5-crate strict acyclic DAG:

1. `crates/chipdoc-contracts`: SystemRDL/CMSIS-SVD compatible schemas (`#[serde(deny_unknown_fields)]`, `SwAccess`, `OnWrite: none|woclr|woset|wot`, `DataSource: svd|pdf|merged`, `pdf_page`, `errata_refs[]`), SVD+PDF merger, fail-closed calibration oracle, and Draft 2020-12 JSON Schema generator.
2. `crates/chipdoc-svd`: Pure-Rust CMSIS-SVD 1.1–1.3 XML parser (`roxmltree`) handling property inheritance, `derivedFrom`, `<dim>`/`<dimIncrement>`/`<dimIndex>`, `<cluster>`, `<prependToName>`, `<bitRange>`, `<lsb>`/`<msb>`, `<bitOffset>`/`<bitWidth>`, and `<enumeratedValues>`.
3. `crates/chipdoc-pdf`: PDFium geometric extractor (`pdfium-render` `thread_safe`) for tables, multi-layout registers, pin-mux alternate functions, electrical rows, and errata, plus a deterministic pure-Rust PDF 1.4 golden fixture generator for CI.
4. `crates/chipdoc-store`: Streaming full-file BLAKE3 fingerprinting, crash-safe atomic writes (`temp -> sync_all -> rename` / atomic directory swap), path-traversal guards, two interchangeable storage backends (`sqlite` FTS5 + `STRICT` normalized tables vs. `json-tsv` split schema-versioned files), and the head-to-head benchmark harness.
5. `crates/chipdoc-cli`: `chipdoc` binary exposing `ingest` (`ensure`), `status`, `reg`, `pin` (`mux`), `table`, `electrical`, `errata`, `search`, `verify` (`calibrate`), `bench-store`, and `schema` with strict `--json` output.

## Quick Start

Stage the SHA-256 verified PDFium runtime (`chromium/8230`, Win/Linux/macOS x64+ARM64):

```powershell
pwsh scripts/fetch_pdfium.ps1
```

Or on Linux/macOS:

```sh
sh scripts/fetch_pdfium.sh
```

Build and test:

```powershell
cargo build --workspace --release
$env:CHIPDOC_REQUIRE_PDFIUM = "1"
cargo test --workspace
```

Ingest and query:

```powershell
chipdoc --store-dir .audit/chipdoc ingest --device tm4c123gh6pm --svd samples/tm4c123gh6pm.svd --pdf samples/tm4c123gh6pm_datasheet.pdf
chipdoc --store-dir .audit/chipdoc ingest --device bme280 --pdf samples/bme280_datasheet.pdf
chipdoc --store-dir .audit/chipdoc --json reg 0x4000441c --on-write woclr
chipdoc --store-dir .audit/chipdoc --json pin PA0
chipdoc --store-dir .audit/chipdoc --json verify tm4c123gh6pm
chipdoc --store-dir .audit/chipdoc --json bench-store --iterations 50
```

## Storage Backend Recommendation

Default backend: **`sqlite`** (FTS5 + normalized `STRICT` tables), selectable via `--backend sqlite|json-tsv`. On the 5-manual benchmark (`4,606` registers, `18,111` fields, 50 iterations), `sqlite` beat `json-tsv` on cold write (`2,593.4 ms` vs. `4,573.2 ms`, `1.76x`), incremental sync check (`9.01 ms` vs. `14.03 ms`, `1.56x`), and aggregate 6-query median sum (`35.20 ms` vs. `163.57 ms`, `4.65x`, including `17.9x` faster hex lookups and `11.5x` faster `on_write=woclr` queries), while `json-tsv` used 36.5% less disk (`11.33 MB` vs. `17.85 MB`).

## Security & Hygiene

- Zero HTTP/TLS/Sentry/PostHog/OpenTelemetry dependencies.
- Zero persisted intermediate IR dumps (`dema check` enforces `contracts/retired_terms.toml`).
- `unsafe_code = "forbid"`, `unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`.
- See [SECURITY.md](SECURITY.md), [CONTRIBUTING.md](CONTRIBUTING.md), [CHANGELOG.md](CHANGELOG.md), and [AGENTS.md](AGENTS.md).

## License

MIT — see [LICENSE](LICENSE).
