//! The part of the console's shipped DXIL that can be translated without its
//! GFX10 instructions. Read the LLVM records rather than giving the console
//! module to a PC driver: the layer owns the bindings, and neither a `dx.op`
//! name alone nor a structurally readable bitstream establishes that an
//! instruction can run here. The first form is a compute buffer-fill kernel:
//! integer address/value arithmetic and direct raw stores through one root
//! UAV, with no wave operations, shared memory, tables or heap handles.

use std::collections::HashMap;

use super::bitcode::{Attr, Bin, Term, V};
use super::shader::{Shader, USER_GROUP_BASE, USER_VIEW_BIAS};
use super::{HostShader, UserData};
use crate::bitread::{Entry, ReadError, Reader, Record};
use crate::native::StageIo;
use crate::{DxilProgram, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

#[cfg(test)]
mod tests;

/// A refusal to use shipped DXIL. The strings are fixed so a title run can
/// count them by cause without collecting one key per shader or intrinsic.
type Result<T> = std::result::Result<T, &'static str>;

const MODULE: u64 = 8;
const CONSTANTS: u64 = 11;
const FUNCTION: u64 = 12;
const SYMBOLS: u64 = 14;
const METADATA: u64 = 15;
const TYPES: u64 = 17;
const UNKNOWN: &str = "unsupported LLVM record or block";
const BINDING: &str = "unmatched or unsupported resource binding";
const VALUE: &str = "unsupported LLVM value or operand";

fn bad_bits(_: ReadError) -> &'static str {
    "malformed LLVM bitstream"
}

fn string(bytes: &[u64]) -> Result<String> {
    bytes
        .iter()
        .map(|&b| u8::try_from(b).map_err(|_| VALUE))
        .collect::<Result<Vec<_>>>()
        .and_then(|b| String::from_utf8(b).map_err(|_| VALUE))
}

/// The translation reads only records it knows how to number and interpret.
/// In particular, a module global or an unknown constant cannot be skipped:
/// both take value ids and would change what later call operands refer to.
#[derive(Default)]
struct Module {
    types: Vec<Option<u64>>,
    functions: Vec<bool>,
    symbols: HashMap<usize, String>,
    constants: Vec<Scalar>,
    local_constants: Vec<Scalar>,
    metadata: Vec<Record>,
    named: HashMap<String, usize>,
    body: Vec<Record>,
}

#[derive(Clone, Copy)]
enum Scalar {
    Int(u64, u64),
    Undef(Option<u64>),
    Aggregate([usize; 4]),
    Properties([usize; 2]),
}

fn records(r: &mut Reader<'_>) -> Result<Vec<Record>> {
    r.enter().map_err(bad_bits)?;
    let mut out = Vec::new();
    loop {
        match r.next().map_err(bad_bits)? {
            Entry::End => return Ok(out),
            Entry::Record(rec) if rec.blob.is_none() => out.push(rec),
            _ => return Err(UNKNOWN),
        }
    }
}

