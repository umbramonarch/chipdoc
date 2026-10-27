# Security Policy & Secrets Management (`chipdoc`)

`chipdoc` processes untrusted and vendor-supplied PDF documents (microcontroller datasheets, Technical Reference Manuals, errata, and schematics) locally on developer workstations, CI runners, and AI agent sandboxes. This document defines supported versions, secrets management rules, sensitive-data log scrubbing, PDF parsing safety boundaries, and vulnerability reporting procedures.

---

## Supported Versions

Security fixes and dependency patches are applied to the latest release branch:

| Version | Supported | Status |
| :--- | :--- | :--- |
| `1.1.x` | Yes | Active development & security updates |
| `1.0.x` | Security fixes only | Maintenance support |
| `< 1.0.0` | No | End of life |

---

## Secrets Management Policy

1. **Zero Committed Secrets**:
   - Never commit `.env` files, API tokens, Sentry DSNs, PostHog keys, signing certificates, or proprietary NDA datasheets to the repository.
   - `.gitignore` explicitly blocks `.env`, `/samples/*.pdf`, and `/bin/*` shared libraries.
2. **Environment Template (`.env.example`)**:
   - All supported runtime configuration variables are documented in [`.env.example`](.env.example) with safe, empty, or local-only defaults.
   - Copy `.env.example` to `.env` for local overrides; `.env` is never tracked by Git.
3. **CI/CD & Production Secret Injection**:
   - In GitHub Actions (`.github/workflows/ci.yml`), sensitive values must be injected exclusively via encrypted GitHub Actions Secrets (`${{ secrets.SENTRY_DSN }}`, `${{ secrets.CARGO_REGISTRY_TOKEN }}`) scoped to least-privilege environment roles.
   - For containerized or cloud agent deployments, inject secrets at runtime via cloud secret managers (AWS Secrets Manager, GCP Secret Manager, HashiCorp Vault) or encrypted SOPS manifests—never bake secrets into Docker images or `.devcontainer` definitions.
4. **Automated Pre-Commit & CI Secret Scanning**:
   - All pull requests are scanned for accidental credential patterns, high-entropy strings, and tracked `.env` or private key files before merge.

---

## Sensitive-Data Log Scrubbing & Privacy

- **Automatic Redaction (`chipdoc_core::logging::redact_sensitive`)**:
  - Structured log events, error reports, and diagnostic traces automatically scrub patterns matching bearer tokens (`Bearer ...`), API keys (`sk-...`, `phc_...`, `ghp_...`), Sentry DSN credentials, and user home directory paths before writing to `stderr` or diagnostic sinks.
- **Zero-Content Telemetry**:
  - `chipdoc` operates 100% offline by default (`CHIPDOC_ANALYTICS_ENABLED=0`).
  - Even when opt-in metrics or error reporting are enabled, `chipdoc` never transmits PDF text spans, register names, proprietary part numbers, or extracted Markdown outside the local workspace.

---

## PDF Parsing & FFI Safety Boundaries

1. **Isolated Native PDFium Binding**:
   - PDF stream decompression, font glyph mapping, and vector path rendering are delegated to the battle-tested `PDFium` C++ library via `pdfium-render` (`thread_safe` bindings).
   - Pin and verify `PDFium` binaries via `scripts/fetch_pdfium.ps1` and check dynamic library provenance during container build.
2. **Defensive Rust Extraction Pipeline**:
   - `chipdoc-core` treats all PDF metadata, bookmark trees, coordinate bounding boxes (`BBox`), and text streams as untrusted input.
   - Production extraction modules (`pdf_loader`, `cleaner`, `tables`, `registers`, `figures`, `stitcher`, `xref`, `query`, `emitter`) use typed `Result<T, ChipdocError>` error propagation and clamp degenerate floating-point coordinates (`NaN`, negative dimensions, zero-width cells) instead of panicking with `unwrap()`.
3. **Path Traversal Prevention**:
   - Document stems and bookmark section slugs are sanitized via `cleaner::slugify` to strip path separators (`/`, `\`, `..`) and control characters before writing files under `output/<doc_stem>/`.

---

## Dependency & Supply Chain Security

- Run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` on every change.
- Audit third-party Rust crates regularly using `cargo audit` / `cargo deny` against the RustSec Advisory Database.
- Keep `Cargo.lock` tracked in version control for reproducible binary builds across workstations and CI runners.

---

## Reporting a Vulnerability

If you discover a security vulnerability—such as a malformed PDF causing memory unsafety across the PDFium FFI boundary, a path traversal vector in bundle emission, or a command injection flaw in plugin hooks:

1. **Do NOT open a public GitHub issue** with exploit payloads.
2. Report the vulnerability privately via [GitHub Security Advisories](https://github.com/umbramonarch/chipdoc/security/advisories/new) or contact the repository maintainers directly as listed in `Cargo.toml`.
3. Include:
   - Affected `chipdoc` version and platform (`Windows x64`, `Linux x64`, `macOS arm64`).
   - Minimal reproduction steps or synthetic PDF test case.
   - Impact assessment (crash, resource exhaustion, path traversal, or data exposure).
4. You will receive an acknowledgment within **48 hours** and a remediation timeline within **7 business days**.
