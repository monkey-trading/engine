#!/usr/bin/env bash
# Checks scripts/check-prose.py on fixture pages: a page that meets the standard passes, with its front
# matter, code blocks, tables, headings, comments, code spans, links and plain version facts left alone,
# and each rule fails a page that breaks it, at the line where it breaks, with no other finding. Prints
# one line per case and exits 1 if any case fails. It also checks, in a fixture repository, which pages
# the check finds by their marker. Needs Python 3 and git; touches nothing outside a temporary
# directory.
#
# Usage: scripts/check-prose-test.sh

set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
check=(python3 -I "$root/scripts/check-prose.py")
failures=0

# expect <case> <exit status> <the one finding, without its path, or empty> <page text>
expect() {
  local name=$1 status=$2 finding=$3 page="$work/$1.md" got=0
  printf '%s\n' "$4" > "$page"
  "${check[@]}" "$page" > "$work/out" 2>&1 || got=$?
  if [[ "$got" -ne "$status" ]]; then
    echo "FAIL $name: exit $got, not $status"; sed 's/^/     /' "$work/out"; failures=1
  elif [[ -n "$finding" ]] && [[ "$(cat "$work/out")" != "$page:$finding" ]]; then
    echo "FAIL $name: want '$page:$finding'"; sed 's/^/     got: /' "$work/out"; failures=1
  else
    echo "ok   $name"
  fi
}

# A sentence of thirty words is the longest that the check allows. These variables hold sentences of twenty-nine and
# thirty words.
words="two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen"
words+=" seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three twenty-four twenty-five"
words+=" twenty-six twenty-seven twenty-eight twenty-nine"
twenty_nine="One $words"
thirty="$twenty_nine thirty"

# The clean page quotes a sentence in typographic quotation marks, which are text here.
# shellcheck disable=SC1111
expect clean 0 "" "---
title: Front matter that runs on far past thirty words is left out, because front matter is not prose, so it doesn't count here at all, from V90, at 3d2fdb356.
---

# A heading that runs on for well over thirty words is left alone, because a heading is not a sentence that a reader takes in as prose, so it isn't counted

