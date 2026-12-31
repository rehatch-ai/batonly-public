#!/usr/bin/env python3
"""Plan the Desk intake actions and, in Actions, apply the approved live plan.

The event is untrusted input and is always read from a file. Text is used only
as parsed data; it is never put in a shell command, an output expression, or a
notification. Planning stays dry. The live path accepts only validated fixed
repository endpoints, fixed labels, and an approved combined marker comment.
"""

from __future__ import annotations

# Harmless comment for the identity check.
# One more harmless comment for the identity check.

import argparse
import json
import os
import re
import subprocess
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import Request, urlopen

LIVE_ISSUES = True
LIVE_IDEAS = True

MARKER = "<!-- batonly-desk-intake:v1 -->"
MAX_COMMENTS_PER_HOUR = 20
FIXED_REPOSITORY = "rehatch-ai/batonly-public"
FIXED_API_HOST = "github.com"
ALLOWED_LABELS = frozenset({"bug", "needs info", "windows", "macos", "linux"})
OWN_LOGINS = frozenset({"batonly-bot", "github-actions", "rehatch-ai", "sammyhuang",
                        "batonly-builder[bot]"})  # exact GitHub App bot login, suffix required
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
    r"(?i)\b(?:cve[- ]?\d{4}|credentials?|exploits?|leak(?:ed|s)?|private disclosure|"
    r"responsible disclosure|secrets?|security|security@batonly\.ai|tokens?|vulnerable|"
    r"vulnerabilit(?:y|ies))\b"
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


def normalize_login(value: str) -> str:
    value = value.casefold()
    return value[:-5] if value.endswith("[bot]") else value


def raw_login(comment: dict[str, Any]) -> str:
    user = comment.get("user") or comment.get("author")
    if not isinstance(user, dict) or not isinstance(user.get("login"), str):
        return ""
    return user["login"]


def login(comment: dict[str, Any]) -> str:
    return normalize_login(raw_login(comment))


def is_own_login(value: str) -> bool:
    """Exact GitHub App bot logins match only with their exact suffix and case; older
    own accounts keep the normalised match they had before."""
    if not isinstance(value, str) or not value:
        return False
    if value in OWN_LOGINS:
        return True
    return normalize_login(value) in OWN_LOGINS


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


def cap_state(comments: list[dict[str, Any]], now: datetime, item_number: int | None = None) -> tuple[int, bool, bool]:
    """Return (recent count, same-item duplicate, timestamp trust)."""
    floor = now - timedelta(hours=1)
    recent = 0
    duplicate = False
    trustworthy = True
    for comment in comments:
        body = comment_body(comment)
        if MARKER not in body or not is_own_login(raw_login(comment)):
            continue
        associated = comment_item_number(comment)
        if item_number is None or associated is None or associated == item_number:
            duplicate = True
        created = comment_time(comment)
        if created is None:
            trustworthy = False
        elif floor <= created <= now:
            recent += 1
    return recent, duplicate, trustworthy


