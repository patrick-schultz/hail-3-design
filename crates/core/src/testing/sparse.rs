//! Programs over calls that are stored in strips and stay lists of the places that have one, as text.

use crate::frames::{DimensionKind, Key};

use super::Choices;
use super::frames::Dataset;

/// The calls of `hl.vds.sample_qc`, with an output of each kind.
pub const SAMPLE_QC: &str = "\
C [col] = read {C} {s}
R [row] = read {R} {alleles}
V [row, col] = read {V} {LGT, LA, DP}
K [row] = { kinds[r] = allele_kinds(R.alleles[r]) }
E [row, col] = { GT[r, c] = lgt_to_gt(V.LGT[r, c], V.LA[r, c]) }
F [row] = { ac[r] <- allele_counts(E.GT[r, c]) }
F1 [col] = {
  deep[c] <- count()  where V.DP[r, c] >= 3
  n_het[c] <- count()  where is_het(E.GT[r, c])
  n_singleton[c] <- sum(n_singletons(E.GT[r, c], F.ac[r]))
  n_transition[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'ti'))
}
F2 = C + {
  deep[c] = F1.deep[c]
  n_het[c] = F1.n_het[c]
  n_singleton[c] = F1.n_singleton[c]
  n_transition[c] = F1.n_transition[c]
}
collect F2
";

/// What a program can compute: the frame, the field, how, and what it reads that is computed. The frames are in
/// this order, and so are the fields of each.
const LINES: [(&str, &str, &str, &[&str]); 24] = [
    ("K [row]", "kinds", "[r] = allele_kinds(R.alleles[r])", &[]),
    ("K [row]", "high", "[r] = R.AF[r] > 0.5", &[]),
    (
        "E [row, col]",
        "GT",
        "[r, c] = lgt_to_gt(V.LGT[r, c], V.LA[r, c])",
        &[],
    ),
    ("E [row, col]", "more", "[r, c] = V.DP[r, c] + 1", &[]),
    (
        "E1 [row, col]",
        "het",
        "[r, c] = is_het(E.GT[r, c])",
        &["GT"],
    ),
    ("F [row]", "ac", "[r] <- allele_counts(E.GT[r, c])", &["GT"]),
    ("F [row]", "dp", "[r] <- sum(V.DP[r, c])", &[]),
    (
        "F [row]",
        "in_high",
        "[r] <- count()  where (V.DP[r, c] > 0) & K.high[r]",
        &["high"],
    ),
    ("F1 [row]", "y", "[r] <- mean(V.y[r, c])", &[]),
    ("K1 [row]", "twice", "[r] = F.dp[r] * 2i64", &["dp"]),
    (
        "F2 [row]",
        "above",
        "[r] <- count()  where V.y[r, c] > F1.y[r]",
        &["y"],
    ),
    (
        "G [col]",
        "n",
        "[c] <- count()  where E1.het[r, c]",
        &["het"],
    ),
    ("G [col]", "dps", "[c] <- sum(E.more[r, c])", &["more"]),
    ("G [col]", "mean_y", "[c] <- mean(V.y[r, c])", &[]),
    (
        "G1 [col]",
        "single",
        "[c] <- sum(n_singletons(E.GT[r, c], F.ac[r]))",
        &["GT", "ac"],
    ),
    (
        "G1 [col]",
        "ti",
        "[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'ti'))",
        &["GT", "kinds"],
    ),
    (
        "G1 [col]",
        "both",
        "[c] <- count()  where (V.y[r, c] > F1.y[r]) & (F2.above[r] > 0i64)",
        &["y", "above"],
    ),
    (
        "G1 [col]",
        "sums",
        "[c] <- sum(K1.twice[r])  where V.DP[r, c] > 1",
        &["twice"],
    ),
    ("H [col]", "ratio", "[c] = G.n[c] / G.dps[c]", &["n", "dps"]),
    (
        "H [col]",
        "weighed",
        "[c] = C.w[c] * G.mean_y[c]",
        &["mean_y"],
    ),
    ("H [col]", "case", "[c] = ~C.is_case[c]", &[]),
    (
        "H1 [col]",
        "last",
        "[c] = H.ratio[c] + H.weighed[c]",
        &["ratio", "weighed"],
    ),
    (
        "H1 [col]",
        "total",
        "[c] = G1.sums[c] + G.n[c]",
        &["sums", "n"],
    ),
    (
        "H1 [col]",
        "own",
        "[c] = H.case[c] | (G1.ti[c] > 0i64)",
        &["case", "ti"],
    ),
];

const READS: &str = "\
C [col] = read {C} {s, w, is_case}
R [row] = read {R} {alleles, AF, gene}
V [row, col] = read {V} {LGT, LA, DP, y}
";

/// A program that returns some fields of the columns, or of the rows.
pub fn program(choices: &mut Choices) -> String {
    let is_of_cols = !choices.one_in(4);
    let mut text = READS.to_owned();
    let mut known: Vec<(&str, &str)> = Vec::new();
    let mut frame = "";
    for (header, name, line, reads) in LINES {
        let is_there = |read: &&str| known.iter().any(|(_, other)| other == read);
        if !reads.iter().all(is_there) || choices.one_in(3) {
            continue;
        }
        if frame != header {
            text += if frame.is_empty() { "" } else { "}\n" };
            text += &format!("{header} = {{\n");
            frame = header;
        }
        text += &format!("  {name}{line}\n");
        known.push((header, name));
    }
    text += if frame.is_empty() { "" } else { "}\n" };

    let (over, var, stored) = match is_of_cols {
        true => ("[col]", "c", [("C", "s"), ("C", "w")]),
        false => ("[row]", "r", [("R", "gene"), ("R", "AF")]),
    };
    let own = known
        .iter()
        .filter(|(header, _)| header.ends_with(over) && !header.contains(','));
    let own = own.map(|(header, name)| (header.split(' ').next().unwrap_or_default(), *name));
    let fields: Vec<(&str, &str)> = stored.into_iter().chain(own).collect();
    let mut wanted: Vec<&(&str, &str)> = fields.iter().filter(|_| choices.one_in(2)).collect();
    if wanted.is_empty() {
        wanted.extend(fields.last());
    }
    text += &format!("Z {over} = {{\n");
    for (frame, name) in wanted {
        text += &format!("  {name}[{var}] = {frame}.{name}[{var}]\n");
    }
    text + "}\ncollect Z\n"
}

/// A program with its dimensions, and with what the dataset calls its rows, its columns and its calls.
pub fn over(dataset: &Dataset, program: &str, [rows, cols, calls]: [&str; 3]) -> String {
    let program = program.replace("{R}", rows).replace("{C}", cols);
    format!(
        "dims:\n  row : {}\n  col : unkeyed\n\n{}",
        key(dataset),
        program.replace("{V}", calls)
    )
}

/// The key of the rows, as it is printed.
///
/// # Panics
///
/// If they have none.
pub fn key(dataset: &Dataset) -> String {
    let DimensionKind::Discrete {
        key: Key::Fields(key),
        ties,
    } = dataset.rows.roles()["row"].kind()
    else {
        panic!("the rows have a key")
    };
    format!("key{}({})", if *ties { "*" } else { "" }, key.join(", "))
}
