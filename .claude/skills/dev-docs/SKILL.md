---
name: dev-docs
description: Write developer docs for Hail 3. Use when writing, reworking or moving a page of the guide under docs/, a Rust doc comment or a readme, or when a code change makes one of them wrong.
---

# Dev docs

The docs are an **explanation** and a **reference**.
The guide, under `docs/`, explains the ideas to the Hail team.
The Rust docs are the reference for whoever calls or changes a module.

`AGENTS.md` has the HTML source rules, the decision block and the issue format.

## Theory of mind

Make every page self-contained for its **reader**. Model what they know, what they do not know, and how they will interpret what you wrote.

Ask before and after you write:

1. Who is this for?
2. When will they see this?
3. What context will they have, and what will they not have?
4. How do I make sure it makes sense to them when they next see it?

Then:

- Write for the current state of the system, not the history of this session. The reader will not see this conversation, prior versions, or rejected attempts.
- Put change history in commit messages. A rejected option belongs in a decision block, and only if a reader would otherwise propose it again.
- Make names, invariants and error messages clear on their own, so a future engineer or agent can act safely without outside context.
- Re-read the finished page as the reader. Cut anything that makes sense only to someone who watched you edit.

| | The guide's reader | The Rust docs' reader |
| --- | --- | --- |
| Is | a Hail developer | an engineer or agent about to call or change this module |
| Knows | Hail 2 as a user and as a code base, Python, and basic genetics: variants, samples, alleles, genotypes | Rust, and the page of the guide that the module links to |
| Needs explained | DataFusion, Arrow, tensor notation, every term of ours, and any other genetics, such as read depth, LD or a relatedness matrix | how this module works, and what it leaves out |
| Comes to | understand one idea, or judge whether it will work | use an interface correctly, or change it without breaking a promise |

## One home

Each fact has one **home**, chosen by what would make it change. Everywhere else, link to it.

| Fact | Home |
| --- | --- |
| An idea, what something means, why the design is this way | The guide, on the page of that idea |
| An interface, a contract, the forms a module accepts, its algorithm, what it does not do yet | The Rust docs of that module |
| A decision that spans modules | The reason, in a sentence, on the page of the idea; the decision block, with its alternatives, on the page of that idea’s decisions, such as `docs/topics/why-frames.html` |
| A decision that only one module can see | The Rust docs of that module, as a sentence with its reason |
| A measurement | The guide's performance page; the readme beside the benchmark says how to run it |
| Something designed and not built | The guide's "Planned" section; the page it would change gets one sentence and a link |
| Steps of work | An issue |
| A term of ours, or of DataFusion or Arrow | `docs/glossary.html`, and a short gloss where a page first uses it |
| A term that only one page uses, or a word from genetics | The page, where it first uses it |

The guide describes what runs, in the present tense, and "Planned" what does not.
A reader should never need the code to tell which one they are reading.

## The guide's sections

| Section | What its pages do for the reader |
| --- | --- |
| Start here | Say what Hail 3 is and why, in minutes; then follow one query from Python to the workers |
| The ideas | Teach one concept each, in an order where each page needs only those before it |
| How a query runs | Follow the work through the passes, DataFusion and the workers, and say how we know a result is right |
| For Hail 2 users | Say what stays the same, and each difference a user can notice |
| Evidence | Show what was measured, and what we do not know yet that could change the design |
| Going deeper | Treat one specialist subject fully, for someone who has read the ideas |
| Planned | Describe what is designed and not built, with what it would gain and cost |

## How to write

Write like a senior engineer explaining a plan to their team.

- **Open with the answer.** The first paragraph says what the page is about, why the reader should care, and the main point. Someone who stops there has learned something true.
- **Problem, example, rule.** Say what problem an idea solves, show it on a small concrete case, then state the general rule. Exceptions come after the rule, together.
- **Start from Hail 2.** Introduce an idea by what it replaces or resembles there, and say where the comparison stops.
- **One running example.** Keep the same dataset and field names through a page, and across pages where you can: `mt`, `AF`, `DP`, `GT`.
- **Connect the sentences.** Each follows from the one before, and says how: because, so, but. A run of true, unconnected statements is notes; turn it into an argument, a list or a table.
- **One topic, one section, the general case first.** Treat a trade-off in one place: benefits in one section and costs in another read as two topics. Present the general case as the subject, and the extremes as its special cases.
- **Fold away what a first read can skip,** such as timings in detail, in a `<details class="deep-dive">` with its conclusion in the preview line. Nothing outside it may depend on what is inside.
- **Headings make claims.** "A filter makes a new dimension", so that the headings alone tell the story.
- **Every page has a take-away:** what its reader should understand or believe after reading it, in a sentence or two. Everything on the page supports it, and what does not moves to another page. An idea's problem, example and cost usually support the same one. Rejected alternatives do not: link to them.
- **Build a page around what is new.** Where Hail 3 does the same as Hail 2, say so in a sentence and move on.
- **Plain words.** Use the everyday word, and a term of ours only where the exact concept matters, with its gloss at first use.
- **A figure for a shape, a table for a comparison, code for a form.** Each is explained by the text beside it.
- **Every name in an excerpt is explained,** before the excerpt or right beside it. Say so when a name comes to mean something else, as when a pass numbers its frames again.
- **Length:** aim for about 1,000 words for the overview, and at most 2,500 for any other page of the guide. If a page needs more for its take-away, go over, and tell the user why it needs the length and what you would do to shorten it. Say so in the proposal if you can see it coming, and otherwise in the report.

