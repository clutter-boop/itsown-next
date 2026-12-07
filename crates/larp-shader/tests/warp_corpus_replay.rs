#![cfg(all(windows, feature = "host"))]

#[allow(dead_code)]
mod common;
#[path = "common/corpus.rs"]
mod corpus;
#[path = "common/timing.rs"]
mod timing;
#[path = "common/warp.rs"]
#[allow(dead_code)]
mod warp;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use larp_shader::HwStage;
use larp_shader::emit::{self, HostShader, host};
use serde::{Deserialize, Serialize};

const CASE: &str = "warp_corpus_replay";
const INPUT: &str = "LARP_TEST_CORPUS_INPUT";
const PIXEL: &str = "LARP_TEST_CORPUS_PIXEL";
const RESULT: &str = "LARP_TEST_CORPUS_RESULT";
const LIMIT: Duration = Duration::from_secs(45);

#[derive(Serialize, Deserialize)]
struct Sample {
    stage: String,
    validation: Duration,
    pipeline: Duration,
}

fn translate(path: &Path) -> Result<HostShader, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("read shader: {err}"))?;
    emit::translate(&bytes).map_err(|err| format!("translate shader: {err}"))
}

fn compile(input: &Path, pixel: Option<&Path>) -> Result<Sample, String> {
    let mut shader = translate(input)?;
    let mut partner = match (shader.stage, pixel) {
        (HwStage::Vs | HwStage::Ms, Some(path)) => {
            let partner = translate(path)?;
            if partner.stage != HwStage::Ps {
                return Err(format!("paired shader must be pixel, got {:?}", partner.stage));
            }
            Some(partner)
        }
        (stage, Some(_)) => return Err(format!("first shader in pair must be vertex or mesh, got {stage:?}")),
        (HwStage::Vs | HwStage::Ms, None) => Some(host::stub_ps()),
        (HwStage::Ps, None) => Some(host::stub_vs(&shader)?),
        (HwStage::Cs, None) => None,
        (stage, None) => return Err(format!("cannot build a standalone PSO for {stage:?}")),
    };

    let host = warp::host();
    let mut validator = warp::validator();
    let start = Instant::now();
    validator.validate(&mut shader.dxil).map_err(|err| format!("DXIL validation: {err}"))?;
    if let Some(partner) = &mut partner {
        validator.validate(&mut partner.dxil).map_err(|err| format!("partner DXIL validation: {err}"))?;
    }
    let validation = start.elapsed();
    if shader.stage == HwStage::Ms && !warp::mesh_supported(&host.device) {
        return Err("WARP does not support mesh shaders; the mesh PSO was not tested".into());
    }
    let start = Instant::now();
    let pipeline = match shader.stage {
        HwStage::Cs => host.compute_pipeline(&shader),
        HwStage::Vs => host.pipeline(&shader, partner.as_ref().unwrap()),
        HwStage::Ms => host.mesh_pipeline(&shader, partner.as_ref().unwrap()),
        HwStage::Ps => host.pipeline(partner.as_ref().unwrap(), &shader),
        _ => unreachable!(),
    };
    let elapsed = start.elapsed();
    warp::device_ok(&host.device);
    warp::debug_errors(&host.device);
    pipeline.map_err(|err| format!("create D3D12 PSO: {err}"))?;
    let stage = match (shader.stage, pixel) {
        (HwStage::Ms, Some(_)) => "Ms+Ps".into(),
        (HwStage::Vs, Some(_)) => "Vs+Ps".into(),
        (stage, _) => format!("{stage:?}"),
    };
    Ok(Sample { stage, validation, pipeline: elapsed })
}

fn pairs(root: &Path, files: &BTreeMap<String, PathBuf>) -> Result<BTreeSet<(String, String)>, String> {
    let contents = match std::fs::read_to_string(root.join("pairs.txt")) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(err) => return Err(format!("read pairs.txt: {err}")),
    };
    let mut pairs = BTreeSet::new();
    for (index, line) in contents.lines().enumerate() {
        let line = line.split_once('#').map_or(line, |(before, _)| before);
        let mut parts = line.split_whitespace();
        if let Some(first) = parts.next() {
            let number = index + 1;
            let second = parts.next().ok_or_else(|| format!("pairs.txt:{number}: expected two filenames"))?;
            if parts.next().is_some() {
                return Err(format!("pairs.txt:{number}: expected two filenames"));
            }
            for name in [first, second] {
                if !files.contains_key(name) {
                    return Err(format!("pairs.txt:{number}: no corpus file {name:?}"));
                }
            }
            pairs.insert((first.into(), second.into()));
        }
    }
    Ok(pairs)
}

