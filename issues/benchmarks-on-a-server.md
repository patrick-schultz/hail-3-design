# Run the benchmarks on a server

Decides: `docs/modules/tiles.html#product-library`

## The problem

Every number we have is from one Apple laptop.

- Hail 2 ran there without Hadoop's native library, and on Java 21 although it is built for Java 11 (`docs/modules/engine.html#against-hail-2`).
- Our loops were measured on ARM only (`docs/modules/aggregators.html#risks`), and production runs on x86.
- Nothing in the build turns on newer instructions. For x86 Rust then compiles for the oldest 64-bit processors, with vectors of two doubles where an N4 has eight.
  `faer` chooses its instructions when it runs, but the loops of the aggregators and of DataFusion do not.
- The laptop has a matrix unit that decides which library multiplies fastest, and servers may not.
  With it, Hail 2 was as fast as the prototype at relatedness on one thread (`docs/modules/engine.html#relatedness-against-hail-2`).

## Steps

Use an N4 VM on Google Compute Engine, as a baseline for production.
Its vCPUs are half a core each, so give the number of cores with every result.

1. Write one script that sets up a new VM and runs the comparisons, and try it on a small VM first.
2. Choose the processor that x86 builds are compiled for, and set it in `.cargo/config.toml`.
   Time the aggregators' loops and the dense pipelines with Rust's default, `x86-64-v3` (AVX2), `x86-64-v4` (AVX-512) and `native`.
   Check with `rustc --print cfg` that the features are on, and that the scripts and `maturin` use the setting.
   A build for a newer processor does not start on an older one, so say which machines the choice leaves out.
3. Run every comparison with Hail 2, on Java 11, with that build.
   For relatedness, say which BLAS library Hail 2 loaded.
4. Look for a loop of the aggregators that is much slower than on ARM.
5. Run `benchmarks/loop_order` and `benchmarks/task_shape`, for `issues/full-width-or-blocked.md`, and also `benchmarks/vortex` and `benchmarks/random_numbers`.
6. Time the libraries of the open decision, with one product on every core.
7. Delete the VM.

Only generated data goes on it.

## Done when

- `docs/modules/engine.html` has the comparison with Hail 2 on x86, with the type of the machine and the features it was compiled for.
- The build turns on the features we chose, and `docs/modules/aggregators.html` says which and why.
- The decision is closed.
