---
name: chipdoc
description: >-
  Convert, index, and query microcontroller datasheets, Technical Reference Manuals (TRMs),
  errata, schematics/pinouts, and engineering PDFs using the `chipdoc` CLI. Use this skill
  whenever the user asks about hardware registers, bitfields, memory maps, address offsets,
  reset values, pin multiplexing, electrical characteristics, interrupts, DMA triggers, or
  any `.pdf` manual, instead of reading raw PDFs into context or running blind multi-turn greps.
---

# `chipdoc` — Agent Document Intelligence CLI

Never read a raw technical `.pdf` directly into the LLM context window. Use `chipdoc` to
convert PDFs locally at zero LLM token cost into a **Hierarchical Agent Documentation Bundle**
(`INDEX.md` + `index/*.tsv` + `sections/*.md` + `assets/figures/*.png`) and retrieve exact
hardware facts in a **single CLI call**.

## 1. Check Workspace, Ensure Bundles, & Calibrate Once (If Needed)

Before searching or reading documentation, check which bundles are already indexed or ensure a
PDF is converted (cached hits return in **<2 ms** and automatically configure `.claudeignore`
so converted files never invalidate the prompt cache):

```bash
# List all ready bundles and unconverted PDFs in the workspace
chipdoc status

# Convert a PDF only if not already cached (--lazy-figures skips upfront PNG rasterization)
chipdoc ensure path/to/manual.pdf --lazy-figures
```

### First-Use Calibration Protocol (Idempotent, `<150 ms`)

- If `chipdoc ensure` outputs `[cached, calibrated]` or `[converted, auto_verified]`, **do not calibrate**; proceed directly to 1-turn queries.
- If `chipdoc ensure` prints `[CALIBRATION NEEDED]` (for example, an unfamiliar vendor layout with custom register headings, 3-column bitfield tables, or unbookmarked chapters), inspect the sample lines in the printed probe and run `chipdoc calibrate` **once**:
  ```bash
  # Apply custom regexes, bitfield column mappings, or hardware concept aliases in <150ms from cached IR
  chipdoc calibrate output/<stem> --profile-json '{"vendor_signature":"nordic","aliases":{"I2C":["TWIM","TWIS"]}}'

  # Or mark default extraction as verified if no custom rules are needed
  chipdoc calibrate output/<stem> --accept-defaults
  ```
- Calibration saves `output/<stem>/profile.json` and `.chipdoc/profiles/<vendor_sig>.json`, stamps `calibration_status = "agent_calibrated"` in `meta.json`, and deletes `raw_ir.json` so subsequent calls never ask for calibration again.

## 2. Use 1-Turn Domain Queries ("Build the Lever")

Prefer `chipdoc` domain subcommands over multi-turn `Grep` + `Read` loops. Every subcommand
accepts either a `<query>` (searching all bundles in `./output`) or `<bundle_dir> <query>`,
normalizes C hex (`0x400`, `0x41C00004`) to vendor hex (`400h`, `41C00004h`), expands hardware
concept aliases (`I2C`, `SPI`, `UART`, `CLOCK`, `PIN`, `DMA`), and supports comma-separated
batch queries:

```bash
# 1. Register, Bitfield, Hex Offset, or Multi-Symbol Batch Lookup (1 turn)
chipdoc reg FSUB_0
chipdoc reg "FSUB_0, FSUB_1, 0x41C00004"
chipdoc reg output/mspm0c1105_trm BOOTCFG0 --compact

# 2. Table Lookup + Inline Markdown Rendering + Row Filtering
chipdoc table "Memory Map" --show
chipdoc table "Pin Attributes" --show --row-filter "PA27|PA28"
chipdoc table output/mspm0c1105_datasheet "Operating Conditions" --show

# 3. Cross-Reference Graph Traversal (supports single symbol, alias, or comma-separated batch)
chipdoc xref ADC0
chipdoc xref "PA27, PA10"

# 4. Exact PDF Page or Chapter Section Extraction (uses index/pages.tsv)
chipdoc page output/mspm0c1105_trm 564
chipdoc section output/mspm0c1105_trm "gpio" --max-lines 120

# 5. Parallel SIMD + Regex Search Across All Bundles
chipdoc search "SWDP_MODE" --compact
```

## 3. On-Demand Visual Diagram Inspection

`chipdoc` suppresses scrambled vector diagram labels from Markdown prose and records figure
bounding boxes in `index/figures.tsv`. Only inspect or render a figure PNG when a task needs a
block diagram, timing chart, or package pinout drawing:

```bash
# List matching figures (and optionally render cropped PNG on demand if --lazy-figures was used)
chipdoc figure "Pin Diagram" --render samples/mspm0c1105_datasheet.pdf
```

Then call `Read` on the specific cropped `assets/figures/<fig>.png` file.
