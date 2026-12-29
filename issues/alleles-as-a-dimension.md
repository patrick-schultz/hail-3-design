# Make alleles a dimension

## The question

The design says that `LA` holds coordinates of an allele dimension (`docs/topics/combiner.html#alleles-as-a-dimension`), and that a named allele dimension is the first extension beyond two (`docs/modules/layout.html#more-than-two-dimensions`).
Neither page works it out.
Until then the prototype reads `LA`, `LGT` and `LAD` as arrays and calls, and `hl.vds.sample_qc` needs functions of a whole call, `n_singletons` and `n_of_kind`, that exist only for it.

This comes before the storage format, because it decides what `LA` is on disk.

## The candidate

The local alleles of a call are a dimension of their own, `local`, which is ragged in the variant and the sample.
`allele` is ragged in the variant, and `copy` has the two alleles of a genotype:

```
A   [allele]                 {kind, is_alt, …}
L   [variant, sample, local] {allele: ->? allele, LAD}      # allele is LA
LGT [variant, sample, copy]  {to: ->? local}                # within the same call
GT  [variant, sample, copy]  = { to[v, s, i]: ->? allele = L.allele[v, s, LGT.to[v, s, i]] }
```

**Why `local` is a dimension, and not only the places of a sparse level over `allele`.**
A genotype is an index field into the alleles, and `LGT` says more: that the allele is one of the call's own.
An index field into `allele` can point to any of them, so it cannot be stored as a place in `LA`.
It can exactly when it factors through `L.allele`, which is one-to-one within a call, and then in one way.
So what may only point to what is present points into the dimension of what is present.
A `group` by variant, sample and allele makes both from a plain `GT`: the groups are `L`, and the index field into them is `LGT`.
A stored `L` can have more, because a call can list an allele that its genotype does not have.

What follows:

- `LA` is an ordinary index field, and storing ids or places is how it stores a coordinate.
- `LAD` has a value at every local allele, so it needs no fill. A 0 for the others appears only in a statement that asks for the depth of every allele.
- Only the variant is a sparse level, `LAD[strip, s][sparse v, l]`, and `l` is a list in each stored call.
- Merging datasets rewrites `LA` and no other field, because nothing else mentions `allele`.
- `lgt_to_gt` is the gather above, and `sample_qc` needs no function of its own:

```
F [allele] = { ac[GT.to[v, s, i]] <- count()  over v, s, i in GT }
F1 [sample] = {
  n_singleton[s]  <- count()  where F.ac[GT.to[v, s, i]] == 1 and A.is_alt[GT.to[v, s, i]]
  n_transition[s] <- count()  where A.kind[GT.to[v, s, i]] == 'ti'
}
```

## Steps

1. Say what a ragged dimension is when it is not the places in a block: its extent depends on two roles, and it is inside a sparse level (`docs/modules/frames.html#one-ragged-structure`).
2. Make it part of the type that an index field stays within its parent, as `LGT.to` stays within its call.
   For the places in a block, whoever writes the statement has to know that today.
3. Say how a call stays one packed number, so that the loop over `copy` runs inside a kernel, and how `lower` knows.
4. Design `PL` and `LPL`, which are over the unordered pairs of alleles, and what filtering alleles does to them.
5. Say which methods use the dimension.
   A Hail 2 script still sees `LA`, `LGT` and `AD` as values, so the functions on whole calls stay.
6. Rewrite `hl.vds.sample_qc` with it in the prototype. The results must not change.
7. Read `LA` as ids, and measure what turning them into alleles costs.

## Done when

- The design is on `docs/modules/layout.html` and `docs/modules/frames.html`, and `docs/topics/combiner.html` agrees with it.
- `sample_qc` runs without `n_singletons` and `n_of_kind`, or a page says why not.
- `docs/modules/frames.html#one-ragged-structure` is closed.
