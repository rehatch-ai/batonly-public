#!/usr/bin/env python3
"""Generate the Desk intake sentence table from the approved words.

This script is deliberately a parser, not a second source of wording. Run it
without --check to rewrite intake-sentences.json after docs/bot-words.md has
been approved and changed.
"""

from __future__ import annotations

import argparse
import difflib
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "docs" / "bot-words.md"
OUTPUT = ROOT / "scripts" / "desk" / "intake-sentences.json"


def one_quote(text: str, sentence_id: str) -> str:
    """Read the one approved block quote for a sentence identifier."""
    heading = re.search(
        rf"(?m)^### {re.escape(sentence_id)}\. [^\n]+\n(?P<body>.*?)(?=^### |^## |\Z)",
        text,
        re.S,
    )
    if heading is None:
        raise ValueError(f"missing {sentence_id} in bot-words.md")
    quotes = re.findall(r"(?m)^> (.+)$", heading.group("body"))
    if len(quotes) != 1:
        raise ValueError(f"{sentence_id} must have exactly one quoted sentence")
    return quotes[0]


def generate(source: Path = SOURCE) -> dict[str, str]:
    words = source.read_text(encoding="utf-8")
    if "**Status: approved.**" not in words:
        raise ValueError("bot words are not approved")
    return {key: one_quote(words, key) for key in ("D1", "D3", "E1")}


def rendered(table: dict[str, str]) -> str:
    return json.dumps(table, ensure_ascii=False, indent=2, sort_keys=True) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true", help="fail if the generated file is stale")
    args = parser.parse_args(argv)
    try:
        expected = rendered(generate())
        current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
    except (OSError, ValueError) as exc:
        print(f"desk sentence generation failed: {exc}", file=sys.stderr)
        return 1
    if args.check:
        if current == expected:
            print("desk sentence table is current")
            return 0
        sys.stderr.writelines(
            difflib.unified_diff(
                current.splitlines(keepends=True),
                expected.splitlines(keepends=True),
                fromfile=str(OUTPUT.relative_to(ROOT)),
                tofile="generated",
            )
        )
        return 1
    OUTPUT.write_text(expected, encoding="utf-8")
    print(f"wrote {OUTPUT.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
