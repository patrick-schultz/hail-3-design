# Make alleles a dimension

Blocked by: `issues/group-the-lines-of-a-statement.md`

## The problem

The design says that `LA` holds coordinates of an allele dimension (`docs/topics/combiner.html#alleles-as-a-dimension`), and that a named allele dimension is the first extension beyond two (`docs/modules/layout.html#more-than-two-dimensions`).
Neither page works it out.
Until then the prototype reads `LA`, `LGT` and `LAD` as arrays and calls, and `hl.vds.sample_qc` needs functions of a whole call, `n_singletons`, `n_singletons_of_kind` and `n_of_kind`, that exist only for it.

This comes before the storage format, because it decides what `LA` is on disk.

## The design

The decisions below are agreed.
Ragged dimensions and calls that hold coordinates are built and on the pages, and the rest is neither.
This is `sample_qc` with all of them:

```
R  [variant]                 {alleles}
A0 [variant, allele : range in variant] {elem, pos} = elements(R.alleles)
V  [variant, sample]         {GT: call -> allele, DP}
A  [variant, allele]         = { is_alt[v, a] = A0.pos[v, a] > 0, kind[v, a] = … }
C  [variant, sample, copy : range in (variant, sample)] {elem: -> allele} = elements(V.GT)
F  [variant, allele]         = { ac[v, C.elem[v, s, i]] <- count() }
F1 [sample] = {
  deep[s]         <- count()  where V.DP[v, s] >= 20
  n_singleton[s]  <- count()  where (F.ac[v, C.elem[v, s, i]] == 1) & A.is_alt[v, C.elem[v, s, i]]
  n_transition[s] <- count()  where A.kind[v, C.elem[v, s, i]] == 'ti'
}
```

The lines of `F1` go over different variables: `deep` over the calls, and the others over the copies in them (`docs/topics/why-frames.html#lines-decision`).

The depths are `AD[v, s, a]`, over `[variant, sample, allele]`.

An example of one call, at a variant with the alleles `[A, C, T]`:

```
GT = 0/2            # A on the first copy, T on the second
AD = [12, NA, 9]

copy i   C.elem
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
  V  [variant, sample]        {LGT: call -> local}
  C  [variant, sample, copy]  {elem: -> local} = elements(V.LGT)
  GT [variant, sample, copy]  = { to[v, s, i] = L.allele[v, s, C.elem[v, s, i]] }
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

`docs/topics/alleles-as-a-dimension.html#ragged` has the design, with its decision and the alternatives, and `docs/topics/notation.html#ragged` the text.
The frames, the text and `model` have it, with `elements` as the only constructor.
`restrict` and `schedule` reject a program with a ragged dimension.

Not part of this issue:

- **A constructor under a parent,** such as a filter of the alleles within a row, or a group within one. The mathematics is the same for each of them.
- **`pairs`,** which makes each point of a header one coordinate of a new dimension, for `split_multi` and `explode_rows`. The `unnest` on the pages is `pairs` of `elements`. `entries()` could be `pairs` of a filter under each row, which would replace the decision `docs/modules/hail2.html#entries-is-collect-and-unnest`.
- **What makes the alleles of a merged site,** and the field `to: -> allele(R1.to)` that says where each allele of an input row goes. It groups the alleles of all the rows that go to one site.

### 2. A call says which dimension its numbers count

`docs/topics/alleles-as-a-dimension.html#calls-hold-coordinates` has the design, with its decision and the alternatives, and `docs/topics/notation.html#calls` the text.
The frames, the text and `model` have it.
`restrict` and `schedule` reject a program with such a call.

Still to decide or to build:

- **`elements(R.alleles)` lists the alleles** (agreed). The array stays, because it is in the row key and scripts read it. When `GT` is stored as a `call -> allele`, its read names that frame as what lists `allele`, so a read has to accept the elements of a stored array there. Fields such as `AF` can later be stored over the same dimension.
  The alternative is a stored frame over `[variant, allele]`, with the array as the layout of one of its fields.
- **In the scheduled IR `elem` is a field of the calls' own relation that takes no column** (agreed), and so are the elements of `R.alleles`:

  ```
  C = G + { elem[strip, c][sparse r : row, i]: -> allele = elements(G.GT[strip, c][r]) }
  ```

  So a loop over the copies is a loop over places inside a value, and expressions are the same as in the unscheduled form.
  The alternatives: a real column, which is about twice as long as the calls. Or the copy as a subscript, `G.GT[strip, c][r][i]`: then erasing the schedule has to invent the frame `C`, and every reader depends on how the call is stored.
