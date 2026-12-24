#!/usr/bin/env python3
"""Checks the prose of the public pages written to the readme-writing skill's standard.

    python3 -I scripts/check-prose.py            # every marked page
    python3 -I scripts/check-prose.py <file>...  # the files named
    python3 -I scripts/check-prose.py --list     # print the marked pages

A page joins the check by its first line, the comment `<!-- prose-check -->`, which a rendered page
does not show. The line holds the marker alone, with a line feed or a carriage return and line feed
after it. The check finds the marked pages among the Markdown files that git tracks, so a pull
request that rewrites a page touches only that page. Finding them needs git and a checkout. A first
line that tries to be the marker and is not, such as `<!--prose-check-->`, is reported when the check
finds its pages, with `--list` or with no page named.

A page's prose is everything but its front matter, code blocks, tables, headings, HTML, comments and
link definitions. The check reports, with the file and line, each sentence of more than 30 words,
each paragraph or list item of more than five lines, each contraction, each commit hash that is not
a link, and each protocol version told as history. A commit hash is a string of 7 to 40 hexadecimal
digits that follows the word "commit". Outside a code span or a link, it is also any word of 7 to
40 hexadecimal digits, in one case, that mixes digits and the letters a to f. A code fence left
open is reported too. The check exits 1 when it reports anything. It exits 2 when git cannot list
the pages, or when a page cannot be read or tries to be marked and is not, after it has reported the
pages that it could read.
"""

import os
import re
import subprocess
import sys
from pathlib import Path

# The first line of a page rewritten to the standard. A page takes it in the pull request that
# rewrites it, and keeps it.
MARKER = "<!-- prose-check -->"
# A first line that tries to be the marker and is not: a comment whose text starts with the check's
# name, in either order, such as `<!--prose-check-->`, `<!-- prose-checked -->` or `<!-- check-prose -->`.
# A comment that only mentions the check further in is no attempt.
NEAR_MARKER = re.compile(rb"<!--[-\s]*(?:prose[-_ ]?check|check[-_ ]?prose)", re.IGNORECASE)

MAX_WORDS = 30
MAX_LINES = 5

# A backtick fence's info string holds no backtick, so a line such as ```x``` is an inline span.
FENCE = re.compile(r"^\s*(`{3,}(?=[^`]*$)|~{3,})")
# A closing fence holds its delimiter alone.
CLOSING_FENCE = re.compile(r"^\s*(`{3,}|~{3,})\s*$")
HEADING = re.compile(r"^\s*#{1,6}(\s|$)")
TABLE = re.compile(r"^\s*\|")
TABLE_DELIMITER = re.compile(r"^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)*\|?\s*$")
RULE = re.compile(r"^\s*([-*_])(\s*\1){2,}\s*$")
HTML = re.compile(r"^\s*</?[A-Za-z][^>]*>\s*$")
LINK_DEFINITION = re.compile(r"^\s*\[[^\]]+\]:\s")
SETEXT_UNDERLINE = re.compile(r"^ {0,3}(=+|-+)[ \t]*$")
LIST_ITEM = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s+")
QUOTE = re.compile(r"^\s*>\s?")

# A code span opens and closes on backtick runs of one length, neither run touching another backtick.
CODE_SPAN = re.compile(r"(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)")
# An inline link's destination may hold one level of parentheses, and its title any text in quotes.
INLINE_LINK = re.compile(r"!?\[[^\]]*\]\((?:[^()\"]|\"[^\"]*\"|\([^()]*\))*\)")
# A reference link, `[text][label]` or `[text][]`, which renders as a link only when its label is defined.
REFERENCE_LINK = re.compile(r"!?\[([^\]]*)\]\[([^\]]*)\]")
URL = re.compile(r"<https?://[^>]*>|https?://[^\s)>]*[^\s)>.,;:!?'\"]")

