//! What an action prints can be read back, and what cannot be read is an error that says where.

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::stored;
use crate::frames::{Action, Frame};
use crate::model::{ModelField, ModelFrame, OnError, eval};
use crate::testing::frames::{Dataset, action, dataset, read_back, same};
use crate::testing::{Choices, generated};
use crate::types::Name;

fn evaluate(action: &Action, dataset: &Dataset) -> ModelFrame {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    eval(action, &read, OnError::Raise).unwrap()
}

/// The index fields of a frame, and the frame without them.
fn split(frame: ModelFrame) -> (BTreeMap<Name, ModelField>, ModelFrame) {
    let is_index = |field: &ModelField| matches!(field, ModelField::Index(_));
    let ModelFrame { extents, fields } = frame;
    let (index, fields) = fields.into_iter().partition(|(_, field)| is_index(field));
    (index, ModelFrame { extents, fields })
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

/// The stored frames, with calls and reference blocks.
fn all_stored() -> Vec<Frame> {
    let (dataset, calls, reference) = stored().with_variants(&mut Choices::new(vec![]));
    [dataset.stored(), vec![calls, reference]].concat()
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
  exists[r, c] <- first(True)  where V.present[r, c]

  DP[r, c] <- first(B.DP[c, R1.at_locus[r]])  where B.covered[c, R1.at_locus[r]]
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
  own[c1]: -> col1 (1:1, onto, ord) = c1
  back[c1]: -> col (1:1, ord) = C1.up[c1]
}
F1 [col, of: col1] = { x[c, c1] = F.x[c] * C2.w[c1] }
collect F1
";
    let texts = [
        dense,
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
        (
            "R1.up[r1], c]",
            "R1.up[r1]]",
            "line 9, column 21: this needs a subscript for each of 2 dimensions",
        ),
        (
            "  x[r1] <-",
            "  x[c] <-",
            "line 10, column 3: the lines of a branch write to one place, and this is another",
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
    let mut wrong = String::new();
    for (from, to, expected) in cases {
        let changed = text.replacen(from, to, 1);
        assert_ne!(changed, text, "{from}");
        let error = match Action::parse(&changed, &stored) {
            Ok(_) => "no error".to_string(),
            Err(error) => error.to_string(),
        };
        if error != expected {
            wrong += &format!("{from} as {to}\n  gives {error}\n  not   {expected}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    let unordered = "\
dims:
  row : key(rid)
  col : unkeyed
E [row, col] = read mt.E {DP}
F [] = { x[] <- first(E.DP[r, c]) }
collect F";
    let error = Action::parse(unordered, &stored).unwrap_err().to_string();
    let expected = "line 5, column 1: what x gets depends on the order of its variables, so they have to be \
                    after `over`";
    assert_eq!(error, expected);
}
