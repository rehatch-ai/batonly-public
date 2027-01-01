#!/usr/bin/env python3
"""Downloads in ci.yml give up a stalled try and finish in time (#1370).

Run: python3 -I scripts/ci/test_ci_downloads.py. Standard library only. It
runs in the "release scripts (channels)" job, which checks pull requests
except PRs into the phase branch (skipped there for hosted Mac capacity).
It only reads ci.yml and scripts/ci/download.sh; how the script behaves was
tried by hand against a slow local server (the pull request for #1370 has
the log).

- No curl is left in ci.yml: every download goes through download.sh, with
  an https URL and a limit in which a steady 100 KB/s brings the file with
  15% to spare, and which leaves at least half of the job's time limit for
  the rest of the job.
- The next command after each download is the checksum check of the same
  file, against a sum pinned in ci.yml, before anything unpacks or runs it.
- download.sh keeps its options (and set -uo pipefail): the 100 KB/s for 30 s stall limit, the
  connect timeout, -f, resume (-C -), https only, each try limited to what is
  left, and none of curl's own --retry options.
- setup-node in `desktop UI` and `friend page` has two tries: the same action, pin and inputs;
  the first with a step limit and continue-on-error, the second only when the
  first did not succeed and without continue-on-error, so the job fails when
  both fail.
"""
import os
import re
import shlex
import unittest

REPO = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
CI = os.path.join(REPO, ".github", "workflows", "ci.yml")
SCRIPT = os.path.join(REPO, "scripts", "ci", "download.sh")
# curl as a command: at the start, or after a space, ; | & ( " ' or $.
CURL = re.compile(r"""(^|[\s;|&("'$])(curl(\.exe)?)\s""")
# A download: the script, its URL, the output file and the limit in seconds.
DOWNLOAD = re.compile(r"""scripts/ci/download\.sh"?\s+(?:\\\s+)?(\S+)\s+(\S+)\s+(\d+)\s*$""")
# minisign twice, versitygw (the msb downloads moved to the ops repo with the live jobs). A new download must be looked at here.
DOWNLOAD_COUNT = 3
SPEED = 100000  # bytes per second, the script's --speed-limit
# The whole checksum line, nothing before or after it: echo "SUM  FILE" into
# shasum -a 256 -c - or sha256sum -c -.
CHECK = re.compile(r'^echo "(\S+)  (\S+)" \| (?:shasum -a 256|sha256sum) -c -$')
HEX64 = re.compile(r"^[0-9a-f]{64}$")
# The largest file each download may fetch, in bytes (the pinned releases).
SIZES = {
    "microsandbox": 32626486,
    "versitygw": 34047989,
    "minisign": 271043,
}
# Options the script's curl must have, as it writes them.
SCRIPT_OPTIONS = ("-q -fL", "--proto '=https'", "--proto-redir '=https'", "--connect-timeout 30",
                  f"--speed-limit {SPEED}", "--speed-time 30", '--max-time "$left"', "-C -")


def read_ci():
    with open(CI, encoding="utf-8") as fh:
        return fh.read()


def jobs(text):
    """{job id: its lines}, for the jobs under `jobs:`."""
    out, name = {}, None
    in_jobs = False
    for line in text.splitlines():
        if line == "jobs:":
            in_jobs = True
            continue
        if not in_jobs:
            continue
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if m:
            name = m.group(1)
            out[name] = []
        elif name is not None:
            out[name].append(line)
    return out


def job_timeout(lines):
    for line in lines:
        m = re.match(r"^    timeout-minutes:\s*(\d+)\s*$", line)
        if m:
            return int(m.group(1))
    raise AssertionError("job has no plain timeout-minutes")


def curl_commands(lines):
    """Every curl command in these lines (comments left out, continuation
    lines joined), as an argument list."""
    cmds, buf = [], None
    for line in lines:
        s = line.strip()
        if s.startswith("#"):
            continue
        if buf is not None:
            buf += " " + s
        elif CURL.search(s):
            buf = s[CURL.search(s).start(2):]
        else:
            continue
        if buf.endswith("\\"):
            buf = buf[:-1]
            continue
        cmds.append(shlex.split(buf))
        buf = None
    return cmds


def downloads(lines):
    """Every download.sh call in these lines (comments left out, continuation
    lines joined), as (url, output, seconds, index of its last line)."""
    out, buf = [], None
    for i, line in enumerate(lines):
        t = line.strip()
        if t.startswith("#"):
            continue
        if buf is not None:
            buf += " " + t
        elif "scripts/ci/download.sh" in t:
            buf = t
        else:
            continue
        if buf.endswith("\\"):
            buf = buf[:-1]
            continue
        m = DOWNLOAD.search(buf)
        if m is None:
            raise AssertionError(f"download.sh call not in the form URL OUTPUT SECONDS: {buf}")
        out.append((m.group(1).strip('"'), m.group(2).strip('"'), int(m.group(3)), i))
        buf = None
    return out


def steps(lines):
    """The job's steps, each as its list of lines."""
    out, cur, in_steps = [], None, False
    for line in lines:
        if line == "    steps:":
            in_steps = True
            continue
        if not in_steps:
            continue
        if line.startswith("      - "):
            cur = [line.replace("      - ", "        ", 1)]
            out.append(cur)
        elif cur is not None and (line.startswith("        ") or not line.strip()):
            cur.append(line)
        elif line.strip() and not line.startswith("      #"):
            break
    return out