impl Module {
    fn read(bits: &[u8]) -> Result<Self> {
        // This is a first-use experiment for very small kernels. Bound the
        // work even when a title presents a large module of this stage.
        if bits.len() > 64 * 1024 {
            return Err("DXIL module too large for the compute subset");
        }
        let mut r = Reader::new(bits);
        let mut m = Self::default();
        let mut module = false;
        let mut relative = false;
        while !r.at_end() {
            match r.next().map_err(bad_bits)? {
                Entry::Block(0) => r.enter().map_err(bad_bits)?,
                Entry::Block(MODULE) if !module => {
                    module = true;
                    r.enter().map_err(bad_bits)?;
                    loop {
                        match r.next().map_err(bad_bits)? {
                            Entry::End => break,
                            Entry::Block(0) => r.enter().map_err(bad_bits)?,
                            // The declaration attributes affect LLVM's own
                            // passes, none of which we run on the source.
                            Entry::Block(9 | 10) => r.skip().map_err(bad_bits)?,
                            Entry::Block(TYPES) if m.types.is_empty() => {
                                m.read_types(records(&mut r)?)?
                            }
                            Entry::Block(CONSTANTS) => {
                                let mut ty = None;
                                for rec in records(&mut r)? {
                                    Self::constant(&m.types, &mut m.constants, &mut ty, rec)?;
                                }
                            }
                            Entry::Block(METADATA) => m.read_metadata(records(&mut r)?)?,
                            Entry::Block(SYMBOLS) if m.symbols.is_empty() => {
                                for rec in records(&mut r)? {
                                    let (id, name) = match (rec.code, rec.ops.as_slice()) {
                                        (1, [id, name @ ..]) | (3, [id, _, name @ ..])
                                            if !name.is_empty() =>
                                        {
                                            (*id, name)
                                        }
                                        _ => return Err(UNKNOWN),
                                    };
                                    if m.symbols.insert(id as usize, string(name)?).is_some() {
                                        return Err(VALUE);
                                    }
                                }
                            }
                            Entry::Block(FUNCTION) if m.body.is_empty() => {
                                r.enter().map_err(bad_bits)?;
                                loop {
                                    match r.next().map_err(bad_bits)? {
                                        Entry::End => break,
                                        Entry::Block(CONSTANTS)
                                            if m.body.len() <= 1
                                                && m.local_constants.is_empty() =>
                                        {
                                            let mut ty = None;
                                            for rec in records(&mut r)? {
                                                Self::constant(
                                                    &m.types,
                                                    &mut m.local_constants,
                                                    &mut ty,
                                                    rec,
                                                )?;
                                            }
                                        }
                                        Entry::Record(rec) if rec.blob.is_none() => {
                                            m.body.push(rec)
                                        }
                                        _ => return Err(UNKNOWN),
                                    }
                                }
                            }
                            Entry::Record(rec) if rec.blob.is_none() => {
                                match (rec.code, rec.ops.as_slice()) {
                                    (1, [1]) if !relative => relative = true,
                                    // Target triple, data layout, value symbol
                                    // table offset and source filename.
                                    (2 | 3 | 13 | 16, _) => {}
                                    (8, [ty, 0, proto @ (0 | 1), ..])
                                        if (*ty as usize) < m.types.len() =>
                                    {
                                        m.functions.push(*proto == 0);
                                    }
                                    _ => return Err(UNKNOWN),
                                }
                            }
                            _ => return Err(UNKNOWN),
                        }
                    }
                }
                _ => return Err(UNKNOWN),
            }
        }
        if !relative || m.body.is_empty() || m.functions.iter().filter(|&&b| b).count() != 1 {
            return Err("not a single-entry relative-id LLVM module");
        }
        Ok(m)
    }

    fn read_types(&mut self, records: Vec<Record>) -> Result<()> {
        let mut count = None;
        for rec in records {
            match (rec.code, rec.ops.as_slice()) {
                (1, [n]) if count.is_none() => count = Some(*n),
                (19, _) => {}
                (7, [width]) => self.types.push(Some(*width)),
                // Void, floats, pointer, array, metadata, structs and
                // function type. All still take a place in the type table.
                (2..=5 | 8 | 11 | 16 | 18 | 20 | 21, _) => self.types.push(None),
                _ => return Err(UNKNOWN),
            }
        }
        if count != Some(self.types.len() as u64) {
            return Err(VALUE);
        }
        Ok(())
    }

    fn constant(
        types: &[Option<u64>],
        out: &mut Vec<Scalar>,
        ty: &mut Option<usize>,
        rec: Record,
    ) -> Result<()> {
        if let (1, [index]) = (rec.code, rec.ops.as_slice()) {
            *ty = Some(*index as usize);
            return Ok(());
        }
        let width = *types.get(ty.ok_or(VALUE)?).ok_or(VALUE)?;
        out.push(match (rec.code, rec.ops.as_slice()) {
            (2, []) if width.is_some() => Scalar::Int(width.ok_or(VALUE)?, 0),
            (3, []) => Scalar::Undef(width),
            (4, [bits]) => {
                let width = width.filter(|&w| (1..=64).contains(&w)).ok_or(VALUE)?;
                let n = if bits & 1 == 0 {
                    bits >> 1
                } else {
                    (bits >> 1).wrapping_neg()
                };
                Scalar::Int(width, n & (u64::MAX >> (64 - width)))
            }
            (7, [a, b, c, d]) if width.is_none() => {
                Scalar::Aggregate([*a as usize, *b as usize, *c as usize, *d as usize])
            }
            (7, [a, b]) if width.is_none() => Scalar::Properties([*a as usize, *b as usize]),
            _ => return Err(UNKNOWN),
        });
        Ok(())
    }

