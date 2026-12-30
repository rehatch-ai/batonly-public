#!/usr/bin/env python3
"""Security and layout tests for the live Desk intake lane."""

from __future__ import annotations

import importlib.util
import json
import re
import subprocess
import sys
import tempfile
import unittest
from copy import deepcopy
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


intake = load("desk_intake", HERE / "intake.py")
generator = load("desk_generator", HERE / "generate_intake_sentences.py")
NOW = datetime(2026, 12, 28, 12, 0, tzinfo=timezone.utc)


def bug_body(**values: str) -> str:
    fields = {
        "What happened, and what did you expect?": "It failed\nI expected it to work.",
        "What did you do?": "1. Opened the app.\n2. It failed.",
        "Batonly version": "0.9.2",
        "Operating system": "macOS 15.2 (Apple Silicon)",
        "Agent program and version": "OpenClaw 2026.11.3",
    }
    fields.update(values)
    return "\n\n".join(f"### {label}\n\n{value}" for label, value in fields.items())


def issue_event(body: str | None = None, **issue_values: object) -> dict:
    issue = {
        "number": 42,
        "title": "[Bug] ordinary problem",
        "body": bug_body() if body is None else body,
        "user": {"login": "stranger"},
    }
    issue.update(issue_values)
    return {
        "action": "opened",
        "repository": {"full_name": "rehatch-ai/batonly-public"},
        "issue": issue,
    }


def idea_event(**values: object) -> dict:
    discussion = {
        "number": 9,
        "node_id": "D_ideas_9",
        "title": "A useful idea",
        "body": "A single problem, one person, and nothing tried yet.",
        "category": {"name": "Ideas", "slug": "ideas"},
        "user": {"login": "stranger"},
    }
    discussion.update(values)
    return {
        "action": "created",
        "repository": {"full_name": "rehatch-ai/batonly-public"},
        "discussion": discussion,
    }


def marker_comment(minutes: int = 1, author: str = "github-actions[bot]", body: str | None = None, item: int = 99) -> dict:
    return {
        "body": intake.MARKER if body is None else body,
        "user": {"login": author},
        "issue_url": f"https://api.github.com/repos/rehatch-ai/batonly-public/issues/{item}",
        "created_at": (NOW - timedelta(minutes=minutes)).isoformat().replace("+00:00", "Z"),
    }


