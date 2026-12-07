mod common;
#[path = "common/codegen.rs"]
mod codegen;
#[path = "common/corpus.rs"]
mod corpus;
#[path = "common/timing.rs"]
mod timing;

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use larp_shader::{Container, DxilProgram, FourCC, emit};
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Summary {
    schema: u32,
    shaders: BTreeMap<String, Shader>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Shader {
    input_blake3: Option<String>,
    stage: String,
    codegen: Option<Codegen>,
    error: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Codegen {
    dxbc_bytes: usize,
    dxil_bytes: usize,
    instruction_records: usize,
}

#[derive(Default)]
struct Stage {
    count: usize,
    failed: usize,
    sizes: [usize; 3],
    times: Vec<Duration>,
}

fn inspect(source: &[u8], stage: &mut String, times: &mut Vec<Duration>) -> Result<Codegen, String> {
    let mut first = None;
    for _ in 0..9 {
        let start = Instant::now();
        let shader = emit::translate(source).map_err(|err| err.to_string())?;
        times.push(start.elapsed());
        if first.is_none() {
            *stage = format!("{:?}", shader.stage);
            first = Some(shader);
        }
    }
    let shader = first.unwrap();
    let container = Container::parse(&shader.dxil).map_err(|err| err.to_string())?;
    let dxil = container.part(FourCC::DXIL).ok_or("no emitted DXIL part")?.data;
    let program = DxilProgram::parse(dxil).map_err(|err| err.to_string())?;
    let instruction_records = codegen::instruction_records(program.bitcode);
    if instruction_records == 0 {
        return Err("no emitted DXIL instruction records".into());
    }
    Ok(Codegen { dxbc_bytes: container.size, dxil_bytes: dxil.len(), instruction_records })
}

fn collect(files: BTreeMap<String, PathBuf>) -> Summary {
    let mut summary = Summary { schema: 1, shaders: BTreeMap::new() };
    let mut stages = BTreeMap::<String, Stage>::new();
    let mut ranking = Vec::new();
    for (name, path) in files {
        let mut stage = match name.rsplit('.').nth(1) {
            Some("compute") => "Cs",
            Some("vertex") => "Vs",
            Some("mesh") => "Ms",
            Some("pixel") => "Ps",
            Some("hull") => "hull",
            Some("domain") => "domain",
            Some("geometry") => "geometry",
            Some("amplification") => "amplification",
            _ => "unknown",
        }.to_owned();
        let mut times = Vec::new();
        let mut input_blake3 = None;
        let result = std::fs::read(path).map_err(|err| err.to_string()).and_then(|source| {
            input_blake3 = Some(blake3::hash(&source).to_hex().to_string());
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                inspect(&source, &mut stage, &mut times)
            })).unwrap_or_else(|_| Err("translator or DXIL inspector panicked".into()))
        });
        let group = stages.entry(stage.clone()).or_default();
        group.count += 1;
        let (codegen, error) = match result {
            Ok(codegen) => {
                group.sizes[0] += codegen.dxbc_bytes;
                group.sizes[1] += codegen.dxil_bytes;
                group.sizes[2] += codegen.instruction_records;
                group.times.extend(&times);
                let latency = timing::percentiles(&mut times).map(|d| d.as_micros());
                ranking.push((name.clone(), codegen.dxbc_bytes, latency));
                (Some(codegen), None)
            }
            Err(error) => {
                group.failed += 1;
                (None, Some(error))
            }
        };
        summary.shaders.insert(name, Shader { input_blake3, stage, codegen, error });
    }
    let mut total = Stage::default();
    for stage in stages.values() {
        total.count += stage.count;
        total.failed += stage.failed;
        for (sum, size) in total.sizes.iter_mut().zip(stage.sizes) {
            *sum += size;
        }
        total.times.extend(&stage.times);
    }
    println!("| Stage | Shaders | Failed | DXBC bytes | DXIL bytes | Instructions | p50/p95/max µs |");
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: |");
    for (name, group) in stages.iter_mut().map(|(name, group)| (name.as_str(), group))
        .chain(std::iter::once(("total", &mut total)))
    {
        let latency = if group.times.is_empty() { "-".into() } else {
            let [p50, p95, max] = timing::percentiles(&mut group.times).map(|d| d.as_micros());
            format!("{p50}/{p95}/{max}")
        };
        let [dxbc, dxil, instructions] = group.sizes;
        println!("| {name} | {} | {} | {dxbc} | {dxil} | {instructions} | {latency} |", group.count, group.failed);
    }
    ranking.sort_by(|a, b| b.2[1].cmp(&a.2[1]).then_with(|| a.0.cmp(&b.0)));
    for (name, _, [p50, p95, max]) in ranking.iter().take(5) {
        println!("slowest {name:?}: {p50}/{p95}/{max} µs (p50/p95/max)");
    }
    ranking.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (name, bytes, _) in ranking.iter().take(5) {
        println!("largest {name:?}: {bytes} DXBC bytes");
    }
    summary
}

fn compare(current: &Summary, baseline: &Summary) -> Vec<String> {
    if current.schema != baseline.schema {
        return vec![format!("unsupported baseline schema {}", baseline.schema)];
    }
    let mut failures = Vec::new();
    for (name, before) in &baseline.shaders {
        let Some(after) = current.shaders.get(name) else {
            failures.push(format!("missing baseline shader {name:?}"));
            continue;
        };
        if after.input_blake3 != before.input_blake3 {
            failures.push(format!("input changed for {name:?}"));
            continue;
        }
        if let (Some(before), Some(after)) = (&before.codegen, &after.codegen) {
            for (label, before, after) in [
                ("DXBC bytes", before.dxbc_bytes, after.dxbc_bytes),
                ("DXIL bytes", before.dxil_bytes, after.dxil_bytes),
                ("instruction records", before.instruction_records, after.instruction_records),
            ] {
                if after > before {
                    failures.push(format!("{name:?}: {label} grew from {before} to {after}"));
                }
            }
        }
    }
    failures
}

