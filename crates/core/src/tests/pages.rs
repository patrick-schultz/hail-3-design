//! The examples of frames on the design pages can be read.
//!
//! A page has them in `<pre class="unscheduled">` and `<pre class="scheduled">`. One that ends in `collect` is
//! all of an action. Any other is some of its frames, after those that the page on notation says its examples
//! read. An example in a form that is not built has no class, and is not read.

use std::fs;
use std::path::{Path, PathBuf};

use crate::frames::{
    Action, Dimension, DimensionKind, Domain, FieldType, Frame, FrameKind, Key, ScheduledAction,
    SourceId,
};
use crate::layout::{Coord, Layout, Level, Rows, Stored, StoredField};
use crate::restrict::restrict;
use crate::schedule::{Limits, Metadata, schedule, stored_frame};
use crate::types::{HailType, Name, Value};

/// The stored datasets that the examples read. They have types, and no values.
struct Example {
    frames: Vec<Frame>,
}

fn keyed(names: &[&str]) -> DimensionKind {
    DimensionKind::Discrete {
        key: Key::Fields(names.iter().map(|name| (*name).into()).collect()),
        ties: false,
    }
}

impl Example {
    fn new() -> Example {
        use HailType::{Bool, Call, Float64, Int32, Str};
        let paths = ["data", "vds", "genes", "sites", "exons", "mt", "small"];
        let [data, vds, genes, sites, exons, mt, small] = paths.map(|path| SourceId {
            path: path.into(),
            version: "1".into(),
        });
        let strs = || HailType::array(Str);
        let unkeyed = DimensionKind::Discrete {
            key: Key::None,
            ties: false,
        };
        let variants = keyed(&["locus", "alleles"]);
        let row = Dimension::read(&data, "row", variants.clone());
        let col = Dimension::read(&data, "col", unkeyed.clone());
        let gene = Dimension::read(&genes, "gene", keyed(&["name"]));
        let site = Dimension::read(&sites, "site", keyed(&["locus"]));
        let exon = Dimension::read(&exons, "exon", keyed(&["start", "end"]));
        let variant = Dimension::read(&vds, "variant", variants);
        let sample = Dimension::read(&vds, "sample", unkeyed.clone());
        let position = Dimension::read(&mt, "row", keyed(&["position"]));
        let person = Dimension::read(&mt, "col", unkeyed.clone());
        let small_row = Dimension::read(&small, "row", keyed(&["position"]));
        let small_col = Dimension::read(&small, "col", unkeyed.clone());
        let genome = Dimension::continuous(
            "genome",
            Domain {
                contig: "chr1".into(),
                length: 248_956_422,
            },
        );
        let of_rows = || {
            vec![
                ("locus", Int32),
                ("alleles", strs()),
                ("AF", Float64),
                ("gene", Str),
            ]
        };
        let of_cols = || {
            vec![
                ("s", Str),
                ("pop", Str),
                ("cohort", Str),
                ("mean_dp", Float64),
            ]
        };
        let frames = [
            (&data, "R", vec![&row], of_rows()),
            (&data, "C", vec![&col], of_cols()),
            (
                &data,
                "E",
                vec![&row, &col],
                vec![
                    ("GT", Call),
                    ("AD", HailType::array(Int32)),
                    ("DP", Int32),
                    ("GQ", Int32),
                ],
            ),
            (
                &genes,
                "T",
                vec![&gene],
                vec![("name", Str), ("score", Float64)],
            ),
            (
                &sites,
                "S",
                vec![&site],
                vec![("locus", Int32), ("depth", Int32), ("alt", Str)],
            ),
            (
                &exons,
                "T",
                vec![&exon],
                vec![("start", Int32), ("end", Int32), ("size", Int32)],
            ),
            // What `python/examples/one_query.py` writes, and a gene for each row.
            (
                &mt,
                "rows",
                vec![&position],
                vec![
                    ("position", Int32),
                    ("rsid", Str),
                    ("AF", Float64),
                    ("gene", Str),
                ],
            ),
            (&mt, "cols", vec![&person], vec![("s", Str), ("pop", Str)]),
            (
                &mt,
                "entries",
                vec![&position, &person],
                vec![("GT", Call), ("DP", Int32), ("GQ", Int32)],
            ),
            (&vds, "R", vec![&variant], of_rows()),
            (&vds, "C", vec![&sample], of_cols()),
            (
                &vds,
                "V",
                vec![&variant, &sample],
                vec![("LGT", Call), ("DP", Int32), ("present", Bool)],
            ),
            (
                &vds,
                "Ref",
                vec![&genome, &sample],
                vec![("DP", Int32), ("GQ", Int32), ("covered", Bool)],
            ),
            // The same five variants as in `mt`, stored as a VDS.
            (&small, "rows", vec![&small_row], vec![("position", Int32)]),
            (&small, "cols", vec![&small_col], vec![("s", Str)]),
            (
                &small,
                "calls",
                vec![&small_row, &small_col],
                vec![("GT", Call), ("DP", Int32), ("present", Bool)],
            ),
            (
                &small,
                "reference",
                vec![&small_col, &genome],
                vec![("DP", Int32), ("covered", Bool)],
            ),
        ];
        // Those whose calls hold the alleles of their row.
        let by_place = DimensionKind::Discrete {
            key: Key::Range,
            ties: false,
        };
        let parents = [("row".into(), row.clone())].into();
        let allele = Dimension::read_under(&data, "allele", by_place, parents).unwrap();
        let roles = [("row".into(), row.clone()), ("allele".into(), allele)].into();
        let kinds = vec![("kind".into(), Str)];
        let of_alleles = Frame::read(&data, "A", roles, kinds).unwrap();
        let roles = [("row".into(), row.clone()), ("col".into(), col.clone())].into();
        let types = ["GT", "num"].map(|name| (name.into(), Call)).into();
        let holds = vec![("GT".into(), of_alleles.clone())];
        let of_calls = Frame::read_calls(&data, "G", roles, types, holds).unwrap();

        let frames = frames.map(|(source, name, over, fields)| {
            let roles = over
                .into_iter()
                .map(|over| (over.label().clone(), over.clone()));
            let fields = fields.into_iter().map(|(name, ty)| (name.into(), ty));
            Frame::read(source, name, roles.collect(), fields.collect()).unwrap()
        });
        Example {
            frames: frames.into_iter().chain([of_alleles, of_calls]).collect(),
        }
    }
}

