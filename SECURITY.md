# Security Policy (`chipdoc` v2)

## Threat Model & Boundaries

- `chipdoc` processes untrusted vendor PDFs and CMSIS-SVD XML files locally offline.
- There are zero network listeners, zero HTTP/TLS clients, and zero telemetry SDKs inside the binary.
- PDFium shared libraries (`pdfium.dll`, `libpdfium.so`, `libpdfium.dylib`) are pinned to `bblanchon/pdfium-binaries` release `chromium/8230` and SHA-256 verified before extraction in `scripts/fetch_pdfium.ps1` and `scripts/fetch_pdfium.sh`.
- All deserialized contracts and manifests use `#[serde(deny_unknown_fields)]`.
- All device identifiers pass `sanitize_device_id` to block path traversal (`..`, `/`, `\`, `:`).
- All store writes use same-directory temp files, `sync_all`, and atomic rename (or rollback-safe atomic directory swap).
- Rust workspace lints enforce `unsafe_code = "forbid"`, `unwrap_used = "deny"`, `expect_used = "deny"`, and `panic = "deny"`.

## Reporting a Vulnerability

Do not open a public issue with exploit payloads. Report vulnerabilities privately via GitHub Security Advisories for `umbramonarch/chipdoc`.
