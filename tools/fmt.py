#!/usr/bin/env python3
"""Format the HTML source of the design pages so that diffs stay small.

Three rules:
  1. One sentence per line in prose.
  2. Literal Unicode characters, not entities (except &nbsp; &lt; &gt; &amp;).
  3. One table cell per line.

The formatter only replaces a run of spaces with a line break, adds a line break between table
cells, or swaps an entity for the character it names. None of these changes how a page renders.
It checks that on every run and refuses to produce output that fails the check.

Usage:
  fmt.py                  read a page on standard input, write the result to standard output
  fmt.py --check PATH...  exit 1 and list the files that are not formatted
  fmt.py --write PATH...  rewrite the files in place

A PATH that is a directory means every .html file under it, skipping `background` directories.
"""
import html
import os
import re
import sys
import unicodedata

KEEP_ENTITIES = {"nbsp", "lt", "gt", "amp"}
ENTITY = re.compile(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|[A-Za-z][A-Za-z0-9]*);")

# comment: left alone.  raw: script and style, left alone.
# verbatim: only entities change inside (line breaks or their absence carry meaning).
TOKEN = re.compile(
    r"""
      (?P<comment><!--.*?-->)
    | (?P<raw><(?P<rawtag>script|style)\b[^>]*>.*?</(?P=rawtag)\s*>)
    | (?P<verbatim><(?P<vtag>pre|svg|textarea|code)\b[^>]*>.*?</(?P=vtag)\s*>)
    | (?P<tag></?[A-Za-z][^>]*>|<![^>]*>)
    | (?P<text>[^<]+|<)
    """,
    re.S | re.X | re.I,
)
INNER = re.compile(r"(?P<tag><[^>]*>)|(?P<text>[^<]+|<)", re.S)

INLINE_CLOSE = r"</(?:strong|em|b|i|a|span|code|sup|sub)>"
INLINE_OPEN = r"<(?:strong|em|b|i|a|span)\b[^>]*>"
BOUNDARY = re.compile(
    r"(?P<end>[.?!])"
    r"(?:" + INLINE_CLOSE + r"|[)\]\"\u201d\u2019])*"
    r"(?P<ws>[ \t]+)"
    r"(?=(?:" + INLINE_OPEN + r"|[(\[\"\u201c\u2018])*(?:[A-Z]|<code\b))"
)
ABBREVIATION = re.compile(r"(?:^|[\s(>])(?:e\.g|i\.e|vs|etc|cf|Fig|Sec|approx|resp|al)$", re.I)
INITIAL = re.compile(r"(?:^|[\s(>])[A-Z]$")  # "A. Shaikhha": an initial, not the end of a sentence
LEADING_NUMBER = re.compile(r"(?:^|>)[ \t]*\d+(?:\.\d+)*$")
CELL_TAG = re.compile(r"<(tr|td|th)\b|</tr\s*>", re.I)


def token_list(src):
    out = []
    for m in TOKEN.finditer(src):
        kind = next(k for k in ("comment", "raw", "verbatim", "tag", "text") if m.group(k) is not None)
        out.append((kind, m.start(), m.end()))
    assert "".join(src[s:e] for _, s, e in out) == src, "tokenizer lost input"
    return out


def literal(m):
    """The character an entity names, when showing it literally is safe and visible."""
    if m.group(1) in KEEP_ENTITIES:
        return m.group(0)
    ch = html.unescape(m.group(0))
    if ch == m.group(0) or len(ch) != 1 or ch in "<>&":
        return m.group(0)
    if unicodedata.category(ch)[0] in "ZCM":  # spaces, control and combining characters stay named
        return m.group(0)
    return ch


def replace_entities(src):
    out = []
    for kind, s, e in token_list(src):
        piece = src[s:e]
        if kind == "text":
            piece = ENTITY.sub(literal, piece)
        elif kind == "verbatim":
            piece = "".join(
                ENTITY.sub(literal, m.group(0)) if m.lastgroup == "text" else m.group(0)
                for m in INNER.finditer(piece)
            )
        out.append(piece)
    return "".join(out)


