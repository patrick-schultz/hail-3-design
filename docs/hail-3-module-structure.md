# Hail 3 module structure

**Status:** proposal for discussion (2026-12-19). Nothing here is built.

This doc proposes how the Hail 3 code is divided into modules: what each module holds, what it
depends on, the contract of its interface, and how its suite tests that contract through the
interface alone. It is the seed for a set of per-module design docs. The design itself is in
[hail-3-ir-datafusion-proposal.html](hail-3-ir-datafusion-proposal.html) ("the design doc" below);
each module here names the sections that will move into its own doc.

The types and signatures are sketches. They are there to make each interface concrete enough to
argue about, not to fix names.

## Terms

The terms are the ones `datafusion-sandbox/docs/modules-and-tests.md` defines:

- **Module**: anything with an interface and an implementation.
- **Interface**: everything a caller must know to use the module, including invariants and error
  modes, not only signatures.
- **Contract**: the logical properties callers rely on beyond what the compiler checks.
- **Suite**: the tests of one module. Each test makes a claim about that module's contract and
  reaches the module only through its interface.
- **Seam**: a dependency chosen outside the module. **Adapter**: a concrete thing that fills a seam.

## Goals

1. **Push behaviour toward leaves.** A leaf depends on nothing of ours, so its suite needs no
   setup and runs fast.
2. **Keep each contract short.** Where possible a contract is an algebraic law or "agrees with a
   naive reference", so one property test covers it.
3. **Keep plans and execution out of anything that decides.** Type checking, the presence rule, and
   demand are pure functions. Modules that build DataFusion plans only assemble what those
   functions decided.
4. **Do not reimplement DataFusion.** Where a Hail function is a DataFusion function, DataFusion
   defines and evaluates it. Tiers 0 and 1 therefore use DataFusion's expression crates, but never
   its plans, execution, or IO.

## Three ideas that shape the structure

**One executable specification.** The `model` module evaluates every dataset node by definition on
a naive in-memory dataset. `fibers::denote` maps any stored layout to the dense form the model
uses. The contract of every planning module is then the same sentence: *it commutes with the
model*. For lowering:

```
denote(execute(lower(plan))) == model::eval(plan)        for every plan and every input layout
```

**Registries with law suites.** Scalar functions, aggregators, and layout primitives are each
registered once, with their declared properties. One generic suite runs over the whole registry.
A new entry is tested without new test code, and a wrong declaration (strictness, scalars,
annihilator) fails there, before it can silently drop entries in a plan.

**Decisions separated from plan building.** The logic most likely to be subtly wrong is small and
pure: `combine` decides inner join versus outer join, `demand` decides what to read, `ir` decides
what type-checks. Each returns a small value that a test can inspect or act out on the model.

## Dependencies

An arrow means "depends on". A module may depend on anything in a lower tier, but only on what is
listed.

```
Tier 0   leaves: no plans, no execution
  types
  layout          -> types
  functions       -> types               (and DataFusion's expression crates)
  aggregators     -> types
  fibers          -> types, layout
  tiles           -> types
  interval_merge

Tier 1   pure planning: no plans, no execution
  expr            -> types, functions
  ir              -> expr, layout
  combine         -> expr, layout
  demand          -> ir
  model           -> ir, expr, aggregators, fibers

Tier 2   plan building
  df_kit          -> functions, aggregators, fibers, tiles, interval_merge
  storage         -> layout, types
  primitives      -> layout, combine, df_kit, expr
  lower           -> ir, demand, combine, primitives

Tier 3   execution and bridge
  distributed     (DataFusion physical plans only; nothing Hail-specific)
  engine          -> lower, storage, distributed, model
  bridge          -> engine
  hail (Python)   -> bridge

Test support
  testing         -> model, fibers, layout, expr, ir
```

We lean toward making every module its own crate, so that "no plans, no execution" in tiers 0 and
1 is checked by the compiler: those crates would depend on DataFusion's expression crates and not
on the `datafusion` facade. That is not decided, and the compile time those crates add to each
suite is not measured.

---

## Tier 0: leaves

### `types`

*Design doc: §4.1.*

**Holds.** Hail's types, the Arrow type each is stored as, and the encoding of values (call, locus,
interval). Reference genomes. An owned scalar `Value`, used by `expr::eval` and the model.

```rust
pub enum HailType {
    Bool, Int32, Int64, Float32, Float64, Str, Call,
    Locus(ReferenceGenome), Interval(Box<HailType>),
    Array(Box<HailType>), Set(Box<HailType>), Dict(Box<HailType>, Box<HailType>),
    Struct(Vec<(Name, HailType)>), Tuple(Vec<HailType>), NdArray(Box<HailType>, usize),
}
impl HailType {
    pub fn arrow(&self) -> arrow::datatypes::DataType;
}

pub enum Value { NA, Bool(bool), Int32(i32), /* … */ Struct(Vec<Value>), Array(Vec<Value>) }

pub fn to_arrow(ty: &HailType, values: &[Value]) -> ArrayRef;
pub fn from_arrow(ty: &HailType, array: &dyn Array) -> Vec<Value>;
```

