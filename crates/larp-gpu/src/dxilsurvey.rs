//! What the DXIL the console's compiler wrote beside each shader calls: the
//! survey for translating shaders from that DXIL instead of from their
//! GFX10 code (`larp_shader`'s `emit` translates the GFX10 code, since the
//! DXIL "may use console-only intrinsics"; how many do was not known).
//!
//! Each container the title hands over is read once, when the shader table
//! first sees it ([`seen`]): its `DXIL` part's module, for the functions it
//! declares (`larp_shader::DxilProgram::functions`). Counted:
//! shaders by stage and by shader model, the declarations by how many
//! shaders make them (DXIL's operations by class, `dx.op.<class>`, every
//! other name whole, with the first shaders that make it), and the shaders
//! whose declarations are DXIL's operations alone. The line ([`report`]) is
//! written at most once a minute while the counts move, at the level a
//! release build logs. `LARP_DXIL_SURVEY=0`: nothing is read.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Survey {
    shaders: u64,
    /// Containers with no `DXIL` part, or one that could not be read: by why.
    unread: HashMap<String, (u64, Vec<String>)>,
    bitcode_ranges: HashMap<&'static str, u64>,
    magic_shifts: HashMap<Option<i64>, u64>,
    magic_absent: u64,
    xdat_kinds: HashMap<u32, u64>,
    by_stage: HashMap<&'static str, u64>,
    by_model: HashMap<(u8, u8), u64>,
    /// Shaders whose prefix carries the console's `XDAT` table.
    xdat: u64,
    /// Declarations by name (DXIL's operations by class): shaders, and the
    /// hashes of the first few.
    names: HashMap<String, (u64, Vec<String>)>,
    /// Shaders that declare nothing but DXIL's operations.
    only_ops: u64,
    /// GFX10 programs by stage and wave size (true: 64 lanes), and of the
    /// wave-64 ones, those whose code reads other lanes as the console's
    /// lanes (`larp_shader::emit::lane_reads`: a quad's pixels, implicit
    /// derivatives in compute, `ds_bpermute_b32` in a wave of 64), with the
    /// first few hashes: the host's waves are 32 lanes, so those are the
    /// programs whose wave of 64 the translation must keep whole.
    waves: HashMap<(&'static str, bool), u64>,
    lane_bound: u64,
    lane_bound_examples: Vec<String>,
    /// Wave-64 compute programs translated (or taken from the cache), each hash once: by the
    /// form their lowering took for the host's waves, with the group barriers it added
    /// (`larp_shader::emit::Wave64Cost`), and the programs with the most of them.
    translated: std::collections::HashSet<String>,
    forms: HashMap<&'static str, (u64, u64)>,
    most_barriers: Vec<(u32, String)>,
    /// Shaders since the last line, and when it was written.
    since: u64,
    written: Option<Instant>,
}

static SURVEY: Mutex<Option<Survey>> = Mutex::new(None);

/// Hashes kept per name.
const EXAMPLES: usize = 4;

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_DXIL_SURVEY").is_none_or(|v| v != "0"))
}

/// The name a declaration is counted by: `dx.op.<class>` for DXIL's
/// operations (their names add the overload's type), else the name.
fn counted(name: &str) -> String {
    match name.strip_prefix("dx.op.") {
        Some(rest) => format!("dx.op.{}", rest.split('.').next().unwrap_or(rest)),
        None => name.to_owned(),
    }
}

