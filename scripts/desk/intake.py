#!/usr/bin/env python3
"""Plan the Desk intake actions for one GitHub event, without mutating GitHub.

The event is untrusted input and is always read from a file. Text is used only
as parsed data; it is never put in a shell command, an output expression, or a
notification. Every proposal is emitted as JSON. This program has no write API
path and is intentionally unable to post comments or change labels.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import Request, urlopen

LIVE_ISSUES = False
LIVE_IDEAS = False

MARKER = "<!-- batonly-desk-intake:v1 -->"
MAX_COMMENTS_PER_HOUR = 20
FIXED_REPOSITORY = "rehatch-ai/batonly-public"
OWN_LOGINS = frozenset({"batonly-bot", "github-actions[bot]", "rehatch-ai", "sammyhuang"})
SENTENCES = Path(__file__).with_name("intake-sentences.json")

ISSUE_FIELDS = {
    "what_happened": "What happened, and what did you expect?",
    "steps": "What did you do?",
    "version": "Batonly version",
    "system": "Operating system",
    "agent": "Agent program and version",
}
MISSING_WORDS = {
    "what_happened": "what happened and what you expected",
    "steps": "the steps to make it happen",
    "version": "which Batonly version you have",
}
LINKS = {
    '[LINK: GOVERNANCE.md, heading "Response times we keep"]':
        "https://github.com/rehatch-ai/batonly-public/blob/develop/GOVERNANCE.md#response-times-we-keep",
}
SECURITY_PATTERN = re.compile(
    r"(?i)\b(?:cve[- ]?\d{4}|credential|exploit|leak(?:ed|s)?|private disclosure|"
    r"responsible disclosure|secret|security|security@batonly\.ai|token|vulnerab(?:ility|ilities))\b"
)
HEADING = re.compile(r"(?m)^### (?P<label>[^\r\n]+)\r?$\n?")


class EventError(ValueError):
    """A structurally invalid event. Its original text is never included."""


def object_value(value: Any, name: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise EventError(f"{name} is not an object")
    return value


def text(value: Any, name: str) -> str:
    if not isinstance(value, str):
        raise EventError(f"{name} is not a string")
    return value


def load_sentences() -> dict[str, str]:
    table = json.loads(SENTENCES.read_text(encoding="utf-8"))
    if set(table) != {"D1", "D3", "E1"} or not all(isinstance(v, str) for v in table.values()):
        raise RuntimeError("invalid intake sentence table")
    return table


def parse_form(body: str) -> dict[str, str] | None:
    """Parse only the exact headings belonging to the fixed bug form."""
    found: list[tuple[str, int, int]] = []
    for match in HEADING.finditer(body):
        key = next((key for key, label in ISSUE_FIELDS.items() if match.group("label") == label), None)
        if key is not None:
            found.append((key, match.start(), match.end()))
    if not found:
        return None
    if {key for key, _, _ in found} != set(ISSUE_FIELDS) or len(found) != len(ISSUE_FIELDS):
        return None
    values: dict[str, str] = {}
    for index, (key, _, value_start) in enumerate(found):
        end = found[index + 1][1] if index + 1 < len(found) else len(body)
        value = body[value_start:end].strip()
        # GitHub's issue-form spelling for an unanswered field is not form data.
        if value.casefold() in {"_no response_", "no response", "none"}:
            value = ""
        values[key] = value
    return values


def is_blank(value: str) -> bool:
    stripped = value.strip()
    return not stripped or stripped.casefold() in {"_no response_", "no response"}


def is_security(item: dict[str, Any]) -> bool:
    title = item.get("title")
    body = item.get("body")
    if not isinstance(title, str) or not isinstance(body, str):
        raise EventError("item text is not a string")
    return bool(SECURITY_PATTERN.search(title) or SECURITY_PATTERN.search(body))


def sentence(table: dict[str, str], key: str) -> str:
    value = table[key]
    for marker, link in LINKS.items():
        value = value.replace(marker, link)
    return value


def platform_label(system: str) -> str | None:
    value = system.casefold()
    if re.search(r"\bwindows\b", value):
        return "windows"
    if re.search(r"\b(?:macos|mac os|os x|darwin)\b", value):
        return "macos"
    if re.search(r"\b(?:linux|ubuntu|debian|fedora|arch)\b", value):
        return "linux"
    return None


def login(comment: dict[str, Any]) -> str:
    user = comment.get("user") or comment.get("author")
    if not isinstance(user, dict) or not isinstance(user.get("login"), str):
        return ""
    return user["login"].casefold()


def comment_time(comment: dict[str, Any]) -> datetime | None:
    value = comment.get("created_at") or comment.get("createdAt")
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    return parsed if parsed.tzinfo is not None else parsed.replace(tzinfo=timezone.utc)


def comment_body(comment: dict[str, Any]) -> str:
    value = comment.get("body")
    return value if isinstance(value, str) else ""


def comment_item_number(comment: dict[str, Any]) -> int | None:
    """Read a fixed REST association URL, never a user-controlled item field."""
    url = comment.get("issue_url") or comment.get("discussion_url")
    if not isinstance(url, str):
        return None
    match = re.search(r"/(?:issues|discussions)/(\d+)$", url)
    return int(match.group(1)) if match else None


def cap_state(comments: list[dict[str, Any]], now: datetime, item_number: int | None = None) -> tuple[int, bool]:
    floor = now - timedelta(hours=1)
    recent = 0
    duplicate = False
    for comment in comments:
        body = comment_body(comment)
        if MARKER not in body or login(comment) not in OWN_LOGINS:
            continue
        associated = comment_item_number(comment)
        if item_number is None or associated is None or associated == item_number:
            duplicate = True
        created = comment_time(comment)
        if created is not None and floor <= created <= now:
            recent += 1
    return recent, duplicate


def empty_result(item_type: str, number: int, reason: str) -> dict[str, Any]:
    return {
        "mode": "log-only",
        "status": "skip",
        "item": {"type": item_type, "number": number, "marker": MARKER},
        "reason": reason,
        "proposed": {"comments": [], "labels": []},
        "mutations": [],
    }


def plan_issue(event: dict[str, Any], comments: list[dict[str, Any]], now: datetime) -> dict[str, Any]:
    issue = object_value(event.get("issue"), "issue")
    number = issue.get("number")
    if not isinstance(number, int) or number < 1:
        raise EventError("issue number is invalid")
    author = issue.get("user")
    author_login = ""
    if isinstance(author, dict) and isinstance(author.get("login"), str):
        author_login = author["login"].casefold()
    if author_login in OWN_LOGINS:
        return empty_result("issue", number, "own-account")
    if "pull_request" in issue:
        return empty_result("issue", number, "not-an-issue")
    if is_security(issue):
        return empty_result("issue", number, "out-of-scope")
    form = parse_form(text(issue.get("body"), "issue body"))
    if form is None:
        return empty_result("issue", number, "not-fixed-bug-form")

    table = load_sentences()
    labels = ["bug"]
    platform = platform_label(form["system"])
    if platform:
        labels.append(platform)
    missing = [key for key in ("what_happened", "steps", "version") if is_blank(form[key])]
    if missing:
        labels.append("needs info")

    proposed_comments: list[dict[str, Any]] = []
    recent, duplicate = cap_state(comments, now, number)
    comment_reason = "proposed"
    if missing and duplicate:
        comment_reason = "same-marker"
    elif missing and recent >= MAX_COMMENTS_PER_HOUR:
        comment_reason = "hourly-cap"
    elif missing:
        missing_text = "; ".join(MISSING_WORDS[key] for key in missing)
        body = sentence(table, "D1").replace("{the missing ones, from: what happened and what you expected; the steps to make it happen; which Batonly version you have}", missing_text)
        body += "\n\n" + sentence(table, "D3")
        proposed_comments.append({"marker": MARKER, "body": MARKER + "\n" + body})
    else:
        comment_reason = "not-needed"

    return {
        "mode": "log-only",
        "status": "plan",
        "item": {"type": "issue", "number": number, "marker": MARKER},
        "live": {"issues": LIVE_ISSUES, "ideas": LIVE_IDEAS},
        "cap": {"recent_own_marker_comments": recent, "limit": MAX_COMMENTS_PER_HOUR},
        "comment_status": comment_reason,
        "proposed": {"comments": proposed_comments, "labels": labels},
        "mutations": [],
    }


def plan_idea(event: dict[str, Any], comments: list[dict[str, Any]], now: datetime) -> dict[str, Any]:
    discussion = object_value(event.get("discussion"), "discussion")
    number = discussion.get("number")
    if not isinstance(number, int) or number < 1:
        raise EventError("discussion number is invalid")
    author = discussion.get("user")
    author_login = ""
    if isinstance(author, dict) and isinstance(author.get("login"), str):
        author_login = author["login"].casefold()
    if author_login in OWN_LOGINS:
        return empty_result("discussion", number, "own-account")
    category = discussion.get("category")
    if not isinstance(category, dict) or category.get("name") != "Ideas":
        return empty_result("discussion", number, "not-ideas")
    if is_security(discussion):
        return empty_result("discussion", number, "out-of-scope")

    recent, duplicate = cap_state(comments, now, number)
    proposed_comments: list[dict[str, Any]] = []
    comment_reason = "proposed"
    if duplicate:
        comment_reason = "same-marker"
    elif recent >= MAX_COMMENTS_PER_HOUR:
        comment_reason = "hourly-cap"
    else:
        body = MARKER + "\n" + sentence(load_sentences(), "E1")
        proposed_comments.append({"marker": MARKER, "body": body})
    return {
        "mode": "log-only",
        "status": "plan",
        "item": {"type": "discussion", "number": number, "marker": MARKER},
        "live": {"issues": LIVE_ISSUES, "ideas": LIVE_IDEAS},
        "cap": {"recent_own_marker_comments": recent, "limit": MAX_COMMENTS_PER_HOUR},
        "comment_status": comment_reason,
        "proposed": {"comments": proposed_comments, "labels": []},
        "mutations": [],
    }


def get_json(url: str, token: str) -> Any:
    request = Request(
        url,
        headers={"Accept": "application/vnd.github+json", "Authorization": f"Bearer {token}", "X-GitHub-Api-Version": "2022-11-28"},
        method="GET",
    )
    with urlopen(request, timeout=10) as response:
        return json.load(response)


def read_comments(event_name: str, number: int) -> tuple[list[dict[str, Any]], str | None]:
    """Read comments for the cap and this item's complete duplicate history."""
    token = os.environ.get("GH_TOKEN", "")
    api = os.environ.get("GITHUB_API_URL", "https://api.github.com")
    if not token or api != "https://api.github.com":
        return [], "cap-unavailable"
    base = f"https://api.github.com/repos/{FIXED_REPOSITORY}"
    urls: list[str]
    if event_name == "issues":
        since = quote((datetime.now(timezone.utc) - timedelta(hours=1)).isoformat().replace("+00:00", "Z"), safe="")
        urls = [f"{base}/issues/comments?since={since}&per_page=100"]
    else:
        urls = []
    urls.extend(f"{base}/{event_name}/{number}/comments?per_page=100&page={page}" for page in range(1, 11))
    comments: list[dict[str, Any]] = []
    seen: set[int] = set()
    try:
        for url in urls:
            data = get_json(url, token)
            if not isinstance(data, list):
                return [], "cap-unavailable"
            for value in data:
                if not isinstance(value, dict):
                    return [], "cap-unavailable"
                comment_id = value.get("id")
                if isinstance(comment_id, int):
                    if comment_id in seen:
                        continue
                    seen.add(comment_id)
                comments.append(value)
            # The first URL is the repository-wide recent list. Item-history
            # pages after it continue until the first short page.
            if url != urls[0] or event_name != "issues":
                if len(data) < 100:
                    break
        else:
            return [], "cap-unavailable"
    except (HTTPError, URLError, TimeoutError, OSError, json.JSONDecodeError):
        return [], "cap-unavailable"
    return comments, None