def valid_item_number(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 1


def write_endpoint(kind: str, number: int) -> str:
    """Build only an allow-listed endpoint from a validated integer."""
    if not valid_item_number(number):
        raise EventError("item number is invalid")
    base = f"/repos/{FIXED_REPOSITORY}/issues/{number}"
    if kind == "labels":
        return base + "/labels"
    if kind == "comment":
        return base + "/comments"
    raise EventError("write endpoint is not allow-listed")


def request_issue_write(kind: str, number: int, payload: dict[str, Any], token: str) -> None:
    """POST one allow-listed payload to GitHub with gh; never invoke a shell."""
    endpoint = write_endpoint(kind, number)
    if not token:
        raise EventError("write token is unavailable")
    if os.environ.get("GITHUB_ACTIONS") != "true":
        raise EventError("live writes require GitHub Actions")
    # The workflow supplies the GitHub App installation token. It is not a
    # user token, so there is deliberately no GET /user identity probe.
    environment = {**os.environ, "GH_TOKEN": token}
    command = [
        "gh", "api", "--hostname", FIXED_API_HOST, "--method", "POST",
        "-H", "X-GitHub-Api-Version: 2022-11-28", endpoint, "--input", "-",
    ]
    completed = subprocess.run(
        command,
        input=json.dumps(payload, separators=(",", ":")),
        text=True,
        capture_output=True,
        env=environment,
        check=False,
    )
    if completed.returncode != 0:
        raise RuntimeError(f"GitHub {kind} write failed")


def empty_result(item_type: str, number: int, reason: str) -> dict[str, Any]:
    return {
        "mode": "log-only",
        "status": "skip",
        "item": {"type": item_type, "number": number, "marker": MARKER},
        "reason": reason,
        "proposed": {"comments": [], "labels": []},
        "mutations": [],
    }


def issue_labels(form: dict[str, str]) -> list[str]:
    labels = ["bug"]
    platform = platform_label(form["system"])
    if platform:
        labels.append(platform)
    if any(is_blank(form[key]) for key in ("what_happened", "steps", "version")):
        labels.append("needs info")
    return labels


def issue_comment(missing: list[str]) -> str:
    table = load_sentences()
    missing_text = "; ".join(MISSING_WORDS[key] for key in missing)
    d1 = sentence(table, "D1").replace(
        "{the missing ones, from: what happened and what you expected; the steps to make it happen; which Batonly version you have}",
        missing_text,
    )
    return MARKER + "\n" + d1 + "\n\n" + sentence(table, "D3")


def plan_issue(event: dict[str, Any], comments: list[dict[str, Any]], now: datetime) -> dict[str, Any]:
    issue = object_value(event.get("issue"), "issue")
    number = issue.get("number")
    if not valid_item_number(number):
        raise EventError("issue number is invalid")
    author = issue.get("user")
    author_login = ""
    if isinstance(author, dict) and isinstance(author.get("login"), str):
        author_login = author["login"]
    if is_own_login(author_login):
        return empty_result("issue", number, "own-account")
    if "pull_request" in issue:
        return empty_result("issue", number, "not-an-issue")
    if is_security(issue):
        return empty_result("issue", number, "out-of-scope")
    form = parse_form(text(issue.get("body"), "issue body"))
    if form is None:
        return empty_result("issue", number, "not-fixed-bug-form")

    labels = issue_labels(form)
    missing = [key for key in ("what_happened", "steps", "version") if is_blank(form[key])]

    proposed_comments: list[dict[str, Any]] = []
    recent, duplicate, timestamps_valid = cap_state(comments, now, number)
    comment_reason = "proposed"
    if missing and not timestamps_valid:
        comment_reason = "cap-unavailable"
    elif missing and duplicate:
        comment_reason = "same-marker"
    elif missing and recent >= MAX_COMMENTS_PER_HOUR:
        comment_reason = "hourly-cap"
    elif missing:
        proposed_comments.append({"marker": MARKER, "body": issue_comment(missing)})
    else:
        comment_reason = "not-needed"

    return {
        "mode": "log-only",
        "status": "plan",
        "item": {"type": "issue", "number": number, "marker": MARKER},
        "live": {"issues": LIVE_ISSUES, "ideas": LIVE_IDEAS},
        "cap": {
            "recent_own_marker_comments": recent if timestamps_valid else None,
            "limit": MAX_COMMENTS_PER_HOUR,
            "state": "available" if timestamps_valid else "unavailable",
        },
        "comment_status": comment_reason,
        "proposed": {"comments": proposed_comments, "labels": labels},
        "mutations": [],
    }


def plan_idea(event: dict[str, Any], comments: list[dict[str, Any]], now: datetime) -> dict[str, Any]:
    discussion = object_value(event.get("discussion"), "discussion")
    number = discussion.get("number")
    if not valid_item_number(number):
        raise EventError("discussion number is invalid")
    author = discussion.get("user")
    author_login = ""
    if isinstance(author, dict) and isinstance(author.get("login"), str):
        author_login = author["login"]
    if is_own_login(author_login):
        return empty_result("discussion", number, "own-account")
    category = discussion.get("category")
    if not isinstance(category, dict) or category.get("slug") != "ideas":
        return empty_result("discussion", number, "not-ideas")
    if is_security(discussion):
        return empty_result("discussion", number, "out-of-scope")

    recent, duplicate, timestamps_valid = cap_state(comments, now, number)
    proposed_comments: list[dict[str, Any]] = []
    comment_reason = "proposed"
    if not timestamps_valid:
        comment_reason = "cap-unavailable"
    elif duplicate:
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
        "cap": {
            "recent_own_marker_comments": recent if timestamps_valid else None,
            "limit": MAX_COMMENTS_PER_HOUR,
            "state": "available" if timestamps_valid else "unavailable",
        },
        "comment_status": comment_reason,
        "proposed": {"comments": proposed_comments, "labels": []},
        "mutations": [],
    }