- **A number with no allele is found in the kernels that read or write at an allele** (agreed), so that the lookup by number costs nothing.
  The catch: a bad call that is only asked `is_het` raises no error, though `model` raises one. A page has to state this exception.
  The alternative is a check in the lookup, which takes one more join.
- **The kind of an allele** should be a function of two strings, `allele_kind(ref, alt)`, in place of `allele_kinds(R.alleles[r])[pos]`.
- **Other values that hold coordinates,** such as `LA` as an `array -> allele`, and a call inside a struct. The rule is the same for each.
- **Phasing** (`docs/topics/alleles-as-a-dimension.html#phasing`), as an index field from a copy to a haplotype of its phase set:

  ```
  C [variant, sample, copy] {elem: -> allele, hap: ->? hap(set, sample)}
  ```

  In VCF, a phase set is "a set of phased genotypes" of one sample, and does not have to be a range of positions: calls that are not phased can lie between its members.
  So "the calls in this interval are phased together" is a layout for `hap`, which is good when the sets are long, with the exceptions stored next to it.
  `phase_by_transmission` in Hail 2 gives calls whose first allele is the father's, so there the order means something in one call alone.
  Nothing in this issue needs it.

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
  It also needs an exception to `docs/topics/why-frames.html#symmetry`, under which no field is marked as symmetric.
  Here the triangle would be the layout of one short list, which is more contained than half of a large matrix.
- **Over a `genotype` dimension** of unordered pairs of alleles, with its two alleles as index fields.
  Sums are right, and no field is symmetric.
  A map of alleles gives a map of genotypes, so both filters go through that map, which has to put the two alleles back in order.

We lean towards the matrix for reading and filtering, and the `genotype` dimension for sums.
A call with one copy has a likelihood for each allele, which neither form covers.

### 6. One rule for everything ragged

The places in a block, the elements of an array, the alleles of a variant and the copies of a call follow the same rule, which closes `docs/topics/alleles-as-a-dimension.html#one-ragged-structure`.
Ties under a key stay a flag on the dimension, because nothing reduces over them yet.

### Hail 2 scripts

A script still sees `LA`, `LGT` and `LAD` as plain values, read as they are stored and in their stored order, so `LAD[0]` and `lgt_to_gt(LGT, LA)` work as now.
Methods that we write, such as `sample_qc`, use only `GT` and `AD`.
The `hail2` module could later recognise `lgt_to_gt(LGT, LA)` as `GT`.
Only `n_singletons`, `n_singletons_of_kind` and `n_of_kind` go, which were made up for the prototype.

## Steps

Stop after each one to show what it taught us.

1. Rewrite `sample_qc` (`crates/core/src/testing/sparse.rs`), and check it against `crates/core/fixtures/sparse_methods.json`. The results must not change.
   `V.GT` is still computed by `lgt_to_gt` from `LGT` and `LA`, and then looked up by number.
   The program is there, as `SAMPLE_QC_OVER_ALLELES`, and agrees with Hail 2 in `model`.
   What is missing is the copies in `restrict`, `schedule` and `lower`.
   Time it against the functions it replaces. If it takes more than about 1.5 times as long, show that before going further, and look for a special case.
2. Local alleles as layout: the sparse level over `allele`, `GT` stored by place in it, and the rule for `is_het`. The program then reads `GT`, and `lgt_to_gt` is gone from it.
   First settle the notation, and whether `local` is better as a role of the scheduled IR.
3. Read `LA` as ids, and measure the lookup, with and without a dictionary for each block.

Each step moves its part of the design onto the pages:

- `docs/modules/layout.html#more-than-two-dimensions` says that the local alleles are a dimension, which this drops. It keys the alleles by their parent, which agrees.
- `docs/modules/layout.html#coordinates` has no coordinate that is a place in a list of the same entry.
- `docs/topics/combiner.html#alleles-as-a-dimension` has a flat `allele`, where `allele(site)` is meant, and `LA` as a field in its statements.
- The decision on local alleles goes on `docs/modules/layout.html`, with its alternatives. The open one on `PL` goes on `docs/modules/layout.html`.

## Done when

- The design is on `docs/modules/layout.html` and `docs/topics/alleles-as-a-dimension.html`, which is now a stub, and `docs/topics/combiner.html` agrees with it.
- `sample_qc` runs without `n_singletons`, `n_singletons_of_kind` and `n_of_kind`, or a page says why not.
- `docs/topics/alleles-as-a-dimension.html#one-ragged-structure` is closed, and `PL` is an open decision with both forms.
