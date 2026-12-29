# Write the pages in the new notation

## The problem

The notation that the prototype prints and the examples across `docs/` have drifted apart, and both hide details that change a plan.
This issue holds the new format, and ends with the pages written in it.
The prototype prints and parses it, except for the forms that it does not have yet: unscheduled frames in `crates/core/src/frames/print.rs` and `parse.rs`, and scheduled ones in `print_scheduled.rs` and `parse_scheduled.rs` there.

What is wrong with the current notation:

- **Plan-changing information lives in `# comments` or prose:** index fields (`# with up_c`), algebraic facts (`# never NA`, while one-to-one, onto, and order preservation are omitted), sharing marks (`# materialize`, `# recompute`), key-range cuts (`# cut into 3 by rid`, dropping the actual cut values), continuous read hints, and `loops:` / `in order of ...` banners.
- **Dimension identity is invisible:** distinct dimensions with the same label (`row` before and after filtering) print identically, and keys, ties, and dimension kinds are not shown.
- **Syntactic ambiguities and collisions:**
  - `else` is overloaded across `if ... else ...`, optional reads (`F1.depth[...] else NA`, where parens are dropped on a bare RHS), and missing-row output fills.
  - `{...}` is overloaded across field sets (`E.{GT, DP}`) and sparse/dynamic-key nested subscripts (`F[r, cb]{c}`, `x[r]{k[r][c]}[i]`, which also breaks the two-bracket invariant into three groups).
  - Scheduled key lookups (`F1.depth[F0.rid[v]]`) and row groups (`F1.dp[F0.gene[v]][s]`) look identical to index-field gathers and reduce-bys, and multi-field key lookups look two-dimensional.
  - Unscheduled reductions use `= agg over c of ...` while reduce-bys and scheduled reductions use `+= agg(...)` (doubling the aggregator name in `+= sum(...)`).

## Target text format

### Principles

1. **Refinement and erasure:** the scheduled notation refines the unscheduled notation without changing its meaning. Dropping scheduled additions (merging both brackets, recombining grid splits, dropping coordinate encodings, `fill`, `for every`, `boxes`, `cut`, and `@...` annotations, and unfolding `dot(a, b)` to `sum(a * b)`) yields an equivalent unscheduled program.
2. **Nothing plan-changing in `# comments`:** every dimension ID, index field and fact, sharing mark, cut, box, and ordering requirement is first-class syntax.
3. **Strict delimiter roles:**
   - `[...]` — dimensions, roles, and subscripts only (never field sets, never property tags).
   - `{...}` — field sets, field-signature blocks, and statement bodies only (never sparse subscripts).
   - `(...)` — call arguments, tuples, algebraic fact lists, optional-read grouping, and the frame header modifier `(for every ...)`.
4. **Naming separation:**
   - Frame headers and scheduled `read` parts use **dimension IDs** (full nouns with disambiguating suffixes: `row`, `row1`, `col`, `col1`, `variant`, `sample`, `genome`, `grp`).
   - Statement subscripts use **local index variables** (short lowercase: `r`, `r1`, `c`, `c1`, `v`, `s`, `p`, `g`).
   - Use `Genome` for a continuous genome key frame, reserving `G` for globals or groups.
5. **One text for one action:** the printer chooses every name and order from what the action computes, and not from what its variables and inputs are called.
   So text that is parsed and printed again is the same.
   - A frame is named after the frame it is made from (`C`, `C1`), or `F` for a statement over several, `G` for groups, and the capitalized label for points.
   - A variable is the first letter of its dimension's label with the number of the dimension's ID (`c1` over `col1`), and `p` for points.
   - Frames are in the order in which the text of their readers mentions them.
   - The parser takes any names, and any order in which each frame is after those it reads.

### 1. Dimensions, headers, and standalone frames

- **Disambiguated dimension IDs:** distinct dimensions with the same label `L` print as `L`, `L1`, `L2`, and so on, so two distinct dimensions never print with the same ID.
  A continuous dimension is identified by its domain, so it prints under one ID wherever it appears and never takes a suffix.
