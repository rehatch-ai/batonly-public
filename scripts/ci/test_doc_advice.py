#!/usr/bin/env python3
"""Advice the connector gives that a doc repeats: the doc must say the same.

Run: python3 -I scripts/ci/test_doc_advice.py. Standard library only. It
runs in the "release scripts (channels)" job, which runs on pull requests to
develop, main, feature/** or release/* (ci.yml's pull_request branches),
docs-only ones included, except PRs into the phase branch where that job is
skipped for hosted Mac capacity. The doc and the code are compared on any
change to either. A Rust test reading the doc instead would make every edit
of that doc run the Rust legs (changed-crates.py's reads guard).
"""
import os
import re
import unittest

REPO = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
VERSION_RS = "crates/batonly-connector/src/runtime/hermes/version.rs"
BETA_MD = "docs/dev/beta.md"
SETUP_RS = "crates/batonly-connector/src/daemon/setup.rs"
# Where a person is told where a program Batonly runs may be (#1342).
PROGRAM_DOCS = (BETA_MD, "docs/dev/g18-mac-pack.md", "docs/dev/connector.md")


def read(rel):
    with open(os.path.join(REPO, *rel.split("/")), encoding="utf-8") as fh:
        return fh.read()


def rust_str(text, name, rel=VERSION_RS):
    """The value of `pub const NAME: &str = "...";` in `text` (the file
    `rel`), unescaped."""
    m = re.search(r'pub const ' + name + r': &str =\s*"((?:[^"\\]|\\.)*)";', text)
    if m is None:
        raise AssertionError(f"{name} is not a plain string constant in {rel}")
    return re.sub(r'\\(.)', r'\1', m.group(1))


# A TOML table name as a doc writes it: `[runtime]`, `[[agents]]`,
# `[agents.mode3.sandbox]`. A Markdown link (`[connector.md](...)`) is not one.
TABLE = re.compile(r"\[\[?[a-z][a-z0-9_]*(?:\.[a-z0-9_]+)*\]\]?(?!\()")
# A sentence ends at a full stop, question mark or exclamation mark followed by
# a space, or at the end of the line.
SENTENCE = re.compile(r"(?<=[.!?])\s+")


def misplaced(text, section):
    """Sentences of `text` that mention hermes_bin and place it anywhere but
    `section`, as "line: sentence".

    A sentence is flagged when it says "under" something other than
    `section` ("under the agent", "under the model", "under `[[agents]]`"),
    or names any TOML table other than `section`. The limit, on purpose: a
    sentence that mentions hermes_bin is judged whole, so another table named
    in that same sentence for an unrelated setting is flagged too; write that
    setting in a sentence of its own. A sentence that places hermes_bin with
    neither "under" nor a table name is not judged here (the positive test
    requires the advice itself)."""
    bad = []
    under_other = re.compile(r"\bunder\s+(?!`?" + re.escape(section) + r"`?)", re.I)
    for n, line in enumerate(text.splitlines(), 1):
        for s in SENTENCE.split(line):
            if "hermes_bin" not in s:
                continue
            if under_other.search(s) or set(TABLE.findall(s)) - {section}:
                bad.append(f"{n}: {s}")
    return bad


def own_folder(path):
    """None when `path` lies inside one person's own user folder, else why
    not: the rule of version.rs `example_in_own_folder` (#1342)."""
    lower = path.lower().replace("\\", "/")
    for bad in ("/usr/local", "/opt/", "program files", "/tmp/", "/windows/", "/users/shared", "/users/public", "/srv/"):
        if bad in lower:
            return f"names a shared or system folder ({bad})"
    if ".." in lower.split("/") or "." in lower.split("/"):
        return "climbs out of its folder"
    for home in ("/users/", "/home/", "c:/users/"):
        if lower.startswith(home):
            parts = lower[len(home):].split("/")
            if len(parts) < 3 or "" in parts:
                return "is not a folder inside a user folder"
            if parts[0] in ("public", "shared", "default", "all users", "default user"):
                return "is in a shared profile"
            return None
    return "is not in a user folder"


# A `hermes_bin` or `openclaw_bin` value as TOML writes it: double-quoted
# (escapes allowed) or single-quoted (none). In Rust source each `"` and `\`
# is escaped once more; `rust_level` undoes that first.
PROGRAM_LINE = re.compile(r"""\b(hermes_bin|openclaw_bin)\s*=\s*("(?:[^"\\]|\\.)*"|'[^']*')""")


def program_examples(text, rust_level=False):
    """Every (key, path) a `hermes_bin = ...` or `openclaw_bin = ...` in
    `text` gives."""
    if rust_level:
        # A Rust string's `\n` is a line break (else `\nhermes_bin` would read
        # as `nhermes_bin`); then each escaped character stands for itself.
        text = re.sub(r"\\(.)", lambda m: "\n" if m.group(1) == "n" else m.group(1), text)
    out = []
    for m in PROGRAM_LINE.finditer(text):
        v = m.group(2)
        path = re.sub(r"\\(.)", r"\1", v[1:-1]) if v.startswith('"') else v[1:-1]
        out.append((m.group(1), path))
    return out