/// The shader table saw container `bytes` (of `stage`, hash `hash`) for the
/// first time.
pub(crate) fn seen(stage: &'static str, hash: &str, bytes: &[u8]) {
    if !on() {
        return;
    }
    use larp_shader::{Container, DxilLayout, DxilProgram, FourCC, ShaderError};
    // The GFX10 programs' wave sizes; for one of 64 lanes, whether its code
    // reads other lanes (a build of the program, only for those).
    let waves: Vec<(&'static str, bool)> = Container::parse(bytes)
        .ok()
        .and_then(|c| larp_shader::native_programs(c.part(FourCC::DXIL)?.data).ok())
        .map(|programs| programs.iter().map(|p| (stage_name(p.stage), p.wave64)).collect())
        .unwrap_or_default();
    let lane_bound = waves.iter().any(|w| w.1) && larp_shader::emit::lane_reads(bytes).iter().any(|&n| n > 0);
    let mut layout = None;
    let mut failed_probe = None;
    let read = (|| {
        let c = Container::parse(bytes).map_err(|e| (format!("container: {e}"), None))?;
        let part = c.part(FourCC::DXIL).ok_or_else(|| ("no DXIL part".to_owned(), None))?;
        let probe = layout.insert(DxilLayout::inspect(part.data));
        let program = DxilProgram::parse(part.data).map_err(|e| {
            failed_probe = Some(probe.first_llvm_magic());
            (format!("program: {e}"), None)
        })?;
        let functions = program.functions().map_err(|e| match e {
            ShaderError::DxilAbbreviation { .. } => ("bitcode: an abbreviation not defined".to_owned(), Some(e.to_string())),
            _ => (format!("bitcode: {e}"), None),
        })?;
        Ok::<_, (String, Option<String>)>((program.shader_model, functions))
    })();
    let mut guard = SURVEY.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(Survey::default);
    s.shaders += 1;
    s.since += 1;
    *s.by_stage.entry(stage).or_default() += 1;
    for w in waves {
        *s.waves.entry(w).or_default() += 1;
    }
    if lane_bound {
        s.lane_bound += 1;
        if s.lane_bound_examples.len() < 8 {
            s.lane_bound_examples.push(hash.to_owned());
        }
    }
    if let Some(probe) = &layout {
        s.xdat += u64::from(probe.xdat);
        for kind in probe.xdat_kinds() {
            *s.xdat_kinds.entry(kind).or_default() += 1;
        }
        if let Some(found) = failed_probe {
            *s.bitcode_ranges.entry(probe.bitcode_range()).or_default() += 1;
            match found {
                Some(at) => *s.magic_shifts.entry(probe.llvm_magic_shift(at)).or_default() += 1,
                None => s.magic_absent += 1,
            }
        }
    }
    let (model, functions) = match read {
        Ok(r) => r,
        Err((why, example)) => {
            let (count, examples) = s.unread.entry(why).or_default();
            *count += 1;
            if examples.len() < EXAMPLES {
                if let (Some(probe), Some(found)) = (&layout, failed_probe) {
                    examples.push(format!("{hash}: DXIL {}", probe.describe(found)));
                } else if let Some(example) = example {
                    examples.push(format!("{hash}: {example}"));
                }
            }
            return;
        }
    };
    *s.by_model.entry(model).or_default() += 1;
    let mut names: Vec<String> = functions.iter().filter(|f| !f.body).map(|f| counted(&f.name)).collect();
    names.sort_unstable();
    names.dedup();
    if names.iter().all(|n| n.starts_with("dx.op.")) {
        s.only_ops += 1;
    }
    for name in names {
        let entry = s.names.entry(name).or_default();
        entry.0 += 1;
        if entry.1.len() < EXAMPLES {
            entry.1.push(hash.to_owned());
        }
    }
}

/// Program `hash` was translated (or taken from the cache) to `host`.
pub(crate) fn translated(hash: &str, host: &larp_shader::emit::HostShader) {
    let w = host.wave64;
    if !on() || w.form == larp_shader::emit::Wave64Form::None {
        return;
    }
    let mut guard = SURVEY.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(Survey::default);
    if !s.translated.insert(hash.to_owned()) {
        return;
    }
    s.since += 1;
    let f = s.forms.entry(w.form.name()).or_default();
    f.0 += 1;
    f.1 += u64::from(w.barriers);
    if w.barriers > 0 {
        s.most_barriers.push((w.barriers, hash.to_owned()));
        s.most_barriers.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        s.most_barriers.truncate(8);
    }
}

/// A GFX10 program's stage, in a word.
fn stage_name(stage: larp_shader::HwStage) -> &'static str {
    use larp_shader::HwStage;
    match stage {
        HwStage::Ps => "pixel",
        HwStage::Vs => "vertex",
        HwStage::Cs => "compute",
        HwStage::Ms => "mesh",
        _ => "other",
    }
}