# "Anyone's" and the like are read as possessives, which are formal English, so their rarer use as a
# contraction of "is" or "has" passes too. "Let's Encrypt" is the certificate authority's name.
CONTRACTION = re.compile(
    r"(?i)\b(?:\w+n['’]t|\w+['’](?:re|ve|ll|d|m)|(?:it|that|there|here|what|where|when|why|who|let|how|he|she"
    r"|(?:every|some|no|any)thing)['’]s)\b(?<!\blet['’]s(?=\s+(?-i:Encrypt)\b))"
)
HASH = re.compile(r"\b(?:[0-9a-f]{7,40}|[0-9A-F]{7,40})\b")
COMMIT = re.compile(r"(?i:\bcommits?)\s+[`*_]*([0-9a-f]{7,40}|[0-9A-F]{7,40})\b")
VERSION_HISTORY = re.compile(
    r"(?i:\b(?:from|since|before|until|till|after|once|prior\s+to|as\s+of"
    r"|(?:starting|beginning)\s+(?:at|from|with|in))"
    r"\s+(?:protocol\s+)?(?:versions?\s+)?)V\d+\b"
    r"|(?i:\b(?:pre|post)-)V\d+\b"
    r"|\bV\d+(?i:\s+(?:onwards?|brought|brings|(?:chang|add|introduc|remov|replac|mov)(?:ed|es|s)|dropped|drops))\b"
    r"|(?i:\b(?:(?:chang|add|introduc|remov|replac|mov)(?:ed|es|s)|dropped|drops)\s+(?:in|at|with|by)"
    r"\s+(?:protocol\s+)?(?:versions?\s+)?)V\d+\b"
    r"|(?:^|(?<=[.!?]\s))In\s+(?:protocol\s+)?(?:versions?\s+)?V\d+\b"
    r"(?!\s+(?:and|or)\s+(?:later|earlier|above|below|newer|older|after|before)\b)(?!\s+only\b)"
    r"(?!\s*(?:to|through|-|–)\s*V?\d)"
    r"|\bV\d+(?i:\s+(?:was|were|has\s+been|have\s+been|had\s+been)\s+"
    r"(?:(?:chang|add|introduc|remov|replac|mov|drop|releas|ship|launch)(?:ed|ped)))\b"
)
ACTIVATION = re.compile(r"(?i)\b(?:activation of|activating)(?: protocol)?(?: version)?\s*$")
# The present-tense verbs that an activation's rule may take: "the activation of V39 changes".
PRESENT_VERB = re.compile(r"(?i)\s(?:(?:chang|add|introduc|remov|replac|mov)(?:es|s)|drops|brings)\s*$")
# Quotation marks at the start of a line, at any depth.
QUOTES = re.compile(r"^(?:\s*>)+\s?")
# A sentence may also start with a lower-case name that holds a capital, such as `macOS` or `iOS`.
LOWER_END = re.compile(r"[.!?][\"'’”)\]*_`]*\s+(?=[a-z]+[A-Z])")
SENTENCE_END = re.compile(r"[.!?][\"'’”)\]*_`]*\s+(?=[A-Z0-9(\[\"'‘“`*_])")
# Abbreviations that sit inside a sentence. One that can end a sentence, such as "etc." or "ms.", is
# left out.
ABBREVIATIONS = {"e.g.", "i.e.", "vs.", "cf.", "approx.", "incl.", "fig.", "al."}
# An initialism such as "U.S." sits inside a sentence too.
INITIALISM = re.compile(r"(?:[A-Za-z]\.){2,}")


def table_lines(lines):
    """The line numbers of tables, with or without outer pipes: a header, its delimiter row and its body.
    A table inside a quotation is read without its quotation marks."""
    depths = [line[: len(QUOTES.match(line).group(0)) if QUOTES.match(line) else 0].count(">") for line in lines]
    lines = [QUOTES.sub("", line) for line in lines]
    numbers = set()
    for index, line in enumerate(lines[1:], 1):
        depth = depths[index]
        if "|" in line and "|" in lines[index - 1] and depths[index - 1] == depth and TABLE_DELIMITER.match(line):
            end = index + 1
            while end < len(lines) and lines[end].strip() and "|" in lines[end] and depths[end] == depth:
                end += 1
            numbers.update(range(index, end + 1))
    return numbers


