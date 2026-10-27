# Runbook: PDFium Runtime Library Troubleshooting

- **Applies To**: `chipdoc_core::pdf_loader::bind_pdfium`, `scripts/fetch_pdfium.ps1`
- **Associated Error**: `ChipdocError::PdfiumBind` (`Failed to bind to PDFium library...`)
- **Severity**: `SEV-1` (Blocks `convert`, `ensure`, `inspect`, and `figure --render`)

---

## 1. Symptoms

When `chipdoc` cannot locate or load the native `PDFium` shared library for the current operating system and CPU architecture, CLI commands that parse or render PDFs (`convert`, `ensure` on cache miss, `inspect`, `figure --render`) fail immediately with:

```text
Error: Failed to bind to PDFium library: ... Ensure pdfium.dll / libpdfium.so / libpdfium.dylib is in ./bin or set PDFIUM_DYNAMIC_LIB_PATH.
```

> **Note**: Query subcommands (`status`, `reg`, `table`, `section`, `page`, `xref`, `search`) operate directly on pre-generated Markdown/TSV bundles in `output/` and **do not require `PDFium`**.

---

## 2. Library Search Order in `chipdoc_core::pdf_loader::bind_pdfium`

`chipdoc` searches for the platform library (`pdfium.dll` on Windows, `libpdfium.so` on Linux, `libpdfium.dylib` on macOS) in the following priority order:

1. Explicit `--pdfium-dir <PATH>` CLI argument passed to `chipdoc`.
2. `PDFIUM_DYNAMIC_LIB_PATH` environment variable.
3. `PDFIUM_LIB_PATH` environment variable.
4. `<current_working_directory>/bin/` and `<current_working_directory>/`.
5. `<chipdoc_executable_dir>/`, `<chipdoc_executable_dir>/bin/`, and parent `../../bin/` directories.

---

## 3. Resolution Steps

### Step 3.1: Automatically Stage `PDFium` via Helper Script

Run the cross-platform PowerShell bootstrapper from the repository root:

```powershell
pwsh scripts/fetch_pdfium.ps1
```

Verify the binary exists and is non-empty:

```powershell
Get-Item ./bin/*pdfium*
```

### Step 3.2: Fix Architecture Mismatch (`x64` vs `arm64`)

If the file exists in `./bin/` but `bind_pdfium` still fails to load it, the library architecture likely does not match the compiled `chipdoc` target triple (e.g., an `x86_64` `libpdfium.so` on an `aarch64` Linux/macOS host):

1. Check the `rustc` host architecture:
   ```powershell
   rustc -vV
   ```
2. Remove the mismatched library in `./bin/` and download the matching `bblanchon/pdfium-binaries` archive (`pdfium-win-x64.tgz`, `pdfium-linux-x64.tgz`, `pdfium-linux-arm64.tgz`, or `pdfium-mac-arm64.tgz`).

### Step 3.3: Explicit Path Override in CI or Custom Working Directories

When invoking `chipdoc` from outside the repository root (such as inside a nested package directory or an agent task runner), export `PDFIUM_DYNAMIC_LIB_PATH` pointing to the absolute `bin/` directory:

```powershell
$env:PDFIUM_DYNAMIC_LIB_PATH = "./bin"
chipdoc inspect samples/mspm0c1105_datasheet.pdf
```

### Step 3.4: Offline / Air-Gapped CI Recovery

If GitHub Releases (`github.com/bblanchon/pdfium-binaries`) is unreachable or rate-limited in CI:

1. Cache `./bin` in GitHub Actions using `actions/cache@v4` keyed by OS and architecture.
2. Or copy `pdfium.dll` / `libpdfium.so` from a pre-installed Python `pypdfium2` wheel cache (`site-packages/pypdfium2_raw/`).
