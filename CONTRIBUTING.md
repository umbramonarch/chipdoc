# Contributing to `chipdoc`

Thank you for contributing to `chipdoc`! This guide covers local development setup, pre-commit hooks, coding and testing conventions, and the pull request workflow.

---

## 1. Development Environment Setup

### Option A: Devcontainer / GitHub Codespaces

Open the repository in VS Code Dev Containers or GitHub Codespaces using [`.devcontainer/devcontainer.json`](.devcontainer/devcontainer.json). The container automatically installs the Rust toolchain (`rustfmt`, `clippy`, `llvm-tools-preview`), `cargo-nextest`, `cargo-llvm-cov`, Python 3, Node.js (`jscpd`), and stages the Linux `libpdfium.so` binary into `./bin`.

### Option B: Local Toolchain

1. Install **Rust 1.85+** (`rustup component add rustfmt clippy llvm-tools-preview`) and **Python 3.11+**.
2. Copy the environment configuration template:
   ```powershell
   cp .env.example .env
   ```
3. Download the platform PDFium dynamic library into `bin/`:
   ```powershell
   pwsh scripts/fetch_pdfium.ps1
   ```

---

## 2. Pre-Commit Hooks

Enable automated pre-commit verification using any of the three supported configurations in the repository:

- **Git native hooks path**:
  ```powershell
  git config core.hooksPath .githooks
  ```
- **`pre-commit`** ([`.pre-commit-config.yaml`](.pre-commit-config.yaml)):
  ```powershell
  pre-commit install
  ```
- **`lefthook`** ([`lefthook.yml`](lefthook.yml)):
  ```powershell
  lefthook install
  ```

Every commit is checked against:
1. `python scripts/check_repo_hygiene.py` (file size `< 1 MiB`, source SLOC `<= 1500`, linked technical debt markers, duplicate code blocks, and integration test file naming).
2. `python scripts/check_workspace_deps.py` (workspace dependency inheritance and zero version drift).
3. `python scripts/validate_agents_md.py` (`AGENTS.md` and `README.md` path, module, CLI subcommand, and link consistency).
4. `cargo fmt --all -- --check`
5. `cargo clippy --workspace --all-targets -- -D warnings`

---

## 3. Coding Style, Complexity & Technical Debt Rules

- **Vendor-Neutral Heuristics**: Never hardcode chip part numbers or vendor strings. Rely on structural patterns (vector geometry, bookmark hierarchy, `31..0` bit grids, `0x...` / `...h` hex offsets, `Figure X-Y` / `Table X-Y` captions).
- **Complexity Thresholds ([`clippy.toml`](clippy.toml))**:
  - `cognitive-complexity-threshold = 35`
  - `too-many-lines-threshold = 200`
  - `too-many-arguments-threshold = 8`
- **No Unhandled Panics or Untracked Debt**:
  - `unsafe_code`, `todo!()`, `unimplemented!()`, and `dbg!()` are denied via workspace lints in [`Cargo.toml`](Cargo.toml).
  - Any technical debt comment in `.rs` or `.py` files must reference a tracked issue number in the format `TODO(#123): explanation` (enforced by `scripts/check_repo_hygiene.py`).

---

## 4. Testing, Benchmarks & Coverage

- **Unit Tests**: Place unit tests inline under `#[cfg(test)] mod tests` with `test_<behavior>` naming.
- **Integration Tests**: Place crate integration tests under `crates/*/tests/*_test.rs` (e.g. `crates/chipdoc-core/tests/pipeline_integration_test.rs` and `crates/chipdoc-cli/tests/cli_integration_test.rs`).
- **Benchmarks**: Run the 50-page synthetic datasheet pipeline benchmark via:
  ```powershell
  cargo bench -p chipdoc-core -- --quick
  ```
- **Coverage Gate**: CI enforces `>= 70%` line coverage via `cargo llvm-cov --workspace --fail-under-lines 70` (and [`tarpaulin.toml`](tarpaulin.toml)).

---

## 5. Pull Request Workflow

1. Create a topic branch from `main` (`feat/<topic>`, `fix/<topic>`, `docs/<topic>`, `chore/<topic>`).
2. Update [`CHANGELOG.md`](CHANGELOG.md) under `[Unreleased]` for any user-visible changes.
3. Run all verification commands locally before opening a PR:
   ```powershell
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   python scripts/check_repo_hygiene.py
   python scripts/check_workspace_deps.py
   python scripts/validate_agents_md.py --strict-modules
   ```
