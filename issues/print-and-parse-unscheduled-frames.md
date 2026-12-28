# Print and parse unscheduled frames in the new notation

Blocked by: `issues/rename-compact-to-filter.md`

## The problem

What an action prints leaves out details, such as the facts of its index fields and which of two dimensions with one label is meant.
No parser reads it back, so nothing notices what is missing.

The format is in `issues/write-pages-in-the-new-notation.md`, under "Target text format".
This issue covers its principles and sections 1 to 5, except what is marked as scheduled.

## Steps

Print and parse each form together, so that a round trip checks it from the start:

1. The `dims:` header, names, literals, `read`, `filter`, and statements with one value.
   This is the first pipeline that goes through.
2. Statements that aggregate, with `<-`, `over`, `where` and `weight`; statements with several branches; the frame-building forms.
3. The other constructors, with the facts of their index fields.
4. The short arrow form.

The parser is given the schemas of the stored datasets, and builds the action through the type-checked constructors.
It is an error if a printed fact is not the one that the type checker infers.
An error of the parser says where in the text it is.

Where the code shows the format to be wrong, change it in the issue that holds it.

## Done when

- On generated actions, printing, parsing and printing again gives the same text, in both arrow forms.
- The parsed action evaluates to the same result with `model`.
- Leaving a fact out of the printout once makes a test fail.
- Error messages name a frame in the new form.
