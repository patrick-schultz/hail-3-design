# Hail 3 design docs

This repo holds the design of Hail 3, a version of Hail Query built on DataFusion, and its prototype.
The code is expected to move to the main Hail repo.
The repo is public: use generated data in tests and examples, never real samples.

## Version control

Plain git. Do not use jj here: no `jj git init`, no `jj-adopt-worktree`.

## What the docs say

- **The current design only.** Do not record how we got here, earlier versions, or what changed.
- **Written like a senior engineer explaining a plan to their team.** Concise, clear, easy to follow, with concrete examples.
- **Risk and remaining work are pointed out where they apply.** Say when a claim is unverified. When a claim was checked, say where: `(checked: groups_accumulator.rs:130)`.
- **A property that holds today is not a constraint.** "The baseline has no rewrite rules" describes the design; it does not forbid adding one.
- **Statements about DataFusion are checked against its latest release,** and say which release.
- **The design holds itself to three principles,** stated at `docs/index.html#three-principles`. `lower` matches local patterns and makes no choices, and the scheduled IR is the unscheduled one with marks that can be erased; our compiler decides nothing DataFusion could have; adapting to the data at run time is preferred over complex planning up front. A decision DataFusion could have made but we make ourselves is an exception: list it, with its reason, on `docs/topics/datafusion-delegation.html`.

## Pages

Everything a reader opens is under `docs/`.

| Path | Holds |
| --- | --- |
| `docs/index.html` | The overview, for a Hail developer’s first visit. Keep it to about 1,000 words; detail goes on the pages below. |
| `docs/modules/<name>.html` | One page per module, even when the page is short. |
| `docs/format/<name>.html` | The dataset format: what is on disk and why. |
| `docs/topics/<name>.html` | Content that spans modules: the code structure and list of modules, walkthroughs, optimizations, cross-cutting risks. |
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
A question whose answer would change the design is an open decision block, even when an issue holds the work of answering it.
The shape matches an ADR on purpose, so the blocks can be extracted into ADRs when implementation starts.

## Work

`issues/epic-core-design.md` is the top-level plan: the order of the work, and why.
Start there to find what comes next. No page says in what order the work is done.
An epic only orders and links other issues, so a step's details go in its own issue. When a step is done, remove it from the epic.

Planned work is recorded in two places, and each item in only one. `tools/check.py --work docs` lists both.

| Kind | Where | When |
| --- | --- | --- |
| Open decision | A block on the page it concerns. | A question whose answer changes the design. |
| Issue | `issues/<slug>.md` | A piece of work with an end: an investigation, a check, a rewrite. |

A page carries no status. When a change to the design leaves pages behind, list them in one issue, with what is superseded on each.

An issue has a title, the question or problem, the steps, and a "Done when".
Do not copy an issue's steps onto a page or into the readme; link to the issue.
A risk links to an issue only when one exists. Most risks have none.

Two optional lines follow the title:

- `Decides:` names the open decision blocks the issue will close, as `docs/modules/expr.html#error-contract`. Each block links back to the issue.
- `Blocked by:` names the issues or open decisions it waits on.

An issue names pages by their path from the repo root, in backticks, so the check can follow them.
There is no status line. An issue that exists is open; when it is done, move its result onto the pages and delete the file.

## Risks

A risk is recorded on the page of the module it concerns.
For a risk of the form "this assumption may not hold" (performance is not good enough, a dependency changes), sketch how we would handle it with changes local to that module.
A risk whose handling is not local goes on `docs/topics/risks.html`, with the modules it would touch.

## Code

The prototype is a tracer: a thin pipeline through every module, from Python to a result, which then grows.
Its code is kept, so a module starts small but with its real interface.

- **Crates.** `crates/core` holds tiers 0 and 1. The other two are on `docs/topics/code-structure.html#crates-or-modules`. The Python package is in `python/`.
- **A module starts with a doc comment** that says what it holds and ends with what is not built yet. A form that is not built is an error that names it, never a wrong answer.
- **The page says what the module will be, the code what it is.** When code shows the design to be wrong, change the page in the same commit.
- **A suite tests a module through its interface alone,** in `crates/core/src/tests/<module>.rs`. Prefer a law over generated input to a list of cases. Generators are in the `testing` module.
- **After writing a property, check that it can fail:** look at what the generator produces, and break the code once.
- **Scalar functions are checked against Hail 2** by `crates/core/fixtures/scalar_functions.json`. To add a function, extend `generate.py` beside it and run it.
- **So are methods on a VDS:** `to_dense_mt` by `to_dense_mt.json` there, which `generate_vds.py` writes, and `sample_qc` and `interval_coverage` by `sparse_methods.json`, which `generate_sparse.py` writes.

Before finishing, run `cargo fmt`, `cargo clippy --all-targets --all-features` and `cargo test`, and leave no warnings.
For Python, run these in `python/`: `uv run maturin develop --uv`, `uv run pytest`, `uv run ruff check .` and `uv run ruff format .`.

## Vocabulary

- **Code structure.** Use the `codebase-design` skill's terms: module, interface, implementation, depth, seam, adapter, leverage, locality. Avoid component, service, API, boundary.
- **Established words first.** Before naming a concept, look for it on `docs/topics/prior-art.html`. Use the established word unless there is a reason not to, and state the reason in the glossary entry.
- **The design's own terms.** `docs/glossary.html` is the only glossary. Never create a `GLOSSARY.md`.
  It holds the design's terms (dataset, dimension, role, field, frame, index field, statement, schedule, keep mask, layout, level, fill, measure, scalars, weight) and our two testing terms, contract and suite.
  An entry is one or two sentences saying what the term is, plus the synonyms to avoid. It has no implementation detail.

## HTML source

`tools/fmt.py --write docs` applies the first three rules; `tools/check.py docs` checks the rest, and every link and anchor.
The pre-commit hook runs both and blocks the commit on a failure. Enable it once per clone: `git config core.hooksPath tools/hooks`.
`tools/check.py` also checks every page and anchor an issue names.
`tools/check.py --decisions docs` lists every decision block, and `tools/check.py --open docs` lists only the open ones.

- One sentence per line in prose.
- An example of frames is in the notation of `docs/topics/notation.html`.
  Give its `<pre>` the class `unscheduled` or `scheduled`, and `crates/core/src/tests/pages.rs` checks that the parser reads it. Leave the class out only for a form that is not built, or for a sketch.
- Literal Unicode characters, not entities. The exceptions are `&nbsp;`, `&lt;`, `&gt;` and `&amp;`.
- One table cell per line.
- No `<style>` blocks or inline scripts in a page; pages share `docs/assets/style.css` and `docs/assets/doc.js`.
- Figures are inline SVG that use the stylesheet's theme variables.
