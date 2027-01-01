#!/bin/sh
# Compare the prototype with Hail 2 and a plain loop. See README.md.
set -e
: "${JAVA_HOME:?must be a JDK that Hail 2 runs on}"
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data=$root/target/hail2-benchmark
threads=$(getconf _NPROCESSORS_ONLN)
export JAVA_HOME
mkdir -p "$data/lib" "$data/classes"

# The prototype, built for speed, beside the package that `maturin develop` installs.
cd "$root/python"
uv sync --quiet --inexact
cd "$root"
PYO3_PYTHON=$root/python/.venv/bin/python cargo build --release -p hail-py -p hail-exec --features vortex --lib --example plain_loop
rm -rf "$data/lib/hail"
cp -R "$root/python/hail" "$data/lib/hail"
rm -f "$data"/lib/hail/_bridge*.so
for library in "$root"/target/release/libbridge.dylib "$root"/target/release/libbridge.so; do
    if [ -f "$library" ]; then cp "$library" "$data/lib/hail/_bridge.abi3.so"; fi
done

hail2() { uv run --no-project --python 3.11 --with hail==0.2.139 --with setuptools python "$@"; }
hail3() { PYTHONPATH=$data/lib uv run --no-project --python 3.11 --with numpy --with pyarrow python "$@"; }

[ -d "$data/vortex.mt" ] || hail3 "$here/generate.py" "$data"
[ -f "$data/hail2.mt/_SUCCESS" ] || hail2 "$here/convert.py" "$data/parquet.mt" "$data/hail2.mt"

jars=$(hail2 -c 'import os, pyspark; print(os.path.dirname(pyspark.__file__) + "/jars/*")')
"$JAVA_HOME/bin/javac" -cp "$jars" -d "$data/classes" "$here/NoForkLocal.java"
export SPARK_DIST_CLASSPATH="$data/classes"

# One system at a time, so that none slows another.
rm -f "$data/results.txt"
for n in 1 "$threads"; do
    "$root/target/release/examples/plain_loop" "$data/parquet.mt" "$n" >> "$data/results.txt"
    hail3 "$here/bench.py" parquet "$n" "$data"
    hail3 "$here/bench.py" vortex "$n" "$data"
    hail2 "$here/bench.py" hail2 "$n" "$data"
done
echo
cat "$data/results.txt"
hail3 "$here/compare.py" "$data"
