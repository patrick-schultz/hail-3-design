#!/usr/bin/env python3
"""Check the design pages.

For every .html page under the docs directory (skipping `background`):
  - tags are balanced and ids are unique;
  - inline SVG figures are well-formed;
  - every link, stylesheet and script reference points at a file that exists, and every
    #anchor points at an id on the target page;
  - no relative link leaves the docs directory, which is all that is published: a file elsewhere in
    the repo, such as an issue, is linked by its address on GitHub, and has to exist here;
  - the page has no <style> block and no inline <script>;
  - every decision block has an id and a title.
For every issue, a .md file under `issues/` beside the docs directory:
  - every `docs/...` and `issues/...` path it names exists, with its #anchor;
  - a `Decides:` line names open decision blocks, and each block's page links back to the issue.
For the repo: no GLOSSARY.md exists (the glossary is docs/glossary.html).

Usage:
  check.py DOCS_DIR              run the checks; exit 1 on any error
  check.py --decisions DOCS_DIR  list every decision block: page, id, open or decided, title
  check.py --open DOCS_DIR       list only the open decision blocks
  check.py --work DOCS_DIR       list the work to pick from: open decisions, issues
"""
import os
import re
import sys
import xml.etree.ElementTree as ET
from html.parser import HTMLParser

VOID = {"meta", "br", "hr", "img", "input", "link", "line", "rect", "circle", "path", "polygon"}
ON_GITHUB = "https://github.com/patrick-schultz/hail-3-design/blob/main/"
FORBIDDEN_FILES = {"GLOSSARY.md", "GLOSSARY-MAP.md", "CONTEXT.md", "CONTEXT-MAP.md"}


