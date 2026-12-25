//! Prints what the sensors report, 5 times a second, for this process and any process IDs given
//! as arguments: `cargo run -p tb-collect --example sensors -- 1234`.
//!
//! `RUST_LOG=debug` shows every raw reading, `READINGS=100` changes how many are taken.

use std::{
    thread,
    time::{Duration, Instant},
};

use tb_collect::sensors::Sensors;
use tb_core::Sample;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let mut pids: Vec<u32> = std::env::args()
        .skip(1)
        .filter_map(|argument| argument.parse().ok())
        .collect();
    pids.push(std::process::id());

    let readings = std::env::var("READINGS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(10);

    let started = Instant::now();
    let (mut sensors, notes) = Sensors::open();
    println!("opened in {:?}", started.elapsed());
    for source in sensors.sources() {
        println!("source: {source}");
    }
    for note in notes {
        println!("note:   {note}");
    }

    println!("\n GPU %   GPU MB  GPU W  GPU °C  CPU W  CPU °C  read took");
    for _ in 0..readings {
        let mut sample = Sample::default();
        let started = Instant::now();
        sensors.read(&pids, &mut sample);
        let took = started.elapsed();
        let cell = |value: Option<f64>| value.map_or("-".to_owned(), |value| format!("{value:.1}"));
        println!(
            "{:>6} {:>8} {:>6} {:>7} {:>6} {:>7}  {took:?}",
            cell(sample.gpu_pct),
            cell(
                sample
                    .gpu_memory_bytes
                    .map(|bytes| bytes as f64 / 1048576.0)
            ),
            cell(sample.gpu_watts),
            cell(sample.gpu_celsius),
            cell(sample.cpu_watts),
            cell(sample.cpu_celsius),
        );
        thread::sleep(Duration::from_millis(200));
    }
}