**Contract.** `from_arrow(ty, to_arrow(ty, vs)) == vs`. The Arrow type alone does not determine the
Hail type (a call and an `int32` are both Arrow `Int32`), so every caller carries the Hail type.
Nothing relies on Arrow extension metadata surviving a plan.

**Suite.** The round trip over generated types and values.

### `layout`

*Design doc: §2.1, §2.2, §2.5.*

**Holds.** The vocabulary every other module shares for "what is stored where": the layout
descriptor, dataset types, and the schema conventions that turn a field group with a layout into an
Arrow schema.

```rust
pub struct Layout {
    pub order:  Vec<Axis>,           // outer to inner
    pub levels: Vec<Level>,          // one per axis, in that order
    pub tile:   TileGrid,
    pub fill:   Option<Vec<Value>>,  // None: unstored means not in the group. Some: the group is total
}
pub struct Level { pub format: Format, pub place: Place, pub coord: Coord }
pub enum Format { Dense, Bitmap, Sparse, Run }
pub enum Place  { TopLevel, Nested }
pub enum Coord  { Position, Key }

pub struct GroupType  { pub name: Name, pub fields: Vec<(Name, HailType)>, pub layout: Layout }
pub struct MatrixType { pub globals: HailType, pub row_key: Vec<Name>, pub row: HailType,
                        pub col_key: Vec<Name>, pub col: HailType, pub groups: Vec<GroupType>,
                        pub presence_group: Option<Name> }
pub struct TableType  { pub globals: HailType, pub key: Vec<Name>, pub row: HailType }
pub enum DatasetType  { Table(TableType), Matrix(MatrixType) }

pub enum AxisRestriction { Intervals(Vec<(Value, Value)>), Kept(Vec<u32>) }
pub enum ScanShape { ColBlock, RowRangeBlocked, RowRangeFullWidth }

pub fn validate(layout: &Layout) -> Result<(), LayoutError>;
pub fn group_schema(group: &GroupType) -> arrow::datatypes::Schema;   // the group's relation
pub fn bundle_schemas(ty: &DatasetType) -> BTreeMap<RelationName, Schema>;  // G, R, C, and one per group
```

**Contract.** `validate` accepts exactly the layouts the design allows (block levels are top-level
and sparse; nested levels are bounded by the tile grid; a run group's coordinate is a leading part
of the row key). `group_schema` is deterministic, and two different valid layouts of the same
fields give different schemas.

**Suite.** Accepted and rejected layouts; schema cases for each layout in the design doc's table.

### `functions`

*Design doc: §2.3 (declarations), §4.2, genomics functions from §13.1.*

**Holds.** Every scalar function, defined once, as the DataFusion expression it becomes. There are
two kinds:

- **Wrapped.** Most functions are a DataFusion function or a short composition of them. Hail's
  floored `//` is a division, a floor, and a cast. Nothing is reimplemented.
- **Our own.** Functions DataFusion does not have (locus and call operations, `local_to_global`)
  are Arrow kernels in this module, exposed as scalar UDFs. So are the higher-order functions:
  `zip_map`, `fold`, `let`, `iterate`.

```rust
use datafusion_expr::Expr as DfExpr;

pub struct ScalarFunction {
    pub name: &'static str,
    pub signature: Signature,                    // Hail argument and return types
    pub pure: bool,
    pub strict: &'static [bool],                 // per argument: an NA there makes the result NA
    pub annihilators: &'static [Annihilator],    // (argument, constant, result): 0.0 in either argument of * gives 0.0
    pub build: fn(Vec<DfExpr>) -> DfExpr,        // the DataFusion form, given translated arguments
}

pub fn registry() -> &'static [ScalarFunction];
pub fn resolve(name: &str, args: &[HailType]) -> Option<(&'static ScalarFunction, HailType)>;
pub fn udfs() -> Vec<ScalarUDF>;                 // our own functions, for registration with a session

/// Evaluate a DataFusion expression on one batch, with no plan and no session.
pub fn evaluate(expr: &DfExpr, batch: &RecordBatch) -> Result<ArrayRef>;
```

**Contract.** For every entry, `build` has Hail's semantics for that function, and each declaration
is true of it. A missing declaration is always safe; a false one is a bug this module owns.
DataFusion 55.2 declares volatility and short-circuiting for its functions but not per-argument
strictness, so `strict` and `annihilators` are ours for wrapped functions too.

**Suite.** Two generic suites over `registry()`, both through `evaluate`:

