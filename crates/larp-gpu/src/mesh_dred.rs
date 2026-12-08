//! Numeric mesh binding metadata. Only the DRED report turns it into text.

use std::fmt::Write;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Backing {
    #[default]
    Mirror,
    Taken,
    Owned,
    Fed,
    Uploaded,
    Scratch,
    Zero,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Bytes {
    pub(crate) title: u64,
    pub(crate) len: u64,
    pub(crate) gpu: u64,
    pub(crate) source: u64,
    pub(crate) backing: Backing,
}

#[derive(Clone, Copy, Default)]
struct Root {
    bytes: Bytes,
    declared: u64,
    stage: u8,
    slot: u8,
}

#[derive(Clone, Copy, Default)]
struct Entry {
    index: u32,
    word: u32,
}

#[derive(Clone, Copy, Default)]
struct Table {
    base: u64,
    stage: u8,
    slot: u8,
    start: u8,
    end: u8,
}

#[derive(Clone, Copy)]
pub(crate) struct Producer {
    pub(crate) flight: u64,
    pub(crate) title_from: u64,
    pub(crate) title_to: u64,
    pub(crate) dest: u64,
    pub(crate) source: u64,
}

#[derive(Default)]
pub(crate) struct Mesh {
    ids: [Option<u64>; 2],
    stage: u8,
    roots: [Root; 8],
    nroots: u8,
    tables: [Table; 8],
    ntables: u8,
    entries: [Entry; 32],
    nentries: u8,
    truncated: bool,
    heap: Option<(u64, bool)>,
    pub(crate) args: Option<Bytes>,
}

impl Mesh {
    pub(crate) fn stage(&mut self, stage: &str, hash: &str) {
        self.stage = match stage {
            "mesh" => 0,
            "pixel" => 1,
            _ => 2,
        };
        if let Some(id) = self.ids.get_mut(usize::from(self.stage)) {
            *id = u64::from_str_radix(hash, 16).ok();
        }
    }

    pub(crate) fn root(&mut self, slot: u8, declared: u64, bytes: Bytes) {
        if let Some(at) = self.roots.get_mut(usize::from(self.nroots)) {
            *at = Root { bytes, declared, stage: self.stage, slot };
            self.nroots += 1;
        } else {
            self.truncated = true;
        }
    }

    pub(crate) fn table(&mut self, slot: u8, base: u64, entries: impl IntoIterator<Item = (u32, u32)>) {
        let Some(table) = self.tables.get_mut(usize::from(self.ntables)) else {
            self.truncated = true;
            return;
        };
        let start = self.nentries;
        for (index, word) in entries {
            let Some(at) = self.entries.get_mut(usize::from(self.nentries)) else {
                self.truncated = true;
                break;
            };
            *at = Entry { index, word };
            self.nentries += 1;
        }
        *table = Table { base, start, end: self.nentries, stage: self.stage, slot };
        self.ntables += 1;
    }

    pub(crate) fn heap(&mut self, strides: u64, deferred: bool) {
        self.heap = Some((strides, deferred));
    }

    pub(crate) fn append(&self, out: &mut String, producers: &[Producer]) {
        let id = |i: usize| self.ids[i].map_or_else(|| "-".into(), |id| format!("{id:016x}"));
        let stage = |s| ["mesh", "pixel", "other"][usize::from(s)];
        let _ = write!(out, " bindings[mesh={} pixel={}", id(0), id(1));
        let bytes = |out: &mut String, b: Bytes| {
            let _ = write!(out, " title={:#x}+{:#x} gpu={:#x} source={:#x} {:?}", b.title, b.len, b.gpu, b.source, b.backing);
            for p in producers.iter().filter(|p| {
                p.title_from < b.title.saturating_add(b.len) && b.title < p.title_to
                    && [b.source, b.gpu].into_iter().any(|gpu| {
                        gpu != 0 && gpu.wrapping_sub(b.title) == p.dest.wrapping_sub(p.title_from)
                    })
            }) {
                let _ = write!(out, " producer_flight={}({:#x}..{:#x} from {:#x})", p.flight, p.title_from, p.title_to, p.source);
            }
        };
        for r in &self.roots[..usize::from(self.nroots)] {
            let _ = write!(out, "; {} cbv{} declared={:#x}", stage(r.stage), r.slot, r.declared);
            bytes(out, r.bytes);
        }
        for t in &self.tables[..usize::from(self.ntables)] {
            let _ = write!(out, "; {} table{} base={:#x} record indices=[", stage(t.stage), t.slot, t.base);
            for (i, e) in self.entries[usize::from(t.start)..usize::from(t.end)].iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                let _ = write!(out, "{}=>{:#x}", e.index, e.word);
            }
            out.push(']');
        }
        if let Some((strides, deferred)) = self.heap {
            let when = if deferred { "deferred" } else { "record" };
            let _ = write!(out, "; dynamic heap strides={strides:#x} {when} indices=GPU-computed");
        }
        if let Some(args) = self.args {
            out.push_str("; indirect");
            bytes(out, args);
        }
        if self.truncated {
            out.push_str("; truncated");
        }
        out.push(']');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_binding_report() {
        let mut mesh = Mesh::default();
        mesh.stage("mesh", "674e860f9713b8ce");
        mesh.root(2, 128, Bytes { title: 0x1000, len: 0x80, gpu: 0x3000, source: 0x3000, backing: Backing::Taken });
        mesh.stage("pixel", "fb93cb23cbe58dc0");
        mesh.table(4, 0x4000, [(17, 0x20)]);
        mesh.heap(0x5000, true);
        mesh.args = Some(Bytes { title: 0x2000, len: 0xc, gpu: 0x6000, source: 0x7000, backing: Backing::Mirror });
        let producers = [
            Producer { flight: 91, title_from: 0x2004, title_to: 0x200c, dest: 0x7004, source: 0x8004 },
            Producer { flight: 92, title_from: 0x2004, title_to: 0x200c, dest: 0x9004, source: 0x8004 },
        ];
        let mut out = String::new();
        mesh.append(&mut out, &producers);
        assert_eq!(out, concat!(
            " bindings[mesh=674e860f9713b8ce pixel=fb93cb23cbe58dc0",
            "; mesh cbv2 declared=0x80 title=0x1000+0x80 gpu=0x3000 source=0x3000 Taken",
            "; pixel table4 base=0x4000 record indices=[17=>0x20]",
            "; dynamic heap strides=0x5000 deferred indices=GPU-computed",
            "; indirect title=0x2000+0xc gpu=0x6000 source=0x7000 Mirror producer_flight=91(0x2004..0x200c from 0x8004)]",
        ));
        assert!(std::mem::size_of::<Mesh>() <= 1024);
        mesh.table(4, 0x4000, [(17, 0x20); 32]);
        out.clear();
        mesh.append(&mut out, &[]);
        assert!(out.ends_with("; truncated]"));
    }
}
