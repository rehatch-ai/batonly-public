#!/usr/bin/env python3
"""Are the phase tip's full test legs green? One line per leg, and an exit code.

The legs are `clippy + test (macos-x64)`, `clippy + test (windows-latest)`,
`clippy + test (ubuntu-latest)`, `clippy + test (macos-arm64)`, `desktop UI` and `merge gate`.
Pull requests into a phase branch run only the quick jobs (clippy, no tests),
so the tip's push run (and a merge-train/ batch's) is where the tests first run.

    python3 scripts/ci/tip-status.py feature/phase2d-pass-a-card [--repo OWNER/NAME]

Since 14 Dec 2026 the full Windows leg (tests included) runs on the push run
of a phase tip and of a merge-train/ batch, but not on a pull request into a
phase branch (that runs a compile-and-lint job only, `clippy (windows-latest,
quick)`). So a Windows-only test failure shows up on the tip (or a batch)
first, and the tip's run is checked here for both legs. A tip run whose Windows
job was skipped (nothing built on Windows changed, or the runner variable was
unset) is reported NOT DUE and counts as green for that leg.

Read-only: it asks GitHub through `gh api` (the caller's own sign-in) and
changes nothing. Since 14 Dec 2026 the Intel leg runs only on the push run of
a long-lived branch's tip (after a merge), never on a pull request into a
phase branch or on a merge-train/ batch, so the tip's run is the only Intel
check a change gets. Nothing in CI blocks a merge when that run is red, and no
later merge gate can see the tip. The block is the steerer's manual run of this
script before every train and every single-PR merge; only exit 0 lets it go
(docs/dev/ci-runners.md, "Checking the tip before a train"):

    exit 0  GREEN    every leg passed on the branch's current tip commit
                     (or the Windows or desktop UI leg was not due on it)
    exit 1  RED      the newest finished run of a leg failed: no merge
                     until a later tip run of it passes
    exit 2  PENDING  the tip's own run of a leg has not finished; the line
                     names the newest finished result, if any
    exit 3           gh failed or answered something unexpected
    exit 4  NO RESULT the tip's run finished without a leg (for example
                     `changes` failed): re-run it; no merge meanwhile

With two legs the worst wins: 3, then 1, then 4, then 2, then 0.

A run that a newer push replaced while it waited says nothing about the code
and is passed over, as is a leg that shows `cancelled` in a cancelled run.
Since 15 Dec 2026 a newer push to a phase branch cancels the older tip's
RUNNING run too (`concurrency` in ci.yml), and in such a run `merge gate` and
`clippy + test (ubuntu-latest)` (both `if: always()`) still run and end in
`failure`: for those two legs an older commit's cancelled or unfinished run is
passed over. A leg that had already finished in it (a real `failure` of the
Windows leg, say) still counts. Only the last tip is proven: a cancelled tip's
legs, `clippy + test (macos-x64)` included, never finish. A leg that GitHub reports as `cancelled` in a run that
was not itself cancelled hit its time limit (a timeout shows as `cancelled`):
that is RED. Standard library only (Python 3.9+).
"""
import argparse
import json
import subprocess
import sys

JOB = "clippy + test (macos-x64)"
WINDOWS_JOB = "clippy + test (windows-latest)"
# The legs checked, in the order printed. Since the phase PR speed trial
# (14 Dec 2026) a pull request into a phase branch runs only clippy, so the
# tip's push run is the first place the tests run on Linux, macOS and Windows:
# the Intel leg, the full Windows leg, `clippy + test (ubuntu-latest)`,
# `clippy + test (macos-arm64)` and the run's `merge gate` (which also holds
# the browsers, relay, blob and release-profile jobs), and `desktop UI` (which
# since the speed trial runs on the tip and on batches, not on phase PRs). The
# Windows and desktop UI legs may be skipped by their own `if` on a tip (not
# due: nothing they cover changed); the others never are.
LINUX_JOB = "clippy + test (ubuntu-latest)"
MACOS_ARM_JOB = "clippy + test (macos-arm64)"
UI_JOB = "desktop UI"
GATE_JOB = "merge gate"
# The legs that are `if: always()` summary jobs in ci.yml: in a cancelled run
# they still run, and fail, because the jobs they sum up were cancelled.
ALWAYS_JOBS = (LINUX_JOB, GATE_JOB)
LEGS = ((JOB, False), (WINDOWS_JOB, True), (LINUX_JOB, False), (MACOS_ARM_JOB, False), (UI_JOB, True), (GATE_JOB, False))
# Worst first, for combining the legs' exit codes.
SEVERITY = (3, 1, 4, 2, 0)
# How many of the branch's newest CI push runs to look through.
RUNS = 10
# Conclusions that are a verdict on the code; anything else (cancelled,
# skipped, neutral, stale, or not finished) is passed over.
VERDICTS = {"success", "failure", "timed_out"}


def gh_json(path):
    out = subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60)
    if out.returncode != 0:
        raise RuntimeError(f"gh api {path}: {out.stderr.strip()[:300]}")
    return json.loads(out.stdout)


def find_job(jobs, name):
    """The job called `name` among a run's jobs, or None."""
    for job in jobs:
        if isinstance(job, dict) and job.get("name") == name:
            return job
    return None


def intel_job(jobs):
    """The Intel leg among a run's jobs, or None."""
    return find_job(jobs, JOB)


