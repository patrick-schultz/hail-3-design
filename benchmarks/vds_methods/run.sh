#!/bin/sh
# Compare two methods on a VDS, and dense calls, with Hail 2. See README.md.
set -e
: "${JAVA_HOME:?must be a JDK that Hail 2 runs on}"
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/vds-methods-benchmark
export JAVA_HOME
mkdir -p "$data"

cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example vds_methods
run="$root/target/release/examples/vds_methods"
hail2() { (cd /tmp && uv run --no-project --python 3.11 --with hail==0.2.139 --with setuptools python "$@"); }
cd "$root/python"
CARGO_TARGET_DIR=$root/target/maturin uv run maturin develop --uv --release
python() { uv run --no-sync --with numpy python "$@"; }

prepare() {
    [ -d "$data/$1/vds" ] || python "$here/generate.py" "$data/$1" "$2" "$3"
    [ -d "$data/$1/exons.ht" ] || hail2 "$here/convert.py" "$data/$1" "$2"
}
prepare 1000 1000 1
prepare 4000 4000 1
prepare 16000 16000 1
# The calls and blocks of 1,000 samples, spread over more.
prepare sparse-4000 4000 4
prepare sparse-16000 16000 16

# One at a time, so that none slows another.
compare() {
    "$run" sample_qc loop "$2" "$data/$1"
    "$run" sample_qc plan "$2" "$data/$1"
    "$run" interval_coverage plan "$2" "$data/$1"
    python "$here/../dense_calls/bench.py" "$data/$1/vds" "$2" "$data/$1/plan-dense_calls.parquet"
    hail2 "$here/hail2.py" "$2" "$data/$1"
}
compare 4000 1
for dataset in 1000 4000 16000 sparse-4000 sparse-16000; do
    echo "$dataset samples"
    compare "$dataset" 8
    python "$here/compare.py" "$data/$dataset"
done
