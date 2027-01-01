# Build the random functions

## The problem

`docs/topics/random-numbers.html` says how random numbers work, and only the function for a uniform number exists, in `benchmarks/random_numbers`.
It does not block proving the core design in the prototype (`issues/epic-core-design.md`).

## Steps

1. In `functions`: `rand_unif`, `rand_bool`, `rand_int32`, `rand_int64` and `rand_norm`, with a seed and a uid.
   Each takes its bits from a source, so that a test can give it those of Hail 2 and compare with fixtures.
2. In `storage`: a `uid` field on every read, from the numbers the files have.
3. In `hail2`: the uid of each dimension, by the table on the page, and the suite that no two coordinates of a generated table have the same one.
4. In `hail-python`: `seed`, `global_seed` and the counter.
5. `sample_rows`, `sample_cols`, `hl.shuffle`, and the other distributions.
   Hail 2 takes some of them from a Java library (`Random.scala`), so choose what to test them against: the same numbers, or the distribution.

## Done when

A script that uses each function gives the same numbers with one worker and with several.
Each function that makes its numbers as Hail 2 does gives the same ones from the same bits, and the others have the right distribution.