fn run_job(input: &Path, pixel: Option<&Path>, result: &Path) -> Result<Sample, String> {
    match warp::run_child_with(CASE, LIMIT, |command| {
        command.env(INPUT, input).env(RESULT, result).env_remove(PIXEL)
            .stdout(std::process::Stdio::null());
        if let Some(pixel) = pixel {
            command.env(PIXEL, pixel);
        }
    }) {
        warp::ChildResult::Exit(status) if status.success() => {
            let bytes = std::fs::read(result).map_err(|err| format!("read WARP worker result: {err}"))?;
            serde_json::from_slice::<Result<Sample, String>>(&bytes)
                .map_err(|err| format!("parse WARP worker result: {err}"))?
        }
        warp::ChildResult::Exit(status) => Err(format!("WARP worker exited with {status}; see child output")),
        warp::ChildResult::Timeout => Err(format!("WARP worker exceeded {LIMIT:?}")),
    }
}

fn report(stage: &str, samples: &[Sample]) {
    let stats = |mut times: Vec<Duration>| {
        let [p50, p95, max] = timing::percentiles(&mut times).map(|d| d.as_secs_f64() * 1000.);
        format!("{p50:.3}/{p95:.3}/{max:.3}")
    };
    let validation = stats(samples.iter().map(|s| s.validation).collect());
    let pipeline = stats(samples.iter().map(|s| s.pipeline).collect());
    println!("| {stage} | {} | {validation} | {pipeline} |", samples.len());
}

fn replay(root: &Path) -> Result<BTreeMap<String, Vec<Sample>>, String> {
    let files = corpus::files(root).map_err(|err| format!("read corpus: {err}"))?;
    let pairs = pairs(root, &files)?;
    if files.is_empty() {
        println!("WARP corpus replay skipped: no .cdxil files");
        return Ok(BTreeMap::new());
    }
    let scratch = corpus::Scratch::new().map_err(|err| format!("create WARP result directory: {err}"))?;
    let result = scratch.path().join("worker.json");
    let mut samples = BTreeMap::<String, Vec<Sample>>::new();
    let mut failures = Vec::new();
    let standalone = files.iter().map(|(name, path)| (format!("{name:?}"), path, None));
    let paired = pairs.iter().map(|(first, second)| {
        (format!("{first:?} + {second:?}"), &files[first], Some(files[second].as_path()))
    });
    for (label, input, pixel) in standalone.chain(paired) {
        match run_job(input, pixel, &result) {
            Ok(sample) => samples.entry(sample.stage.clone()).or_default().push(sample),
            Err(error) => failures.push(format!("{label}: {error}")),
        }
        if result.exists() {
            std::fs::remove_file(&result).map_err(|err| format!("remove WARP worker result: {err}"))?;
        }
    }
    println!("| Stage | Successful PSOs | Validation p50/p95/max ms | PSO p50/p95/max ms |");
    println!("| --- | ---: | ---: | ---: |");
    for (stage, samples) in &samples {
        report(stage, samples);
    }
    if !samples.is_empty() {
        let all: Vec<_> = samples.values().flatten().map(|s| Sample {
            stage: String::new(), validation: s.validation, pipeline: s.pipeline,
        }).collect();
        report("total", &all);
    }
    println!("WARP corpus: {} failed of {} jobs", failures.len(), files.len() + pairs.len());
    if failures.is_empty() { Ok(samples) } else { Err(failures.join("\n")) }
}

#[test]
fn warp_corpus_replay() {
    if std::env::var(warp::CHILD).as_deref() == Ok(CASE) {
        let input = PathBuf::from(std::env::var_os(INPUT).unwrap());
        let pixel = std::env::var_os(PIXEL).map(PathBuf::from);
        let result = PathBuf::from(std::env::var_os(RESULT).unwrap());
        let sample = compile(&input, pixel.as_deref());
        std::fs::write(result, serde_json::to_vec(&sample).unwrap()).unwrap();
    } else if let Some(root) = corpus::root() {
        replay(&root).unwrap_or_else(|err| panic!("{err}"));
    } else {
        println!("WARP corpus replay skipped: LARP_SHADER_CORPUS_DIR is unset or empty");
    }
}

#[test]
fn warp_corpus_replay_self_test() {
    let scratch = corpus::Scratch::new().unwrap();
    let root = scratch.path();
    for (name, bytes) in [("compute.cdxil", common::rtz()), ("mesh.cdxil", common::mesh()), ("pixel.cdxil", common::pixel())] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    std::fs::write(root.join("pairs.txt"), "# real pair\nmesh.cdxil pixel.cdxil\n").unwrap();
    let samples = replay(root).unwrap();
    assert_eq!(samples.keys().map(String::as_str).collect::<Vec<_>>(), ["Cs", "Ms", "Ms+Ps", "Ps"]);
    assert!(samples.values().all(|samples| samples.len() == 1));
    std::fs::write(root.join("pairs.txt"), "mesh.cdxil ../pixel.cdxil\n").unwrap();
    let files = corpus::files(root).unwrap();
    assert!(pairs(root, &files).unwrap_err().contains("no corpus file"));
}