def keys(step):
    """A step's own keys (`uses`, `if`, ...) and its `with` inputs, comments
    left out."""
    own, with_, in_with = {}, {}, False
    for line in step:
        if not line.strip() or line.strip().startswith("#"):
            continue
        m = re.match(r"^        ([a-z-]+):\s*(.*)$", line)
        if m:
            in_with = m.group(1) == "with"
            own[m.group(1)] = m.group(2)
            continue
        m = re.match(r"^          ([a-z-]+):\s*(.*)$", line)
        if m and in_with:
            with_[m.group(1)] = m.group(2)
    return own, with_


class Downloads(unittest.TestCase):
    def test_no_curl_is_left_in_ci_yml(self):
        for name, lines in jobs(read_ci()).items():
            self.assertEqual(curl_commands(lines), [], f"{name}: download through scripts/ci/download.sh")

    def test_every_download_fits_its_limit_and_its_job(self):
        found = 0
        for name, lines in jobs(read_ci()).items():
            for url, output, seconds, _ in downloads(lines):
                found += 1
                with self.subTest(job=name, url=url):
                    self.assertTrue(url.startswith(("https://", "${base}/")), url)
                    size = [v for k, v in SIZES.items() if k in url]
                    self.assertEqual(len(size), 1, f"{name}: no known size for {url}")
                    # A steady 100 KB/s brings the file within the limit, with 15% to spare.
                    self.assertGreaterEqual(seconds, size[0] / SPEED * 1.15, f"{name}: {url}")
                    self.assertLessEqual(seconds, job_timeout(lines) * 60 // 2,
                                         f"{name}: {seconds} s is more than half the job's limit")
        self.assertEqual(found, DOWNLOAD_COUNT, "a download was added or removed: check it here")

    def test_every_download_is_checked_against_a_pinned_sum_at_once(self):
        """The next command after each download.sh call checks the same file
        against a sum pinned in ci.yml, with only comments and blank lines in
        between, so nothing unpacks or runs the file before that check."""
        for name, lines in jobs(read_ci()).items():
            for url, output, _, end in downloads(lines):
                with self.subTest(job=name, url=url):
                    after = [l.strip() for l in lines[end + 1:]]
                    nxt = next((l for l in after if l and not l.startswith("#")), "")
                    m = CHECK.match(nxt)
                    self.assertIsNotNone(m, f"{name}: after downloading {output}, the next command is {nxt!r}")
                    pinned, checked = m.groups()
                    self.assertEqual(checked, output, f"{name}: the check is not of the downloaded file")
                    var = re.fullmatch(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?", pinned)
                    if var is None:
                        self.assertRegex(pinned, HEX64, f"{name}: the sum is not 64 hex characters")
                    else:
                        sets = re.findall(r"(?:^|[\s;])" + var.group(1) + r"=(\S*?)(?=[\s;]|$)", "\n".join(
                            l for l in lines if not l.strip().startswith("#")), re.M)
                        self.assertTrue(sets, f"{name}: {var.group(1)} is never set in this job")
                        for v in sets:
                            self.assertRegex(v, HEX64, f"{name}: {var.group(1)} is set to {v!r}, not a pinned sum")

    def test_the_script_keeps_its_options(self):
        with open(SCRIPT, encoding="utf-8") as fh:
            text = fh.read()
        code = "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))
        flat = " ".join(code.replace("\\\n", " ").split())
        for opt in SCRIPT_OPTIONS:
            self.assertIn(opt, flat)
        for opt in ("--retry", "--insecure", " -k "):
            self.assertNotIn(opt, flat)
        self.assertIn('rm -f -- "$out" while', flat, "an old output file is removed before the first try")
        self.assertEqual(flat.count("$(curl "), 1, "one curl call")
        self.assertIn("\nset -uo pipefail\n", text, "the script keeps set -uo pipefail")


class SetupNode(unittest.TestCase):
    def test_desktop_ui_tries_setup_node_twice_and_fails_when_both_fail(self):
        self.check_two_tries("desktop-ui")

    def test_friend_page_tries_setup_node_twice_and_fails_when_both_fail(self):
        self.check_two_tries("friend-page")

    def check_two_tries(self, job):
        lines = jobs(read_ci())[job]
        parsed = [keys(s) for s in steps(lines)]
        at = [i for i, (own, _) in enumerate(parsed) if own.get("uses", "").startswith("actions/setup-node@")]
        self.assertEqual(len(at), 2, "two setup-node tries")
        self.assertEqual(at[1], at[0] + 1, "the second try comes right after the first")
        (first, first_with), (second, second_with) = parsed[at[0]], parsed[at[1]]
        self.assertEqual(first["uses"], second["uses"], "same action, same pin")
        self.assertRegex(first["uses"], r"^actions/setup-node@[0-9a-f]{40}\b")
        self.assertEqual(first_with, second_with, "same inputs")
        self.assertRegex(first_with.get("node-version", ""), r'^"\d+\.\d+\.\d+"$')
        self.assertEqual(first.get("continue-on-error"), "true")
        self.assertIn("id", first)
        self.assertEqual(first.get("if"), None, "the first try always runs")
        self.assertEqual(second.get("if"), f"steps.{first['id']}.outcome != 'success'")
        text = "\n".join(lines)
        version = first_with["node-version"].strip('"')
        self.assertNotIn("PLACEHOLDER", text)
        self.assertNotIn("continue-on-error", second, "the job must fail when the second try fails")
        t1, t2 = (int(x["timeout-minutes"]) for x in (first, second))
        # Both tries, and the rest of the job: 3.2 min with a slow checkout
        # (the job's comment), rounded up.
        self.assertGreaterEqual(job_timeout(lines), t1 + t2 + 4)
        # The next step checks that the pinned Node is the one on PATH.
        self.assertEqual(parsed[at[1] + 1][0].get("run"), f'test "$(node --version)" = "v{version}"')


if __name__ == "__main__":
    unittest.main(verbosity=2)