    fn read_metadata(&mut self, records: Vec<Record>) -> Result<()> {
        let mut name = None;
        for rec in records {
            match (rec.code, rec.ops.as_slice()) {
                (1..=3, _) if name.is_none() => self.metadata.push(rec),
                (4, bytes) if name.is_none() => name = Some(string(bytes)?),
                (6, _) if name.is_none() => {}
                (10, [id]) => {
                    let key = name.take().ok_or(VALUE)?;
                    match key.as_str() {
                        "dx.entryPoints" | "dx.resources" | "dx.shaderModel" | "dx.version"
                        | "dx.valver" | "llvm.ident" => {}
                        _ => return Err("unsupported named DXIL metadata"),
                    }
                    if self
                        .named
                        .insert(key, (*id as usize).checked_add(1).ok_or(VALUE)?)
                        .is_some()
                    {
                        return Err(VALUE);
                    }
                }
                _ => return Err(UNKNOWN),
            }
        }
        if name.is_some() {
            return Err(VALUE);
        }
        Ok(())
    }

    fn md(&self, id: u64, code: u64) -> Result<&[u64]> {
        let at = (id as usize).checked_sub(1).ok_or(VALUE)?;
        self.metadata
            .get(at)
            .filter(|r| r.code == code)
            .map(|r| r.ops.as_slice())
            .ok_or(VALUE)
    }

    fn scalar(&self, id: usize) -> Result<Scalar> {
        self.constants
            .get(id.checked_sub(self.functions.len()).ok_or(VALUE)?)
            .copied()
            .ok_or(VALUE)
    }

    fn md_int(&self, id: u64, width: u64) -> Result<u64> {
        if let [ty, value] = self.md(id, 2)?
            && self.types.get(*ty as usize) == Some(&Some(width))
            && let Scalar::Int(w, n) = self.scalar(*value as usize)?
            && w == width
        {
            return Ok(n);
        }
        Err(VALUE)
    }

    fn named_node(&self, name: &str) -> Result<u64> {
        self.named
            .get(name)
            .map(|&id| id as u64)
            .ok_or("required DXIL metadata missing")
    }

    fn declarations(&self) -> Result<()> {
        for (id, &body) in self.functions.iter().enumerate() {
            let name = self.symbols.get(&id).ok_or(VALUE)?;
            if !body {
                match name.as_str() {
                    "dx.op.createHandle"
                    | "dx.op.createHandleFromBinding"
                    | "dx.op.annotateHandle"
                    | "dx.op.threadId.i32"
                    | "dx.op.groupId.i32"
                    | "dx.op.threadIdInGroup.i32"
                    | "dx.op.flattenedThreadIdInGroup.i32"
                    | "dx.op.rawBufferStore.i32" => {}
                    name if name.starts_with("dx.op.") => {
                        return Err("unsupported DXIL declaration");
                    }
                    _ => return Err("non-DXIL declaration (console or LLVM intrinsic)"),
                }
            }
        }
        Ok(())
    }