MAX_API_PAGES = 10
GRAPHQL_DISCUSSIONS = """
query DeskRecentDiscussions($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    discussions(first: 100, after: $cursor,
                orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        updatedAt
        comments(last: 100) {
          pageInfo { hasPreviousPage startCursor }
          nodes { id body author { login } createdAt }
        }
      }
    }
  }
}
"""
GRAPHQL_DISCUSSION_COMMENTS = """
query DeskDiscussionComments($owner: String!, $name: String!, $number: Int!, $before: String) {
  repository(owner: $owner, name: $name) {
    discussion(number: $number) {
      comments(last: 100, before: $before) {
        pageInfo { hasPreviousPage startCursor }
        nodes { id body author { login } createdAt }
      }
    }
  }
}
"""
GRAPHQL_DISCUSSION_ID = """
query DeskDiscussionId($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    discussion(number: $number) {
      id
      category { slug }
    }
  }
}
"""
GRAPHQL_ADD_DISCUSSION_COMMENT = """
mutation DeskAddDiscussionComment($subject: ID!, $body: String!) {
  addDiscussionComment(input: {discussionId: $subject, body: $body}) {
    comment { id }
  }
}
"""


def request_json(url: str, token: str, payload: dict[str, Any] | None = None) -> tuple[Any, str]:
    headers = {
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {token}",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    data = None
    if payload is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    request = Request(url, headers=headers, data=data, method="POST" if payload is not None else "GET")
    with urlopen(request, timeout=10) as response:
        return json.load(response), response.headers.get("Link", "")


def next_rest_url(link: str) -> str | None:
    for part in link.split(","):
        match = re.fullmatch(r'\s*<([^>]+)>;\s*rel="next"\s*', part)
        if match:
            return match.group(1)
    return None


def read_rest_pages(url: str, token: str) -> tuple[list[dict[str, Any]], bool]:
    comments: list[dict[str, Any]] = []
    for page in range(MAX_API_PAGES):
        data, link = request_json(url, token)
        if not isinstance(data, list) or any(not isinstance(value, dict) for value in data):
            return [], False
        comments.extend(data)
        following = next_rest_url(link)
        if following is None:
            if page + 1 == MAX_API_PAGES and len(data) == 100:
                return [], False
            return comments, True
        if page + 1 == MAX_API_PAGES:
            return [], False
        # A server-provided next URL is fixed GitHub data, but still refuse a
        # non-GitHub destination before following it.
        if not re.fullmatch(r"https://api\.github\.com/.*", following):
            return [], False
        url = following
    return [], False


def parse_timestamp(value: Any) -> datetime | None:
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    return parsed if parsed.tzinfo is not None else parsed.replace(tzinfo=timezone.utc)


def parse_repository(repository: str) -> tuple[str, str]:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise EventError("repository is invalid")
    return tuple(repository.split("/", 1))  # type: ignore[return-value]


def read_discussion_comments(
    token: str, cutoff: datetime, repository: str = FIXED_REPOSITORY
) -> tuple[list[dict[str, Any]], bool]:
    """Read recent repo comments and paginate every recent discussion's comments."""
    endpoint = "https://api.github.com/graphql"
    owner, name = parse_repository(repository)
    comments: list[dict[str, Any]] = []
    cursor: str | None = None
    for _ in range(MAX_API_PAGES):
        data, _ = request_json(endpoint, token, {
            "query": GRAPHQL_DISCUSSIONS,
            "variables": {"owner": owner, "name": name, "cursor": cursor},
        })
        if not isinstance(data, dict) or data.get("errors"):
            return [], False
        connection = ((data.get("data") or {}).get("repository") or {}).get("discussions")
        if not isinstance(connection, dict) or not isinstance(connection.get("nodes"), list):
            return [], False
        info = connection.get("pageInfo")
        if (
            not isinstance(info, dict)
            or not isinstance(info.get("hasNextPage"), bool)
            or (info.get("hasNextPage") and not isinstance(info.get("endCursor"), str))
        ):
            return [], False
        for discussion in connection["nodes"]:
            if not isinstance(discussion, dict):
                return [], False
            updated = parse_timestamp(discussion.get("updatedAt"))
            number = discussion.get("number")
            if updated is None or not isinstance(number, int):
                return [], False
            if updated < cutoff:
                return comments, True
            nested = discussion.get("comments")
            if not isinstance(nested, dict) or not isinstance(nested.get("nodes"), list):
                return [], False
            nested_info = nested.get("pageInfo")
            if (
                not isinstance(nested_info, dict)
                or not isinstance(nested_info.get("hasPreviousPage"), bool)
                or (nested_info.get("hasPreviousPage") and not isinstance(nested_info.get("startCursor"), str))
            ):
                return [], False
            page = nested["nodes"]
            before = nested_info.get("startCursor")
            has_previous = nested_info.get("hasPreviousPage")
            for comment in page:
                if not isinstance(comment, dict):
                    return [], False
                comments.append({**comment, "discussion_url": f"/discussions/{number}"})
            previous_pages = 0
            while has_previous:
                previous_pages += 1
                if previous_pages >= MAX_API_PAGES or not isinstance(before, str):
                    return [], False
                payload = {
                    "query": GRAPHQL_DISCUSSION_COMMENTS,
                    "variables": {"owner": owner, "name": name, "number": number, "before": before},
                }
                prior, _ = request_json(endpoint, token, payload)
                if not isinstance(prior, dict) or prior.get("errors"):
                    return [], False
                older = (((prior.get("data") or {}).get("repository") or {}).get("discussion") or {}).get("comments")
                if not isinstance(older, dict) or not isinstance(older.get("nodes"), list):
                    return [], False
                older_info = older.get("pageInfo")
                if (
                    not isinstance(older_info, dict)
                    or not isinstance(older_info.get("hasPreviousPage"), bool)
                    or (older_info.get("hasPreviousPage") and not isinstance(older_info.get("startCursor"), str))
                ):
                    return [], False
                for comment in older["nodes"]:
                    if not isinstance(comment, dict):
                        return [], False
                    comments.append({**comment, "discussion_url": f"/discussions/{number}"})
                has_previous = older_info.get("hasPreviousPage")
                before = older_info.get("startCursor")
        if info.get("hasNextPage") is not True:
            return comments, True
        cursor = info.get("endCursor")
        if not isinstance(cursor, str):
            return [], False
    return [], False


def merge_comments(pages: list[list[dict[str, Any]]]) -> list[dict[str, Any]]:
    merged: list[dict[str, Any]] = []
    seen: set[str] = set()
    for page in pages:
        for comment in page:
            identity = str(comment.get("id") or comment.get("node_id") or id(comment))
            if identity not in seen:
                seen.add(identity)
                merged.append(comment)
    return merged


def read_comments(
    event_name: str, number: int, repository: str = FIXED_REPOSITORY
) -> tuple[list[dict[str, Any]], str | None]:
    """Read bounded, paginated cap state and complete duplicate history."""
    token = os.environ.get("GH_TOKEN", "")
    api = os.environ.get("GITHUB_API_URL", "https://api.github.com")
    parse_repository(repository)
    if not token or api != "https://api.github.com":
        return [], "cap-unavailable"
    base = f"{api}/repos/{repository}"
    cutoff = datetime.now(timezone.utc) - timedelta(hours=1)
    pages: list[list[dict[str, Any]]] = []
    try:
        if event_name == "issues":
            recent_url = f"{base}/issues/comments?since={quote(cutoff.isoformat().replace('+00:00', 'Z'), safe='')}&per_page=100"
        elif event_name == "discussion":
            recent, ok = read_discussion_comments(token, cutoff, repository)
            if not ok:
                return [], "cap-unavailable"
            pages.append(recent)
            recent_url = None
        else:
            return [], "cap-unavailable"
        if recent_url is not None:
            recent, ok = read_rest_pages(recent_url, token)
            if not ok:
                return [], "cap-unavailable"
            pages.append(recent)
        plural = "issues" if event_name == "issues" else "discussions"
        item, ok = read_rest_pages(f"{base}/{plural}/{number}/comments?per_page=100", token)
        if not ok:
            return [], "cap-unavailable"
        pages.append(item)
    except (HTTPError, URLError, TimeoutError, OSError, json.JSONDecodeError):
        return [], "cap-unavailable"
    return merge_comments(pages), None


def validate_repository(event: dict[str, Any], repository: str = FIXED_REPOSITORY) -> None:
    event_repository = object_value(event.get("repository"), "repository")
    parse_repository(repository)
    if event_repository.get("full_name") != repository:
        raise EventError("repository is not the fixed repository")


def plan(
    event: dict[str, Any], comments: list[dict[str, Any]] | None = None,
    now: datetime | None = None, repository: str = FIXED_REPOSITORY,
) -> dict[str, Any]:
    validate_repository(event, repository)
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


def apply_issue_plan(event: dict[str, Any], result: dict[str, Any], token: str) -> None:
    """Apply only a validated issue plan; all skips remain dry."""
    if not LIVE_ISSUES:
        result["mode"] = "log-only"
        result["mutations"] = []
        return
    issue = event.get("issue")
    if not isinstance(issue, dict):
        return
    validate_repository(event)
    number = issue.get("number")
    if not valid_item_number(number):
        raise EventError("item number is invalid")
    item = result.get("item")
    if (
        result.get("status") != "plan"
        or not isinstance(item, dict)
        or item.get("type") != "issue"
        or item.get("number") != number
        or item.get("marker") != MARKER
    ):
        return

    proposed = result.get("proposed")
    if not isinstance(proposed, dict):
        raise EventError("plan payload is invalid")
    form = parse_form(text(issue.get("body"), "issue body"))
    if form is None:
        raise EventError("plan payload is invalid")
    missing = [key for key in ("what_happened", "steps", "version") if is_blank(form[key])]
    labels = proposed.get("labels")
    comments = proposed.get("comments")
    if (
        not isinstance(labels, list)
        or len(labels) != len(set(labels))
        or any(not isinstance(label, str) or label not in ALLOWED_LABELS for label in labels)
        or labels != issue_labels(form)
        or not isinstance(comments, list)
        or len(comments) > 1
    ):
        raise EventError("plan payload is invalid")
    mutations: list[dict[str, Any]] = []
    if labels:
        request_issue_write("labels", number, {"labels": labels}, token)
        mutations.append({"kind": "labels", "count": len(labels)})

    cap = result.get("cap")
    if comments:
        comment = comments[0]
        body = comment.get("body") if isinstance(comment, dict) else None
        if (
            result.get("comment_status") != "proposed"
            or not isinstance(cap, dict)
            or cap.get("state") != "available"
            or not isinstance(body, str)
            or body != issue_comment(missing)
            or body.count(MARKER) != 1
            or comment.get("marker") != MARKER
        ):
            raise EventError("comment plan is invalid")
        request_issue_write("comment", number, {"body": body}, token)
        mutations.append({"kind": "comment", "marker": MARKER})
    result["mode"] = "issues-live"
    result["mutations"] = mutations


def request_discussion_write(
    number: int, node_id: str, body: str, token: str,
    repository: str = FIXED_REPOSITORY,
) -> None:
    """Cross-check and comment on one server-side Ideas discussion."""
    if not valid_item_number(number):
        raise EventError("discussion number is invalid")
    if not isinstance(node_id, str) or not node_id:
        raise EventError("discussion node id is invalid")
    if not token:
        raise EventError("write token is unavailable")
    if os.environ.get("GITHUB_ACTIONS") != "true":
        raise EventError("live writes require GitHub Actions")
    owner, name = parse_repository(repository)
    environment = {**os.environ, "GH_TOKEN": token}
    command = [
        "gh", "api", "graphql", "--hostname", FIXED_API_HOST,
        "--input", "-",
    ]
    lookup = subprocess.run(
        command,
        input=json.dumps({
            "query": GRAPHQL_DISCUSSION_ID,
            "variables": {"owner": owner, "name": name, "number": number},
        }, separators=(",", ":")),
        text=True,
        capture_output=True,
        env=environment,
        check=False,
    )
    if lookup.returncode != 0:
        raise RuntimeError("GitHub discussion lookup failed")
    try:
        response = json.loads(lookup.stdout)
        if not isinstance(response, dict) or response.get("errors"):
            raise EventError("discussion lookup failed closed")
        subject = ((response.get("data") or {}).get("repository") or {}).get("discussion") or {}
        subject_id = subject.get("id")
        category = subject.get("category")
        category_slug = category.get("slug") if isinstance(category, dict) else None
    except (AttributeError, json.JSONDecodeError):
        raise EventError("discussion lookup result is invalid") from None
    if not isinstance(subject_id, str) or not subject_id or subject_id != node_id:
        raise EventError("discussion identity mismatch")
    if category_slug != "ideas":
        raise EventError("discussion category is not Ideas")
    mutation = subprocess.run(
        command,
        input=json.dumps({
            "query": GRAPHQL_ADD_DISCUSSION_COMMENT,
            "variables": {"subject": subject_id, "body": body},
        }, separators=(",", ":")),
        text=True,
        capture_output=True,
        env=environment,
        check=False,
    )
    if mutation.returncode != 0:
        raise RuntimeError("GitHub discussion comment write failed")
    try:
        response = json.loads(mutation.stdout)
        if not isinstance(response, dict) or response.get("errors"):
            raise EventError("discussion write failed closed")
        comment_id = (((response.get("data") or {}).get("addDiscussionComment") or {}).get("comment") or {}).get("id")
    except (AttributeError, json.JSONDecodeError):
        raise EventError("discussion write result is invalid") from None
    if not isinstance(comment_id, str) or not comment_id:
        raise RuntimeError("GitHub discussion comment was not confirmed")


def apply_idea_plan(
    event: dict[str, Any], result: dict[str, Any], token: str,
    repository: str = FIXED_REPOSITORY,
) -> None:
    """Apply exactly one validated E1 comment for an Ideas discussion."""
    discussion = event.get("discussion")
    if not isinstance(discussion, dict) or not LIVE_IDEAS:
        result["mode"] = "log-only"
        result["mutations"] = []
        return
    validate_repository(event, repository)
    number = discussion.get("number")
    if not valid_item_number(number):
        raise EventError("discussion number is invalid")
    category = discussion.get("category")
    item = result.get("item")
    node_id = discussion.get("node_id")
    if (
        not isinstance(category, dict) or category.get("slug") != "ideas"
        or not isinstance(node_id, str) or not node_id
        or is_security(discussion)
    ):
        return
    if (
        result.get("status") != "plan"
        or not isinstance(item, dict)
        or item.get("type") != "discussion"
        or item.get("number") != number
        or item.get("marker") != MARKER
    ):
        return
    proposed = result.get("proposed")
    cap = result.get("cap")
    comments = proposed.get("comments") if isinstance(proposed, dict) else None
    labels = proposed.get("labels") if isinstance(proposed, dict) else None
    if not isinstance(comments, list) or labels != []:
        raise EventError("idea plan payload is invalid")
    if not comments:
        if result.get("comment_status") not in {
            "same-marker", "hourly-cap", "cap-unavailable",
        }:
            raise EventError("idea no-write plan is invalid")
        return
    if len(comments) != 1:
        raise EventError("idea plan payload is invalid")
    comment = comments[0]
    body = comment.get("body") if isinstance(comment, dict) else None
    expected = MARKER + "\n" + sentence(load_sentences(), "E1")
    if (
        result.get("comment_status") != "proposed"
        or not isinstance(cap, dict)
        or cap.get("state") != "available"
        or comment.get("marker") != MARKER
        or body != expected
        or body.count(MARKER) != 1
    ):
        raise EventError("idea comment plan is invalid")
    request_discussion_write(number, node_id, body, token, repository)
    result["mode"] = "ideas-live"
    result["mutations"] = [{"kind": "comment", "marker": MARKER}]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--event-file", required=True, type=Path)
    parser.add_argument("--comments-file", type=Path, help="test fixture; bypasses read-only API comment retrieval")
    parser.add_argument("--apply-issues", action="store_true", help="apply an issue-only plan from GitHub Actions")
    parser.add_argument("--apply-ideas", action="store_true", help="apply an E1-only Ideas plan from GitHub Actions")
    parser.add_argument("--proof-repository", help="same-code Actions proof target; otherwise forbidden")
    args = parser.parse_args(argv)
    try:
        event = json.loads(args.event_file.read_text(encoding="utf-8"))
        event = object_value(event, "event")
        if args.proof_repository:
            if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("GITHUB_REPOSITORY") != args.proof_repository:
                raise EventError("proof repository is not this Actions repository")
            repository = args.proof_repository
        else:
            repository = FIXED_REPOSITORY
        validate_repository(event, repository)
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
            if not valid_item_number(number):
                raise EventError("item number is invalid")
            comments, cap_error = read_comments(event_name, number, repository)
        result = plan(event, comments, repository=repository)
        if cap_error:
            # No comment is safe to propose when duplicate/hour state is
            # unknown. Fixed labels can still follow the plan.
            result["cap"] = {"state": "unavailable", "limit": MAX_COMMENTS_PER_HOUR}
            result["comment_status"] = cap_error
            result["proposed"]["comments"] = []
        if args.apply_issues and isinstance(event.get("issue"), dict):
            apply_issue_plan(event, result, os.environ.get("GH_TOKEN", ""))
        if args.apply_ideas and isinstance(event.get("discussion"), dict):
            apply_idea_plan(event, result, os.environ.get("GH_TOKEN", ""), repository)
        print(json.dumps(result, ensure_ascii=False, sort_keys=True))
        return 0
    except (EventError, OSError, json.JSONDecodeError, RuntimeError) as exc:
        print(json.dumps({"mode": "log-only", "status": "error", "reason": str(exc), "proposed": {"comments": [], "labels": []}, "mutations": []}, sort_keys=True))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
