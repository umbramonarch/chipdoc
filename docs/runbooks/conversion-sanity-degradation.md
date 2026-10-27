# Runbook: Conversion Sanity Score Degradation

- **Applies To**: `chipdoc_core::sanity::compute_sanity_report`, `output/<doc_stem>/meta.json`
- **Associated Alert**: `ChipdocSanityScoreDegraded` (`sanity_score < 85`)
- **Severity**: `SEV-2` / `SEV-3`

---

## 1. Understanding `sanity_score` Deductions

Every `chipdoc convert` or `chipdoc ensure` run computes a deterministic `SanityReport` persisted in `output/<doc_stem>/meta.json`. The score starts at `100` and applies the following deductions (`crates/chipdoc-core/src/sanity.rs`):

| Deduction | Warning Message | Root Cause |
| :--- | :--- | :--- |
| **`-60`** | `No section files were generated (document may be scanned without OCR).` | Input PDF contains only scanned bitmap pages with zero extractable PDF text spans. |
| **`-20`** | `No Markdown headings were detected.` | PDF lacks both a bookmark outline tree (`TOC`) and recognizable bold/sized heading spans. |
| **`-10`** | `Detected N Unicode replacement characters (U+FFFD).` (`N > 25`) | Custom embedded font lacks a valid `/ToUnicode` CMap in the PDF. |
| **`-10`** | `Detected top-level section title starting with 'Table ' or 'Figure '.` | Table or figure captions were misclassified as chapter headings during section sharding. |
| **`-5`** | `Detected raw inline HTML <sub>/<sup> tags in section Markdown.` | Uncleaned HTML subscript/superscript markup leaked into output Markdown. |

---

## 2. Diagnostic Workflow

### Step 2.1: Inspect `meta.json` Warnings and Pipeline Counters

Read the generated `meta.json` in the bundle directory to see which deduction triggered and verify extraction counts:

```powershell
Get-Content output/<doc_stem>/meta.json | ConvertFrom-Json | Select-Object -ExpandProperty sanity
```

Check these key counters in `sanity`:
- `converted_pages` vs `total_pages`
- `tables_extracted` and `multi_page_tables_stitched`
- `registers_indexed` and `bitfields_indexed`
- `figures_detected` and `figure_text_spans_suppressed`
- `replacement_char_count`
- `warnings`

### Step 2.2: Diagnose Specific Degradation Modes

#### Case A: Scanned PDF (`section_files_count == 0` or near-zero `total_spans`)
1. Verify primitive counts with `chipdoc inspect`:
   ```powershell
   cargo run --release -p chipdoc-cli -- inspect <PATH_TO_PDF>
   ```
2. If `total_spans == 0` and `total_images >= total_pages`, the PDF is a raster scan without an OCR text layer. Run an OCR pre-pass (`ocrmypdf input.pdf output_ocr.pdf`) before passing the document to `chipdoc`.

#### Case B: High `replacement_char_count` (`U+FFFD` > 25)
1. Locate which sections and pages contain `\u{FFFD}`:
   ```powershell
   cargo run --release -p chipdoc-cli -- search ""
   ```
2. Inspect the surrounding context using `chipdoc page output/<doc_stem> <PAGE_NUM>`.
3. If a vendor font maps standard bullets, dashes, or mathematical symbols (e.g., $\Omega$, $\mu$, $\pm$) to Private Use Area codepoints, add a deterministic normalization rule in `crates/chipdoc-core/src/cleaner.rs` (`normalize_unicode_text`).

#### Case C: Missing Registers (`registers_indexed == 0` on a known TRM)
1. Inspect the register chapter Markdown in `output/<doc_stem>/sections/`.
2. Check whether the vendor uses a non-standard table header for register bitfields (e.g., `Bits | Name | R/W | Reset | Description`) in `crates/chipdoc-core/src/registers.rs` (`is_register_field_table`).
3. Verify that peripheral inference (`infer_peripheral_name`) recognizes the chapter bookmark pattern.

#### Case D: Broken Table Geometry or Over-Suppressed Diagram Labels
1. Render the specific page figure or inspect the page Markdown:
   ```powershell
   cargo run --release -p chipdoc-cli -- page output/<doc_stem> <PAGE_NUM>
   ```
2. Test disabling `diagram_label_suppression` or `visual_bitbox_dedup` via `CHIPDOC_FEATURES` to confirm whether figure BBox clustering overlapped adjacent prose or tables:
   ```powershell
   $env:CHIPDOC_FEATURES="!diagram_label_suppression"
   cargo run --release -p chipdoc-cli -- convert <PATH_TO_PDF> --pages <PAGE_NUM> -o out/debug-page --force
   ```

---

## 3. Verification After Fix

After adjusting heuristics in `cleaner.rs`, `tables.rs`, `registers.rs`, or `figures.rs`:

1. Run the workspace test suite:
   ```powershell
   cargo test --workspace
   ```
2. Reconvert the reference corpus and verify `sanity_score == 100` with zero regressions in `registers_indexed`, `tables_extracted`, and `xrefs_indexed`:
   ```powershell
   cargo run --release -p chipdoc-cli -- convert samples/mspm0c1105_datasheet.pdf samples/mspm0c1105_trm.pdf -o output/ --force
   cargo run --release -p chipdoc-cli -- status
   ```
