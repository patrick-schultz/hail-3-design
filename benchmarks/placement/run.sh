#!/bin/sh
# Compare calls and reference blocks that are stored as rows or as lists. See README.md.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/placement-benchmark
mkdir -p "$data"
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example placement --example sweep
placement=$root/target/release/examples/placement

# Samples, strips of 4,096 rows, rows that a block covers, and the part of the cells that has a call.
[ -d "$data/long" ] || "$placement" generate "$data/long" 10000 4 50 0.02
[ -d "$data/short" ] || "$placement" generate "$data/short" 10000 2 5 0.02
[ -d "$data/thin" ] || "$placement" generate "$data/thin" 20000 4 200 0.005

# One at a time, so that none slows another.
for form in long short thin; do
    for threads in 1 4; do
        echo "$form, $threads threads"
        "$placement" bench "$data/$form" "$threads"
        "$root/target/release/examples/sweep" "$data/$form/rows" "$threads"
    done
done
