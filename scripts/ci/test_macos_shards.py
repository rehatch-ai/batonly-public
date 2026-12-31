#!/usr/bin/env python3
"""The Apple Silicon clippy + test leg is complete and fail-closed.

Run: python3 -I scripts/ci/test_macos_shards.py (Python 3.11+, standard library
only). Baseline run 52291760580 took about 31m as one job. The two hosted jobs
move connector target daemon_e2e to the same shard as the other workspace
crates, targeting roughly 15m per shard while preserving the aggregate check
name `clippy + test (macos-arm64)`.
"""
import os
import re
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from test_linux_shards import (WORKFLOW, check_cover, doc_tests, job_block, targets_of_crate,  # noqa: E402
                               workspace_crates, workspace_dirs)

PARTS = ("check-macos-1", "check-macos-2")


def tests_of(block):
    return re.findall(r"\n      - run: cargo test --locked ([^\n]+)\n", block)


def field(block, key):
    match = re.search(rf"\n    {key}: (.*)\n", block)
    return match.group(1) if match else None


class MacosShards(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(WORKFLOW, encoding="utf-8") as fh:
            cls.text = fh.read()
        cls.parts = {part: job_block(cls.text, part) for part in PARTS}
        cls.summary = job_block(cls.text, "check-macos")

    def test_every_crate_and_test_binary_in_exactly_one_part(self):
        args = tests_of(self.parts["check-macos-1"]) + tests_of(self.parts["check-macos-2"])
        self.assertEqual(len(tests_of(self.parts["check-macos-1"])), 1)
        self.assertEqual(len(tests_of(self.parts["check-macos-2"])), 2)
        dirs = workspace_dirs()
        check_cover(args, workspace_crates(), {name: targets_of_crate(path) for name, path in dirs.items()})
        self.assertEqual(doc_tests(dirs["batonly-connector"]), [])

    def test_split_moves_only_daemon_e2e(self):
        one = tests_of(self.parts["check-macos-1"])[0]
        two = tests_of(self.parts["check-macos-2"])
        self.assertIn("--lib --bins", one)
        self.assertNotIn("--test daemon_e2e", one)
        self.assertIn("-p batonly-connector --test daemon_e2e", two)
        self.assertIn("--workspace --exclude batonly-connector", two)

    def test_clippy_runs_once_in_part_1(self):
        self.assertEqual(self.parts["check-macos-1"].count("cargo clippy"), 1)
        self.assertNotIn("cargo clippy", self.parts["check-macos-2"])
        self.assertIn("cargo clippy --locked --workspace --all-targets -- -D warnings",
                      self.parts["check-macos-1"])
        self.assertNotIn("cargo", self.summary)

    def test_parts_keep_events_runner_limits_and_security_shape(self):
        for block in self.parts.values():
            self.assertEqual(field(block, "if"),
                             "needs.changes.outputs.quick != 'true' && !(github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac')")
            self.assertEqual(field(block, "runs-on"), "macos-15")
            self.assertEqual(field(block, "timeout-minutes"), "45")
            self.assertEqual(field(block, "needs"), "changes")
            self.assertIn("CARGO_BUILD_JOBS: '6'", block)
            self.assertNotIn("vars.", block)
            self.assertNotIn("secrets.", block)
            self.assertNotIn("permissions:", block)

    def test_aggregate_keeps_name_and_fails_for_any_non_success_part(self):
        self.assertIn("\n    name: clippy + test (macos-arm64)\n", self.summary)
        self.assertIn("\n    needs: [changes, check-macos-1, check-macos-2]\n", self.summary)
        self.assertIn("if: ${{ !cancelled() && needs.changes.outputs.quick != 'true' }}", self.summary)
        self.assertIn("PART1: ${{ needs.check-macos-1.result }}", self.summary)
        self.assertIn("PART2: ${{ needs.check-macos-2.result }}", self.summary)
        self.assertIn('if [ "${PART1}" = "success" ] && [ "${PART2}" = "success" ]; then', self.summary)
        self.assertIn("\n    permissions: {}\n", self.summary)
        self.assertNotIn("macos-15", field(self.summary, "runs-on"))

    def test_merge_gate_needs_parts_and_aggregate(self):
        gate = job_block(self.text, "merge-gate")
        for job in PARTS + ("check-macos",):
            self.assertIn(f"\n      - {job}\n", gate)


if __name__ == "__main__":
    unittest.main(verbosity=1)
