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

/// The part's Xbox index, independently of whether its bitcode parses.
pub struct DxilLayout<'a> {
    part: &'a [u8],
    pub xdat: bool,
    entries: Vec<(u32, u32, u32)>,
    xdat_error: Option<&'static str>,
}

impl<'a> DxilLayout<'a> {
    pub fn inspect(part: &'a [u8]) -> Self {
        let xdat = part.get(24..28) == Some(b"XDAT");
        let mut layout = Self { part, xdat, entries: Vec::new(), xdat_error: None };
        if xdat {
            match u32_at(part, 28) {
                Ok(n @ 0..=64) => {
                    for i in 0..n as usize {
                        let at = 36 + 12 * i;
                        let (Ok(kind), Ok(offset), Ok(size)) = (u32_at(part, at), u32_at(part, at + 4), u32_at(part, at + 8)) else {
                            layout.xdat_error = Some("XDAT table cut short");
                            break;
                        };
                        layout.entries.push((kind, offset, size));
                    }
                }
                Ok(_) => layout.xdat_error = Some("XDAT implausible entry count"),
                Err(_) => layout.xdat_error = Some("XDAT header cut short"),
            }
        }
        layout
    }

    pub fn xdat_kinds(&self) -> impl Iterator<Item = u32> + '_ {
        self.entries.iter().map(|&(kind, _, _)| kind)
    }

    fn declared_bitcode(part: &[u8]) -> Option<(u64, u64)> {
        (part.get(8..12) == Some(b"DXIL")).then_some(())?;
        Some((8 + u64::from(u32_at(part, 16).ok()?), u64::from(u32_at(part, 20).ok()?)))
    }

    pub fn bitcode_range(&self) -> &'static str {
        match Self::declared_bitcode(self.part) {
            Some((at, len)) if at + len <= self.part.len() as u64 => "in part",
            Some(_) => "out of part",
            None => "no complete DXIL header",
        }
    }

    /// First LLVM magic in the part, not necessarily valid bitcode.
    pub fn first_llvm_magic(&self) -> Option<usize> {
        self.part.windows(4).position(|w| w == LLVM_BITCODE_MAGIC)
    }

    pub fn llvm_magic_shift(&self, found: usize) -> Option<i64> {
        let (at, _) = Self::declared_bitcode(self.part)?;
        Some(found as i64 - at as i64)
    }

    fn blob(&self, offset: u32, size: u32) -> Option<&'a [u8]> {
        let at = offset as usize;
        self.part.get(at..at.checked_add(size as usize)?)
    }

    /// The bounded header evidence to keep when a title part cannot be
    /// read. The outer declaration and the XDAT bitcode entry are shown
    /// separately: the latter may hold only a stub.
    pub fn describe(&self, found: Option<usize>) -> String {
        fn header(bytes: &[u8]) -> String {
            let Some((start, len)) = DxilLayout::declared_bitcode(bytes) else {
                return format!("no complete program header, head={:02x?}", &bytes[..bytes.len().min(8)]);
            };
            let declared = u64::from(u32_at(bytes, 4).unwrap()) * 4;
            let head = usize::try_from(start).ok().and_then(|at| bytes.get(at..))
                .map(|tail| &tail[..tail.len().min(8).min(len as usize)]);
            let sample = head.map_or_else(|| "out of bounds".to_owned(), |b| format!("{b:02x?}"));
            format!("program={declared} B, bitcode-start={start:#x}, bitcode-size={len} B, bitcode-head={sample}")
        }
        let xdat = if let Some(why) = self.xdat_error {
            why.to_owned()
        } else if let Some(&(_, offset, size)) = self.entries.iter().find(|e| e.0 == 7) {
            let layout = self.blob(offset, size).map_or_else(|| "out of bounds".to_owned(), header);
            format!("XDAT kind 0x07: offset={offset:#x}, size={size} B, {layout}")
        } else if self.xdat {
            "XDAT kind 0x07 absent".to_owned()
        } else {
            "XDAT absent".to_owned()
        };
        let magic = found.map_or_else(|| "not in part".to_owned(), |at| {
            let entry = self.entries.iter().find(|&&(_, offset, size)| {
                self.blob(offset, size).is_some()
                    && at as u64 >= u64::from(offset)
                    && at as u64 + 4 <= u64::from(offset) + u64::from(size)
            });
            entry.map_or_else(|| format!("{at:#x}"), |&(kind, _, _)| format!("{at:#x} in XDAT kind {kind:#04x}"))
        });
        format!("part={} B, {}; first LLVM magic={magic}; {xdat}", self.part.len(), header(self.part))
    }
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
        let mut reader = crate::bitread::Reader::new(self.bitcode);
        Self::read_functions(&mut reader).map_err(|err| {
            match reader.undefined_abbreviation {
                Some((block, id)) => ShaderError::DxilAbbreviation { block, id },
                None => err,
            }
        })
    }

    fn read_functions(r: &mut crate::bitread::Reader<'_>) -> Result<Vec<Declared>, ShaderError> {
        use crate::bitread::{BLOCKINFO, Entry, ReadError};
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
        // Per module value: Some(has a body) for a function, None otherwise.
        let mut values: Vec<Option<bool>> = Vec::new();
        let mut names: Vec<(u64, String)> = Vec::new();
        let mut found_module = false;
        while !r.at_end() {
            match r.next().map_err(bad)? {
                Entry::Block(BLOCKINFO) => r.enter().map_err(bad)?,
                Entry::Block(MODULE_BLOCK) if !found_module => {
                    found_module = true;
                    r.enter().map_err(bad)?;
                    loop {
                        match r.next().map_err(bad)? {
                            Entry::Block(BLOCKINFO) => r.enter().map_err(bad)?,
                            Entry::End => break,
                            Entry::Block(VALUE_SYMTAB_BLOCK) => {
                                r.enter().map_err(bad)?;
                                loop {
                                    match r.next().map_err(bad)? {
                                        Entry::Block(BLOCKINFO) => r.enter().map_err(bad)?,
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

    #[test]
    fn probes_xdat_even_when_the_outer_header_points_to_non_bitcode() {
        let inner = part(&LLVM_BITCODE_MAGIC);
        let mut outer = part(&[0; 24]);
        outer[24..28].copy_from_slice(b"XDAT");
        outer[28..32].copy_from_slice(&1u32.to_le_bytes());
        outer[36..40].copy_from_slice(&7u32.to_le_bytes());
        outer[40..44].copy_from_slice(&48u32.to_le_bytes());
        outer[44..48].copy_from_slice(&(inner.len() as u32).to_le_bytes());
        outer.extend_from_slice(&inner);

        let probe = DxilLayout::inspect(&outer);
        assert!(probe.xdat);
        assert_eq!(probe.xdat_kinds().collect::<Vec<_>>(), vec![7]);
        assert_eq!(probe.bitcode_range(), "in part");
        assert_eq!(probe.first_llvm_magic(), Some(72));
        assert_eq!(probe.llvm_magic_shift(72), Some(48));
        assert!(matches!(DxilProgram::parse(&outer), Err(ShaderError::Malformed("bitcode lacks LLVM magic"))));
        let sample = probe.describe(Some(72));
        assert!(sample.contains("first LLVM magic=0x48 in XDAT kind 0x07"), "{sample}");
        assert!(sample.contains("bitcode-head=[42, 43, c0, de]"), "{sample}");

        outer.truncate(68);
        outer[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        let probe = DxilLayout::inspect(&outer);
        assert_eq!(probe.bitcode_range(), "out of part");
        assert_eq!(probe.first_llvm_magic(), None);
        assert!(probe.describe(None).contains("size=28 B, out of bounds"));
    }
}
