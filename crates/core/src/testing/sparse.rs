//! Programs over calls and reference data that are stored in strips and stay lists, as text.

use crate::frames::{DimensionKind, Domain, Key};

use super::Choices;
use super::frames::{Dataset, contig};

/// `hl.vds.sample_qc`, with an output of each kind.
pub const SAMPLE_QC: &str = "\
C [col] = read {C} {s}
R [row] = read {R} {alleles}
V [row, col] = read {V} {LGT, LA, DP}
B [genome, col] = read {B} {DP}
K [row] = { kinds[r] = allele_kinds(R.alleles[r]) }
E [row, col] = { GT[r, c] = lgt_to_gt(V.LGT[r, c], V.LA[r, c]) }
F [row] = { ac[r] <- allele_counts(E.GT[r, c]) }
F1 [col] = {
  deep[c] <- count()  where V.DP[r, c] >= 3
  n_het[c] <- count()  where is_het(E.GT[r, c])
  n_singleton[c] <- sum(n_singletons(E.GT[r, c], F.ac[r]))
  n_transition[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'ti'))
}
F2 [col] = { deep[c] <- count()  where B.DP[p, c] >= 3  weight bp(p) }
F3 = C + {
  deep[c] = F1.deep[c] + F2.deep[c]
  n_het[c] = F1.n_het[c]
  n_singleton[c] = F1.n_singleton[c]
  n_transition[c] = F1.n_transition[c]
}
collect F3
";

/// Every output of `hl.vds.sample_qc` but its ratios, which are `NA` where they would divide by 0. A threshold is part
/// of a name.
pub const ALL_OF_SAMPLE_QC: &str = "\
C [col] = read {C} {s}
R [row] = read {R} {alleles}
V [row, col] = read {V} {LGT, LA, DP, GQ}
B [genome, col] = read {B} {DP, GQ}
K [row] = { kinds[r] = allele_kinds(R.alleles[r]) }
E [row, col] = { GT[r, c] = lgt_to_gt(V.LGT[r, c], V.LA[r, c]) }
F [row] = { ac[r] <- allele_counts(E.GT[r, c]) }
F1 [col] = {
  gq_0[c] <- count()  where V.GQ[r, c] >= 0
  gq_20[c] <- count()  where V.GQ[r, c] >= 20
  gq_60[c] <- count()  where V.GQ[r, c] >= 60
  dp_0[c] <- count()  where V.DP[r, c] >= 0
  dp_1[c] <- count()  where V.DP[r, c] >= 1
  dp_10[c] <- count()  where V.DP[r, c] >= 10
  dp_20[c] <- count()  where V.DP[r, c] >= 20
  dp_30[c] <- count()  where V.DP[r, c] >= 30
  n_het[c] <- count()  where is_het(E.GT[r, c])
  n_hom_var[c] <- count()  where is_hom_var(E.GT[r, c])
  n_singleton[c] <- sum(n_singletons(E.GT[r, c], F.ac[r]))
  n_singleton_ti[c] <- sum(n_singletons_of_kind(E.GT[r, c], F.ac[r], K.kinds[r], 'ti'))
  n_singleton_tv[c] <- sum(n_singletons_of_kind(E.GT[r, c], F.ac[r], K.kinds[r], 'tv'))
  n_transition[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'ti'))
  n_transversion[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'tv'))
  n_insertion[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'ins'))
  n_deletion[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'del'))
  n_star[c] <- sum(n_of_kind(E.GT[r, c], K.kinds[r], 'star'))
}
F2 [col] = {
  gq_0[c] <- count()  where B.GQ[p, c] >= 0  weight bp(p)
  gq_20[c] <- count()  where B.GQ[p, c] >= 20  weight bp(p)
  gq_60[c] <- count()  where B.GQ[p, c] >= 60  weight bp(p)
  dp_0[c] <- count()  where B.DP[p, c] >= 0  weight bp(p)
  dp_1[c] <- count()  where B.DP[p, c] >= 1  weight bp(p)
  dp_10[c] <- count()  where B.DP[p, c] >= 10  weight bp(p)
  dp_20[c] <- count()  where B.DP[p, c] >= 20  weight bp(p)
  dp_30[c] <- count()  where B.DP[p, c] >= 30  weight bp(p)
}
F3 = C + {
  gq_0[c] = F1.gq_0[c] + F2.gq_0[c]
  gq_20[c] = F1.gq_20[c] + F2.gq_20[c]
  gq_60[c] = F1.gq_60[c] + F2.gq_60[c]
  dp_0[c] = F1.dp_0[c] + F2.dp_0[c]
  dp_1[c] = F1.dp_1[c] + F2.dp_1[c]
  dp_10[c] = F1.dp_10[c] + F2.dp_10[c]
  dp_20[c] = F1.dp_20[c] + F2.dp_20[c]
  dp_30[c] = F1.dp_30[c] + F2.dp_30[c]
  n_non_ref[c] = F1.n_het[c] + F1.n_hom_var[c]
  n_snp[c] = F1.n_transition[c] + F1.n_transversion[c]
  n_het[c] = F1.n_het[c]
  n_hom_var[c] = F1.n_hom_var[c]
  n_singleton[c] = F1.n_singleton[c]
  n_singleton_ti[c] = F1.n_singleton_ti[c]
  n_singleton_tv[c] = F1.n_singleton_tv[c]
  n_transition[c] = F1.n_transition[c]
  n_transversion[c] = F1.n_transversion[c]
  n_insertion[c] = F1.n_insertion[c]
  n_deletion[c] = F1.n_deletion[c]
  n_star[c] = F1.n_star[c]
}
collect F3
";

