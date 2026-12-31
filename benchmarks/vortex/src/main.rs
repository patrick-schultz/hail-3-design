//! The prototype's data as Vortex files, next to the Parquet it has. See README.md.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

mod codec;
mod dense;
mod files;
#[path = "../../placement/kernels.rs"]
mod kernels;
#[path = "../../placement/loops.rs"]
mod loops;
#[path = "../../task_shape/memory.rs"]
mod memory;
#[path = "../../placement/plans.rs"]
mod plans;
mod scans;
mod sparse;
mod store;

use std::fs;
use std::path::{Path, PathBuf};

/// The rows of a strip, in `benchmarks/placement`.
const ROWS: usize = 4096;

/// `splitmix64`.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn below(&mut self, end: i32) -> i32 {
        (self.unit() * f64::from(end)) as i32
    }
}

/// The files of a directory, in order.
fn files(directory: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).unwrap();
    let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    files.sort();
    files
}

fn runtime(threads: usize) -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder
        .worker_threads(threads)
        .enable_all()
        .build()
        .unwrap()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let number = |i: usize| -> usize { args[i].parse().unwrap() };
    let dir = Path::new(&args[2]);
    match args[1].as_str() {
        "dense" => runtime(8).block_on(dense::generate(dir, number(3), number(4))),
        "convert" => runtime(8).block_on(sparse::convert(dir)),
        "sparse" => sparse::bench(dir, number(3)),
        "scan" => scans::bench(dir, number(3), args.get(4).map_or("", String::as_str)),
        "order" => scans::order(dir),
        "send" => scans::send(dir),
        other => panic!("there is no {other}"),
    }
}
