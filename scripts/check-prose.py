#!/usr/bin/env python3
"""Checks the prose of the public pages written to the readme-writing skill's standard.

    python3 -I scripts/check-prose.py            # every marked page
    python3 -I scripts/check-prose.py <file>...  # the files named
    python3 -I scripts/check-prose.py --list     # print the marked pages

A page joins the check through its first line, the comment `<!-- prose-check -->`. A rendered page does
not show that comment. The first line must hold the marker alone, followed by a line feed or by a
carriage return and a line feed.

The check finds the marked pages among the Markdown files that git tracks. The marker sits on the page's own
first line, so a pull request that rewrites a page touches only that page. Finding the pages needs git and a
checkout. A first line that tries to be the marker and is not, such as `<!--prose-check-->`, is reported when the
check finds its pages.
That happens with `--list`, and with no page named.

A page's prose is everything that GitHub shows as text. It excludes the front matter, code blocks,
tables, headings, HTML, comments, link definitions and alert titles. The text of a footnote is prose.

The check reports each of the following, with the file and line:

- a sentence of more than 30 words;
- a paragraph or list item of more than five lines;
- a contraction;
- a commit hash that is not a link;
- a protocol version told as history;
- a code fence that the page leaves open.

A commit hash is a string of 7 to 40 hexadecimal digits that follows the word "commit". Outside a code
span or a link, a hash is also any word of 7 to 40 hexadecimal digits. Such a word must be in one case, and it
must mix digits with the letters a to f.

The check exits 1 when it reports anything. It exits 2 when git cannot list the pages. It also exits 2
when a page cannot be read, or tries to be marked and is not, after it has reported the pages that it
could read.
"""

import os
import re
import subprocess
import sys
from pathlib import Path

# The first line of a page that meets the standard. A page receives it in the pull request that rewrites the page, and
# keeps it afterwards.
MARKER = "<!-- prose-check -->"
# Matches a first line that tries to be the marker and is not. Such a line is a comment whose text starts with the
# check's name, in either order. Examples are `<!--prose-check-->`, `<!-- prose-checked -->` and
# `<!-- check-prose -->`. A comment that mentions the check only further in is not an attempt.
NEAR_MARKER = re.compile(rb"<!--[-\s]*(?:prose[-_ ]?check|check[-_ ]?prose)", re.IGNORECASE)

MAX_WORDS = 30
MAX_LINES = 5

# Matches the opening of a fenced code block. A backtick fence's info string contains no backtick, so a line such
# as ```x``` is an inline code span and not a fence.
FENCE = re.compile(r"^\s*(`{3,}(?=[^`]*$)|~{3,})")
# Matches a closing fence, which contains only its delimiter.
CLOSING_FENCE = re.compile(r"^\s*(`{3,}|~{3,})\s*$")
HEADING = re.compile(r"^\s*#{1,6}(\s|$)")
TABLE_DELIMITER = re.compile(r"^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$")
RULE = re.compile(r"^\s*([-*_])(\s*\1){2,}\s*$")
# Matches a line that contains one HTML tag and nothing else. An autolink, such as `<https://example.com>`, is not a
# tag.
HTML = re.compile(r"^\s*</?([A-Za-z][A-Za-z0-9-]*)(?:\s[^>]*)?/?>\s*$")
# The tags whose line can interrupt a paragraph, as GitHub renders them. `BLOCK_TAGS` lists the tags of HTML blocks
# of the sixth kind, which an opening or a closing tag starts. `OPENING_TAGS` lists those of the first kind, which
# only an opening tag starts. Any other tag alone on a line is part of the paragraph around it.
BLOCK_TAGS = set(
    "address article aside base basefont blockquote body caption center col colgroup dd details dialog dir div dl"
    " dt fieldset figcaption figure footer form frame frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend"
    " li link main menu menuitem nav noframes ol optgroup option p param section source summary table tbody td"
    " tfoot th thead title tr track ul".split()
)
OPENING_TAGS = {"pre", "script", "style", "textarea"}
# Matches a link definition. A definition is a label that is not a footnote's, then a colon, with or without a space
# after the colon.
LINK_DEFINITION = re.compile(r"^\s*\[(?!\^)([^\]]+)\]:")
# Matches the start of a footnote's definition. GitHub shows the definition's text, and the lines indented under it,
# at the foot of the page.
FOOTNOTE = re.compile(r"\[\^[^\]\s]+\]:[ ]*")
# Matches an alert's title, which stands alone on the first line of a quotation. GitHub shows it as the alert's
# heading.
ALERT = re.compile(r"(?i)\[!(?:note|tip|important|warning|caution)\]$")
SETEXT_UNDERLINE = re.compile(r"^ {0,3}(=+|-+)[ \t]*$")
# Matches a list item's marker at the point where a line's containers end. The marker is a bullet, or a number of
# up to nine digits followed by a period or a parenthesis. A space or the end of the line must follow the marker.
ITEM_MARKER = re.compile(r"([-+*]|([0-9]{1,9})[.)])(?=[ ]|$)")

