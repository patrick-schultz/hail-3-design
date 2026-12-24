---
name: edit-page
description: Clean up a design page that has grown long or jumbled. Propose an outline first, then rewrite.
disable-model-invocation: true
argument-hint: "[page]"
---

# Edit a page

Rework one page around its **job**: what its reader comes to do.
The design stays the same; if a statement looks wrong or two pages disagree, keep the meaning and report it.

## 1. Survey

Run `python3 .claude/skills/edit-page/survey.py <page>`, then read the page.
If `issues/revise-pages-for-the-frame-ir.md` calls part of it superseded, ask whether to revise the design first.

Search the other pages for each section's content.
Done when every section is marked covered elsewhere, partly covered, or **only here**.

## 2. Propose, then stop

The reader is a Hail developer on their first visit (index), someone implementing or calling the module (module page), or someone with the question in the subtitle (topic).
List what they need, in order, before looking at the page's own order again.

Send in chat:

1. why the page feels wrong: other jobs, repeated explanations, detail before its idea, questions never answered, a missing example;
2. a table of every section: words, and **keep**, **simplify**, **move** (where to) or **delete** (where it is covered);
3. the new outline and target length, with any new example written out;
4. questions only the user can answer.

Module pages keep the sections `AGENTS.md` lists.

End your turn. The user's answer settles the outline.

## 3. Rewrite

Write fresh from the outline, reusing sentences that fit; trimming in place keeps the old order.

- Move **only here** content to its new page before cutting it, including citations, caveats and rejected options.
- Keep each claim's marker ("checked", "run", "from memory", "not tested"), and mark new claims truthfully.
- Move decision blocks whole, with their ids.
- When restructuring a list, table or diagram, compare the old and new items by script.
- Repoint inbound links, including those in issues, `README.md` and `AGENTS.md`.

Done when every row of the table is carried out.

## 4. Check and report

Run `tools/fmt.py --write docs`, `tools/check.py docs` and the survey again.
Render changed pages with headless Chrome into a temporary folder and look at them, since text overflowing a figure shows up only there.
Then read the page once as its reader.

Report the old and new length, what moved where, what was deleted, anything the proposal did not mention, and any design problems.
Ask whether to commit and push.
