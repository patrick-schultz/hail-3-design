#!/bin/sh
# Compare tasks cut by rows with tasks cut by samples. See README.md.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example task_shape
task_shape=$root/target/release/examples/task_shape
# Each task multiplies on its own thread.
export RAYON_NUM_THREADS=1

# One at a time, so that none slows another.
for samples in 100000 1000000; do
    "$task_shape" statistics "$samples"
done
for samples in 10000 100000 1000000; do
    "$task_shape" filtered "$samples"
done
for samples in 100000 500000; do
    for phenotypes in 1 10 100 1000; do
        "$task_shape" regression "$samples" "$phenotypes"
    done
done
