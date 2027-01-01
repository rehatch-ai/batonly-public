#!/usr/bin/env python3
"""Which workspace crates a pull request's Windows `cargo test` must cover.

Run by the `changes` job (Linux) of .github/workflows/ci.yml, for pull
requests into a phase branch only, from a checkout of the PR's BASE commit
(this script and the Cargo.toml files are the base's, never the PR's); the Windows leg of `clippy + test` gets
the answer as a job output. Pushes to the phase branch, dispatched and
scheduled runs keep the full `cargo test --workspace`, so the tip run covers
everything this narrows away.

Input: the PR's changed paths (renames give both the old and the new path),
as a JSON array of strings in the environment variable BATONLY_CHANGED_FILES
(or --files-json FILE), and the workspace graph, read from the Cargo.toml
files under --root (default: the current folder) with tomllib (Python 3.11+;
no Rust toolchain needed). --metadata FILE reads the graph from
`cargo metadata --format-version 1 --no-deps` output instead (the tests use it
to check the Cargo.toml reading against cargo).

Rule: a changed file inside a workspace member's folder selects that member;
the selection then grows by every member that depends on a selected one
(normal, build or dev dependency, any target, transitively). A changed file
that can affect the build or tests outside one crate (FULL_EXACT,
FULL_PREFIXES below, any crate's Cargo.toml, a path under crates/ that
belongs to no member, or a path that matches any of these or a member only
when case is ignored) means the whole workspace. Since every manifest change
means the whole workspace, the base's dependency graph is the PR's whenever
the selection is narrowed. Other files (docs, the desktop's web UI, other
workflows) select nothing.

Output, one line on stdout: either `-p <crate> -p <crate> ...`, or an empty
line meaning "test the whole workspace". The empty line is also the answer
when the selection is empty (never skip tests silently) or covers every
member. The reason goes to stderr; paths in it are JSON-quoted, so a file
name cannot start a line of its own there. Exit 1 on malformed input, a
manifest this script cannot read, or a Python without tomllib; the workflow
then runs the whole workspace too.

Python 3.9+ (3.11+ for the Cargo.toml reading), standard library only; run
with `python3 -I`.
"""

from __future__ import annotations

import argparse
import json
import os
import posixpath
import re
import sys

# Files whose change can reach every crate's build or tests: the root
# manifests and lock file, toolchain, cargo/clippy/git config, this workflow
# and its scripts, and the files outside crates/ that the crates compile in
# (include_str!) or that their tests and build scripts read.
FULL_EXACT = frozenset(
    {
        "Cargo.toml",
        "Cargo.lock",
        "clippy.toml",
        ".gitattributes",
        ".github/workflows/ci.yml",
        # include_str! in apps/desktop/src-tauri (lib.rs, own_rotation.rs).
        "docs/security/threat-model.md",
        "docs/dev/ui-contract.md",
        # include_str! in batonly-connector (daemon/doc_tables.rs).
        "docs/dev/connector.md",
        # the desktop crate's windows/tests.rs reads it (std::fs).
        "docs/dev/guard.md",
    }
)
FULL_PREFIXES = (
    "rust-toolchain",
    ".cargo/",
    "scripts/ci/",
    "apps/desktop/src-tauri/",
    # lookalike.json, namekey.fixtures.json: include_str! in the desktop crate.
    "apps/desktop/src/lib/",
    "docs/protocol/",
    # batonly-update's build.rs and the desktop's tests read scripts/release.
    "scripts/release/",
    # batonly-connector's lockdown test reads scripts/contract/versions.env.
    "scripts/contract/",
)

