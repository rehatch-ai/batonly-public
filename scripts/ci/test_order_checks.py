#!/usr/bin/env python3
"""Tests for scripts/ci/order-checks.py: it agrees with the Rust tests it copies.

- Each check passes on the current files (as the Rust tests do on the tip).
- Each check fails on a copy of the files with two entries swapped (or one
  put out of order), with the Rust test's own words (`put X before Y`).
- The Rust tests (and the helpers they read the files with) are pinned by a
  hash of their text: when one changes, this test fails and says which, so
  the script is brought in step before the hash is updated.
- ci.yml runs the script in `release scripts (channels)`, a job whose only `if`
  is the phase-3 PR macOS skip (it runs on every other pull request and push).

Run: python3 -I scripts/ci/test_order_checks.py (standard library only, 3.9).
"""
import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
spec = importlib.util.spec_from_file_location("order_checks", os.path.join(HERE, "order-checks.py"))
oc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(oc)

# The Rust functions each check copies, by file, and a hash of their text
# (whitespace collapsed). A change to one of them must be copied into
# order-checks.py; then put the new hash here.
RUST = {
    "apps/desktop/src-tauri/src/lib.rs": {
        "the_api_object_is_sorted": "e21b1cffe87818ef",
        "the_threat_model_ap5_bullets_are_in_label_order": "8e08d9e129e41e90",
        "the_threat_model_lists_every_registered_command": "c9969b40cd228cb6",
        "registered_commands": "828ab2c78ebc3de8",
    },
    "apps/desktop/src-tauri/src/windows/tests.rs": {
        "the_guard_doc_lists_the_sharing_commands_sorted": "cd4d436d28f3aaed",
        "the_command_list_is_sorted": "4fa1ffbf57be0f96",
        "the_command_list_is_what_the_app_registers": "1852fec4e58d25ed",
    },
    "crates/batonly-connector/src/daemon/doc_tables.rs": {
        "doc_tables_the_skill_switch_bullets_are_sorted": "58124179102d24f6",
        "section": "ce52535a2b2d58d3",
    },
    "crates/batonly-connector/src/daemon/planned_ops.rs": {
        "the_planned_ops_are_sorted": "a057f192e348853d",
    },
    "crates/batonly-connector/src/control/doc_methods_tests.rs": {
        "control_the_ui_contract_tables_are_sorted": "a79c2b5b787a44d4",
        "control_the_op_lists_are_sorted": "3e63376611fcd853",
        "first_cells": "d7654ce62c7fa7ef",
        "cells_ref": "615f34f19850e72c",
    },
    "crates/batonly-connector/src/reply_check/tests.rs": {
        "stopword_table_is_sorted_for_binary_search": "80462bbdea41842e",
    },
}


def rust_fn(text, name):
    """The text of `fn name` up to its closing brace, whitespace collapsed."""
    m = re.search(r"\bfn " + re.escape(name) + r"\b", text)
    if not m:
        return None
    i = text.index("{", m.end())
    depth = 0
    for j in range(i, len(text)):
        if text[j] == "{":
            depth += 1
        elif text[j] == "}":
            depth -= 1
            if depth == 0:
                return " ".join(text[m.start():j + 1].split())
    return None


def digest(body):
    return hashlib.sha256(body.encode("utf-8")).hexdigest()[:16]


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
        return fh.read()


class RustTestsArePinned(unittest.TestCase):
    def test_every_check_names_a_pinned_rust_test(self):
        pinned = {(f, n) for f, names in RUST.items() for n in names}
        for name, test, _ in oc.CHECKS:
            path, fn = test.split(" ")
            self.assertIn((path, fn), pinned, name)

    def test_the_rust_tests_are_unchanged(self):
        changed = []
        for path, names in RUST.items():
            text = read(path)
            for name, want in names.items():
                body = rust_fn(text, name)
                self.assertIsNotNone(body, f"{path}: fn {name} is gone: update order-checks.py")
                if digest(body) != want:
                    changed.append(f"{path} fn {name}: {digest(body)}")
        self.assertEqual(changed, [], "these Rust tests changed: bring scripts/ci/order-checks.py "
                         "in step, then put the new hashes in RUST")


def swap(lines_, i, j):
    lines_[i], lines_[j] = lines_[j], lines_[i]