# Matches a code span. The span opens and closes on backtick runs of the same length, and neither run touches
# another backtick.
CODE_SPAN = re.compile(r"(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)")
# Matches an inline link. Its destination may contain one level of parentheses, and its title may be any text in
# quotes.
INLINE_LINK = re.compile(r"!?\[[^\]]*\]\((?:[^()\"]|\"[^\"]*\"|\([^()]*\))*\)")
# Matches a reference link, `[text][label]` or `[text][]`. It renders as a link only when its label is defined.
REFERENCE_LINK = re.compile(r"!?\[([^\]]*)\]\[([^\]]*)\]")
URL = re.compile(r"<https?://[^>]*>|https?://[^\s)>]*[^\s)>.,;:!?'\"]")

# Matches a contraction. A word such as "anyone's" is read as a possessive, which is formal English, so its rarer
# use as a contraction of "is" or "has" passes too. "Let's Encrypt" is the name of a certificate authority, and
# the pattern excludes it.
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
# Matches the present-tense verbs that the rule of an activation may use, as in "the activation of V39 changes".
PRESENT_VERB = re.compile(r"(?i)\s(?:(?:chang|add|introduc|remov|replac|mov)(?:es|s)|drops|brings)\s*$")
# Matches a sentence end before a name that starts in lower case and contains a capital, such as `macOS` or `iOS`.
LOWER_END = re.compile(r"[.!?][\"'’”)\]*_`]*\s+(?=[a-z]+[A-Z])")
SENTENCE_END = re.compile(r"[.!?][\"'’”)\]*_`]*\s+(?=[A-Z0-9(\[\"'‘“`*_])")
# Abbreviations that occur inside a sentence. An abbreviation that can end a sentence, such as "etc." or "ms.", is
# not listed.
ABBREVIATIONS = {"e.g.", "i.e.", "vs.", "cf.", "approx.", "incl.", "fig.", "al."}
# Matches an initialism such as "U.S.", which also occurs inside a sentence.
INITIALISM = re.compile(r"(?:[A-Za-z]\.){2,}")


def indentation(text):
    """Returns the number of spaces at the start of `text`. The caller has already expanded any tabs."""
    return len(text) - len(text.lstrip(" "))


def cells(row):
    """Returns how many cells a table row has. The row's unescaped pipes divide it, except those at its ends."""
    row = row.strip()
    row = row[1:] if row.startswith("|") else row
    row = row[:-1] if row.endswith("|") and not row.endswith("\\|") else row
    return len(re.split(r"(?<!\\)\|", row))


def delimits(text, header):
    """Returns whether `text` is the delimiter row of a table whose header row is `header`. A delimiter row has a pipe
    and as many cells as the header."""
    return "|" in text and bool(TABLE_DELIMITER.match(text)) and cells(text) == cells(header)


def interrupts_html(text):
    """Returns whether `text` is a line of HTML that can interrupt a paragraph.

    Such a line holds one tag of a block-level kind and nothing else.
    """
    tag = HTML.match(text)
    if not tag:
        return False
    name = tag.group(1).lower()
    return name in BLOCK_TAGS or (name in OPENING_TAGS and not text.lstrip().startswith("</"))


def paragraph_text(text):
    """Returns a paragraph line's text. A line that holds one HTML tag and nothing else returns an empty string, because
    the tag's words do not show."""
    return "" if HTML.match(text) else text.strip()


