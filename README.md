# Hail 3 design

The design of Hail 3: Hail Query rebuilt on DataFusion.

The design has two halves that are worked out together:

- **the dataset format**: what is on disk, and why;
- **the compute modules**: the code that plans and runs queries over it.

It also holds a prototype, which is expected to move to the main Hail repo.

## Reading

The docs are online at https://patrick-schultz.github.io/hail-3-design/.
To read them in a clone, open `docs/index.html` in a browser.

| Path | What it is |
| --- | --- |
| `docs/index.html` | The overview: what the design can do that Hail 2 cannot, the core idea, how a query runs, what runs today, and where to read next. |
| `docs/modules/` | One page per module: what it holds, its interface, contract and suite, the design detail, risks and decisions. |
| `docs/topics/` | Content that spans modules: the code structure, continuous dimensions, what we leave to DataFusion, walkthroughs, physical planning, optimizations, risks. |
| `docs/glossary.html` | The design's terms, starting from Hail 2's words, and those of DataFusion. |
| `docs/background/` | The storage design and the requirements the design is checked against. |

## Status

The design is being tried out in a prototype, one thin pipeline through every module.
Built so far, for dense data, dense calls from a VDS, and relatedness matrices, all from Python, and for two more methods on a VDS, written by hand as frames:

- `crates/core`: types, scalar functions, expressions, aggregators, layouts, the frame IR, the model that defines what a frame means, and the passes from Hail 2 methods to scheduled frames;
- `crates/exec`: stored datasets, scheduled frames as DataFusion plans, and running them, in one process or on workers.
- `crates/py` and `python/hail`: the bridge, and the Python package over it.
- `benchmarks/hail2`: a comparison with Hail 2 and a hand-written loop.
- `benchmarks/dense_calls`: dense calls from a VDS, against a hand-written sweep.
- `benchmarks/coverage`: what the reference data adds up to in each exon, against a hand-written loop.
- `benchmarks/vds_methods`: `sample_qc` and `interval_coverage` on a VDS, against Hail 2.
- `benchmarks/loop_order`: whole rows of dense entries against blocks of samples.
- `benchmarks/task_shape`: tasks that take some rows against tasks that take a block of samples.
- `benchmarks/vortex`: Vortex files next to the prototype's Parquet.
- `benchmarks/error_values`: failures as columns, and what it costs to look for them.
- `benchmarks/random_numbers`: our random function and Hail 2's, and what each costs.
- `benchmarks/matrix_product`: a relatedness matrix, against a loop that calls the same library.

To try it, with [uv](https://docs.astral.sh/uv/):

```sh
cd python
uv sync
uv run maturin develop --uv
uv run pytest
```

Datasets are Parquet files unless `format="vortex"` is given, which needs `uv run maturin develop --uv --features vortex`.
`cargo test -p hail-exec --features vortex` runs the suites on Vortex files.

`python/tests/test_pipeline.py` writes a small generated dataset and runs a pipeline over it.

The IR is the frame IR: dimensions, fields, frames and one index statement (`docs/modules/frames.html`).
The design it replaced, about twenty whole-dataset nodes with a demand side table, is kept at the git tag `whole-dataset-nodes` as the fallback.

## Finding work

`issues/epic-core-design.md` is the top-level plan: what comes next, and why.

`python3 tools/check.py --work docs` lists everything there is to pick from:

- the open decisions, each a block on the page it concerns;
- the issues, markdown files under `issues/`. One of them lists the pages not yet revised for the frame IR.

`AGENTS.md` has the conventions the pages follow.

## Relation to datafusion-sandbox

`hail-is/datafusion-sandbox` was the place to experiment and learn.
This design starts fresh from what was learned there. Where the two disagree, this repo is the design.