- *Declarations.* `NA` in each argument declared strict, each annihilator against generated other
  arguments, repeated calls for purity.
- *Semantics.* Each function against a checked-in fixture of inputs and the outputs Hail 2
  computed for them. A function with no fixture fails the suite unless it is listed as new in
  Hail 3, in which case it needs hand-written cases.

A hand-vectorized kernel of our own is also checked against its row-at-a-time form.

**Risk.** Hail 2 is the only check on scalar semantics. `model` evaluates expressions through the
same `build`, so a wrapped function that differs from Hail (integer `/` returning a float, floored
`//`, the sign of `%`) is caught by a fixture or not at all. The fixtures have to cover edge
values, and generating them needs a Hail 2 environment. The list of functions where Hail and
DataFusion differ has not been compiled.

### `aggregators`

*Design doc: §5, §5.1; the companion note on nested aggregator fast paths.*

**Holds.** The ~30 leaf aggregators, their declared properties, scaling with the doubling default,
and the four combinators. The interface mirrors DataFusion's `GroupsAccumulator` so that the
adapter in `df_kit` is thin, with one addition: a weight.

```rust
pub trait Aggregator: Send + Sync {
    fn signature(&self) -> AggSignature;             // argument types, state types, result type
    fn properties(&self) -> AggProperties;
    fn state(&self) -> Box<dyn GroupedState>;
}
pub struct AggProperties { pub commutative: bool, pub scalars: Scalars }
pub struct Scalars { pub natural_o1: bool, pub boolean: bool, pub integer: bool, pub real: bool }
impl Scalars { pub fn accepts(&self, weight: WeightType) -> bool; }
pub enum WeightType { Bool, Natural, Integer, Real }

pub trait GroupedState {
    /// Row i updates group `groups[i]` with row i of `args`, scaled by `weights[i]` (1 if None).
    fn update(&mut self, args: &[ArrayRef], groups: &[usize],
              weights: Option<&dyn Array>, num_groups: usize) -> Result<()>;
    fn merge(&mut self, states: &[ArrayRef], groups: &[usize], num_groups: usize) -> Result<()>;
    fn partial(&mut self) -> Result<Vec<ArrayRef>>;  // one row of state per group
    fn finish(&mut self) -> Result<ArrayRef>;        // one result per group
}

pub fn registry() -> &'static [(&'static str, fn(&[HailType]) -> Option<Arc<dyn Aggregator>>)];
pub fn over(inner: Arc<dyn Aggregator>) -> Arc<dyn Aggregator>;                 // along a list argument
pub fn each(inner: Arc<dyn Aggregator>) -> Arc<dyn Aggregator>;                 // one result per list position
pub fn by(inner: Arc<dyn Aggregator>, key: HailType) -> Arc<dyn Aggregator>;    // one result per key
pub fn runs(inner: Arc<dyn Aggregator>) -> Result<Arc<dyn Aggregator>, AggError>; // error unless integer scalars
```

**Contract.**

- *Monoid laws.* `merge` is associative with the empty state as identity, exactly or within the
  aggregator's stated error bound. Feeding rows one at a time, in batches, or as merged partial
  states gives the same result. If `commutative` is declared, input order does not matter.
- *Scaling laws,* for each weight type `scalars` accepts: weight `n` equals `n` unweighted
  updates; `(a + b)·m = a·m ⊕ b·m`; `(a × b)·m = a·(b·m)`; weight 0 is no update.
- *Combinators.* Each equals the inner aggregator applied to the expanded input: `over(A)` on a
  list equals `A` on its elements, `each(A)` equals one `A` per position, `runs(A)` equals `A` at
  every position each run covers.

**Suite.** One generic law suite over the registry and one over the combinators applied to every
registered aggregator. Per aggregator, one check of `finish` against a direct formula.

**Risk.** The scalars classification in the design doc is unchecked. This suite is where it gets
checked.

### `fibers`

*Design doc: §2.1 (formats), §2.3 (alignment), §2.4 (conversions), §6.1 (`searchsorted`).*

**Holds.** The fiber formats, their meaning, and every kernel that moves data between them. Shown
for one fiber; the real kernels take list arrays, one fiber per row.

```rust
pub enum Fiber {
    Dense  { values: Vec<ArrayRef> },
    Bitmap { values: Vec<ArrayRef>, present: BooleanArray },
    Sparse { extent: usize, idx: UInt32Array, values: Vec<ArrayRef> },
    Run    { extent: usize, lo: UInt32Array, hi: UInt32Array, values: Vec<ArrayRef> },
}
pub enum Cell { NoEntry, Stored(Vec<Value>) }        // one Value per field; a field may be NA

/// The meaning of a fiber: one cell per position. `fill` is the group's fill, if it is total.
pub fn denote(fiber: &Fiber, fill: Option<&[Value]>) -> Vec<Cell>;

pub fn convert(fiber: &Fiber, to: Format, fill: Option<&[Value]>) -> Fiber;
pub fn searchsorted(sorted: &dyn Array, probes: &dyn Array, side: Side) -> UInt32Array;
pub fn intersect(a: &Fiber, b: &Fiber) -> (UInt32Array, UInt32Array);  // matching stored positions in a and in b
pub fn restrict(fiber: &Fiber, keep: &UInt32Array) -> Fiber;           // keep[i] = old position of new position i
pub fn transpose(fibers: &[Fiber]) -> Vec<Fiber>;                      // row-major to column-major within a tile
```

