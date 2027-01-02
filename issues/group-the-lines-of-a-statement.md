# Put the lines of a statement in groups that share a join

## The problem

A statement is a list of independent lines (`docs/topics/why-frames.html#lines-decision`).
`schedule` has to say which of them share a join, and `lower` has to follow it.
Today the lines of a statement have to go over the same variables.
Two cases are exceptions: dense calls, where every field has a line for each of two inputs, and lines over sparse calls next to lines over the reference data, which get a pass each.

So `sample_qc` as one statement (`SAMPLE_QC_OVER_ALLELES` in `crates/core/src/testing/sparse.rs`) runs in `model`, and `schedule` rejects it.

## The design

The decisions below are agreed, and none of it is built.

### What shares a pass

- One statement that feeds the next streams by itself.
- Several results in one relation are one statement.
- Several results in different relations are a mark on the frame that they share, `@one_pass` (`docs/topics/notation.html#marks`). So far only a write next to a reduction needs it.

Three things are left out: results with different columns in the first bracket, a line that needs another line's finished result, and a scan next to lines over other variables.

### The scheduled statement shows the groups

```
Q [col] = {
  deep[c] <- count()  where V.DP[strip, c][r] >= 20
  n_het[c] <- count()  where is_het(V.GT[strip, c][r])
  n_transition[c] <- count()  where A.kind[strip][r, V.elem[strip, c][r, i]] == 'ti'
} union {
  deep[c] <- count()  where B.DP[strip, c][p] >= 20  weight bp(p)
}
```

- Each pair of braces is one join of the inputs that its lines read. `union` puts them together, and one aggregate is above it all.
- Erasing the groups gives the list of lines, so they are marks like the others.
- **Lines can share a group if they have the same variables in their first brackets.** That can be read from the headers, and anything else is a type error. They can differ in the second bracket, as `n_het` and `n_transition` do: each then has a list of its own on the same row.
- The groups are a choice, so `schedule` makes it, not `lower`.
- The rule that decides which input may be missing (`crates/core/src/combine.rs`) applies to each group.

The plan of the example, with `S` for the strips of `A`:

```
P1 = π[c, deep = zip_map(DP >= 20), n_het = zip_map(is_het(GT)), n_transition = zip_map(kind at the copies == 'ti')](V ⋈[strip] S)
P2 = π[c, deep = zip_map(if DP >= 20 then hi - lo), n_het = NA, n_transition = NA](B)
Q  = γ[c; over(count)(deep), over(count)(n_het), over(count)(n_transition)](P1 ∪ P2)
```

### Which groups to choose

The first rule of `schedule`: lines with the same first-bracket variables that are linked by shared inputs are one group, and what shares no input is another part of the union.

Groups can overlap.
If the lines 1 and 2 read `A`, and 2 and 3 read `B`, these give the same result at different cost:

- all three over a full outer join of `A` and `B`;
- 1 and 2 over `A` with `B` joined to it where it has a row, and 3 over `B`, which reads `B` twice;
- each line alone.

The first is one group, and needs a full outer join only if neither input has every row.
That join is not built, and DataFusion declares no order for the output of a full outer merge join, so until then `schedule` takes the second.

### Only unions of joins

A statement is a union of groups, and a group is a join. So a join of a union takes two statements.
It is a **planned optimization** to factor out an input that every group reads:

```
F [strip] = ({ … V … } union { … B … }) with S
```

- The groups send plain columns to the union, and `S` is joined once above it. Dense calls from a VDS read `S` three times today.
- It holds only if every group reads `S` at the same first-bracket variables.
- `schedule` chooses it, and the scheduled frame shows it.

Two other cases do not need it. Many datasets with the same fields are one read, so the union is in the input. And `f(first(a, b))` is two statements already.

**The alternative** is any nesting of joins and unions in one statement. It can say more than any pipeline so far needs, and every pass would have to handle a tree.

## Steps

Stop after each one to show what it taught us.

1. Groups in the scheduled frames, their text and their meaning. Dense calls become two groups, and `Branches` goes.
2. Groups in `schedule`, by the first rule, and in `lower`: the union is no longer only below tiles. Lines are compared by what their variables stand for, not by name.
   The plans of what is built already must not change.
3. Lines with different variables in the second bracket. This is where `issues/alleles-as-a-dimension.md` continues.
4. Write the design onto the pages: `docs/modules/schedule.html`, `docs/modules/lower.html#forms-and-plans`, `crates/core/src/combine.rs` and `docs/topics/notation.html#lines`. The factoring goes on `docs/topics/optimizations.html`.

## Done when

- `schedule` accepts the lines of `sample_qc` over the calls and the reference data in one statement, also for a field with a line for each, and the result agrees with `model`.
- The pages have the design, and the optimization is on its page.
