#!/bin/sh
# Compare two methods on a VDS with Hail 2 and a loop. See README.md.
set -e
: "${JAVA_HOME:?must be a JDK that Hail 2 runs on}"
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/vds-methods-benchmark
export JAVA_HOME

cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example vds_methods
run="$root/target/release/examples/vds_methods"
hail2() { (cd /tmp && uv run --no-project --python 3.11 --with hail==0.2.139 --with setuptools python "$@"); }
cd "$root/python"
python() { uv run --no-sync --with numpy python "$@"; }

if [ ! -d "$data/vds" ]; then
    CARGO_TARGET_DIR=$root/target/maturin uv run maturin develop --uv --release
    mkdir -p "$data"
    python "$here/generate.py" "$data"
fi
[ -d "$data/exons.ht" ] || hail2 "$here/convert.py" "$data"

# One at a time, so that none slows another.
for threads in 1 8; do
    "$run" sample_qc loop "$threads" "$data"
    "$run" sample_qc plan "$threads" "$data"
    "$run" interval_coverage plan "$threads" "$data"
    hail2 "$here/hail2.py" "$threads" "$data"
done
python "$here/compare.py" "$data"
