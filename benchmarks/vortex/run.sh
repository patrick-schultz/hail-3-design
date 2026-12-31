#!/bin/sh
# Compare Vortex files with the Parquet that the prototype has. See README.md.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/vortex-benchmark
mkdir -p "$data"
CARGO_TARGET_DIR=$root/target/vortex cargo build --release --manifest-path "$here/Cargo.toml"
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example placement
vortex=$root/target/vortex/release/vortex-benchmark
placement=$root/target/release/examples/placement

# Samples, and files of 4,096 rows.
[ -d "$data/dense" ] || "$vortex" dense "$data/dense" 4000 4
# As in benchmarks/placement.
vds() {
    [ -d "$data/$1" ] && return
    "$placement" generate "$data/$1" "$2" "$3" "$4" "$5"
    "$vortex" convert "$data/$1"
}
vds long 10000 4 50 0.02
vds short 10000 2 5 0.02
vds thin 20000 4 200 0.005

"$vortex" send "$data/dense"
"$vortex" order "$data/dense"
# One at a time, so that none slows another.
for threads in 1 4; do
    echo "dense, $threads threads"
    "$vortex" scan "$data/dense" "$threads"
    echo "dense, $threads threads, one piece read ahead"
    AHEAD=1 "$vortex" scan "$data/dense" "$threads" "GQ whole"
    for form in long short thin; do
        echo "$form, $threads threads"
        "$vortex" sparse "$data/$form" "$threads"
    done
done