impl Metadata for Example {
    fn coordinates(&self, dimension: &Dimension) -> usize {
        match &**dimension.label() {
            "row" | "variant" => 1_000_000,
            "col" | "sample" => 10_000,
            _ => 20_000,
        }
    }

    fn is_in_lists(&self, dimension: &Dimension) -> bool {
        **dimension.label() == *"col"
    }

    fn listing(&self, dimension: &Dimension) -> Frame {
        let mut frames = self.frames.iter();
        let frame = frames.find(|frame| frame.roles().values().eq([dimension]));
        frame.expect("a frame lists each dimension").clone()
    }

    fn bytes(&self, frame: &Frame, _: &Name) -> u64 {
        let cells: usize = frame
            .roles()
            .values()
            .map(|over| self.coordinates(over))
            .product();
        8 * cells as u64
    }

    fn files(&self, _: &Dimension) -> Vec<[Vec<Value>; 2]> {
        vec![]
    }

    fn strips(&self, frame: &Frame) -> Option<(Layout, usize)> {
        let FrameKind::Read { source, name, .. } = frame.kind() else {
            return None;
        };
        let sample = ("sample", Coord::Position);
        let col = ("col", Coord::Position);
        let (along, sparse) = match (&*source.path, &**name) {
            ("vds", "R") => (("variant", Coord::Flat), None),
            ("vds", "V") => (sample, Some(("variant", Coord::Flat))),
            ("vds", "Ref") => (sample, Some(("genome", Coord::Run))),
            ("small", "rows") => (("row", Coord::Flat), None),
            ("small", "calls") => (col, Some(("row", Coord::Flat))),
            ("small", "reference") => (col, Some(("genome", Coord::Run))),
            _ => return None,
        };
        let sparse = sparse.map(|(role, coord)| (role.into(), Level::Sparse(coord)));
        let is_sparse = sparse.is_some();
        let fields = frame.fields().map(|(name, ty)| {
            let FieldType::Value(value) = ty else {
                panic!("{name} is an index field")
            };
            let is_flag = matches!(&**name, "present" | "covered");
            let fill = if is_flag {
                Value::Bool(false)
            } else {
                Value::NA
            };
            StoredField {
                name: name.clone(),
                value: value.clone(),
                nested: sparse.iter().cloned().collect(),
                fill: is_sparse.then_some(fill),
                stored: match is_flag {
                    true => Stored::Constant(Value::Bool(true)),
                    false => Stored::Column,
                },
            }
        });
        let layout = Layout {
            top: vec![("strip".into(), Coord::Position), (along.0.into(), along.1)],
            rows: if is_sparse { Rows::Some } else { Rows::Every },
            fields: fields.collect(),
        };
        Some((layout, 200))
    }
}

/// One example, as a person sees it.
struct Block {
    page: String,
    line: usize,
    id: Option<String>,
    is_scheduled: bool,
    text: String,
}

fn pages(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            pages(&path, found);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "html")
        {
            found.push(path);
        }
    }
}