class Page:
    """A page's block structure, read line by line in the way that GitHub's renderer reads it.

    The class reads each line against the stack of quotations and list items that are open above it. Each list
    item has the indentation of its own content. The innermost container holds the current block.

    - `prose` is a list of the page's paragraphs. Each paragraph is a list of (line index, text) pairs.
    - `unclosed` is the index of the opening fence of a code block that the page leaves open at its end.
    - `labels` is the set of the labels of the page's link definitions.
    """

    def __init__(self, lines, skipped=()):
        self.prose, self.unclosed, self.labels = [], None, set()
        # Each open container is a list of three values: its kind, the columns by which its content is indented,
        # and whether it has any content yet. The kinds are a quotation ("quote", 0), a list item ("item") and a
        # footnote's definition ("note", 4).
        self.containers = []
        # The block in the innermost container. It is `None` or one of these tuples: ("paragraph", [(index, text)]),
        # ("fence", character, length, index), ("code",) and ("table",).
        self.leaf = None
        for index, line in enumerate(lines):
            self.read(index, "" if index in skipped else line.expandtabs(4))
        self.close_leaf(at_end=True)

    def close_leaf(self, at_end=False):
        """Ends the innermost block. A paragraph joins the prose. A fence that is still open at the end of the page is
        recorded as unclosed."""
        if self.leaf and self.leaf[0] == "paragraph" and self.leaf[1]:
            self.prose.append(self.leaf[1])
        elif self.leaf and self.leaf[0] == "fence" and at_end:
            self.unclosed = self.leaf[3]
        self.leaf = None

    def read(self, index, line):
        """Reads line `index`, whose tabs the caller has expanded.

        The line continues or opens containers, and it continues, starts or ends a block. A line with text marks every
        container that it reaches as non-empty, except a list item that the line opens with no content.
        """
        self.opened_empty = False
        self.place(index, line)
        if line.strip():
            for container in self.containers[: len(self.containers) - self.opened_empty]:
                container[2] = True

    def place(self, index, line):
        # Find the containers that the line continues. A quotation continues with its marker within three columns. A
        # list item or a footnote continues with the indentation of its content, or with a blank line.
        position, matched = 0, 0
        for kind, width, filled in self.containers:
            rest = line[position:]
            indent = indentation(rest)
            if kind == "quote" and indent <= 3 and rest[indent : indent + 1] == ">":
                position += indent + 1 + (rest[indent + 1 : indent + 2] == " ")
            elif kind != "quote" and not rest.strip() and filled:
                # A blank line continues an item that has content. An item that opened empty ends at a blank line.
                position = len(line)
            elif kind != "quote" and indent >= width:
                position += width
            else:
                break
            matched += 1
        continued = matched == len(self.containers)
        rest = line[position:]
        leaf = self.leaf[0] if self.leaf else None
        # Code continues only inside every container that it began in.
        if leaf == "fence" and continued:
            closing = CLOSING_FENCE.match(rest)
            if indentation(rest) <= 3 and closing and closing.group(1)[0] == self.leaf[1]:
                if len(closing.group(1)) >= self.leaf[2]:
                    self.leaf = None
            return
        if leaf == "code" and continued and (not rest.strip() or indentation(rest) >= 4):
            return
        # Find the quotations and list items that this line opens.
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
            # An item interrupts the paragraph that it would follow only when it has text. An ordered item
            # interrupts only when it starts at 1. When the line leaves a container, the item follows that
            # container instead.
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
        # A line inside fewer containers than the open paragraph continues the paragraph lazily, unless the line
        # starts a block.
        if paragraph and not continued and not opened and body and not starts:
            self.leaf[1].append((index, paragraph_text(rest)))
            return
        # A table runs to a blank line or to the start of another block. Each line in between is a row.
        if leaf == "table" and continued and not opened and body and indent < 4 and not starts:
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
            # The line is the underline of a heading, and the paragraph above is the heading's text.
            self.leaf = None
        elif same and delimits(rest, self.leaf[1][-1][1]):
            # The paragraph's last line is the table's header row, which has as many cells as the delimiter row.
            self.leaf[1].pop()
            self.close_leaf()
            self.leaf = ("table",)
        elif any(p.match(rest) for p in (HEADING, RULE)) or interrupts_html(rest):
            self.close_leaf()
        elif same:
            # A tag of an inline kind, or a line shaped like a link definition, inside a paragraph is part of the
            # paragraph.
            self.leaf[1].append((index, paragraph_text(rest)))
        elif HTML.match(rest):
            self.close_leaf()
        elif LINK_DEFINITION.match(rest):
            self.close_leaf()
            self.labels.add(label_key(LINK_DEFINITION.match(rest).group(1)))
        elif [c[0] for c in self.containers] == ["quote"] and not self.containers[0][2] and ALERT.match(body):
            # An alert's title opens a quotation at the page's margin. The title is not part of the alert's text.
            self.close_leaf()
        else:
            self.close_leaf()
            self.leaf = ("paragraph", [(index, paragraph_text(rest))])


