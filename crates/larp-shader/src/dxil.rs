//! The DXIL program inside a container's `DXIL` (or `STAT`) part.
//!
//! ```text
//! 0x00  program version u32   (kind << 16 | major << 4 | minor)
//! 0x04  size in dwords u32
//! 0x08  "DXIL"                <- bitcode offset is relative to here
//! 0x0C  dxil version u32
//! 0x10  bitcode offset u32    (16 in standard PC DXIL)
//! 0x14  bitcode size u32
//! ```

use crate::ShaderError;
use crate::dxbc::u32_at;

const LLVM_BITCODE_MAGIC: [u8; 4] = [0x42, 0x43, 0xC0, 0xDE];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKind {
    Pixel,
    Vertex,
    Geometry,
    Hull,
    Domain,
    Compute,
    Library,
    RayGeneration,
    Intersection,
    AnyHit,
    ClosestHit,
    Miss,
    Callable,
    Mesh,
    Amplification,
    Node,
    Unknown(u16),
}

impl ShaderKind {
    fn from_raw(v: u16) -> Self {
        use ShaderKind::*;
        match v {
            0 => Pixel,
            1 => Vertex,
            2 => Geometry,
            3 => Hull,
            4 => Domain,
            5 => Compute,
            6 => Library,
            7 => RayGeneration,
            8 => Intersection,
            9 => AnyHit,
            10 => ClosestHit,
            11 => Miss,
            12 => Callable,
            13 => Mesh,
            14 => Amplification,
            15 => Node,
            other => Unknown(other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DxilProgram<'a> {
    pub kind: ShaderKind,
    pub shader_model: (u8, u8),
    pub dxil_version: u32,
    /// LLVM bitcode (starts with `BC C0 DE`).
    pub bitcode: &'a [u8],
    /// Bytes between the bitcode header and the bitcode. Empty on PC.
    pub prefix: &'a [u8],
    /// Bytes after the bitcode, up to the program size. Empty on PC.
    pub trailer: &'a [u8],
}

/// Xbox additions recognised around the bitcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XboxExtras {
    /// The prefix starts with an `XDAT` table.
    pub xdat: bool,
    /// The trailer contains an `xbop` blob (compiler options).
    pub xbop: bool,
}

impl<'a> DxilProgram<'a> {
    pub fn parse(part: &'a [u8]) -> Result<Self, ShaderError> {
        let version = u32_at(part, 0)?;
        let size = (u32_at(part, 4)? as usize)
            .checked_mul(4)
            .filter(|&s| s <= part.len() && s >= 24)
            .ok_or(ShaderError::Malformed(
                "program size disagrees with part size",
            ))?;
        let part = &part[..size];
        if part.get(8..12) != Some(b"DXIL") {
            return Err(ShaderError::Malformed("missing DXIL magic"));
        }
        let dxil_version = u32_at(part, 12)?;
        let offset = u32_at(part, 16)?;
        let len = u32_at(part, 20)? as usize;
        let start = 8 + offset as usize;
        let bitcode = part
            .get(start..start + len)
            .ok_or(ShaderError::Malformed("bitcode out of bounds"))?;
        if bitcode.get(0..4) != Some(&LLVM_BITCODE_MAGIC) {
            return Err(ShaderError::Malformed("bitcode lacks LLVM magic"));
        }
        let prefix = part
            .get(24..start)
            .ok_or(ShaderError::Malformed("bitcode offset too small"))?;
        Ok(DxilProgram {
            kind: ShaderKind::from_raw((version >> 16) as u16),
            shader_model: (((version >> 4) & 0xF) as u8, (version & 0xF) as u8),
            dxil_version,
            bitcode,
            prefix,
            trailer: &part[start + len..],
        })
    }

    /// True for a program laid out exactly like PC DXIL.
    pub fn is_standard_layout(&self) -> bool {
        self.prefix.is_empty() && self.trailer.is_empty()
    }

    pub fn xbox_extras(&self) -> XboxExtras {
        XboxExtras {
            xdat: self.prefix.starts_with(b"XDAT"),
            xbop: self.trailer.windows(4).any(|w| w == b"xbop"),
        }
    }
}

/// A function the bitcode's module names: its name, and whether the module
/// gives its body (else it is a declaration: an intrinsic the compiler
/// calls, `dx.op.*` and the like).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub name: String,
    pub body: bool,
}

impl DxilProgram<'_> {
    /// The functions the module names, in the order it declares them.
    ///
    /// The console's compiler writes the DXIL of each shader beside its
    /// GFX10 code; what of it a PC driver could take as it is turns first on
    /// what it calls, and a declared function's name says that (`dx.op.`
    /// and the operation's class for DXIL's operations; anything else is an
    /// LLVM intrinsic or the console's own). Read from the module block's
    /// global variables and functions, which number the module's values
    /// in that order, and its value symbol table, which names them; other
    /// blocks (function bodies, constants, metadata) are stepped over.
    pub fn functions(&self) -> Result<Vec<Declared>, ShaderError> {
        use crate::bitread::{Entry, ReadError, Reader};
        const MODULE_BLOCK: u64 = 8;
        const VALUE_SYMTAB_BLOCK: u64 = 14;
        const GLOBALVAR: u64 = 7;
        const FUNCTION: u64 = 8;
        const ALIAS: u64 = 9;
        const VST_ENTRY: u64 = 1;
        let bad = |e: ReadError| match e {
            ReadError::Truncated => ShaderError::Malformed("bitcode cut short"),
            ReadError::Malformed(why) => ShaderError::Malformed(why),
        };
        let mut r = Reader::new(self.bitcode);
        // Per module value: Some(has a body) for a function, None otherwise.
        let mut values: Vec<Option<bool>> = Vec::new();
        let mut names: Vec<(u64, String)> = Vec::new();
        let mut found_module = false;
        while !r.at_end() {
            match r.next().map_err(bad)? {
                Entry::Block(MODULE_BLOCK) if !found_module => {
                    found_module = true;
                    r.enter().map_err(bad)?;
                    loop {
                        match r.next().map_err(bad)? {
                            Entry::End => break,
                            Entry::Block(VALUE_SYMTAB_BLOCK) => {
                                r.enter().map_err(bad)?;
                                loop {
                                    match r.next().map_err(bad)? {
                                        Entry::End => break,
                                        Entry::Block(_) => r.skip().map_err(bad)?,
                                        Entry::Record(rec) if rec.code == VST_ENTRY && !rec.ops.is_empty() => {
                                            let name: String =
                                                rec.ops[1..].iter().map(|&c| char::from(c as u8)).collect();
                                            names.push((rec.ops[0], name));
                                        }
                                        Entry::Record(_) => {}
                                    }
                                }
                            }
                            Entry::Block(_) => r.skip().map_err(bad)?,
                            Entry::Record(rec) => match rec.code {
                                GLOBALVAR | ALIAS => values.push(None),
                                FUNCTION => values.push(Some(rec.ops.get(2).is_some_and(|&proto| proto == 0))),
                                _ => {}
                            },
                        }
                    }
                }
                Entry::Block(_) => r.skip().map_err(bad)?,
                Entry::End | Entry::Record(_) => {}
            }
        }
        if !found_module {
            return Err(ShaderError::Malformed("bitcode with no module"));
        }
        let mut out: Vec<(u64, Declared)> = names
            .into_iter()
            .filter_map(|(id, name)| {
                let body = (*values.get(id as usize)?)?;
                Some((id, Declared { name, body }))
            })
            .collect();
        out.sort_by_key(|(id, _)| *id);
        Ok(out.into_iter().map(|(_, d)| d).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Module, Term};

    /// A DXIL part around `bitcode`, as the console lays one out (with an
    /// empty prefix and trailer).
    fn part(bitcode: &[u8]) -> Vec<u8> {
        let mut p = Vec::new();
        let size = (24 + bitcode.len()).next_multiple_of(4);
        p.extend_from_slice(&(0x0006_0066u32).to_le_bytes());
        p.extend_from_slice(&((size / 4) as u32).to_le_bytes());
        p.extend_from_slice(b"DXIL");
        p.extend_from_slice(&0x0106u32.to_le_bytes());
        p.extend_from_slice(&16u32.to_le_bytes());
        p.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
        p.extend_from_slice(bitcode);
        p.resize(size, 0);
        p
    }

    #[test]
    fn names_the_functions_of_a_module_this_crate_writes() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let f32t = m.float();
        let i8t = m.int(8);
        let main_ty = m.func_ty(void, vec![]);
        let main = m.function("main", main_ty, None, true);
        let load_ty = m.func_ty(f32t, vec![i32t, i32t, i32t, i8t, i32t]);
        let load = m.function("dx.op.loadInput.f32", load_ty, None, false);
        let store_ty = m.func_ty(void, vec![i32t, i32t, i32t, i8t, f32t]);
        let store = m.function("dx.op.storeOutput.f32", store_ty, None, false);
        let entry = m.new_block();
        let (k4, k0, z8) = (m.i32(4), m.i32(0), m.i8(0));
        let x = m.call(entry, load, vec![k4, k0, k0, z8, k0]);
        let k5 = m.i32(5);
        m.call(entry, store, vec![k5, k0, k0, z8, x]);
        m.terminate(entry, Term::Ret);
        let _ = main;
        let bytes = m.write();
        let p = part(&bytes);
        let program = DxilProgram::parse(&p).unwrap();
        let got = program.functions().unwrap();
        let want = [("main", true), ("dx.op.loadInput.f32", false), ("dx.op.storeOutput.f32", false)];
        assert_eq!(got.len(), want.len(), "{got:?}");
        for (g, (name, body)) in got.iter().zip(want) {
            assert_eq!((g.name.as_str(), g.body), (name, body));
        }
    }
}
