# Runbook: General Incident Response & Error-to-Insight Triage

- **Applies To**: `chipdoc-core`, `chipdoc-cli`, Hybrid Claude Code Plugin hooks
- **Associated Alerts**: `ChipdocConversionFailureSpike`, `ChipdocStageLatencyRegression`, `ChipdocSecurityAuditFailure`
- **Severity**: `SEV-1` / `SEV-2`

---

## 1. Triage & Impact Assessment

When an alert fires or an agent/CI job reports a `chipdoc` failure, capture the following context within the first 5 minutes:

1. **Identify the failing subcommand and correlation ID**:
   - Check structured logs (`stderr` or `$CHIPDOC_ERROR_REPORT_PATH`) for `trace_id`, `stage`, `error_kind`, and `doc_stem`.
2. **Reproduce deterministically with structured JSON logging**:
   ```powershell
   $env:CHIPDOC_LOG="debug"
   $env:CHIPDOC_LOG_FORMAT="json"
   $env:CHIPDOC_TRACE_ID="incident-repro-001"
   $env:RUST_BACKTRACE="1"
   cargo run --release -p chipdoc-cli -- convert <PATH_TO_PDF> -o out/incident-repro --force
   ```
3. **Isolate the failing page range**:
   - If a 1,000-page TRM fails or hangs, binary-search the page range using `--pages`:
   ```powershell
   cargo run --release -p chipdoc-cli -- convert <PATH_TO_PDF> --pages 1-100 -o out/incident-repro --force
   ```

---

## 2. Immediate Mitigation via Runtime Feature Flags (`CHIPDOC_FEATURES`)

`chipdoc` supports zero-recompile subsystem isolation via the `CHIPDOC_FEATURES` environment variable. If a specific heuristic stage regresses on a new vendor PDF layout, disable the offending stage immediately to restore service:

| Failing Stage / Symptom | Feature Flag Override | Effect |
| :--- | :--- | :--- |
| Rayon thread pool contention or memory spike on constrained CI | `CHIPDOC_FEATURES="!parallel_page_extraction"` | Falls back to sequential single-threaded per-page extraction. |
| Over-aggressive bit-box removal dropping valid prose/tables | `CHIPDOC_FEATURES="!visual_bitbox_dedup"` | Retains all visual bit-grid tables without suppression. |
| Prose inside a shaded box mistakenly suppressed as a figure label | `CHIPDOC_FEATURES="!diagram_label_suppression"` | Disables floating diagram text suppression inside figure BBoxes. |
| False-positive table merging across page boundaries | `CHIPDOC_FEATURES="!multipage_table_stitching"` | Emits per-page tables without cross-page `(continued)` stitching. |
| Slow or noisy cross-reference indexing | `CHIPDOC_FEATURES="!hardware_xref_graph"` | Skips `index/xref.tsv` graph construction. |
| Raw PDF read blocked when agent genuinely needs raw inspection | `CHIPDOC_ALLOW_RAW_PDF=1` | Bypasses `scripts/pre_read_pdf_hook.py` guard. |

Example mitigation command:

```powershell
$env:CHIPDOC_FEATURES="!visual_bitbox_dedup,!multipage_table_stitching"
cargo run --release -p chipdoc-cli -- convert <PATH_TO_PDF> -o output/ --force
```

---

## 3. Automated Error-to-Issue Triage Workflow

When `CHIPDOC_ERROR_REPORT_PATH` is configured (e.g. `./out/error-reports.jsonl`), unhandled errors and sanity warnings are logged as structured JSONL records.

1. **Deduplicate and format error reports into GitHub Issue markdown**:
   ```powershell
   python scripts/triage_errors.py --input out/error-reports.jsonl --output out/triage-summary.md
   ```
2. **Create a regression test case**:
   - Add a synthetic unit test in the corresponding `crates/chipdoc-core/src/<module>.rs` module reproducing the exact `TextSpan` / `GridSegment` geometry that triggered the incident.
3. **Verify the fix across the full workspace**:
   ```powershell
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```

---

## 4. Release Rollback Procedure

If a newly merged commit causes a `SEV-1` regression in `main`:

1. Identify the last known-good commit via `git log --oneline -n 5`.
2. Revert the offending commit cleanly on a `fix/revert-<sha>` branch:
   ```powershell
   git checkout -b fix/revert-regression
   git revert --no-edit <OFFENDING_COMMIT_SHA>
   cargo test --workspace
   ```
3. Re-run `chipdoc convert samples/mspm0c1105_datasheet.pdf samples/mspm0c1105_trm.pdf -o output/ --force` to refresh tracked bundles under `output/`.