class ProgramPlaces(unittest.TestCase):
    """#1342: every example of where a program Batonly runs may be (the
    advice, the connector.toml `init` writes, the docs) names a folder
    inside one person's own user folder."""

    def test_the_rule_refuses_shared_and_system_folders(self):
        for p in (
            "/opt/hermes-pinned/bin/hermes",
            "C:\\hermes-pinned\\bin\\hermes.exe",
            "/usr/local/bin/hermes",
            "/usr/local/bin/openclaw",
            "C:\\Users\\Public\\hermes\\hermes.exe",
            "/Users/Shared/hermes/bin/hermes",
            "C:\\Program Files\\Hermes\\hermes.exe",
            "/home/alex/../bob/hermes/bin/hermes",
            "/opt/homebrew/bin/hermes",
            "/Users/alex/hermes",
        ):
            self.assertIsNotNone(own_folder(p), p)
        for p in ("/Users/alex/hermes-pinned/bin/hermes", "C:\\Users\\alex\\hermes-pinned\\bin\\hermes.exe", "/home/alex/.npm-global/bin/openclaw"):
            self.assertIsNone(own_folder(p), p)

    def test_the_old_texts_are_caught(self):
        old = (
            'For example, on a Mac: `hermes_bin = "/opt/hermes-pinned/bin/hermes"`; '
            "on Windows: `hermes_bin = 'C:\\hermes-pinned\\bin\\hermes.exe'`"
        )
        self.assertEqual([own_folder(p) is None for _, p in program_examples(old)], [False, False])
        old_setup = 'TemplateRuntime::Hermes => "kind = \\"hermes\\"\\n# hermes_bin = \\"/usr/local/bin/hermes\\"\\n'
        self.assertEqual([p for _, p in program_examples(old_setup, rust_level=True)], ["/usr/local/bin/hermes"])
        # Switched on, right after a line break in the Rust string.
        on = 'kind = \\"hermes\\"\\nhermes_bin = \\"/usr/local/bin/hermes\\"\\n'
        self.assertEqual([p for _, p in program_examples(on, rust_level=True)], ["/usr/local/bin/hermes"])
        old_contract = "BATONLY_CONTRACT_OPENCLAW=/tmp/rt/openclaw cargo test\ninstall-openclaw.sh pinned /tmp/rt/openclaw "
        self.assertEqual(len(re.findall(r"BATONLY_CONTRACT_(?:HERMES|OPENCLAW)=(\S+?)[`)\s]", old_contract)), 1)
        self.assertIsNotNone(own_folder("/tmp/rt/openclaw/bin/program"))
        self.assertIsNotNone(own_folder("/usr/local/bin/hermes"))

    def test_the_docs_suggest_only_a_users_own_folder(self):
        seen = 0
        for rel in PROGRAM_DOCS:
            text = read(rel)
            for key, path in program_examples(text):
                seen += 1
                self.assertIsNone(own_folder(path), f"{rel}: {key} = {path} {own_folder(path)}")
            # Where the install scripts are told to put a runtime, and where
            # the contract tests are pointed at it.
            places = re.findall(r"install-(?:hermes|openclaw)\.sh pinned (\S+?)[`)\s]", text)
            places += re.findall(r"BATONLY_CONTRACT_(?:HERMES|OPENCLAW)=(\S+?)[`)\s]", text)
            for prefix in places:
                seen += 1
                home = prefix.replace("~/", "/Users/alex/", 1) if prefix.startswith("~/") else prefix
                self.assertIsNone(own_folder(home + "/bin/program"), f"{rel}: {prefix}")
        # The guard reads something: beta.md and connector.md give examples.
        self.assertGreaterEqual(seen, 4)

    def test_the_code_suggests_only_a_users_own_folder(self):
        for rel, names in (
            (VERSION_RS, ("HERMES_BIN_EXAMPLE_MAC", "HERMES_BIN_EXAMPLE_LINUX", "HERMES_BIN_EXAMPLE_WINDOWS", "HERMES_BIN_EXAMPLE_WINDOWS_APOSTROPHE")),
            (SETUP_RS, ("OPENCLAW_BIN_EXAMPLE_MAC", "OPENCLAW_BIN_EXAMPLE_LINUX", "OPENCLAW_BIN_EXAMPLE_WINDOWS")),
        ):
            src = read(rel)
            for n in names:
                ((key, path),) = program_examples(rust_str(src, n, rel))
                self.assertIsNone(own_folder(path), f"{rel} {n}: {path} {own_folder(path)}")
        # No other `*_bin = "..."` literal in what `init` writes names a
        # place (version.rs's tests hold deliberately broken lines, so only
        # its named examples above are read).
        for key, path in program_examples(read(SETUP_RS), rust_level=True):
            self.assertIsNone(own_folder(path), f"{SETUP_RS}: {key} = {path} {own_folder(path)}")


