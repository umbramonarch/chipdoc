# `chipdoc` System Architecture & Data Flow

`chipdoc` is a high-performance Rust workspace and Hybrid Claude Code Plugin that converts complex technical and embedded-systems PDFs (microcontroller datasheets, Technical Reference Manuals, errata, and schematics) into **Hierarchical Agent Documentation Bundles** (`INDEX.md` + `index/*.tsv` + `sections/*.md` + `assets/figures/*.png`) and serves 1-turn hardware queries in `<15 ms`.

---

## 1. High-Level Component Topology

| Component | Path | Responsibility |
| :--- | :--- | :--- |
| **`chipdoc-core` (Library)** | `crates/chipdoc-core/` | PDFium FFI binding, FNV-1a fingerprinting, geometric table reconstruction, register bit-box deduplication, vector figure clustering, cross-page table stitching, Hardware Cross-Reference Graph (`xref.tsv`), sanity scoring, and parallel query engine. |
| **`chipdoc-cli` (Binary)** | `crates/chipdoc-cli/` | CLI entrypoint (`chipdoc`) exposing conversion (`convert`, `ensure`, `status`, `inspect`) and 1-turn agent intelligence subcommands (`reg`, `table`, `section`, `page`, `xref`, `figure`, `search`). |
| **Hybrid Claude Code Plugin** | `.claude-plugin/`, `hooks/`, `scripts/`, `skills/` | `SessionStart` workspace discovery hook (`scripts/session_start_hook.py`), `PreToolUse` raw-PDF read guard (`scripts/pre_read_pdf_hook.py`), and `skills/chipdoc/SKILL.md` agent playbook. |
| **Native Runtime Dependency** | `bin/pdfium.dll` / `libpdfium.so` / `libpdfium.dylib` | Google PDFium C++ library dynamically loaded via `pdfium-render` for PDF parsing, glyph extraction, and 200 DPI cropped figure rasterization. |

---

## 2. The 8-Stage Conversion Pipeline (`chipdoc_core::convert_pdf`)

Canonical Mermaid diagram source: [`docs/diagrams/pipeline-flow.mermaid`](diagrams/pipeline-flow.mermaid)

```mermaid
flowchart TD
    subgraph External["External Runtime & Storage Boundaries"]
        PDF[("Input Technical PDF\n(Datasheet / TRM / Errata)")]
        PDFium[["PDFium Native Library\n(pdfium.dll / libpdfium.so)"]]
        Disk[("Agent Documentation Bundle\noutput/{doc_stem}/")]
        Obs[["Observability Sinks\n(Structured Logs / Metrics / Sentry)"]]
    end

    subgraph Pipeline["chipdoc-core 8-Stage Conversion Pipeline"]
        S0["Stage 0: FNV-1a Fingerprint Check\n(pdf_loader::compute_pdf_fingerprint)"]
        S1["Stage 1: PDF Ingestion & Primitives\n(pdf_loader::load_pdf_document)"]
        S2["Stage 2: Parallel Page Cleaning\n(cleaner::clean_pages)"]
        S3A["Stage 3a: Geometric Table Reconstruction\n(tables::extract_page_tables)"]
        S3B["Stage 3b: Register Bit-Box Deduplication\n(registers::suppress_visual_register_bitboxes)"]
        S3C["Stage 3c: Figure & Diagram Suppression\n(figures::detect_page_figures)"]
        S4["Stage 4: Ordered Block Assembly\n(stitcher::assemble_page_blocks)"]
        S5["Stage 5: Cross-Page Table Stitching\n(stitcher::stitch_multipage_tables)"]
        S6["Stage 6: Bookmark Sharding & Xref Graph\n(stitcher + xref)"]
        S7["Stage 7: Cropped Figure PNG Rendering\n(pdf_loader::render_detected_figures)"]
        S8["Stage 8: Sanity Scoring & Bundle Emission\n(sanity + emitter)"]
    end

    PDF --> S0
    S0 -- "Cache Hit (<2ms)" --> Disk
    S0 -- "Cache Miss / --force" --> S1
    PDFium <--> S1
    S1 --> S2
    S2 --> S3A & S3B & S3C
    S3A & S3B & S3C --> S4
    S4 --> S5 --> S6 --> S7
    PDFium <--> S7
    S7 --> S8 --> Disk
    S8 -. "Telemetry / Sanity Score" .-> Obs
```

### Stage-by-Stage Breakdown

1. **Stage 0 — Fast FNV-1a Source Fingerprinting (`pdf_loader::compute_pdf_fingerprint`)**:
   - Hashes up to three `128 KiB` windows (head, midpoint, tail) plus the exact byte length of the input PDF in `<0.2 ms`.
   - If `output/<doc_stem>/meta.json` exists and its `source_hash` matches, `convert_pdf` returns the cached bundle immediately in `<2 ms`.
2. **Stage 1 — PDF Ingestion & Primitive Extraction (`pdf_loader::load_pdf_document`)**:
   - Extracts document metadata, hierarchical bookmark outlines (`TocEntry`), positioned glyph spans (`TextSpan` with font flags and bounding boxes), vector grid segments (`GridSegment`), and graphic/image regions.
3. **Stage 2 — Parallel Page Cleaning (`cleaner::clean_pages`)**:
   - Detects and removes repeating running headers/footers and vendor watermark boilerplate across pages.
   - Normalizes Unicode traps (`U+2013` en-dash $\rightarrow$ `-`, `℃` $\rightarrow$ `°C`) and inserts spacing around subscript kerning collisions (`VIInput` $\rightarrow$ `VI Input`).