**Contract.** Every kernel is specified through `denote`:

- `denote(convert(f, to)) == denote(f)`.
- `intersect` returns exactly the positions where both cells are stored.
- `denote(restrict(f, keep))[i] == denote(f)[keep[i]]`.
- `denote(transpose(fs))[j][i] == denote(fs)[i][j]`.

**Suite.** Those properties over generated fibers in every format, including empty fibers and
fibers that are entirely stored.

### `tiles`

*Design doc: §7.*

**Holds.** The tile value, the `nd_*` kernels over BLAS and LAPACK, tile references, and the tile
cache.

```rust
pub struct Tile { pub rows: usize, pub cols: usize, pub data: Buffer }   // row-major f64
pub enum TileRef { Loaded(Arc<Tile>), Stored { path: Path, range: Range<u64> } }

pub fn matmul(a: &Tile, b: &Tile) -> Tile;
pub fn gram(a: &Tile, b: &Tile) -> Tile;             // aᵀ b
pub fn add(a: &Tile, b: &Tile) -> Tile;              // and the other element-wise operators

pub struct TileCache { /* … */ }
impl TileCache {
    pub fn new(store: Arc<dyn ObjectStore>, capacity_bytes: usize) -> Self;
    pub async fn load(&self, tile: &TileRef) -> Result<Arc<Tile>>;
}
```

**Seam.** The object store. Suites use the in-memory adapter.

**Contract.** Each kernel agrees with a naive loop within a stated tolerance. `load` returns the
bytes that were written and never holds more than `capacity_bytes`.

**Suite.** Kernels against naive loops on generated tiles, including shapes that are not multiples
of the BLAS panel size. The cache against the in-memory store, with a capacity smaller than the
data.

### `interval_merge`

*Design doc: §10.3 (the join), §6 (clip mode), §8.2 (band mode).*

**Holds.** The ordered interval join as a streaming algorithm over sorted batches. The physical
operator that drives it lives in `df_kit`.

```rust
pub enum Mode { Clip, FirstMatch, Band { width: i64 } }
pub struct IntervalJoinSpec { pub mode: Mode, pub left: IntervalColumns, pub right: IntervalColumns }

pub struct IntervalMerge { /* … */ }
impl IntervalMerge {
    pub fn new(spec: IntervalJoinSpec) -> Self;
    /// Feed the next sorted batch of one side; returns the output that is now final.
    pub fn push(&mut self, side: Side, batch: RecordBatch) -> Result<Vec<RecordBatch>>;
    pub fn finish(&mut self, side: Side) -> Result<Vec<RecordBatch>>;
}
```

**Contract.** The concatenated output equals a nested-loop overlap join of the concatenated
inputs, in the left side's order. In clip mode `lo` and `hi` are clipped to the overlap. Buffered
rows are bounded by the number of intervals that overlap the current position. A splitting mode,
for combining two run groups, is not built.

**Suite.** Against the nested loop on generated sorted inputs, with batch boundaries placed at
random, including inside an overlap.

---

## Tier 1: pure planning

### `expr`

*Design doc: §3.1 (Rust type-checks expressions, scope-aware translation), §2.3 (plan-time
evaluation), §4.2.*

**Holds.** Our own expression tree, the type checker, the analyses, and the translation to a
DataFusion expression. The tree is about a dozen node kinds and holds what has no DataFusion
meaning until lowering: Hail types, field references by axis, and aggregation scopes. Function
bodies are not here; an `Apply` node names an entry of `functions`.

```rust
pub enum Expr { /* literals, references, Apply, If, Let, lambdas, struct and array forms, aggregations */ }

pub struct Env { /* each bound name: its type, and the axes it varies along */ }
pub struct TypedExpr { /* opaque: an Expr with a type and axes on every node */ }

pub fn check(expr: &Expr, env: &Env) -> Result<TypedExpr, TypeError>;

impl TypedExpr {
    pub fn ty(&self) -> &HailType;
    pub fn axes(&self) -> &BTreeSet<Axis>;           // which of row, column, … the value varies along
    pub fn fields_read(&self) -> FieldSet;           // per group, row, column, globals
    pub fn strict_in(&self, name: &Name) -> bool;    // from the functions' declarations
}

/// How each bound name is available: a column, a list column to zip, or a lambda variable.
pub struct Scope { /* … */ }
pub fn translate(expr: &TypedExpr, scope: &Scope) -> Result<datafusion_expr::Expr>;

/// Translate in the scalar scope (every name a column) and evaluate on one row.
pub fn eval(expr: &TypedExpr, bindings: &dyn Fn(&Name) -> Value) -> Result<Value, EvalError>;
```