class TrustRelease(unittest.TestCase):
    """#1342: the beta notes announce the release that stops sharing a Hermes
    others may change, and it is the one the code names
    (`GREY_REFUSED_FROM` in program_trust.rs); the app's own lines take it
    from Rust and never type it twice."""

    def test_the_beta_notes_name_the_release_the_code_refuses_from(self):
        src = read("crates/batonly-connector/src/runtime/program_trust.rs")
        since = rust_str(src, "GREY_REFUSED_FROM", "crates/batonly-connector/src/runtime/program_trust.rs")
        self.assertRegex(since, r"^[0-9]+\.[0-9]+\.[0-9]+$")
        notes = read(BETA_MD)
        self.assertIn(f"Batonly {since}", notes, f"{BETA_MD} does not announce {since}")
        self.assertIn("workshop issue 1359", notes)
        for other in re.findall(r"until Batonly ([0-9]+\.[0-9]+\.[0-9]+)", notes):
            self.assertEqual(other, since)
        app = read("apps/desktop/src/lib/hermesPick.ts")
        self.assertNotIn(since, app, "the app's texts take the release from Rust")


class HermesBinAdvice(unittest.TestCase):
    """#1312: the beta notes tell people where `hermes_bin` goes, as the
    refusal and `connector doctor` do (version.rs HERMES_BIN_ADVICE and its
    example lines, which a Rust test parses with the real config
    loader)."""

    def setUp(self):
        src = read(VERSION_RS)
        self.advice = rust_str(src, "HERMES_BIN_ADVICE")
        self.section = rust_str(src, "HERMES_BIN_SECTION")
        self.examples = [rust_str(src, n) for n in ("HERMES_BIN_EXAMPLE_MAC", "HERMES_BIN_EXAMPLE_LINUX", "HERMES_BIN_EXAMPLE_WINDOWS", "HERMES_BIN_EXAMPLE_WINDOWS_APOSTROPHE")]
        self.notes = read(BETA_MD)

    def test_the_beta_notes_give_the_connectors_advice(self):
        m = re.fullmatch(
            r"set (hermes_bin) under (\[\w+\]) in (connector\.toml) to the full path of that (hermes)",
            self.advice,
        )
        self.assertIsNotNone(m, f"HERMES_BIN_ADVICE changed shape: {self.advice!r}")
        key, section, file, program = m.groups()
        self.assertEqual(section, self.section)
        want = f"set `{key}` under `{section}` in `{file}` to the full path of that `{program}`"
        self.assertIn(want, self.notes, f"{BETA_MD} no longer says: {want}")
        for example in self.examples:
            self.assertIn(f"`{example}`", self.notes, f"{BETA_MD} no longer shows the example {example}")

    def test_the_beta_notes_put_hermes_bin_under_runtime_only(self):
        self.assertEqual(misplaced(self.notes, self.section), [])

    def test_any_other_placement_is_caught(self):
        good = (
            "set `hermes_bin` under `[runtime]` in `connector.toml` to the full path, see [connector.md](connector.md). "
            "Mode 3 needs `[agents.mode3.sandbox]`."
        )
        self.assertEqual(misplaced(good, "[runtime]"), [])
        for wrong in [
            "set `hermes_bin` under the agent in `connector.toml`",
            "set `hermes_bin` under the model in `connector.toml`",
            "set hermes_bin under [runtime.model]",
            "set `hermes_bin` under `[[agents]]`",
            "set `hermes_bin` under `[agents]`",
            "set `hermes_bin` in `[hermes]` in connector.toml",
            "set hermes_bin under `[runtime]` or `[sharing]`",
        ]:
            self.assertEqual(len(misplaced(wrong, "[runtime]")), 1, wrong)
        # The stated limit: an unrelated table in the same sentence is flagged.
        self.assertEqual(len(misplaced("set `hermes_bin` under `[runtime]` and `[sharing] x = 1`", "[runtime]")), 1)

    def test_the_beta_notes_say_where_hermes_should_be(self):
        place = rust_str(read(VERSION_RS), "HERMES_BIN_PLACE")
        prefix = "put that Hermes in "
        self.assertTrue(place.startswith(prefix), f"HERMES_BIN_PLACE changed shape: {place!r}")
        self.assertIn(place[len(prefix):], self.notes, f"{BETA_MD} no longer says: {place}")

    def test_no_shared_folder_is_suggested_for_hermes(self):
        """#1342: a folder made directly under C:\\ lets every signed-in user
        change it, and /opt needs an administrator: the notes and the Mac
        pack suggest a folder inside the person's own user folder only."""
        for rel in (BETA_MD, "docs/dev/g18-mac-pack.md"):
            text = read(rel)
            for shared in ("/opt/hermes", "C:\\hermes", "pinned <folder>"):
                self.assertNotIn(shared, text, f"{rel} suggests {shared}")

    def test_the_constant_reader_unescapes(self):
        self.assertEqual(rust_str('pub const X: &str =\n    "a \\"b\\" c";', "X"), 'a "b" c')
        self.assertEqual(rust_str('pub const X: &str = "C:\\\\x";', "X"), "C:\\x")


if __name__ == "__main__":
    unittest.main()