class Page(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.stack, self.errors, self.ids, self.refs = [], [], set(), []
        self.decisions = []  # [id, is_open, title]
        self.in_title = False

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        classes = (a.get("class") or "").split()
        if "id" in a:
            if a["id"] in self.ids:
                self.errors.append(f"duplicate id {a['id']}")
            self.ids.add(a["id"])
        if tag == "a" and a.get("href"):
            self.refs.append(a["href"])
        if tag == "link" and a.get("href"):
            self.refs.append(a["href"])
        if tag in ("script", "img") and a.get("src"):
            self.refs.append(a["src"])
        if tag == "style":
            self.errors.append(f"<style> block at line {self.getpos()[0]}: use assets/style.css")
        if tag == "script" and not a.get("src"):
            self.errors.append(f"inline <script> at line {self.getpos()[0]}: use assets/doc.js")
        if "decision" in classes:
            if not a.get("id"):
                self.errors.append(f"decision block without an id at line {self.getpos()[0]}")
            self.decisions.append([a.get("id", "?"), "open" in classes, None])
        if "decision-title" in classes and self.decisions and self.decisions[-1][2] is None:
            self.decisions[-1][2] = ""
            self.in_title = True
            self.title_depth = len(self.stack)
        if tag not in VOID:
            self.stack.append((tag, self.getpos()))

    def handle_startendtag(self, tag, attrs):
        self.handle_starttag(tag, attrs)
        if tag not in VOID:
            self.stack.pop()

    def handle_endtag(self, tag):
        if tag in VOID:
            return
        if not self.stack or self.stack[-1][0] != tag:
            self.errors.append(f"unexpected </{tag}> at {self.getpos()}, open: {self.stack[-1:]}")
            return
        self.stack.pop()
        if self.in_title and len(self.stack) == self.title_depth:
            self.in_title = False

    def handle_data(self, data):
        if self.in_title:
            self.decisions[-1][2] += data


def check_page(path):
    with open(path, encoding="utf-8") as f:
        text = f.read()
    page = Page()
    page.feed(text)
    errors = page.errors + [f"unclosed <{t}> from {pos}" for t, pos in page.stack]
    for n, svg in enumerate(re.findall(r"<svg\b.*?</svg>", text, flags=re.S)):
        cleaned = re.sub(r"&(?!amp;|lt;|gt;|quot;|#)\w+;", "x", svg)
        try:
            ET.fromstring(cleaned)
        except ET.ParseError as e:
            errors.append(f"svg {n}: {e}")
    for d in page.decisions:
        if not (d[2] or "").strip():
            errors.append(f"decision {d[0]} has no decision-title")
    return page, errors


def linked_file(ref, page, repo):
    """Return the file of this repo that a link on a page points to, or None if it points elsewhere."""
    target = ref.partition("#")[0]
    if target.startswith(ON_GITHUB):
        return os.path.join(repo, target[len(ON_GITHUB):])
    if re.match(r"[a-z][a-z0-9+.-]*:", ref, re.I):
        return None  # http:, https:, mailto:
    return os.path.normpath(os.path.join(os.path.dirname(page), target)) if target else page


def ids_of(path, cache):
    if path not in cache:
        with open(path, encoding="utf-8") as f:
            cache[path] = set(re.findall(r'\bid="([^"]+)"', f.read()))
    return cache[path]


PATH_REF = re.compile(r"`((?:docs|issues)/[^`\s#]+)(?:#([^`\s]+))?`")


def read_issue(path):
    """Return (title, decides, blocked, refs); refs are (target, anchor), decides a subset of refs."""
    with open(path, encoding="utf-8") as f:
        lines = f.read().split("\n")
    title = next((l[2:].strip() for l in lines if l.startswith("# ")), "")
    refs, decides, blocked = [], [], []
    for line in lines:
        found = PATH_REF.findall(line)
        refs += found
        if line.startswith("Decides:"):
            decides += found
        if line.startswith("Blocked by:"):
            blocked += found
    return title, decides, blocked, refs


def main(argv):
    only_open = argv[:1] == ["--open"]
    work = argv[:1] == ["--work"]
    list_decisions = only_open or work or argv[:1] == ["--decisions"]
    if list_decisions:
        argv = argv[1:]
    if len(argv) != 1 or not os.path.isdir(argv[0]):
        sys.stderr.write(__doc__)
        return 2
    docs = os.path.abspath(argv[0])
    repo = os.path.dirname(docs)

    pages = []
    for root, dirs, files in os.walk(docs):
        dirs[:] = sorted(d for d in dirs if d != "background")
        pages += [os.path.join(root, name) for name in sorted(files) if name.endswith(".html")]

    issues_dir = os.path.join(repo, "issues")
    issues = []
    if os.path.isdir(issues_dir):
        issues = [os.path.join(issues_dir, n) for n in sorted(os.listdir(issues_dir)) if n.endswith(".md")]
    decided_by = {}  # "docs/page.html#id" -> issue path relative to the repo
    for path in issues:
        for target, frag in read_issue(path)[1]:
            decided_by[f"{target}#{frag}"] = os.path.relpath(path, repo)

    failures, id_cache, links = 0, {}, 0
    open_blocks, page_refs = set(), {}
    for path in pages:
        page, errors = check_page(path)
        id_cache[path] = page.ids
        rel = os.path.relpath(path, repo)
        open_blocks |= {f"{rel}#{ident}" for ident, is_open, _ in page.decisions if is_open}
        files = (linked_file(ref, path, repo) for ref in page.refs)
        page_refs[rel] = {os.path.relpath(f, repo) for f in files if f and f != path}
        if list_decisions:
            for ident, is_open, title in page.decisions:
                if (only_open or work) and not is_open:
                    continue
                state = "decision" if work else "open" if is_open else "decided"
                line = f"{rel}#{ident}\t{state}\t{' '.join((title or '').split())}"
                if work and f"{rel}#{ident}" in decided_by:
                    line += f"\t{decided_by[f'{rel}#{ident}']}"
                print(line)
            continue
        for ref in page.refs:
            other, frag = linked_file(ref, path, repo), ref.partition("#")[2]
            if other is None:
                continue
            links += 1
            if not os.path.exists(other):
                errors.append(f"missing file for link {ref}")
            elif not ref.startswith(ON_GITHUB) and not other.startswith(docs + os.sep):
                errors.append(f"{ref} is not on the published site: link to it under {ON_GITHUB}")
            elif frag and other.endswith(".html") and frag not in ids_of(other, id_cache):
                errors.append(f"missing anchor for link {ref}")
        for e in errors:
            print(f"{rel}: {e}")
        failures += len(errors)
    if work:
        for path in issues:
            title, _, blocked, _ = read_issue(path)
            waits = ", ".join(t + (f"#{f}" if f else "") for t, f in blocked)
            print(f"{os.path.relpath(path, repo)}\tissue\t{title}" + (f"\tblocked by {waits}" if waits else ""))
    if list_decisions:
        return 0

    for path in issues:
        rel = os.path.relpath(path, repo)
        _, decides, _, refs = read_issue(path)
        errors = []
        for target, frag in refs:
            other = os.path.join(repo, target)
            if not os.path.exists(other):
                errors.append(f"missing file {target}")
            elif frag and other.endswith(".html") and frag not in ids_of(other, id_cache):
                errors.append(f"missing anchor {target}#{frag}")
        for target, frag in decides:
            if f"{target}#{frag}" not in open_blocks:
                errors.append(f"Decides: {target}#{frag} is not an open decision block")
            elif rel not in page_refs.get(target, ()):
                errors.append(f"{target} does not link back to this issue")
        for e in errors:
            print(f"{rel}: {e}")
        failures += len(errors)

    for root, dirs, files in os.walk(repo):
        dirs[:] = [d for d in dirs if d != ".git"]
        for name in files:
            if name in FORBIDDEN_FILES:
                print(f"{os.path.relpath(os.path.join(root, name), repo)}: the glossary is docs/glossary.html")
                failures += 1

    print(f"{len(pages)} pages, {len(issues)} issues, {links} local links, {failures} errors")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