fn replay(root: &Path, output: Option<&Path>, baseline: Option<&Path>) -> Result<(), String> {
    let files = corpus::files(root).map_err(|err| format!("read corpus: {err}"))?;
    if files.is_empty() && baseline.is_none() {
        println!("shader corpus replay skipped: no .cdxil files");
        return Ok(());
    }
    if let Some(output) = output {
        if output.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("json")) {
            return Err("corpus summary output must have a .json extension".into());
        }
        if let (Some(baseline), Ok(existing)) = (baseline, output.canonicalize())
            && baseline.canonicalize().is_ok_and(|path| path == existing)
        {
            return Err("corpus summary output must not overwrite the baseline".into());
        }
    }
    let previous = baseline.map(|path| -> Result<Summary, String> {
        let bytes = std::fs::read(path).map_err(|err| format!("read corpus baseline: {err}"))?;
        serde_json::from_slice(&bytes).map_err(|err| format!("parse corpus baseline: {err}"))
    }).transpose()?;
    let summary = collect(files);
    let mut failures: Vec<_> = summary.shaders.iter().filter_map(|(name, shader)| {
        shader.error.as_ref().map(|error| format!("{name:?}: {error}"))
    }).collect();
    if let Some(previous) = previous {
        failures.extend(compare(&summary, &previous));
        if !failures.is_empty() {
            return Err(failures.join("\n"));
        }
    }
    if let Some(path) = output {
        let json = serde_json::to_string_pretty(&summary).map_err(|err| err.to_string())?;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(format!("replace corpus summary: {err}")),
        }
        std::fs::File::create_new(path).and_then(|mut file| writeln!(file, "{json}"))
            .map_err(|err| format!("write corpus summary: {err}"))?;
    }
    if failures.is_empty() { Ok(()) } else { Err(failures.join("\n")) }
}

#[test]
fn corpus_replay() {
    let Some(root) = corpus::root() else {
        println!("shader corpus replay skipped: LARP_SHADER_CORPUS_DIR is unset or empty");
        return;
    };
    let output = std::env::var_os("LARP_SHADER_CORPUS_OUT").map(PathBuf::from);
    let baseline = std::env::var_os("LARP_SHADER_CORPUS_BASELINE").map(PathBuf::from);
    replay(&root, output.as_deref(), baseline.as_deref()).unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn corpus_replay_self_test() {
    let scratch = corpus::Scratch::new().unwrap();
    let root = scratch.path();
    std::fs::create_dir(root.join("nested")).unwrap();
    for (name, bytes) in [
        ("nested/rtz.cdxil", common::rtz()), ("raw.cdxil", common::raw_wrap()),
        ("loop.cdxil", common::loop_alias()), ("mesh.cdxil", common::mesh()), ("pixel.cdxil", common::pixel()),
    ] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    std::fs::write(root.join("ignored.dxil"), b"not input").unwrap();
    let base = root.join("base.json");
    let out = root.join("out.json");
    replay(root, Some(&base), None).unwrap();
    replay(root, Some(&out), Some(&base)).unwrap();
    assert!(replay(root, Some(&base), Some(&base)).unwrap_err().contains("overwrite the baseline"));
    assert_eq!(std::fs::read(&base).unwrap(), std::fs::read(&out).unwrap());
    let empty = root.join("empty");
    std::fs::create_dir(&empty).unwrap();
    let empty_out = empty.join("out.json");
    let failure = replay(&empty, Some(&empty_out), Some(&base)).unwrap_err();
    assert!(failure.contains("missing baseline shader \"nested/rtz.cdxil\""));
    assert!(!empty_out.exists());

    let mut baseline: Summary = serde_json::from_slice(&std::fs::read(&base).unwrap()).unwrap();
    assert_eq!(baseline.shaders.len(), 5);
    let compact = serde_json::to_vec(&baseline).unwrap();
    std::fs::write(&base, &compact).unwrap();
    let linked = root.join("linked.json");
    std::fs::hard_link(&base, &linked).unwrap();
    replay(root, Some(&linked), Some(&base)).unwrap();
    assert_eq!(std::fs::read(&base).unwrap(), compact);
    assert_eq!(std::fs::read(&linked).unwrap(), std::fs::read(&out).unwrap());

    baseline.shaders.get_mut("nested/rtz.cdxil").unwrap().codegen.as_mut().unwrap().dxil_bytes = 0;
    let regressed = serde_json::to_vec(&baseline).unwrap();
    std::fs::write(&base, &regressed).unwrap();
    std::fs::remove_file(&linked).unwrap();
    std::fs::hard_link(&base, &linked).unwrap();
    std::fs::write(root.join("bad.cdxil"), b"bad").unwrap();
    let failures = replay(root, Some(&linked), Some(&base)).unwrap_err();
    assert!(failures.contains("\"bad.cdxil\""));
    assert!(failures.contains("\"nested/rtz.cdxil\": DXIL bytes grew"));
    assert_eq!(std::fs::read(&base).unwrap(), regressed);
    assert_eq!(std::fs::read(&linked).unwrap(), regressed);
    assert!(replay(root, Some(&out), None).unwrap_err().contains("\"bad.cdxil\""));
    let failed: Summary = serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap();
    assert!(failed.shaders["bad.cdxil"].error.is_some());
}
