# Contributing to `chipdoc` v2

## Rules & Checks

`chipdoc` follows `dema-stack` governance declared in `contracts/stack.toml`.

- Keep changes inside the 5-crate acyclic DAG (`chipdoc-contracts -> chipdoc-svd / chipdoc-pdf / chipdoc-store -> chipdoc-cli`).
- Do not add `#[allow(...)]`, `.unwrap()`, `.expect()`, `panic!()`, or inline comments (`///` and `//!` Rust doc comments are permitted).
- Do not add HTTP/TLS, telemetry, or intermediate IR dump files.
- Never hand-edit `AGENTS.md` or harness configs; regenerate via `dema sync-agents` and `dema sync-harnesses`.
- Use conventional commit subjects (`<= 72` chars) with `Why:` and `Verify:` body sections.

## Verification Before PR

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
$env:CHIPDOC_REQUIRE_PDFIUM = "1"
cargo test --workspace
dema check
dema verify
```
