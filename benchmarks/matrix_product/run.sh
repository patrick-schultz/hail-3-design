#!/bin/sh
# Compare the plan for a matrix product with a loop. See README.md.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/matrix-product-benchmark
mkdir -p "$data"
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example product
cd "$root/python"
CARGO_TARGET_DIR=$root/target/maturin uv run maturin develop --uv --release
python() { uv run --no-sync python "$@"; }

for samples in 2000 4000 8000; do
    [ -d "$data/$samples.mt" ] || python "$here/generate.py" "$data/$samples.mt" "$samples" 36
done

# One at a time, so that none slows another.
for samples in 2000 4000 8000; do
    echo "$samples samples"
    for threads in 1 6 18; do
        if [ "$samples" = 4000 ] || [ "$threads" = 18 ]; then
            RAYON_NUM_THREADS=$threads "$root/target/release/examples/product" "$data/$samples.mt" "$threads"
            python "$here/bench.py" "$data/$samples.mt" "$threads"
        fi
    done
    echo "memory, with freed pages given back"
    MallocLargeCache=0 python "$here/bench.py" "$data/$samples.mt" 18
    MallocLargeCache=0 python "$here/bench.py" "$data/$samples.mt" 18 blocks
done