def line_start(src, pos):
    return src.rfind("\n", 0, pos) + 1


def indent_of(src, pos):
    start = line_start(src, pos)
    return re.match(r"[ \t]*", src[start:]).group(0)


def apply(src, edits):
    """Apply (start, end, replacement) edits, which must not overlap."""
    out, pos = [], 0
    for s, e, text in sorted(edits):
        assert s >= pos, "overlapping edits"
        out += [src[pos:s], text]
        pos = e
    out.append(src[pos:])
    return "".join(out)


def split_cells(src):
    edits = []
    for kind, s, e in token_list(src):
        if kind != "tag":
            continue
        m = CELL_TAG.match(src, s)
        if not m:
            continue
        start = line_start(src, s)
        before = src[start:s]
        if not before.strip():
            continue  # already first on its line
        indent = indent_of(src, s)
        first = CELL_TAG.match(before.lstrip())
        first_is_row = bool(first) and (first.group(1) or "").lower() == "tr"
        first_is_cell = bool(first) and (first.group(1) or "").lower() in ("td", "th")
        is_cell = (m.group(1) or "").lower() in ("td", "th")
        is_row_end = m.group(1) is None
        if is_cell and first_is_row:
            indent += "  "
        elif is_row_end and first_is_cell:
            indent = indent[:-2] if indent.endswith("  ") else indent
        gap = len(before) - len(before.rstrip(" \t"))
        edits.append((s - gap, s, "\n" + indent))
    return apply(src, edits)


def split_sentences(src):
    toks = token_list(src)
    starts = [s for _, s, _ in toks]

    def kind_at(pos):
        lo, hi = 0, len(starts) - 1
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if starts[mid] <= pos:
                lo = mid
            else:
                hi = mid - 1
        return toks[lo][0]

    edits = []
    for m in BOUNDARY.finditer(src):
        end, ws = m.start("end"), m.start("ws")
        if kind_at(end) != "text" or kind_at(ws) != "text":
            continue
        if src[end] == ".":
            if src[max(0, end - 2) : end] == "..":
                continue
            before = src[max(line_start(src, end), end - 40) : end]
            if ABBREVIATION.search(before) or INITIAL.search(before) or LEADING_NUMBER.search(before):
                continue
        edits.append((ws, m.end("ws"), "\n" + indent_of(src, ws)))
    return apply(src, edits)


TABLE_TAG = re.compile(r"[ \t\r\n]*(</?(?:table|thead|tbody|tr|td|th)\b[^>]*>)[ \t\r\n]*", re.I)


def rendered(src):
    """What the browser sees, as far as this formatter could affect it."""
    fixed = [html.unescape(src[s:e]) for kind, s, e in token_list(src) if kind in ("comment", "raw", "verbatim")]
    flow = re.sub(r"[ \t\r\n]+", " ", html.unescape(src))
    return fixed, TABLE_TAG.sub(r"\1", flow)


def format_html(src):
    out = split_sentences(split_cells(replace_entities(src)))
    if rendered(out) != rendered(src):
        raise AssertionError("formatting would change the rendered page; nothing was written")
    return out


def html_files(paths):
    for path in paths:
        if os.path.isdir(path):
            for root, dirs, files in os.walk(path):
                dirs[:] = sorted(d for d in dirs if d != "background")
                for name in sorted(files):
                    if name.endswith(".html"):
                        yield os.path.join(root, name)
        else:
            yield path


def main(argv):
    if not argv:
        sys.stdout.write(format_html(sys.stdin.read()))
        return 0
    mode, paths = argv[0], argv[1:]
    if mode not in ("--check", "--write") or not paths:
        sys.stderr.write(__doc__)
        return 2
    unformatted = 0
    for path in html_files(paths):
        with open(path, encoding="utf-8") as f:
            src = f.read()
        out = format_html(src)
        if out == src:
            continue
        unformatted += 1
        if mode == "--write":
            with open(path, "w", encoding="utf-8") as f:
                f.write(out)
            print(f"formatted {path}")
        else:
            print(f"not formatted: {path}")
    if mode == "--check" and unformatted:
        print("run: tools/fmt.py --write docs")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