`eval` is production code: `combine` folds constants with it and `model` evaluates with it. Only a
private child of this module matches on DataFusion's `Expr`, so a change to that enum is contained
here and in `functions`.

**Contract.** `check` implements Hail's typing rules and nothing else can produce a `TypedExpr`.
`eval` is the meaning of an expression. In every other scope, evaluating `translate` on a batch
equals `eval` on each row or element. A fallible subexpression is not evaluated where the original
would not have evaluated it. `strict_in` is sound: if it returns true, binding that name to `NA`
makes `eval` return `NA`.

**Suite.** Accepted and rejected typings. `eval` against hand-computed cases. The nested scopes
(a `zip_map` body over lists, a lambda) against `eval` per element, over generated expressions.
Guard cases: an `or_error` behind a false condition does not fire. Soundness of `strict_in` and
`fields_read` as properties.

**Open.** The alternative to our own tree is a DataFusion `Expr` with placeholder columns plus the
Hail type of its root. It would remove `translate`. We keep the tree for three reasons: the
analyses are total matches over a dozen kinds, not DataFusion's 37; only one module is exposed
to changes in DataFusion's enum; and scope-dependent constructs are nodes the compiler checks, not
marker functions. If the tree ends up mirroring DataFusion's nodes one for one, revisit this.

### `ir`

*Design doc: §3.1 (nodes), §6 (run-group rules), §8 (the list of operations).*

**Holds.** The ~20 dataset nodes as a DAG, and their typing rules. A node can only be built
through a constructor that type-checks it.

```rust
#[derive(Clone)]
pub struct Dataset(Arc<Node>);

impl Dataset {
    pub fn read(source: SourceId, ty: DatasetType) -> Dataset;
    pub fn filter_rows(&self, pred: Expr) -> Result<Dataset, TypeError>;
    pub fn annotate_entries(&self, fields: Vec<(Name, Expr)>) -> Result<Dataset, TypeError>;
    pub fn key_rows_by(&self, key: Vec<Name>) -> Result<Dataset, TypeError>;
    // … one per node
    pub fn ty(&self) -> &DatasetType;
    pub fn node(&self) -> &Node;
}

pub enum Node { Read { /* … */ }, FilterRows { child: Dataset, pred: TypedExpr }, /* … */ }
pub enum Action { Collect(Dataset), Write { dataset: Dataset, target: WriteTarget }, /* … */ }
```

`Node` is public and matchable, because `demand`, `lower`, and `model` each handle every variant.
Adding a node is a compile error in all three until each handles it.

**Contract.** A `Dataset` is well-typed. The typing rules are the ones in the design doc, including
the run-group rules: a run group's coordinate stays a leading part of the row key; a measure
aggregate reads only run-group fields, column fields, and globals; a sampled group accepts no
measure aggregate.

**Suite.** For each rule, one accepted and one rejected construction, with the error naming the
rule.

**Risk.** The run-group rules are not yet written out operation by operation. This module's doc is
where that list has to be completed.

### `combine`

*Design doc: §2.3.*

**Holds.** The presence and fill rule, as one function.

```rust
pub struct Operand {
    pub group: Name,
    pub coords: CoordsId,              // groups that share coordinates have the same id
    pub fill: Option<Vec<Value>>,      // Some: the group is total
}
pub struct Decision {
    pub read: Vec<Name>,               // groups to scan; may add the presence group
    pub join: JoinKind,
    pub result_fill: Option<Vec<Value>>,   // Some: the result is total
    pub convert_to_dense: bool,        // the unstored result is not one constant, or not one the layout can carry
}
pub enum JoinKind { SameCoords, Intersection, Union, UnionWithPresence }

pub fn decide(expr: &TypedExpr, operands: &[Operand],
              needs_presence: bool, presence_group: Option<&Name>) -> Decision;
```

**Contract.** Acting out the decision on the model gives the same entries as evaluating `expr` at
every coordinate with unstored fields read as `NA` or the fill. `read` contains no group whose
omission leaves that true for the given `needs_presence`.

**Suite.** The first property over generated expressions and small generated datasets. Named cases
for the second: `mean(LAD[0] / MIN_DP)` reads `V` and `Ref` with an inner join;
`is_missing(LGT)` reads `V` and `Called`.

### `demand`

*Design doc: §3.1, §3.2.*

**Holds.** The backward pass.