/// The same with the alleles as a dimension, in one statement. Its lines are over the calls, the copies of them, and
/// the genome.
pub const SAMPLE_QC_OVER_ALLELES: &str = "\
C [col] = read {C} {s}
R [row] = read {R} {alleles}
V [row, col] = read {V} {LGT, LA, DP, GQ}
B [genome, col] = read {B} {DP, GQ}
A0 [row, allele : range in row] {elem, pos} = elements(R.alleles)
A [row, allele] = {
  is_alt[r, a] = A0.pos[r, a] > 0
  kind[r, a] = allele_kinds(R.alleles[r])[A0.pos[r, a]]
}
E0 [row, col] = { num[r, c] = lgt_to_gt(V.LGT[r, c], V.LA[r, c]) }
E [row, col] {+ GT: call -> allele} = lookup(E0.{num} in A0, number)
C1 [row, col, copy : range in (row, col)] {elem: -> allele} = elements(E.GT)
F [row, allele] = { ac[r, C1.elem[r, c, i]] <- count() }
F1 [col] = {
  gq_0[c] <- count()  where V.GQ[r, c] >= 0
  gq_0[c] <- count()  where B.GQ[p, c] >= 0  weight bp(p)
  gq_20[c] <- count()  where V.GQ[r, c] >= 20
  gq_20[c] <- count()  where B.GQ[p, c] >= 20  weight bp(p)
  gq_60[c] <- count()  where V.GQ[r, c] >= 60
  gq_60[c] <- count()  where B.GQ[p, c] >= 60  weight bp(p)
  dp_0[c] <- count()  where V.DP[r, c] >= 0
  dp_0[c] <- count()  where B.DP[p, c] >= 0  weight bp(p)
  dp_1[c] <- count()  where V.DP[r, c] >= 1
  dp_1[c] <- count()  where B.DP[p, c] >= 1  weight bp(p)
  dp_10[c] <- count()  where V.DP[r, c] >= 10
  dp_10[c] <- count()  where B.DP[p, c] >= 10  weight bp(p)
  dp_20[c] <- count()  where V.DP[r, c] >= 20
  dp_20[c] <- count()  where B.DP[p, c] >= 20  weight bp(p)
  dp_30[c] <- count()  where V.DP[r, c] >= 30
  dp_30[c] <- count()  where B.DP[p, c] >= 30  weight bp(p)
  n_het[c] <- count()  where is_het(E.GT[r, c])
  n_hom_var[c] <- count()  where is_hom_var(E.GT[r, c])
  n_singleton[c] <- count()  where (F.ac[r, C1.elem[r, c, i]] == 1i64) & A.is_alt[r, C1.elem[r, c, i]]
  n_singleton_ti[c] <- count()  where (F.ac[r, C1.elem[r, c, i]] == 1i64) & (A.kind[r, C1.elem[r, c, i]] == 'ti')
  n_singleton_tv[c] <- count()  where (F.ac[r, C1.elem[r, c, i]] == 1i64) & (A.kind[r, C1.elem[r, c, i]] == 'tv')
  n_transition[c] <- count()  where A.kind[r, C1.elem[r, c, i]] == 'ti'
  n_transversion[c] <- count()  where A.kind[r, C1.elem[r, c, i]] == 'tv'
  n_insertion[c] <- count()  where A.kind[r, C1.elem[r, c, i]] == 'ins'
  n_deletion[c] <- count()  where A.kind[r, C1.elem[r, c, i]] == 'del'
  n_star[c] <- count()  where A.kind[r, C1.elem[r, c, i]] == 'star'
}
F2 = C + {
  n_non_ref[c] = F1.n_het[c] + F1.n_hom_var[c]
  n_snp[c] = F1.n_transition[c] + F1.n_transversion[c]
  gq_0[c] = F1.gq_0[c]
  gq_20[c] = F1.gq_20[c]
  gq_60[c] = F1.gq_60[c]
  dp_0[c] = F1.dp_0[c]
  dp_1[c] = F1.dp_1[c]
  dp_10[c] = F1.dp_10[c]
  dp_20[c] = F1.dp_20[c]
  dp_30[c] = F1.dp_30[c]
  n_het[c] = F1.n_het[c]
  n_hom_var[c] = F1.n_hom_var[c]
  n_singleton[c] = F1.n_singleton[c]
  n_singleton_ti[c] = F1.n_singleton_ti[c]
  n_singleton_tv[c] = F1.n_singleton_tv[c]
  n_transition[c] = F1.n_transition[c]
  n_transversion[c] = F1.n_transversion[c]
  n_insertion[c] = F1.n_insertion[c]
  n_deletion[c] = F1.n_deletion[c]
  n_star[c] = F1.n_star[c]
}
collect F2
";