def fenced_lines(lines):
    """The indexes of the lines of fenced code blocks, their fences included."""
    numbers, fence = set(), None
    for index, line in enumerate(lines):
        unquoted = QUOTE.sub("", line)
        marker = LIST_ITEM.match(unquoted)
        if fence:
            numbers.add(index)
            closed = CLOSING_FENCE.match(unquoted)
            if closed and closed.group(1)[0] == fence[0] and len(closed.group(1)) >= len(fence):
                fence = None
            continue
        expanded = unquoted.expandtabs(4)
        if not marker and len(expanded) - len(expanded.lstrip(" ")) >= 4:
            continue  # Indented code holds no fence.
        opened = FENCE.match(unquoted) or (marker and FENCE.match(unquoted[marker.end() :]))
        if opened:
            fence = opened.group(1)
            numbers.add(index)
    return numbers


def setext_lines(lines):
    """The line numbers of setext headings: a paragraph at the margin and the underline below it. Neither
    the underline nor the paragraph lies in a fenced code block."""
    numbers = set()
    fenced = fenced_lines(lines)
    for index, line in enumerate(lines[1:], 1):
        above = lines[index - 1]
        if (
            index not in fenced
            and index - 1 not in fenced
            and SETEXT_UNDERLINE.match(line)
            and above.strip()
            and above[:1] not in (" ", "\t")
            and not any(p.match(above) for p in (LIST_ITEM, HEADING, TABLE, RULE, FENCE, QUOTE))
        ):
            start = index - 1
            while (
                start > 0
                and start - 1 not in fenced
                and lines[start - 1].strip()
                and lines[start - 1][:1] not in (" ", "\t")
            ):
                start -= 1
            numbers.update(range(start + 1, index + 2))
    return numbers


def blocks(lines, unclosed, skip=0):
    """Yields each paragraph or list item of prose as a list of (line number, text), past the first
    `skip` lines, which front matter may follow.

    The line of a code fence still open at the end of the page is left in `unclosed`."""
    block, fence, code, in_list, list_indent, blank = [], None, 0, False, 0, True
    tables = table_lines(lines)
    headings = setext_lines(lines)
    front = lines[skip : skip + 1] == ["---"] and "---" in (line.strip() for line in lines[skip + 1 :])
    for number, line in enumerate(lines, 1):
        if number <= skip:
            continue
        if front:
            front = number == skip + 1 or line.strip() != "---"
            continue
        unquoted = QUOTE.sub("", line)
        marker = LIST_ITEM.match(unquoted)
        opened = FENCE.match(unquoted) or (marker and FENCE.match(unquoted[marker.end() :]))
        if fence:
            closed = CLOSING_FENCE.match(unquoted)
            if closed and closed.group(1)[0] == fence[0] and len(closed.group(1)) >= len(fence):
                fence = None
                blank = True
                unclosed.clear()
            continue
        expanded = line.expandtabs(4)
        indent = len(expanded) - len(expanded.lstrip(" "))
        if code and (not line.strip() or indent >= code):
            continue
        threshold = list_indent + 4 if in_list else 4
        code = threshold if blank and line.strip() and indent >= threshold else 0
        blank = not line.strip()
        if code:
            continue
        outside = line.strip() and line[:1] not in (" ", "\t")
        if opened:
            fence = opened.group(1)
            unclosed.append(number)
            in_list = bool(marker) or (in_list and not outside)
            if marker:
                list_indent = marker.end()
        elif (
            line.strip()
            and number not in tables
            and number not in headings
            and not any(p.match(unquoted) for p in (HEADING, TABLE, RULE, HTML, LINK_DEFINITION))
        ):
            text = QUOTE.sub("", line, count=1)
            item = LIST_ITEM.match(text)
            # An ordered item other than 1 cannot interrupt a paragraph, so "2019) ..." continues one.
            if item and block and not in_list and re.match(r"\s*\d", text) and not re.match(r"\s*1[.)]", text):
                item = None
            in_list = bool(item) or (in_list and line[:1] in (" ", "\t"))
            if item:
                list_indent = item.end()
            if item and block:
                yield block
                block = []
            if text.strip():
                block.append((number, text[item.end() :] if item else text.strip()))
                continue
        else:
            # Indented code may follow a heading, a table or a rule directly.
            blank = blank or bool(line.strip())
            if outside:
                # A heading, table, rule, HTML line or link definition at the margin ends a list.
                in_list = False
        if block:
            yield block
        block = []
    if block:
        yield block


