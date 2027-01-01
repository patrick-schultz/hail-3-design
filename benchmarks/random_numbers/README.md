# Random numbers as a function of uids

Our random function, which is PMAC over AES (`pmac.rs`), and Hail 2's, over Threefry (`threefry.rs`): whether they are right, what they cost, and whether a scan can supply the uids.
The results and what they mean are on `docs/topics/random-numbers.html`.

```sh
cargo build --release --example random_numbers
target/release/examples/random_numbers check
target/release/examples/random_numbers neighbours
target/release/examples/random_numbers rows
target/release/examples/random_numbers bench
```

Each takes a second or two after the build.
Nothing else should be running on the machine for `bench`.

| Command | What it does |
| --- | --- |
| `check` | For ours, whether a number is the same alone and in a batch, and whether different uids, counters and seeds give different bits. For Hail 2's, compares `rand_unif` with eight values that 0.2.139 gave for `seed=7` and `global_seed=0`. |
| `neighbours` | Looks for a bias, and for correlation between neighbours, with 200 seeds and 40 million numbers for each. |
| `rows` | Writes three Parquet files to a temporary directory, and scans them with and without a filter, whole and split. Each row has to come with the right file and row number. |
| `bench` | Times a uniform number for each of 16.4 million entries, on one thread. |

Of 200 seeds, a score can be 0.2 away from 1 by chance.
With 5,000 seeds the three were 0.98, 1.02 and 0.99, where chance gives 1 ± 0.02.

The time in Hail 2 is for 20 million entries of a `range_matrix_table` in one partition, on one thread with Java 21.
A sum of `hl.rand_unif(0.0, 1.0)` took 22.8 ns per entry, and a sum of the product of the row and column index 6.6.
