# Make alleles a dimension

## The problem

The design says that `LA` holds coordinates of an allele dimension (`docs/topics/combiner.html#alleles-as-a-dimension`), and that a named allele dimension is the first extension beyond two (`docs/modules/layout.html#more-than-two-dimensions`).
Neither page works it out.
Until then the prototype reads `LA`, `LGT` and `LAD` as arrays and calls, and `hl.vds.sample_qc` needs functions of a whole call, `n_singletons`, `n_singletons_of_kind` and `n_of_kind`, that exist only for it.

This comes before the storage format, because it decides what `LA` is on disk.

## The design

The decisions below are agreed, and none is built yet.
The mathematics of ragged dimensions is on `docs/topics/algebra.html#ragged-dimensions`, and the rest is on no page.
This is `sample_qc` with all of them:

```
R  [variant]                 {alleles}
V  [variant, sample]         {GT, DP}
A0 [variant, allele : range in variant] {elem, pos} = elements(R.alleles)
A  [variant, allele]         = { is_alt[v, a] = A0.pos[v, a] > 0, kind[v, a] = … }
C  [variant, sample, copy : range in (variant, sample)] {to: ->? allele} = copies(V.GT in A0)
F  [variant, allele]         = { ac[v, C.to[v, s, i]] <- count() }
F1 [sample] = {
  deep[s]         <- count()  where V.DP[v, s] >= 20
  n_singleton[s]  <- count()  where F.ac[v, C.to[v, s, i]] == 1 and A.is_alt[v, C.to[v, s, i]]
  n_transition[s] <- count()  where A.kind[v, C.to[v, s, i]] == 'ti'
}
```

The depths are `AD[v, s, a]`, over `[variant, sample, allele]`.

An example of one call, at a variant with the alleles `[A, C, T]`:

```
GT = 0/2            # A on the first copy, T on the second
AD = [12, NA, 9]

copy i   C.to
0        0  (A)
1        2  (T)
```

It can be stored as Hail 2 does, by the alleles that the call has:

```
LA  = [0, 2]        # the alleles of this call are A and T
LGT = 0/1           # places in LA
LAD = [12, 9]
```

### Local alleles are layout