/// `hl.vds.interval_coverage`, with an output of each kind.
pub const INTERVAL_COVERAGE: &str = "\
Genome [genome] {locus} = points(genome)
X [exon] = read {X} {start, end}
G [genome] {+ x_of: ->? exon (ord)} = lookup(Genome.{locus} in X, contains)
B [genome, col] = read {B} {DP}
F [exon, col] = {
  sum_dp[G.x_of[p], c] <- sum(B.DP[p, c])  weight bp(p)
  deep[G.x_of[p], c] <- count()  where B.DP[p, c] >= 3  weight bp(p)
}
F1 = F + {
  mean_dp[x, c] = F.sum_dp[x, c] / to_int64(X.end[x] - X.start[x])
  part_deep[x, c] = F.deep[x, c] / to_int64(X.end[x] - X.start[x])
}
collect F1
";

/// Every output of `hl.vds.interval_coverage`.
pub const ALL_OF_INTERVAL_COVERAGE: &str = "\
Genome [genome] {locus} = points(genome)
X [exon] = read {X} {start, end}
G [genome] {+ x_of: ->? exon (ord)} = lookup(Genome.{locus} in X, contains)
B [genome, col] = read {B} {DP, GQ}
F [exon, col] = {
  sum_dp[G.x_of[p], c] <- sum(B.DP[p, c])  weight bp(p)
  gq_0[G.x_of[p], c] <- count()  where B.GQ[p, c] >= 0  weight bp(p)
  gq_10[G.x_of[p], c] <- count()  where B.GQ[p, c] >= 10  weight bp(p)
  gq_20[G.x_of[p], c] <- count()  where B.GQ[p, c] >= 20  weight bp(p)
  dp_0[G.x_of[p], c] <- count()  where B.DP[p, c] >= 0  weight bp(p)
  dp_1[G.x_of[p], c] <- count()  where B.DP[p, c] >= 1  weight bp(p)
  dp_10[G.x_of[p], c] <- count()  where B.DP[p, c] >= 10  weight bp(p)
  dp_20[G.x_of[p], c] <- count()  where B.DP[p, c] >= 20  weight bp(p)
  dp_30[G.x_of[p], c] <- count()  where B.DP[p, c] >= 30  weight bp(p)
}
F1 = F + {
  mean_dp[x, c] = F.sum_dp[x, c] / to_int64(X.end[x] - X.start[x])
  part_gq_0[x, c] = F.gq_0[x, c] / to_int64(X.end[x] - X.start[x])
  part_gq_10[x, c] = F.gq_10[x, c] / to_int64(X.end[x] - X.start[x])
  part_gq_20[x, c] = F.gq_20[x, c] / to_int64(X.end[x] - X.start[x])
  part_dp_0[x, c] = F.dp_0[x, c] / to_int64(X.end[x] - X.start[x])
  part_dp_1[x, c] = F.dp_1[x, c] / to_int64(X.end[x] - X.start[x])
  part_dp_10[x, c] = F.dp_10[x, c] / to_int64(X.end[x] - X.start[x])
  part_dp_20[x, c] = F.dp_20[x, c] / to_int64(X.end[x] - X.start[x])
  part_dp_30[x, c] = F.dp_30[x, c] / to_int64(X.end[x] - X.start[x])
}
collect F1
";

