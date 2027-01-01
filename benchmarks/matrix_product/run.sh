#!/bin/sh
# Compare the plan for a matrix product with a loop and with Hail 2. See README.md.
set -e
: "${JAVA_HOME:?must be a JDK that Hail 2 runs on}"
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/matrix-product-benchmark
export JAVA_HOME
mkdir -p "$data/classes"
cargo build --release --manifest-path "$root/Cargo.toml" -p hail-exec --example product
cd "$root/python"
CARGO_TARGET_DIR=$root/target/maturin uv run maturin develop --uv --release
python() { uv run --no-sync python "$@"; }
hail2() { (cd /tmp && uv run --no-project --python 3.11 --with hail==0.2.139 --with setuptools python "$@"); }

site=$(hail2 -c 'import pyspark; print(pyspark.__path__[0] + "/..")')
"$JAVA_HOME/bin/javac" -cp "$site/pyspark/jars/*:$site/hail/backend/hail-all-spark.jar" \
    -d "$data/classes" "$here/../hail2/NoForkLocal.java" "$here/AccelerateBlas.java"
export SPARK_DIST_CLASSPATH="$data/classes"

for samples in 2000 4000 8000; do
    [ -d "$data/$samples.mt" ] || python "$here/generate.py" "$data/$samples.mt" "$samples" 36
    [ -f "$data/$samples.hail2.mt/_SUCCESS" ] || hail2 "$here/convert.py" "$data/$samples.mt" "$data/$samples.hail2.mt"
done

# One at a time, so that none slows another.
for samples in 2000 4000 8000; do
    echo "$samples samples"
    for threads in 1 6 18; do
        if [ "$samples" = 4000 ] || [ "$threads" = 18 ]; then
            RAYON_NUM_THREADS=$threads "$root/target/release/examples/product" "$data/$samples.mt" "$threads"
            python "$here/bench.py" "$data/$samples.mt" "$threads"
            VECLIB_MAXIMUM_THREADS=$threads hail2 "$here/hail2.py" "$data/$samples.hail2.mt" "$threads" accelerate
        fi
    done
    hail2 "$here/hail2.py" "$data/$samples.hail2.mt" 18 java
    echo "memory, with freed pages given back"
    MallocLargeCache=0 python "$here/bench.py" "$data/$samples.mt" 18
    MallocLargeCache=0 python "$here/bench.py" "$data/$samples.mt" 18 blocks
done