```rust
pub struct Demand {
    pub live_fields: FieldSet,
    pub entry_presence: bool,
    pub restrictions: BTreeMap<Axis, Restriction>,   // a layout::AxisRestriction, or an entry-independent predicate
    pub scan_shape: ScanShape,
}
pub fn node_demand(node: &Node, out: &Demand) -> Vec<Demand>;   // one per input
pub fn plan_demand(action: &Action) -> DemandMap;               // every node, joined over its consumers
```

**Contract.** *Soundness.* For any plan and any demand on its output, evaluating the plan on
inputs cut down to the computed input demands gives the same result as far as the output demand
can observe. Tightness is not part of the contract; it is checked by named cases.

**Suite.** One generic soundness property over generated plans, using `model::eval`. The suite
owns the two helpers that give a demand its meaning on a model dataset: cut a dataset down to a
demand, and project a result onto what a demand observes. Tightness cases from the design doc: a `GT`-only `to_dense_mt` demands no field of
`Ref`; a row filter reaches the scan through `to_dense_mt`.

### `model`

*Design doc: the semantic statements throughout §2, §5, §6. This module's doc becomes the
specification.*

**Holds.** A naive dataset and a naive evaluator for every node. Nothing here is optimized, and it
uses no layout: a group is a map from coordinates to structs, and a run group is a list of
intervals.

```rust
pub struct ModelTable  { pub globals: Value, pub rows: Vec<Value> }
pub struct ModelMatrix { pub globals: Value, pub rows: Vec<Value>, pub cols: Vec<Value>,
                         pub groups: BTreeMap<Name, ModelGroup> }
pub enum ModelGroup {
    AtRows { entries: BTreeMap<(usize, usize), Value>, fill: Option<Value> },
    Runs   { runs: Vec<Run> },                       // (column, lo, hi, value) over the row key's leading part
}
pub enum ModelDataset { Table(ModelTable), Matrix(ModelMatrix) }

pub fn eval(action: &Action, sources: &dyn Fn(SourceId) -> ModelDataset) -> Result<ModelResult, EvalError>;
```

It evaluates expressions with `expr::eval`, one entry at a time, and uses each leaf aggregator
from `aggregators` one row at a time, with none of the combinators or scaling. So it shares
scalar functions and leaf aggregators with production, and nothing else: scopes, layouts, joins,
presence, and combinators are all independent.

**Contract.** `eval` is the meaning of the IR. Equal runs that touch are the same dataset as their
union, so no result depends on where runs are cut.

**Suite.** Hand-written cases for every node. Checked-in fixtures computed by Hail 2 for the
operations Hail 2 has. Cut invariance as a property.

**Risk.** Every other suite trusts this module, and its only independent check is Hail 2. It is
not a check on scalar function semantics at all; that is the fixture suite of `functions`. Where
Hail 3 semantics differ from Hail 2 on purpose (group presence, run groups), the hand-written
cases are the whole check and need review as specification.

---

## Tier 2: plan building

### `df_kit`

*Design doc: §5 (three entry points), §10.3 (physical pieces).*

**Holds.** Everything that presents a tier 0 module to a DataFusion session, and the few custom
plan nodes.

```rust
pub fn register(ctx: &SessionContext);               // functions::udfs(), and every aggregator
pub fn aggregate_udf(agg: Arc<dyn Aggregator>) -> AggregateUDF;   // also the window and list-scalar forms
pub struct OrderedIntervalJoin { /* logical node, with its operator driving interval_merge */ }
pub struct AssertOrdered { /* logical node and operator */ }
```

**Contract.** Each registered item, run through a DataFusion plan, equals its tier 0 definition.
The weight reaches an aggregator as its last argument column. `OrderedIntervalJoin` declares the
output ordering it produces. `AssertOrdered` passes sorted input through and fails on unsorted
input.

**Suite.** One generic suite over the aggregator registry, running each entry through a plan over
an in-memory table in each of its three forms. The declared orderings, checked on output.

### `storage`

*Design doc: §3.2 (`ZippedScan`), §10.2 (task shapes); the companion storage docs.*

**Holds.** The stored format: table providers, zipped scans, pruning, scan shapes, the
`gt_missing_intervals` sidecar, and sinks.

```rust
pub struct StoredDataset { /* … */ }
impl StoredDataset {
    pub async fn open(store: Arc<dyn ObjectStore>, path: &Path) -> Result<StoredDataset>;
    pub fn ty(&self) -> &DatasetType;
    pub fn scan(&self, relation: &RelationName, request: &ScanRequest) -> Result<Arc<dyn TableProvider>>;
}
pub struct ScanRequest {
    pub fields: Vec<Name>,
    pub row: Option<AxisRestriction>,        // an interval set or a kept set
    pub col: Option<AxisRestriction>,
    pub row_filter: Option<datafusion::logical_expr::Expr>,   // on R's columns
    pub shape: ScanShape,
}
pub async fn write(store: Arc<dyn ObjectStore>, path: &Path, ty: &DatasetType,
                   relations: BTreeMap<RelationName, SendableRecordBatchStream>,
                   options: WriteOptions) -> Result<()>;
```

