#!/usr/bin/env python3
"""Tests for scripts/docs/works_with.py (#1977), the public "works with" table.

Run: python3 -I scripts/ci/test_works_with.py (standard library only, 3.9).
It runs in ci.yml's `release scripts (channels)` job and in the public tree
(it reads only public files: scripts/contract/versions.env, the workflow,
docs/works-with.md and the two data files). No network: --refresh is tested
against a fake `gh` on PATH.
"""
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "docs" / "works_with.py"
spec = importlib.util.spec_from_file_location("works_with", SCRIPT)
ww = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ww)

FILES = (
    "scripts/contract/versions.env",
    ".github/workflows/runtime-contract.yml",
    "docs/works-with.md",
    "docs/works-with-runs.json",
    "docs/works-with-outside.json",
)


def copy_tree():
    d = Path(tempfile.mkdtemp(prefix="works-with-"))
    for rel in FILES:
        dst = d / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(str(ROOT / rel), str(dst))
    return d


def run(root, *args, env=None):
    return subprocess.run([sys.executable, "-I", str(SCRIPT), "--root", str(root), *args],
                          capture_output=True, text=True, timeout=60, env=env)


def read(root, rel):
    with open(str(Path(root) / rel), encoding="utf-8") as fh:
        return fh.read()


def write(root, rel, text):
    p = Path(root) / rel
    with open(str(p), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(text)


def replace(root, rel, old, new):
    text = read(root, rel)
    if old not in text:
        raise AssertionError("%s: %r not found" % (rel, old))
    write(root, rel, text.replace(old, new, 1))


def block_rows(root):
    lines = read(root, "docs/works-with.md").splitlines()
    a = lines.index(ww.START)
    b = lines.index(ww.END)
    return lines[a + 1:b]


class TheRealTree(unittest.TestCase):
    def test_check_passes_on_the_repository(self):
        r = run(ROOT, "--check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("up to date", r.stdout)

    def test_the_workflow_legs_are_read(self):
        legs = ww.workflow_legs(read(ROOT, ".github/workflows/runtime-contract.yml"))
        self.assertEqual(legs, [
            ("hermes", "Linux x86_64"),
            ("hermes", "Windows x86_64"),
            ("openclaw", "Linux x86_64"),
        ])

    def test_rows_are_sorted_and_the_table_matches_them(self):
        rows = ww.build_rows(ROOT)
        keys = [r["sort"] for r in rows]
        self.assertEqual(keys, sorted(keys))
        self.assertEqual(block_rows(ROOT), ww.render_block(rows)[1:-1])

    def test_the_doc_has_the_label_answer_and_outside_instructions(self):
        doc = read(ROOT, "docs/works-with.md")
        self.assertIn("not supported yet", doc)
        self.assertIn("not a Batonly bug", doc)
        self.assertIn("posts sentence D4 of", doc)
        self.assertIn("docs/works-with-outside.json", doc)
        self.assertIn("--refresh", doc)
        self.assertIn("--check", doc)


class WorkflowParsing(unittest.TestCase):
    def test_matrix_block_lists_and_static_legs(self):
        text = """name: t
jobs:
  contract:
    name: ${{ matrix.runtime }} (${{ matrix.channel }})
    runs-on: >-
      ${{ (matrix.channel == 'pinned' && vars.X64 && fromJSON(vars.X64)) || 'ubuntu-latest' }}
    strategy:
      matrix:
        runtime:
          - openclaw
          - hermes
        channel: [pinned, latest]
  hermes-windows:
    name: hermes (pinned, windows)
    runs-on: windows-latest
  openclaw:
    name: openclaw (pinned)
    runs-on: ubuntu-latest
"""
        self.assertEqual(ww.workflow_legs(text), [
            ("hermes", "Linux x86_64"),
            ("hermes", "Windows x86_64"),
            ("openclaw", "Linux x86_64"),
        ])

    def test_a_workflow_without_a_pinned_leg_fails(self):
        text = "name: t\njobs:\n  build:\n    name: build\n    runs-on: ubuntu-latest\n"
        with self.assertRaises(ww.Error):
            ww.workflow_legs(text)


class Drift(unittest.TestCase):
    def setUp(self):
        self.root = copy_tree()

    def tearDown(self):
        shutil.rmtree(str(self.root), ignore_errors=True)

    def test_a_pin_bump_that_forgets_the_table_fails(self):
        replace(self.root, "scripts/contract/versions.env", "OPENCLAW_PINNED=2026.11.3", "OPENCLAW_PINNED=2026.11.4")
        r = run(self.root, "--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("pins 2026.11.4", r.stderr)

    def test_a_missing_pin_fails(self):
        text = read(self.root, "scripts/contract/versions.env")
        text = "\n".join(l for l in text.splitlines() if not l.startswith("HERMES_PYTHON=")) + "\n"
        write(self.root, "scripts/contract/versions.env", text)
        r = run(self.root, "--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("HERMES_PYTHON", r.stderr)

    def test_a_new_workflow_leg_without_a_run_fails(self):
        replace(self.root, ".github/workflows/runtime-contract.yml",
                "name: hermes (pinned, windows)", "name: hermes (pinned, macos)")
        r = run(self.root, "--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("no run for hermes on macOS", r.stderr)

    def test_a_doc_row_out_of_order_fails_and_write_fixes_it(self):
        text = read(self.root, "docs/works-with.md")
        lines = text.splitlines()
        a, b = lines.index(ww.START), lines.index(ww.END)
        # Swap the first and last table rows.
        lines[a + 3], lines[b - 1] = lines[b - 1], lines[a + 3]
        write(self.root, "docs/works-with.md", "\n".join(lines) + "\n")
        r = run(self.root, "--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("out of date", r.stderr)
        self.assertEqual(run(self.root, "--write").returncode, 0)
        self.assertEqual(run(self.root, "--check").returncode, 0)

    def test_markers_must_be_present_once(self):
        replace(self.root, "docs/works-with.md", ww.END, "no end")
        r = run(self.root, "--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("works-with:end", r.stderr)

    def test_a_duplicate_run_entry_fails(self):
        data = json.loads(read(self.root, "docs/works-with-runs.json"))
        data["runs"].append(dict(data["runs"][0]))
        write(self.root, "docs/works-with-runs.json", json.dumps(data, indent=2) + "\n")
        r = run(self.root, "--check")
        self.assertEqual(r.returncode, 1)
        self.assertIn("more than one run", r.stderr)


class OutsideTests(unittest.TestCase):
    def setUp(self):
        self.root = copy_tree()

    def tearDown(self):
        shutil.rmtree(str(self.root), ignore_errors=True)

    def add(self, entry):
        data = json.loads(read(self.root, "docs/works-with-outside.json"))
        data["tests"].append(entry)
        write(self.root, "docs/works-with-outside.json", json.dumps(data, indent=2) + "\n")

    def test_a_confirmed_outside_test_adds_a_sorted_row_with_their_name(self):
        self.add({
            "name": "Alex",
            "runtime": "openclaw",
            "version": "2026.11.3",
            "system": "macOS arm64",
            "date": "2026-12-24",
            "link": "https://github.com/example/repo/issues/123",
        })
        self.assertEqual(run(self.root, "--check").returncode, 1)
        self.assertEqual(run(self.root, "--write").returncode, 0)
        self.assertEqual(run(self.root, "--check").returncode, 0)
        rows = block_rows(self.root)
        self.assertIn("| OpenClaw | 2026.11.3 | macOS arm64 | 2026-12-24 | [Alex](https://github.com/example/repo/issues/123) |", rows)
        # Sorted: Linux rows of OpenClaw come before macOS.
        last_two = rows[-3:]
        self.assertIn("Linux x86_64", last_two[1])
        self.assertIn("macOS arm64", last_two[2])

    def test_the_builder_app_name_is_accepted_beside_the_bot(self):
        data = json.loads(read(self.root, "docs/works-with-runs.json"))
        data["runs"][0]["confirmed_by"] = "batonly-builder[bot]"
        data["runs"][1]["confirmed_by"] = "batonly-bot"
        write(self.root, "docs/works-with-runs.json", json.dumps(data, indent=2) + "\n")
        self.assertEqual(run(self.root, "--write").returncode, 0)
        self.assertEqual(run(self.root, "--check").returncode, 0)
        rows = block_rows(self.root)
        for name in ("batonly-builder[bot]", "batonly-bot"):
            self.assertTrue(any(("| %s (run 1955) |" % name) in row for row in rows), name)

    def test_a_bad_link_or_date_is_refused(self):
        base = {"name": "Alex", "runtime": "hermes", "version": "x", "system": "Linux x86_64",
                "date": "2026-12-24", "link": "https://example.org/report"}
        for field, value in (("link", "not-a-link"), ("date", "24/12/2026"),
                             ("name", "A|B"), ("runtime", "other")):
            entry = dict(base)
            entry[field] = value
            root = copy_tree()
            try:
                data = json.loads(read(root, "docs/works-with-outside.json"))
                data["tests"].append(entry)
                write(root, "docs/works-with-outside.json", json.dumps(data) + "\n")
                r = run(root, "--check")
                self.assertEqual(r.returncode, 1, field)
                self.assertIn("tests[0]", r.stderr, field)
            finally:
                shutil.rmtree(str(root), ignore_errors=True)


FAKE_GH = r'''
import json, sys
args = sys.argv[1:]
path = args[1] if len(args) > 1 and args[0] == "api" else ""
runs = {runs}
contents = {contents}
jobs = {jobs}
if path.startswith("repos/example/repo/actions/workflows/runtime-contract.yml/runs"):
    sys.stdout.write(json.dumps(runs))
elif path.startswith("repos/example/repo/contents/"):
    sha = path.split("ref=", 1)[1]
    sys.stdout.write(contents.get(sha, ""))
elif path.startswith("repos/example/repo/actions/runs/"):
    rid = path.split("/runs/", 1)[1].split("/", 1)[0]
    sys.stdout.write(json.dumps({{"jobs": jobs.get(rid, [])}}))
else:
    sys.stderr.write("unexpected gh call: %s\n" % args)
    sys.exit(2)
'''


class Refresh(unittest.TestCase):
    def setUp(self):
        self.root = copy_tree()
        self.bin = Path(tempfile.mkdtemp(prefix="works-with-gh-"))
        versions = read(self.root, "scripts/contract/versions.env")
        old_versions = versions.replace("OPENCLAW_PINNED=2026.11.3", "OPENCLAW_PINNED=2026.11.4")
        self.runs = {"workflow_runs": [
            {"id": 300, "run_number": 12, "head_sha": "newsha", "status": "completed",
             "conclusion": "success", "created_at": "2026-12-20T00:00:00Z",
             "triggering_actor": {"login": "someone"}},
            {"id": 200, "run_number": 11, "head_sha": "oldsha", "status": "completed",
             "conclusion": "success", "created_at": "2026-12-19T00:00:00Z",
             "triggering_actor": {"login": "batonly-bot"}},
        ]}
        self.contents = {"newsha": old_versions, "oldsha": versions}
        self.jobs = {
            "300": [
                {"name": "openclaw (pinned)", "conclusion": "success", "completed_at": "2026-12-20T01:00:00Z"},
                {"name": "hermes (pinned)", "conclusion": "success", "completed_at": "2026-12-20T01:00:00Z"},
                {"name": "hermes (pinned, windows)", "conclusion": "success", "completed_at": "2026-12-20T01:00:00Z"},
            ],
            "200": [
                {"name": "openclaw (pinned)", "conclusion": "success", "completed_at": "2026-12-19T03:00:00Z"},
                {"name": "hermes (pinned)", "conclusion": "success", "completed_at": "2026-12-19T02:00:00Z"},
                {"name": "hermes (pinned, windows)", "conclusion": "success", "completed_at": "2026-12-19T01:00:00Z"},
            ],
        }
        self.write_fake()

    def write_fake(self):
        impl = self.bin / "gh_impl.py"
        impl.write_text(FAKE_GH.format(python=sys.executable, runs=json.dumps(self.runs),
                                       contents=json.dumps(self.contents), jobs=json.dumps(self.jobs)))
        if os.name == "nt":
            (self.bin / "gh.cmd").write_text('@"%s" "%s" %%*\r\n' % (sys.executable, impl))
        else:
            gh = self.bin / "gh"
            gh.write_text('#!/bin/sh\nexec "%s" "%s" "$@"\n' % (sys.executable, impl))
            gh.chmod(0o755)

    def env(self):
        e = dict(os.environ)
        e["PATH"] = str(self.bin) + os.pathsep + e.get("PATH", "")
        return e

    def tearDown(self):
        shutil.rmtree(str(self.root), ignore_errors=True)
        shutil.rmtree(str(self.bin), ignore_errors=True)

    def test_refresh_skips_a_run_at_another_pin_and_takes_the_latest_at_this_pin(self):
        r = run(self.root, "--refresh", "--repo", "example/repo", env=self.env())
        self.assertEqual(r.returncode, 0, r.stderr)
        data = json.loads(read(self.root, "docs/works-with-runs.json"))
        by_key = {(x["runtime"], x["system"]): x for x in data["runs"]}
        self.assertEqual(set(by_key), {("openclaw", "Linux x86_64"), ("hermes", "Linux x86_64"),
                                       ("hermes", "Windows x86_64")})
        self.assertEqual(by_key[("openclaw", "Linux x86_64")]["run_number"], 11)
        self.assertEqual(by_key[("openclaw", "Linux x86_64")]["date"], "2026-12-19")
        self.assertEqual(by_key[("openclaw", "Linux x86_64")]["version"], "2026.11.3")
        self.assertEqual(by_key[("openclaw", "Linux x86_64")]["confirmed_by"], "batonly-bot")
        # --write then brings the doc in step.
        self.assertEqual(run(self.root, "--write").returncode, 0)
        self.assertEqual(run(self.root, "--check").returncode, 0)

    def test_refresh_accepts_the_builder_app_actor_beside_the_old_name(self):
        self.runs["workflow_runs"][1]["triggering_actor"]["login"] = "batonly-builder[bot]"
        self.write_fake()
        r = run(self.root, "--refresh", "--repo", "example/repo", env=self.env())
        self.assertEqual(r.returncode, 0, r.stderr)
        data = json.loads(read(self.root, "docs/works-with-runs.json"))
        self.assertEqual({x["confirmed_by"] for x in data["runs"]}, {"batonly-builder[bot]"})
        self.assertEqual(run(self.root, "--write").returncode, 0)
        self.assertEqual(run(self.root, "--check").returncode, 0)
        self.assertIn("| batonly-builder[bot] (run 11) |", read(self.root, "docs/works-with.md"))

    def test_refresh_fails_and_keeps_the_file_when_a_leg_did_not_pass(self):
        before = read(self.root, "docs/works-with-runs.json")
        self.jobs["200"] = [j for j in self.jobs["200"] if j["name"] != "hermes (pinned, windows)"]
        self.write_fake()
        r = run(self.root, "--refresh", "--repo", "example/repo", env=self.env())
        self.assertEqual(r.returncode, 1)
        self.assertIn("hermes on Windows x86_64", r.stderr)
        self.assertEqual(read(self.root, "docs/works-with-runs.json"), before)


if __name__ == "__main__":
    unittest.main()
