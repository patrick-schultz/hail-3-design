# Hail 3 design docs

This repo holds the design of Hail 3, a version of Hail Query built on DataFusion.
It contains documents only. The code is expected to land in the main Hail repo.

## Version control

Plain git. Do not use jj here: no `jj git init`, no `jj-adopt-worktree`.

## What the docs say

- **The current design only.** Do not record how we got here, earlier versions, or what changed.
- **Written like a senior engineer explaining a plan to their team.** Concise, clear, easy to follow, with concrete examples.
- **Risk and remaining work are pointed out where they apply.** Say when a claim is unverified. When a claim was checked, say where: `(checked: groups_accumulator.rs:130)`.
- **A property that holds today is not a constraint.** "The baseline has no rewrite rules" describes the design; it does not forbid adding one.
- **Statements about DataFusion are checked against its latest release,** and say which release.
- **The design holds itself to two principles,** stated at `docs/index.html#two-principles`. A decision DataFusion could have made but we make ourselves is an exception: list it, with its reason, on `docs/topics/datafusion-delegation.html`.

## Pages

Everything a reader opens is under `docs/`.

| Path | Holds |
| --- | --- |
| `docs/index.html` | The overview. Conceptual; it links to the pages below for detail. |
| `docs/modules/<name>.html` | One page per module, even when the page is short. |
| `docs/format/<name>.html` | The dataset format: what is on disk and why. |
| `docs/topics/<name>.html` | Content that spans modules: walkthroughs, optimizations, cross-cutting risks. |
| `docs/glossary.html` | The glossary. |
| `docs/background/` | Inputs not yet converted into pages. Do not edit them. |
| `docs/assets/` | The shared stylesheet and script. |

Storage and compute are designed together. The format pages describe the data on disk.
`docs/modules/storage.html` describes only the code that reads and writes it.

A module page has these sections, in this order:

1. What it holds
2. Depends on, and used by
3. Interface (a sketch: types and signatures, just enough to be concrete)
4. Contract
5. Suite (how the module is tested through its interface alone)
6. Design detail
7. Risks and remaining work
8. Decisions

Link to another page by name, to the page and anchor. Do not refer to sections by number.

## Decisions

There is no ADR directory. A decision is recorded on the page it concerns, as one anchored block:

- a title that states the decision ("Keep our own expression tree");
- one to three sentences: the context, the decision, the reason;
- **Alternatives**, only when a rejected option is worth remembering;
- **Would reverse it**: what we would have to learn to change our minds.

An open decision uses the same block, marked open.
The shape matches an ADR on purpose, so the blocks can be extracted into ADRs when implementation starts.

## Risks

A risk is recorded on the page of the module it concerns.
For a risk of the form "this assumption may not hold" (performance is not good enough, a dependency changes), sketch how we would handle it with changes local to that module.
A risk whose handling is not local goes on `docs/topics/risks.html`, with the modules it would touch.

## Vocabulary

- **Code structure.** Use the `codebase-design` skill's terms: module, interface, implementation, depth, seam, adapter, leverage, locality. Avoid component, service, API, boundary.
- **Established words first.** Before naming a concept, look for it on `docs/topics/prior-art.html`. Use the established word unless there is a reason not to, and state the reason in the glossary entry.
- **The design's own terms.** `docs/glossary.html` is the only glossary. Never create a `GLOSSARY.md`.
  It holds the design's terms (dataset, dimension, role, field, frame, dimension map, statement, schedule, keep mask, layout, level, fill, measure, scalars, weight) and our two testing terms, contract and suite.
  An entry is one or two sentences saying what the term is, plus the synonyms to avoid. It has no implementation detail.

## HTML source

`tools/fmt.py --write docs` applies the first three rules; `tools/check.py docs` checks the rest, and every link and anchor.
The pre-commit hook runs both and blocks the commit on a failure. Enable it once per clone: `git config core.hooksPath tools/hooks`.
`tools/check.py --decisions docs` lists every decision block; `tools/check.py --open docs` lists only the open ones, which is the list of design work to pick from.

- One sentence per line in prose.
- Literal Unicode characters, not entities. The exceptions are `&nbsp;`, `&lt;`, `&gt;` and `&amp;`.
- One table cell per line.
- No `<style>` blocks or inline scripts in a page; pages share `docs/assets/style.css` and `docs/assets/doc.js`.
- Figures are inline SVG that use the stylesheet's theme variables.
