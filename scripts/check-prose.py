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

A page's prose is everything GitHub shows as text: not its front matter, code blocks, tables,
headings, HTML, comments, link definitions or alert titles. A footnote's text is prose. The check
reports, with the file and line, each sentence of more than 30 words, each paragraph or list item of
more than five lines, each contraction, each commit hash that is not a link, and each protocol
version told as history. A commit hash is a string of 7 to 40 hexadecimal digits that follows the
word "commit". Outside a code span or a link, it is also any word of 7 to 40 hexadecimal digits, in
one case, that mixes digits and the letters a to f. A code fence left open is reported too. The
check exits 1 when it reports anything. It exits 2 when git cannot list the pages, or when a page
cannot be read or tries to be marked and is not, after it has reported the pages that it could read.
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
TABLE_DELIMITER = re.compile(r"^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$")
RULE = re.compile(r"^\s*([-*_])(\s*\1){2,}\s*$")
# A line that holds one HTML tag alone. An autolink, such as `<https://example.com>`, is no tag.
HTML = re.compile(r"^\s*</?([A-Za-z][A-Za-z0-9-]*)(?:\s[^>]*)?/?>\s*$")
# The tags whose line can interrupt a paragraph, as CommonMark's HTML blocks of the sixth kind, opening or
# closing, and of the first kind, opening only; any other tag alone on a line is part of the paragraph around it.
BLOCK_TAGS = set(
    "address article aside base basefont blockquote body caption center col colgroup dd details dialog dir div dl"
    " dt fieldset figcaption figure footer form frame frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend"
    " li link main menu menuitem nav noframes ol optgroup option p param search section summary table tbody td"
    " tfoot th thead title tr track ul".split()
)
OPENING_TAGS = {"pre", "script", "style", "textarea"}
# A link definition: a label that is no footnote's, then a colon and a space.
LINK_DEFINITION = re.compile(r"^\s*\[(?!\^)([^\]]+)\]:\s")
# A footnote's definition, whose text GitHub shows at the page's foot, and the lines indented under it.
FOOTNOTE = re.compile(r"\[\^[^\]\s]+\]:(?: |$)")
# An alert's title, alone on a quotation's first line, which GitHub shows as the alert's heading.
ALERT = re.compile(r"(?i)\[!(?:note|tip|important|warning|caution)\]$")
SETEXT_UNDERLINE = re.compile(r"^ {0,3}(=+|-+)[ \t]*$")
# A list item's marker where a line's containers end: a bullet, or a number of up to nine digits and a period or
# parenthesis, then a space or the end of the line.
ITEM_MARKER = re.compile(r"([-+*]|([0-9]{1,9})[.)])(?=[ ]|$)")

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
# A sentence may also start with a lower-case name that holds a capital, such as `macOS` or `iOS`.
LOWER_END = re.compile(r"[.!?][\"'’”)\]*_`]*\s+(?=[a-z]+[A-Z])")
SENTENCE_END = re.compile(r"[.!?][\"'’”)\]*_`]*\s+(?=[A-Z0-9(\[\"'‘“`*_])")
# Abbreviations that sit inside a sentence. One that can end a sentence, such as "etc." or "ms.", is
# left out.
ABBREVIATIONS = {"e.g.", "i.e.", "vs.", "cf.", "approx.", "incl.", "fig.", "al."}
# An initialism such as "U.S." sits inside a sentence too.
INITIALISM = re.compile(r"(?:[A-Za-z]\.){2,}")


def indentation(text):
    """The columns of spaces that open `text`, its tabs already expanded."""
    return len(text) - len(text.lstrip(" "))


def cells(row):
    """How many cells a table row holds: its unescaped pipes, less those at its ends, divide it."""
    row = row.strip()
    row = row[1:] if row.startswith("|") else row
    row = row[:-1] if row.endswith("|") and not row.endswith("\\|") else row
    return len(re.split(r"(?<!\\)\|", row))


def delimits(text, header):
    """Whether `text` is a table's delimiter row under `header`, with a pipe and as many cells."""
    return "|" in text and bool(TABLE_DELIMITER.match(text)) and cells(text) == cells(header)