def first_pair(lines_, start, pattern):
    """The first two adjacent lines at or after `start` that match."""
    rx = re.compile(pattern)
    for i in range(start, len(lines_) - 1):
        if rx.search(lines_[i]) and rx.search(lines_[i + 1]):
            return i
    raise AssertionError(f"no two adjacent lines match {pattern}")


def index_of(lines_, pred, start=0):
    for i in range(start, len(lines_)):
        if pred(lines_[i]):
            return i
    raise AssertionError("line not found")


# (check name, file to change, change(lines) -> None, words the failure has)
def m_api(ls):
    i = index_of(ls, lambda l: l == "export const api = {")
    j = index_of(ls, lambda l: re.match(r"  [a-z]", l) is not None, i + 1)
    ls[j] = "  zzzz" + ls[j][2:]  # the first name, now last in byte order


def m_ap5(ls):
    i = index_of(ls, lambda l: l == "Gap:")
    j = index_of(ls, lambda l: l.startswith("- "), i + 1)
    while j + 1 < len(ls) and ls[j + 1].startswith("- "):
        j += 1
    ls.insert(j + 1, "- **AAA:** a bullet out of label order.")


def m_ap5_commands(ls):
    i = index_of(ls, lambda l: l.startswith("AP-5's commands, as registered"))
    swap(ls, *(lambda k: (k, k + 1))(first_pair(ls, i, r"^- `")))


def m_guard(ls):
    i = index_of(ls, lambda l: l == "### `sharing` in detail")
    k = first_pair(ls, i, r"^- `")
    swap(ls, k, k + 1)


def m_commands(ls):
    i = index_of(ls, lambda l: l.startswith("pub const APP_COMMANDS"))
    k = first_pair(ls, i, r'^    "[a-z_]+",$')
    swap(ls, k, k + 1)


def m_handler(ls):
    i = index_of(ls, lambda l: "invoke_handler(tauri::generate_handler![" in l)
    k = first_pair(ls, i, r"^            [a-z_:]+,$")
    swap(ls, k, k + 1)


def m_skill(ls):
    i = index_of(ls, lambda l: l == "### Switching skills on (Phase 2D, C19)")
    a = index_of(ls, lambda l: l.startswith("- **"), i)
    b = index_of(ls, lambda l: l.startswith("- **"), a + 1)
    c = index_of(ls, lambda l: not l.startswith("  "), b + 1)
    ls[a:c] = ls[b:c] + ls[a:b]


def m_planned(ls):
    i = index_of(ls, lambda l: l.startswith("pub const PLANNED"))
    k = first_pair(ls, i, r'^    p\("')
    swap(ls, k, k + 1)


def m_ui(ls):
    i = index_of(ls, lambda l: l.strip() == oc.UI_TABLES[0])
    swap(ls, i + 2, i + 3)


def m_ops(ls):
    i = index_of(ls, lambda l: l.startswith("pub(crate) const READ_OPS"))
    k = first_pair(ls, i, r'^    \("[a-z._]+", .*\),$')
    swap(ls, k, k + 1)


def m_queue_ops(ls):
    i = index_of(ls, lambda l: l.startswith("pub(crate) const QUEUE_OPS"))
    k = first_pair(ls, i, r'^        \("[a-z._]+", .*\),$')
    swap(ls, k, k + 1)


def m_stop(ls):
    i = index_of(ls, lambda l: l.startswith("pub(crate) const STOP"))
    ls[i + 1] = ls[i + 1].replace('"a", "about",', '"about", "a",', 1)
    assert '"about", "a",' in ls[i + 1]