**Seam.** The object store, with the in-memory adapter in every suite.

**Contract.** `scan` after `write` returns what was written. A scan with a request equals the full
scan filtered and projected by that request. The provider's declared ordering and partitioning are
true of what it returns.

**Suite.** Those three properties over generated datasets in each layout.

### `primitives`

*Design doc: §8 (the ten primitives).*

**Holds.** The ten layout primitives, each implemented once per kind of level.

```rust
pub struct Relation { pub plan: LogicalPlan, pub group: GroupType }   // one group, in its layout

pub fn map_within(r: &Relation, fields: &[(Name, TypedExpr)], ctx: &MapContext) -> Result<Relation>;
pub fn map_across(inputs: &[Relation], fields: &[(Name, TypedExpr)], decision: &Decision) -> Result<Relation>;
pub fn reduce_along(r: &Relation, aggs: &[AggCall]) -> Result<LogicalPlan>;    // one row per outer coordinate
pub fn reduce_across(r: &Relation, aggs: &[AggCall]) -> Result<LogicalPlan>;   // one row per inner coordinate
pub fn restrict(r: &Relation, axis: Axis, by: &AxisRestriction) -> Result<Relation>;
pub fn reindex(r: &Relation, axis: Axis, index_map: LogicalPlan) -> Result<Relation>;
pub fn concatenate(rs: &[Relation], axis: Axis) -> Result<Relation>;
pub fn declare_total(r: &Relation, fill: Vec<Value>) -> Result<Relation>;
pub fn convert(r: &Relation, to: &Layout) -> Result<Relation>;
```

Scan and sink, the tenth primitive, are the `Source` seam of `lower` and `storage::write`.

**Contract.** *Layout independence.* Running a primitive on the same data in any supported layout
and denoting the result gives the model's answer for that operation. A layout a primitive does not
support is an error naming the conversion the caller should insert, never a wrong answer.

**Suite.** A table-driven property over primitive and level kind: generate a model dataset,
materialize it in each layout with `testing`, run the primitive, denote, compare.

**Risk.** The set of ten was checked against the lowering table, not against the flagship methods.
If a node needs something outside it, the fix is a new primitive here, not plan-building code in
`lower`.

### `lower`

*Design doc: §2.4 (when conversions are inserted), §3, §8 (lowering table and canaries).*

**Holds.** For each node, a few primitive calls. Conversion insertion. The choice of scan shape.

```rust
pub struct Bundle { pub ty: DatasetType, pub relations: BTreeMap<RelationName, LogicalPlan> }

pub trait Source {
    fn scan(&self, source: SourceId, relation: &RelationName, request: &SourceRequest) -> Result<LogicalPlan>;
}
pub fn lower(action: &Action, demand: &DemandMap, source: &dyn Source) -> Result<LoweredAction>;
```

**Seam.** `Source`, with two adapters: in-memory relations (from `testing`) and stored datasets (the
adapter lives in `engine`, which maps `SourceRequest` onto `storage::ScanRequest`).

**Contract.** Executing the lowered plan and denoting the result equals `model::eval`, for every
layout of the inputs. The plan reads no relation and no field the demand does not name.

**Suite.** The equivalence over generated plans and input layouts. Plan-shape cases from the
design doc: no `Ref` scan for `GT`-only densification; no exchange where the task shape already
splits the right axis.

---

## Tier 3: execution and bridge

### `distributed`

*Design doc: §11.*

**Holds.** Stage cutting, object-store exchanges, and the scheduler. It knows nothing about Hail:
it takes a physical plan.

```rust
#[async_trait]
pub trait Executor { async fn run(&self, task: Task) -> Result<TaskOutput>; }

pub async fn execute(plan: Arc<dyn ExecutionPlan>, store: Arc<dyn ObjectStore>,
                     executor: Arc<dyn Executor>, config: &DistConfig) -> Result<SendableRecordBatchStream>;
```

**Seams.** The object store and the executor. Suites use the in-memory store and an in-process
executor that can be told to fail chosen tasks.

**Contract.** For any physical plan, the result equals running the plan in one process, including
when tasks fail and are retried. No stage reads an exchange file before the stage that writes it
has committed.

**Suite.** Generated plans against single-process execution, with and without injected failures.

### `engine`

*Design doc: §3 (the two passes end to end), §10.*

**Holds.** The session: it takes an action, runs demand, lowering, DataFusion's optimizer and
physical planning, and execution.

