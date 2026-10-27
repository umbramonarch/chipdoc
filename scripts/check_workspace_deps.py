#!/usr/bin/env python3
"""Workspace dependency inheritance and version drift checker for chipdoc.

Inspects the root `Cargo.toml` and every member `crates/*/Cargo.toml` to verify:
1. All `crates/*/Cargo.toml` directories are listed in `[workspace].members`.
2. Root `[workspace.dependencies]` defines explicit version constraints for all shared crates.
3. Member crates inherit package metadata (`version.workspace = true`, `edition.workspace = true`,
   `license.workspace = true`).
4. Every external dependency in member `[dependencies]`, `[dev-dependencies]`, and
   `[build-dependencies]` uses `.workspace = true` rather than local version strings,
   preventing version drift across workspace packages.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import sys
import tomllib


def load_toml(path: Path) -> dict:
    with path.open("rb") as f:
        return tomllib.load(f)


def check_workspace_dependencies(root: Path) -> tuple[list[str], int, int]:
    errors: list[str] = []
    root_cargo = root / "Cargo.toml"
    if not root_cargo.is_file():
        return [f"Missing root `{root_cargo}`"], 0, 0

    root_data = load_toml(root_cargo)
    workspace = root_data.get("workspace", {})
    members: list[str] = workspace.get("members", [])
    ws_deps: dict[str, object] = workspace.get("dependencies", {})

    if not members:
        errors.append("Root `Cargo.toml` `[workspace].members` is empty.")
    if not ws_deps:
        errors.append("Root `Cargo.toml` `[workspace.dependencies]` is empty.")

    for dep_name, dep_spec in sorted(ws_deps.items()):
        if isinstance(dep_spec, str):
            if not dep_spec.strip():
                errors.append(
                    f"Root `[workspace.dependencies].{dep_name}` has an empty version string."
                )
        elif isinstance(dep_spec, dict):
            if "version" not in dep_spec and "path" not in dep_spec and "git" not in dep_spec:
                errors.append(
                    f"Root `[workspace.dependencies].{dep_name}` must specify `version`, `path`, or `git`."
                )
        else:
            errors.append(
                f"Root `[workspace.dependencies].{dep_name}` has unsupported specification format."
            )

    discovered_members = sorted(
        p.parent.relative_to(root).as_posix()
        for p in (root / "crates").glob("*/Cargo.toml")
    )
    for disc in discovered_members:
        if disc not in members:
            errors.append(
                f"Member crate `{disc}` exists on disk but is not listed in root `[workspace].members`."
            )

    referenced_ws_deps: set[str] = set()
    checked_member_deps = 0

    for member_rel in members:
        member_toml = root / member_rel / "Cargo.toml"
        if not member_toml.is_file():
            errors.append(
                f"Workspace member `{member_rel}` listed in root `Cargo.toml` is missing `{member_rel}/Cargo.toml`."
            )
            continue

        member_data = load_toml(member_toml)
        pkg = member_data.get("package", {})
        for inherited_field in ("version", "edition", "license"):
            field_val = pkg.get(inherited_field)
            if not (isinstance(field_val, dict) and field_val.get("workspace") is True):
                errors.append(
                    f"`{member_rel}/Cargo.toml` `[package].{inherited_field}` must use `{inherited_field}.workspace = true`."
                )

        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            deps = member_data.get(section, {})
            if not isinstance(deps, dict):
                continue
            for dep_name, dep_spec in sorted(deps.items()):
                checked_member_deps += 1
                if isinstance(dep_spec, str):
                    errors.append(
                        f"Version drift risk in `{member_rel}/Cargo.toml` `[{section}].{dep_name} = \"{dep_spec}\"`: "
                        f"external dependencies must use `{dep_name}.workspace = true`."
                    )
                elif isinstance(dep_spec, dict):
                    is_workspace = dep_spec.get("workspace") is True
                    is_local_path = "path" in dep_spec
                    if is_workspace:
                        if dep_name not in ws_deps:
                            errors.append(
                                f"`{member_rel}/Cargo.toml` `[{section}].{dep_name}` sets `workspace = true`, "
                                f"but `{dep_name}` is not defined in root `[workspace.dependencies]`."
                            )
                        else:
                            referenced_ws_deps.add(dep_name)
                    elif is_local_path:
                        if "version" in dep_spec:
                            errors.append(
                                f"`{member_rel}/Cargo.toml` `[{section}].{dep_name}` specifies a hardcoded `version` "
                                f"on a workspace path dependency."
                            )
                    else:
                        errors.append(
                            f"Version drift risk in `{member_rel}/Cargo.toml` `[{section}].{dep_name}`: "
                            f"must use `{dep_name}.workspace = true` or a workspace-internal `path`."
                        )

    unused_ws_deps = sorted(set(ws_deps.keys()) - referenced_ws_deps)
    if unused_ws_deps:
        errors.append(
            "Root `[workspace.dependencies]` defines unused dependencies: "
            + ", ".join(f"`{d}`" for d in unused_ws_deps)
        )

    return errors, len(members), checked_member_deps


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Verify Cargo workspace dependency inheritance and check for version drift."
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root directory",
    )
    args = parser.parse_args()
    root = args.root.resolve()

    errors, member_count, dep_count = check_workspace_dependencies(root)
    if errors:
        sys.stderr.write("[workspace-deps] FAILED with dependency consistency errors:\n")
        for err in errors:
            sys.stderr.write(f"  - {err}\n")
        return 1

    print(
        f"[workspace-deps] OK: {member_count} workspace member crates and "
        f"{dep_count} member dependency declarations verified with zero version drift."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