    fn interface(&self, program: &DxilProgram<'_>, threads: [u32; 3]) -> Result<(u64, u32)> {
        let [kind, major, minor] = self.md(self.named_node("dx.shaderModel")?, 3)? else {
            return Err(VALUE);
        };
        if string(self.md(*kind, 1)?)? != "cs"
            || self.md_int(*major, 32)? != u64::from(program.shader_model.0)
            || self.md_int(*minor, 32)? != u64::from(program.shader_model.1)
        {
            return Err("DXIL shader model disagrees with its header");
        }
        let [function, name, 0, resources, props] =
            self.md(self.named_node("dx.entryPoints")?, 3)?
        else {
            return Err("unsupported DXIL entry point");
        };
        let [_, entry] = self.md(*function, 2)? else {
            return Err(VALUE);
        };
        if self.functions.get(*entry as usize) != Some(&true)
            || self.symbols.get(&(*entry as usize)) != Some(&string(self.md(*name, 1)?)?)
        {
            return Err("unmatched DXIL entry point");
        }
        let mut group = None;
        let properties = self.md(*props, 3)?;
        if properties.len() % 2 != 0 {
            return Err(VALUE);
        }
        for pair in properties.chunks_exact(2) {
            match self.md_int(pair[0], 32)? {
                // Only raw/structured buffer use is described by this subset.
                0 if self.md_int(pair[1], 64)? & !super::shader::flags::RAW_BUFFERS == 0 => {}
                4 if group.is_none() => group = Some(self.md(pair[1], 3)?),
                _ => return Err("unsupported DXIL compute properties"),
            }
        }
        let Some([x, y, z]) = group else {
            return Err("missing DXIL thread-group size");
        };
        if [
            self.md_int(*x, 32)?,
            self.md_int(*y, 32)?,
            self.md_int(*z, 32)?,
        ] != threads.map(u64::from)
        {
            return Err("DXIL thread-group size disagrees with GFX10");
        }
        if self.named_node("dx.resources")? != *resources {
            return Err(BINDING);
        }
        let [0, uavs, 0, 0] = self.md(*resources, 3)? else {
            return Err(BINDING);
        };
        let [uav] = self.md(*uavs, 3)? else {
            return Err(BINDING);
        };
        let [
            id,
            _,
            _,
            space,
            reg,
            size,
            kind,
            coherent,
            counter,
            ordered,
            0,
        ] = self.md(*uav, 3)?
        else {
            return Err(BINDING);
        };
        if self.md_int(*space, 32)? != 0
            || self.md_int(*size, 32)? != 1
            || self.md_int(*kind, 32)? != 11
            || self.md_int(*coherent, 1)? != 0
            || self.md_int(*counter, 1)? != 0
            || self.md_int(*ordered, 1)? != 0
        {
            return Err(BINDING);
        }
        Ok((self.md_int(*id, 32)?, self.md_int(*reg, 32)? as u32))
    }
}

#[derive(Clone, Copy)]
enum Value {
    Function(usize),
    Scalar(Scalar),
    I32(V),
    Condition(V),
    BoundUav,
    RawUav,
}

impl Value {
    fn int(self, width: u64) -> Result<u64> {
        match self {
            Self::Scalar(Scalar::Int(w, n)) if w == width => Ok(n),
            _ => Err(VALUE),
        }
    }

    fn i32(self, s: &mut Shader) -> Result<V> {
        match self {
            Self::I32(v) => Ok(v),
            _ => Ok(s.m.i32(self.int(32)? as u32)),
        }
    }

    fn store_value(self, s: &mut Shader, used: bool) -> Result<V> {
        match self {
            Self::Scalar(Scalar::Undef(Some(32))) if !used => Ok(s.m.undef(s.t.i32)),
            _ => self.i32(s),
        }
    }
}

struct Lower<'a> {
    module: &'a Module,
    values: Vec<(Value, usize)>,
    s: Shader,
    threads: [u32; 3],
    binding: (u64, u32),
    slot: u8,
    blocks: Vec<usize>,
    reached: [bool; 16],
    at: usize,
    stored: bool,
    user_data: Vec<UserData>,
    user_row: Option<V>,
}