4. **Stage 3 — Rayon Data-Parallel Per-Page Extraction**:
   - **3a (`tables::extract_page_tables`)**: Reconstructs cell grids from PDF vector strokes and coordinate alignment, flattens multi-row headers, repairs mid-identifier line wraps (`GEN_EVENT\n0` $\rightarrow$ `GEN_EVENT0`), and strips hyperlink navigation columns (`Section: Go`).
   - **3b (`registers::suppress_visual_register_bitboxes`)**: Identifies 16- and 32-bit visual register bit-grid tables immediately preceding a `Field Descriptions` table, condensing the visual grid into a single compact summary line (`Bitfields: 31:16 RESERVED | 15:0 DATA`).
   - **3c (`figures::detect_page_figures`)**: Matches `Figure X-Y` captions, clusters nearby vector paths and raster images into a unified `FigureRegion`, and suppresses floating diagram labels so pin/block diagrams do not scramble prose.
5. **Stage 4 — Ordered Page Block Assembly (`stitcher::assemble_page_blocks`)**:
   - Tracks active peripheral context (`GPIO`, `ADC0`, `SYSCTL`, `TIMG0`) from TOC bookmarks and headings, formatting register headers with grep-ready anchors (`### PERIPHERAL.REG [offset] (reset)`).
6. **Stage 5 — Cross-Page Table Stitching (`stitcher::stitch_multipage_tables`)**:
   - Merges consecutive tables across page breaks when `(continued)` captions or identical column schemas are detected.
7. **Stage 6 — Bookmark Sharding & Cross-Reference Graph (`stitcher` + `xref`)**:
   - Shards page blocks into chapter Markdown files (`sections/*.md`) driven by PDF bookmarks and builds five flat TSV indexes (`sections.tsv`, `tables.tsv`, `registers.tsv`, `figures.tsv`, `xref.tsv`).
8. **Stage 7 — Cropped Figure Rendering (`pdf_loader::render_detected_figures`)**:
   - Renders detected `FigureRegion` bounding boxes at `200 DPI` to `assets/figures/pXXX-fig-X-Y.png` (or defers rendering until `chipdoc figure --render` when `--lazy-figures` is active).
9. **Stage 8 — Sanity Evaluation & Atomic Emission (`sanity` + `emitter`)**:
   - Computes `SanityReport` (`sanity_score` `0..100`, replacement character count, token estimate), writes `INDEX.md` and `meta.json`, and ensures `output/` is listed in `.claudeignore`.

---

## 3. 1-Turn Query Engine & Hybrid Claude Code Plugin Flow

Canonical Mermaid diagram source: [`docs/diagrams/query-architecture.mermaid`](diagrams/query-architecture.mermaid)

```mermaid
sequenceDiagram
    autonumber
    participant Agent as AI Coding Agent
    participant Hook as Hybrid Hooks
    participant CLI as chipdoc-cli
    participant Query as chipdoc-core::query
    participant Bundle as Bundle Cache (output/)

    Agent->>Hook: SessionStart
    Hook->>Bundle: Discover output/*/meta.json & *.pdf
    Hook-->>Agent: Inject ready bundle summary (<10ms)

    Agent->>Hook: PreToolUse Read("datasheet.pdf")
    Hook-->>Agent: Deny raw PDF Read; steer to chipdoc CLI

    Agent->>CLI: chipdoc reg 0x41C00004 --compact
    CLI->>Query: Normalize hex/symbol & query index/registers.tsv
    Query->>Bundle: Read TSV index + section slice
    Bundle-->>Query: Matched register + bitfields
    Query-->>CLI: Compact Markdown table
    CLI-->>Agent: 1-turn hardware answer (~150 tokens)
```

### Hardware Query Normalization (`chipdoc_core::query`)

- **Hex Offset Equivalence**: Normalizes C hex literals (`0x41C00004`, `0x0004`), vendor hex suffixes (`41C00004h`, `400h`), and zero-padded offsets into a canonical comparable form.
- **Peripheral Symbol Equivalence**: Normalizes `GPIO_FSUB_0`, `GPIO.FSUB_0`, `GPIO->FSUB_0`, and `FSUB_0` across `registers.tsv` and `xref.tsv`.
- **SIMD Parallel Search (`chipdoc search`)**: Uses `memchr` + `rayon` to scan all `sections/*.md` files across multiple bundles in parallel with optional regex and case-sensitivity controls.

---

## 4. Service Boundaries & Failure Modes

| Boundary | Dependency | Failure Mode & Mitigation |
| :--- | :--- | :--- |
| **Native FFI** | `PDFium` (`pdfium.dll` / `libpdfium.so` / `libpdfium.dylib`) | Missing library returns typed `ChipdocError::PdfiumBind` with explicit actionable remediation (`pwsh scripts/fetch_pdfium.ps1`). |
| **Filesystem Cache** | `output/<doc_stem>/` | Corrupted or partial `meta.json` triggers automatic full reconversion; `--force` bypasses cache. |
| **Claude Code Hooks** | `scripts/session_start_hook.py`, `scripts/pre_read_pdf_hook.py` | Fail-open design on malformed stdin JSON (`exit 0`) so hook errors never brick an interactive coding session; `CHIPDOC_ALLOW_RAW_PDF=1` explicitly bypasses the PDF read guard. |
