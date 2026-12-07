mod common;
#[path = "common/codegen.rs"]
mod codegen;
#[path = "common/timing.rs"]
mod timing;

use std::hint::black_box;
use std::time::{Duration, Instant};

use larp_shader::{Container, DxilProgram, FourCC, emit};

#[test]
fn synthetic_codegen_budgets() {
    const RUNS: usize = 64;
    const P95_LIMIT: Duration = Duration::from_millis(100);
    const MAX_LIMIT: Duration = Duration::from_secs(2);
    // Budgets include room for small metadata and instruction changes.
    let fixtures = [
        ("rtz", common::rtz(), [2_600, 2_325, 17]),
        ("raw_wrap", common::raw_wrap(), [2_325, 2_040, 19]),
        ("loop_alias", common::loop_alias(), [2_320, 2_030, 21]),
        ("mesh", common::mesh(), [2_300, 1_970, 32]),
        ("pixel", common::pixel(), [1_710, 1_405, 6]),
    ];
    println!("| Fixture | DXBC bytes | DXIL bytes | Instruction records | p50 µs | p95 µs | max µs |");
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: |");
    let mut failures = Vec::new();
    for (name, source, limits) in fixtures {
        let shader = emit::translate(&source).expect("translate synthetic shader");
        let container = Container::parse(&shader.dxil).unwrap();
        let dxil = container.part(FourCC::DXIL).unwrap().data;
        let program = DxilProgram::parse(dxil).unwrap();
        let count = codegen::instruction_records(program.bitcode);
        assert!(count > 0, "{name}: no DXIL instruction records");

        let mut samples = [Duration::ZERO; RUNS];
        for sample in &mut samples {
            let start = Instant::now();
            let translated = black_box(emit::translate(black_box(&source)).unwrap());
            *sample = start.elapsed();
            drop(translated);
        }
        let [p50, p95, max] = timing::percentiles(&mut samples);
        let sizes = [container.size, dxil.len(), count];
        println!("| {name} | {} | {} | {count} | {} | {} | {} |",
            sizes[0], sizes[1], p50.as_micros(), p95.as_micros(), max.as_micros());
        for ((label, measured), limit) in ["DXBC bytes", "DXIL bytes", "instruction records"]
            .into_iter().zip(sizes).zip(limits)
        {
            if measured > limit {
                failures.push(format!("{name}: {label} {measured} exceeds {limit}"));
            }
        }
        if p95 > P95_LIMIT || max > MAX_LIMIT {
            failures.push(format!("{name}: translation p95 {p95:?}, max {max:?} exceed budgets ({P95_LIMIT:?}, {MAX_LIMIT:?})"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