MUTATIONS = (
    ("api object", oc.API_TS, m_api, "src/lib/api.ts, the api object: put `"),
    ("AP-5 bullets", oc.THREAT, m_ap5, "threat-model.md AP-5 Gap: (bold labels): put `AAA` before `"),
    ("AP-5 commands", oc.THREAT, m_ap5_commands, "update the list under AP-5 in threat-model.md"),
    ("guard sharing", oc.GUARD, m_guard, "guard.md § `sharing` in detail (python3 -I scripts/docs/sort_rows.py): put `"),
    ("command list", oc.APP_COMMANDS, m_commands, "app_commands.rs and generate_handler! in lib.rs: put `"),
    ("handler list", oc.DESKTOP_LIB, m_handler, "generate_handler! in lib.rs and app_commands.rs differ at entry"),
    ("skill switch", oc.CONNECTOR_MD, m_skill, "connector.md § Switching skills on (bold labels; python3 -I scripts/docs/sort_rows.py): put `"),
    ("planned ops", oc.PLANNED_RS, m_planned, "PLANNED: put `"),
    ("ui-contract tables", oc.UI_CONTRACT, m_ui, "ui-contract.md, the table | Command | Arguments | Returns | Journey |: put the row "),
    ("op lists", oc.SERVER_RS, m_ops, "server.rs READ_OPS: put `"),
    ("op lists", oc.SERVER_RS, m_queue_ops, "server.rs QUEUE_OPS: put `"),
    ("stop words", oc.STOP_RS, m_stop, "normalise.rs STOP (sorted for binary search): put `a` before `about`"),
)

# Which checks read which file.
READS = {
    oc.API_TS: {"api object"},
    oc.THREAT: {"AP-5 bullets", "AP-5 commands"},
    oc.GUARD: {"guard sharing"},
    oc.APP_COMMANDS: {"command list", "handler list"},
    oc.DESKTOP_LIB: {"handler list", "AP-5 commands"},
    oc.CONNECTOR_MD: {"skill switch"},
    oc.PLANNED_RS: {"planned ops"},
    oc.UI_CONTRACT: {"ui-contract tables"},
    oc.SERVER_RS: {"op lists"},
    oc.STOP_RS: {"stop words"},
}

FILES = (oc.API_TS, oc.THREAT, oc.GUARD, oc.APP_COMMANDS, oc.DESKTOP_LIB, oc.CONNECTOR_MD,
         oc.UI_CONTRACT, "scripts/docs/sort_rows.py")


class Checks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp()
        for rel in FILES:
            os.makedirs(os.path.dirname(os.path.join(cls.tmp, rel)), exist_ok=True)
            shutil.copyfile(os.path.join(ROOT, rel), os.path.join(cls.tmp, rel))
        shutil.copytree(os.path.join(ROOT, oc.CONNECTOR_SRC), os.path.join(cls.tmp, oc.CONNECTOR_SRC))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp)

    def results(self, root):
        return dict(oc.run(root))

    def test_every_check_passes_on_the_files(self):
        self.assertEqual({k: v for k, v in self.results(ROOT).items() if v}, {})
        self.assertEqual({k: v for k, v in self.results(self.tmp).items() if v}, {})

    def test_every_check_has_a_mutation(self):
        self.assertEqual({n for n, _, _ in oc.CHECKS}, {n for n, _, _, _ in MUTATIONS})

    def test_each_check_fails_on_its_mutation_alone(self):
        for name, rel, change, words in MUTATIONS:
            with self.subTest(change.__name__):
                path = os.path.join(self.tmp, rel)
                with open(path, encoding="utf-8") as fh:
                    original = fh.read()
                ls = original.split("\n")
                change(ls)
                self.assertNotEqual("\n".join(ls), original)
                try:
                    with open(path, "w", encoding="utf-8") as fh:
                        fh.write("\n".join(ls))
                    got = self.results(self.tmp)
                finally:
                    with open(path, "w", encoding="utf-8") as fh:
                        fh.write(original)
                self.assertIsNotNone(got[name], f"{name} passed on the changed {rel}")
                self.assertIn(words, got[name])
                # Only checks that read the changed file may fail.
                failing = {n for n, v in got.items() if v}
                self.assertTrue(failing <= READS[rel], f"{change.__name__}: {failing}")

    def test_the_script_exits_1_and_names_the_rust_test(self):
        path = os.path.join(self.tmp, oc.STOP_RS)
        with open(path, encoding="utf-8") as fh:
            original = fh.read()
        try:
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(original.replace('"a", "about",', '"about", "a",', 1))
            r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "order-checks.py"), "--root", self.tmp],
                               capture_output=True, text=True, timeout=60)
        finally:
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(original)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("FAIL stop words (crates/batonly-connector/src/reply_check/tests.rs "
                      "stopword_table_is_sorted_for_binary_search)", r.stdout)
        self.assertIn("ok   scripts/docs/sort_rows.py --check", r.stdout)

    def test_sort_rows_failure_fails_the_script(self):
        path = os.path.join(self.tmp, oc.GUARD)
        with open(path, encoding="utf-8") as fh:
            original = fh.read()
        ls = original.split("\n")
        m_guard(ls)
        try:
            with open(path, "w", encoding="utf-8") as fh:
                fh.write("\n".join(ls))
            r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "order-checks.py"), "--root", self.tmp],
                               capture_output=True, text=True, timeout=60)
        finally:
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(original)
        self.assertEqual(r.returncode, 1)
        self.assertIn("FAIL scripts/docs/sort_rows.py --check", r.stdout)



