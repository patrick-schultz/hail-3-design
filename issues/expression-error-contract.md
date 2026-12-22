# Decide when an expression error must be raised

Decides: `docs/modules/expr.html#error-contract`

## The question

Some Hail expressions raise an error instead of returning a value: `or_error`, an array index out of bounds, integer division by zero, a failed parse.
The language has to say when such an error must reach the user, when it may, and when it must not.

The goal is a contract that does not surprise users and does not constrain the implementation more than it has to.

## Why it is open now

The design is moving towards filters as weights: a restricted dimension is its parent dimension plus a keep mask used as a 0-or-1 weight, and Hail 2's entry filtering becomes a weight on entries.
That raises the question directly: is an expression on a restricted dimension evaluated at the coordinates the restriction removed?
A survey of real pipelines found code that depends on the answer being no.
Hail 2 documents that a filtered entry is not annotated, and pipelines index arrays (`LAD[LGT[0]]`, `AD[1]`) after a filter that removes the entries where the index is out of bounds.

The pages say little today.
`docs/modules/expr.html` requires that an `or_error` behind a false condition does not fire.
`docs/topics/risks.html` lists "error and guard hoisting semantics" as a risk, with DataFusion's simplification rules still to be audited.

## Where the answer matters

Each of these is something the implementation would like to be free to do.

- **Evaluate where the result does not count.** At coordinates where a keep mask is false or a weight is zero, behind a false guard (`if_else`, `or_missing`, `coalesce`, short-circuit `&` and `|`), or at entries Hail 2 would call filtered.
- **Evaluate both branches of a conditional over a whole batch**, then select.
- **Move a filter.** Pushing a predicate below a join evaluates it on rows the join would have removed. Reordering two predicates changes which one sees which rows. `restrict` moves filters below maps (`docs/modules/restrict.html#move-gathers`), so an expression is no longer evaluated at the coordinates a later filter drops, and an error there disappears.
- **Hoist a shared subexpression** out of a guard.
- **Skip what nobody reads.** A field that raises but is never used is never computed.
- **Evaluate on a fill.** The plan-time fill evaluator runs an expression once on a fill value to learn the result's fill. That expression may raise.
- **Report any one error** when several coordinates raise, and report it from whichever task hits it first.

## Candidate contracts

1. **Exact.** An error is raised if and only if the model's evaluation raises. The model evaluates every expression at every coordinate of its dimension, guards excepted. This forbids skipping unread fields and most filter movement.
2. **No spurious errors.** The engine raises only if the model does. It may fail to raise when the erroring value is never used. This allows skipping and dead-field removal, and forbids evaluating behind a guard or outside a restriction unless the engine can suppress the error.
3. **Errors as values.** A failing expression produces a poisoned value that propagates like `NA`. The error is raised if and only if a poisoned value reaches the result of an action: written, collected, or aggregated with non-zero weight. This defines the behaviour exactly and still allows speculation, hoisting and filter movement. It costs a representation for the poison and a check at each action.
4. **Fewer errors in the language.** Make most failing functions return `NA`, and keep `or_error` as the one deliberate assertion. This shrinks the problem; it does not remove it.

The candidates combine: 4 with 2 or 3 is plausible.

## Facts found

From a reading of the DataFusion 55.2.0 optimizer source (not from running queries):

- DataFusion has no notion of an expression that can fail. Volatility blocks some rewrites; fallibility blocks none.
- `PushDownFilter` moves predicates below projections and joins, and reorders the conjuncts of a filter cheapest first (`push_down_filter.rs:802-821`). A predicate that can raise may therefore run on rows an earlier conjunct or a join would have removed.
- Pushing a filter through a projection substitutes the projected expression into the filter, so a function can run twice.
- Common-subexpression elimination treats the right side of `AND` and `OR`, `CASE` branches, and the conditional arguments of short-circuiting functions specially, and skips any expression containing a lambda (`common_subexpr_eliminate.rs:650-743`).

So any guarantee about when an error is raised has to come from us: DataFusion will not preserve one.

Changes in 56.0.0, from a diff of the source:

- There is still no general fallibility metadata on expressions. Individual rules now protect themselves with local allowlists: `EliminateFilter` (`eliminate_filter.rs:223-260`), the lowering of `CASE` to `AND` and `OR`, and the new top-K-through-join rule.
- Common-subexpression elimination no longer extracts a subexpression found only in the arguments of an aggregate that has a `FILTER`, because the filter may be what prevents an error.
- From the changelog only, not checked in code: the arguments of a grouped aggregate are now evaluated after its `FILTER` (#24444). If so, a row with weight zero does not evaluate the aggregate's argument.

## Facts to find

- What Hail 2 guarantees in practice. It prunes unused fields and moves filters, so it is probably not exact; which of the freedoms above does it already take?
- Which Hail 2 functions raise, and which of those users rely on as assertions.
- How DataFusion evaluates `CASE`, `AND` and `OR`, whether its common-subexpression and simplification rules respect short-circuiting, and whether filter pushdown is restricted for expressions that can fail.
- What a poisoned value would cost in Arrow: a second bitmap, a sentinel, or a side channel per batch.

## Done when

- The contract is stated in a paragraph on the `expr` page, with the freedoms it grants and the ones it withholds.
- The `model` page says how the model decides "must raise", "may raise" and "must not raise", so that suites can compare the engine against it.
- The choice is a decision block, with what would reverse it.
- The risk on `docs/topics/risks.html` is updated or removed.