impl Lower<'_> {
    fn relative(&self, id: u64) -> Result<Value> {
        let index = self.values.len().checked_sub(id as usize).ok_or(VALUE)?;
        match self.values.get(index) {
            // Module values and entry instructions dominate every block; any
            // other definition must be in the same block as its use.
            Some(&(v, block)) if block == 0 || block == self.at => Ok(v),
            _ => Err(VALUE),
        }
    }

    fn absolute_constant(&self, id: usize, width: u64) -> Result<u64> {
        match self.values.get(id) {
            Some(&(v, _)) => v.int(width),
            None => Err(VALUE),
        }
    }

    fn block(&self) -> usize {
        self.blocks[self.at]
    }

    /// The host supplies the dispatch base and the root view's byte bias in
    /// one constant-buffer row. Read it in the entry so a value used by stores
    /// on different paths needs only one load.
    fn user_word(&mut self, kind: u32, slot: u8) -> V {
        let root = RootType::Other(kind);
        let index = if let Some(word) = self
            .user_data
            .iter()
            .find(|u| u.root == root && u.slot == slot)
        {
            word.index
        } else {
            let index = self.user_data.len() as u32;
            self.user_data.push(UserData {
                index,
                slot,
                root,
                dword: 0,
            });
            self.s.user_data = index + 1;
            index
        };
        let entry = self.s.entry;
        let row = match self.user_row {
            Some(row) => row,
            None => {
                let h = self.s.user_data_handle();
                let zero = self.s.m.i32(0);
                let row = self.s.op(
                    entry,
                    "cbufferLoadLegacy.i32",
                    Attr::ReadOnly,
                    self.s.t.cbuf_ret,
                    59,
                    &[h, zero],
                );
                self.user_row = Some(row);
                row
            }
        };
        self.s.m.extract(entry, row, index)
    }

    fn forward(&mut self, target: u64) -> Result<usize> {
        let target = target as usize;
        let block = self
            .blocks
            .get(target)
            .copied()
            .filter(|_| target > self.at)
            .ok_or("unsupported DXIL branch (not forward)")?;
        self.reached[target] = true;
        Ok(block)
    }

    fn lower(&mut self) -> Result<()> {
        let Some((first, body)) = self.module.body.split_first() else {
            return Err(VALUE);
        };
        let (1, [blocks @ 1..=16]) = (first.code, first.ops.as_slice()) else {
            return Err("unsupported DXIL control flow");
        };
        self.blocks.push(self.s.entry);
        self.blocks
            .extend((1..*blocks).map(|_| self.s.m.new_block()));
        self.values
            .extend((0..self.module.functions.len()).map(|i| (Value::Function(i), 0)));
        self.values.extend(
            self.module
                .constants
                .iter()
                .chain(&self.module.local_constants)
                .map(|&c| (Value::Scalar(c), 0)),
        );

        for rec in body {
            if self.at >= self.blocks.len() || !self.reached[self.at] {
                return Err(VALUE);
            }
            let b = self.block();
            let value = match (rec.code, rec.ops.as_slice()) {
                (2, [a, c, opcode] | [a, c, opcode, 0..=3]) => {
                    let op = match opcode {
                        0 => Bin::Add,
                        1 => Bin::Sub,
                        2 => Bin::Mul,
                        7 => Bin::Shl,
                        8 => Bin::LShr,
                        9 => Bin::AShr,
                        10 => Bin::And,
                        11 => Bin::Or,
                        12 => Bin::Xor,
                        _ => return Err("unsupported DXIL integer binary operation"),
                    };
                    let a = self.relative(*a)?.i32(&mut self.s)?;
                    let c = self.relative(*c)?.i32(&mut self.s)?;
                    Some(Value::I32(self.s.m.bin(b, op, a, c)))
                }
                (28, [a, c, pred @ 32..=41]) => {
                    let a = self.relative(*a)?.i32(&mut self.s)?;
                    let c = self.relative(*c)?.i32(&mut self.s)?;
                    Some(Value::Condition(self.s.m.cmp(b, *pred as u8, a, c)))
                }
                (34, [_, 0, callee, args @ ..] | [_, 32768, _, callee, args @ ..]) => {
                    self.call(*callee, args)?
                }
                (10, []) => {
                    self.s.m.terminate(b, Term::Ret);
                    self.at += 1;
                    None
                }
                (11, [target]) => {
                    let target = self.forward(*target)?;
                    self.s.m.terminate(b, Term::Br(target));
                    self.at += 1;
                    None
                }
                (11, [yes, no, cond]) => {
                    let Value::Condition(c) = self.relative(*cond)? else {
                        return Err(VALUE);
                    };
                    let (yes, no) = (self.forward(*yes)?, self.forward(*no)?);
                    self.s.m.terminate(b, Term::CondBr(c, yes, no));
                    self.at += 1;
                    None
                }
                _ => return Err(UNKNOWN),
            };
            if let Some(v) = value {
                self.values.push((v, self.at));
            }
        }
        if self.at != self.blocks.len() || !self.stored {
            return Err("not a complete DXIL buffer store kernel");
        }
        Ok(())
    }

    fn call(&mut self, callee: u64, args: &[u64]) -> Result<Option<Value>> {
        let Value::Function(f) = self.relative(callee)? else {
            return Err(VALUE);
        };
        if self.module.functions[f] {
            return Err("unsupported DXIL call to a function body");
        }
        let name = self.module.symbols.get(&f).ok_or(VALUE)?.as_str();
        let Some((opcode, args)) = args.split_first() else {
            return Err(VALUE);
        };
        let opcode = self.relative(*opcode)?.int(32)?;
        let args = args
            .iter()
            .map(|&v| self.relative(v))
            .collect::<Result<Vec<_>>>()?;
        let b = self.block();
        let value = match (name, opcode, args.as_slice()) {
            ("dx.op.createHandle", 57, [class, id, index, nonuniform])
                if class.int(8)? == 1
                    && id.int(32)? == self.binding.0
                    && index.int(32)? == u64::from(self.binding.1)
                    && nonuniform.int(1)? == 0 =>
            {
                Value::RawUav
            }
            (
                "dx.op.createHandleFromBinding",
                217,
                [
                    Value::Scalar(Scalar::Aggregate([lo, hi, space, class])),
                    index,
                    nonuniform,
                ],
            ) if self.absolute_constant(*lo, 32)? == u64::from(self.binding.1)
                && self.absolute_constant(*hi, 32)? == u64::from(self.binding.1)
                && self.absolute_constant(*space, 32)? == 0
                && self.absolute_constant(*class, 8)? == 1
                && index.int(32)? == u64::from(self.binding.1)
                && nonuniform.int(1)? == 0 =>
            {
                Value::BoundUav
            }
            (
                "dx.op.annotateHandle",
                216,
                [
                    Value::BoundUav,
                    Value::Scalar(Scalar::Properties([kind, extra])),
                ],
            ) if self.absolute_constant(*kind, 32)? == 11 | 0x1000
                && self.absolute_constant(*extra, 32)? == 0 =>
            {
                Value::RawUav
            }
            ("dx.op.threadId.i32", 93, [c])
            | ("dx.op.groupId.i32", 94, [c])
            | ("dx.op.threadIdInGroup.i32", 95, [c]) => {
                let component = c.int(32)?;
                if component > 2 || (opcode != 95 && component != 0) {
                    return Err("unsupported DXIL dispatch ID component");
                }
                let c = self.s.m.i32(component as u32);
                let v = self.s.op(
                    b,
                    name.strip_prefix("dx.op.").ok_or(VALUE)?,
                    Attr::ReadNone,
                    self.s.t.i32,
                    opcode as u32,
                    &[c],
                );
                if opcode == 95 {
                    Value::I32(v)
                } else {
                    // Direct and indirect dispatches of more than the host's X
                    // limit may be split. SV_DispatchThreadID advances by the
                    // number of skipped groups times the group's X width.
                    let mut base = self.user_word(USER_GROUP_BASE, 0);
                    if opcode == 93 {
                        let x = self.s.m.i32(self.threads[0]);
                        base = self.s.m.bin(b, Bin::Mul, base, x);
                    }
                    Value::I32(self.s.m.bin(b, Bin::Add, v, base))
                }
            }
            ("dx.op.flattenedThreadIdInGroup.i32", 96, []) => Value::I32(self.s.op(
                b,
                "flattenedThreadIdInGroup.i32",
                Attr::ReadNone,
                self.s.t.i32,
                96,
                &[],
            )),
            (
                "dx.op.rawBufferStore.i32",
                140,
                [
                    Value::RawUav,
                    offset,
                    Value::Scalar(Scalar::Undef(Some(32))),
                    a,
                    c,
                    d,
                    e,
                    mask,
                    align,
                ],
            ) => {
                let mask = mask.int(8)?;
                if !matches!(mask, 1 | 3 | 7 | 15) || align.int(32)? != 4 {
                    return Err("unsupported DXIL raw store mask or alignment");
                }
                let offset = offset.i32(&mut self.s)?;
                // The raw UAV starts at the preceding 16-byte boundary of
                // the host copy. Apply the same bind-time remainder as the
                // GFX10 path, before the raw-access clamp in Shader::op.
                let bias = self.user_word(USER_VIEW_BIAS, self.slot);
                let offset = self.s.m.bin(b, Bin::Add, offset, bias);
                let h = self.s.root_uav_handle(self.slot);
                let mut args = vec![h, offset, self.s.m.undef(self.s.t.i32)];
                for (i, v) in [a, c, d, e].into_iter().enumerate() {
                    args.push(v.store_value(&mut self.s, mask & (1 << i) != 0)?);
                }
                args.extend([self.s.m.i8(mask as u8), self.s.m.i32(4)]);
                self.s.op(
                    b,
                    "rawBufferStore.i32",
                    Attr::NoUnwind,
                    self.s.t.void,
                    140,
                    &args,
                );
                self.stored = true;
                return Ok(None);
            }
            (
                "dx.op.createHandle" | "dx.op.createHandleFromBinding" | "dx.op.annotateHandle",
                _,
                _,
            ) => return Err(BINDING),
            _ if name.starts_with("dx.op.") => return Err("unsupported DXIL operation"),
            _ => return Err("non-DXIL declaration (console or LLVM intrinsic)"),
        };
        Ok(Some(value))
    }
}

