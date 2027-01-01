#!/usr/bin/env python3
"""Survey one design page: its sections with word counts, and what links to each.

Usage: survey.py docs/index.html        (run from the repo root)

Words exclude figures. Links are counted per file, from pages, issues, code and readmes.
"""
import os
import re
import sys

FIGURE = re.compile(r"<svg.*?</svg>", re.S)
HEAD = re.compile(r"<head>.*?</head>", re.S)
SECTION = re.compile(r"(?=<h[123][ >]|<details[ >]|<footer[ >])")
OPEN_TAG = re.compile(r"<(h[123]|details|footer)([^>]*)>")
TITLE = re.compile(r"<h[123][^>]*>(.*?)</h[123]>|<span class=\"dd-title[^>]*>(.*?)</span>", re.S)


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def words(html):
    return len(re.sub(r"<[^>]+>", " ", FIGURE.sub(" ", html)).split())


def inbound(page):
    """Return {anchor or '': set of files} for every link to `page` from another file."""
    found = {}
    files = ["README.md", "AGENTS.md"]
    for top in ("docs", "issues", "crates", "python", "benchmarks"):
        for root, dirs, names in os.walk(top):
            dirs[:] = [d for d in dirs if d not in ("background", "target", ".venv")]
            files += [os.path.join(root, n) for n in names if n.endswith((".html", ".md", ".rs", ".py"))]
    for path in files:
        if os.path.normpath(path) == page or not os.path.exists(path):
            continue
        text = read(path)
        refs = [(os.path.join(os.path.dirname(path), t), a)
                for t, a in re.findall(r'href="([^"#:]+)(?:#([^"]+))?"', text)]
        refs += re.findall(r"`(docs/[^`\s#]+)(?:#([^`\s]+))?`", text)
        for target, anchor in refs:
            if os.path.normpath(target) == page:
                found.setdefault(anchor, set()).add(path)
    return found


def main(argv):
    if len(argv) != 1 or not os.path.isfile(argv[0]) or not os.path.isdir("docs"):
        sys.stderr.write(__doc__)
        return 2
    page = os.path.normpath(argv[0])
    body = HEAD.sub("", read(page))
    links = inbound(page)
    ids = set()
    print(f"{page}: {words(body)} words\n\nwords  section")
    for part in SECTION.split(body):
        tag = OPEN_TAG.match(part)
        name, attrs = tag.groups() if tag else ("", "")
        title = TITLE.search(part) if tag else None
        label = re.sub(r"<[^>]+>", "", next(filter(None, title.groups()), "")) if title else name or "(header)"
        depth = "  " * (int(name[1]) - 1 if name[:1] == "h" else 2 if name == "details" else 0)
        anchors = re.findall(r'\bid="([^"]+)"', FIGURE.sub("", part))
        ids.update(anchors)
        notes = []
        if "<svg" in part:
            notes.append("figure")
        decisions = len(re.findall(r'class="decision[ "]', part))
        if decisions:
            notes.append(f"{decisions} decisions")
        notes += [f"#{a} <- {len(links[a])}" for a in anchors if a in links]
        print(f"{words(part):5}  {depth}{' '.join(label.split())}" + (f"   [{', '.join(notes)}]" if notes else ""))
    print("\nlinked from:")
    for anchor, files in sorted(links.items()):
        missing = "" if not anchor or anchor in ids else "  (no such anchor)"
        print(f"  {'#' + anchor if anchor else '(page)'}{missing}: {', '.join(sorted(files))}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