/// What a program over intervals can compute, as in [`LINES`].
const COVERAGE: [(&str, &str, &str, &[&str]); 12] = [
    ("K [exon]", "size", "[x] = X.end[x] - X.start[x]", &[]),
    ("K [exon]", "next", "[x] = X.end[x] + 1", &[]),
    (
        "F [exon, col]",
        "bases",
        "[G.x_of[p], c] <- count()  where B.covered[p, c]  weight bp(p)",
        &[],
    ),
    (
        "F [exon, col]",
        "deep",
        "[G.x_of[p], c] <- count()  where B.DP[p, c] >= 2  weight bp(p)",
        &[],
    ),
    (
        "F [exon, col]",
        "depth",
        "[G.x_of[p], c] <- sum(B.DP[p, c])  weight bp(p)",
        &[],
    ),
    (
        "F1 [exon, col]",
        "low",
        "[G.x_of[p], c] <- sum(B.MIN_DP[p, c])  where B.DP[p, c] > B.MIN_DP[p, c]  weight bp(p)",
        &[],
    ),
    (
        "H [exon, col]",
        "mean",
        "[x, c] = F.depth[x, c] / to_int64(K.size[x])",
        &["size", "depth"],
    ),
    (
        "H [exon, col]",
        "part",
        "[x, c] = F.bases[x, c] / to_int64(X.end[x] - X.start[x])",
        &["bases"],
    ),
    (
        "H [exon, col]",
        "none",
        "[x, c] = F.deep[x, c] == 0i64",
        &["deep"],
    ),
    (
        "H1 [exon, col]",
        "all",
        "[x, c] = F.depth[x, c] + F1.low[x, c]",
        &["depth", "low"],
    ),
    (
        "H1 [exon, col]",
        "later",
        "[x, c] = H.mean[x, c] + to_float64(K.next[x])",
        &["mean", "next"],
    ),
    (
        "H1 [exon, col]",
        "either",
        "[x, c] = H.none[x, c] | (F1.low[x, c] > 0i64)",
        &["none", "low"],
    ),
];

