# Changelog

All notable changes to this project are listed here. Versions follow
[Semantic Versioning](https://semver.org/), and the version lives in
`.claude-plugin/plugin.json` and `Cargo.toml`.

## [Unreleased]

### Added

- **Agent-Calibrated Document Intelligence & High-Efficiency Indexing (`profile.rs`, `pdf_loader.rs`, `cleaner.rs`, `tables.rs`, `registers.rs`, `emitter.rs`, `query.rs`, `main.rs`)**:
  - Declarative `DocProfile` (`output/<stem>/profile.json` and `.chipdoc/profiles/<vendor_sig>.json`), `CalibrationStatus`, `CalibrationProbe`, and cached PDFium IR (`raw_ir.json`) enabling 1-time `<150ms` agent calibration via `chipdoc calibrate` without re-running PDFium.
  - PDFium improvements: invisible OCR render mode (Mode 3) filtering, numeric font weight (`>= 600`) and fixed-pitch detection, internal PDF link (`page.links()`) TOC recovery when bookmarks are absent, and shaded header rectangle edge synthesis for borderless tables.
  - Statistical running header/footer margin template eviction, 64-bit (`63..0`) and ascending (`0..31`) bit-box deduplication, RISC-V/Nordic access tokens (`WARL`, `WLRL`, `WPRI`, `W1C`, `W1S`, `RO`, `RW`), 3-column and reordered bitfield table schemas (`Bits | Field | Description`, `Field | Bits | Access | Reset | Description`), and prose-safe callout box preservation in `figures.rs`.
  - Exact page-to-line index (`index/pages.tsv` + `<!-- page: N -->`), hardware concept alias index (`index/aliases.tsv`) with 1-turn query expansion, comma-separated multi-symbol batch queries (`chipdoc reg "A,B,C"`, `chipdoc xref "PA0,PA1"`), inline table row filtering (`chipdoc table <q> --show --row-filter <PAT>`), and full-width pinout/short-hex cross-referencing.
- **Observability, Telemetry, Error Tracking & Runtime Feature Flags (`logging.rs`, `telemetry.rs`, `error_tracking.rs`, `features.rs`)**:
  - Structured logger (`Compact`, `Json`, `KeyValue`) with `log::Log` facade integration (`init_global_logger()`) and automatic PII/credential scrubbing (`redact_sensitive`).
  - W3C `traceparent` distributed tracing (`TraceContext`, `TraceSpan`), stage latency histograms and counters (`MetricsRegistry` with Prometheus text and OpenTelemetry JSON export via `CHIPDOC_METRICS_PATH`), and strictly opt-in product analytics (`AnalyticsClient`).
  - Contextualized error tracking (`ErrorTracker`, `Breadcrumb`, `ErrorContextEnvelope`) with bounded breadcrumb ring buffers and Sentry-compatible JSON reporting (`SENTRY_DSN`, `CHIPDOC_ERROR_REPORT_PATH`).
  - Runtime feature flag infrastructure (`FeatureFlag`, `FeatureFlags`) configurable via `CHIPDOC_FEATURES` and CLI `--features <SPEC>`.
- **Integration Test Suite, Benchmarks & Quality Gates**:
  - Multi-page end-to-end synthetic TRM conversion and query integration tests (`crates/chipdoc-core/tests/pipeline_integration_test.rs`) and CLI subcommand integration tests (`crates/chipdoc-cli/tests/cli_integration_test.rs`).
  - 50-page datasheet pipeline benchmark (`crates/chipdoc-core/benches/pipeline_bench.rs`) and CPU/heap profiling helper (`scripts/profile.ps1`).
  - Automated repository hygiene (`scripts/check_repo_hygiene.py`), workspace dependency drift (`scripts/check_workspace_deps.py`), and `AGENTS.md` synchronization (`scripts/validate_agents_md.py`) gates wired into pre-commit hooks and CI.
  - Architecture documentation (`docs/architecture.md`), Mermaid diagrams (`docs/diagrams/*.mermaid`), operational runbooks (`docs/runbooks/*`), deployment observability guide (`docs/deployment-observability.md`), `.env.example`, `CONTRIBUTING.md`, and `SECURITY.md`.

### Fixed

- **Table Vertically Merged Cell (`rowspan`) & Header Reconstruction (`tables.rs`)**:
  - Reconstructed vertically merged cells (`rowspan`) in multi-row tables (such as TI `Table 6-2. Pin Attributes`) by checking per-column horizontal `GridSegment` coverage across row boundaries, formatting merged cell spans once without boundary duplication, and propagating pin/identifier values across sub-rows.
  - Inherited preceding section headings for uncaptioned specification tables (`7.1 Absolute Maximum Ratings`, `7.2 ESD Ratings`, `7.3 Recommended Operating Conditions`) and inferred semantic `SYMBOL | PARAMETER | TEST CONDITIONS` and `Offset | Register` headers in place of synthetic `Col N` placeholders.
  - Prevented revision-history table cell notes (`Table 19: ...: Note 2 removed;`) from splitting bordered tables, prevented same-width adjacent bitfield tables from merging across `<NAME> Register` headings or repeated `Bits | Name | Description` header bands, and rejected uncaptioned source-code listing boxes from unruled table extraction.
- **Register Summary Map, `<NAME> Register` Headings & Offset Disambiguation (`registers.rs`, `emitter.rs`)**:
  - Added `<REG_NAME> Register` heading and `Table N. <REG_NAME> Register` caption recognition backed by per-section Register Summary (`Offset | Name | Group`) lookup tables.
  - Validated `bits` column syntax (`is_valid_bit_spec`) before indexing `RegisterBitfield` rows so repeated headers or prose lines never enter `registers.tsv`.
  - Disambiguated colliding register names at distinct offsets within the same peripheral (`CPU_INT_IIDX` vs `GEN_EVENT_IIDX` or `<REG>_<OFFSET>`) and tracked unique registers by `(peripheral, register, offset)`.
- **Cleaner, Xref, Figure & Query Precision (`cleaner.rs`, `xref.rs`, `figures.rs`, `query.rs`)**:
  - Repaired intra-word kerning splits (`"memo ry"` -> `"memory"`, `"instru ction"` -> `"instruction"`), rejoined split supply subscripts (`V DDA` -> `VDDA`, `V DDIO1` -> `VDDIO1`), and stripped standalone CAD drawing asset IDs (`MS44733V2`).
  - Filtered 2-line wrapped "List of Figures" TOC entries in `figures.rs` and excluded `:line_number` location suffixes when matching numeric queries in `chipdoc figure`.
  - Filtered short/trivial hex constants (`0x0000`, `0x1FFF`, `0xFFFFFFFF`) from `table_row` cross-references in `xref.rs` and excluded empty package columns from `xref.tsv` row previews.
  - Enforced `periph_filter_ok` on template register matches (`TIM1_CR1`), suppressed short (`<= 3` char) suffix substring matches against bitfield names (`ADC_CR`, `RCC_CR`), and applied tiered exact-match cutoff in `chipdoc reg`.
- **Calibration, CLI Flags, Logging & Cache Completeness (`profile.rs`, `sanity.rs`, `logging.rs`, `lib.rs`, `main.rs`)**:
  - Retained `raw_ir.json` across calibration runs for repeatable `<150ms` re-calibration (with automatic source PDF fallback when `raw_ir.json` is absent) and eliminated false-positive `needs_calibration` triggers on pure datasheets.
  - Enabled `allow_hyphen_values = true` on `--features` (`--features "-visual_bitbox_dedup"`), wired `StrictTableGrid` and `StructuredTelemetry` flags and `--log-format` into the pipeline and `calibrate` subcommand, made `.claudeignore` header insertion idempotent, and checked `pages.tsv` and `aliases.tsv` in `try_load_cached_bundle`.
  - Added unboxed header band capture above table top borders, 4-column inline `FIELD: description` bitfield schema support (`Bits | Description | Type | Reset`), and `<PERIPH>: <REG> Register` heading extraction for RP2040-style datasheets (`BUG-01`).
  - Computed prose bitfield reset values from parent register reset values (`0x...`, `...h`, `0b...` with `X` mask awareness) and inferred `RO`, `RW1C`, `RW0C`, and `WO` access modes from prose descriptions (`BUG-02`).
  - Added AVR/Microchip `<sec> <REG> – <Title> Register` heading recognition, inline `0x3F (0x5F)` bit-box offset & `Initial Value` bit-row parsing, and bulleted/en-dash prose bitfield extraction (`BUG-03`).
  - Supported left-sidebarfigure captions (`Figure 3` / `Figure 4` beside right-column artwork) and rejected uncaptioned sliced-prose link-box tables (`BUG-04`).
  - Fixed Y-band collinear horizontal segment merging and `colspan` cell rebalancing in electrical tables (`BUG-05`), suppressed chapter mini-TOC lines with trailing page numbers from heading promotion (`BUG-06`), enforced word-boundary summary truncation and tiered score cutoffs in `xref` (`BUG-07`), and normalized `V DD/DDA` -> `VDD/VDDA`, soft-hyphens, split uppercase identifiers, and landscape `N/M` page footers (`BUG-08`).
  - Formatted `CalibrationProbe` banner status tags dynamically (`[AUTO-VERIFIED]`, `[CALIBRATED]`, `[CALIBRATION NEEDED]`), added `ChipdocError::InvalidRegex`, gitignored `/.chipdoc/` with workspace-root profile discovery, and wired `CHIPDOC_METRICS_PATH` and `CHIPDOC_ERROR_REPORT_PATH` into `calibrate_bundle` and `inspect_pdf` (`BUG-09`..`BUG-12`).

## [1.1.0] - 2026-10-27

### Added

- **Expanded Universal Register & Bitfield Extraction (`registers.rs`, `stitcher.rs`, `emitter.rs`)**:
  - Support for arrayed and formula-offset inline register headings (`REG[y] (Offset = 41C00024h + formula)`), 2-line wrapped register headings with alternate modes (`[alternate] (PERIPH_REG)`), kerning spaces inside parenthesized acronyms (`(PERIPH_REG1 0)` -> `PERIPH_REG10`), `Address:` metadata lines, unnumbered bold register headings, numbered plain register headings, and prefixed/binary reset values (`System reset value:`, `Backup domain reset value:`, `POR:`, `0b...`).
  - Support for non-contiguous bit lists (`Bits 24, 14:12`), `+` arithmetic in field names (`EXTIm+3[7:0]`), space-delimited uppercase prose bitfields without colons (`Bits 31:16 REV_ID[15:0] Revision identifier`), and context-aware `R/W` vs `RO` access inference that avoids false-positive `RO` on conditional `"read-only when..."` clauses.
  - Long uppercase identifier line-wrap joining inside narrow table columns (`FACTORYRESETCMDAC\nCESS` -> `FACTORYRESETCMDACCESS`).
  - Peripheral context tracking across chapter headings, register acronyms, slash-separated peripheral groups, and multi-page register definitions while ignoring functional subheadings.
- **Geometric Table, Stitching & Figure Improvements (`tables.rs`, `stitcher.rs`, `figures.rs`)**:
  - Break detection between vertically separated table clusters when separated by captions, section/register headings, 16-/32-bit bit-number headers, callout headers (`Note`), or full-width body paragraphs.
  - Sub-column track discovery inside wide unruled table columns (`>110 pt`) such as multi-package pinout tables.
  - Lookahead cross-page table stitching across intervening footnote/page-number tables (`i + 2`) and minor column-count differences (`<= 1` empty margin column).
  - Uncaptioned vector diagram rejection in `tables.rs` and strict caption/prose boundary detection in `figures.rs`.
- **Cleaner, Bookmark & Sharding Refinements (`cleaner.rs`, `pdf_loader.rs`, `emitter.rs`, `sanity.rs`)**:
  - Inline HTML/XML markup tag stripping (`<Sup>`, `</Sup>`, `<sub>`, etc.) in body text, PDF metadata, and bookmarks.
  - Filtering of `Table N.` and `Figure N.` caption bookmarks from chapter sharding while preserving `Table of Contents`.
  - Shared-page section boundary routing in `stitcher.rs` so trailing subsections on a boundary page stay in their parent chapter before the next top-level heading.
  - Alternating odd/even running header/footer stripping, whole-line margin eviction, `N/M` page counter stripping, superscript attachment (`I2C`, `®`, `™`), and acronym/cross-reference boundary spacing.
  - Automatic cleanup of stale `.md` files in `sections/` during bundle emission.
- **Hardware Cross-Reference Graph & 1-Turn Query Engine (`xref.rs`, `query.rs`, `main.rs`)**:
  - Full-row scanning (`take(12)`) for pin names and memory-map addresses in wide multi-package tables, plus peripheral sanitization to prevent `(continued)` table artifacts.
  - Multi-page `RegCard` merging, template-to-concrete peripheral/register matching (`GPIOA_MODER` <-> `GPIOx_MODER`, `USART1_CR1` <-> `USART_CR1`, `DMA1_CCR1` <-> `DMA_CCRx`), and underscore bitfield fallback (`SWDP_MODE`, `OBL_LAUNCH`).
  - `chipdoc page <N>` multi-bundle lookup when `<bundle>` is omitted, dotted sub-section lookup (`chipdoc section 10.3`), and exact word-boundary pin/symbol matching in `chipdoc xref`.

## [1.0.0] - 2026-10-26

### Added

- **Core PDF-to-Agent Extraction Engine (`crates/chipdoc-core`)**:
  - PDFium-backed document loader (`pdf_loader.rs`) with fast FNV-1a file fingerprinting, bookmark (`TOC`) hierarchy extraction, positioned text spans, vector path segments, and raster images.
  - Parallel running header/footer and boilerplate stripper (`cleaner.rs`) with Unicode and subscript normalization (`–0.3` -> `-0.3`, `℃` -> `°C`, `VIInput` -> `VI Input`).
  - Vector and raster figure region detector (`figures.rs`) supporting both top-caption and bottom-caption figure conventions, suppressing scrambled diagram labels from Markdown prose, and rendering cropped figure PNGs (`assets/figures/`) with parallel fast PNG encoding or `--lazy-figures`.
  - Geometric vector-grid and coordinate-aligned table engine (`tables.rs` & `stitcher.rs`) with multi-level header flattening, mid-identifier wrap repair (`GEN_EVENT\n0` -> `GEN_EVENT0`), navigation link column removal (`Go`), diagram-grid rejection, and cross-page `(continued)` table stitching.
  - Multi-format register and bitfield extractor (`registers.rs`) supporting both inline/tabular register definitions (`Offset = ...` + `Field Descriptions` tables) and parenthesized/prose register definitions (`Address offset: 0x...` + `Bits X:Y FIELD:` blocks), with visual 16-/32-bit bit-box deduplication (`index/registers.tsv`).
  - Hardware Cross-Reference Graph builder (`xref.rs`) emitting `index/xref.tsv` to link peripherals, registers, bitfields, pin/memory-map table rows, figures, and chapters across the document.
  - Hierarchical Agent Documentation Bundle emitter (`emitter.rs`) writing `INDEX.md`, `sections/*.md`, `index/*.tsv`, `meta.json`, `--single-file`, and `.claudeignore` prompt-cache protection.
- **1-Turn Agent Document Intelligence CLI (`crates/chipdoc-cli` & `query.rs`)**:
  - `chipdoc status [--compact]`: Scans the workspace for ready bundles and unconverted `.pdf` files.
  - `chipdoc ensure <pdf...> [--lazy-figures]`: Converts PDFs with `<2ms` incremental cache hits when unchanged.
  - `chipdoc reg <query> [--compact]`: 1-turn register and bitfield lookup with C/vendor hex normalization (`0x41C00004` <-> `41C00004h`) and peripheral-prefix splitting (`GPIO_FSUB_0` <-> `GPIO.FSUB_0`).
  - `chipdoc table <query> [--show]`: Searches table captions/columns and prints reconstructed Markdown tables inline.
  - `chipdoc xref <symbol>` (alias `chipdoc explain`): Traverses the Hardware Cross-Reference Graph across all bundles.
  - `chipdoc page <bundle> <pages>` and `chipdoc section [query]`: Extracts Markdown slices by original 1-based PDF page number or chapter shard.
  - `chipdoc figure [query] [--render <pdf>]`: Lists detected figures and renders cropped PNGs on demand.
  - `chipdoc search <pattern> [--compact]`: Parallel SIMD (`memchr`) + Regex search across all bundles in `./output`.
  - `chipdoc convert` and `chipdoc inspect`.
- **Hybrid Claude Code Plugin (`.claude-plugin/`, `hooks/`, `scripts/`, `skills/chipdoc/`)**:
  - `.claude-plugin/plugin.json` and `.claude-plugin/marketplace.json` manifests.
  - `SessionStart` hook (`scripts/session_start_hook.py`) injecting workspace bundle and PDF status into session context.
  - `PreToolUse` hook (`scripts/pre_read_pdf_hook.py`) blocking raw `.pdf` `Read` calls and steering agents to `chipdoc`.
  - `/chipdoc` skill (`skills/chipdoc/SKILL.md`) teaching 1-turn CLI retrieval workflows.

[Unreleased]: https://github.com/umbramonarch/chipdoc/compare/v1.1.0...HEAD
[1.1.0]: https://github.com/umbramonarch/chipdoc/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/umbramonarch/chipdoc/releases/tag/v1.0.0