def read_page(lines, skip=0):
    """Returns the page's block structure, ignoring the first `skip` lines.

    As GitHub reads a page, front matter counts only when it starts on the page's first line. After the marker it
    shows as a rule, followed by its text.
    """
    skipped = set(range(skip))
    if skip == 0 and lines[:1] == ["---"] and "---" in (line.strip() for line in lines[1:]):
        end = next(index for index in range(1, len(lines)) if lines[index].strip() == "---")
        skipped.update(range(end + 1))
    return Page(lines, skipped)


def blocks(page, unclosed):
    """Yields each paragraph of the page's prose as a list of (line number, text) pairs.

    The paragraphs include the first paragraph of each list item. The line number of a code fence that is still
    open at the end of the page is appended to `unclosed`.
    """
    if page.unclosed is not None:
        unclosed.append(page.unclosed + 1)
    for block in page.prose:
        yield [(index + 1, text) for index, text in block]


def label_key(label):
    """Returns a reference label in the form that Markdown matches: in lower case, with runs of whitespace collapsed."""
    return " ".join(label.split()).lower()


def mask(text, pattern, keep=None):
    """Replaces each match of `pattern` with spaces, or with the result of `keep`. The replacement has the same length
    as the match, so offsets still map to lines."""

    def blank(match):
        return keep(match) if keep else " " * len(match.group(0))

    return pattern.sub(blank, text)


def version_label(match):
    """Reads a code span that contains only a protocol version as plain text, as in "since `V90`"."""
    if re.fullmatch(r"V\d+", match.group(2)):
        return match.group(0).replace("`", " ")
    return " " * len(match.group(0))


def link_text(match):
    """Reads a link as its text alone. The result has the same length as the link."""
    whole = match.group(0)
    if "](" not in whole:
        return whole.replace("[", " ").replace("]", " ")
    text = whole[whole.index("[") + 1 : whole.index("](")]
    return " " + text + " " * (len(whole) - len(text) - 1)


def one_word(match):
    """Reads a code span as one word by replacing its spaces with underscores.

    The result has the same length as the span.
    """
    return match.group(0).replace(" ", "_")


def check(path, text):
    """Returns the page's findings as `path:line: message` strings."""
    findings, unclosed = [], []
    # The marker occupies the first line, so the page has no front matter.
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
            # What an activation command does is a rule, not history, as in "the activation of V39 changes". A verb
            # in the past tense, as in "the activation of V39 changed", still narrates history.
            before = " ".join(emphasis[max(0, found.start() - 48) : found.start()].split())
            if ACTIVATION.search(before) and PRESENT_VERB.search(found.group(0)):
                continue
            report(found.start(), f"protocol version told as history: {' '.join(found.group(0).split())}")
        # A link counts as the words of its text, and not as the words of its destination or title.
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
    """Returns two lists. The first is the sorted tracked Markdown files under `root` whose first line is the marker.

    The second list has one line for each file that cannot be read, or that tries to be marked and is not. The
    function raises `OSError` or `subprocess.CalledProcessError` when git cannot list the files.
    """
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
            # A file that is deleted from the work tree but still listed in the index is not a page. A symlink
            # whose target is missing is a page that cannot be read.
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