```rust
pub trait Backend {
    fn start(&self, action: Action) -> Result<Run>;
}
impl Run {
    pub async fn wait(self) -> Result<Output>;       // a record batch stream, a scalar, or a written dataset
    pub fn cancel(&self);
}
pub struct DataFusionBackend { /* config, object stores, local or distributed execution */ }
pub struct ModelBackend { /* reads stored datasets into the model, evaluates, encodes the result */ }
```

**Seam.** `Backend`, with two production adapters. `ModelBackend` is what the Python library's own
suite runs on.

**Contract.** The two backends return the same output for every action, within each aggregator's
error bound. `cancel` stops the run and releases its resources.

**Suite.** The three canaries of the design doc and the stress-test list, each run on both backends
and compared. Cancellation mid-run.

### `bridge`

*Design doc: the ADR 0022 deep dive in §3.*

**Holds.** The `pyo3` crate. Python builds a plan by calling the `ir` constructors through it, so a
type error surfaces on the line that caused it. Results come back as an Arrow C stream.

```python
class Dataset:                      # wraps ir::Dataset; one method per constructor
    def filter_rows(self, pred: Expr) -> "Dataset": ...
class Backend:
    def start(self, action: Action) -> "Run": ...
class Run:
    def wait(self) -> pyarrow.RecordBatchReader: ...
    def cancel(self) -> None: ...
```

**Contract.** Every Rust error arrives as a Python exception of a documented class with the Rust
message. A `KeyboardInterrupt` during `wait` cancels the run.

**Suite.** Python tests through these classes, on the model backend.

### `hail` (Python)

*Design doc: §6.2 (VDS methods as compositions); the Python-surface questions in §2.3 and §6.*

**Holds.** Expression builders, dataset classes, and the library methods (`hl.vds.*`,
`variant_qc`, `sample_qc`) written as compositions of the bridge's operations.

**Contract.** The documented behaviour of each method.

**Suite.** Runs on the model backend, so it builds no plans and needs no cluster. Methods that exist
in Hail 2 are compared with checked-in fixtures computed by Hail 2, following the sandbox's
ADR 0021 for sharing fixtures between Rust and Python.

---

## Test support: `testing`

Most suites above need the same three things, so they are a module with its own suite:

```rust
pub mod gen {            // generators for property tests
    pub fn hail_type() -> impl Strategy<Value = HailType>;
    pub fn value(ty: &HailType) -> impl Strategy<Value = Value>;
    pub fn expr(env: &Env, ty: &HailType) -> impl Strategy<Value = Expr>;
    pub fn dataset(ty: &DatasetType) -> impl Strategy<Value = ModelDataset>;
    pub fn plan(sources: &[DatasetType]) -> impl Strategy<Value = Action>;
}
/// Store a model dataset as record batches in the layouts its type names, and read one back.
pub fn materialize(dataset: &ModelDataset, ty: &DatasetType) -> BTreeMap<RelationName, Vec<RecordBatch>>;
pub fn denote(relations: &BTreeMap<RelationName, Vec<RecordBatch>>, ty: &DatasetType) -> ModelDataset;
```

**Contract.** `denote(materialize(d, ty)) == d` for every layout. Generators produce only well-typed
values, and cover each layout, empty rows and columns, `NA` fields, and absent entries.

**Open.** As crates, this cannot be one crate. A tier 0 suite that used it would depend on its own
crate through `model`. The generators have to sit at the tier of what they generate: types and
values beside `types`, expressions beside `expr`, datasets and plans beside `model`.

**Risk.** This is the largest piece of work not visible in the list of production modules, and the
generator for plans decides how much the generic suites actually check. A generator that rarely
produces run groups or mixed layouts would leave the newest logic untested while every suite
passes.

---

## Open decisions and what is not placed yet

- **Crates or modules.** Leaning toward one crate per module. Not decided.
- **Our own expression tree or DataFusion's.** We keep a small tree of our own and let DataFusion
  define and evaluate functions. The reasons, and what would reverse the choice, are under `expr`.
- **`model` must stay complete.** As a production backend it has to handle every node, on every
  change to `ir`. The matchable `Node` enum makes a missing case a compile error.
- **The optional optimizations** (design doc §12) are not modules. Each one lands inside an
  existing module without changing its contract: Opt 3 in `aggregators` and `df_kit`, Opt 6 in
  `df_kit`, Opt 7 in `distributed` and `lower`, Opt 8 and Opt 9 as a new pass between `demand` and
  `lower` whose contract is "the rewritten plan has the same `model::eval`".
- **Not placed:** the VDS combiner, import and export formats, and the flagship statistical
  methods. Each is either a library method over the bridge or a new source and sink behind
  `storage`'s interface; which, is undecided.
- **Not verified:** these interfaces have not been checked against the sandbox's existing code
  (`stored`, `sink`, `write`, `ordering_assertion`, `ordered_frame`), which already implements parts
  of `storage` and `df_kit`.