/// What a program can compute: the frame, the field, how, and what it reads that is computed. The frames are in
/// this order, and so are the fields of each.
const LINES: [(&str, &str, &str, &[&str]); 31] = [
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
    (
        "Q [col]",
        "bases",
        "[c] <- count()  where B.covered[p, c]  weight bp(p)",
        &[],
    ),
    (
        "Q [col]",
        "deep",
        "[c] <- count()  where B.DP[p, c] >= 2  weight bp(p)",
        &[],
    ),
    (
        "Q [col]",
        "depth",
        "[c] <- sum(B.DP[p, c])  weight bp(p)",
        &[],
    ),
    (
        "Q [col]",
        "low",
        "[c] <- mean(B.MIN_DP[p, c])  where B.DP[p, c] > B.MIN_DP[p, c]  weight bp(p)",
        &[],
    ),
    (
        "H [col]",
        "all",
        "[c] = G.dps[c] + Q.depth[c]",
        &["dps", "depth"],
    ),
    (
        "H [col]",
        "mean_depth",
        "[c] = Q.depth[c] / Q.bases[c]",
        &["depth", "bases"],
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
        "both_deep",
        "[c] = H.all[c] + Q.deep[c] + G.n[c]",
        &["all", "deep", "n"],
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
B [genome, col] = read {B} {MIN_DP, DP, covered}
";

/// A program that returns some fields of the columns, or of the rows. Some read only the reference data.
pub fn program(choices: &mut Choices) -> String {
    let has_calls = !choices.one_in(6);
    let is_of_cols = !has_calls || !choices.one_in(4);
    let is_of_calls = |header: &str, line: &str| header.contains("row") || line.contains("V.");
    let lines = LINES.iter().copied();
    let lines = lines.filter(|(header, _, line, _)| has_calls || !is_of_calls(header, line));
    let (lines, known) = some_lines(choices, lines);
    let text = READS.to_owned() + &lines;

    let (over, var, stored) = match is_of_cols {
        true => ("[col]", "c", [("C", "s"), ("C", "w")]),
        false => ("[row]", "r", [("R", "gene"), ("R", "AF")]),
    };
    let own = known
        .iter()
        .filter(|(header, _)| header.ends_with(over) && !header.contains(','));
    let own = own.map(|(header, name)| (header.split(' ').next().unwrap_or_default(), *name));
    returning(choices, text, over, var, stored.into_iter().chain(own))
}

/// A program that reduces the reference data to intervals of the genome, for each column.
pub fn coverage(choices: &mut Choices) -> String {
    let (lines, known) = some_lines(choices, COVERAGE.iter().copied());
    let text = "\
Genome [genome] {locus} = points(genome)
X [exon] = read {X} {start, end, name}
G [genome] {+ x_of: ->? exon (ord)} = lookup(Genome.{locus} in X, contains)
B [genome, col] = read {B} {MIN_DP, DP, covered}
";
    let own = known.iter().filter(|(header, _)| header.contains(','));
    if own.clone().next().is_none() {
        return INTERVAL_COVERAGE.to_owned();
    }
    let own = own.map(|(header, name)| (header.split(' ').next().unwrap_or_default(), *name));
    let (first, _) = own.clone().next().expect("there is one");
    let text = returning(
        choices,
        text.to_owned() + &lines,
        "[exon, col]",
        "x, c",
        own,
    );
    // The table has no column.
    match choices.one_in(3) {
        true => {
            let name = format!("  name[x, c] = X.name[x]  for c in {first}[x, c]\n");
            text.replace("}\ncollect", &(name + "}\ncollect"))
        }
        false => text,
    }
}

type Line = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
);

/// Some of these lines, each after what it reads, as text, and the frame and the name of each.
fn some_lines(
    choices: &mut Choices,
    lines: impl Iterator<Item = Line>,
) -> (String, Vec<(&'static str, &'static str)>) {
    let mut text = String::new();
    let mut known: Vec<(&str, &str)> = Vec::new();
    let mut frame = "";
    for (header, name, line, reads) in lines {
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
    (text, known)
}

/// The program with a last frame that has some of these fields.
fn returning<'a>(
    choices: &mut Choices,
    mut text: String,
    over: &str,
    var: &str,
    fields: impl Iterator<Item = (&'a str, &'a str)>,
) -> String {
    let fields: Vec<(&str, &str)> = fields.collect();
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

/// A program with its dimensions, and with what the dataset calls its rows, its columns, its calls, its
/// reference data and its intervals.
pub fn over(dataset: &Dataset, program: &str, names: [&str; 5]) -> String {
    let mut program = program.to_owned();
    for (name, stored) in ["{R}", "{C}", "{V}", "{B}", "{X}"].into_iter().zip(names) {
        program = program.replace(name, stored);
    }
    // A dimension that nothing is over is an error.
    let rows = match program.contains("[row") {
        true => format!("  row : {}\n", key(dataset)),
        false => String::new(),
    };
    let exons = match program.contains("[exon") {
        true => "  exon : key(start, end)\n",
        false => "",
    };
    let Domain { contig, length } = contig();
    format!(
        "dims:\n{rows}  col : unkeyed\n  genome : continuous({contig}, 1..{length})\n{exons}\n{program}"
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