The study measured its proofs at commit [3d2fdb356](https://github.com/monkey-trading/engine/commit/3d2fdb356)
and protocol version V111. Logs at protocol version V98 and later share a family's volume tier. The
address is 0xdeadbeef1234 and the link is https://example.com/deadbeef1234567/page. Words such as
facade and deadbeef are not hashes, nor are 1000000 and the decimals 0.9 and 14.4, as e.g. here.
$thirty.

- A list item, with SP1's proofs, the users' orders and \`a code span that holds it's and from V90\`.
- Code spans hold digests and names, such as \`e3b0c442\` and \`ed25519\`, which are not commits.
- $thirty.

\`\`\`shell
echo \"a code block that doesn't count, from V90, at 3d2fdb356, and runs on for well over thirty words of shell\"
\`\`\`

~~~
another fence that isn't prose either, from V90
~~~

| A table | It's left out, from V90, at 3d2fdb356, with a row that runs on for well over thirty words in its cell |
| --- | --- |

<!-- A comment that isn't prose,
from V90. --> A visible sentence after a comment.

Text before an inline comment. <!-- It isn't prose. -->

> \`\`\`text
> A quoted fence that isn't prose, from V90, at 3d2fdb356.
> \`\`\`

Indented code follows.

    code that isn't prose, from V90, at 3d2fdb356

“$thirty.” $thirty. Logs at protocol versions up to V97 keep separate tiers, and the name Ed25519 is not a hash.
The test stops at 1000000 cycles, signatures are based on \`ed25519\`, and the run was measured in
protocol version V111, using one worker. $thirty.
macOS is a platform. $thirty.

- An item.

      code inside a list item that isn't prose, from V90

<img alt=\"A picture that isn't prose\" src=\"picture.png\">

[it's a link]: https://example.com/a

One.
Two.
Three.
Four.
Five.
___

> A quotation of five lines is prose.
> It is the second line.
> It is the third line.
> It is the fourth line.
> It is the fifth line."

expect sentence 1 "5: sentence of 31 words, over 30: One two three four five six ..." "# Title

Prose.

$thirty \`a code span counts as one word\`."

expect sentence-split 1 "1: sentence of 31 words, over 30: One two three four five six ..." "Short. $thirty extra."

expect sentence-end 0 "" "$thirty. $thirty! $thirty? ($thirty.) Next."

expect url-end 0 "" "Read the [audits](https://example.com/audits). $thirty. See https://example.com/x. $thirty."

expect sentence-ends-on-unit 0 "" "The run took 25 ms. $thirty. It lists files, logs, etc. $thirty."

expect reference-links 0 "" "Measured at [3d2fdb356][measured], [d5cd3f64a][] and [4c370bb].

[measured]: https://github.com/monkey-trading/engine/commit/3d2fdb356
[d5cd3f64a]: https://github.com/monkey-trading/engine/commit/d5cd3f64a
[4c370bb]: https://github.com/monkey-trading/engine/commit/4c370bb"

expect table-without-pipes 0 "" "Head one | Head two, which isn't prose
--- | ---
$thirty $thirty | cell
row | cell
row | cell
row | cell"

expect abbreviation 1 "1: sentence of 31 words, over 30: One two three four five six ..." "$twenty_nine e.g. Two."

expect paragraph 1 "3: paragraph of 6 lines, over 5" "Intro.

One.
Two.
Three.
Four.
Five.
Six."

expect list-item 1 "1: paragraph of 6 lines, over 5" "- One.
  Two.
  Three.
  Four.
  Five.
  Six.
- Seven."

expect quote 1 "1: paragraph of 6 lines, over 5" "> One.
> Two.
> Three.
> Four.
> Five.
> Six."

for contraction in "it's" "don't" "can't" "won't" "you'd" "we're" "I'm" "you'll" "they've" "that's" "isn’t" \
  "when's" "why’s"; do
  expect "contraction-$contraction" 1 "2: contraction: $contraction" "First line.
The rule $contraction apply."
done

expect hash 1 "2: commit hash that is not a link: 3d2fdb356" "First line.
Measured at commit 3d2fdb356 on the host."
expect hash-in-code 1 "1: commit hash that is not a link: d5cd3f64a" "Measured at commit \`d5cd3f64a\`."
expect hash-digits 1 "1: commit hash that is not a link: 1234567" "Measured at commit \`1234567\`."
expect hash-letters 1 "1: commit hash that is not a link: deadbeef" "Measured at commit deadbeef."
expect hash-upper 1 "1: commit hash that is not a link: 3D2FDB356" "Measured at commit 3D2FDB356."
expect hash-upper-bare 1 "1: commit hash that is not a link: 3D2FDB356" "Built with 3D2FDB356 in place."
expect hash-full 1 "1: commit hash that is not a link: 406381072a1b2c3d4e5f60718293a4b5c6d7e8f9" \
  "At 406381072a1b2c3d4e5f60718293a4b5c6d7e8f9."

for phrase in "from V113" "since \`V90\`" "From protocol version V98" "before protocol versions V110" "until V40" \
  "as of V55" "prior to V22" "starting with V60" "pre-V90" "post-V90" "V90 onwards" "V39 changed" \
  "from **V91**" "since _V92_" "added in V93" "introduced in protocol version V94" "V95 adds" "V112 drops" \
  "dropped in V96"; do
  flat="${phrase//[\`*_]/}"
  expect "history-${flat// /-}" 1 "1: protocol version told as history: $flat" "The rule applies $phrase here."
done

expect comment-then-prose 1 "2: contraction: can't" "<!-- A note.
--> The prover can't finish."

expect front-matter-unclosed 1 "2: contraction: can't" "---
The prover can't finish."

expect fence-unclosed 1 "3: code fence never closed" "Text.

\`\`\`\`text
code
\`\`\`"

expect heading-ends-list 0 "" "- An item.

## A heading

    code after the list that isn't prose"

expect tab-indented-code 0 "" "Text.

	code indented by a tab that isn't prose"

expect reference-label 0 "" "Read the [guide][don't use]. $twenty_nine [word][a b c d].

[don't use]: guide.md
[a b c d]: guide.md"

expect initialism 1 "1: sentence of 31 words, over 30: One two three four five six ..." "$twenty_nine U.S. Treasury."

expect inline-triple-backticks 0 "" "\`\`\`Tick\`\`\` is the timer command."

expect mid-line-lower-case 1 "1: sentence of 32 words, over 30: One two three four five six ..." \
  "$twenty_nine etc. and more."

expect wrapped-lower-case 1 "1: sentence of 32 words, over 30: One two three four five six ..." "$twenty_nine etc.
and more."

expect same-line-name 0 "" "$twenty_nine. macOS runs the prover."

expect ordered-continuation 1 "1: sentence of 32 words, over 30: One two three four five six ..." "$twenty_nine
2019) was long."

expect bracketed-abbreviation 1 "1: sentence of 32 words, over 30: One two three four five six ..." \
  "$twenty_nine (e.g. Coinbase) more."

expect hash-double-backticks 1 "1: commit hash that is not a link: d5cd3f64a" "Measured at commit \`\`d5cd3f64a\`\`."

expect history-shortcut-link 1 "1: protocol version told as history: from V98" "Rules apply from [V98].

[V98]: versions.md"

expect fence-with-inner-opener 0 "" "Text.

\`\`\`text
\`\`\`python
the code can't count
\`\`\`"

expect contraction-in-emphasis 1 "1: contraction: can't" "The prover _can't_ finish."

expect hash-in-emphasis 1 "1: commit hash that is not a link: d5cd3f64a" "Measured at _d5cd3f64a_ on the host."

expect history-passive 1 "1: protocol version told as history: V98 was introduced" "V98 was introduced to share tiers."

expect quoted-table 0 "" "> | Head | Head |
> | --- | --- |
> | row | row |
> | row | row |
> | row | row |
> | row | row |"

expect history-starting-in 1 "1: protocol version told as history: Starting in V98" "Starting in V98, stops trail."

expect history-once 1 "1: protocol version told as history: Once V98" "Once V98 activates, stops trail."

expect activation-rule 0 "" "The activation of protocol version V39 changes which ids are missing."

expect history-linked 1 "1: protocol version told as history: from V96" "Tiers apply from [V96](versions.md) on."
expect history-in-version 1 "1: protocol version told as history: In V98" "In V98, family tiers were introduced."

expect history-in-no-comma 1 "1: protocol version told as history: In V98" "In V98 account families began sharing volume."

expect scope-in-later 0 "" "In V98 and later, accounts share one tier."

expect activation-emphasis 0 "" "The activation of *V39* changes which ids are missing."

expect contraction-indefinite 1 "1: contraction: Everything's" "Everything's ready."

expect fenced-list-item 0 "" "- Run this:
- \`\`\`shell
  echo one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three twenty-four twenty-five twenty-six twenty-seven twenty-eight twenty-nine thirty thirty-one
  \`\`\`"

expect setext-heading 0 "" "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three twenty-four twenty-five twenty-six twenty-seven twenty-eight twenty-nine thirty thirty-one
==="

expect setext-heading-dash 0 "" "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three twenty-four twenty-five twenty-six twenty-seven twenty-eight twenty-nine thirty thirty-one
---"

expect code-after-heading 0 "" "# Title
    one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three twenty-four twenty-five twenty-six twenty-seven twenty-eight twenty-nine thirty thirty-one"

missing=0
"${check[@]}" "$work/no-such-page.md" > /dev/null 2>&1 || missing=$?
if [[ "$missing" -eq 2 ]]; then echo "ok   missing page"; else echo "FAIL missing page: exit $missing, not 2"; failures=1; fi

printf 'The prover can'"'"'t finish.\n' > "$work/bad.md"
partial=0
"${check[@]}" "$work/bad.md" "$work/no-such-page.md" > "$work/out" 2> /dev/null || partial=$?
if [[ "$partial" -eq 2 ]] && [[ "$(cat "$work/out")" == "$work/bad.md:1: contraction: can't" ]]; then
  echo "ok   findings before an unreadable page"
else
  echo "FAIL findings before an unreadable page: exit $partial"; sed 's/^/     got: /' "$work/out"; failures=1
fi

# A possessive of an indefinite pronoun is formal English, not a contraction.
expect possessive 0 "" "Anyone's balance and everyone's orders stay their own, as nobody's do."
# "Let's Encrypt" names the certificate authority, and "let's" alone is still a contraction.
expect lets-encrypt 0 "" "The node asks Let’s Encrypt for a certificate, under Let's Encrypt's limits, and Let's
Encrypt answers."
expect lets-encrypt-verb 1 "1: contraction: Let's" "Let's encrypt the key first."
expect lets-alone 1 "1: contraction: Let's" "Let's begin."
# A sentence may scope a rule to versions up to one, or to one version alone.
expect scope-in-earlier 0 "" "In V97 and earlier, logs keep separate tiers."
expect scope-in-only 0 "" "In protocol version V98 only, this fixture uses one account."
expect activating-rule 0 "" "Activating V39 changes which ids are missing."
# An activation told in the past tense narrates.
expect activation-past 1 "1: protocol version told as history: V39 changed" \
  "The activation of V39 changed which ids are missing."
# An undefined reference renders as written, so what it holds is prose.
expect reference-undefined-hash 1 "1: commit hash that is not a link: 3d2fdb356" "Measured at [commit][3d2fdb356]."
expect reference-undefined-label 1 "1: contraction: don't" "Read the [guide][don't use]."
# A code span closes only on a run of its own length, so an unequal pair leaves its text as prose.
expect code-span-unequal 1 "1: contraction: can't" "The prover \`\`can't\` finish."
expect code-span-inner-backtick 0 "" "The span \`\` it's \` here \`\` is code."
# A link counts as its text alone, whatever its title.
expect link-title 0 "" "$twenty_nine [guide](guide.md \"A short guide in four\")."
# A quoted table without outer pipes is a table.
expect quoted-table-without-pipes 0 "" "> Head one | Head two
> --- | ---
> isn't prose | row"
# An underline inside a fenced block makes no heading of the prose before the fence.
expect setext-in-fence 1 "1: contraction: can't" "The prover can't finish.
\`\`\`text
example
---
\`\`\`"

# An activation's rule takes the present tense; "brought" and "onwards" narrate.
expect activation-brought 1 "1: protocol version told as history: V39 brought" "The activation of V39 brought new ids."
expect activation-onwards 1 "1: protocol version told as history: V39 onwards" "Activating V39 onwards, ids are missing."
# A defined reference link reads as its text.
expect history-reference-link 1 "1: protocol version told as history: from V96" "Rules apply from [V96][versions].

[versions]: versions.md"
# Labels match as Markdown matches them, with their whitespace collapsed, and inside quotations.
expect reference-label-spacing 0 "" "Read the [guide][don't   use].

[don't use]: guide.md"
expect reference-quoted-definition 0 "" "> Read the [guide][don't use].
>
> [don't use]: guide.md"
# A link's title may hold parentheses.
expect link-title-parentheses 0 "" "$twenty_nine [guide](guide.md \"A title (with words)\")."
expect scope-in-above 0 "" "In V98 and above, accounts share one tier."
# A fence line inside indented code opens no fence, so a later setext heading stays a heading.
expect indented-fence-then-heading 0 "" "Text.

    \`\`\`

It can't
==="
expect nested-quoted-table 0 "" ">> Head one | Head two
>> --- | ---
>> isn't prose | row"

# A fence under nested quotes is code, whichever its delimiter.
expect nested-quoted-backtick-fence 0 "" ">> \`\`\`text
>> one
>> two isn't prose, from V90
>> three
>> four
>> five
>> six
>> \`\`\`"
expect nested-quoted-tilde-fence 0 "" "> > ~~~
> > isn't prose, from V90, at 3d2fdb356
> > ~~~"
# Under nested quotes, a sentence ends at a line's end, and each list item is its own block.
expect nested-quoted-sentences 0 "" "> > One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen.
> > Sixteen seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three twenty-four."
expect nested-quoted-list 0 "" "> > - one
> > - two
> > - three
> > - four
> > - five
> > - six"
# Indented code in a quote, after a quoted blank line, is code.
expect quoted-indented-code 0 "" "> A sentence.
>
>     echo \"can't\""
# A quotation inside a list item keeps the list open, so the item's next paragraph is prose.
expect quote-in-list-item 1 "4: sentence of 31 words, over 30: One two three four five six ..." "10. A step.
    > **Warning:** read this first.

    $thirty thirty-one."
# A quotation in a list item does not end the list, so the next item starts a block of its own.
expect quote-between-items 0 "" "1. One line.
   Two lines.
   Three lines.
   > A note.
2. Four lines.
   Five lines."
# A \`>\` in indented code is code.
expect prompt-in-indented-code 0 "" "Some text.

    \$ node
    > 1 + 1
    >>> print(\"can't\")"
# A setext heading inside a quotation is a heading, however deep.
expect quoted-setext-heading 0 "" "> Can't stop
> ===
>
> > Won't stop
> > ---"

# Code that ends at a quotation's edge leaves the next line to start a block, so indented text is code.
expect code-out-of-quote 0 "" ">     echo one
>
    echo \"can't\""
expect code-out-of-quote-unspaced 0 "" ">     echo one
    echo \"can't\""
expect code-into-quote 0 "" "Some text.

    echo one
>     echo \"can't\""
# A setext heading's paragraph stops at the heading before it, so the line above that is prose.
expect setext-after-heading 1 "1: contraction: can't" "> The server can't finish.
> # Status
> Next steps
> ==="
# Text that continues a list item lazily is the item's, and an underline cannot continue it.
expect lazy-setext-in-list 1 "2: contraction: can't" "> 1. A step.
> The server can't finish.
> ==="
# A quoted list keeps its indentation, so a continuation paragraph is prose and each item is a block.
expect quoted-list-continuation 1 "3: contraction: can't" "> 10. A step.
>
>     The server can't finish."
expect quoted-list-items 0 "" "> 1. One line.
>    Two lines.
>    Three lines.
> 2. Four lines.
>    Five lines.
>    Six lines."
expect nested-quoted-list-items 0 "" "> > 1. One line.
> >    Two lines.
> >    Three lines.
> > 2. Four lines.
> >    Five lines.
> >    Six lines."

# A setext heading in a quotation inside a list item is a heading.
expect quoted-setext-in-list 0 "" "10. A step.

    > The server can't finish.
    > ==="
# An item that holds a heading has no open paragraph, so the text after it can be a setext heading.
expect setext-after-heading-item 0 "" "> 1. # Status
> The server can't finish.
> ==="
# Text at the margin continues an item's paragraph lazily, so the next item is a block of its own.
expect lazy-list-items 0 "" "1. One line.
Two lines.
Three lines.
2. Four lines.
Five lines.
Six lines."
expect quoted-lazy-list-items 0 "" " > 1. One line.
 > Two lines.
 > Three lines.
 > 2. Four lines.
 > Five lines.
 > Six lines."
# A blank line outside a quotation closes it with its list, so the next quotation's indented text is code.
expect separate-quotations 0 "" "> 1. A step.

>     echo \"can't\""
# A quoted sublist ends, and the list around it goes on, so its next paragraph is prose.
expect quoted-sublist-outer-list 1 "4: contraction: can't" "10. A step.
    > 1. An inner step.

    The server can't finish."

# Quotations and lists nest as GitHub renders them: each line is read against the quotations and list items
# open above it. A `>` indented four columns past a quoted paragraph continues it as text, so no heading follows.
expect indented-quote-mark-continues 1 "1: contraction: can't" "> The server can't finish.
    > ==="

# A line that lazily continues a quoted list item's paragraph keeps the quotations and the item open.
expect lazy-line-in-quoted-item 1 "5: contraction: can't" "10. A step.
    > > 1. Inner.
    Lazy continuation.
    > >
    > >     The server can't finish."

# A quotation at the margin closes the list above it, so indented code after it is code.
expect margin-quote-closes-list 0 "" "10. A step.

> 1. A quoted step.

    echo \"can't\""

# An ordered item other than 1 starts a list after indented code, and its lazy line is no heading.
expect item-after-code 1 "3: contraction: can't" "    echo one
2. A step.
The server can't finish.
==="

# An item numbered 01 starts at 1, so it interrupts a paragraph.
expect zero-padded-item-interrupts 1 "1: contraction: can't" "The server can't finish.
01. A step.
Next steps
==="

# An item that holds a heading has no open paragraph, so a line at the margin after it leaves the list.
expect heading-item-then-margin 0 "" "1. # Status
Outside paragraph.

    echo \"can't\""

# An item opened after a heading starts a list too, whatever its number.
expect item-after-heading 1 "3: contraction: can't" "# Title
2. A step.
The server can't finish.
==="

# A thematic break is no list item, so the indented line after it is code.
expect rule-not-item 0 "" "* * *
      echo \"can't\""

# An empty item cannot interrupt a paragraph, so its marker underlines a heading.
expect empty-item-underlines 0 "" "The server can't finish.
-"

# An item opened empty holds nothing past a blank line, so the indented line after it is code.
expect empty-item-then-code 0 "" "-

    echo \"can't\""

# Up to four spaces after a marker set the item's indentation, so text indented that far is the item's.
expect spaced-item-content 1 "3: contraction: can't" "-   A step.

      The server can't finish."

# Five spaces after a marker open indented code in the item.
expect item-opens-code 0 "" "-     echo \"can't\""

# A table whose rows start with a pipe goes on through a row that does not.
expect table-row-without-pipe 0 "" "| Market | Note |
| --- | --- |
EUR-USD | The cap isn't fixed."

# A table runs to a blank line or the start of another block, so a row without a pipe is a row.
expect table-row-after-pipes 0 "" "Market | Note
--- | ---
EUR-USD isn't capped"

# A list item ends a table, so its text is prose though it holds a pipe.
expect item-ends-table 1 "3: contraction: isn't" "Market | Note
--- | ---
- The cap isn't fixed | below 200x."

# A delimiter cell may hold one hyphen.
expect one-hyphen-delimiter 0 "" "a | b
-|-
It's | here"

# A delimiter row with more or fewer cells than its header makes no table, so the lines are prose.
expect delimiter-cell-count 1 "3: contraction: It's" "a | b | c
--- | ---
It's | here"

# An autolink alone on a line is part of the paragraph around it, so the sentence across it is measured.
expect autolink-line 1 "1: sentence of 33 words, over 30: The report covers every market and ..." "The report covers every market and every fee that the engine charges, and it is published at
<https://example.com/report>
each week with the figures that the operators measured over the previous seven days of trading."

# A paragraph may open with an autolink alone on its line, which is no HTML.
expect autolink-opens-paragraph 1 "1: paragraph of 6 lines, over 5" "<https://example.com/report>
One.
Two.
Three.
Four.
Five."

# An inline tag alone on a line cannot interrupt a paragraph, so the paragraph runs on through it.
expect inline-tag-line 1 "1: paragraph of 6 lines, over 5" "One.
Two.
<br>
Three.
Four.
Five."

# A line shaped as a link definition inside a paragraph is text.
expect definition-in-paragraph 1 "2: contraction: can't" "Some text.
[can't]: https://example.com"

# A footnote's text is prose, its indented lines included, past a blank line too.
expect footnote-text 1 "5: contraction: can't" "A claim.[^1]

[^1]: The source.

    The operator can't change it."

# An alert's title line is not text, so a five-line note is a five-line paragraph.
expect alert-title 0 "" "> [!NOTE]
> One.
> Two.
> Three.
> Four.
> Five."

# A heading or indented code ends a table too.
expect heading-ends-table 1 "4: contraction: It's" "a | b
--- | ---
# Notes
It's prose."
expect code-ends-table 1 "4: contraction: It's" "a | b
--- | ---
    code
It's prose."

# A delimiter row with more cells than its header makes no table either.
expect delimiter-more-cells 1 "3: contraction: It's" "a | b
--- | --- | ---
It's | here | now"

# A line that opens a list item is no delimiter row, though it holds a pipe, so the line under it is the item's.
expect item-not-delimiter 1 "3: contraction: isn't" "| Market | Note |
- | -
EUR-USD | The cap isn't fixed."

# A line that starts with a pipe inside a paragraph is part of it.
expect pipe-line-in-paragraph 1 "2: contraction: isn't" "The prover stops when
| the queue is empty, which isn't rare."

# A block-level tag ends a paragraph, so the text on either side of it is measured apart.
expect block-tag-ends-paragraph 0 "" "One.
Two.
<div>
Three.
Four.
Five."

# A tag's attributes do not show, so the words in them are not prose.
expect tag-attributes-hidden 0 "" "Some text
<img alt=\"It's our logo\" src=\"logo.png\">"

# A closing tag of a block that only its opening tag starts is part of the paragraph around it.
expect closing-pre-in-paragraph 1 "1: paragraph of 6 lines, over 5" "One.
Two.
</pre>
Three.
Four.
Five."

# A line shaped as a link definition inside a paragraph defines no label, so a reference to it stays text.
expect definition-in-paragraph-no-label 0 "" "Rules apply from [V98].
[V98]: versions.md"

# Only a quotation's first line can hold an alert's title.
expect alert-title-later 1 "3: paragraph of 6 lines, over 5" "> Text.
>
> [!NOTE]
> One.
> Two.
> Three.
> Four.
> Five."

# A line that starts with a pipe and has no delimiter row under it is paragraph text.
expect lone-pipe-line 1 "1: contraction: isn't" "| the queue is empty, which isn't rare.
More."

# An alert's title is left out only on the first line of a quotation at the margin, not in one inside a list item.
expect nested-alert-title 1 "1: paragraph of 6 lines, over 5" "- > [!NOTE]
  > One.
  > Two.
  > Three.
  > Four.
  > Five."

# A footnote's definition needs no space after its colon.
expect footnote-no-space 1 "5: contraction: can't" "A claim.[^1]

[^1]:The source.

    The operator can't change it."

# A source tag is a block, so it ends the paragraph above it.
expect source-tag-ends-paragraph 0 "" "One.
Two.
<source>
Three.
Four.
Five."

# A search tag is no block, so the paragraph runs on through it.
expect search-tag-line 1 "1: paragraph of 6 lines, over 5" "One.
Two.
<search>
Three.
Four.
Five."

# A link definition needs no space after its colon, and its line is no prose.
expect definition-no-space 0 "" "See [the docs].

[can't]:https://example.com"

# A marked page's first line is a comment, which the check leaves out, so its findings keep their lines.
expect marker 1 "2: sentence of 31 words, over 30: One two three four five six ..." "<!-- prose-check -->
$thirty extra."

# Front matter counts only on a page's first line, so after the marker it is prose, as GitHub shows it: a
# rule, a paragraph and a list.
expect marker-front-matter 1 "3: contraction: can't" "<!-- prose-check -->
---
description: The prover can't finish on one CPU.
tags:
  - research
---

# Title

Fine."

# In a fixture repository, the check finds the tracked Markdown files whose first line is the marker
# alone, with a line feed or a carriage return and line feed, and checks those with no file named.
repo="$work/repo"
mkdir -p "$repo/scripts" "$repo/docs"
cp "$root/scripts/check-prose.py" "$repo/scripts/"
git -C "$repo" init -q
printf '<!-- prose-check -->\n%s extra.\n' "$thirty" > "$repo/docs/marked.md"
printf '<!-- prose-check -->\r\n# Title\r\n\r\nFine.\r\n' > "$repo/crlf.md"
printf '# Title\n<!-- prose-check -->\n\nThe prover can'"'"'t finish.\n' > "$repo/second-line.md"
printf '<!-- prose-check -->\n\nThe prover can'"'"'t finish.\n' > "$repo/notes.txt"
printf '<!-- prose-check -->\n\nThe prover can'"'"'t finish.\n' > "$repo/untracked.md"
git -C "$repo" add scripts/check-prose.py docs/marked.md crlf.md second-line.md notes.txt
# A tracked page deleted from the work tree is passed over, and a page in a merge conflict, at three
# stages of the index, is listed once.
printf '<!-- prose-check -->\n\nFine.\n' > "$repo/gone.md"
git -C "$repo" add gone.md
rm "$repo/gone.md"
printf '<!-- prose-check -->\n\nFine.\n' > "$repo/conflict.md"
blob=$(git -C "$repo" hash-object -w conflict.md)
printf '100644 %s 1\tconflict.md\n100644 %s 2\tconflict.md\n100644 %s 3\tconflict.md\n' "$blob" "$blob" "$blob" \
  | git -C "$repo" update-index --index-info
listed=$(cd "$work" && python3 -I "$repo/scripts/check-prose.py" --list 2>&1) || listed+=$'\n(exit nonzero)'
if [[ "$listed" == $'conflict.md\ncrlf.md\ndocs/marked.md' ]]; then
  echo "ok   the list is the tracked Markdown files that start with the marker"
else
  echo "FAIL the list is not the tracked marked pages"; printf '     got: %s\n' "$listed"; failures=1
fi
found=0
(cd "$work" && python3 -I "$repo/scripts/check-prose.py") > "$work/out" 2>&1 || found=$?
if [[ "$found" -eq 1 ]] && [[ "$(cat "$work/out")" == "docs/marked.md:2: sentence of 31 words, over 30: One two three four five six ..." ]]; then
  echo "ok   a run with no file named checks the marked pages"
else
  echo "FAIL a run with no file named: exit $found"; sed 's/^/     got: /' "$work/out"; failures=1
fi

# A tracked page that cannot be read, and a first line that is close to the marker but not it, are
# reported, and the run exits 2 after it lists or checks the pages that it found.
odd="$work/odd"
mkdir -p "$odd/scripts"
cp "$root/scripts/check-prose.py" "$odd/scripts/"
git -C "$odd" init -q
printf "<!-- prose-check -->\n\nIt can't finish.\n" > "$odd/good.md"
printf '<!-- prose-check --> with text\n\nFine.\n' > "$odd/near.md"
ln -s . "$odd/folder.md"
printf '<!--Prose-Check-->\n\nFine.\n' > "$odd/tight.md"
printf '# The prose-check marker\n\nFine.\n' > "$odd/heading.md"
printf '<!-- This page documents the prose-check script. -->\n\nFine.\n' > "$odd/comment.md"
printf '<!-- prose-checker -->\n\nFine.\n' > "$odd/longer.md"
printf '<!-- check-prose -->\n\nFine.\n' > "$odd/reversed.md"
printf '<!--- prose-check --->\n\nFine.\n' > "$odd/dashes.md"
ln -s missing-target.md "$odd/dangling.md"
git -C "$odd" add scripts/check-prose.py good.md near.md tight.md folder.md heading.md comment.md longer.md reversed.md dashes.md dangling.md
status=0
(cd "$work" && python3 -I "$odd/scripts/check-prose.py" --list) > "$work/out" 2> "$work/err" || status=$?
if [[ "$status" -eq 2 ]] && [[ "$(cat "$work/out")" == "good.md" ]] && grep -q "^folder.md: cannot read" "$work/err" \
  && grep -q "^dangling.md: cannot read" "$work/err" && grep -q "^near.md: the first line is not the marker" "$work/err" \
  && grep -q "^tight.md: the first line is not the marker" "$work/err" \
  && grep -q "^longer.md: the first line is not the marker" "$work/err" \
  && grep -q "^reversed.md: the first line is not the marker" "$work/err" \
  && grep -q "^dashes.md: the first line is not the marker" "$work/err" \
  && ! grep -qE '^(heading|comment)\.md' "$work/err"; then
  echo "ok   unreadable pages and near markers are reported, and a heading or comment that names the check is not"
else
  echo "FAIL an unreadable page and a near marker: exit $status"; sed 's/^/     got: /' "$work/out" "$work/err"
  failures=1
fi
status=0
(cd "$work" && python3 -I "$odd/scripts/check-prose.py") > "$work/out" 2> "$work/err" || status=$?
if [[ "$status" -eq 2 ]] && grep -q "^folder.md: cannot read" "$work/err" \
  && [[ "$(cat "$work/out")" == "good.md:3: contraction: can't" ]]; then
  echo "ok   a run with no file named checks the pages it found and reports an unreadable page"
else
  echo "FAIL a run with no file named and an unreadable page: exit $status"
  sed 's/^/     got: /' "$work/out" "$work/err"; failures=1
fi

# A near marker on its own fails the run, which still lists and checks the pages that it found.
near="$work/near"
mkdir -p "$near/scripts"
cp "$root/scripts/check-prose.py" "$near/scripts/"
git -C "$near" init -q
printf "<!-- prose-check -->\n\nIt can't finish.\n" > "$near/good.md"
printf '<!--prose-check-->\n\nFine.\n' > "$near/near.md"
git -C "$near" add scripts/check-prose.py good.md near.md
listed=0
(cd "$work" && python3 -I "$near/scripts/check-prose.py" --list) > "$work/out" 2> "$work/err" || listed=$?
status=0
(cd "$work" && python3 -I "$near/scripts/check-prose.py") > "$work/out2" 2> "$work/err2" || status=$?
if [[ "$listed" -eq 2 ]] && [[ "$(cat "$work/out")" == "good.md" ]] && grep -q "^near.md: the first line" "$work/err" \
  && [[ "$status" -eq 2 ]] && [[ "$(cat "$work/out2")" == "good.md:3: contraction: can't" ]] \
  && grep -q "^near.md: the first line" "$work/err2"; then
  echo "ok   a near marker alone fails the run, which still lists and checks the pages it found"
else
  echo "FAIL a near marker alone: --list exit $listed, run exit $status"
  sed 's/^/     got: /' "$work/out" "$work/err" "$work/out2" "$work/err2"; failures=1
fi

# Without git on the PATH, the check cannot find its pages, and says so.
mkdir -p "$work/empty"
status=0
PATH="$work/empty" "$(command -v python3)" -I "$repo/scripts/check-prose.py" --list > /dev/null 2> "$work/err" || status=$?
if [[ "$status" -eq 2 ]] && grep -q "git cannot list the pages" "$work/err"; then
  echo "ok   no git"
else
  echo "FAIL no git: exit $status"; sed 's/^/     got: /' "$work/err"; failures=1
fi

# Outside a git checkout, the check cannot find its pages, and says so.
mkdir -p "$work/bare/scripts"
cp "$root/scripts/check-prose.py" "$work/bare/scripts/"
bare=0
GIT_CEILING_DIRECTORIES="$work" python3 -I "$work/bare/scripts/check-prose.py" --list > /dev/null 2> "$work/out" || bare=$?
if [[ "$bare" -eq 2 ]] && grep -q "git cannot list the pages" "$work/out"; then
  echo "ok   no git checkout"
else
  echo "FAIL no git checkout: exit $bare"; sed 's/^/     got: /' "$work/out"; failures=1
fi

# An empty list fails, so that removing every marker cannot pass.
pages=$("${check[@]}" --list)
if [[ -n "$pages" ]] && (while read -r page; do
  [[ -f "$root/$page" ]] && [[ "$(head -n 1 "$root/$page" | tr -d '\r')" == "<!-- prose-check -->" ]] || exit 1
done <<< "$pages"); then
  echo "ok   every listed page exists and starts with the marker"
else
  echo "FAIL no page is listed, or a listed page does not exist or does not start with the marker"; failures=1
fi

exit "$failures"