def windows_job(jobs):
    """The full Windows leg among a run's jobs, or None."""
    return find_job(jobs, WINDOWS_JOB)


def _not_due(name, short, url):
    return (f"NOT DUE: {name} was skipped on the tip {short} (its own `if`: nothing it covers "
            f"changed, or the runner is not set), and no earlier tip run of it failed. {url}").rstrip()


def verdict(tip, runs, name=JOB, skip_ok=False):
    """tip: the branch's head sha. runs: newest first, each a dict with
    `sha`, `url`, `status` and `conclusion` (the run's own) and `job` (the
    leg's job dict, or None when the run has none) and `changes_ok` (the
    run's `changes` job passed). `name` is the leg's job
    name; `skip_ok` means a finished, skipped job on the tip itself is not an
    error (the leg was not due). Returns (exit code, line)."""
    short = tip[:12]
    tip_pending = False
    skipped_tip = None
    for run in runs:
        job = run.get("job")
        run_done = run.get("status") == "completed"
        run_cancelled = run.get("conclusion") == "cancelled"
        if name in ALWAYS_JOBS and run.get("sha") != tip and (run_cancelled or not run_done):
            # An older tip's run that was cancelled, or that is still going
            # (the newer push is cancelling it): its `if: always()` summary
            # job ran anyway and failed because the legs it sums up were
            # cancelled. That says nothing about the code. A leg that had
            # already finished in such a run still counts.
            continue
        if not job:
            if run.get("sha") == tip:
                if run_done and not run_cancelled:
                    return 4, (f"NO RESULT: the tip {short}'s run finished without {name}: "
                               f"re-run it; no merge meanwhile. {run.get('url', '')}").rstrip()
                tip_pending = tip_pending or not run_done
            continue
        status, conclusion = job.get("status"), job.get("conclusion")
        if status != "completed":
            if run.get("sha") == tip:
                tip_pending = True
            continue
        if skip_ok and conclusion == "skipped" and run.get("sha") == tip and run_done and not run_cancelled:
            if not run.get("changes_ok"):
                # Skipped because `changes` did not pass: that says nothing about the code.
                return 4, (f"NO RESULT: the tip {short}'s run skipped {name} because `changes` did not pass: "
                           f"re-run it; no merge meanwhile. {run.get('url', '')}").rstrip()
            # Its own `if` skipped it on this tip. An earlier tip's red still stands, so keep looking.
            skipped_tip = run.get("url", "")
            continue
        if conclusion == "cancelled" and run_done and not run_cancelled:
            conclusion = "timed_out"
        if conclusion not in VERDICTS:
            continue
        sha = str(run.get("sha", ""))[:12]
        where = "the tip" if run.get("sha") == tip else f"{sha} (the tip is {short})"
        if conclusion != "success":
            return 1, f"RED: {name} {conclusion} on {where}: no merge until a tip run passes. {run.get('url', '')}".rstrip()
        if run.get("sha") == tip:
            return 0, f"GREEN: {name} passed on the tip {short}. {run.get('url', '')}".rstrip()
        if skipped_tip is not None:
            return 0, _not_due(name, short, skipped_tip)
        state = "queued or running" if tip_pending else "not started"
        return 2, f"PENDING: the tip {short} has no finished {name} yet ({state}); the newest finished run passed on {sha}"
    if skipped_tip is not None:
        return 0, _not_due(name, short, skipped_tip)
    state = "queued or running" if tip_pending else "not started"
    return 2, f"PENDING: the tip {short} has no finished {name} yet ({state}); no finished run in the last {RUNS} pushes"


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("branch")
    ap.add_argument("--repo", default="rehatch-ai/batonly-public")
    args = ap.parse_args(argv)
    try:
        tip = gh_json(f"repos/{args.repo}/commits/{args.branch}")["sha"]
        listing = gh_json(f"repos/{args.repo}/actions/workflows/ci.yml/runs"
                          f"?branch={args.branch}&event=push&per_page={RUNS}")
        runs = []
        for r in listing["workflow_runs"]:
            jobs = gh_json(f"repos/{args.repo}/actions/runs/{int(r['id'])}/jobs?per_page=100")["jobs"]
            runs.append({"sha": r["head_sha"], "url": r.get("html_url", ""), "status": r.get("status"),
                         "conclusion": r.get("conclusion"), "jobs": jobs})
            if all(verdict_for(tip, runs, leg, skip)[0] != 2 for leg, skip in LEGS):
                break
    except (RuntimeError, KeyError, TypeError, ValueError, OSError, subprocess.TimeoutExpired) as e:
        print(f"tip-status: {e}", file=sys.stderr)
        return 3
    codes = []
    for leg, skip in LEGS:
        code, line = verdict_for(tip, runs, leg, skip)
        codes.append(code)
        print(f"{args.branch}: {line}")
    return worst(codes)


def verdict_for(tip, runs, name, skip_ok):
    """verdict() for one leg, over runs that carry their whole job list."""
    per_leg = []
    for r in runs:
        changes = find_job(r.get("jobs", []), "changes")
        per_leg.append(dict(r, job=find_job(r.get("jobs", []), name),
                            changes_ok=bool(changes) and changes.get("conclusion") == "success"))
    return verdict(tip, per_leg, name, skip_ok)


def worst(codes):
    """The most urgent exit code among the legs' (SEVERITY, worst first)."""
    for c in SEVERITY:
        if c in codes:
            return c
    return 3


if __name__ == "__main__":
    sys.exit(main())
