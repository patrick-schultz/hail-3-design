//! What an action prints can be read back, and what cannot be read is an error that says where.
//!
//! The action that is read prints as the same text and has the same result. Reading goes through the
//! constructors, and a fact of an index field that is not the one they find is an error. So a printout that
//! leaves out a fact, a weight or a dimension fails the law. A scheduled action has the same plan too, which is
//! tested with `lower`. What the text does not have is facts of the stored datasets: how many coordinates a
//! stored list has, and the layout of what is stored in strips.

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::stored;
use crate::frames::{Action, Frame, ScheduledAction};
use crate::model::{ModelField, ModelFrame, OnError, eval};
use crate::testing::frames::{Dataset, action, dataset, read_back, same};
use crate::testing::{Choices, generated, ragged};
use crate::text::ParseError;
use crate::types::{Name, Value};

fn evaluate(action: &Action, dataset: &Dataset) -> ModelFrame {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    eval(action, &read, OnError::Raise).unwrap()
}

/// The index fields of a frame, and the frame without them.
fn split(frame: ModelFrame) -> (BTreeMap<Name, ModelField>, ModelFrame) {
    let is_index = |field: &ModelField| matches!(field, ModelField::Index(_));
    let ModelFrame {
        extents,
        ragged,
        fields,
    } = frame;
    let (index, fields) = fields.into_iter().partition(|(_, field)| is_index(field));
    let values = ModelFrame {
        extents,
        ragged,
        fields,
    };
    (index, values)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn an_action_can_be_read_from_what_it_prints(
        (dataset, action) in generated(700, |c| {
            let dataset = dataset(c);
            let action = action(c, &dataset);
            (dataset, action)
        })
    ) {
        let read = read_back(&action, &dataset.stored()).map_err(TestCaseError::fail)?;
        let (index, values) = split(evaluate(&action, &dataset));
        let (read_index, read_values) = split(evaluate(&read, &dataset));
        same(&values, &read_values).map_err(TestCaseError::fail)?;
        prop_assert_eq!(index, read_index, "{}", action);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn an_action_with_ragged_dimensions_can_be_read_from_what_it_prints(
        (dataset, action) in generated(900, |c| {
            let dataset = dataset(c).with_ragged(c);
            let action = ragged::action(c, &dataset);
            (dataset, action)
        })
    ) {
        let read = read_back(&action, &dataset.stored()).map_err(TestCaseError::fail)?;
        let (index, values) = split(evaluate(&action, &dataset));
        let (read_index, read_values) = split(evaluate(&read, &dataset));
        same(&values, &read_values).map_err(TestCaseError::fail)?;
        prop_assert_eq!(index, read_index, "{}", action);
    }
}

/// The stored frames, with calls and reference blocks.
fn all_stored() -> Vec<Frame> {
    let (dataset, ..) = stored().with_variants(&mut Choices::new(vec![]));
    let (dataset, _) = dataset.with_intervals(&mut Choices::new(vec![]));
    dataset.stored()
}

/// Forms that the generators do not make, or seldom do, as they are printed.
#[test]
fn every_form_is_written_as_it_is_read() {
    let dense = "\
dims:
  row    : key(rid)
  col    : unkeyed
  genome : continuous(chr1, 1..6)

V [row, col] = read mt@1.V {DP, present}
B [col, genome] = read mt@1.B {DP, covered}
R [row] = read mt@1.R {rid, AF, gene}
Genome [genome] {locus} = points(genome)
R1 [row] {+ at_locus: ->? genome (1:1, ord)} = lookup(R.{rid} in Genome)
F [row, col] = {
  DP[r, c] <- first(V.DP[r, c])  where V.present[r, c]
  DP[r, c] <- first(B.DP[c, R1.at_locus[r]])  where B.covered[c, R1.at_locus[r]]
  exists[r, c] <- first(True)  where V.present[r, c]
  exists[r, c] <- first(True)  where B.covered[c, R1.at_locus[r]]
}
collect F
";
    let one_output_each = "\
dims:
  col : unkeyed

C [col] = read mt@1.C {s, pop}
F [col] = {
  `my name`[c] <- first(C.s[c])
  `my name`[c] <- first(C.pop[c])
}
C1 [col1 : key*(`my name`)] {+ up: -> col (1:1, onto)} = sort(F, `my name`)
collect C1
"
    .replace("C1", "F1");
    // `first` takes the first row of the first column, which no other line has to say.
    let in_order = "\
dims:
  col : unkeyed
  row : key(rid)

E [col, row] = read mt@1.E {DP}
F [] = {
  x[] <- first(E.DP[c, r])  over c, r
  n[] <- count()  over c, r in E[c, r]
}
collect F
";
    let of_pairs = "\
dims:
  col : unkeyed
  row : key(rid)

E [col, row] = read mt@1.E {y}
F [col, col2: col] = { x[col: c, col2: c2] <- sum(E.y[c, r] * E.y[c2, r]) }
F1 [col] = { x[c] <- sum(F.x[col: c2, col2: c])  weight F.x[col: c, col2: c2] }
collect F1
";
    let without_fields = "\
dims:
  row : key(rid)
  col : unkeyed

R [row] = read mt@1.R {gene}
R1 = R.{}
G [row1 : key(gene)] {gene}, R2 [row] {+ to: -> row1 (onto)} = group(R, gene)
E [row, col] = read mt@1.E {}
F [row1, col] = { [R2.to[r], c]  for c in E[r, c] }
F1 [row1, col] = { n[r1, c] <- count()  over r in R1  for r1, c in F[r1, c] }
collect F1
";
    let scattered = "\
dims:
  col : unkeyed

C [col] = read mt@1.C {w}
C1 [col1] {+ up: -> col (1:1, ord)} = filter(C, w > 1.0)
F [col] = {
  x[C1.up[c1]] = C1.w[c1]
  to[C1.up[c1]]: ->? col1 = c1
}
C2 = C1.{w} + {
  own[c1]: -> col1 (1:1, onto, ord) = c1  for c1 in C1
  back[c1]: -> col (1:1, ord) = C1.up[c1]
}
F1 [col, of: col1] = { x[c, c1] = F.x[c] * C2.w[c1] }
collect F1
";
    let of_intervals = "\
dims:
  row    : key(rid)
  genome : continuous(chr1, 1..6)
  exon   : key(start, end)

R [row] = read mt@1.R {rid}
X [exon] = read exons@1.X {start, end}
R1 [row] {+ at: ->? exon (ord)} = lookup(R.{rid} in X, contains)
Genome [genome] {locus} = points(genome)
Genome1 [genome] {+ x_of: ->? exon (ord)} = lookup(Genome.{locus} in X, contains)
F [exon] = {
  n[R1.at[r]] <- count()
  n[Genome1.x_of[p]] <- count()  weight bp(p)
}
collect F
";
    let texts = [
        dense,
        of_intervals,
        &one_output_each,
        in_order,
        of_pairs,
        without_fields,
        scattered,
    ];
    for text in texts {
        let action = match Action::parse(text, &all_stored()) {
            Ok(action) => action,
            Err(error) => panic!("{error}\n{text}"),
        };
        assert_eq!(action.to_string(), text);
        read_back(&action, &all_stored()).unwrap();
    }
}

/// The facts are in the arrow, and otherwise the text is the same.
#[test]
fn an_arrow_can_say_what_is_known() {
    let text = "\
dims:
  row  : key(rid)
  row1 : key(name)

R [row] = read mt@1.R {rid, gene}
T [row1] = read ht@1.T {name}
R1 [row] {+ at: ARROW row1} = lookup(R.{gene} in T)
G [row2 : key(gene)] {gene}, R2 [row] {+ to: ARROW row2} = group(R1, gene)
G1 [row3 : key(rid)] {rid}, R3 [row] {+ to_2: ARROW row3} = group(R2, rid)
R4 [row4 : key*(gene)] {+ up: ARROW row} = sort(R3, gene)
R5 [row5] {+ up_2: ARROW row4} = filter(R4, rid > 1)
collect R5
";
    let mut short = text.to_string();
    for arrow in ["->?", "->>", ">=>>", ">->>", ">=>"] {
        short = short.replacen("ARROW", arrow, 1);
    }
    let action = Action::parse(&short, &stored().stored()).unwrap();
    assert_eq!(format!("{action:#}"), short);
    let known = [
        "at: ->? row1}",
        "to: -> row2 (onto)}",
        "to_2: -> row3 (1:1, onto, ord)}",
    ];
    let known = [
        &known[..],
        &["up: -> row (1:1, onto)}", "up_2: -> row4 (1:1, ord)}"],
    ]
    .concat();
    let long = action.to_string();
    assert!(known.iter().all(|known| long.contains(known)), "{long}");
}

/// A person can leave out the version, and write what does not change the meaning in another way.
#[test]
fn a_text_can_be_written_by_hand() {
    let text = "\
dims: row: key(rid)
      col: unkeyed
Entries [row, col] = read mt.E {DP}   # a comment
Kept [i] = Entries.{DP}[x, i]
collect Kept";
    let error = Action::parse(text, &stored().stored()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "line 4, column 7: no dimension is called i"
    );
    let text = text.replace(
        "Kept [i] = Entries.{DP}[x, i]",
        "Mean[row]={m[x]<-mean(Entries.DP[x,(i)])}",
    );
    assert!(Action::parse(&text, &stored().stored()).is_err());
    let text = text.replace("(i)", "i").replace("Kept", "Mean");
    let printed = Action::parse(&text, &stored().stored())
        .unwrap()
        .to_string();
    let expected = "\
dims:
  row : key(rid)
  col : unkeyed

E [row, col] = read mt@1.E {DP}
F [row] = { m[r] <- mean(E.DP[r, c]) }
collect F
";
    assert_eq!(printed, expected);
}

/// A frame that has a dimension twice is read by the names of its roles, in any order. Where a line writes, the
/// order says which list is inside the other.
#[test]
fn a_dimension_that_is_there_twice_is_told_by_its_role() {
    let stored = stored().stored_frames();
    let text = "\
dims:
  row : key(rid)
  col : unkeyed

E [row] = read mt@1.E {y}[row][col]
F [] = { x[][row: c, col: c2] <- dot(E.y[r][c], E.y[r][c2]) }
F1 [] = { z[][row: c, col: c2] = F.x[][row: c2, col: c] }
collect F1
";
    let parse = |text: &str| ScheduledAction::parse(text, &stored).map(|read| read.to_string());
    assert_eq!(parse(text).unwrap(), text);
    let swapped = text.replace("F.x[][row: c2, col: c]", "F.x[][col: c, row: c2]");
    assert_eq!(parse(&swapped).unwrap(), text);
    let unnamed = text.replace("F.x[][row: c2, col: c]", "F.x[][c2, c]");
    let error = parse(&unnamed).unwrap_err().to_string();
    assert!(
        error.starts_with("line 7, column 37: this has a dimension twice"),
        "{error}"
    );

    let text = "\
dims:
  col : unkeyed
  row : key(rid)

E [col, row] = read mt@1.E {y}
F [col, col2: col] = { x[col: c, col2: c2] <- sum(E.y[c, r] * E.y[c2, r]) }
collect F
";
    let parse =
        |text: &str| Action::parse(text, &super::stored().stored()).map(|read| read.to_string());
    assert_eq!(parse(text).unwrap(), text);
    let error = parse(&text.replace("[col: c, col2: c2]", "[c, c2]")).unwrap_err();
    let expected = "line 6, column 26: the frame has a dimension twice, so this needs its role, as in `row: c`";
    assert_eq!(error.to_string(), expected);
}

/// Each case is what is changed, to what, and the error.
fn check_errors(
    text: &str,
    cases: &[(&str, &str, &str)],
    parse: impl Fn(&str) -> Result<(), ParseError>,
) {
    let mut wrong = String::new();
    for (from, to, expected) in cases {
        let changed = text.replacen(from, to, 1);
        assert_ne!(changed, text, "{from}");
        let error = match parse(&changed) {
            Ok(()) => "no error".to_string(),
            Err(error) => error.to_string(),
        };
        if error != *expected {
            wrong += &format!("{from} as {to}\n  gives {error}\n  not   {expected}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Each is a text that can be read but for one change.
#[test]
fn what_cannot_be_read_is_an_error_that_says_where() {
    let text = "\
dims:
  row : key(rid)
  col : unkeyed

R [row] = read mt@1.R {rid, AF}
E [row, col] = read mt@1.E {DP}
R1 [row1] {+ up: -> row (1:1, ord)} = filter(R, AF > 0.5)
F [row1] = {
  m[r1] <- mean(E.DP[R1.up[r1], c])
  x[r1] <- first(R1.AF[r1])
}
collect F
";
    let stored = stored().stored();
    assert!(Action::parse(text, &stored).is_ok());
    let cases = [
        // What the type checker knows, and the text does not say or says wrongly.
        (
            "(1:1, ord)",
            "(ord)",
            "line 7, column 18: up is known to be 1:1, and this does not say so",
        ),
        (
            "(1:1, ord)",
            "(1:1, onto, ord)",
            "line 7, column 18: up is not known to be onto, and this says so",
        ),
        (
            "->",
            "->?",
            "line 7, column 18: up is known to be never NA, and this does not say so",
        ),
        (
            "-> row",
            "-> col",
            "line 7, column 18: up does not point into col",
        ),
        (
            "row : key(rid)",
            "row : key*(rid)",
            "line 2, column 3: row is known to be key(rid)",
        ),
        // Names that are not there, or not new.
        (
            "read mt@1.R",
            "read mt@2.R",
            "line 5, column 16: no stored frame R of mt is known",
        ),
        (
            "{rid, AF}",
            "{rid, af}",
            "line 5, column 16: R has no field af",
        ),
        (
            "filter(R,",
            "filter(Q,",
            "line 7, column 46: no frame before this is called Q",
        ),
        (
            "collect F",
            "collect R2",
            "line 12, column 9: no frame before this is called R2",
        ),
        (
            "E [row, col]",
            "R [row, col]",
            "line 6, column 1: the frame R is there twice",
        ),
        (
            "R1 [row1]",
            "R1 [row]",
            "line 7, column 5: a new dimension is made here, and row is an old one",
        ),
        (
            "  col : unkeyed\n",
            "",
            "line 5, column 9: col is not under `dims:`",
        ),
        (
            "dims:",
            "dims:\n  x : unkeyed",
            "line 2, column 3: no frame has the dimension x",
        ),
        (
            "E [row, col]",
            "E [col, col]",
            "line 6, column 9: E has no other role col over col",
        ),
        // Statements that are not well typed, by the type checker or before it.
        (
            "AF > 0.5",
            "AF > 1",
            "line 7, column 1: R1: no function >(float64, int32) exists",
        ),
        (
            " <- mean(",
            " = coalesce(",
            "line 8, column 1: F: no function coalesce(int32) exists",
        ),
        (
            "R1.up[r1]",
            "r1",
            "line 8, column 1: F: r1 is over a dimension labelled row, and role row is over another, labelled row",
        ),
        // Subscripts are in the order of the header.
        (
            "[R1.up[r1], c]",
            "[c, R1.up[r1]]",
            "line 8, column 1: F: R1.up is over a dimension labelled row, and role col is over another, labelled col",
        ),
        (
            "R1.up[r1], c]",
            "R1.up[r1]]",
            "line 9, column 21: this needs a subscript for each of 2 dimensions",
        ),
        (
            "  x[r1] <-",
            "  x[c] <-",
            "line 8, column 1: F: no input is subscripted by the variable c, so nothing lists its coordinates",
        ),
        (
            "up[r1], c])",
            "up[r1], c])  over r1",
            "line 9, column 38: r1 is kept, so it is not after `over`",
        ),
        (
            "up[r1], c])",
            "up[r1], c])  over q",
            "line 9, column 38: no frame here is read at q, so it needs an `in`",
        ),
        (
            "F [row1]",
            "F [row1, row]",
            "line 8, column 10: F already has a role row, so row needs another one",
        ),
        // Forms that are not built yet.
        (
            "filter(R, AF > 0.5)",
            "unnest(R.AF)",
            "line 7, column 39: unnest is not built yet",
        ),
        (
            "filter(R, AF > 0.5)",
            "sort(R, AF desc)",
            "line 7, column 50: sorting in descending order is not built yet",
        ),
        (
            "[row1] {+ up: -> row (1:1, ord)} = filter(R, AF > 0.5)",
            "[row1 : key*(AF)] {+ up: -> row (1:1, onto)} = sort(R, AF desc)",
            "line 7, column 62: sorting in descending order is not built yet",
        ),
        (
            "<- mean(E",
            "= scan mean(E",
            "line 9, column 11: a scan is not built yet",
        ),
        (
            "first(R1.AF[r1])",
            "first(R1.AF[r1])  where True  weight 2i64",
            "line 10, column 42: a condition and a weight in one line are not built yet",
        ),
    ];
    check_errors(text, &cases, |text| {
        Action::parse(text, &stored).map(|_| ())
    });
    let unordered = "\
dims:
  row : key(rid)
  col : unkeyed
E [row, col] = read mt.E {DP}
F [] = { x[] <- first(E.DP[r, c]) }
collect F";
    let error = Action::parse(unordered, &stored).unwrap_err().to_string();
    let expected = "line 5, column 10: what x gets depends on the order of its variables, so they have to be \
                    after `over`";
    assert_eq!(error, expected);
}

/// Rows that are cut by key and filtered, and the product of their tiles in boxes.
const SCHEDULED: &str = "\
dims:
  row : key(rid)
  col : unkeyed
grids:
  row1 = (st, r) by blocks(2 per partition)
  col  = (cb, c) by blocks(2)

F [row] = read mt@1.R {rid, AF}[row], mt@1.E {y}[row][col]  cut by rid at [1, 2]
F1 [row1 : kept] {+ up = coord} = filter(F, AF > 0.5)
F2 = F1 + { z[r1][c] = coalesce(F1.y[r1][c], 0.0) }
@materialize
F3 [st, cb] = { z[st, cb][r, c] = F2.z[(st, r)][(cb, c)] }
B [cb] {i} = numbers(cb)
F4 [row_cb: cb, col_cb: cb] = {
  z[row_cb: cb, col_cb: cb2][row: c, col: c2] <- dot(F3.z[st, cb][r, c], F3.z[st, cb2][r, c2])  where B.i[cb] <= B.i[cb2]  fill 0.0
} boxes (cb: 1, cb2: 2, st: 3)
collect F4
";

#[test]
fn a_scheduled_text_can_be_written_by_hand() {
    let stored = stored().stored_frames();
    let parse = |text: &str| ScheduledAction::parse(text, &stored).unwrap().to_string();
    assert_eq!(parse(SCHEDULED), SCHEDULED);
    let by_hand = SCHEDULED
        .replace("F3", "Tiles")
        .replace("cb2", "other")
        .replace("[r1][c]", "[x][ y ]")
        .replace("  ", " ")
        .replace("mt@1", "mt");
    assert_eq!(parse(&by_hand), SCHEDULED);
    // How a frame is run is what the text says, and nothing is put in for what it leaves out.
    for part in ["  cut by rid at [1, 2]", "  fill 0.0"] {
        let without = parse(&SCHEDULED.replace(part, ""));
        assert!(!without.contains(part.trim()), "{without}");
    }
}

/// Each is a text that can be read but for one change.
#[test]
fn what_cannot_be_read_of_a_scheduled_text_is_an_error_that_says_where() {
    let stored = stored().stored_frames();
    let cases = [
        // Which of two roles over one dimension a subscript is for has to be there.
        (
            "[row: c, col: c2]",
            "[row: c, c2]",
            "line 15, column 3: this has a dimension twice, so each subscript needs its role, as in `[row: c, col: c2]`",
        ),
        (
            "[row_cb: cb, col_cb: cb2]",
            "[cb, cb2]",
            "line 15, column 3: this has a dimension twice, so each subscript needs its role, as in `[row: c, col: c2]`",
        ),
        (
            "[row_cb: cb, col_cb: cb2]",
            "[row_cb: cb, cb2]",
            "line 15, column 4: either every role is named here, or none is",
        ),
        (
            "[row_cb: cb, col_cb: cb2]",
            "[row_cb: cb, row_cb: cb2]",
            "line 15, column 17: this role has a subscript already",
        ),
        (
            "[row_cb: cb, col_cb: cb2]",
            "[row_cb: cb, other: cb2]",
            "line 15, column 17: there is no role other here",
        ),
        (
            "cut by rid at [1, 2]",
            "cut by rid at [2, 1]",
            "line 8, column 61: F: the rows along row are cut at rising values of the first fields of their key, which are read",
        ),
        (
            "cut by rid at",
            "cut by AF at",
            "line 8, column 75: this is a value of type int32, and not float64",
        ),
        (
            "[1, 2]",
            "[1, 'a']",
            "line 8, column 79: this is a value of type str, and not int32",
        ),
        (
            "cut by rid",
            "cut by st",
            "line 8, column 61: F has no such key",
        ),
        (
            "cut by rid at [1, 2]",
            "in 0 tasks",
            "line 8, column 64: there has to be a task",
        ),
        (
            "[row1 : kept]",
            "[row1]",
            "line 9, column 5: row1 is stored as `kept`",
        ),
        (
            "= coord",
            "= r1",
            "line 9, column 26: expected `coord`, and found `r1`",
        ),
        (
            "@materialize\n",
            "",
            "line 11, column 1: tiles are stored before they are read: `@materialize`",
        ),
        (
            "blocks(2 per partition)",
            "blocks(2)",
            "line 12, column 5: the rows of a tile are cut by `blocks(… per partition)`",
        ),
        (
            "(cb, c) by blocks(2)",
            "(cb, c) by blocks(2 per partition)",
            "line 12, column 9: the columns of a tile are cut by `blocks(…)`",
        ),
        (
            "[(st, r)][(cb, c)]",
            "[(st, r)][(cb, r)]",
            "line 12, column 54: the blocks and the places of tiles are the same on each side",
        ),
        (
            "fill 0.0",
            "fill NA",
            "line 15, column 129: z is `fill 0.0` where nothing is stored",
        ),
        (
            "boxes (cb: 1, cb2: 2, st: 3)",
            "boxes (cb: 1, st: 3)",
            "line 16, column 9: the boxes of a statement have a size for each variable over blocks, and no other: cb: 1, st: 3",
        ),
        (
            "[row: c, col: c2]",
            "[c, c2]",
            "line 14, column 1: F4: col is over the places in a block, and is in two of them at once",
        ),
        (
            "numbers(cb)",
            "numbers(st)",
            "line 13, column 1: B: a result is over st, which are blocks that are cut as the rows arrive, so it depends on the run",
        ),
        (
            "[r1][c], 0.0",
            "[r1, c], 0.0",
            "line 10, column 42: expected `[`, and found `c`",
        ),
        (
            "mt@1.E {y}[row][col]",
            "mt@1.E {y}[row]",
            "line 8, column 1: F: input this has no subscript for its role col",
        ),
        (
            "F2 = F1 +",
            "F2 [row1] = F1 +",
            "line 10, column 1: F2 has the rows of F1, so it has no brackets",
        ),
    ];
    check_errors(SCHEDULED, &cases, |text| {
        ScheduledAction::parse(text, &stored).map(|_| ())
    });
}

const IN_STRIPS: &str = "\
dims:
  row : key(rid)
  col : unkeyed
grids:
  row = (strip, r) by mt@1.strips

R [strip, r : row] = read mt@1.R {rid, AF}
R1 [strip][r : row] = R.{rid}[strip, r] + { low[strip][r] = R.AF[strip, r] < 0.5 }
V [strip, col] = read mt@1.V {DP[sparse r : row] fill NA}
R2 = R1 + { n[strip][r] <- count()  where V.DP[strip, c][r] > 3 }
F [strip] = {
  n[strip][r : row] = R2.n[strip][r] + 1i64
  rid[strip][r : row] = R2.rid[strip][r]
}
F1 [row] = {
  n[(strip, r)] = F.n[strip][r]
  rid[(strip, r)] = F.rid[strip][r]
}
collect F1
";

/// How the lists of the rows are numbered is said once: in the header, by the frame that is extended, or on each
/// line. It is what the reader could work out, so it has to be right.
#[test]
fn a_text_says_once_how_the_places_in_a_strip_are_numbered() {
    let (dataset, ..) =
        dataset(&mut Choices::new(vec![4, 3])).with_variants(&mut Choices::new(vec![1, 2, 0, 3]));
    let stored = dataset.stored_frames();
    let action = ScheduledAction::parse(IN_STRIPS, &stored);
    let action = action.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(action.to_string(), IN_STRIPS);
    let said = "how r is numbered is said before this line";
    let is = "the places of r are numbered as `r : row`";
    let cases = [
        (
            "R1 [strip][r : row]",
            "R1 [strip][r]",
            "line 8, column 12: r is stored as `row`",
        ),
        (
            "low[strip][r]",
            "low[strip][r : row]",
            &format!("line 8, column 45: {said}"),
        ),
        (
            "{ n[strip][r]",
            "{ n[strip][r : row]",
            &format!("line 10, column 13: {said}"),
        ),
        (
            "n[strip][r : row] = R2",
            "n[strip][r] = R2",
            &format!("line 12, column 3: {is}"),
        ),
        (
            "n[strip][r : row] = R2",
            "n[strip][r : kept] = R2",
            &format!("line 12, column 3: {is}"),
        ),
        (
            "n[(strip, r)]",
            "n[(r, strip)]",
            "line 17, column 6: the lines of a frame write to one row, and this is another",
        ),
        (
            "F.rid[strip][r]",
            "F.rid[(strip, r)][r]",
            "line 17, column 26: a block and a place in it are read in two brackets",
        ),
    ];
    check_errors(IN_STRIPS, &cases, |text| {
        ScheduledAction::parse(text, &stored).map(|_| ())
    });
}

/// What extends a frame has its rows, also if the frame has only entries, or nothing.
#[test]
fn a_frame_has_rows_without_a_field_that_has_one_value_for_each() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let entries = "E [row] = read mt@1.E {y}[row][col]";
    let frames = [
        ("E", "E [row] = read mt@1.E {}[row]".to_string()),
        ("E", entries.to_string()),
        (
            "F",
            format!("{entries}\nF [row] = {{ z[r][c] = E.y[r][c] }}"),
        ),
    ];
    for (name, lines) in frames {
        let col = if lines.contains("col") {
            "  col : unkeyed\n"
        } else {
            ""
        };
        let text = format!(
            "dims:\n  row : key(rid)\n{col}\n{lines}\nF1 = {name} + {{ x[r] = 2 }}\n\
             F2 [row] = F1.{{x}}[r]\ncollect F2\n"
        );
        let action = ScheduledAction::parse(&text, &dataset.stored_frames());
        let action = action.unwrap_or_else(|error| panic!("{error}\n{text}"));
        let found = evaluate(&action.meaning().unwrap(), &dataset);
        let ModelField::Values(x) = &found.fields["x"] else {
            panic!("x is a value")
        };
        assert_eq!(*x, vec![Value::Int32(2); 4], "{text}");
    }
}

/// Each header names the parents of a ragged dimension, or does not have to.
const RAGGED: &str = "\
dims:
  row    : key(rid)
  col    : unkeyed
  allele : range in row

E [row, col] = read mt@1.E {y}
F [row, col] = { list[r, c] = if E.y[r, c] > 0.5 then [2.0] else [3.0, 4.0] }
C [row, col, copy : range in (row, col)] {elem, pos} = elements(F.list)
R [row] = read mt@1.R {AF}
R1 [row1] {+ up: -> row (1:1, ord)} = filter(R, AF > 0.5)
A [row, allele] = read mt@1.A {AC}
F1 [row1, allele(R1.up)] = {
  is_alt[r1, a] = A.AC[R1.up[r1], a] > 0
  old[r1, a]: -> allele(R1.up) = a  for r1, a in A[R1.up[r1], a]
}
F2 [row1, col, copy(R1.up, col)] = {
  n[r1, c, c2] <- count()  where C.pos[R1.up[r1], c, c2] < A.AC[R1.up[r1], F1.old[r1, a]]
}
F3 [] = { x[] <- sum(F2.n[r1, c, c2]) }
F4 [row, kept: row1, allele, of: allele(R1.up)] = {
  x[row: r, kept: r1, allele: a, of: a2] = A.AC[r, a] + A.AC[R1.up[r1], a2]
}
F5 [] = { x[] <- sum(F4.x[row: r, kept: r1, allele: a, of: a2]) }
F6 [row, row2: row, allele(row2)] = {
  y[row: r, row2: r2, allele: a] = R.AF[r] + to_float64(A.AC[r2, a])
}
F7 [kept: row1, row1, allele(R1.up[kept])] = {
  y[kept: r1, row: r2, allele: a] = F6.y[row: R1.up[r2], row2: R1.up[r1], allele: a]
}
F8 [] = { x[] <- sum(F7.y[kept: r1, row: r2, allele: a]) }
F9 [] = {
  x[] = F3.x[] + F5.x[]
  y[] = F8.x[]
}
collect F9
";

fn with_ragged() -> Vec<Frame> {
    let dataset = stored().with_ragged(&mut Choices::new(vec![1; 40]));
    dataset.stored()
}

#[test]
fn ragged_dimensions_are_written_with_their_parents() {
    let action = Action::parse(RAGGED, &with_ragged()).unwrap_or_else(|error| panic!("{error}"));
    // A block has one line if it is short, and this has them in more.
    let words = |text: &str| {
        text.split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(words(&action.to_string()), words(RAGGED));
    read_back(&action, &with_ragged()).unwrap();
}

/// The filter is made after the elements, and its rows still come first.
#[test]
fn a_variable_is_written_after_its_parents() {
    let text = "\
dims:
  row : key(rid)

R [row] = read mt@1.R {AF}
F [row] = { list[r] = if R.AF[r] > 0.5 then [2.0] else [3.0, 4.0] }
E [row, elem : range in row] {elem, pos} = elements(F.list)
R1 [row1] {+ up: -> row (1:1, ord)} = filter(R, AF > 0.5)
F1 [row1, elem(R1.up)] = { x[r1, e] = E.elem[R1.up[r1], e] }
F2 [] = {
  n[] <- count()  over r1, e in F1[r1, e]
  x[] <- sum(F1.x[r1, e])
}
collect F2
";
    let action = Action::parse(text, &stored().stored()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(action.to_string(), text);
    read_back(&action, &stored().stored()).unwrap();
}

/// What the text says about a parent is what the type checker finds.
#[test]
fn parents_that_are_not_what_the_text_says_are_an_error() {
    let cases = [
        (
            "  allele : range in row\n",
            "  allele : range\n",
            "line 4, column 3: allele is known to be in row, which has to be here",
        ),
        (
            "  allele : range in row\n",
            "  allele : range in col\n",
            "line 4, column 21: allele is not known to be under col",
        ),
        (
            "copy : range in (row, col)",
            "copy : range in row",
            "line 8, column 14: copy is in each of 2 dimensions",
        ),
        (
            "copy : range in (row, col)",
            "copy",
            "line 8, column 14: a new dimension is written with its key and parents, as in `copy : range in row`",
        ),
        (
            "F1 [row1, allele(R1.up)]",
            "F1 [row1, allele]",
            "line 12, column 11: this does not say which row allele is in",
        ),
        (
            "F1 [row1, allele(R1.up)]",
            "F1 [row1, allele(row1)]",
            "line 12, column 18: allele is in another row",
        ),
        (
            "old[r1, a]: -> allele(R1.up)",
            "old[r1, a]: -> allele",
            "line 14, column 15: this does not say which row allele is in",
        ),
        (
            "copy(R1.up, col)",
            "copy(R1.up)",
            "line 16, column 16: copy is in 2 dimensions, and this has 1",
        ),
        (
            "[row, row2: row, allele(row2)]",
            "[row, row2: row, allele]",
            "line 24, column 21: this does not say which row allele is in",
        ),
        (
            "[row, row2: row, allele(row2)]",
            "[row, row2: row, allele(row)]",
            "line 24, column 28: allele is in another row",
        ),
        (
            "allele(R1.up[kept])",
            "allele(R1.up)",
            "line 27, column 30: R1.up needs its subscripts, since no one dimension here is its row",
        ),
        (
            "allele(R1.up[kept])",
            "allele(R1.up[row1])",
            "line 27, column 30: allele is in another row",
        ),
        (
            "A.AC[R1.up[r1], a2]",
            "A.AC[r, a2]",
            "line 20, column 1: F4: no input is subscripted by the variable r1, so nothing lists its coordinates",
        ),
        (
            "= A.AC[r, a] +",
            "= A.AC[r, a2] +",
            "line 20, column 1: F4: a2 is under r, and the role allele of input A_2 is under up[r1] here",
        ),
        (
            "up: -> row (1:1, ord)",
            "up: -> row(row1) (1:1, ord)",
            "line 10, column 18: row has no parents",
        ),
    ];
    check_errors(RAGGED, &cases, |text| {
        Action::parse(text, &with_ragged()).map(|_| ())
    });
}

/// A call that holds coordinates says which, wherever its frame is made.
const CALLS: &str = "\
dims:
  row    : key(rid)
  col    : unkeyed
  allele : range in row

A [row, allele] = read mt@1.A {AC}
G [row, col] = read mt@1.G {GT: call -> allele in A, num}
R [row] = read mt@1.R {AF}
R1 [row1] {+ up: -> row (1:1, ord)} = filter(R, AF > 0.5)
F [row1, col] = {
  GT[r1, c]: call -> allele(R1.up) = coalesce(G.GT[R1.up[r1], c], call(0, 0))
  num[r1, c] = G.num[R1.up[r1], c]
}
A1 [row1, allele(R1.up)] = A.{AC}[R1.up[r1], a]
F1 [row1, col] {+ to: call -> allele(R1.up)} = lookup(F.{num} in A1, number)
C [row1, col, copy : range in (row1, col)] {elem: -> allele(R1.up)} = elements(F1.to)
F2 [row1, allele(R1.up)] = { ac[r1, C.elem[r1, c, c2]] <- count() }
F3 [row1] = {
  GT[r1]: call -> allele(R1.up) <- first(F.GT[r1, c])
  is_het[r1] <- count()  where is_het(F.GT[r1, c]) & (F.GT[r1, c] == call(0, 1))
}
F4 [] = {
  x[] <- sum(F2.ac[r1, a])
  y[] <- sum(F3.is_het[r1])  over a in F2[r1, a]
}
collect F4
";

#[test]
fn a_call_that_holds_coordinates_says_which() {
    let parsed = Action::parse(CALLS, &with_ragged());
    let action = parsed.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(action.to_string(), CALLS);
    read_back(&action, &with_ragged()).unwrap();
}

#[test]
fn what_a_call_does_not_hold_is_an_error() {
    let cases = [
        (
            "{GT: call -> allele in A, num}",
            "{GT, num}",
            "line 7, column 21: GT holds coordinates, so it is written `GT: call -> …`",
        ),
        (
            "{GT: call -> allele in A, num}",
            "{GT: call -> row in A, num}",
            "line 7, column 33: the numbers in GT do not count row",
        ),
        (
            "{GT: call -> allele in A, num}",
            "{GT: -> allele in A, num}",
            "line 7, column 33: GT is not an index field",
        ),
        (
            "{GT: call -> allele in A, num}",
            "{GT: call -> allele, num}",
            "line 7, column 47: expected `in` and the frame that lists what the calls count, and found `,`",
        ),
        (
            "allele in A, num}",
            "allele in A, num: call -> allele in A}",
            "line 7, column 59: num is not a call that holds coordinates",
        ),
        (
            "GT[r1, c]: call -> allele(R1.up) =",
            "GT[r1, c] =",
            "line 11, column 3: GT holds coordinates, so it is written `GT: call -> …`",
        ),
        (
            "GT[r1, c]: call -> allele(R1.up) =",
            "GT[r1, c]: call -> allele =",
            "line 11, column 14: this does not say which row allele is in",
        ),
        (
            "GT[r1, c]: call -> allele(R1.up) =",
            "GT[r1, c]: call ->? allele(R1.up) =",
            "line 11, column 14: a call that holds coordinates is written `call -> allele`",
        ),
        (
            "  num[r1, c] =",
            "  num[r1, c]: call -> allele(R1.up) =",
            "line 12, column 15: num is not a call that holds coordinates",
        ),
        (
            "{+ to: call -> allele(R1.up)}",
            "{+ to: -> allele(R1.up)}",
            "line 15, column 23: to is not an index field",
        ),
        (
            "{+ to: call -> allele(R1.up)}",
            "{+ to}",
            "line 15, column 1: to holds coordinates, so it is written `to: call -> …`",
        ),
        (
            "in A1, number)",
            "in A, number)",
            "line 15, column 1: F1: [allele, row] {AC} does not list what these calls count: it needs one role over a dimension that they are not over, and the others in the same place",
        ),
        (
            "in A1, number)",
            "in A1, place)",
            "line 15, column 70: a lookup is by equal keys, in a `group`, in what `contains` the value, or by `number`",
        ),
        (
            "{elem: -> allele(R1.up)}",
            "{elem}",
            "line 16, column 1: elem is an index field, so it has an arrow",
        ),
        (
            "elements(F1.to)",
            "elements(F1.num)",
            "line 16, column 1: C: num does not say what its numbers count, so its elements are nowhere",
        ),
        (
            "coalesce(G.GT[R1.up[r1], c], call(0, 0))",
            "coalesce(G.GT[R1.up[r1], c], G.num[R1.up[r1], c])",
            "line 10, column 1: F: the numbers in one call count allele of up[r1], and in another no dimension",
        ),
    ];
    check_errors(CALLS, &cases, |text| {
        Action::parse(text, &with_ragged()).map(|_| ())
    });
}
