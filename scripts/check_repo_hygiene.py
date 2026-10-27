#!/usr/bin/env python3
"""Repository hygiene and code quality enforcement script for chipdoc.

Enforces four repository health invariants:
1. Large file & source line-count detection:
   - Tracked source/config files must not exceed `--max-file-bytes` (default: 1 MiB),
     excluding `output/`, `samples/`, `bin/`, `target/`, and `Cargo.lock`.
   - Rust (`.rs`) and Python (`.py`) source files must not exceed `--max-lines`
     (default: 1500 non-test source lines of code).
2. Technical debt marker tracking:
   - Scans `crates/`, `scripts/`, and `hooks/` for debt markers in comments.
   - Requires every marker to link an issue (`MARKER(#123): description`).
   - Reports total tracked technical debt markers and fails on untracked markers.
3. Duplicate code block detection:
   - Verifies `.jscpd.json` configuration is present and valid.
   - Scans `.rs` production code in `crates/` (excluding tests) for duplicate blocks
     of `>= 18` consecutive non-trivial lines.
4. Integration test naming conventions:
   - Ensures any `crates/*/tests/*.rs` integration test files end with `_test.rs` or `_tests.rs`.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import sys

EXCLUDED_DIRS = {
    ".git",
    ".factory",
    ".claude",
    "target",
    "output",
    "samples",
    "bin",
    "node_modules",
    "__pycache__",
}

EXCLUDED_SIZE_FILES = {
    "Cargo.lock",
}

TRIVIAL_RUST_LINES = {
    "{",
    "}",
    "};",
    ")",
    "),",
    ");",
    "Ok(())",
    "None",
    "None,",
    "continue;",
    "break;",
    "else {",
    "} else {",
}

# Build marker names dynamically so this file never contains raw untracked marker literals
DEBT_KEYWORDS = ("TO" + "DO", "FIX" + "ME", "HA" + "CK", "X" + "XX")
DEBT_MARKER_RE = re.compile(r"\b(" + "|".join(DEBT_KEYWORDS) + r")\b")
TRACKED_DEBT_RE = re.compile(
    r"\b(?:" + "|".join(DEBT_KEYWORDS) + r")\(\s*#\d+\s*\)\s*:?\s*\S+"
)


@dataclass(frozen=True)
class DebtMarkerHit:
    file_path: str
    line_number: int
    marker: str
    comment_text: str
    is_tracked: bool


@dataclass(frozen=True)
class DuplicateBlockHit:
    first_file: str
    first_line: int
    second_file: str
    second_line: int
    line_count: int
    sample_header: str


def iter_repo_files(root: Path) -> list[Path]:
    files: list[Path] = []

    def walk(directory: Path) -> None:
        for entry in sorted(directory.iterdir()):
            if entry.name in EXCLUDED_DIRS:
                continue
            if entry.is_dir():
                walk(entry)
            elif entry.is_file():
                files.append(entry)

    walk(root)
    return files


def count_effective_source_lines(path: Path, lines: list[str]) -> int:
    """Count non-blank, non-comment production source lines (excluding inline #[cfg(test)])."""
    is_rust = path.suffix == ".rs"
    count = 0
    for raw_line in lines:
        stripped = raw_line.strip()
        if is_rust and stripped.startswith("#[cfg(test)]"):
            break
        if not stripped:
            continue
        if is_rust and stripped.startswith("//"):
            continue
        if path.suffix == ".py" and stripped.startswith("#"):
            continue
        count += 1
    return count


def extract_comment_segment(line: str, suffix: str) -> str | None:
    """Return the trailing comment portion of a source line outside string literals."""
    in_single = False
    in_double = False
    escape = False
    i = 0
    n = len(line)

    while i < n:
        ch = line[i]
        if escape:
            escape = False
            i += 1
            continue
        if ch == "\\" and (in_single or in_double):
            escape = True
            i += 1
            continue
        if ch == '"' and not in_single:
            in_double = not in_double
            i += 1
            continue
        if ch == "'" and not in_double and suffix == ".py":
            in_single = not in_single
            i += 1
            continue

        if not in_single and not in_double:
            if suffix == ".rs" and line[i : i + 2] == "//":
                return line[i + 2 :].strip()
            if suffix == ".py" and ch == "#":
                return line[i + 1 :].strip()
        i += 1

    return None


def check_file_sizes_and_lines(
    root: Path,
    max_file_bytes: int,
    max_lines: int,
) -> tuple[list[str], int, int, int]:
    errors: list[str] = []
    checked_files = 0
    largest_bytes = 0
    largest_sloc = 0

    for file_path in iter_repo_files(root):
        rel = file_path.relative_to(root).as_posix()
        if file_path.name in EXCLUDED_SIZE_FILES:
            continue

        checked_files += 1
        size_bytes = file_path.stat().st_size
        largest_bytes = max(largest_bytes, size_bytes)
        if size_bytes > max_file_bytes:
            errors.append(
                f"Large file detected: `{rel}` is {size_bytes:,} bytes "
                f"(limit: {max_file_bytes:,} bytes). Use Git LFS or move to `samples/`."
            )

        if file_path.suffix in {".rs", ".py"}:
            try:
                content = file_path.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            lines = content.splitlines()
            sloc = count_effective_source_lines(file_path, lines)
            largest_sloc = max(largest_sloc, sloc)
            if sloc > max_lines:
                errors.append(
                    f"Source file exceeds max line count: `{rel}` has {sloc} non-test source lines "
                    f"(limit: {max_lines} lines; total lines: {len(lines)})."
                )

    return errors, checked_files, largest_bytes, largest_sloc


def scan_tech_debt_markers(root: Path) -> tuple[list[DebtMarkerHit], list[DebtMarkerHit]]:
    tracked: list[DebtMarkerHit] = []
    untracked: list[DebtMarkerHit] = []

    scan_dirs = [root / "crates", root / "scripts", root / "hooks"]
    for base in scan_dirs:
        if not base.is_dir():
            continue
        for file_path in sorted(base.rglob("*")):
            if not file_path.is_file() or file_path.suffix not in {".rs", ".py"}:
                continue
            rel = file_path.relative_to(root).as_posix()
            try:
                lines = file_path.read_text(encoding="utf-8").splitlines()
            except UnicodeDecodeError:
                continue

            for idx, line in enumerate(lines, start=1):
                comment = extract_comment_segment(line, file_path.suffix)
                if not comment:
                    continue
                match = DEBT_MARKER_RE.search(comment)
                if not match:
                    continue
                marker = match.group(1)
                is_tracked = bool(TRACKED_DEBT_RE.search(comment))
                hit = DebtMarkerHit(
                    file_path=rel,
                    line_number=idx,
                    marker=marker,
                    comment_text=comment,
                    is_tracked=is_tracked,
                )
                if is_tracked:
                    tracked.append(hit)
                else:
                    untracked.append(hit)

    return tracked, untracked


def normalize_rust_production_lines(file_path: Path) -> list[tuple[int, str]]:
    """Extract normalized non-trivial lines from a Rust source file (excluding #[cfg(test)])."""
    try:
        lines = file_path.read_text(encoding="utf-8").splitlines()
    except UnicodeDecodeError:
        return []

    normalized: list[tuple[int, str]] = []
    for idx, raw_line in enumerate(lines, start=1):
        stripped = raw_line.strip()
        if stripped.startswith("#[cfg(test)]"):
            break
        if not stripped or len(stripped) <= 3:
            continue
        if stripped.startswith("//") or stripped.startswith("#["):
            continue
        if stripped in TRIVIAL_RUST_LINES:
            continue
        normalized.append((idx, re.sub(r"\s+", " ", stripped)))
    return normalized


def scan_duplicate_rust_blocks(
    root: Path,
    min_dup_lines: int,
) -> list[DuplicateBlockHit]:
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return []

    seen_windows: dict[tuple[str, ...], tuple[str, int]] = {}
    reported_pairs: set[tuple[str, str, str]] = set()
    duplicates: list[DuplicateBlockHit] = []

    for rs_path in sorted(crates_dir.rglob("*.rs")):
        rel = rs_path.relative_to(root).as_posix()
        if "/tests/" in f"/{rel}/" or "/benches/" in f"/{rel}/":
            continue

        norm_lines = normalize_rust_production_lines(rs_path)
        if len(norm_lines) < min_dup_lines:
            continue

        for i in range(len(norm_lines) - min_dup_lines + 1):
            window = tuple(item[1] for item in norm_lines[i : i + min_dup_lines])
            start_line = norm_lines[i][0]
            if window in seen_windows:
                orig_file, orig_line = seen_windows[window]
                if orig_file == rel and abs(start_line - orig_line) < min_dup_lines:
                    continue
                pair_key = (orig_file, rel, window[0])
                if pair_key not in reported_pairs:
                    reported_pairs.add(pair_key)
                    duplicates.append(
                        DuplicateBlockHit(
                            first_file=orig_file,
                            first_line=orig_line,
                            second_file=rel,
                            second_line=start_line,
                            line_count=min_dup_lines,
                            sample_header=window[0],
                        )
                    )
            else:
                seen_windows[window] = (rel, start_line)

    return duplicates


def validate_jscpd_config(root: Path) -> list[str]:
    jscpd_path = root / ".jscpd.json"
    if not jscpd_path.is_file():
        return ["Missing `.jscpd.json` duplicate code detection configuration at repository root."]
    try:
        cfg = json.loads(jscpd_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"Failed to parse `.jscpd.json`: {exc}"]

    errors: list[str] = []
    for key in ("threshold", "minLines", "minTokens", "path", "ignore", "reporters"):
        if key not in cfg:
            errors.append(f"`.jscpd.json` is missing required key `{key}`.")
    return errors


def check_test_file_naming(root: Path) -> tuple[list[str], int]:
    errors: list[str] = []
    checked = 0
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return errors, checked

    for test_rs in sorted(crates_dir.glob("*/tests/*.rs")):
        checked += 1
        rel = test_rs.relative_to(root).as_posix()
        if test_rs.name == "mod.rs":
            continue
        if not (test_rs.name.endswith("_test.rs") or test_rs.name.endswith("_tests.rs")):
            errors.append(
                f"Integration test file `{rel}` must end with `_test.rs` or `_tests.rs`."
            )
    return errors, checked


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Check repository hygiene (file sizes, line limits, tech debt, duplicates, test naming)."
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root directory",
    )
    parser.add_argument(
        "--max-file-bytes",
        type=int,
        default=1_048_576,
        help="Maximum allowed file size in bytes for tracked non-binary source files (default: 1 MiB)",
    )
    parser.add_argument(
        "--max-lines",
        type=int,
        default=1500,
        help="Maximum allowed non-test source lines of code per .rs/.py file (default: 1500)",
    )
    parser.add_argument(
        "--min-dup-lines",
        type=int,
        default=18,
        help="Minimum consecutive non-trivial lines to flag as a duplicate block (default: 18)",
    )
    args = parser.parse_args()
    root = args.root.resolve()

    all_errors: list[str] = []

    size_line_errors, checked_files, largest_bytes, largest_sloc = check_file_sizes_and_lines(
        root,
        max_file_bytes=args.max_file_bytes,
        max_lines=args.max_lines,
    )
    all_errors.extend(size_line_errors)

    tracked_debt, untracked_debt = scan_tech_debt_markers(root)
    for hit in untracked_debt:
        all_errors.append(
            f"Untracked technical debt marker in `{hit.file_path}:{hit.line_number}`: "
            f"`{hit.comment_text}` (use `{hit.marker}(#123): ...` format)."
        )

    all_errors.extend(validate_jscpd_config(root))

    duplicates = scan_duplicate_rust_blocks(root, min_dup_lines=args.min_dup_lines)
    for dup in duplicates:
        all_errors.append(
            f"Duplicate code block (>={dup.line_count} non-trivial lines) between "
            f"`{dup.first_file}:{dup.first_line}` and `{dup.second_file}:{dup.second_line}` "
            f"(starts with `{dup.sample_header}`)."
        )

    test_naming_errors, checked_tests = check_test_file_naming(root)
    all_errors.extend(test_naming_errors)

    if all_errors:
        sys.stderr.write("[hygiene] FAILED with repository hygiene violations:\n")
        for err in all_errors:
            sys.stderr.write(f"  - {err}\n")
        return 1

    print(
        "[hygiene] OK: "
        f"{checked_files} files checked (max size: {largest_bytes:,} B / {args.max_file_bytes:,} B, "
        f"max source SLOC: {largest_sloc} / {args.max_lines}), "
        f"tracked tech debt: {len(tracked_debt)}, untracked tech debt: 0, "
        f"duplicate blocks (>={args.min_dup_lines} lines): 0, "
        f"integration test files verified: {checked_tests}."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