/// Every example that says which form it is in.
fn blocks() -> Vec<Block> {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let mut paths = vec![];
    pages(&docs, &mut paths);
    paths.sort();
    let mut blocks = vec![];
    for path in paths {
        let page = fs::read_to_string(&path).unwrap();
        for (start, _) in page.match_indices("<pre") {
            let (tag, rest) = page[start..].split_once('>').unwrap();
            let is_scheduled = tag.contains("class=\"scheduled\"");
            if !is_scheduled && !tag.contains("class=\"unscheduled\"") {
                continue;
            }
            let inside = rest.split_once("</pre>").unwrap().0;
            let inside = inside.strip_prefix("<code>").unwrap();
            let inside = inside.strip_suffix("</code>").unwrap();
            assert!(!inside.contains('<'), "{}: {inside}", path.display());
            let text = inside.replace("&lt;", "<").replace("&gt;", ">");
            let id = tag
                .split_once("id=\"")
                .map(|(_, id)| id.split_once('"').unwrap().0);
            blocks.push(Block {
                page: path.strip_prefix(&docs).unwrap().display().to_string(),
                line: page[..start].matches('\n').count() + 1,
                id: id.map(String::from),
                is_scheduled,
                text: text.replace("&nbsp;", " ").replace("&amp;", "&"),
            });
        }
    }
    blocks
}

/// What the page on notation says is before an example that is not all of an action.
const BEFORE: [&str; 2] = ["frames-of-the-examples", "relations-of-the-examples"];

fn with_id<'a>(blocks: &'a [Block], id: &str) -> &'a str {
    let block = blocks.iter().find(|block| block.id.as_deref() == Some(id));
    &block
        .unwrap_or_else(|| panic!("no example is called {id}"))
        .text
}

#[test]
fn the_examples_on_the_pages_can_be_read() {
    let example = Example::new();
    let frames = example.frames.iter();
    let stored: Vec<_> = frames.map(|frame| stored_frame(&example, frame)).collect();
    let blocks = blocks();
    let before = BEFORE.map(|id| with_id(&blocks, id));
    let mut wrong = String::new();
    for block in &blocks {
        let before = before[usize::from(block.is_scheduled)];
        let is_all = block.text.lines().any(|line| line.starts_with("collect "));
        let before = if is_all || block.text == before {
            ""
        } else {
            before
        };
        let end = if is_all { "" } else { "collect C" };
        let text = format!("{before}\n{}\n{end}\n", block.text);
        let error = match block.is_scheduled {
            true => ScheduledAction::parse(&text, &stored).err(),
            false => Action::parse(&text, &example.frames).err(),
        };
        if let Some(error) = error {
            // The first line of an example is that of its tag.
            let line = block.line + error.line - before.matches('\n').count() - 2;
            wrong += &format!(
                "{}:{line}:{}: {}\n",
                block.page, error.column, error.problem
            );
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// The page that follows one query shows each stage of it, without the version of the dataset.
#[test]
fn the_stages_of_one_query_are_what_the_passes_make() {
    let example = Example::new();
    let blocks = blocks();
    let shows = |id, printed: String| {
        let printed = printed.replace("mt@1.", "mt.");
        assert_eq!(printed.trim_end(), with_id(&blocks, id));
    };
    let action = with_id(&blocks, "one-query-frames");
    let action = Action::parse(action, &example.frames).unwrap();
    shows("one-query-frames", action.to_string());
    let action = restrict(&action).unwrap();
    shows("one-query-restricted", action.to_string());
    let scheduled = schedule(&action, &example, Limits::default()).unwrap();
    shows("one-query-scheduled", scheduled.to_string());
}

#[test]
fn the_first_example_is_what_schedule_makes_of_it() {
    let example = Example::new();
    let blocks = blocks();
    let action = Action::parse(with_id(&blocks, "example-unscheduled"), &example.frames).unwrap();
    let printed = action.to_string();
    assert_eq!(printed.trim_end(), with_id(&blocks, "example-unscheduled"));
    let action = restrict(&action).unwrap();
    let scheduled = schedule(&action, &example, Limits::default())
        .unwrap()
        .to_string();
    assert_eq!(scheduled.trim_end(), with_id(&blocks, "example-scheduled"));
}

/// The page on layouts shows a sum over sparse calls, without where its tasks are cut.
#[test]
fn a_sum_of_sparse_calls_is_what_schedule_makes_of_it() {
    let example = Example::new();
    let blocks = blocks();
    let action = Action::parse(with_id(&blocks, "sparse-sum"), &example.frames).unwrap();
    let action = restrict(&action).unwrap();
    let scheduled = schedule(&action, &example, Limits::default()).unwrap();
    let printed = scheduled.to_string().replace("small@1.", "small.");
    let lines = printed.trim_end().lines();
    let lines: Vec<_> = lines
        .map(|line| line.split("  cut by ").next().unwrap())
        .collect();
    assert_eq!(lines.join("\n"), with_id(&blocks, "sparse-sum-scheduled"));
}