/// Tries the shipped compute DXIL of a title container. The native layout
/// identifies the title's root parameter; DXIL's resource id identifies a
/// declaration, not a root slot. We require both GFX10 resource tables to
/// agree on the only binding before remapping it to the layer's bounded
/// raw UAV at `u<slot>, space1`. The usual pipeline and draw code then
/// serialize the root signature and bind the buffer's host copy.
pub fn translate(bytes: &[u8], programs: &[NativeProgram]) -> Result<HostShader> {
    use crate::{Container, FourCC};
    let c = Container::parse(bytes).map_err(|_| "malformed shader container")?;
    let part = c.part(FourCC::DXIL).ok_or("missing DXIL part")?;
    let dxil = DxilProgram::parse(part.data).map_err(|_| "malformed DXIL program")?;
    if dxil.kind != ShaderKind::Compute || !matches!(dxil.shader_model, (6, 2..=6)) {
        return Err("not compute shader model 6.2–6.6");
    }
    let translated = translate_program(&dxil, programs)?;
    if super::rules_for(bytes) != super::by_hash::NO_RULES {
        return Err("program has GFX10 translation rules");
    }
    Ok(translated)
}

fn translate_program(dxil: &DxilProgram<'_>, programs: &[NativeProgram]) -> Result<HostShader> {
    let [p] = programs else {
        return Err("not a single native compute program");
    };
    let StageIo::Cs(io) = p.io else {
        return Err("not a single native compute program");
    };
    if p.stage != HwStage::Cs || crate::spill::is_spilled(p) {
        return Err("unsupported native compute layout");
    }
    let [x, 1, 1] = io.threads else {
        return Err("not a one-dimensional compute group");
    };
    if !(1..=1024).contains(&x) {
        return Err("unsupported native compute group size");
    }

    let module = Module::read(dxil.bitcode)?;
    module.declarations()?;
    let binding = module.interface(dxil, io.threads)?;
    let [used] = p.used.as_slice() else {
        return Err(BINDING);
    };
    let [root] = p.layout.as_slice() else {
        return Err(BINDING);
    };
    if used.kind != ResourceType::Uav
        || used.root != RootType::Descriptor
        || used.lower_bound != binding.1
        || used.table_offset_dwords != 0
        || root.root != RootType::Descriptor
        || root.base_register != binding.1
        || root.table_offset_dwords != 0
        || root.sgprs != 2
        || root.slot != used.slot
        || root.user_data != used.user_data
        || root.slot >= 64
    {
        return Err(BINDING);
    }
    let mut lower = Lower {
        module: &module,
        values: Vec::new(),
        s: Shader::new(false),
        threads: io.threads,
        binding,
        slot: root.slot,
        blocks: Vec::new(),
        at: 0,
        stored: false,
        user_data: Vec::new(),
        user_row: None,
        reached: std::array::from_fn(|i| i == 0),
    };
    lower.s.threads = Some(io.threads);
    lower.lower()?;
    Ok(HostShader {
        stage: HwStage::Cs,
        dxil: lower.s.finish(),
        user_data: lower.user_data,
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: vec![root.slot],
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        wave64: super::Wave64Cost::default(),
        memory_sites: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
    })
}
