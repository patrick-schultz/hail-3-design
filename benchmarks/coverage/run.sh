#!/bin/sh
# Compare the plan for coverage by exon with a hand-written loop. See README.md.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/dense-calls-benchmark
[ -d "$data/short.vds" ] && [ -d "$data/long.vds" ] || "$here/../dense_calls/run.sh"
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example coverage
run="$root/target/release/examples/coverage"

# One at a time, so that none slows another.
for outputs in 1 9; do
    for threads in 1 8; do
        "$run" "$data/short.vds" 1000 "$threads" loop "$outputs"
        "$run" "$data/short.vds" 1000 "$threads" plan "$outputs"
    done
    "$run" "$data/long.vds" 2000 1 loop "$outputs"
    "$run" "$data/long.vds" 2000 1 plan "$outputs"
done