- **`dims:` header** at the top of an action (unscheduled and scheduled), listing the dimensions of its reads and its continuous ones (minted dimensions are declared inline on their constructor's LHS).
  They are in the order in which statements use them, those that stay before those that are reduced, and subscripts follow the same order:
  ```
  dims:
    row    : key(locus, alleles)     # unique sorted key
    t_row  : key*(gene)              # sorted key, ties allowed (`*`)
    col    : unkeyed                 # ordered only, no key
    pheno  : range                   # dense integers from 0
    genome : continuous(chr1, 1..248956422)   # every locus of one contig
  ```
- **Scheduled `grids:` header** (whenever any dimension is blocked). Each line is one grid: the dimension that is cut, a pair of its block dimension and the dimension of the places in a block, and after `by` the index field "block of", from the dimension to its blocks (`docs/modules/layout.html#grids`).
  The field keeps order, so it makes each coordinate a pair and each pair a coordinate.
  ```
  grids:
    row    = (st, r) by vds@1.strips             # stored with the dataset
    genome = (st, p) by vds@1.strips
    col1   = (cb, c) by blocks(4096)             # made here
    row1   = (st1, r1) by blocks(256 per partition)   # made as the rows arrive
  ```
  - A block dimension can be on several lines, as `st` is: frames of one dataset that are stored in the same strips share it.
  - The field always keeps order and is never `NA`, so its arrow is not written.
  - A pair is written where a frame that is not blocked is read at a block and a place: `F5.z[(st, r)][(cb, c)]`.
  - Which block a place is in is not written, also for two block roles of one grid, as in `[cb, cb2] {x[c, c2]}`. It follows from what a statement reads (`docs/modules/frames.html#ragged`).
- **The numbers of the blocks** of a grid are a field of the frame over them, `B [cb] {i} = numbers(cb)`, which a statement can compare: `where B.i[cb] <= B.i[cb2]` (`docs/topics/matrix-products.html#symmetric-products`).
  Nothing is stored for it, as for `points`. Blocks that are made as the rows arrive have no numbers.
  It is written after the tiles that make the blocks.
- **Roles in frame headers:** write `[dim]` when the role is the dimension's label, `[role: dim]` when it is not (e.g. `K [c: col, c2: col]`), and `[]` for zero roles. The label and not the ID, so `[col1]` has the role `col`, as it does before a filter.
  A role over blocks is called after the one over their places: `F2 [row_cb: cb, col_cb: cb]`, for a matrix with the roles `row` and `col`.
- **Standalone frames** (for error messages only; this form is not parsed and need not be lossless):
  - Unscheduled: `[role, role2: dim] {f1, f2}`.
  - Scheduled: `[top] {f1, f2[nested]}` (e.g. `[row] {AF, GT[col]}` or `[] {s[col], up[col]}`).

### 2. Index fields and arrows

Every index field shows its target dimension and its four algebraic facts (`docs/modules/frames.html#facts`): never `NA`, one-to-one, onto, and keeps order.

- **Readable default form:**
  - Total (never `NA`): `name: -> target (facts)`
  - Partial (may be `NA`): `name: ->? target (facts)`
  - `facts` lists only properties that hold, in fixed order `(1:1, onto, ord)`. Omit `()` when none hold (`at: ->? other`).
- **Optional short arrow form,** with the facts in the arrow. Both forms can be in one text, so `->` has to say the same in both, which is never `NA` and nothing else:
  ```
  [>] (- | =) (> | >>) [?]
   │     │       │      └─ ?  = may be NA (partial); omitted = never NA (total)
   │     │       └──────── >> = onto; > = not necessarily onto
   │     └──────────────── =  = keeps order (ord); - = not necessarily
   └────────────────────── >  = 1:1 (injective)
  ```
  Examples: `>=>` (`filter`, `concat`), `>->>` (`sort`), `->>` (`group`, or `=>>` on a key prefix), `=>` (`unnest`), `->?` (`lookup`, or `=>?` when sorted by asking fields).
- **Zero-column scheduled index fields:**
  - Index field stored as the row's own coordinate: `{+ up_c = coord}`.
  - Key fields stored in the coordinate: declared by `[grp : key(gene)]` on the LHS.
- **Nested subscripts:** keep plain nested subscripts (`E.GT[r, C1.up_c[c1]]`, `Ref.DP[G1.up_p[Ra.at1[v]], s]`).

### 3. Reads

- **Unscheduled (and after `restrict`):**
  ```
  Name [dims] = read <source>.<frame> {<fields>}
  ```
  - Source precedes frame name with its version, as in `mt@1.E`. A text that leaves the version out matches any.
  - Empty field set: `{}`.
  - Nested struct-field pruning: dotted paths (`{locus, alleles, info.AF}`).
  - Stored index fields carry their arrow signature (`{locus, alleles, at_locus: -> genome (ord)}`).
  - Continuous scan hint: `where <dim> in <intervals>` on `read`, keeping the LHS dimension unchanged:
    ```
    Ref [genome, sample] = read vds.Ref {covered}  where genome in loci(R1)
    ```
- **Scheduled (zipped multi-part reads, folded gathers, sparse fills, zero-column constants, cuts/boxes):**
  Read parts use dimension/role IDs:
  ```
  # Dense zipped read with folded column gather and strip boxes:
  F0 [row] = read data.R {AF, alleles}[row],
                  data.E {GT, DP}[row][K.up_c[][col1]]
             boxes (st: 8)

  # Key-range cuts (actual split values preserved):
  F0 [variant] = read data.R {rid, AF}[variant],
                      data.E {DP}[variant][sample]
                 cut by rid at [10, 50]

  # Reads stored in strips, cut between strips at the first strip of each partition:
  F0 [st, r : row]          = read vds.R {rid, AF}                         cut by st at [3, 6]
  V  [st, col, r : row]     = read vds.V {DP fill NA, present fill False}  cut by st at [3, 6]
  B  [st, col, p : run]     = read vds.B {DP fill NA, covered fill False}  cut by st at [3, 6]

  # Sparse read with per-field fills and zero-column constant:
  V   [st, cb, j, variant]  = read vds.V   {LGT fill NA, LAD fill NA, present = True fill False}
  Ref [cb, st, j, p1 : run] = read vds.Ref {DP fill NA, GQ fill NA}
                              where genome in X1
                              boxes (cb: 1, st: 16)
  ```

### 4. Dimension constructors

Created dimensions, key signatures, and index fields go on the **LHS** (wrap and indent before `=` when long):
- `{+ ...}` carries all existing fields of the input plus the new field(s); `{...}` carries only the listed fields.
- Inside `[...]`, write `[dim : sig]` whenever a constructor creates or changes a key (`sort`, `group`, `join`, `unnest`, `range`). Omit `: sig` on `filter` (inherits input key and ties).

- **`filter`:**
  - Unscheduled: `C1 [col1] {+ up_c: -> col (1:1, ord)} = filter(C, pop == 'EUR')`
  - Scheduled: `F1 [row1 : kept] {+ up_r = coord} = filter(F0, AF > 0.01)`
- **`sort`:** `K1 [col2 : key*(s)] {+ up_s: -> col1 (1:1, onto)} = sort(C1, s, x desc)`
  The header has the key's own names, which `restrict` can make differ from those of the fields sorted by, as in `F3 [col1 : key*(s)] {+ up: -> col (1:1, onto)} = sort(F2, a0)`.
  Ascending by default; write `desc` explicitly. `[col2 : unkeyed]` marks a sort that does not rekey (`order_by`).
- **`group`:**
  - Single-frame form: `G [grp : key(cohort)] {cohort} = group(C1, cohort)` followed by `lookup(C1.{cohort} in G, group)`.
  - Two-frame shorthand: `G [grp : key(cohort)] {cohort}, C2 [col1] {+ to_g: -> grp (onto)} = group(C1, cohort)`.
- **`lookup`:** `R2 [row] {+ at: ->? other} = lookup(R.{locus, alleles} in T)`
  Default match is equality (omitted); `, contains` for interval match; `, group` for total group match (`->`, matches `NA` with `NA`). Makes no new dimension.
- **`join`:** `J [j : key*(k)] {l: -> left (onto, ord), r: ->? right} = join(L, R, left)`
  Kind in `{inner, left, right, outer}`; optional `, contains`. Carries no value fields.
- **`unnest`:** `U [u : unkeyed] {elem, pos, parent: -> row (ord)} = unnest(R.alleles)`
- **`concat`:**
  ```
  D   [col_all] {s, pop},
  C1a [col1]    {+ to_d: -> col_all (1:1, ord)},
  C2a [col2]    {+ to_d: -> col_all (1:1, ord)}
    = concat(C1, C2)
  ```
- **`range`:** `P [pheno : range] {i} = range(12)`
- **`points`:** `Genome [genome] {locus} = points(genome)`
  The frame over a continuous dimension whose one field, `locus`, is its key. Nothing is stored for it, so it is not a `read`. A `lookup` in it gives an index field into the dimension: `Ra [row] {+ at_locus: ->? genome (1:1, ord)} = lookup(R.{rid} in Genome)`. A subscript into a continuous dimension is always a point, so the unscheduled form needs no `contains`.

### 5. Frame-building forms and index statements

- **Four frame-building forms:**
  1. Pure subset / gather / pack: `E1 [row, col1] = E.{GT, DP}[r, C1.up_c[c1]]` or `K [][col1] = C2.{up_c, s, pop}[c1]`.
  2. Fresh frame: `F [dims] = { ... }` (no repeated `F.` prefix per line).
  3. Extend frame: `F2 = F1 + { ... }` (inherits `F1`'s top-level bracket; in scheduled form, extends the same relation with zero join). Sequential single-use extensions may be grouped in one `{ ... }` block where later lines reference earlier ones in the block by bare name (and base fields by `F1.field`).
  4. Combined subset and extend: `F2 = F1.{a, b} + { c[r] = ... }` or `Out [col1] = K.{s, pop, cohort}[][c1] + { sqc[c1] = S.sqc[][c1] }`.
- **Single-value (`=`) vs. aggregated (`<-`):**
  - `=` — at most one value lands on each output cell (map, broadcast, gather, scatter, index copy/composition, and `scan`).
  - `<-` — multiple values may collide on one cell and are combined by the named aggregator (`af[r] <- mean(...)`).
  - `scan`: `running[r, c] = scan sum(E.x[r, c]) over r`.
  - Subscripts have the names of their roles only where a frame uses one dimension twice: `K.val[c: i, c2: j]` (`docs/modules/frames.html#roles-not-positions`).
    Then every role is named, also in the scheduled form: `F1.z[row_cb: cb2, col_cb: cb][row: c2, col: c]` reads the transpose. Leaving the names out is an error.
    The second bracket on the left of a line also names a role that is not the label of its dimension, since that is where the role is made.
  - Index-field output: `kid_c[t]: -> col (ord) = K1.up_c[T2.kid[t]]`.
- **`over` omission rule:**
  - Omit `over ...` whenever every reduced variable appears on the RHS and either there is 1 reduced variable or the aggregator is commutative.
  - When a reduced variable does not appear anywhere on the RHS, write the variables and then the frames that list their coordinates: `n_s[] <- count()  over s in C`, or `n[r] <- count()  over c in E[r, c]`. The subscripts of a frame are left out only if it has one dimension.
    A variable of a second bracket is listed by a field: `over c1 in F1.GT[r1][c1]`.
  - Write `over <v1>, <v2>` when ≥2 variables are reduced by an order-sensitive aggregator (`collect(E.GT[r, c]) over r, c`), and on multi-dimensional `scan`.
- **`for`:** a variable that stays, and that no line of the branch reads, is listed by a frame in the same way: `x[r, c] = R.AF[r]  for c in C`.
  The clauses of a line are in the order `over`, `for`, `where`, `weight`.
- **A frame with no fields** is `R.{}` if it has the coordinates of another, and otherwise a line with a place and no value: `F [row1, col] = { [R1.to[r], c]  for c in E[r, c] }`.
  A read of no field has no second bracket, `E [row] = read mt@1.E {}[row]`, and has a row for each row that is stored.
- **`where` and `weight`:**
  - `where <bool>` for Boolean 0/1 masks.
  - `weight <num>` for numeric weights and continuous measures (`weight bp(p)`, `weight cM(p)`).
  - `where <bool> weight <num>` when both appear.
- **Multi-branch statements:**
  - Single-output multi-branch: consecutive lines inside `{ ... }`.
  - Multi-output multi-branch: emit all outputs of branch 1, then a blank line, then all outputs of branch 2, and so on.
    In the scheduled form an output can have fewer branches than another, and then has no line in the last ones.
  - The order of the branches is the order of their lines, and it is the order in which the aggregator sees them. There is no separate ordering mark.
  - A multi-branch statement can extend a frame, `T = S + { ... }`. The frame then gives every one of its rows a row in the result, so no `for every` is written.
    ```
    T = S + {
      DP[st][r, c]     <- first(V.DP[st, c, S.at[st][r]])      where V.present[st, c, S.at[st][r]]
      exists[st][r, c] <- first(True)                          where V.present[st, c, S.at[st][r]]

      DP[st][r, c]     <- first(B.DP[st, c, S.at_rid[st][r]])  where B.covered[st, c, S.at_rid[st][r]]
      exists[st][r, c] <- first(True)                          where B.covered[st, c, S.at_rid[st][r]]
    }
    ```
- **Names:** a field name that is not a plain identifier is written in backquotes, `` F.`my field`[r] ``, and so is one that the notation uses as a word, such as `over`.
- **Typed literals:** annotate literals whose type is ambiguous (`3i64`, `1.5f32`, `NA: int64`, `[]: array<str>`), with Hail's names for the types. The defaults are bare (`3` for `int32`, `1.5` for `float64`, `True`/`False`, `'str'`), and a call is `call(0, 1)`.
- **Operators bind as in Python,** and a text has only the parentheses it needs. `if a then b else c` binds least.

### 6. Scheduled-only constructs

- **Two brackets `[top][nested]` (strictly at most two bracket groups):**
  - First bracket `[top]`: top-level columns, outer to inner. Never omit an empty first bracket `[]` when a second bracket is present (`K [][col1]`).
  - Second bracket `[nested]`: nested inside the value on each row, outer to inner (omit when empty).
  - Non-dense nested levels are tagged *inside* bracket 2: `[sparse c]` (sparse fiber) and `[map k]` (dynamic-key dict), e.g. `x[r][map k[r][c], i]`.
- **Coordinate encodings in scheduled headers:** omit default positional numbering (show `: pos` only when contrasting); show `[row1 : kept]`, `[grp : key(gene)]`, `[p : run]`, and `[st, r : row]` for a place in a block that is stored as its number in the whole dimension. A `run` coordinate is the last one of the first bracket.
- **Missing rows, fills, optional reads, and `for every`:**
  - Missing-row output/layout fills: `fill <val>` per field (`fill` present iff rows may be missing).
  - Optional reads (outer joins): always parenthesized `(F1.depth[pos = F0.rid[v]] else NA)` even when it is the entire RHS; never use `??`.
  - `for every` on the frame header: `F3 [cb, exon] (for every cb, exon) = { ... }` / `T [st] (for every st in S) = { ... }`.
- **Scheduled lookups, row groups, and continuous run sampling:**
  - Small-frame lookup: `at[v]: ->? t = lookup(F0.gene[v] in T1.name)` (multi-field: `lookup((F0.locus[v], F0.alleles[v]) in (T1.locus, T1.alleles))`).
  - Point of a continuous dimension: `at_rid[st][r]: ->? genome = point(F0.rid[st, r] in genome)`. The right of `in` is a dimension ID, because no relation holds the points; `point` says that nothing is searched or joined.
  - Large-table lookup (disambiguated from index-field gathers via `key = val`): `(F1.depth[pos = F0.rid[v]] else NA)` (multi-field: `(F1.depth[(locus, alleles) = (F0.locus[v], F0.alleles[v])] else NA)`).
  - Row group (disambiguated from reduce-by via `key = val`): `F1 [grp : key(gene)] = { dp[gene = F0.gene[v]][s] <- mean(F0.DP[v][s]) }` (omit redundant `gene = ...` line when aggregates are present; keep it when listing distinct keys only).
  - A stored coordinate read through a list is a plain subscript, for a call and for a run alike: `V.DP[st, c, S.at[st][r]]`, `B.DP[st, c, S.at_rid[st][r]]`. The header's `p : run` says that a subscript there finds the run that contains the point.
  - Packing the rows of a strip, and opening them again. `at` holds the stored coordinate of `r`, and writing through it with `=` is allowed because it is `(1:1)`:
    ```
    S [st] = {
      rid[st][r]                      = F0.rid[st, r]
      at[st][r]: -> row (1:1, ord)    = r
      at_rid[st][r]: ->? genome (ord) = point(F0.rid[st, r] in genome)
    }
    F5 [row] = {
      DP[T.at[st][r]][c] = T.DP[st][r, c]
      rid[T.at[st][r]]   = T.rid[st][r]
    }
    ```
- **Sharing marks, ordering, cuts, and boxes:**
  - Sharing annotations above frame bindings: `@materialize`, `@recompute`, `@one_pass` (`@materialize` with `[]` first bracket is a driver-held value; with a non-empty first bracket it is stored tiles or a relation).
  - Cuts on `read`, by key fields or by a block variable, with the cut points themselves: `cut by k1, k2 at [v1, v2]`, `cut by st at [3, 6]`.
  - Block boxes on `read` or tile-product statements: `boxes (cb: 2, cb2: 1, st: 32)` (no synthetic `B[b, i]` frame; the statement subscripts materialized `G[st, cb]` and `G[st, cb2]` directly so erasure recovers the unscheduled statement).
  - Tasks that bring together the rows of several partitions before they add them up, for a small product: `K [] = { ... } in 2 tasks`, where `boxes` would be.
  - No separate `loops:` banner (`[top][nested]` + `grids:` specifies the full loop order).
- **Action terminator:** `collect <Frame>` or `write <Frame> to <path>`.

### Reference example (Canary 1, scheduled)

```
dims:
  row : key(locus, alleles)
  col : unkeyed
grids:
  row = (st, r) by data.strips
  col = (cb, c) by data.col_blocks

C  [col]                          = read data.C {s, pop, cohort, mean_dp}
C1 [col1 : kept] {+ up_c = coord} = filter(C, pop == 'EUR')
G  [grp : key(cohort)] {cohort}   = group(C1, cohort)

@materialize
Q  [][grp]                        = G.{cohort}[g]

C2 = C1 + { to_g[c1]: -> grp (onto) = lookup(C1.cohort[c1] in Q.cohort) }

@materialize
K  [][col1]                       = C2.{up_c, s, pop, cohort, mean_dp, to_g}[c1]

F0 [row] = read data.R {AF, alleles}[row],
                data.E {GT, DP}[row][K.up_c[][col1]]
           boxes (st: 8)

F1 [row1 : kept] {+ up_r = coord} = filter(F0, AF > 0.01)

F2 = F1 + {
  exists[r1][c1]        = coalesce(F1.DP[r1][c1] >= 10, False)
  ac[r1][K.to_g[][c1]] <- allele_counts(F1.GT[r1][c1])             where exists[r1][c1]
  seen[r1][K.to_g[][c1]] <- count()                                where exists[r1][c1]
  cs[r1][g]             = call_stats(ac[r1][g], len(F1.alleles[r1]))
  qc[r1]               <- dict(Q.cohort[][g], cs[r1][g])           where seen[r1][g] > 0
}

F3 [row2 : kept] {+ up_r1 = coord} = filter(F2, qc['A'].AN > 100)

S [] = {
  sqc[][c1] <- stats(F3.DP[r2][c1])                                where F3.exists[r2][c1]
}

Out [col1] = K.{s, pop, cohort, mean_dp}[][c1] + {
  sqc[c1] = S.sqc[][c1]
}
Out2 [col2 : key*(s)] {+ up_s: -> col1 (1:1, onto)} = sort(Out, s)
write Out2 to path
```

## Steps

1. Write the format up as a new topic page, "Notation", and have the pages that define notation today link to it: `docs/modules/frames.html`, `docs/modules/schedule.html` and `docs/modules/layout.html`.
2. Write the examples of the walkthroughs in it, and check them with the parser.
3. Write the examples on the other pages in it, about 30 pages with code in all.
   Examples of frames that the prototype can parse are checked with the parser too.

## Done when

- The new page has the format, and no other page defines a part of it differently.
- The design pages in `docs/` use the new notation, and the checks pass.