/// Writes the survey's line if shaders were read since the last one and a
/// minute has passed (called with the frame line).
pub(crate) fn report() {
    const EVERY: Duration = Duration::from_secs(60);
    let mut guard = SURVEY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = guard.as_mut() else { return };
    if s.since == 0 || s.written.is_some_and(|t| t.elapsed() < EVERY) {
        return;
    }
    s.since = 0;
    s.written = Some(Instant::now());
    let sorted = |m: Vec<(String, u64)>| {
        let mut m = m;
        m.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        m.into_iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")
    };
    let stages = sorted(s.by_stage.iter().map(|(k, &n)| ((*k).to_owned(), n)).collect());
    let models = sorted(s.by_model.iter().map(|(&(a, b), &n)| (format!("{a}.{b}"), n)).collect());
    let unread = sorted(s.unread.iter().map(|(k, (n, _))| (k.clone(), *n)).collect());
    let waves = sorted(
        s.waves.iter().map(|(&(stage, wide), &n)| (format!("{stage} wave{}", if wide { 64 } else { 32 }), n)).collect(),
    );
    let mut forms: Vec<(&str, u64, u64)> = s.forms.iter().map(|(&k, &(n, b))| (k, n, b)).collect();
    forms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let forms: Vec<String> = forms.into_iter().map(|(k, n, b)| format!("{k} {n} ({b} layer barriers)")).collect();
    let most: Vec<String> = s.most_barriers.iter().map(|(b, h)| format!("{h} {b}")).collect();
    let mut ops: Vec<(String, u64)> = Vec::new();
    let mut other: Vec<(String, u64, String)> = Vec::new();
    for (name, (n, examples)) in &s.names {
        if name.starts_with("dx.op.") {
            ops.push((name["dx.op.".len()..].to_owned(), *n));
        } else {
            other.push((name.clone(), *n, examples.join(" ")));
        }
    }
    other.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let other: Vec<String> = other.into_iter().map(|(k, n, e)| format!("{k} {n} (e.g. {e})")).collect();
    tracing::info!(
        "DXIL survey: {} shaders read ({stages}); shader models: {models}; with the console's XDAT table: {}; not \
         read: {}; GFX10 programs by wave size: {waves}; wave-64 programs that read other lanes as the console's: {} \
         (e.g. {}); wave-64 compute programs translated, by how they run in the host's waves: {} (most \
         layer barriers: {}); declaring DXIL's operations alone: {}; declarations other than DXIL's operations, by shaders: {}; \
         DXIL's operations by class, by shaders: {}",
        s.shaders,
        s.xdat,
        if unread.is_empty() { "none".to_owned() } else { unread },
        s.lane_bound,
        s.lane_bound_examples.join(" "),
        if forms.is_empty() { "none".to_owned() } else { forms.join(", ") },
        if most.is_empty() { "none".to_owned() } else { most.join(" ") },
        s.only_ops,
        if other.is_empty() { "none".to_owned() } else { other.join("; ") },
        sorted(ops),
    );
    if !s.unread.is_empty() || !s.xdat_kinds.is_empty() {
        let ranges = sorted(s.bitcode_ranges.iter().map(|(&range, &n)| (range.to_owned(), n)).collect());
        let mut shifts: Vec<_> = s.magic_shifts.iter().map(|(&shift, &n)| {
            (shift.map_or_else(|| "no declared start".to_owned(), |d| format!("{d:+} B")), n)
        }).collect();
        shifts.push(("not in part".to_owned(), s.magic_absent));
        let shifts = sorted(shifts);
        let kinds = sorted(s.xdat_kinds.iter().map(|(&kind, &n)| (format!("{kind:#04x}"), n)).collect());
        let mut examples: Vec<_> = s.unread.values().flat_map(|(_, examples)| examples).map(String::as_str).collect();
        examples.sort_unstable();
        tracing::info!(
            "DXIL survey diagnostics: XDAT entries by kind: {kinds}; unread program bitcode range: {ranges}; \
             first LLVM magic minus declared start: {shifts}; examples: {}",
            examples.join("; "),
        );
    }
}