def label_key(label):
    """A reference label as Markdown matches it: case folded, its whitespace collapsed."""
    return " ".join(label.split()).lower()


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


def link_text(match):
    """A link read as its text alone, its length kept."""
    whole = match.group(0)
    if "](" not in whole:
        return whole.replace("[", " ").replace("]", " ")
    text = whole[whole.index("[") + 1 : whole.index("](")]
    return " " + text + " " * (len(whole) - len(text) - 1)


def one_word(match):
    """A code span read as one word: its spaces joined, its length kept."""
    return match.group(0).replace(" ", "_")


def check(path, text):
    """Returns the page's findings as `path:line: message` strings."""
    findings, unclosed = [], []
    # The marker, on the first line, comes before any front matter.
    skip = 1 if text.split("\n", 1)[0].rstrip("\r") == MARKER else 0
    text = re.sub(r"<!--.*?-->", lambda m: "\n" * m.group(0).count("\n"), text, flags=re.S)
    lines = text.splitlines()
    fenced = fenced_lines(lines)
    labels = set()
    for index, line in enumerate(lines):
        if index in fenced:
            continue
        body = QUOTES.sub("", line)
        body = body[LIST_ITEM.match(body).end() :] if LIST_ITEM.match(body) else body
        defined = re.match(r"\s*\[([^\]]+)\]:\s", body)
        if defined:
            labels.add(label_key(defined.group(1)))
    shortcut = re.compile(r"\[([^\]]+)\](?![\[(])")

    def resolved(match):
        """Whether a reference link's label, or its text when the label is empty, is defined."""
        return label_key(match.group(2) or match.group(1)) in labels

    def hide_label(match):
        """A defined reference link read as `[text]`, its label blanked; an undefined one as written."""
        whole = match.group(0)
        if not resolved(match):
            return whole
        cut = whole.index("][") + 1
        return whole[:cut] + " " * (len(whole) - cut)

    def hide_link(match):
        """A defined reference link blanked whole; an undefined one as written."""
        return " " * len(match.group(0)) if resolved(match) else match.group(0)

    def reference_text(match):
        """A defined reference link read as its text alone; an undefined one as written."""
        if not resolved(match):
            return match.group(0)
        text = match.group(1)
        start = match.group(0).index("[") + 1
        return " " * start + text + " " * (len(match.group(0)) - start - len(text))
    for block in blocks(text.splitlines(), unclosed, skip):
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
        without_urls = REFERENCE_LINK.sub(hide_label, mask(joined, URL))
        # Emphasis markers are not part of a word, so `_can't_` is still a contraction.
        prose = re.sub(r"[*_]", " ", mask(without_urls, CODE_SPAN))
        for found in CONTRACTION.finditer(prose):
            report(found.start(), f"contraction: {found.group(0)}")
        linked = mask(REFERENCE_LINK.sub(hide_link, mask(joined, INLINE_LINK)), URL)
        linked = shortcut.sub(lambda m: " " * len(m.group(0)) if label_key(m.group(1)) in labels else m.group(0), linked)
        bare = re.sub(r"[*_]", " ", mask(linked, CODE_SPAN))
        hashes = {m.start(): m.group(0) for m in HASH.finditer(bare) if re.search(r"\d", m.group(0))}
        hashes = {at: word for at, word in hashes.items() if re.search(r"[a-fA-F]", word)}
        hashes.update({m.start(1): m.group(1) for m in COMMIT.finditer(linked)})
        for at, word in sorted(hashes.items()):
            report(at, f"commit hash that is not a link: {word}")
        referenced = REFERENCE_LINK.sub(reference_text, mask(joined, URL))
        unlinked = shortcut.sub(
            lambda m: " " + m.group(1) + " " if label_key(m.group(1)) in labels else m.group(0), referenced
        )
        texts = mask(unlinked, INLINE_LINK, link_text)
        emphasis = re.sub(r"[*_]", " ", mask(texts, CODE_SPAN, version_label))
        for found in VERSION_HISTORY.finditer(emphasis):
            # What an activation command does is a rule, not history: "the activation of V39 changes". A
            # verb in the past tense, "the activation of V39 changed", still narrates.
            before = " ".join(emphasis[max(0, found.start() - 48) : found.start()].split())
            if ACTIVATION.search(before) and PRESENT_VERB.search(found.group(0)):
                continue
            report(found.start(), f"protocol version told as history: {' '.join(found.group(0).split())}")
        # A link counts as the words of its text, not of its destination or title.
        counted = mask(mask(without_urls, INLINE_LINK, link_text), CODE_SPAN, one_word)
        start = 0
        ends = list(SENTENCE_END.finditer(counted)) + list(LOWER_END.finditer(counted))
        for end in sorted(ends, key=lambda m: m.start()) + [None]:
            if end is not None:
                before = counted[start : end.start() + 1].split()
                last = before[-1].lstrip("([{\"'‘“*_") if before else ""
                if last and (last.lower() in ABBREVIATIONS or INITIALISM.fullmatch(last)):
                    continue
            stop = len(counted) if end is None else end.end()
            words = [w for w in counted[start:stop].split() if re.search(r"[0-9A-Za-z]", w)]
            if len(words) > MAX_WORDS:
                opening = " ".join(without_urls[start:stop].split()[:6])
                report(start, f"sentence of {len(words)} words, over {MAX_WORDS}: {opening} ...")
            start = stop
    if unclosed:
        findings.append(f"{path}:{unclosed[-1]}: code fence never closed")
    return findings