# Tests that read other crates' files without depending on them. Each entry:
# (path predicate, crate whose tests read it).
#   batonly-connector/tests/starter_scan.rs scans batonly-cli/src (and core,
#   client, connector, which the dependency edges already cover).
#   (batonly-connector/tests/release_gate.rs reads every crates/*/Cargo.toml;
#   a manifest change tests the whole workspace anyway, see select().)
#   batonly-desktop's open_arg.rs test reads batonly-sharing-icon's
#   launch.rs (the running sign's name, #1316) without depending on it.
# test_changed_crates.py's ReadsOutsideTheCrate scans the sources for
# include_str!/include_bytes! and CARGO_MANIFEST_DIR joins and fails on a
# path these rules miss; loops over folders (like starter_scan) it can't see.
SCANNED_BY = (
    (lambda p: p.startswith("crates/batonly-cli/src/"), "batonly-connector"),
    (lambda p: p == "crates/batonly-sharing-icon/src/launch.rs", "batonly-desktop"),
    # C47: the desktop's card box test reads the decision box's page (text only).
    (lambda p: p == "apps/desktop/src/components/DecideBox.svelte", "batonly-desktop"),
    # C47 part C: its windows test reads the sharing window's page.
    (lambda p: p == "apps/desktop/src/components/SharingWindow.svelte", "batonly-desktop"),
    # C16 part 2: the sharing window's guard test reads the AI key box too.
    (lambda p: p == "apps/desktop/src/components/AiKeyBox.svelte", "batonly-desktop"),
    # C44: its windows test scans "What should your agent offer?" for `{@html`.
    (lambda p: p == "apps/desktop/src/components/OfferNameBox.svelte", "batonly-desktop"),
    (lambda p: p == "apps/desktop/src/components/OfferScreen.svelte", "batonly-desktop"),
    # C44 part 2: and "Copy invite link" on it.
    (lambda p: p == "apps/desktop/src/components/OfferCopy.svelte", "batonly-desktop"),
    # C63: its windows test scans the web search screens for `{@html`.
    (lambda p: p == "apps/desktop/src/components/WebSearchAdd.svelte", "batonly-desktop"),
    (lambda p: p == "apps/desktop/src/components/WebSearchChange.svelte", "batonly-desktop"),
    # C44 part 3b: its windows test scans "Share your agent" and the boxes it shows for `{@html`.
    (lambda p: p == "apps/desktop/src/components/FailureBox.svelte", "batonly-desktop"),
    (lambda p: p == "apps/desktop/src/components/ShareStart.svelte", "batonly-desktop"),
)

# Cargo's own rule allows a leading '-'; this list never needs one, and a
# name that starts with '-' would read as an option on a command line.
CRATE_NAME = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_-]*\Z")
DEP_TABLES = ("dependencies", "dev-dependencies", "build-dependencies", "dev_dependencies", "build_dependencies")

# {member dir (relative, POSIX): name}, {name: names of members that depend on it directly}
Graph = "tuple[dict[str, str], dict[str, set[str]]]"


class InputError(Exception):
    pass


def _q(s: object) -> str:
    """A value quoted for a message: no raw newlines from file names."""
    return json.dumps(s)


def _check_name(name: object) -> str:
    if not isinstance(name, str) or not CRATE_NAME.match(name):
        raise InputError(f"unexpected crate name {_q(name)}")
    return name


def _graph(dirs: dict[str, str], edges: list[tuple[str, str | None]]) -> Graph:
    """edges: (dependent name, dependency member dir or None)."""
    if not dirs:
        raise InputError("no workspace members")
    if len(set(dirs.values())) != len(dirs):
        raise InputError("two workspace members share a name")
    dependents: dict[str, set[str]] = {n: set() for n in dirs.values()}
    for who, dep_dir in edges:
        target = dirs.get(dep_dir) if dep_dir is not None else None
        if target and target != who:
            dependents[target].add(who)
    return dirs, dependents


# --- the graph from the Cargo.toml files (what CI uses) ---------------------


def _load_toml(path: str) -> dict:
    try:
        import tomllib
    except ImportError:
        raise InputError(
            f"Python {sys.version_info[0]}.{sys.version_info[1]} has no tomllib (needs 3.11+)"
        ) from None
    try:
        with open(path, "rb") as f:
            return tomllib.load(f)
    except tomllib.TOMLDecodeError as e:
        raise InputError(f"{_q(path)}: {e}") from None