def interrupts_html(text):
    """Whether `text` is a line of HTML that can interrupt a paragraph: a tag of a block-level kind alone."""
    tag = HTML.match(text)
    if not tag:
        return False
    name = tag.group(1).lower()
    return name in BLOCK_TAGS or (name in OPENING_TAGS and not text.lstrip().startswith("</"))


def paragraph_text(text):
    """A paragraph line's text, a tag alone on it blanked, since its words do not show."""
    return "" if HTML.match(text) else text.strip()


class Page:
    """A page's block structure, read line by line as GitHub's renderer reads it: each line against the stack of
    quotations and list items open above it, each list item with its content's own indentation, and the block that
    the innermost of them holds. `prose` holds each paragraph as a list of (line index, text); `unclosed` the
    index of the opening fence of a code block the page leaves open at its end; and `labels` the labels of its
    link definitions."""

    def __init__(self, lines, skipped=()):
        self.prose, self.unclosed, self.labels = [], None, set()
        # Each open container is [kind, the columns its content is indented by, whether it holds anything yet]:
        # a quotation ("quote", 0), a list item ("item") or a footnote's definition ("note", 4).
        self.containers = []
        # The innermost container's block: ("paragraph", [(index, text)]), ("fence", character, length, index),
        # ("code",), ("row", text) for a line that starts with a pipe, ("table",) or None.
        self.leaf = None
        for index, line in enumerate(lines):
            self.read(index, "" if index in skipped else line.expandtabs(4))
        self.close_leaf(at_end=True)

    def close_leaf(self, at_end=False):
        """Ends the innermost block: a paragraph joins the prose, and a fence still open at the page's end is
        left unclosed."""
        if self.leaf and self.leaf[0] == "paragraph" and self.leaf[1]:
            self.prose.append(self.leaf[1])
        elif self.leaf and self.leaf[0] == "fence" and at_end:
            self.unclosed = self.leaf[3]
        self.leaf = None

    def read(self, index, line):
        """Reads line `index`, its tabs expanded, into the containers it continues or opens and the block it
        continues, starts or ends. A line with text fills every container it reaches but an item it opens empty."""
        self.opened_empty = False
        self.place(index, line)
        if line.strip():
            for container in self.containers[: len(self.containers) - self.opened_empty]:
                container[2] = True

    def place(self, index, line):
        # The containers the line continues: a quotation by its marker within three columns, a list item or a
        # footnote by its content's indentation or a blank line.
        position, matched = 0, 0
        for kind, width, filled in self.containers:
            rest = line[position:]
            indent = indentation(rest)
            if kind == "quote" and indent <= 3 and rest[indent : indent + 1] == ">":
                position += indent + 1 + (rest[indent + 1 : indent + 2] == " ")
            elif kind != "quote" and not rest.strip() and filled:
                # A blank line continues an item that holds something; one that opened empty ends at it.
                position = len(line)
            elif kind != "quote" and indent >= width:
                position += width
            else:
                break
            matched += 1
        continued = matched == len(self.containers)
        rest = line[position:]
        leaf = self.leaf[0] if self.leaf else None
        # Code goes on only inside every container it began in.
        if leaf == "fence" and continued:
            closing = CLOSING_FENCE.match(rest)
            if indentation(rest) <= 3 and closing and closing.group(1)[0] == self.leaf[1]:
                if len(closing.group(1)) >= self.leaf[2]:
                    self.leaf = None
            return
        if leaf == "code" and continued and (not rest.strip() or indentation(rest) >= 4):
            return
        # New containers: quotations and list items opened on this line.
        paragraph = leaf == "paragraph"
        opened = []
        while True:
            rest = line[position:]
            indent = indentation(rest)
            if indent >= 4:
                break
            after = rest[indent:]
            if after.startswith(">"):
                opened.append(["quote", 0, False])
                position += indent + 1 + (after[1:2] == " ")
                continue
            note = FOOTNOTE.match(after)
            if note:
                opened.append(["note", 4, False])
                position += indent + len(note.group(0))
                continue
            marker = ITEM_MARKER.match(after)
            if not marker or RULE.match(after):
                break
            content = after[marker.end() :]
            # An item interrupts the paragraph it would follow only with text, and an ordered one only when it
            # starts at 1. Past a container the line leaves, it follows that container instead.
            interrupts = paragraph and continued and not opened
            if interrupts and (not content.strip() or (marker.group(2) and int(marker.group(2)) != 1)):
                break
            spaces = indentation(content)
            gap = spaces if 1 <= spaces <= 4 and content.strip() else 1
            opened.append(["item", indent + len(marker.group(0)) + gap, False])
            position = min(len(line), position + indent + len(marker.group(0)) + gap)
            if not content.strip():
                self.opened_empty = True
                break
        rest = line[position:]
        indent = indentation(rest)
        body = rest.strip()
        starts = indent < 4 and (any(p.match(rest) for p in (HEADING, FENCE, RULE)) or interrupts_html(rest))
        # A line inside fewer containers than the open paragraph continues it lazily, unless it starts a block.
        if paragraph and not continued and not opened and body and not starts:
            self.leaf[1].append((index, paragraph_text(rest)))
            return
        # A table runs to a blank line or the start of another block, each line between a row.
        if leaf == "table" and continued and not opened and body and indent < 4 and not starts:
            return
        if leaf == "row" and continued and not opened and indent < 4 and delimits(rest, self.leaf[1]):
            # A delimiter row under a line that starts with a pipe makes that line the table's header.
            self.leaf = ("table",)
            return
        if not continued or opened:
            self.close_leaf()
            del self.containers[matched:]
            self.containers += opened
            paragraph = False
        same = paragraph and self.leaf is not None and self.leaf[0] == "paragraph"
        if not body:
            self.close_leaf()
        elif indent >= 4:
            if same:
                self.leaf[1].append((index, paragraph_text(rest)))
            else:
                self.close_leaf()
                self.leaf = ("code",)
        elif FENCE.match(rest):
            self.close_leaf()
            fence = FENCE.match(rest).group(1)
            self.leaf = ("fence", fence[0], len(fence), index)
        elif same and SETEXT_UNDERLINE.match(rest):
            # The paragraph above is the heading's text.
            self.leaf = None
        elif same and delimits(rest, self.leaf[1][-1][1]):
            # The paragraph's last line is the table's header, with as many cells as the delimiter row.
            self.leaf[1].pop()
            self.close_leaf()
            self.leaf = ("table",)
        elif any(p.match(rest) for p in (HEADING, RULE)) or interrupts_html(rest):
            self.close_leaf()
        elif same:
            # A tag of an inline kind or a link definition's shape inside a paragraph is part of it.
            self.leaf[1].append((index, paragraph_text(rest)))
        elif TABLE.match(rest):
            self.close_leaf()
            self.leaf = ("row", body)
        elif HTML.match(rest):
            self.close_leaf()
        elif LINK_DEFINITION.match(rest):
            self.close_leaf()
            self.labels.add(label_key(LINK_DEFINITION.match(rest).group(1)))
        elif self.containers and self.containers[-1][0] == "quote" and not self.containers[-1][2] and ALERT.match(body):
            # An alert's title opens its quotation and is no part of the alert's text.
            self.close_leaf()
        else:
            self.close_leaf()
            self.leaf = ("paragraph", [(index, paragraph_text(rest))])


def read_page(lines, skip=0):
    """The page's block structure past its first `skip` lines. Front matter counts only on a page's first line,
    as GitHub reads it: after the marker it shows as a rule and the text below it."""
    skipped = set(range(skip))
    if skip == 0 and lines[:1] == ["---"] and "---" in (line.strip() for line in lines[1:]):
        end = next(index for index in range(1, len(lines)) if lines[index].strip() == "---")
        skipped.update(range(end + 1))
    return Page(lines, skipped)


def blocks(page, unclosed):
    """Yields each paragraph of the page's prose, a list item's first one included, as a list of (line number,
    text).

    The line of a code fence still open at the end of the page is left in `unclosed`."""
    if page.unclosed is not None:
        unclosed.append(page.unclosed + 1)
    for block in page.prose:
        yield [(index + 1, text) for index, text in block]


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
    # The marker takes the first line, so the page has no front matter.
    skip = 1 if text.split("\n", 1)[0].rstrip("\r") == MARKER else 0
    text = re.sub(r"<!--.*?-->", lambda m: "\n" * m.group(0).count("\n"), text, flags=re.S)
    page = read_page(text.splitlines(), skip)
    labels = page.labels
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
    for block in blocks(page, unclosed):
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
