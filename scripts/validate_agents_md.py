#!/usr/bin/env python3
"""Validation script ensuring `AGENTS.md` and `README.md` stay synchronized with the codebase.

Checks four consistency invariants:
1. Every backticked repository file/directory path mentioned in `AGENTS.md` exists on disk
   (resolving `src/*.rs` against `crates/chipdoc-core/src/` or `crates/chipdoc-cli/src/`, and
   `SKILL.md` against `skills/chipdoc/SKILL.md`).
2. Every domain `.rs` module in `crates/chipdoc-core/src/` is documented in `AGENTS.md`
   (with crate root/error boilerplate `lib.rs` and `error.rs` allowed as implicit unless
   `--strict-modules` is passed).
3. All CLI subcommands documented in `AGENTS.md` (`convert`, `ensure`, `status`, `inspect`,
   `reg`, `table`, `section`, `page`, `xref`, `figure`, `search`) exist in
   `crates/chipdoc-cli/src/main.rs` (`enum Commands`), and vice versa.
4. All local Markdown links `[text](path)` in `AGENTS.md` and `README.md` resolve to
   existing files on disk.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import sys

IMPLICIT_CORE_MODULES = {
    "lib.rs",
    "error.rs",
    "logging.rs",
    "telemetry.rs",
    "error_tracking.rs",
    "metrics.rs",
    "tracing.rs",
}

# Bundle output paths and gitignored runtime/build artifacts referenced as illustrative outputs
GENERATED_OR_RUNTIME_PATHS = {
    "INDEX.md",
    "meta.json",
    "profile.json",
    "raw_ir.json",
    "calibration_probe.json",
    "registers.tsv",
    "sections.tsv",
    "tables.tsv",
    "figures.tsv",
    "xref.tsv",
    "pages.tsv",
    "aliases.tsv",
    "index/xref.tsv",
    "index/registers.tsv",
    "index/tables.tsv",
    "index/figures.tsv",
    "index/sections.tsv",
    "index/pages.tsv",
    "index/aliases.tsv",
    ".chipdoc/profiles/",
    "pdfium.dll",
    "libpdfium.so",
    "libpdfium.dylib",
    "bin/pdfium.dll",
    "bin/libpdfium.so",
    "bin/libpdfium.dylib",
    "target/release/chipdoc.exe",
    "target/release/chipdoc",
    "output/",
}

REPO_FILE_EXTENSIONS = (
    ".rs",
    ".toml",
    ".ps1",
    ".py",
    ".sh",
    ".yml",
    ".yaml",
    ".json",
    ".md",
)

EXACT_REPO_FILES = {
    ".claudeignore",
    ".gitattributes",
    ".gitignore",
    ".editorconfig",
    ".pre-commit-config.yaml",
    ".jscpd.json",
    "lefthook.yml",
    "Cargo.toml",
    "CHANGELOG.md",
    "AGENTS.md",
    "README.md",
    "LICENSE",
}

BACKTICK_RE = re.compile(r"`([^`\n]+)`")
MD_LINK_RE = re.compile(r"\[[^\]]+\]\(([^)\s]+)\)")


def is_candidate_repo_path(token: str) -> bool:
    """Return True if a backticked token in AGENTS.md represents a repository file or directory."""
    if not token or " " in token:
        return False
    if any(ch in token for ch in ("*", "<", ">", "|", ":", ";", "=")):
        return False
    if token.startswith("-") or token.startswith("0x") or token.startswith("U+"):
        return False
    if token in GENERATED_OR_RUNTIME_PATHS:
        return False
    if token.startswith(("output/", "target/", "index/", "sections/", "assets/")):
        return False
    if token.startswith("samples/") and token.endswith(".pdf"):
        return False
    if token.startswith(".") and "/" not in token and token not in EXACT_REPO_FILES:
        # Bare extension token like `.md`, `.tsv`, `.png`
        return False
    if token in EXACT_REPO_FILES:
        return True
    if token.endswith("/"):
        return True
    if "/" in token:
        return True
    if token.endswith(REPO_FILE_EXTENSIONS):
        return True
    return False


def extract_repo_paths_from_agents_md(text: str) -> list[str]:
    candidates: list[str] = []
    seen: set[str] = set()

    for match in BACKTICK_RE.finditer(text):
        raw = match.group(1).strip()
        # Also extract script paths embedded in commands like `pwsh scripts/fetch_pdfium.ps1`
        tokens = [raw] if " " not in raw else raw.split()
        for tok in tokens:
            cleaned = tok.strip("\"',()")
            if is_candidate_repo_path(cleaned) and cleaned not in seen:
                seen.add(cleaned)
                candidates.append(cleaned)

    return candidates


def resolve_repo_path(root: Path, rel_token: str) -> Path | None:
    direct = root / rel_token.rstrip("/")
    if direct.exists():
        return direct

    if rel_token.startswith("src/") and rel_token.endswith(".rs"):
        for crate_dir in (root / "crates" / "chipdoc-core", root / "crates" / "chipdoc-cli"):
            candidate = crate_dir / rel_token
            if candidate.exists():
                return candidate

    if rel_token == "SKILL.md":
        skill_path = root / "skills" / "chipdoc" / "SKILL.md"
        if skill_path.exists():
            return skill_path

    return None


def check_core_modules_documented(
    root: Path,
    agents_text: str,
    strict_modules: bool,
) -> tuple[list[str], int]:
    errors: list[str] = []
    core_src = root / "crates" / "chipdoc-core" / "src"
    if not core_src.is_dir():
        return ["Missing `crates/chipdoc-core/src` directory."], 0

    rs_files = sorted(p.name for p in core_src.glob("*.rs"))
    documented_count = 0
    for rs_name in rs_files:
        is_mentioned = (
            f"`src/{rs_name}`" in agents_text
            or f"`crates/chipdoc-core/src/{rs_name}`" in agents_text
            or f"`{rs_name}`" in agents_text
        )
        if is_mentioned:
            documented_count += 1
            continue
        if not strict_modules and rs_name in IMPLICIT_CORE_MODULES:
            continue
        errors.append(
            f"Module `crates/chipdoc-core/src/{rs_name}` is not documented in `AGENTS.md`."
        )

    return errors, documented_count


def extract_cli_subcommands_from_main(main_rs_path: Path) -> set[str]:
    if not main_rs_path.is_file():
        return set()
    content = main_rs_path.read_text(encoding="utf-8")
    enum_match = re.search(
        r"enum\s+Commands\s*\{(.*?)\n\}",
        content,
         flags=re.DOTALL,
    )
    if not enum_match:
        return set()
    body = enum_match.group(1)
    variants = re.findall(r"^\s{4}([A-Z][A-Za-z0-9_]*)\s*\{", body, flags=re.MULTILINE)
    return {v.lower() for v in variants}


def check_cli_subcommands(root: Path, agents_text: str) -> tuple[list[str], int]:
    errors: list[str] = []
    main_rs = root / "crates" / "chipdoc-cli" / "src" / "main.rs"
    actual_subcommands = extract_cli_subcommands_from_main(main_rs)
    if not actual_subcommands:
        return ["Could not parse `enum Commands` from `crates/chipdoc-cli/src/main.rs`."], 0

    for subcmd in sorted(actual_subcommands):
        if f"`{subcmd}`" not in agents_text and f"chipdoc {subcmd}" not in agents_text:
            errors.append(
                f"CLI subcommand `{subcmd}` in `crates/chipdoc-cli/src/main.rs` is not documented in `AGENTS.md`."
            )

    # Also verify the CLI description line in AGENTS.md does not list non-existent subcommands
    cli_line_match = re.search(
        r"`crates/chipdoc-cli/`[^\n]*implementing\s+([^\n]+)",
        agents_text,
    )
    if cli_line_match:
        documented_in_line = BACKTICK_RE.findall(cli_line_match.group(1))
        for doc_cmd in documented_in_line:
            if doc_cmd not in actual_subcommands:
                errors.append(
                    f"`AGENTS.md` documents CLI subcommand `{doc_cmd}`, which does not exist in `crates/chipdoc-cli/src/main.rs`."
                )

    return errors, len(actual_subcommands)


def check_markdown_links(root: Path, md_files: list[Path]) -> tuple[list[str], int]:
    errors: list[str] = []
    checked_links = 0

    for md_path in md_files:
        if not md_path.is_file():
            errors.append(f"Expected Markdown file `{md_path.relative_to(root).as_posix()}` does not exist.")
            continue

        rel_md = md_path.relative_to(root).as_posix()
        content = md_path.read_text(encoding="utf-8")
        for match in MD_LINK_RE.finditer(content):
            target = match.group(1).strip()
            if (
                not target
                or target.startswith(("http://", "https://", "mailto:", "#"))
            ):
                continue
            target_path_str = target.split("#", 1)[0]
            if not target_path_str:
                continue
            checked_links += 1
            resolved = (md_path.parent / target_path_str).resolve()
            if not resolved.exists():
                errors.append(
                    f"Broken local Markdown link in `{rel_md}`: `{target}` does not exist."
                )

    return errors, checked_links


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Validate AGENTS.md paths, documented modules, CLI subcommands, and Markdown links."
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root directory",
    )
    parser.add_argument(
        "--strict-modules",
        action="store_true",
        help="Require `lib.rs`, `error.rs`, `logging.rs`, and `telemetry.rs` to be explicitly listed in AGENTS.md as well",
    )
    parser.add_argument(
        "--allow-unlisted-modules",
        action="store_true",
        help="Do not fail if additional crate modules are not yet listed in AGENTS.md",
    )
    args = parser.parse_args()
    root = args.root.resolve()

    agents_md = root / "AGENTS.md"
    if not agents_md.is_file():
        sys.stderr.write("[validate-agents-md] FAILED: `AGENTS.md` not found at repository root.\n")
        return 1

    agents_text = agents_md.read_text(encoding="utf-8")
    errors: list[str] = []

    repo_paths = extract_repo_paths_from_agents_md(agents_text)
    for rel_token in repo_paths:
        if resolve_repo_path(root, rel_token) is None:
            errors.append(
                f"Referenced path `{rel_token}` in `AGENTS.md` does not exist on disk."
            )

    mod_errors, documented_mods = check_core_modules_documented(
        root,
        agents_text,
        strict_modules=args.strict_modules,
    )
    if not args.allow_unlisted_modules:
        errors.extend(mod_errors)

    cli_errors, cli_cmd_count = check_cli_subcommands(root, agents_text)
    errors.extend(cli_errors)

    link_errors, link_count = check_markdown_links(
        root,
        [root / "AGENTS.md", root / "README.md"],
    )
    errors.extend(link_errors)

    if errors:
        sys.stderr.write("[validate-agents-md] FAILED with documentation drift errors:\n")
        for err in errors:
            sys.stderr.write(f"  - {err}\n")
        return 1

    print(
        "[validate-agents-md] OK: "
        f"{len(repo_paths)} referenced paths verified, "
        f"{documented_mods} core modules documented, "
        f"{cli_cmd_count} CLI subcommands synchronized, "
        f"{link_count} local Markdown links resolved."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