def _dep_tables(manifest: dict) -> list[dict]:
    tables = [manifest.get(k) for k in DEP_TABLES]
    targets = manifest.get("target") or {}
    if not isinstance(targets, dict):
        raise InputError("[target] is not a table")
    for t in targets.values():
        if isinstance(t, dict):
            tables += [t.get(k) for k in DEP_TABLES]
    out = []
    for t in tables:
        if t is None:
            continue
        if not isinstance(t, dict):
            raise InputError("a dependency section is not a table")
        out.append(t)
    return out


def _rel_dir(base: str, path: object) -> str:
    if not isinstance(path, str):
        raise InputError(f"dependency path {_q(path)} is not a string")
    return posixpath.normpath(posixpath.join(base, path.replace("\\", "/")))


def load_workspace_toml(root: str) -> Graph:
    top = _load_toml(os.path.join(root, "Cargo.toml"))
    ws = top.get("workspace")
    if not isinstance(ws, dict):
        raise InputError("the root Cargo.toml has no [workspace]")
    if "package" in top:
        raise InputError("a root package is not supported")
    members = ws.get("members")
    if not isinstance(members, list) or not all(isinstance(m, str) for m in members):
        raise InputError("[workspace] members is not a list of strings")
    ws_deps = ws.get("dependencies") or {}
    manifests: dict[str, dict] = {}
    dirs: dict[str, str] = {}
    for m in members:
        if any(c in m for c in "*?[") or m.startswith("/") or ".." in m.split("/"):
            raise InputError(f"member {_q(m)} is a glob or leaves the workspace")
        d = posixpath.normpath(m)
        manifest = _load_toml(os.path.join(root, *d.split("/"), "Cargo.toml"))
        pkg = manifest.get("package")
        if not isinstance(pkg, dict):
            raise InputError(f"{_q(d)}/Cargo.toml has no [package]")
        dirs[d] = _check_name(pkg.get("name"))
        manifests[d] = manifest
    edges: list[tuple[str, str | None]] = []
    for d, manifest in manifests.items():
        for table in _dep_tables(manifest):
            for key, spec in table.items():
                if not isinstance(spec, dict):
                    continue  # a version string: a registry crate
                if spec.get("workspace") is True:
                    inherited = ws_deps.get(key)
                    if isinstance(inherited, dict) and "path" in inherited:
                        edges.append((dirs[d], _rel_dir("", inherited["path"])))
                elif "path" in spec:
                    edges.append((dirs[d], _rel_dir(d, spec["path"])))
    return _graph(dirs, edges)


# --- the graph from `cargo metadata --no-deps` (the tests' cross-check) -----


def _norm(path: str) -> str:
    return path.replace("\\", "/").rstrip("/")


def _rel(path: str, root: str) -> str | None:
    path, root = _norm(path), _norm(root)
    if path == root:
        return ""
    return path[len(root) + 1 :] if path.startswith(root + "/") else None


def load_workspace_metadata(metadata: dict) -> Graph:
    try:
        root = metadata["workspace_root"]
        members = set(metadata["workspace_members"])
        packages = [p for p in metadata["packages"] if p["id"] in members]
        dirs: dict[str, str] = {}
        for p in packages:
            d = _rel(_norm(p["manifest_path"]).rsplit("/", 1)[0], root)
            if d is None:
                raise InputError(f"member {_q(p['name'])} is outside the workspace root")
            dirs[d] = _check_name(p["name"])
        edges = [
            (p["name"], _rel(dep["path"], root))
            for p in packages
            for dep in p.get("dependencies", [])
            if dep.get("path")
        ]
    except (KeyError, TypeError) as e:
        raise InputError(f"cargo metadata: missing {e}") from None
    return _graph(dirs, edges)


# --- the selection -----------------------------------------------------------

FULL_EXACT_LOWER = frozenset(p.lower() for p in FULL_EXACT)
FULL_PREFIXES_LOWER = tuple(p.lower() for p in FULL_PREFIXES)