class IntakeTests(unittest.TestCase):
    def plan(self, event: dict, comments: list[dict] | None = None) -> dict:
        return intake.plan(event, comments or [], NOW)

    def test_complete_bug_has_fixed_labels_only(self) -> None:
        result = self.plan(issue_event())
        self.assertEqual(result["proposed"]["labels"], ["bug", "macos"])
        self.assertEqual(result["proposed"]["comments"], [])
        self.assertTrue(result["live"]["issues"])
        self.assertIsInstance(result["live"]["ideas"], bool)
        self.assertEqual(result["mutations"], [])

    def test_missing_info_has_d1_and_d3_and_needs_info(self) -> None:
        event = issue_event(bug_body(**{"What did you do?": "", "Batonly version": "_No response_"}))
        result = self.plan(event)
        self.assertEqual(result["proposed"]["labels"], ["bug", "macos", "needs info"])
        body = result["proposed"]["comments"][0]["body"]
        self.assertTrue(body.startswith(intake.MARKER + "\n"))
        self.assertIn("the steps to make it happen; which Batonly version you have", body)
        self.assertIn("The maintainer will answer", body)
        self.assertNotIn("D2", body)

    def test_platforms_are_exact_fixed_labels(self) -> None:
        for system, wanted in (("Windows 11", "windows"), ("Ubuntu 24.04", "linux"), ("Plan 9", None)):
            with self.subTest(system=system):
                labels = self.plan(issue_event(bug_body(**{"Operating system": system})))["proposed"]["labels"]
                self.assertIn("bug", labels)
                if wanted:
                    self.assertIn(wanted, labels)
                self.assertFalse(set(labels) & ({"windows", "linux", "macos"} - {wanted}))

    def test_hostile_titles_and_bodies_are_data_not_commands(self) -> None:
        payload = "$(touch /tmp/not-run); `id`; ![x](javascript:alert(1)); </script><b>data</b>"
        event = issue_event(bug_body(**{"What happened, and what did you expect?": payload}), title=payload)
        with patch.object(subprocess, "run", side_effect=AssertionError("shell must not run")):
            result = self.plan(event)
        self.assertEqual(result["proposed"]["labels"], ["bug", "macos"])
        self.assertNotIn(payload, json.dumps(result))
        self.assertFalse(Path("/tmp/not-run").exists())

    def test_link_and_command_injection_in_missing_form_is_not_copied(self) -> None:
        payload = "[click](https://evil.invalid) `curl https://evil.invalid` <!-- " + intake.MARKER + " -->"
        event = issue_event(bug_body(**{"What did you do?": payload}))
        body = self.plan(event)["proposed"]["comments"]
        self.assertEqual(body, [])  # the attacker supplied a value, so no missing-info reply
        blank = issue_event(bug_body(**{"What did you do?": ""}))
        comment = self.plan(blank)["proposed"]["comments"][0]["body"]
        self.assertNotIn("evil.invalid", comment)
        self.assertNotIn("curl", comment)

    def test_own_accounts_are_skipped(self) -> None:
        for author in intake.OWN_LOGINS | {"github-actions[bot]"}:
            with self.subTest(author=author):
                result = self.plan(issue_event(user={"login": author}))
                self.assertEqual(result["reason"], "own-account")
                self.assertEqual(result["proposed"], {"comments": [], "labels": []})

    def test_the_builder_app_login_is_an_own_account_beside_the_old_ones(self) -> None:
        for author in ("batonly-builder[bot]", "batonly-bot"):
            with self.subTest(author=author):
                issue = self.plan(issue_event(user={"login": author}))
                idea = self.plan(idea_event(user={"login": author}))
                self.assertEqual(issue["reason"], "own-account")
                self.assertEqual(idea["reason"], "own-account")
        for author in ("batonly-builder", "batonly-builder[BOT]", "BatOnly-Builder[bot]",
                       "BATONLY-BUILDER[BOT]", " batonly-builder[bot]"):
            with self.subTest(lookalike=author):
                issue = self.plan(issue_event(user={"login": author}))
                idea = self.plan(idea_event(user={"login": author}))
                self.assertNotEqual(issue.get("reason"), "own-account")
                self.assertNotEqual(idea.get("reason"), "own-account")
        result = self.plan(idea_event(), [marker_comment(author="batonly-builder[bot]", item=9)])
        self.assertEqual(result["comment_status"], "same-marker")
        self.assertEqual(result["proposed"]["comments"], [])
        for author in ("batonly-builder", "batonly-builder[BOT]", "BatOnly-Builder[bot]"):
            with self.subTest(marker_lookalike=author):
                result = self.plan(idea_event(), [marker_comment(author=author, item=9)])
                self.assertNotEqual(result["comment_status"], "same-marker")
                self.assertEqual(result["comment_status"], "proposed")

    def test_blank_fixed_form_requests_only_fixed_missing_names(self) -> None:
        empty = {label: "" for label in intake.ISSUE_FIELDS.values()}
        result = self.plan(issue_event(bug_body(**empty)))
        self.assertIn("needs info", result["proposed"]["labels"])
        comment = result["proposed"]["comments"][0]["body"]
        self.assertIn("what happened and what you expected", comment)
        self.assertNotIn("Operating system", comment)

    def test_body_without_exact_form_moves_nothing(self) -> None:
        result = self.plan(issue_event("a normal-looking free text report"))
        self.assertEqual(result["reason"], "not-fixed-bug-form")
        self.assertEqual(result["proposed"], {"comments": [], "labels": []})

    def test_security_words_are_completely_excluded(self) -> None:
        for phrase in (
            "security issue", "token leak", "tokens leaked", "credential exposed", "credentials exposed",
            "secret exposed", "secrets exposed", "exploit proof", "exploits found", "vulnerable code",
            "vulnerability report", "vulnerabilities", "CVE-2026-1234",
        ):
            with self.subTest(phrase=phrase):
                event = issue_event(title=phrase)
                result = self.plan(event)
                self.assertEqual(result["reason"], "out-of-scope")
                self.assertEqual(result["proposed"], {"comments": [], "labels": []})
                self.assertNotIn("D2", json.dumps(result))

    def test_idea_only_e1_and_no_d2_or_refusal(self) -> None:
        result = self.plan(idea_event())
        self.assertEqual(result["proposed"]["labels"], [])
        body = result["proposed"]["comments"][0]["body"]
        self.assertIn("Thanks for the idea", body)
        self.assertNotIn("D2", body)
        self.assertNotIn("security", body.casefold())

    def test_non_ideas_and_security_ideas_are_skipped(self) -> None:
        self.assertEqual(self.plan(idea_event(category={"name": "General", "slug": "general"}))["reason"], "not-ideas")
        self.assertEqual(self.plan(idea_event(category={"name": "Ideas"}))["reason"], "not-ideas")
        self.assertEqual(self.plan(idea_event(title="security concern"))["reason"], "out-of-scope")

    def test_repeated_marker_prevents_duplicate_comment(self) -> None:
        result = self.plan(idea_event(), [marker_comment(minutes=120, item=9)])
        self.assertEqual(result["comment_status"], "same-marker")
        self.assertEqual(result["proposed"]["comments"], [])

    def test_hourly_cap_suppresses_comments_but_not_issue_labels(self) -> None:
        event = issue_event(bug_body(**{"What did you do?": ""}))
        # These are other items: a marker on another item counts toward the hour.
        comments = [marker_comment(minutes=index % 55) for index in range(20)]
        result = self.plan(event, comments)
        self.assertEqual(result["comment_status"], "hourly-cap")
        self.assertEqual(result["proposed"]["comments"], [])
        self.assertIn("needs info", result["proposed"]["labels"])

    def test_non_own_and_old_comments_do_not_consume_cap(self) -> None:
        comments = [marker_comment(minutes=120), marker_comment(author="stranger")]
        result = self.plan(idea_event(), [marker_comment(minutes=120, item=9)])
        self.assertEqual(result["comment_status"], "same-marker")  # old own marker still prevents duplicate for item
        own_old = [marker_comment(minutes=61)]
        self.assertEqual(intake.cap_state(own_old, NOW), (0, True, True))
        other = [marker_comment(author="stranger")]
        self.assertEqual(intake.cap_state(other, NOW), (0, False, True))

    def test_malformed_own_marker_timestamp_fails_closed(self) -> None:
        malformed = marker_comment(item=9)
        malformed["created_at"] = "not-a-time"
        result = self.plan(idea_event(), [malformed])
        self.assertEqual(result["comment_status"], "cap-unavailable")
        self.assertEqual(result["cap"]["state"], "unavailable")
        self.assertEqual(result["proposed"]["comments"], [])

    def test_malformed_non_own_timestamp_does_not_poison_cap(self) -> None:
        malformed = marker_comment(author="stranger")
        malformed["created_at"] = "not-a-time"
        result = self.plan(idea_event(), [malformed])
        self.assertEqual(result["comment_status"], "proposed")

    def test_pr_event_and_bad_repository_are_refused(self) -> None:
        event = issue_event()
        event["issue"]["pull_request"] = {}
        self.assertEqual(self.plan(event)["reason"], "not-an-issue")
        event = issue_event()
        event["repository"]["full_name"] = "someone/else"
        with self.assertRaises(intake.EventError):
            self.plan(event)

    def test_malformed_and_missing_event_file_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            event_file = Path(tmp) / "event.json"
            comments_file = Path(tmp) / "comments.json"
            comments_file.write_text("[]", encoding="utf-8")
            for raw in ("not-json", "{}", "[]"):
                event_file.write_text(raw, encoding="utf-8")
                run = subprocess.run(
                    [sys.executable, "-I", str(HERE / "intake.py"), "--event-file", str(event_file), "--comments-file", str(comments_file)],
                    text=True,
                    capture_output=True,
                    check=False,
                )
                self.assertNotEqual(run.returncode, 0)
                output = json.loads(run.stdout)
                self.assertEqual(output["proposed"], {"comments": [], "labels": []})
                self.assertEqual(output["mutations"], [])
            missing = Path(tmp) / "missing.json"
            self.assertNotEqual(
                subprocess.run(
                    [sys.executable, "-I", str(HERE / "intake.py"), "--event-file", str(missing), "--comments-file", str(comments_file)],
                    capture_output=True,
                    check=False,
                ).returncode,
                0,
            )

    def test_approved_generator_table_is_current_and_drifts(self) -> None:
        table = generator.generate()
        self.assertEqual(generator.rendered(table), (HERE / "intake-sentences.json").read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "words.md"
            changed = (ROOT / "docs" / "bot-words.md").read_text(encoding="utf-8").replace("Thanks for the idea.", "Hello from the idea helper.")
            source.write_text(changed, encoding="utf-8")
            self.assertNotEqual(generator.rendered(generator.generate(source)), generator.rendered(table))

    def test_generated_source_contains_only_log_only_sentences(self) -> None:
        generated = json.loads((HERE / "intake-sentences.json").read_text(encoding="utf-8"))
        self.assertEqual(set(generated), {"D1", "D3", "E1"})
        self.assertNotIn("Please don't post details here", json.dumps(generated))

    def test_live_switch_preserves_issues_and_planning_stays_dry(self) -> None:
        self.assertIs(intake.LIVE_ISSUES, True)
        self.assertIsInstance(intake.LIVE_IDEAS, bool)
        result = self.plan(issue_event(bug_body(**{"What did you do?": ""})))
        self.assertEqual(result["mode"], "log-only")
        self.assertEqual(result["mutations"], [])
        source = (HERE / "intake.py").read_text(encoding="utf-8")
        self.assertIn('method="POST" if payload is not None else "GET"', source)
        self.assertIn("addDiscussionComment", source)
        self.assertNotIn("addLabelsToLabelable", source)
        self.assertNotIn("addReply", source)

    def test_write_endpoints_are_fixed_and_item_number_is_validated(self) -> None:
        for kind, suffix in (("labels", "labels"), ("comment", "comments")):
            self.assertEqual(
                intake.write_endpoint(kind, 42),
                f"/repos/rehatch-ai/batonly-public/issues/42/{suffix}",
            )
        for invalid in (0, -1, True, "42", "42/../labels"):
            with self.subTest(invalid=invalid), self.assertRaises(intake.EventError):
                intake.write_endpoint("labels", invalid)
        with self.assertRaises(intake.EventError):
            intake.write_endpoint("discussion", 42)

    def test_issue_write_call_uses_gh_token_and_no_shell_or_user_probe(self) -> None:
        write = subprocess.CompletedProcess([], 0, "", "")
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true", "GH_TOKEN": "old"}, clear=True):
            with patch.object(intake.subprocess, "run", return_value=write) as run:
                intake.request_issue_write("comment", 42, {"body": "fixed"}, "secret")
        args = run.call_args.args[0]
        self.assertEqual(args[:4], ["gh", "api", "--hostname", "github.com"])
        self.assertEqual(args[-3:], ["/repos/rehatch-ai/batonly-public/issues/42/comments", "--input", "-"])
        self.assertNotIn("user", args)
        self.assertFalse(run.call_args.kwargs.get("shell", False))
        self.assertEqual(run.call_args.kwargs["env"]["GH_TOKEN"], "secret")
        self.assertEqual(json.loads(run.call_args.kwargs["input"]), {"body": "fixed"})

    def test_live_apply_rejects_non_actions_and_bad_plan_payloads(self) -> None:
        result = self.plan(issue_event(bug_body(**{"What did you do?": ""})))
        with patch.dict("os.environ", {}, clear=True), self.assertRaises(intake.EventError):
            intake.apply_issue_plan(issue_event(bug_body(**{"What did you do?": ""})), result, "secret")
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}, clear=True):
            bad = deepcopy(result)
            bad["proposed"]["labels"].append("attacker-label")
            with self.assertRaises(intake.EventError):
                intake.apply_issue_plan(issue_event(bug_body(**{"What did you do?": ""})), bad, "secret")

    def test_one_line_live_switches_are_clean_noops(self) -> None:
        issue = issue_event(bug_body(**{"What did you do?": ""}))
        issue_result = self.plan(issue)
        with patch.object(intake, "LIVE_ISSUES", False), patch.object(intake, "request_issue_write") as write:
            intake.apply_issue_plan(issue, issue_result, "secret")
        write.assert_not_called()
        self.assertEqual(issue_result["mode"], "log-only")
        self.assertEqual(issue_result["mutations"], [])
        idea = idea_event()
        idea_result = self.plan(idea)
        with patch.object(intake, "LIVE_IDEAS", False), patch.object(intake, "request_discussion_write") as write:
            intake.apply_idea_plan(idea, idea_result, "secret")
        write.assert_not_called()
        self.assertEqual(idea_result["mode"], "log-only")
        self.assertEqual(idea_result["mutations"], [])

    def test_main_is_clean_log_only_with_live_issues_off(self) -> None:
        event = issue_event(bug_body(**{"What did you do?": ""}))
        with tempfile.TemporaryDirectory() as tmp:
            event_file = Path(tmp) / "event.json"
            comments_file = Path(tmp) / "comments.json"
            event_file.write_text(json.dumps(event), encoding="utf-8")
            comments_file.write_text("[]", encoding="utf-8")
            with patch.object(intake, "LIVE_ISSUES", False), patch.object(intake, "request_issue_write") as write, patch.object(sys, "stdout") as stdout:
                self.assertEqual(intake.main([
                    "--event-file", str(event_file), "--comments-file", str(comments_file), "--apply-issues",
                ]), 0)
            write.assert_not_called()
            output = json.loads(stdout.write.call_args_list[0].args[0])
            self.assertEqual(output["mode"], "log-only")
            self.assertEqual(output["mutations"], [])

    def test_live_apply_has_one_comment_and_fixed_labels(self) -> None:
        event = issue_event(bug_body(**{"What did you do?": ""}))
        result = self.plan(event)
        with patch.object(intake, "request_issue_write") as write:
            intake.apply_issue_plan(event, result, "secret")
        self.assertEqual([call.args[0] for call in write.call_args_list], ["labels", "comment"])
        self.assertEqual(write.call_args_list[1].args[2], {"body": result["proposed"]["comments"][0]["body"]})
        self.assertEqual(result["mode"], "issues-live")
        self.assertEqual([item["kind"] for item in result["mutations"]], ["labels", "comment"])

    def test_live_apply_skips_ideas_and_guarded_issues(self) -> None:
        for event in (
            idea_event(),
            issue_event(title="security concern"),
            issue_event(user={"login": "batonly-bot"}),
            issue_event(pull_request={}),
        ):
            result = self.plan(event)
            with self.subTest(kind=result["item"]["type"]), patch.object(intake, "request_issue_write") as write:
                intake.apply_issue_plan(event, result, "secret")
                write.assert_not_called()
                self.assertEqual(result["mutations"], [])

    def test_cap_unavailable_applies_only_planned_labels(self) -> None:
        event = issue_event(bug_body(**{"What did you do?": ""}))
        result = self.plan(event)
        result["cap"] = {"state": "unavailable", "limit": intake.MAX_COMMENTS_PER_HOUR}
        result["comment_status"] = "cap-unavailable"
        result["proposed"]["comments"] = []
        with patch.object(intake, "request_issue_write") as write:
            intake.apply_issue_plan(event, result, "secret")
        self.assertEqual([call.args[0] for call in write.call_args_list], ["labels"])

    def test_discussion_write_resolves_fixed_repo_then_confirms_comment(self) -> None:
        lookup = subprocess.CompletedProcess([], 0, json.dumps({
            "data": {"repository": {"discussion": {
                "id": "D_ideas_9", "category": {"slug": "ideas"},
            }}}
        }), "")
        written = subprocess.CompletedProcess([], 0, json.dumps({
            "data": {"addDiscussionComment": {"comment": {"id": "DC_test"}}}
        }), "")
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}, clear=True):
            with patch.object(intake.subprocess, "run", side_effect=[lookup, written]) as run:
                intake.request_discussion_write(9, "D_ideas_9", "fixed E1", "secret")
        self.assertEqual(run.call_count, 2)
        first = json.loads(run.call_args_list[0].kwargs["input"])
        second = json.loads(run.call_args_list[1].kwargs["input"])
        self.assertEqual(first["variables"], {
            "owner": "rehatch-ai", "name": "batonly-public", "number": 9,
        })
        self.assertIn("repository(owner: $owner, name: $name)", first["query"])
        self.assertEqual(second["variables"], {"subject": "D_ideas_9", "body": "fixed E1"})
        self.assertIn("addDiscussionComment", second["query"])
        self.assertNotIn("addReply", second["query"])
        for call in run.call_args_list:
            self.assertEqual(call.args[0][:3], ["gh", "api", "graphql"])
            self.assertFalse(call.kwargs.get("shell", False))
            self.assertEqual(call.kwargs["env"]["GH_TOKEN"], "secret")

    def test_graphql_read_preserves_live_author_shape_for_cap_checks(self) -> None:
        payload = {"data": {"repository": {"discussions": {
            "nodes": [{
                "number": 9,
                "updatedAt": NOW.isoformat().replace("+00:00", "Z"),
                "comments": {
                    "nodes": [{
                        "id": "DC_live",
                        "body": intake.MARKER,
                        "author": {"login": "github-actions"},
                        "createdAt": NOW.isoformat().replace("+00:00", "Z"),
                    }],
                    "pageInfo": {"hasPreviousPage": False, "startCursor": None},
                },
            }],
            "pageInfo": {"hasNextPage": False, "endCursor": None},
        }}}}
        with patch.object(intake, "request_json", return_value=(payload, "")):
            comments, ok = intake.read_discussion_comments("token", NOW - timedelta(hours=1))
        self.assertTrue(ok)
        self.assertEqual(len(comments), 1)
        self.assertEqual(comments[0]["author"], {"login": "github-actions"})
        self.assertEqual(intake.cap_state(comments, NOW, 9), (1, True, True))

    def test_graphql_and_rest_bot_logins_share_own_cap_state(self) -> None:
        graphql = {
            "body": intake.MARKER,
            "author": {"login": "github-actions"},
            "createdAt": NOW.isoformat().replace("+00:00", "Z"),
            "discussion_url": "/discussions/9",
        }
        rest = marker_comment(minutes=2, author="github-actions[bot]", item=9)
        self.assertEqual(intake.login(graphql), "github-actions")
        self.assertEqual(intake.login(rest), "github-actions")
        self.assertEqual(intake.cap_state([graphql, rest], NOW, 9), (2, True, True))
        self.assertEqual(self.plan(idea_event(), [graphql])["comment_status"], "same-marker")

    def test_discussion_write_fails_closed_on_graphql_errors_and_cross_checks(self) -> None:
        good_lookup = {
            "data": {"repository": {"discussion": {
                "id": "D_ideas_9", "category": {"slug": "ideas"},
            }}}
        }
        bad_lookups = (
            {**good_lookup, "errors": [{"message": "partial failure"}]},
            {"data": {"repository": {"discussion": {
                "id": "D_other", "category": {"slug": "ideas"},
            }}}},
            {"data": {"repository": {"discussion": {
                "id": "D_ideas_9", "category": {"slug": "general"},
            }}}},
        )
        for response in bad_lookups:
            with self.subTest(response=response), patch.dict(
                "os.environ", {"GITHUB_ACTIONS": "true"}, clear=True
            ), patch.object(
                intake.subprocess, "run",
                return_value=subprocess.CompletedProcess([], 0, json.dumps(response), ""),
            ) as run, self.assertRaises(intake.EventError):
                intake.request_discussion_write(9, "D_ideas_9", "fixed E1", "secret")
            self.assertEqual(run.call_count, 1)
        written_with_error = subprocess.CompletedProcess([], 0, json.dumps({
            "data": {"addDiscussionComment": {"comment": {"id": "DC_partial"}}},
            "errors": [{"message": "partial failure"}],
        }), "")
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}, clear=True), patch.object(
            intake.subprocess, "run", side_effect=[
                subprocess.CompletedProcess([], 0, json.dumps(good_lookup), ""),
                written_with_error,
            ]
        ), self.assertRaises(intake.EventError):
            intake.request_discussion_write(9, "D_ideas_9", "fixed E1", "secret")

    def test_live_idea_apply_posts_exactly_one_e1(self) -> None:
        event = idea_event()
        result = self.plan(event)
        with patch.object(intake, "request_discussion_write") as write:
            intake.apply_idea_plan(event, result, "secret")
        write.assert_called_once_with(
            9, "D_ideas_9", result["proposed"]["comments"][0]["body"], "secret", intake.FIXED_REPOSITORY,
        )
        self.assertEqual(result["mode"], "ideas-live")
        self.assertEqual(result["mutations"], [{"kind": "comment", "marker": intake.MARKER}])

    def test_live_idea_apply_honours_marker_and_cap_no_write_plans(self) -> None:
        event = idea_event()
        plans = (
            self.plan(event, [marker_comment(item=9)]),
            self.plan(event, [marker_comment(minutes=index) for index in range(20)]),
        )
        for result in plans:
            with self.subTest(status=result["comment_status"]), patch.object(
                intake, "request_discussion_write"
            ) as write:
                intake.apply_idea_plan(event, result, "secret")
                write.assert_not_called()
                self.assertEqual(result["mutations"], [])

    def test_live_idea_apply_refuses_tampering_and_guarded_discussions(self) -> None:
        event = idea_event()
        result = self.plan(event)
        result["proposed"]["comments"][0]["body"] += "\nattacker text"
        with self.assertRaises(intake.EventError):
            intake.apply_idea_plan(event, result, "secret")
        for guarded in (
            idea_event(user={"login": "batonly-bot"}),
            idea_event(category={"name": "General", "slug": "general"}),
            idea_event(title="security concern"),
        ):
            result = self.plan(guarded)
            with patch.object(intake, "request_discussion_write") as write:
                intake.apply_idea_plan(guarded, result, "secret")
                write.assert_not_called()
                self.assertEqual(result["mutations"], [])

    def test_main_apply_ideas_is_clean_with_one_line_off_switch(self) -> None:
        event = idea_event()
        with tempfile.TemporaryDirectory() as tmp:
            event_file = Path(tmp) / "event.json"
            comments_file = Path(tmp) / "comments.json"
            event_file.write_text(json.dumps(event), encoding="utf-8")
            comments_file.write_text("[]", encoding="utf-8")
            with patch.object(intake, "LIVE_IDEAS", False), patch.object(
                intake, "request_discussion_write"
            ) as write, patch.object(sys, "stdout") as stdout:
                self.assertEqual(intake.main([
                    "--event-file", str(event_file), "--comments-file", str(comments_file),
                    "--apply-ideas",
                ]), 0)
            write.assert_not_called()
            output = json.loads(stdout.write.call_args_list[0].args[0])
            self.assertEqual(output["mode"], "log-only")
            self.assertEqual(output["mutations"], [])
        self.assertTrue(intake.LIVE_ISSUES)

    def test_proof_repository_positive_and_negative_gates(self) -> None:
        repository = "rehatch-ai/example-proof"
        event = idea_event()
        event["repository"]["full_name"] = repository
        with tempfile.TemporaryDirectory() as tmp:
            event_file = Path(tmp) / "event.json"
            comments_file = Path(tmp) / "comments.json"
            event_file.write_text(json.dumps(event), encoding="utf-8")
            comments_file.write_text("[]", encoding="utf-8")
            argv = [
                "--event-file", str(event_file), "--comments-file", str(comments_file),
                "--apply-ideas", "--proof-repository", repository,
            ]
            environment = {
                "GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": repository,
                "GH_TOKEN": "proof-token",
            }
            with patch.dict("os.environ", environment, clear=True), patch.object(
                intake, "request_discussion_write"
            ) as write, patch.object(sys, "stdout") as stdout:
                self.assertEqual(intake.main(argv), 0)
                write.assert_called_once_with(
                    9, "D_ideas_9",
                    unittest.mock.ANY, "proof-token", repository,
                )
                self.assertEqual(json.loads(stdout.write.call_args_list[0].args[0])["mode"], "ideas-live")
            for wrong in (
                {"GITHUB_ACTIONS": "false", "GITHUB_REPOSITORY": repository},
                {"GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": "other/repository"},
            ):
                with self.subTest(environment=wrong), patch.dict(
                    "os.environ", wrong, clear=True
                ), patch.object(sys, "stdout") as stdout:
                    self.assertEqual(intake.main(argv), 1)
                    self.assertEqual(json.loads(stdout.write.call_args_list[0].args[0])["status"], "error")
            wrong_target = deepcopy(event)
            wrong_target["repository"]["full_name"] = "other/repository"
            event_file.write_text(json.dumps(wrong_target), encoding="utf-8")
            with patch.dict("os.environ", environment, clear=True), patch.object(
                sys, "stdout"
            ) as stdout:
                self.assertEqual(intake.main(argv), 1)
                self.assertEqual(json.loads(stdout.write.call_args_list[0].args[0])["status"], "error")
            event["discussion"]["category"] = {"name": "Ideas", "slug": "not-ideas"}
            event_file.write_text(json.dumps(event), encoding="utf-8")
            with patch.dict("os.environ", environment, clear=True), patch.object(
                intake, "request_discussion_write"
            ) as write:
                self.assertEqual(intake.main(argv), 0)
                write.assert_not_called()

    def test_discussion_comment_api_uses_plural_path(self) -> None:
        with patch.object(intake, "read_rest_pages", side_effect=[([], True), ([], True)]) as rest:
            with patch.object(intake, "read_discussion_comments", return_value=([], True)):
                with patch.dict("os.environ", {"GH_TOKEN": "read-only", "GITHUB_API_URL": "https://api.github.com"}):
                    self.assertIsNone(intake.read_comments("discussion", 9)[1])
        paths = [call.args[0] for call in rest.call_args_list]
        self.assertTrue(paths[0].endswith("/discussions/9/comments?per_page=100"), paths)

    def test_discussion_comment_api_failure_refuses_cap_state(self) -> None:
        with patch.object(intake, "read_rest_pages", return_value=([], False)), patch.object(
            intake, "read_discussion_comments", return_value=([], True)
        ), patch.dict("os.environ", {
            "GH_TOKEN": "read-only", "GITHUB_API_URL": "https://api.github.com",
        }):
            comments, error = intake.read_comments("discussion", 9)
        self.assertEqual(comments, [])
        self.assertEqual(error, "cap-unavailable")

    def test_issue_repository_comments_paginate_via_link(self) -> None:
        first = [marker_comment() for _ in range(100)]
        next_url = "https://api.github.com/repos/rehatch-ai/batonly-public/issues/comments?page=2"
        with patch.object(
            intake,
            "request_json",
            side_effect=[(first, f'<{next_url}>; rel="next"'), ([], "")],
        ) as request:
            comments, ok = intake.read_rest_pages("https://api.github.com/repos/rehatch-ai/batonly-public/issues/comments", "token")
        self.assertTrue(ok)
        self.assertEqual(len(comments), 100)
        self.assertEqual(request.call_args_list[1].args[0], next_url)

    def test_issue_pagination_limit_fails_closed(self) -> None:
        with patch.object(intake, "MAX_API_PAGES", 1), patch.object(
            intake,
            "request_json",
            return_value=([{}] * 100, '<https://api.github.com/next>; rel="next"'),
        ):
            comments, ok = intake.read_rest_pages("https://api.github.com/start", "token")
        self.assertFalse(ok)
        self.assertEqual(comments, [])

    def test_discussion_repo_and_item_pagination_are_bounded(self) -> None:
        payload = {
            "data": {
                "repository": {
                    "discussions": {
                        "nodes": [{
                            "number": 9,
                            "updatedAt": NOW.isoformat().replace("+00:00", "Z"),
                            "comments": {
                                "nodes": [],
                                "pageInfo": {"hasPreviousPage": True, "startCursor": "c"},
                            },
                        }],
                        "pageInfo": {"hasNextPage": True, "endCursor": "d"},
                    }
                }
            }
        }
        with patch.object(intake, "MAX_API_PAGES", 1), patch.object(intake, "request_json", return_value=(payload, "")):
            comments, ok = intake.read_discussion_comments("token", NOW - timedelta(hours=1))
        self.assertFalse(ok)
        self.assertEqual(comments, [])


class WorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = (ROOT / ".github" / "workflows" / "desk-intake.yml").read_text(encoding="utf-8")

    def test_trigger_set_has_no_pull_request(self) -> None:
        on = self.workflow.split("permissions:", 1)[0]
        self.assertIn("issues:", on)
        self.assertIn("discussion:", on)
        self.assertIn("opened, edited", on)
        self.assertIn("created", on)
        self.assertNotIn("pull_request", on)
        self.assertNotIn("workflow_dispatch", on)

    def test_permissions_are_exact_and_minimal(self) -> None:
        section = self.workflow.split("permissions:\n", 1)[1].split("\n\nconcurrency:", 1)[0]
        self.assertEqual(section.splitlines(), [
            "  contents: read", "  issues: write", "  discussions: write",
        ])

    def test_actions_are_pinned_by_full_sha(self) -> None:
        uses = re.findall(r"(?m)^\s*uses:\s*([^\s#]+)", self.workflow)
        self.assertTrue(uses)
        for action in uses:
            self.assertRegex(action, r"@(?:[0-9a-f]{40})$")

    def test_only_hosted_checkout_of_fixed_default_branch(self) -> None:
        self.assertIn("runs-on: ubuntu-latest", self.workflow)
        self.assertNotIn("self-hosted", self.workflow)
        self.assertIn("repository: rehatch-ai/batonly-public", self.workflow)
        self.assertIn("ref: develop", self.workflow)
        event_lines = [line for line in self.workflow.splitlines() if "github.event" in line]
        self.assertEqual(event_lines, [
            "  group: desk-intake-writes-${{ github.event_name }}-${{ github.event.issue.number || github.event.discussion.number }}",
        ])
        self.assertNotIn("head_ref", self.workflow)
        self.assertNotIn("pull_request", self.workflow)

    def test_event_reaches_python_as_a_file_without_shell_interpolation(self) -> None:
        self.assertIn('--event-file "$GITHUB_EVENT_PATH" --apply-issues --apply-ideas', self.workflow)
        self.assertNotIn("github.event.issue.title", self.workflow)
        self.assertNotIn("github.event.discussion.body", self.workflow)
        self.assertNotIn("github.event.sender", self.workflow)

    def test_live_write_step_uses_only_github_actions_token(self) -> None:
        self.assertIn("GH_TOKEN: ${{ github.token }}", self.workflow)
        self.assertIn("--apply-issues", self.workflow)
        self.assertIn("--apply-ideas", self.workflow)
        self.assertNotIn("secrets.", self.workflow)
        self.assertNotIn("vars.", self.workflow)
        self.assertNotIn("curl", self.workflow)
        self.assertNotIn("workflow_dispatch", self.workflow)

    def test_concurrency_is_per_post_and_only_same_post_cancels(self) -> None:
        block = self.workflow.split("\nconcurrency:\n", 1)[1].split("\n\n", 1)[0]
        lines = [line for line in block.splitlines() if line.strip() and not line.strip().startswith("#")]
        self.assertEqual(lines, [
            "  group: desk-intake-writes-${{ github.event_name }}-${{ github.event.issue.number || github.event.discussion.number }}",
            "  cancel-in-progress: true",
        ])

    def test_d2_is_not_in_workflow_or_sentence_output(self) -> None:
        self.assertNotIn("D2", self.workflow)
        self.assertNotIn("D2", (HERE / "intake-sentences.json").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
