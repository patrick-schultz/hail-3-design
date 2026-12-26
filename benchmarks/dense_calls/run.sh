#!/bin/sh
# Compare the plan for dense calls with a hand-written sweep. See README.md.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/dense-calls-benchmark
mkdir -p "$data"
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example sweep
cd "$root/python"
CARGO_TARGET_DIR=$root/target/maturin uv run maturin develop --uv --release
python() { uv run --no-sync --with numpy python "$@"; }

[ -d "$data/long.vds" ] || python "$here/generate.py" "$data/long.vds" 10000 8 50
[ -d "$data/short.vds" ] || python "$here/generate.py" "$data/short.vds" 10000 4 5
[ -d "$data/wide.vds" ] || python "$here/generate.py" "$data/wide.vds" 100000 2 50

# One at a time, so that none slows another.
for vds in long short wide; do
    echo "$vds"
    for threads in 1 8; do
        if [ "$vds" != wide ] || [ "$threads" = 1 ]; then
            "$root/target/release/examples/sweep" "$data/$vds.vds" "$threads"
            python "$here/bench.py" "$data/$vds.vds" "$threads"
        fi
    done
    echo "memory, with freed pages given back"
    MallocLargeCache=0 python "$here/bench.py" "$data/$vds.vds" 1
done
