//! Tasks that take some rows and every sample, against tasks that take some blocks of samples and many rows.
//!
//! `task_shape statistics SAMPLES` times two means for each sample.
//! `task_shape regression SAMPLES PHENOTYPES` times the sums of a linear regression, which are for each variant and
//! phenotype.
//!
//! The plans run as tasks of the prototype, on workers that are threads of this process, and what a task sends goes
//! through files on this machine's disk. The entries are in memory. There are fewer of them than the plans go through:
//! row `v` of a plan is row `v % stored` in memory, so reading costs nothing here, and has to be added.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

mod entries;
mod memory;
mod plans;

use std::time::Instant;

use entries::{BLOCK, Boxes, Entries, Field};
use plans::{Bench, Run};

const REPEATS: usize = 3;
/// How many tasks a plan has, about, in either shape.
const TASKS: usize = 256;

/// Boxes of one block of samples each. If there are few blocks, their rows are cut too.
fn by_samples(samples: usize, rows: usize) -> Boxes {
    let blocks = samples.div_ceil(BLOCK);
    let parts = (TASKS / blocks).max(1);
    let cuts: Vec<usize> = (0..=parts).map(|part| part * rows / parts).collect();
    let of_block = |block: usize| {
        cuts.windows(2)
            .map(move |ends| (ends[0]..ends[1], block..block + 1))
            .collect::<Vec<_>>()
    };
    (0..blocks).flat_map(of_block).collect()
}

/// Boxes of every sample.
fn by_rows(blocks: usize, rows: usize) -> Boxes {
    (0..TASKS)
        .map(|task| (task * rows / TASKS..(task + 1) * rows / TASKS, 0..blocks))
        .filter(|(rows, _)| !rows.is_empty())
        .collect()
}

/// Run a plan a few times, and print the run of median time.
fn report(name: &str, bench: &Bench, cells: usize, held: usize) {
    if std::env::var("EXPLAIN").is_ok() {
        println!("{}", bench.explain());
    }
    bench.run();
    let mut runs: Vec<Run> = (0..REPEATS).map(|_| bench.run()).collect();
    runs.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    let run = &runs[REPEATS / 2];
    let mb = |bytes: usize| bytes as f64 / 1e6;
    let stages = run.stages.iter().map(|stage| {
        format!(
            "{} tasks {:.2} s, wrote {:.0} MB, peak {:.0} MB",
            stage.tasks,
            stage.seconds,
            mb(stage.bytes),
            mb(stage.peak)
        )
    });
    println!(
        "{name:34} {:.2} s ({:.2} to {:.2})  {:.2} ns a cell and core  stages [{}] then {:.2} s  peak {:.0} MB, and {:.0} MB of phenotypes  check {:.9e}",
        run.seconds,
        runs[0].seconds,
        runs[REPEATS - 1].seconds,
        run.stages[0].seconds * 1e9 * plans::workers() as f64 / cells as f64,
        stages.collect::<Vec<_>>().join(", "),
        run.last,
        mb(run.peak),
        mb(held),
        run.check,
    );
}

fn statistics(samples: usize) {
    // 16 billion entries, or 65,536 each for 256 tasks at a million samples.
    let rows = (16_384 * 1_000_000 / samples).next_multiple_of(TASKS);
    let cells = rows * samples;
    println!("two means for each of {samples} samples, over {rows} rows");
    let full = Entries::generate(samples, samples, Field::Depth);
    let blocked = Entries::generate(samples, BLOCK, Field::Depth);
    let blocks = samples.div_ceil(BLOCK);
    let by_strips = by_rows(blocks, rows);
    let one_row = 1;
    let of_block = hail_exec::df_ext::ENTRIES_IN_A_BATCH / BLOCK;
    let bench = Bench::statistics(&full, by_rows(1, rows), one_row, false);
    report("cut by rows", &bench, cells, 0);
    let bench = Bench::statistics(&blocked, by_strips, of_block, true);
    report("cut by rows, merged in blocks", &bench, cells, 0);
    let bench = Bench::statistics(&blocked, by_samples(samples, rows), of_block, true);
    report("cut by samples", &bench, cells, 0);
}

fn regression(samples: usize, phenotypes: usize) {
    // Multiples of 18 tasks of 128 rows, which no core of an 18-core machine waits long for.
    let rows = match phenotypes {
        0..=10 => 9216,
        11..=100 => 4608,
        _ => 2304,
    };
    let rows = rows * 500_000 / samples;
    let cells = rows * samples;
    println!("sums for {phenotypes} phenotypes of {samples} samples, over {rows} rows");
    let start = Instant::now();
    let full = Entries::generate(samples, samples, Field::Calls);
    let blocked = Entries::generate(samples, BLOCK, Field::Calls);
    plans::phenotypes(samples, phenotypes);
    eprintln!("generated in {:.1} s", start.elapsed().as_secs_f64());
    // Of every sample for a worker, or of a block for each task.
    let width = 8 * phenotypes;
    for together in [16, 64, 128] {
        // A task has at least the rows of a batch.
        let mut boxes = by_rows(1, rows);
        if boxes[0].0.len() < together {
            boxes = (0..rows / together)
                .map(|task| (task * together..(task + 1) * together, 0..1))
                .collect();
        }
        let bench = Bench::regression(&full, boxes, together, false);
        let name = format!("cut by rows, {together} in a batch");
        report(&name, &bench, cells, samples * width);
    }
    let bench = Bench::regression(&blocked, by_samples(samples, rows), 128, true);
    report(
        "cut by samples",
        &bench,
        cells,
        plans::workers() * BLOCK * width,
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let number = |i: usize| args[i].parse::<usize>().unwrap();
    match args[1].as_str() {
        "statistics" => statistics(number(2)),
        "regression" => regression(number(2), number(3)),
        other => panic!("{other} is not statistics or regression"),
    }
}