class ParsersFailLoudly(unittest.TestCase):
    """What the copy cannot read as Rust does fails; it never passes silently."""

    def test_comments_do_not_cut_or_add_entries(self):
        src = 'const L: &[&str] = &[\n    "a", // see x[..];\n    /* "zz", */ "b",\n    "c",\n];\n'
        self.assertEqual(oc.string_list(src, "const L: &[&str] = &[", "L"), ["a", "b", "c"])

    def test_an_escaped_string_fails(self):
        with self.assertRaises(oc.Fail):
            oc.string_list('const L: &[&str] = &[\n    "a\\"b",\n];\n', "const L: &[&str] = &[", "L")

    def test_empty_or_odd_lists_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            def put(rel, text):
                os.makedirs(os.path.dirname(os.path.join(tmp, rel)), exist_ok=True)
                with open(os.path.join(tmp, rel), "w", encoding="utf-8") as fh:
                    fh.write(text)
            put(oc.GUARD, "# g\n\n### `sharing` in detail\n\nNo list.\n")
            with self.assertRaisesRegex(oc.Fail, "no commands listed"):
                oc.guard_sharing(tmp)
            put(oc.UI_CONTRACT, "\n".join(h + "\n|---|\n\ntext" for h in oc.UI_TABLES) + "\n")
            with self.assertRaisesRegex(oc.Fail, "no rows"):
                oc.ui_contract_tables(tmp)
            put(oc.PLANNED_RS, 'pub const PLANNED: &[Planned] = &[\n    p("a.b", Confirm::Never, ""),\n'
                               '    Planned { op: "c.d", ask: Confirm::Never, issues: "" },\n];\n')
            with self.assertRaisesRegex(oc.Fail, "not written p"):
                oc.planned_ops(tmp)
            put(oc.API_TS, "// api\nexport const api = {\n};\n")
            with self.assertRaisesRegex(oc.Fail, "no names"):
                oc.api_object(tmp)

    def test_an_op_list_with_a_char_literal_fails(self):
        body = '    ("a.b", &[]),\n    ("c.d", &[(\'(\', Param::Text)]),\n];\n'
        with self.assertRaisesRegex(oc.Fail, "char literal"):
            oc._op_names(ROOT, body)


class Workflow(unittest.TestCase):
    def test_release_scripts_runs_the_checks_on_every_pull_request(self):
        text = read(".github/workflows/ci.yml")
        job = "\n" + text.split("\n  release-scripts:\n", 1)[1]
        job = re.split(r"\n  [a-z0-9-]+:\n", job, maxsplit=1)[0]
        self.assertIn("\n    name: release scripts (channels)\n", job)
        self.assertIn("\n    if: ${{ !(github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac') }}\n", job)  # every other pull request, docs only included
        self.assertIn("\n    permissions:\n      contents: read\n", job)
        step = ("\n      - name: order and sorted-list checks (no build)\n"
                "        run: python3 -I scripts/ci/order-checks.py\n")
        self.assertIn(step, job)
        # Right after the checkout, before anything is installed.
        steps = re.findall(r"\n      - (?:name|uses): ([^\n]+)", job)
        self.assertTrue(steps[0].startswith("actions/checkout@"), steps)
        self.assertEqual(steps[1], "order and sorted-list checks (no build)", steps)
        self.assertIn('\n          "$py" -I scripts/ci/test_order_checks.py\n', job)
        # The merge gate needs the job.
        gate = re.search(r"\n  merge-gate:\n    name: merge gate\n    needs:\n((?:      - .*\n)+)", text).group(1)
        self.assertIn("      - release-scripts\n", gate)
        # The step is the script's only caller in this workflow.
        self.assertEqual(text.count("scripts/ci/order-checks.py"), 1 + text.count("# scripts/ci/order-checks.py"))


if __name__ == "__main__":
    unittest.main(verbosity=1)