### Claims

- Check a statement about the code against the code, and take printed frames, plans and output from a run.
- Say how far the evidence reaches: the machine, the data, the release, what was not tried. "On 4,096 generated samples" is a result; "scales well" is a hope.
- Say what a measured gain comes from, as well as how large it is. A faster file format and a better plan are different claims.
- Before presenting something as an advantage, check in the Hail 2 source whether Hail 2 already does it.
- Say how far each thing runs: from Python, only from frames written by hand, or designed and not built. A section on something designed says so before it explains it.
- Keep what is known apart from what is expected, in words: "we measured", "we read in DataFusion 56", "we expect", "not tested".
- Say where a claim about another project's source was checked, by file and line: (checked: groups_accumulator.rs:130).
- State weaknesses where the reader would meet them. This is a proposal to people who will look for the holes, and naming them first earns trust.

## Rust docs

A module's doc comment has, in order:

1. one sentence saying what the module holds;
2. the idea of it, short enough to read before the code, with a link to its page of the guide;
3. an example: frames in and frames or a plan out, as a doctest where it can run;
4. the contract: what it promises, what it expects, and when it gives an error;
5. why, for each choice a reader would question;
6. "Not built yet", for what it leaves out.

An item's doc comment says what the signature cannot: units, order, what missing means, who checks an assumption.
Use intra-doc links between items.

## Steps

To fix a statement that became wrong, correct it at its home, check the pages that link there, and go to step 5.
For a new, reworked or moved page, start at step 1.

### 1. Survey

Run `python3 .claude/skills/dev-docs/survey.py <page>` for each page involved, read them, and search the other pages and the Rust docs for what they say.

Done when every section is marked **covered** (where), **partly covered**, or **only here**, and every claim you will keep is marked true, stale or unchecked against the code.

### 2. Propose, then stop

List what the reader needs, in order, before looking at the order the old page has. Then send in chat:

1. the page's take-away;
2. the outline, as headings that make claims, with a length, and the main example written out;
3. for existing content, a table of every section: words, and **keep**, **rewrite**, **move** (to where) or **delete** (covered where). What does not support the take-away moves;
4. questions only the user can answer, each with the context to decide it and your recommendation. The user may not have read these pages for weeks.

End your turn. The user's answer settles the outline.

### 3. Write

Write fresh from the outline, reusing sentences that fit; trimming in place keeps the old order.

- Move **only here** content to its new home before cutting it, with its citations, caveats and rejected options.
- Keep the meaning of the design. If a statement looks wrong or two pages disagree, report it.
- Move decision blocks whole, with their ids.
- Leave no page half replaced. When a page is rewritten, everything else on the old one goes to a home in the same change, if need be as a stub of a planned page that says it is one, and the old page is deleted.
- When restructuring a list, table or diagram, compare the old and new items by script.
- If another agent writes the prose, check every fact in its brief against the code before you send it. The writer has no reason to doubt the brief, so its mistakes end up on the page.
- Repoint inbound links, which the survey lists, in pages, issues, code, readmes and `AGENTS.md`.

Done when every row of the table is carried out.

### 4. Read it cold

Give a fresh subagent only the page and the pages it tells its reader to read first, with the guide reader's column above.
Ask it to say what it took away from the page, explain the example in its own words, and list each term it had to guess, each step it could not follow, and each claim it doubts.
Ask it also to go through every paragraph and list those where a sentence does not follow from the one before, or the reader cannot tell why it is there. True statements side by side are easy to miss, because nothing in them is wrong.

Done when that is the take-away you proposed, and every item on its list is fixed or is a question for the user.

### 5. Check and report

- Run `python3 tools/fmt.py --write docs` and `python3 tools/check.py docs`.
- For Rust docs, run `cargo doc --workspace --no-deps --document-private-items` with no warnings, and `cargo test --doc`.
- Look at each changed page as an image, since text that overflows a figure shows up only there:
  `"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless --window-size=1100,3000 --screenshot=<file in a temporary folder> file://<page>`

Report the old and new length, what moved where, what was deleted, anything the proposal did not mention, and any problem in the design.
Ask whether to commit and push.

## Learning

When the user corrects a draft, fix it, and propose the rule for this skill that would have prevented it.