`LA`, `LGT`, `LAD` and `LPL` are how `GT`, `AD` and `PL` are stored, and no statement needs them, except for [scripts that read them](#hail-2-scripts).
`LA` is the list of coordinates of a sparse level over `allele`, which the fields of an entry share.
In a scheduled header, as a sketch whose notation is not decided:

```
V [strip, sample] {AD[sparse v][sparse a : allele] fill NA, GT[sparse v] by place in a}
```

This is how the entries themselves are treated: a VDS stores only some of them, and they are written over `[variant, sample]`, with a fill and `present`, not over a dimension of stored calls.

What the layout then has to do:

- **An index field can be stored as a place in a sparse list of the same entry,** as `LGT` is. This is a new form of a coordinate. It holds only if every allele of the genotype is in the list, so the writer checks that, and a value that is not there is an error.
- **Reading through such a field** goes to the place directly in a field with the same list, such as `AD`, and through the list to a field on the alleles, such as `F.ac`.
- **A merge moves `GT`, `AD` and `PL` to new alleles, and must write only the list.** That needs a rule: renaming the coordinates of a sparse level one-to-one changes its list and nothing else.
- **`is_het(GT)` needs no lookup,** since it only asks whether two alleles are equal, and different places are different alleles. This is a small rule for the functions that it holds for.

What it costs:

- The IR does not know that `AD` was stored at an allele that the call has. A missing one reads as `NA`.
- Two local alleles that are sent to one allele have to be combined by the statement that does it, as downcoding does with `min`. That is also an advantage, since nothing is kept apart silently.
- **The order of `LA` has no meaning in the IR, and a Hail 2 script can see it.** Hail 2's combiner maps `LA` and does not sort it (`renumber_entry` in `hail/vds/combiner/combine.py`), so it can differ from the order of the row's alleles. So a list cannot be assumed to be in order, either.

**The alternatives**, which we may come back to:

- **`local` as a dimension in both levels of the IR,** ragged in the variant and the sample:

  ```
  L  [variant, sample, local] {allele: ->? allele, LAD}          # allele is LA
  C  [variant, sample, copy]  {to: ->? local} = copies(V.LGT in L)
  GT [variant, sample, copy]  = { to[v, s, i] = L.allele[v, s, C.to[v, s, i]] }
  ```

  Its reason was that an index field into `allele` can point to any allele, and `LGT` only to one that the call has.
  That is a fact about storage. `L.allele` is one-to-one within a call, so `local` is a subset of the alleles for each entry, and a field on a subset says the same as one that is `NA` elsewhere, with a `present` field.
  So it can express nothing more, except two local alleles for one allele.
  If a statement ever needs the subset as a dimension, a [filter under each entry](#1-a-ragged-dimension-is-written-with-its-parents) on `present` could make it.
- **`local` as a dimension only in the scheduled IR.**
  The places in an entry's list would be a ragged role there, as the places in a block are, and `schedule` would write `GT` as an index field into them.
  Then `lower` needs no special form of coordinate: it sees `LAD[strip, s][v, l]` and a gather through `LA`, and which gathers can be skipped is visible in the scheduled frames.
  Erasing the schedule has to turn the pair of an entry and a place back into an allele, as it does for a block and a place in it.
  Take this one if the new coordinate form or the two rules above turn out to need special cases in `lower`.

### 1. A ragged dimension is written with its parents

`F.ac[v, a]`, never `F.ac[a]`: an allele means something only within its variant, and a copy only within a variant and a sample.

- **An index field into a ragged dimension says which parent it lands under.** `C.to[v, s, i]` is an allele of `v`. So nobody has to know or prove that it stays in the same variant, and `lower` sees that `F.ac[v, …]` is in the strip of `v`.
- **A header can go through an index field.** `allele(R1.up)` is the alleles of the row that a filtered row came from, so an ordinary statement can keep a field on them, and a merge can say where it sends an allele:

  ```
  R1 [row1] {+ up: -> row} = filter(R, AF > 0.01)
  A1 [row1, allele(R1.up)] = { is_alt[r1, a] = A0.pos[R1.up[r1], a] > 0 }

  A2 [row, elem] {to: -> allele(R1.to)}                 # a merge, where R1.to goes from input rows to sites
  AD[R1.to[r], s, A2.to[r, a]] = AD[r, s, a]
  ```

- **One rule checks reads, writes and the places in a block.** A coordinate in `D(u)` fits a role `D` whose parent has the subscript `t` if `u` and `t` have the same normal form, with copies of index fields taken out. `Place::source` in `crates/core/src/frames/cells.rs` computes it. `Variables::new` in `crates/core/src/frames/scheduled.rs` has the rule for one parent that is a block.
- **Two paths that only the data make equal are rejected.** Then a Lookup by key has to say it.
- **The dimension knows the dimensions of its parents, and each frame records the coordinates they are at.** A parent can be ragged itself, so arrays of arrays need no other rule.
- **A child cannot outlive its parent:** no output keeps `a` in `allele(v)` and reduces `v`.
- **The facts about an index field do not change.** They are about the parent and the place together.
- Blocks that `schedule` chooses stay out of the unscheduled IR.

**In the text,** a ragged dimension is described once, where it is introduced, next to its key: `allele : range in row`. A stored one has the same words under `dims:`.
A header names the parent only if it goes through an index field, or if the parent's dimension is at two roles. So `[row, allele]` means `allele(row)`.

**What makes one** is `elements(R.alleles)`, over every role of the frame it is given, with the fields `elem` and `pos`.
Its dimension has a range key under each parent, so `pos` is free, and `copies(V.GT in A0)` can check that the numbers of a call count something numbered. Alleles that were filtered are rejected there.

Not built in this issue:

- **A constructor under a parent,** such as a filter of the alleles within a row, or a group within one. The mathematics is the same for each of them.
- **`pairs`,** which makes each point of a header one coordinate of a new dimension, for `split_multi` and `explode_rows`. The `unnest` on the pages is `pairs` of `elements`. `entries()` could be `pairs` of a filter under each row, which would replace the decision `docs/modules/hail2.html#entries-is-collect-and-unnest`.
- **What makes the alleles of a merged site,** and with them `A2.to`. It groups the alleles of all the rows that go to one site.

**The alternatives:**

- **A constructor for a parent that changes,** `A1 [row1, allele1] {+ up: -> allele} = along(A0, R1.up)`.
  Then a header holds only roles. But naming a subexpression can take a new dimension, and going through two index fields in turn gives another dimension than going through both at once. So what `restrict` makes would depend on the order of its rewrites.
- **One flat coordinate for each allele,** with an index field to its variant, as `Unnest` has.
  Then a statement needs the fact that `C.to` and `v` agree, and a reduction within an entry has to group by the entry. A frame over two alleles of one variant, as `PL` is, would need a join.
- **The parent in every header,** `F [variant, allele(variant)]`. Each line is complete, and there is more to read. It is not done for the places in a block either.

What would reverse the first: many programs whose paths are equal and have different normal forms.

### 2. A call stays a value, and `copies` is a view of it

A call is a short array of allele numbers with a phasing bit, packed into one `int32`.
So it is treated as an array is (`docs/modules/frames.html#arrays-are-values-decision`): the value for a question about the whole call, and a view as a dimension to reduce over its parts.

| | Array | Call |
| --- | --- | --- |
| Value | `alleles = ['A', 'C', 'T']` | `GT = 0/2` |
| View | `elements(R.alleles)` | `copies(V.GT in A0)` |
| Coordinates | 0, 1, 2 | 0, 1 |
| Field on them | the allele | `to`, an index field into `allele` |

- `copy` is ragged in the variant and the sample: a call can have one copy, as on chrY.
- `in A0` names the dimension that the numbers in the call count. `C.to` is then an ordinary index field.
- `is_het(V.GT[v, s])` and the other functions on whole calls stay.
- The view is not materialized. The scheduled header marks `copy` as packed in a call, so `lower` reads there that a loop over `copy` runs inside a kernel.
- A missing call has no copies, and neither has a call of ploidy 0. A statement that has to tell them apart asks `is_defined(V.GT[v, s])`.
- The copies of an unphased call have no meaningful order, so an aggregator that depends on the order, such as `first`, should not be used over them. Phasing is read from the value.

**We expect to revisit this.**
It is a subtle part of the design, and the options below were considered and not chosen.
Record them with the decision when it moves to a page.

- **A call type that names its dimension, `GT: call -> allele`.**
  `copies(V.GT)` then needs no `in A0`, and a call that counts in another dimension is a type error.
  This matters less without `local`, since a call then has only the alleles to count in.
  It would be the first value type with coordinates inside: today a field is a value or an index field (`FieldType` in `crates/core/src/frames.rs`), and `HailType::Call` is plain.
  Every function that takes or returns a call would have to carry the dimension, and a literal such as `call(0, 0)` has none.
- **No call value: `GT` is only a field over `copy`, and one number is its layout.**
  This is closest to "a layout is not in the expressions".
  But `is_het` becomes a reduction nested in a `where`, and the phasing and whether the call is missing need fields of their own over (variant, sample).
- **Only functions on whole calls, as now.**
  Each question about the alleles of a call needs a function of its own, or lambdas.

What the choice costs: naming the wrong dimension is not caught, as when a script's `LGT` is read as a `GT`.
What would reverse it: that mistake being made in practice, a second value type that holds coordinates, or a computed call whose dimension is hard to name.

### 3. General kernels, with special cases where they pay

- Two general parts are new: expanding the copies in each sample's list, and looking up a place in a list of lists, for `LA` and for a field on the alleles. After them come `over` and `scatter`, which exist.
- The expanded copies are made once and shared by every output of a statement. Today each function decodes the call again.
- A special case is recognised by its local pattern, and tested against the general kernels. Where it is not always faster, `schedule` chooses it, not `lower`.
- The risk is that the expanded lists are about twice as long. So a slow general kernel does not change the design, but a fast case that cannot be recognised locally would.

### 4. Whether `LA` stores ids or places is layout

- `LA` lists coordinates of `allele`, and the scheduled header says how they are stored, by key or by place in the row's list. Both forms exist for other coordinates (`Coord::Key` and `Coord::Position` in `crates/core/src/layout.rs`).
- **Ids** make merging cheap, since no call is rewritten. They stay the form of our own VDS (`docs/topics/combiner.html#la-stores-ids`).
- **Places** are ready for compute, and mean something only next to the dataset's own list of alleles. Hail 2 stores them.
- To compute with ids, each is found in the short list of its variant, which is one more pair for `docs/modules/align.html`.
- **To measure: ids with a dictionary for each block.** The calls hold small numbers into it, so each distinct id is looked up once for a block and not once for each call, and a merge could keep the blocks as they are.

### 5. `PL` is designed and not built, and its form stays open

For calls with two copies `PL` is a symmetric matrix over the alleles, stored as its lower triangle.
`LPL` is how it is stored when the alleles are sparse: the triangle over the call's own alleles, with `NA` for the others.

- **As a matrix.** Reading and filtering are ordinary statements, with `up` from a kept allele to the old one, and `down` from an old allele to a kept one or to the reference:

  ```
  PL1[v, s, a, b] = PL[v, s, up[a], up[b]]               # Hail 2's subset
  PL1[v, s, down[a], down[b]] <- min(PL[v, s, a, b])     # Hail 2's downcode
  ```

  A sum over both roles counts a heterozygote twice, which `min` does not mind and a sum of probabilities does.
  It also needs an exception to `docs/modules/frames.html#symmetry`, under which no field is marked as symmetric.
  Here the triangle would be the layout of one short list, which is more contained than half of a large matrix.
- **Over a `genotype` dimension** of unordered pairs of alleles, with its two alleles as index fields.
  Sums are right, and no field is symmetric.
  A map of alleles gives a map of genotypes, so both filters go through that map, which has to put the two alleles back in order.

We lean towards the matrix for reading and filtering, and the `genotype` dimension for sums.
A call with one copy has a likelihood for each allele, which neither form covers.

### 6. One rule for everything ragged

The places in a block, the elements of an array, the alleles of a variant and the copies of a call follow the same rule, which closes `docs/modules/frames.html#one-ragged-structure`.
Ties under a key stay a flag on the dimension, because nothing reduces over them yet.

### Hail 2 scripts

A script still sees `LA`, `LGT` and `LAD` as plain values, read as they are stored and in their stored order, so `LAD[0]` and `lgt_to_gt(LGT, LA)` work as now.
Methods that we write, such as `sample_qc`, use only `GT` and `AD`.
The `hail2` module could later recognise `lgt_to_gt(LGT, LA)` as `GT`.
Only `n_singletons`, `n_singletons_of_kind` and `n_of_kind` go, which were made up for the prototype.

## Steps

Stop after each one to show what it taught us.

1. Ragged dimensions in the `frames` module, the text form and `model`, with `elements` as the only constructor.
   A parent can be a role or go through index fields, in reads, in writes and in headers, and there can be several.
   `restrict` and `schedule` have an error that names what is not built, until step 3 needs them.
2. `copies` of a plain `GT`, which `lgt_to_gt` still computes from `LGT` and `LA`.
3. Rewrite `sample_qc` (`crates/core/src/testing/sparse.rs`), and check it against `crates/core/fixtures/sparse_methods.json`. The results must not change.
   Time it against the functions it replaces. If it takes more than about 1.5 times as long, show that before going further, and look for a special case.
4. Local alleles as layout: the sparse level over `allele`, `GT` stored by place in it, and the rule for `is_het`. The program then reads `GT`, and `lgt_to_gt` is gone from it.
   First settle the notation, and whether `local` is better as a role of the scheduled IR.
5. Read `LA` as ids, and measure the lookup, with and without a dictionary for each block.

Each step moves its part of the design onto the pages:

- `docs/modules/frames.html#ragged` says that only scheduled frames have ragged roles.
- `docs/modules/frames.html#arrays-are-values-decision` has `Unnest`, which is flat, as the only way from an array to a dimension. It needs `elements`, and `Unnest` as the pairs of it.
- `docs/modules/frames.html` needs a decision on headers that go through an index field, with the alternatives above.
- `docs/modules/layout.html#more-than-two-dimensions` says that the local alleles are a dimension, which this drops. It keys the alleles by their parent, which agrees.
- `docs/modules/layout.html#coordinates` has no coordinate that is a place in a list of the same entry.
- `docs/topics/combiner.html#alleles-as-a-dimension` has a flat `allele`, where `allele(site)` is meant, and `LA` as a field in its statements.
- `docs/topics/notation.html` has no ragged dimension in an unscheduled frame, and neither `range in row` nor `allele(R1.up)`.
- The decision on calls goes on `docs/modules/frames.html`, and the one on local alleles on `docs/modules/layout.html`, each with its alternatives. The open one on `PL` goes on `docs/modules/layout.html`.

## Done when

- The design is on `docs/modules/layout.html` and `docs/modules/frames.html`, and `docs/topics/combiner.html` agrees with it.
- `sample_qc` runs without `n_singletons`, `n_singletons_of_kind` and `n_of_kind`, or a page says why not.
- `docs/modules/frames.html#one-ragged-structure` is closed, and `PL` is an open decision with both forms.
