#!/usr/bin/env python3
"""Checks the prose of the public pages written to the readme-writing skill's standard.

    python3 -I scripts/check-prose.py            # every page in PAGES
    python3 -I scripts/check-prose.py <file>...  # the files named
    python3 -I scripts/check-prose.py --list     # print PAGES

A page's prose is everything but its front matter, fenced code blocks, tables, headings, HTML and link
definitions. The check reports, with the file and line, each sentence of more than 30 words, each
paragraph or list item of more than five lines, each contraction, each commit hash that is not a
link, and each protocol version told as history. It exits 1 when it reports anything, and 2 when a
page cannot be read.
"""

import re
import sys
from pathlib import Path

# The pages rewritten to the standard. A page joins in the pull request that rewrites it, and stays.
PAGES = [
    "research/zkvm-replay/README.md",
]

MAX_WORDS = 30
MAX_LINES = 5

FENCE = re.compile(r"^\s*(`{3,}|~{3,})")
HEADING = re.compile(r"^\s*#{1,6}(\s|$)")
TABLE = re.compile(r"^\s*\|")
RULE = re.compile(r"^\s*([-*_])(\s*\1){2,}\s*$")
HTML = re.compile(r"^\s*</?[A-Za-z][^>]*>\s*$")
LINK_DEFINITION = re.compile(r"^\s*\[[^\]]+\]:\s")
LIST_ITEM = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s+")
QUOTE = re.compile(r"^\s*>\s?")

CODE_SPAN = re.compile(r"(`+)(.+?)\1")
LINK = re.compile(r"!?\[[^\]]*\]\([^)]*\)")
URL = re.compile(r"<https?://[^>]*>|https?://[^\s)>]*[^\s)>.,;:!?'\"]")

CONTRACTION = re.compile(
    r"(?i)\b(?:\w+n['’]t|\w+['’](?:re|ve|ll|d|m)|(?:it|that|there|here|what|where|who|let|how|he|she)['’]s)\b"
)
HASH = re.compile(r"\b[0-9a-f]{7,40}\b")
VERSION_HISTORY = re.compile(
    r"(?i:\b(?:from|since|before|until|till|after|prior\s+to|as\s+of|starting\s+(?:at|from|with))"
    r"\s+(?:protocol\s+)?(?:versions?\s+)?)V\d+\b"
    r"|(?i:\b(?:pre|post)-)V\d+\b"
    r"|\bV\d+(?i:\s+(?:onwards?|changed|added|introduced|removed|replaced|dropped|moved))\b"
)
SENTENCE_END = re.compile(r"[.!?][\"')\]*_`]*\s+(?=[A-Z0-9(\[\"'`*_])")
ABBREVIATIONS = {"e.g.", "i.e.", "etc.", "vs.", "cf.", "approx.", "incl.", "no.", "fig.", "al.", "dr.", "mr.", "ms."}


def blocks(lines):
    """Yields each paragraph or list item of prose as a list of (line number, text)."""
    block, fence, comment = [], None, False
    for number, line in enumerate(lines, 1):
        if number == 1 and line.strip() == "---":
            fence = "---"
            continue
        if fence == "---":
            if line.strip() == "---":
                fence = None
            continue
        opened = FENCE.match(line)
        if fence:
            if opened and opened.group(1)[0] == fence[0] and len(opened.group(1)) >= len(fence):
                fence = None
            continue
        if comment:
            comment = "-->" not in line
            continue
        if opened:
            fence = opened.group(1)
        elif line.lstrip().startswith("<!--"):
            comment = "-->" not in line
        elif line.strip() and not any(p.match(line) for p in (HEADING, TABLE, RULE, HTML, LINK_DEFINITION)):
            text = QUOTE.sub("", line, count=1)
            item = LIST_ITEM.match(text)
            if item and block:
                yield block
                block = []
            if text.strip():
                block.append((number, text[item.end() :] if item else text.strip()))
                continue
        if block:
            yield block
        block = []
    if block:
        yield block


def mask(text, pattern, keep=None):
    """Blanks each match of pattern, keeping its length so offsets still map to lines."""

    def blank(match):
        return keep(match) if keep else " " * len(match.group(0))

    return pattern.sub(blank, text)


def version_label(match):
    """A code span holding a protocol version alone, as in "since `V90`", read as plain text."""
    if re.fullmatch(r"V\d+", match.group(2)):
        return match.group(0).replace("`", " ")
    return " " * len(match.group(0))


def one_word(match):
    """A code span read as one word: its spaces joined, its length kept."""
    return match.group(0).replace(" ", "_")


def check(path, text):
    """Returns the page's findings as `path:line: message` strings."""
    findings = []
    for block in blocks(text.splitlines()):
        starts, offset = [], 0
        for number, line in block:
            starts.append((offset, number))
            offset += len(line) + 1
        joined = " ".join(line for _, line in block)

        def line_at(position):
            return max(number for start, number in starts if start <= position)

        def report(position, message):
            findings.append(f"{path}:{line_at(position)}: {message}")

        if len(block) > MAX_LINES:
            report(0, f"paragraph of {len(block)} lines, over {MAX_LINES}")
        without_urls = mask(joined, URL)
        prose = mask(without_urls, CODE_SPAN)
        for found in CONTRACTION.finditer(prose):
            report(found.start(), f"contraction: {found.group(0)}")
        for found in HASH.finditer(mask(mask(joined, LINK), URL)):
            word = found.group(0)
            if re.search(r"\d", word) and re.search(r"[a-f]", word):
                report(found.start(), f"commit hash that is not a link: {word}")
        for found in VERSION_HISTORY.finditer(mask(without_urls, CODE_SPAN, version_label)):
            report(found.start(), f"protocol version told as history: {' '.join(found.group(0).split())}")
        counted = mask(without_urls, CODE_SPAN, one_word)
        start = 0
        for end in [m for m in SENTENCE_END.finditer(counted)] + [None]:
            if end is not None:
                before = counted[start : end.start() + 1].split()
                if before and before[-1].lower() in ABBREVIATIONS:
                    continue
            stop = len(counted) if end is None else end.end()
            words = [w for w in counted[start:stop].split() if re.search(r"[0-9A-Za-z]", w)]
            if len(words) > MAX_WORDS:
                report(start, f"sentence of {len(words)} words, over {MAX_WORDS}: {' '.join(words[:6])} ...")
            start = stop
    return findings


def main(arguments):
    root = Path(__file__).resolve().parent.parent
    if arguments == ["--list"]:
        print("\n".join(PAGES))
        return 0
    paths = [Path(a) for a in arguments] or [root / page for page in PAGES]
    findings = []
    for path in paths:
        try:
            text = path.read_text(encoding="utf-8")
        except OSError as error:
            print(f"{path}: cannot read: {error}", file=sys.stderr)
            return 2
        shown = path.relative_to(root) if path.is_relative_to(root) else path
        findings += check(shown, text)
    print("\n".join(findings) if findings else f"The prose of {len(paths)} page(s) meets the standard.")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