def marked_pages(root):
    """The tracked Markdown files under `root` whose first line is the marker, sorted, and a line for
    each that cannot be read. Raises `OSError` or `subprocess.CalledProcessError` when git cannot
    list the files."""
    tracked = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--deduplicate", "--", "*.md"], capture_output=True, check=True
    ).stdout.decode("utf-8", "surrogateescape")
    pages, unreadable = [], []
    marker = MARKER.encode()
    for name in sorted(filter(None, tracked.split("\0"))):
        try:
            with open(root / name, "rb") as page:
                first = page.readline()
        except OSError as error:
            # A file deleted from the work tree, though the index still lists it, is no page. A
            # symlink whose target is missing is a page that cannot be read.
            if isinstance(error, FileNotFoundError) and not os.path.lexists(root / name):
                continue
            unreadable.append(f"{name}: cannot read: {error}")
            continue
        if first in (marker, marker + b"\n", marker + b"\r\n"):
            pages.append(name)
        elif NEAR_MARKER.match(first.lstrip(b"\xef\xbb\xbf \t")):
            unreadable.append(f"{name}: the first line is not the marker {MARKER} alone")
    return pages, unreadable


def main(arguments):
    root = Path(__file__).resolve().parent.parent
    try:
        pages, unreadable = marked_pages(root) if arguments in ([], ["--list"]) else ([], [])
    except subprocess.CalledProcessError as error:
        print(f"git cannot list the pages: {error.stderr.decode('utf-8', 'replace').strip()}", file=sys.stderr)
        return 2
    except OSError as error:
        print(f"git cannot list the pages: {error}", file=sys.stderr)
        return 2
    if arguments == ["--list"]:
        if pages:
            print("\n".join(pages))
        if unreadable:
            print("\n".join(unreadable), file=sys.stderr)
            return 2
        return 0
    paths = [Path(a) for a in arguments] or [root / page for page in pages]
    findings = []
    for path in paths:
        try:
            text = path.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError) as error:
            unreadable.append(f"{path}: cannot read: {error}")
            continue
        shown = path.relative_to(root) if path.is_relative_to(root) else path
        findings += check(shown, text)
    if findings or not unreadable:
        print("\n".join(findings) if findings else f"The prose of {len(paths)} page(s) meets the standard.")
    if unreadable:
        print("\n".join(unreadable), file=sys.stderr)
        return 2
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
