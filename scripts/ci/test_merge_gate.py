#!/usr/bin/env python3
"""Tests for the `merge gate` job's script in .github/workflows/ci.yml.

Run: python3 -I scripts/ci/test_merge_gate.py (standard library only).

The script is read out of the workflow file itself (the heredoc of the step
"Every needed job passed"), so the table runs against what CI runs. Each case
gives the `needs` results and the environment the step's `env` would set, and
checks the gate's verdict. The light PR matrix (12 Dec 2026): a live sandbox
job skipped on a pull request passes as before; on a push where it was due
(SANDBOX_LIVE_DUE / SANDBOX_LIVE_WINDOWS_DUE) it fails the gate. The CI speed
changes (14 Dec 2026): the Linux shards and `clippy + test (ubuntu-latest)`
must pass; the Windows leg (check-hosted) may be skipped only when `changes`
passed; the Intel leg is on every push except a merge-train/ batch's and on
no pull request into a phase branch. Windows quick lint (14 Dec 2026): a PR
into a phase branch runs `clippy (windows-latest, quick)` (check-windows-quick)
instead of the full Windows job; when due (WINDOWS_QUICK_DUE) it must pass,
and on a push of a phase tip or a merge-train/ batch the full job, when due
(WINDOWS_FULL_DUE), must pass. macOS quick lint (15 Dec 2026): a quick PR
skips `clippy + test (macos-arm64)` (check-macos) and runs `clippy (macos-arm64,
quick)` (check-macos-quick) on the light Mac; the gate accepts that skip only on
a quick PR whose quick macOS job passed. Phase3 branch PRs (31 Dec 2026) skip
all jobs on macOS runners too (deny, release-scripts, check-macos-1/2,
check-macos, check-macos-quick, desktop-ui, friend-page, friend-page-core),
and only on a pull request whose base ref is feature/phase3-claude-code-mac;
other PRs and pushes keep the full macOS set.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
WORKFLOW = os.path.normpath(os.path.join(HERE, "..", "..", ".github", "workflows", "ci.yml"))


def gate_script():
    with open(WORKFLOW, encoding="utf-8") as fh:
        text = fh.read()
    job = text.index("\n  merge-gate:\n")
    start = text.index("python3 -I - <<'PY'\n", job) + len("python3 -I - <<'PY'\n")
    end = text.index("\n          PY\n", start)
    lines = text[start:end].split("\n")
    out = []
    for line in lines:
        if line.strip() and not line.startswith(" " * 10):
            raise AssertionError(f"unexpected indentation in the gate script: {line!r}")
        out.append(line[10:])
    return "\n".join(out) + "\n"


SCRIPT = gate_script()
JOBS = ["changes", "tree-proven", "fmt", "deny", "protocol-spec", "release-scripts", "relay-deps",
        "release-profile", "blob-s3", "check-hosted", "check-hosted-1", "check-hosted-2", "check-windows-quick", "check-linux", "check-linux-quick", "desktop-tests-quick", "check-linux-all",
        "check-macos-1", "check-macos-2", "check-macos", "check-macos-x64-1", "check-macos-x64-2",
        "check-macos-x64", "check-macos-quick", "desktop-ui",
        "friend-page", "friend-page-core", "friend-page-webkit"]


def needs(code="true", ui="true", quick=None, skip_windows=None, **results):
    n = {}
    for job in JOBS:
        n[job] = {"result": results.get(job.replace("-", "_"), "success"), "outputs": {}}
    if skip_windows is not None:
        n["tree-proven"]["outputs"] = {"skip_windows": skip_windows,
                                       "run_url": "https://github.com/sammyhuang/batonly/actions/runs/7"}
    n["changes"]["outputs"] = {"code": code, "ui": ui}
    if quick is not None:
        n["changes"]["outputs"]["quick"] = quick
    return n


def run(event, n, **env):
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "gate.py")
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(SCRIPT)
        full = {"PATH": os.environ.get("PATH", ""), "NEEDS": json.dumps(n), "EVENT_NAME": event}
        full.update(env)
        p = subprocess.run([sys.executable, "-I", path], env=full, capture_output=True, text=True, timeout=30)
        return p.returncode, p.stdout + p.stderr


class LightMatrix(unittest.TestCase):
    def passes(self, event, n, **env):
        rc, out = run(event, n, **env)
        self.assertEqual(rc, 0, out)

    def fails(self, event, n, want, **env):
        rc, out = run(event, n, **env)
        self.assertNotEqual(rc, 0, out)
        self.assertIn(want, out)

    def test_the_live_sandbox_jobs_are_not_in_this_gate(self):
        # They run in the ops repository: a stray result for one is not read.
        n = needs()
        for job in ("sandbox-live", "sandbox-live-windows", "mode3-live"):
            self.assertNotIn(job, n)
        self.passes("push", n)
        self.passes("pull_request", n)

    # the rest of the gate is unchanged
    def test_check_macos_skipped_fails(self):
        self.fails("push", needs(check_macos="skipped"), "check-macos: skipped")
        self.fails("pull_request", needs(check_macos="skipped"), "check-macos: skipped")

    def test_apple_silicon_parts_are_required_and_quick_skip_only(self):
        for job in ("check_macos_1", "check_macos_2"):
            for result in ("failure", "cancelled", "skipped"):
                self.fails("push", needs(**{job: result}), job.replace("_", "-") + ": " + result)
        quick = needs(quick="true", **self.QUICK_SKIPS)
        self.passes("pull_request", quick, WINDOWS_QUICK_DUE="true")
        for job in ("check_macos_1", "check_macos_2"):
            failed = needs(quick="true", **dict(self.QUICK_SKIPS, **{job: "failure"}))
            self.fails("pull_request", failed, job.replace("_", "-") + ": failure",
                       WINDOWS_QUICK_DUE="true")

    def test_linux_shards_must_pass(self):
        for event in ("push", "pull_request"):
            self.fails(event, needs(check_linux="failure"), "check-linux: failure")
            self.fails(event, needs(check_linux="cancelled"), "check-linux: cancelled")
            self.fails(event, needs(check_linux="skipped"), "check-linux: skipped")
            self.fails(event, needs(check_linux_all="failure"), "check-linux-all: failure")
            self.fails(event, needs(check_linux_all="skipped"), "check-linux-all: skipped")

    def test_linux_shards_missing_from_needs_fail(self):
        n = needs()
        del n["check-linux"]
        self.fails("pull_request", n, "check-linux: missing")

    def test_windows_leg_skip_passes_only_when_changes_passed(self):
        # Not due (a phase PR that touches nothing built on Windows): skipped by its own if.
        self.passes("pull_request", needs(check_hosted="skipped"))
        self.passes("push", needs(check_hosted="skipped"))
        # A skip caused by a failed changes job says nothing: the gate fails.
        n = needs(check_hosted="skipped")
        n["changes"]["result"] = "failure"
        self.fails("pull_request", n, "check-hosted: skipped")
        # When it ran, it must pass.
        self.fails("pull_request", needs(check_hosted="failure"), "check-hosted: failure")
        self.fails("push", needs(check_hosted="cancelled"), "check-hosted: cancelled")

    def test_phase_pr_quick_job_must_pass_when_due(self):
        # A PR into a phase branch: the full job is not run (skipped), the quick job is required.
        ok = needs(check_hosted="skipped")
        self.passes("pull_request", ok, WINDOWS_QUICK_DUE="true")
        self.fails("pull_request", needs(check_hosted="skipped", check_windows_quick="skipped"),
                   "check-windows-quick: skipped, but due on this pull request", WINDOWS_QUICK_DUE="true")
        for r in ("failure", "cancelled"):
            self.fails("pull_request", needs(check_hosted="skipped", check_windows_quick=r),
                       f"check-windows-quick: {r}", WINDOWS_QUICK_DUE="true")
        # The quick job missing from needs entirely fails too.
        n = needs(check_hosted="skipped")
        del n["check-windows-quick"]
        self.fails("pull_request", n, "check-windows-quick: missing", WINDOWS_QUICK_DUE="true")

    def test_phase_pr_quick_job_not_due_may_skip(self):
        # Nothing built on Windows changed, or the runner variable is unset: not due.
        n = needs(check_hosted="skipped", check_windows_quick="skipped")
        self.passes("pull_request", n, WINDOWS_QUICK_DUE="false")
        self.passes("pull_request", n)
        for value in ("True", "1", "", "yes"):
            self.passes("pull_request", n, WINDOWS_QUICK_DUE=value)
        # A skip caused by a failed changes job says nothing.
        n["changes"]["result"] = "failure"
        self.fails("pull_request", n, "check-windows-quick: skipped", WINDOWS_QUICK_DUE="false")

    def test_quick_due_flag_is_ignored_off_a_pull_request(self):
        n = needs(check_windows_quick="skipped")
        self.passes("push", n, WINDOWS_QUICK_DUE="true")
        self.passes("workflow_dispatch", n, WINDOWS_QUICK_DUE="true")

    def test_full_windows_job_must_pass_on_a_due_push(self):
        # A phase tip or a merge-train/ batch that touches code built on Windows.
        n = needs(check_hosted="skipped", check_windows_quick="skipped")
        self.fails("push", n, "check-hosted: skipped, but due on this push", WINDOWS_FULL_DUE="true")
        self.passes("push", needs(check_windows_quick="skipped"), WINDOWS_FULL_DUE="true")
        for r in ("failure", "cancelled"):
            self.fails("push", needs(check_hosted=r, check_windows_quick="skipped"),
                       f"check-hosted: {r}", WINDOWS_FULL_DUE="true")
        # Not due (the variable unset, or nothing built on Windows changed): the skip passes.
        self.passes("push", n, WINDOWS_FULL_DUE="false")
        self.passes("push", n)

    def test_full_due_flag_is_ignored_on_a_pull_request(self):
        # A phase PR never runs the full job; a stray flag must not make its skip a failure.
        n = needs(check_hosted="skipped")
        self.passes("pull_request", n, WINDOWS_FULL_DUE="true", WINDOWS_QUICK_DUE="true")

    # The phase PR speed trial: a PR into a phase branch is a "quick" run.
    # A quick PR with a code change (the default `code`): the Linux shards job
    # runs its connector tests shards there (16 Dec 2026), so it passes, not skips.
    QUICK_SKIPS = dict(check_linux="success", relay_deps="skipped", release_profile="skipped",
                       blob_s3="skipped", friend_page_core="skipped", friend_page_webkit="skipped",
                       check_hosted="skipped", check_macos_1="skipped", check_macos_2="skipped",
                       check_macos="skipped")

    def test_quick_pr_may_skip_the_heavy_jobs(self):
        self.passes("pull_request", needs(quick="true", **self.QUICK_SKIPS), WINDOWS_QUICK_DUE="true")

    def test_quick_pr_needs_the_quick_linux_job(self):
        for r in ("skipped", "failure", "cancelled"):
            self.fails("pull_request", needs(quick="true", check_linux_quick=r, **self.QUICK_SKIPS),
                       f"check-linux-quick: {r}")
        n = needs(quick="true", **self.QUICK_SKIPS)
        del n["check-linux-quick"]
        self.fails("pull_request", n, "check-linux-quick: missing")

    def test_quick_pr_with_a_code_change_runs_the_connector_shards(self):
        # Train 168 (16 Dec 2026): with `code` true the Linux shards job runs on a
        # quick PR (its connector tests shards) and must pass there.
        for r in ("skipped", "failure", "cancelled"):
            self.fails("pull_request", needs(quick="true", code="true", **dict(self.QUICK_SKIPS, check_linux=r)),
                       "check-linux: " + r)
        self.passes("pull_request", needs(quick="true", code="true", **dict(self.QUICK_SKIPS, check_linux="success")),
                    WINDOWS_QUICK_DUE="true")
        # A front-end-only quick PR (code false): the shards' skip passes, as before.
        self.passes("pull_request", needs(quick="true", code="false", **dict(self.QUICK_SKIPS, check_linux="skipped")),
                    WINDOWS_QUICK_DUE="true")

    def test_the_desktop_tests_job_is_due_only_on_a_quick_pr_that_is_not_docs_only(self):
        def with_desktop(n, value):
            n["changes"]["outputs"]["desktop_rust"] = value
            return n
        for r in ("skipped", "failure", "cancelled"):
            self.fails("pull_request", with_desktop(needs(quick="true", **dict(self.QUICK_SKIPS, desktop_tests_quick=r)), "true"),
                       "desktop-tests-quick: " + r)
        self.passes("pull_request", with_desktop(needs(quick="true", **self.QUICK_SKIPS), "true"), WINDOWS_QUICK_DUE="true")
        # A docs-only quick PR (desktop_rust false), and any run that is not quick, may skip it.
        self.passes("pull_request", with_desktop(needs(quick="true", **dict(self.QUICK_SKIPS, desktop_tests_quick="skipped")),
                                                 "false"), WINDOWS_QUICK_DUE="true")
        self.passes("push", needs(desktop_tests_quick="skipped"))

    def test_the_two_windows_parts_follow_check_hosteds_rules(self):
        # 16 Dec 2026: the full Windows leg runs as two parts; the gate needs both, with
        # check-hosted's rules: due on a phase tip or batch push, a failure always fails.
        for part in ("check_hosted_1", "check_hosted_2"):
            name = part.replace("_", "-")
            for r in ("failure", "cancelled"):
                self.fails("push", needs(**{part: r}), f"{name}: {r}")
            self.fails("push", needs(check_hosted="skipped", check_hosted_1="skipped", check_hosted_2="skipped",
                                     check_windows_quick="skipped"),
                       f"{name}: skipped, but due on this push", WINDOWS_FULL_DUE="true")
        # Not due (a PR into develop whose Windows build is untouched, say): all three may skip.
        self.passes("pull_request", needs(check_hosted="skipped", check_hosted_1="skipped", check_hosted_2="skipped"))

    def test_quick_pr_runs_desktop_ui(self):
        # Train 165 (16 Dec 2026): a quick PR runs desktop UI; its skip or failure fails the gate.
        for r in ("skipped", "failure", "cancelled"):
            self.fails("pull_request", needs(quick="true", **dict(self.QUICK_SKIPS, desktop_ui=r)),
                       "desktop-ui: " + r)

    def test_quick_pr_still_needs_the_quick_set(self):
        for job in ("fmt", "protocol_spec", "check_macos", "check_linux_all", "deny", "release_scripts"):
            kw = dict(self.QUICK_SKIPS)
            kw[job] = "failure"
            self.fails("pull_request", needs(quick="true", **kw), job.replace("_", "-") + ": failure")

    # macOS quick lint: check-macos skipped on a quick PR, check-macos-quick instead.
    def test_quick_pr_mac_skip_passes_with_the_quick_mac_job(self):
        self.passes("pull_request", needs(quick="true", **self.QUICK_SKIPS), WINDOWS_QUICK_DUE="true")
        # The full job may also still run there (an older workflow): its success passes.
        self.passes("pull_request", needs(quick="true", **dict(self.QUICK_SKIPS, check_macos="success")))

    def test_quick_pr_mac_skip_needs_the_quick_job_passed(self):
        for r in ("skipped", "failure", "cancelled", "missing"):
            n = needs(quick="true", check_macos_quick=r, **self.QUICK_SKIPS)
            if r == "missing":
                del n["check-macos-quick"]
            rc, out = run("pull_request", n)
            self.assertNotEqual(rc, 0, f"{r}: {out}")
            self.assertIn("FAIL check-macos: skipped", out)
            self.assertIn(f"FAIL check-macos-quick: {r}", out)

    def test_quick_mac_job_failure_fails_even_when_the_full_job_ran(self):
        for r in ("failure", "cancelled"):
            self.fails("pull_request", needs(quick="true", check_macos_quick=r,
                                             **dict(self.QUICK_SKIPS, check_macos="success")),
                       f"check-macos-quick: {r}")

    def test_quick_pr_failed_or_cancelled_full_mac_job_still_fails(self):
        for r in ("failure", "cancelled"):
            self.fails("pull_request", needs(quick="true", **dict(self.QUICK_SKIPS, check_macos=r)),
                       f"check-macos: {r}")

    def test_mac_skip_fails_off_a_quick_pr(self):
        # A push (tip, batch), dispatch, or a non-quick PR (develop, main, release/*):
        # the full macOS job must pass, whatever the quick job did.
        for event in ("push", "workflow_dispatch", "pull_request"):
            for quick in (None, "false", "True", "true"):
                if event == "pull_request" and quick == "true":
                    continue
                for qr in ("success", "skipped"):
                    self.fails(event, needs(quick=quick, check_macos="skipped", check_macos_quick=qr), "check-macos: skipped")

    def test_mac_skip_needs_a_passed_changes_job(self):
        n = needs(quick="true", **self.QUICK_SKIPS)
        n["changes"]["result"] = "failure"
        self.fails("pull_request", n, "check-macos: skipped")

    def test_quick_mac_job_skipped_when_not_quick(self):
        self.passes("pull_request", needs(check_macos_quick="skipped"))
        self.passes("push", needs(check_macos_quick="skipped"))
        n = needs(check_macos_quick="skipped")
        n["changes"]["result"] = "failure"
        self.fails("pull_request", n, "check-macos-quick: skipped")

    def test_quick_pr_keeps_deny_and_release_scripts(self):
        # cargo-deny and release scripts stay on phase PRs: a skip there fails.
        for job in ("deny", "release_scripts"):
            self.fails("pull_request", needs(quick="true", **dict(self.QUICK_SKIPS, **{job: "skipped"})),
                       job.replace("_", "-") + ": skipped")

    PHASE3_MAC_SKIPS = dict(
        deny="skipped", release_scripts="skipped",
        check_macos_1="skipped", check_macos_2="skipped", check_macos="skipped",
        check_macos_quick="skipped",
        check_macos_x64_1="skipped", check_macos_x64_2="skipped", check_macos_x64="skipped",
        desktop_ui="skipped", friend_page="skipped", friend_page_core="skipped",
    )

    def test_phase3_pr_allows_skipped_macos_jobs_and_keeps_the_rest(self):
        n = needs(quick="true", **dict(self.QUICK_SKIPS, **self.PHASE3_MAC_SKIPS))
        self.passes("pull_request", n, PHASE3_PR="true")
        # With Windows due (the usual phase3 code PR), the quick Windows lint
        # must still pass.
        self.passes("pull_request", n, PHASE3_PR="true", WINDOWS_QUICK_DUE="true")
        # The Linux shards, quick Linux clippy, Windows quick lint, fmt,
        # protocol-spec and desktop-tests-quick are not macOS-runner jobs and
        # still fail the gate when skipped or red.
        for job in ("fmt", "protocol_spec", "check_linux", "check_linux_quick"):
            for r in ("skipped", "failure"):
                bad = needs(quick="true", **dict(self.QUICK_SKIPS, **self.PHASE3_MAC_SKIPS))
                bad[job.replace("_", "-")] = {"result": r, "outputs": {}}
                self.fails("pull_request", bad, f"{job.replace('_', '-')}: {r}", PHASE3_PR="true",
                           WINDOWS_QUICK_DUE="true")
        bad = needs(quick="true", **dict(self.QUICK_SKIPS, **self.PHASE3_MAC_SKIPS, check_windows_quick="skipped"))
        self.fails("pull_request", bad, "check-windows-quick: skipped", PHASE3_PR="true",
                   WINDOWS_QUICK_DUE="true")

    def test_phase3_mac_skip_is_only_on_phase3_pull_requests(self):
        n = needs(quick="true", **dict(self.QUICK_SKIPS, **self.PHASE3_MAC_SKIPS))
        # Off the phase3 branch (no PHASE3_PR flag), on a push, or dispatched,
        # the skipped macOS jobs fail the gate.
        for event, env in (("pull_request", {}), ("pull_request", {"PHASE3_PR": "false"}),
                           ("push", {"PHASE3_PR": "true"}),
                           ("workflow_dispatch", {"PHASE3_PR": "true"})):
            rc, out = run(event, n, **env)
            self.assertNotEqual(rc, 0, f"{event} {env}: {out}")
        # A skipped macOS job off phase3 fails: deny and release-scripts stay
        # required on every other PR, even a quick one.
        for job in ("deny", "release_scripts", "check_macos_quick", "desktop_ui", "friend_page"):
            self.fails("pull_request", needs(quick="true", **{job: "skipped"}),
                       job.replace("_", "-") + ": skipped")
        self.fails("pull_request", needs(quick="true", check_macos="skipped",
                                         check_macos_quick="skipped"),
                   "check-macos: skipped")

    def test_quick_pr_failed_heavy_job_still_fails(self):
        # A heavy job that did run (say, the old workflow) and failed still fails the gate.
        kw = dict(self.QUICK_SKIPS)
        kw["relay_deps"] = "failure"
        self.fails("pull_request", needs(quick="true", **kw), "relay-deps: failure")

    def test_quick_skips_need_a_quick_run(self):
        # Not quick (develop, main, release/* PRs, any push, dispatch): the full set is required.
        for event in ("pull_request", "push", "workflow_dispatch"):
            for quick in (None, "false", "True"):
                for job in ("check_linux", "relay_deps", "release_profile", "blob_s3", "friend_page_core",
                            "friend_page_webkit", "desktop_ui"):
                    self.fails(event, needs(quick=quick, **{job: "skipped"}), job.replace("_", "-") + ": skipped")

    def test_quick_flag_is_ignored_on_a_push(self):
        # The tip and a batch run the full set whatever the output says.
        self.fails("push", needs(quick="true", check_linux="skipped"), "check-linux: skipped")
        self.fails("push", needs(quick="true", relay_deps="skipped"), "relay-deps: skipped")
        self.fails("workflow_dispatch", needs(quick="true", blob_s3="skipped"), "blob-s3: skipped")
        self.fails("push", needs(quick="true", desktop_ui="skipped"), "desktop-ui: skipped")

    def test_quick_flag_needs_a_passed_changes_job(self):
        n = needs(quick="true", **self.QUICK_SKIPS)
        n["changes"]["result"] = "failure"
        self.fails("pull_request", n, "relay-deps: skipped")

    def test_quick_linux_job_skipped_when_not_quick(self):
        self.passes("pull_request", needs(check_linux_quick="skipped"))
        self.passes("push", needs(check_linux_quick="skipped"))
        n = needs(check_linux_quick="skipped")
        n["changes"]["result"] = "failure"
        self.fails("pull_request", n, "check-linux-quick: skipped")

    def test_docs_only_skip_only_when_code_false(self):
        self.passes("pull_request", needs(code="false", ui="false", relay_deps="skipped",
                                          release_profile="skipped", blob_s3="skipped",
                                          friend_page_core="skipped",
                                          friend_page_webkit="skipped",
                                          desktop_ui="skipped", friend_page="skipped"))
        self.fails("pull_request", needs(relay_deps="skipped"), "relay-deps: skipped")
        self.fails("pull_request", needs(friend_page_core="skipped"), "friend-page-core: skipped")
        self.fails("pull_request", needs(friend_page_core="failure"), "friend-page-core: failure")
        self.fails("pull_request", needs(friend_page_webkit="skipped"), "friend-page-webkit: skipped")
        self.fails("pull_request", needs(friend_page_webkit="failure"), "friend-page-webkit: failure")
        self.fails("pull_request", needs(code="false", ui="true", desktop_ui="skipped"),
                   "desktop-ui: skipped")

    def test_friend_page_skips_only_on_a_docs_only_change(self):
        self.passes("pull_request", needs(code="false", ui="false", relay_deps="skipped",
                                          release_profile="skipped", blob_s3="skipped",
                                          desktop_ui="skipped", friend_page="skipped"))
        self.fails("pull_request", needs(code="false", ui="true", friend_page="skipped"),
                   "friend-page: skipped")
        self.fails("push", needs(friend_page="failure"), "friend-page: failure")


class TreeProven(unittest.TestCase):
    """Windows legs skipped on a proven tree (15 Dec 2026): on a phase push whose
    tree passed on a merge-train/ run, `tree-proven` outputs skip_windows 'true'
    and the two Windows legs skip; the gate accepts exactly that skip."""

    DUE = dict(WINDOWS_FULL_DUE="true")
    LEGS_SKIPPED = dict(check_hosted="skipped")

    def test_proven_push_skips_both_legs_and_passes(self):
        rc, out = run("push", needs(skip_windows="true", **self.LEGS_SKIPPED), **self.DUE)
        self.assertEqual(rc, 0, out)
        self.assertIn("check-hosted: skipped, tree already passed on https://github.com/sammyhuang/batonly/actions/runs/7", out)

    def test_different_tree_runs_the_legs(self):
        # skip_windows false: the legs ran and must pass, as before.
        rc, out = run("push", needs(skip_windows="false"), **self.DUE)
        self.assertEqual(rc, 0, out)
        rc, out = run("push", needs(skip_windows="false", check_hosted="failure"), **self.DUE)
        self.assertNotEqual(rc, 0, out)

    def test_a_skip_without_proof_fails(self):
        for value in ("false", "", "True", "1", None):
            rc, out = run("push", needs(skip_windows=value, **self.LEGS_SKIPPED), **self.DUE)
            self.assertNotEqual(rc, 0, f"{value!r}: {out}")
            self.assertIn("check-hosted: skipped, but due on this push", out)

    def test_proof_counts_only_from_a_passed_lookup(self):
        for result in ("failure", "cancelled", "skipped"):
            rc, out = run("push", needs(skip_windows="true", tree_proven=result, **self.LEGS_SKIPPED), **self.DUE)
            self.assertNotEqual(rc, 0, f"{result}: {out}")

    def test_proof_counts_only_on_a_push(self):
        rc, out = run("workflow_dispatch", needs(skip_windows="true", **self.LEGS_SKIPPED))
        self.assertEqual(rc, 0, out)  # dispatch: today's rule, the legs' skip passes when changes passed
        n = needs(skip_windows="true", **self.LEGS_SKIPPED)
        n["changes"]["result"] = "failure"
        rc, out = run("pull_request", n)
        self.assertNotEqual(rc, 0, out)
        self.assertIn("check-hosted: skipped", out)

    def test_a_failed_or_cancelled_leg_still_fails_when_proven(self):
        for job in ("check_hosted",):
            for result in ("failure", "cancelled"):
                rc, out = run("push", needs(skip_windows="true", **{job: result}), **self.DUE)
                self.assertNotEqual(rc, 0, out)
                self.assertIn(job.replace("_", "-") + ": " + result, out)

    def test_proof_covers_only_the_windows_legs(self):
        for job in ("check_macos", "check_linux", "check_linux_all", "desktop_ui"):
            rc, out = run("push", needs(skip_windows="true", **{job: "skipped"}), **self.DUE)
            self.assertNotEqual(rc, 0, f"{job}: {out}")

    def test_the_lookup_itself_never_fails_the_gate(self):
        for result in ("failure", "skipped", "cancelled", "success"):
            rc, out = run("push", needs(skip_windows="false", tree_proven=result), **self.DUE)
            self.assertEqual(rc, 0, f"{result}: {out}")

    def test_an_odd_run_url_is_not_printed(self):
        n = needs(skip_windows="true", **self.LEGS_SKIPPED)
        n["tree-proven"]["outputs"]["run_url"] = "https://github.com/a/b/actions/runs/7\n```\n[x](javascript:y)"
        rc, out = run("push", n, **self.DUE)
        self.assertEqual(rc, 0, out)
        self.assertIn("check-hosted: skipped, tree already passed on the train run", out)
        self.assertNotIn("javascript", out)


def job_block(text, job):
    start = text.index(f"\n  {job}:\n")
    nxt = re.search(r"\n  [a-z0-9-]+:\n", text[start + 1:])
    return text[start:start + 1 + nxt.start()] if nxt else text[start:]


def squash(s):
    return " ".join(s.split())


def job_if(block):
    m = re.search(r"\n    if: >-\n((?:      .*\n)+)", block)
    if m:
        return squash(m.group(1))
    m = re.search(r"\n    if: (.*)\n", block)
    return squash(m.group(1)) if m else ""


def runs_on(block):
    m = re.search(r"\n    runs-on: (.*)\n", block)
    return m.group(1) if m else ""


def env_value(block, name):
    m = re.search(rf"\n          {name}: >-\n((?:            .*\n)+)", block)
    if m:
        return squash(m.group(1))
    m = re.search(rf"\n          {name}: (.*)\n", block)
    return squash(m.group(1))


class DueFlagsMatchTheJobs(unittest.TestCase):
    """The gate's WINDOWS_*_DUE expressions repeat the push arm of each job's `if`.
    A static check: every condition of the push arm appears in both, so an edit
    to one side only fails here instead of quietly loosening the gate."""

    @classmethod
    def setUpClass(cls):
        with open(WORKFLOW, encoding="utf-8") as fh:
            cls.text = fh.read()
        cls.gate = job_block(cls.text, "merge-gate")

    def check(self, job, var, conditions):
        cond = job_if(job_block(self.text, job))
        due = env_value(self.gate, var)
        self.assertIn("github.event_name == 'push'", due)
        for c in conditions:
            self.assertIn(c, cond, f"{job}: its if lost {c!r}")
            self.assertIn(c, due, f"{var} lost {c!r}")

    def intel_condition(self):
        # The Intel leg is two parts and a summary; all three carry the same condition.
        conds = []
        for job in ("check-macos-x64-1", "check-macos-x64-2", "check-macos-x64"):
            cond = job_if(job_block(self.text, job))
            m = re.search(r"needs\.changes\.result == 'success'\s*&& (.*) \}\}$", cond)
            self.assertIsNotNone(m, f"{job} lost its Intel condition: {cond}")
            conds.append(m.group(1))
        self.assertEqual(len(set(conds)), 1, "the Intel parts and their summary must share one condition")
        return conds[0]

    def test_intel_leg_is_two_parts_and_a_summary_with_the_old_name(self):
        for n in (1, 2):
            block = job_block(self.text, f"check-macos-x64-{n}")
            self.assertIn(f"\n    name: clippy + test (macos-x64, part {n})\n", block)
            self.assertIn("\n    runs-on: macos-15-intel\n", block)
            self.assertIn("\n    timeout-minutes: 60\n", block)
        summary = job_block(self.text, "check-macos-x64")
        self.assertIn("\n    name: clippy + test (macos-x64)\n", summary)  # tip-status.py reads this name
        self.assertIn("!cancelled()", job_if(summary))
        self.assertIn("\n    needs: [changes, check-macos-x64-1, check-macos-x64-2]\n", summary)
        mac = job_block(self.text, "check-macos")
        self.assertNotIn("macos-x64", mac.split("\n\n", 1)[0].split("    steps:")[0].replace("macos-x64-1 and -2", "").replace("`clippy + test (macos-x64)`", ""))
        for job in ("check-macos-1", "check-macos-2"):
            self.assertIn("\n    timeout-minutes: 45\n", job_block(self.text, job))
        needs_list = re.search(r"\n  merge-gate:\n    name: merge gate\n    needs:\n((?:      - .*\n)+)", self.text).group(1)
        for job in ("check-macos-1", "check-macos-2", "check-macos", "check-macos-x64-1",
                    "check-macos-x64-2", "check-macos-x64"):
            self.assertIn(f"      - {job}\n", needs_list)

    def test_intel_parts_skipped_when_not_due_pass_but_a_failure_fails(self):
        # 27 Dec 2026 (Steerer P0: the org allows 5 hosted Macs): the Intel full parts are
        # skipped by design on a pull request and on a merge-train/ push; on any other push
        # they are due, so a skip there fails the gate. A failure or cancellation always fails.
        skipped = dict(check_macos_x64_1="skipped", check_macos_x64_2="skipped", check_macos_x64="skipped")
        rc, out = run("pull_request", needs(**skipped))
        self.assertEqual(rc, 0, out)
        rc, out = run("push", needs(**skipped), GITHUB_REF="refs/heads/merge-train/train-1")
        self.assertEqual(rc, 0, out)
        rc, out = run("push", needs(**skipped), GITHUB_REF="refs/heads/develop")
        self.assertNotEqual(rc, 0, out)
        self.assertIn("check-macos-x64-1: skipped, but due on this push", out)
        for job in ("check_macos_x64_1", "check_macos_x64_2", "check_macos_x64"):
            for result in ("failure", "cancelled"):
                rc, out = run("push", needs(**{job: result}), GITHUB_REF="refs/heads/develop")
                self.assertNotEqual(rc, 0, out)
                self.assertIn(job.replace("_", "-") + ": " + result, out)
                rc, out = run("pull_request", needs(**{job: result}))
                self.assertNotEqual(rc, 0, out)
        n = needs(**skipped)
        n["changes"]["result"] = "failure"
        rc, out = run("push", n, GITHUB_REF="refs/heads/develop")
        self.assertNotEqual(rc, 0, out)

    def test_intel_leg_on_every_push_but_a_batch(self):
        # 14 Dec 2026: the tip of a phase branch (and develop, main, release/*)
        # runs the Intel leg on its push; a merge-train/ batch never does.
        cond = self.intel_condition()
        self.assertTrue(cond.startswith("((github.event_name == 'push' && !startsWith(github.ref, 'refs/heads/merge-train/')) ||"),
                        cond)

    def test_intel_leg_not_on_pull_requests(self):
        # 27 Dec 2026 (Steerer P0: the org allows 5 hosted Macs): the Intel full parts run on a
        # push (not a merge-train/ batch) and by hand only; no pull request gets them.
        cond = self.intel_condition()
        self.assertNotIn("head_ref", cond, "no pull request gets the Intel leg by its head branch")
        self.assertNotIn("feature/phase", cond)
        self.assertNotIn("base_ref", cond, "no pull request gets the Intel leg")
        self.assertIn("github.event_name == 'workflow_dispatch'", cond)

    def test_windows_full_due_matches_the_job(self):
        # The push arm of check-hosted's `if`, repeated in the gate.
        cond = job_if(job_block(self.text, "check-hosted"))
        due = env_value(self.gate, "WINDOWS_FULL_DUE")
        self.assertIn("github.event_name == 'push'", due)
        for c in ("needs.changes.outputs.windows == 'true'",):
            self.assertIn(c, cond)
            self.assertIn(c, due)
        for c in ("startsWith(github.ref, 'refs/heads/feature/phase')", "startsWith(github.ref, 'refs/heads/merge-train/')"):
            self.assertIn(c, due)

    def test_full_windows_job_not_on_phase_prs(self):
        # 14 Dec 2026: a PR into a phase branch runs the quick job, never the full one;
        # PRs into develop, main and release/* keep the full job.
        cond = job_if(job_block(self.text, "check-hosted"))
        self.assertNotIn("feature/phase", cond.split("workflow_dispatch", 1)[1])
        for base in ("github.base_ref == 'develop'", "github.base_ref == 'main'",
                     "startsWith(github.base_ref, 'release/')"):
            self.assertIn(base, cond)
        # The tip's and a batch's push runs it: the push arm has no branch exclusion.
        self.assertNotIn("merge-train", cond)

    def test_quick_windows_job(self):
        # job_block runs on into the comment of the next job: stop at the blank line.
        block = job_block(self.text, "check-windows-quick").split("\n\n", 1)[0]
        self.assertIn("\n    name: clippy (windows-latest, quick)\n", block)
        self.assertNotIn("\n    strategy:", block)
        cond = job_if(block)
        # Only pull requests into a phase branch, and exactly the gate's due expression.
        self.assertTrue(cond.startswith("${{ github.event_name == 'pull_request' && startsWith(github.base_ref, 'feature/phase')"), cond)
        for base in ("develop", "main", "release/"):
            self.assertNotIn(base, cond)
        due = env_value(self.gate, "WINDOWS_QUICK_DUE")
        for c in ("github.event_name == 'pull_request'", "startsWith(github.base_ref, 'feature/phase')",
                  "needs.changes.outputs.windows == 'true'"):
            self.assertIn(c, cond)
            self.assertIn(c, due)
        # Same hosted image and time limit as the full job.
        # (The full leg's two parts build; check-hosted is their summary.)
        full = job_block(self.text, "check-hosted-1")
        for key in ("runs-on", "timeout-minutes"):
            def line(b):
                return re.search(rf"\n    {key}: (.*)\n", b).group(1)
            self.assertEqual(line(block), line(full), key)
        self.assertEqual(re.search(r"\n    runs-on: (.*)\n", block).group(1), "windows-2025")
        # Lint only: no test, no cache write, no secret, no script.
        self.assertIn("cargo clippy --locked --workspace --all-targets -- -D warnings", block)
        for bad in ("cargo test", "secrets.", "rust-cache", "github.event.pull_request.title", "github.head_ref"):
            self.assertNotIn(bad, block)
        # It is a gate input.
        needs_list = re.search(r"\n  merge-gate:\n    name: merge gate\n    needs:\n((?:      - .*\n)+)", self.text).group(1)
        self.assertIn("      - check-windows-quick\n", needs_list)

    def test_a_quick_pr_runs_the_node_tests_relay_deps_runs_on_a_train(self):
        # Train 176 (16 Dec 2026): relay-deps (skipped on a quick PR) runs the owner
        # stand-in's and the friend's page's Node tests; friend page runs the same
        # commands, in the same order, on a quick PR.
        relay = job_block(self.text, "relay-deps")
        # The stand-in's folder as relay-deps names it (this file may not: the
        # stays-out check allows only ci.yml and its own files to).
        m = re.search(r"\n      - run: npm test\n        working-directory: (dev-tools/[\w-]+)\n", relay)
        self.assertIsNotNone(m, "relay-deps runs the stand-in's npm test")
        want = [f"(cd {m.group(1)} && npm test)"] + re.findall(r"\n      - run: (node --test [^\n]+)", relay)
        self.assertGreaterEqual(len(want), 9)
        page = job_block(self.text, "friend-page")
        m = re.search(r"\n      - name: Owner stand-in and friend's page Node tests \(quick PR\)\n"
                      r"        if: needs.changes.outputs.quick == 'true'\n        working-directory: \.\n"
                      r"        run: \|\n          set -euo pipefail\n((?:          .*\n)+)", page)
        self.assertIsNotNone(m, "the quick Node tests step in friend page")
        self.assertEqual([l.strip() for l in m.group(1).splitlines()], want)
        # friend page itself runs on every quick PR but a docs-only one.
        self.assertEqual(
            job_if(page.split("\n\n", 1)[0]),
            "needs.changes.outputs.ui == 'true' && "
            "!(github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac')",
        )

    def test_the_desktop_tests_are_a_quick_job_of_their_own(self):
        # Train 166, then PR 1801's measurement (16 Dec 2026): a quick PR that is not
        # docs only runs the desktop crate's tests in a job of their own, beside the
        # quick clippy job (which no longer runs them), and the gate needs it then.
        self.assertIn("\n      desktop_rust: ${{ steps.files.outputs.desktop_rust }}\n", self.text)
        block = job_block(self.text, "desktop-tests-quick")
        self.assertEqual(job_if(block.split("\n\n", 1)[0]),
                         "needs.changes.outputs.quick == 'true' && needs.changes.outputs.desktop_rust == 'true'")
        self.assertIn("\n    name: desktop tests (ubuntu-latest, quick)\n", block)
        self.assertIn("      - name: Desktop crate tests (any change but docs only)\n"
                      "        if: needs.changes.outputs.desktop_rust == 'true'\n"
                      "        run: cargo test --locked -p batonly-desktop\n", block)
        self.assertEqual(block.count("cargo test"), 1)
        self.assertNotIn("cargo clippy", block)
        self.assertNotIn("secrets.", block)
        quick = job_block(self.text, "check-linux-quick")
        self.assertNotIn("cargo test", quick)
        self.assertNotIn("outputs.desktop_rust", quick)
        needs_list = re.search(r"\n  merge-gate:\n    name: merge gate\n    needs:\n((?:      - .*\n)+)", self.text).group(1)
        self.assertIn("      - desktop-tests-quick\n", needs_list)

    def test_the_one_switch(self):
        # The speed trial has one switch: `quick` in the changes job's outputs. Every
        # job that leaves a quick PR reads it, and nothing else spells out the rule.
        m = re.search(r"\n      quick: (\$\{\{ .* \}\})\n", self.text)
        self.assertIsNotNone(m, "changes lost its quick output")
        self.assertEqual(m.group(1), "${{ github.event_name == 'pull_request' && startsWith(github.base_ref, 'feature/phase') }}")
        self.assertIn("TO ROLL BACK", self.text)
        for job, text in (("relay-deps", None), ("release-profile", None), ("blob-s3", None),
                          ("friend-page-core", None), ("friend-page-webkit", None), ("check-linux", None)):
            block = job_block(self.text, job).split("\n\n", 1)[0]
            self.assertIn("needs.changes.outputs.quick != 'true'", job_if(block), job)
        # desktop UI runs on a quick PR too (train 165): only the docs-only `ui` gates it.
        ui = job_block(self.text, "desktop-ui").split("\n\n", 1)[0]
        self.assertEqual(
            job_if(ui),
            "needs.changes.outputs.ui == 'true' && "
            "!(github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac')",
        )
        quick = job_block(self.text, "check-linux-quick").split("\n\n", 1)[0]
        self.assertEqual(job_if(quick), "needs.changes.outputs.quick == 'true'")
        self.assertIn("\n    name: clippy (ubuntu-latest, quick)\n", quick)
        self.assertNotIn("cargo test", quick)
        self.assertNotIn("secrets.", quick)
        # The same hosted image and time limit as the shards; the desktop tests job the same.
        full = job_block(self.text, "check-linux")
        def line(b, key):
            return re.search(rf"\n    {key}: (.*)\n", b).group(1)
        self.assertEqual(line(quick, "runs-on"), line(full, "runs-on"))
        self.assertEqual(line(job_block(self.text, "desktop-tests-quick"), "runs-on"), line(quick, "runs-on"))
        self.assertEqual(line(quick, "runs-on"), "ubuntu-latest")
        # macOS: the full matrix job is left out of a quick PR (its test step keeps
        # the condition too), and the quick job runs there instead.
        mac = job_block(self.text, "check-macos").split("\n\n", 1)[0]
        self.assertEqual(job_if(mac), "${{ !cancelled() && needs.changes.outputs.quick != 'true' }}")
        self.assertIn("\n    needs: [changes, check-macos-1, check-macos-2]\n", mac)
        for job in ("check-macos-1", "check-macos-2"):
            part = job_block(self.text, job).split("\n\n", 1)[0]
            self.assertEqual(
                job_if(part),
                "needs.changes.outputs.quick != 'true' && "
                "!(github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac')",
            )
        macq = job_block(self.text, "check-macos-quick").split("\n\n", 1)[0]
        self.assertEqual(
            job_if(macq),
            "needs.changes.outputs.quick == 'true' && "
            "!(github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac')",
        )
        self.assertIn("\n    name: clippy (macos-arm64, quick)\n", macq)
        self.assertNotIn("\n    strategy:", macq)
        self.assertIn("- run: cargo clippy --locked --workspace --all-targets -- -D warnings\n        if: needs.changes.outputs.code == 'true'", macq)
        # Clippy is the last step.
        self.assertTrue(macq.rstrip().endswith("if: needs.changes.outputs.code == 'true'"), "clippy is the last step")
        for bad in ("cargo test", "secrets.", "matrix.", "macos-arm64\"", "MACOS_ARM64", "MACOS_X64",
                    "github.event.pull_request.title", "github.head_ref", "permissions:", "pull-requests"):
            self.assertNotIn(bad, macq, bad)
        self.assertIn("\n          key: quick\n", macq)
        self.assertIn("if: needs.changes.outputs.code == 'true'\n        with:\n          key: quick", macq)
        # The same hosted Mac image as desktop UI.
        def runs_on(b):
            return re.search(r"\n    runs-on: (.*)\n", b).group(1)
        self.assertEqual(runs_on(macq), runs_on(job_block(self.text, "desktop-ui")))
        self.assertEqual(runs_on(job_block(self.text, "check-macos-1")), runs_on(macq))
        self.assertEqual(runs_on(job_block(self.text, "check-macos-2")), runs_on(macq))
        self.assertEqual(re.search(r"\n    timeout-minutes: (.*)\n", macq).group(1), "70")
        self.assertIn("      - check-macos-quick\n", re.search(
            r"\n  merge-gate:\n    name: merge gate\n    needs:\n((?:      - .*\n)+)", self.text).group(1))
        # The gate needs the quick job.
        needs_list = re.search(r"\n  merge-gate:\n    name: merge gate\n    needs:\n((?:      - .*\n)+)", self.text).group(1)
        self.assertIn("      - check-linux-quick\n", needs_list)
        # runtime-contract.yml repeats the condition for its `contract` job.
        with open(os.path.join(os.path.dirname(WORKFLOW), "runtime-contract.yml"), encoding="utf-8") as fh:
            rc = fh.read()
        self.assertIn("\n    if: ${{ !(github.event_name == 'pull_request' && startsWith(github.base_ref, 'feature/phase')) }}\n", rc)

    def test_quick_pr_leaves_out_the_full_windows_and_intel_legs(self):
        # Neither runs on a PR into a phase branch (1616 and the Intel matrix rule).
        self.assertNotIn("feature/phase", job_if(job_block(self.text, "check-hosted")).split("workflow_dispatch", 1)[1])
        self.assertNotIn("feature/phase", self.intel_condition())

    def test_windows_leg_is_not_a_matrix(self):
        # A matrix job skipped by a job-level if would report under its
        # unexpanded name; the Windows leg's check keeps its name.
        block = job_block(self.text, "check-hosted")
        self.assertIn("\n    name: clippy + test (windows-latest)\n", block)
        self.assertNotIn("\n    strategy:", block)
        self.assertNotIn("matrix.", block)

    def test_the_light_jobs_run_on_the_hosted_linux_image(self):
        # 27 Dec 2026 (Steerer P0: the org allows 5 hosted Macs): the light jobs moved to
        # ubuntu-latest; macOS is kept only for the Mac jobs below.
        for job in ("check-linux-all", "changes", "tree-proven", "merge-gate", "fmt",
                    "protocol-spec", "check-hosted", "check-macos", "check-macos-x64"):
            m = re.search(r"\n    runs-on: (.*)\n", job_block(self.text, job))
            self.assertIsNotNone(m, job)
            self.assertEqual(m.group(1), "ubuntu-latest", job)
        # deny stays macOS (cargo-deny binary pinned for macOS only); release-scripts stays macOS
        # (its release tests fail on Linux on BUILDINFO.txt) - 27 Dec 2026.
        for job in ("desktop-ui", "check-macos-quick", "check-macos-1", "check-macos-2",
                    "deny", "release-scripts"):
            m = re.search(r"\n    runs-on: (.*)\n", job_block(self.text, job))
            self.assertIsNotNone(m, job)
            self.assertEqual(m.group(1), "macos-15", job)
        for job in ("check-macos-x64-1", "check-macos-x64-2"):
            m = re.search(r"\n    runs-on: (.*)\n", job_block(self.text, job))
            self.assertIsNotNone(m, job)
            self.assertEqual(m.group(1), "macos-15-intel", job)

    def test_no_runner_variable_is_read_anywhere_in_ci_yml(self):
        self.assertNotIn("vars.", self.text)
        self.assertNotIn("self-hosted", re.sub(r"(?m)^\s*#.*$", "", self.text))
        folder = os.path.dirname(WORKFLOW)
        for name in ("runtime-contract.yml", "windows-cache.yml", "advisories.yml"):
            with open(os.path.join(folder, name), encoding="utf-8") as fh:
                body = fh.read()
            self.assertNotIn("vars.", body, name)
            self.assertNotIn("self-hosted", re.sub(r"(?m)^\s*#.*$", "", body), name)


class Phase3MacSkipConfig(unittest.TestCase):
    """The job-level skip is on every macOS-15 job and only there, with the
    exact pull_request + base ref condition; the gate receives the same flag."""

    BRANCH = "feature/phase3-claude-code-mac"
    COND = f"!(github.event_name == 'pull_request' && github.base_ref == '{BRANCH}')"
    MACOS_JOBS = ("deny", "release-scripts", "check-macos-1", "check-macos-2",
                  "check-macos-quick", "desktop-ui", "friend-page", "friend-page-core")
    KEPT_JOBS = ("changes", "tree-proven", "fmt", "protocol-spec", "relay-deps",
                 "release-profile", "blob-s3", "check-hosted-1", "check-hosted-2",
                 "check-hosted", "check-windows-quick", "check-linux", "check-linux-quick",
                 "desktop-tests-quick", "check-linux-all", "merge-gate")

    @classmethod
    def setUpClass(cls):
        with open(WORKFLOW, encoding="utf-8") as fh:
            cls.text = fh.read()

    def test_every_macos_15_job_has_the_exact_phase3_skip(self):
        for job in self.MACOS_JOBS:
            block = job_block(self.text, job).split("\n\n", 1)[0]
            self.assertEqual(runs_on(block), "macos-15", job)
            cond = job_if(block)
            self.assertIn(self.COND, cond, job)
            # It is a negation: the job runs on every push and every other PR.
            self.assertEqual(cond.count(self.COND), 1, job)
        # The two Intel parts keep their old rule (no pull request gets them),
        # untouched by the phase3 branch rule.
        for job in ("check-macos-x64-1", "check-macos-x64-2"):
            cond = job_if(job_block(self.text, job))
            self.assertNotIn(self.BRANCH, cond, job)
            self.assertNotIn("base_ref", cond, job)

    def test_linux_windows_quick_and_gate_jobs_keep_their_conditions(self):
        for job in self.KEPT_JOBS:
            block = job_block(self.text, job).split("\n\n", 1)[0]
            cond = job_if(block)
            self.assertNotIn(self.BRANCH, cond, job)
            self.assertNotIn("base_ref == 'feature/phase3-claude-code-mac'", cond, job)
        for job in ("check-linux", "check-linux-quick", "check-hosted-1",
                    "check-hosted-2", "check-windows-quick", "desktop-tests-quick"):
            self.assertNotEqual(runs_on(job_block(self.text, job)), "macos-15", job)
        # The gate reads the same condition through env, never a script line.
        gate = job_block(self.text, "merge-gate")
        env = env_value(gate, "PHASE3_PR")
        self.assertEqual(env, "${{ github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac' }}")
        self.assertIn('os.environ.get("PHASE3_PR") == "true"', SCRIPT)

    def test_workflow_yaml_parses_and_matches_the_job_conditions(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML not installed")
        import glob
        folder = os.path.dirname(WORKFLOW)
        for path in sorted(glob.glob(os.path.join(folder, "*.yml"))):
            with open(path, encoding="utf-8") as fh:
                data = yaml.safe_load(fh)
            self.assertIsInstance(data, dict, path)
            self.assertIn("jobs", data, path)
        with open(WORKFLOW, encoding="utf-8") as fh:
            data = yaml.safe_load(fh)
        jobs = data["jobs"]
        for job in self.MACOS_JOBS:
            cond = jobs[job].get("if")
            self.assertIsInstance(cond, str, job)
            self.assertIn(self.COND, cond, job)
        for job in self.KEPT_JOBS:
            cond = jobs[job].get("if", "")
            if not isinstance(cond, str):
                cond = " ".join(cond.split()) if isinstance(cond, list) else str(cond)
            self.assertNotIn(self.BRANCH, cond, job)
        self.assertEqual(jobs["merge-gate"]["steps"][0]["env"]["PHASE3_PR"],
                         "${{ github.event_name == 'pull_request' && github.base_ref == 'feature/phase3-claude-code-mac' }}")


class ConcurrencyCancel(unittest.TestCase):
    """A running run is cancelled only for a non-merge-train PR and a push to a
    phase branch (the tip, 15 Dec 2026); every other event and ref, never."""

    EXPR = ("${{ (github.event_name == 'pull_request' && !startsWith(github.head_ref, 'merge-train/')) "
            "|| (github.event_name == 'push' && startsWith(github.ref, 'refs/heads/feature/phase') && !github.event.deleted) }}")

    def block(self):
        with open(WORKFLOW, encoding="utf-8") as fh:
            text = fh.read()
        m = re.search(r"\nconcurrency:\n((?:  .*\n|\n)+?)\n(?=\S)", text)
        self.assertIsNotNone(m)
        return m.group(1)

    def test_cancel_in_progress(self):
        lines = re.findall(r"\n  cancel-in-progress: (.+)\n", "\n" + self.block())
        self.assertEqual(lines, [self.EXPR])
        # The group is unchanged: per PR or ref, dispatched runs on their own.
        self.assertIn("\n  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}"
                      "${{ github.event_name == 'workflow_dispatch' && '-dispatch' || '' }}\n", "\n" + self.block())

    @staticmethod
    def evaluate(expr, ctx):
        """Evaluate a GitHub expression of the subset ci.yml's rule uses:
        ( ) ! && || ==, startsWith, 'strings' and dotted context names
        (missing ones are ''). Comparison and startsWith ignore case, as
        GitHub's do. Anything else raises."""
        body = re.fullmatch(r"\$\{\{ (.*) \}\}", expr).group(1)
        toks = re.findall(r"\s*(\(|\)|!=|!|&&|\|\||==|,|'[^']*'|[A-Za-z_][A-Za-z0-9_.]*)", body)
        if "".join(toks) != re.sub(r"\s+", "", body):
            raise ValueError("unknown token in " + body)
        pos = [0]

        def peek():
            return toks[pos[0]] if pos[0] < len(toks) else None

        def take(want=None):
            t = peek()
            if t is None or (want is not None and t != want):
                raise ValueError(f"expected {want}, got {t}")
            pos[0] += 1
            return t

        def primary():
            t = take()
            if t == "(":
                v = or_()
                take(")")
                return v
            if t == "!":
                return not primary()
            if t.startswith("'"):
                return t[1:-1]
            if t == "startsWith":
                take("(")
                a = or_()
                take(",")
                b = or_()
                take(")")
                return str(a).lower().startswith(str(b).lower())
            if t in ("&&", "||", "==", "!=", ")", ","):
                raise ValueError("unexpected " + t)
            return ctx.get(t, "")

        def eq():
            v = primary()
            while peek() == "==":
                take()
                w = primary()
                v = str(v).lower() == str(w).lower()
            if peek() == "!=":
                raise ValueError("!= not modelled")
            return v

        def and_():
            v = eq()
            while peek() == "&&":
                take()
                w = eq()
                v = bool(v) and bool(w)
            return v

        def or_():
            v = and_()
            while peek() == "||":
                take()
                w = and_()
                v = bool(v) or bool(w)
            return v

        v = or_()
        if peek() is not None:
            raise ValueError("left over: " + str(toks[pos[0]:]))
        return v

    def cancels(self, event, ref="", head_ref="", deleted=False):
        ctx = {"github.event_name": event, "github.ref": ref, "github.head_ref": head_ref}
        if deleted:
            ctx["github.event.deleted"] = True
        return self.evaluate(self.EXPR, ctx)

    def test_only_phase_pushes_and_ordinary_prs_cancel(self):
        # The evaluator itself, on known answers.
        self.assertIs(self.evaluate("${{ !('a' == 'A') || startsWith('x/y', 'X/') }}", {}), True)
        self.assertIs(self.evaluate("${{ github.event_name == 'push' && !startsWith(github.ref, 'r') }}",
                                    {"github.event_name": "push", "github.ref": "q"}), True)
        with self.assertRaises(ValueError):
            self.evaluate("${{ contains(github.ref, 'x') }}", {})
        yes = [("push", "refs/heads/feature/phase2d-pass-a-card", ""),
               ("push", "refs/heads/feature/phase1-mvp", ""),
               ("pull_request", "refs/pull/1/merge", "sammyhuang/bob-x")]
        no = [("push", "refs/heads/merge-train/50", ""),
              ("push", "refs/heads/develop", ""),
              ("push", "refs/heads/main", ""),
              ("push", "refs/heads/release/beta", ""),
              ("push", "refs/heads/feature/123-thing", ""),
              ("push", "refs/tags/feature/phase2d", ""),
              ("workflow_dispatch", "refs/heads/feature/phase2d-pass-a-card", ""),
              ("schedule", "refs/heads/feature/phase2d-pass-a-card", ""),
              ("pull_request", "refs/pull/2/merge", "merge-train/51"),
              ("pull_request_target", "refs/heads/feature/phase2d-pass-a-card", ""),
              ("merge_group", "refs/heads/feature/phase2d-pass-a-card", ""),
              ("", "refs/heads/feature/phase2d-pass-a-card", ""),
              # Deleting a phase branch is a push too: it never cancels the last tip run.
              ("push", "refs/heads/feature/phase2d-pass-a-card", "", True)]
        for case in yes:
            self.assertTrue(self.cancels(*case), case)
        for case in no:
            self.assertFalse(self.cancels(*case), case)

    def test_push_filter_matches_the_cancelled_refs(self):
        # Pushes run only on these branches; of them only feature/phase[0-9]*
        # is under the push clause, and no other workflow trigger cancels.
        with open(WORKFLOW, encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn('\n    branches: [develop, main, "feature/phase[0-9]*", "feature/open-source-readiness", "release/*", "merge-train/**"]\n', text)
        on = text.split("\non:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertEqual(re.findall(r"\n  ([a-z_]+):", "\n" + on), ["push", "pull_request", "workflow_dispatch"])

    def test_other_workflows_keep_their_own_rule(self):
        # The tip rule is ci.yml's alone; runtime-contract.yml (merge-train
        # pushes and PRs) and the deploy-like workflows are untouched.
        folder = os.path.dirname(WORKFLOW)
        for name in os.listdir(folder):
            if name != "ci.yml" and name.endswith((".yml", ".yaml")):
                with open(os.path.join(folder, name), encoding="utf-8") as fh:
                    self.assertNotIn("refs/heads/feature/phase')) }}", fh.read(), name)

    def test_other_workflows_pin_their_push_filters(self):
        # runtime-contract.yml and windows-cache.yml take the long-lived
        # branches of ci.yml's push runs, with two exceptions: runtime-contract
        # omits release/*, and windows-cache omits merge-train/ batches. A
        # branch added to ci.yml must be added to each.
        folder = os.path.dirname(WORKFLOW)
        with open(os.path.join(folder, "runtime-contract.yml"), encoding="utf-8") as fh:
            rc = fh.read()
        self.assertIn('\n    branches: [develop, main, "feature/phase[0-9]*", "feature/open-source-readiness", "merge-train/**"]\n', rc)
        with open(os.path.join(folder, "windows-cache.yml"), encoding="utf-8") as fh:
            wc = fh.read()
        self.assertIn('\n    branches: [develop, main, "feature/phase[0-9]*", "feature/open-source-readiness", "release/*"]\n', wc)


if __name__ == "__main__":
    unittest.main(verbosity=1)
