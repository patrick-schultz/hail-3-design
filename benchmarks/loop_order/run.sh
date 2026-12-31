#!/bin/sh
# Compare rows of all samples with rows of a block of samples. See README.md.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example loop_order
loop_order=$root/target/release/examples/loop_order

# One at a time, so that none slows another.
for samples in 10000 100000 1000000; do
    for threads in 1 "$(getconf _NPROCESSORS_ONLN)"; do
        "$loop_order" orders "$samples" "$threads"
    done
done
"$loop_order" boxes 100000
"$loop_order" decode 1000000