def owning_member(path: str, dirs: dict[str, str]) -> str | None:
    best = None
    for d, name in dirs.items():
        if d and (path == d or path.startswith(d + "/")):
            if best is None or len(d) > len(best[0]):
                best = (d, name)
    return best[1] if best else None


def select(paths: list, graph: Graph) -> tuple[list[str] | None, str]:
    """(sorted crate names, reason), or (None, reason) for the whole workspace."""
    dirs, dependents = graph
    dirs_lower = {d.lower(): n for d, n in dirs.items()}
    if not paths:
        return None, "no changed files given"
    chosen: set[str] = set()
    for raw in paths:
        if not isinstance(raw, str) or not raw:
            raise InputError(f"bad path entry {_q(raw)}")
        p = raw.replace("\\", "/").lstrip("/")
        if "~" in p or not p.isascii() or any(c != c.rstrip(". ") for c in p.split("/")):
            # 8.3 short names, non-ASCII look-alikes and components ending in
            # a dot or space can name a real path on Windows: full run.
            return None, f"{_q(p)} could be another name for a real path on Windows"
        lp = p.lower()
        # Compared without case too: on Windows and macOS a path that differs
        # only in case is the same file, so a near miss tests everything.
        if lp in FULL_EXACT_LOWER or lp.startswith(FULL_PREFIXES_LOWER):
            return None, f"{_q(p)} affects the whole workspace"
        member = owning_member(p, dirs)
        if member != owning_member(lp, dirs_lower):
            return None, f"{_q(p)} matches a workspace member only when case is ignored"
        if member is None and lp.startswith("crates/"):
            return None, f"{_q(p)} is under crates/ but in no workspace member"
        # Any manifest in the workspace: a feature turned on in one member is
        # unified into the build of members that don't depend on it, and the
        # dependency edges come from the base's manifests.
        if lp.endswith("/cargo.toml") and (member is not None or lp.startswith("crates/")):
            return None, f"{_q(p)} is a crate manifest: features unify across the workspace"
        if member is not None:
            chosen.add(member)
        for pred, crate in SCANNED_BY:
            if pred(p) and crate in dependents:
                chosen.add(crate)
    todo = list(chosen)
    while todo:
        for d in dependents.get(todo.pop(), ()):
            if d not in chosen:
                chosen.add(d)
                todo.append(d)
    if not chosen:
        return None, "no crate selected (never skip silently)"
    if chosen == set(dependents):
        return None, "every workspace member selected"
    return sorted(chosen), f"{len(chosen)} of {len(dependents)} crates"


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    ap.add_argument("--root", default=".", help="workspace root to read Cargo.toml files from (CI: the base checkout)")
    ap.add_argument("--metadata", help="read the graph from this cargo metadata JSON file instead")
    ap.add_argument("--files-json", help="changed paths JSON file (default: $BATONLY_CHANGED_FILES)")
    args = ap.parse_args(argv)
    try:
        if args.files_json:
            with open(args.files_json, encoding="utf-8") as f:
                files_text = f.read()
        else:
            files_text = os.environ.get("BATONLY_CHANGED_FILES", "")
        try:
            paths = json.loads(files_text) if files_text.strip() else []
        except ValueError as e:
            raise InputError(f"changed files: {e}") from None
        if not isinstance(paths, list):
            raise InputError("changed files: not a JSON array")
        if args.metadata:
            with open(args.metadata, encoding="utf-8") as f:
                try:
                    graph = load_workspace_metadata(json.load(f))
                except ValueError as e:
                    raise InputError(f"cargo metadata: {e}") from None
        else:
            graph = load_workspace_toml(args.root)
        crates, reason = select(paths, graph)
    except (InputError, OSError) as e:
        print(f"changed-crates: {e}", file=sys.stderr)
        return 1
    except Exception as e:  # UnicodeDecodeError, RecursionError, ...: never a traceback
        print(f"changed-crates: {type(e).__name__}: {_q(str(e)[:200])}", file=sys.stderr)
        return 1
    print(f"changed-crates: {reason}", file=sys.stderr)
    print(" ".join(f"-p {c}" for c in crates) if crates else "")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