def validate_repository(event: dict[str, Any]) -> None:
    repository = object_value(event.get("repository"), "repository")
    if repository.get("full_name") != FIXED_REPOSITORY:
        raise EventError("repository is not the fixed repository")


def plan(event: dict[str, Any], comments: list[dict[str, Any]] | None = None, now: datetime | None = None) -> dict[str, Any]:
    validate_repository(event)
    action = event.get("action")
    if not isinstance(action, str):
        raise EventError("action is missing")
    event_name = "issues" if isinstance(event.get("issue"), dict) else "discussion" if isinstance(event.get("discussion"), dict) else ""
    if event_name == "issues":
        if action not in {"opened", "edited"}:
            return empty_result("issue", 0, "unsupported-action")
        result = plan_issue(event, comments or [], now or datetime.now(timezone.utc))
    elif event_name == "discussion":
        if action != "created":
            return empty_result("discussion", 0, "unsupported-action")
        result = plan_idea(event, comments or [], now or datetime.now(timezone.utc))
    else:
        raise EventError("event kind is missing")
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--event-file", required=True, type=Path)
    parser.add_argument("--comments-file", type=Path, help="test fixture; bypasses read-only API comment retrieval")
    args = parser.parse_args(argv)
    try:
        event = json.loads(args.event_file.read_text(encoding="utf-8"))
        event = object_value(event, "event")
        validate_repository(event)
        comments: list[dict[str, Any]] | None = None
        cap_error = None
        if args.comments_file:
            raw_comments = json.loads(args.comments_file.read_text(encoding="utf-8"))
            if not isinstance(raw_comments, list):
                raise EventError("comments fixture is not a list")
            comments = [object_value(item, "comment") for item in raw_comments]
        else:
            if isinstance(event.get("issue"), dict):
                issue = object_value(event["issue"], "issue")
                number = issue.get("number")
                event_name = "issues"
            elif isinstance(event.get("discussion"), dict):
                discussion = object_value(event["discussion"], "discussion")
                number = discussion.get("number")
                event_name = "discussion"
            else:
                raise EventError("event kind is missing")
            if not isinstance(number, int) or number < 1:
                raise EventError("item number is invalid")
            comments, cap_error = read_comments(event_name, number)
        result = plan(event, comments)
        if cap_error:
            # No comment is safe to propose when the duplicate/hour state is
            # unknown. Labels remain harmless plans in this log-only release.
            result["cap"] = {"state": "unavailable", "limit": MAX_COMMENTS_PER_HOUR}
            result["comment_status"] = cap_error
            result["proposed"]["comments"] = []
        print(json.dumps(result, ensure_ascii=False, sort_keys=True))
        return 0
    except (EventError, OSError, json.JSONDecodeError, RuntimeError) as exc:
        print(json.dumps({"mode": "log-only", "status": "error", "reason": str(exc), "proposed": {"comments": [], "labels": []}, "mutations": []}, sort_keys=True))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
