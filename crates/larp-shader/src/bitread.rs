//! A reader of LLVM bitstreams (the container of DXIL's bitcode), enough to
//! walk blocks and read records, abbreviated or not.
//!
//! The format, from LLVM's `BitstreamReader` and its documentation: bits are
//! read from the least significant end of little-endian 32-bit words; a
//! block's abbreviation width is set where it is entered; abbreviation id 0
//! ends a block, 1 enters one, 2 defines an abbreviation, 3 is a record
//! written out field by field, and 4 on are the abbreviations defined for
//! the block, those of the `BLOCKINFO` block first. A block's length in
//! words lets a reader step over it whole.
//!
//! The writer of this crate (`emit::bitcode`) writes no abbreviations; the
//! console's compiler, as LLVM does, abbreviates most records, so both
//! forms are read here.

/// Why a bitstream could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    /// The stream ends inside something.
    Truncated,
    /// Something the format does not allow.
    Malformed(&'static str),
}

/// One operand of an abbreviation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Array,
    Char6,
    Blob,
}

/// A record: its code and its operands. A blob operand's bytes are kept
/// apart, as LLVM keeps them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    pub code: u64,
    pub ops: Vec<u64>,
    pub blob: Option<Vec<u8>>,
}

/// What is next in a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// The block ends (the reader is back in the one around it).
    End,
    /// A block begins: its id. Call [`Reader::enter`] or [`Reader::skip`].
    Block(u64),
    Record(Record),
}

/// A block being read: its abbreviation width and its abbreviations.
struct Scope {
    width: u32,
    abbrevs: Vec<Vec<Op>>,
    id: u64,
    end: usize,
}

/// A bitstream reader over `bytes` (its magic number included).
pub struct Reader<'a> {
    bytes: &'a [u8],
    /// The next bit to read.
    bit: usize,
    scopes: Vec<Scope>,
    /// The abbreviations `BLOCKINFO` defines, by block id.
    info: Vec<(u64, Vec<Vec<Op>>)>,
    /// A block id that was announced and not yet entered or skipped.
    pending: Option<u64>,
    pub(crate) undefined_abbreviation: Option<(u64, u64)>,
}

const END_BLOCK: u64 = 0;
const ENTER_SUBBLOCK: u64 = 1;
const DEFINE_ABBREV: u64 = 2;
const UNABBREV_RECORD: u64 = 3;
pub(crate) const BLOCKINFO: u64 = 0;
const BLOCKINFO_SETBID: u64 = 1;

impl<'a> Reader<'a> {
    /// A reader at the top level of `bytes`, past the 4-byte magic number
    /// (not checked here).
    pub fn new(bytes: &'a [u8]) -> Self {
        Reader {
            bytes,
            bit: 32,
            scopes: vec![Scope { width: 2, abbrevs: Vec::new(), id: u64::MAX, end: bytes.len() * 8 }],
            info: Vec::new(),
            pending: None,
            undefined_abbreviation: None,
        }
    }

    fn read(&mut self, width: u32) -> Result<u64, ReadError> {
        if width == 0 {
            return Ok(0);
        }
        if width > 64 {
            return Err(ReadError::Malformed("a fixed field over 64 bits"));
        }
        let end = self.bit.checked_add(width as usize).ok_or(ReadError::Truncated)?;
        if end > self.scope().end {
            return Err(ReadError::Truncated);
        }
        let mut value = 0u64;
        let mut got = 0u32;
        while got < width {
            let byte = self.bytes[self.bit / 8];
            let shift = (self.bit % 8) as u32;
            let take = (8 - shift).min(width - got);
            let bits = (u64::from(byte) >> shift) & ((1u64 << take) - 1);
            value |= bits << got;
            got += take;
            self.bit += take as usize;
        }
        Ok(value)
    }

    fn vbr(&mut self, width: u32) -> Result<u64, ReadError> {
        if !(2..=32).contains(&width) {
            return Err(ReadError::Malformed("a variable-width field of a width the format does not allow"));
        }
        let high = 1u64 << (width - 1);
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let piece = self.read(width)?;
            if shift >= 64 || (piece & (high - 1)) > (u64::MAX >> shift) {
                return Err(ReadError::Malformed("a variable-width value over 64 bits"));
            }
            value |= (piece & (high - 1)) << shift;
            if piece & high == 0 {
                return Ok(value);
            }
            shift += width - 1;
        }
    }

    fn align32(&mut self) -> Result<(), ReadError> {
        self.bit = self.bit.next_multiple_of(32);
        if self.bit > self.scope().end {
            return Err(ReadError::Truncated);
        }
        Ok(())
    }

    fn scope(&self) -> &Scope {
        self.scopes.last().expect("the top level is always there")
    }

    /// Whether the stream has nothing more at the top level.
    pub fn at_end(&self) -> bool {
        self.scopes.len() == 1 && self.bit + 32 > self.bytes.len() * 8
    }

    /// The next thing in the current block.
    pub fn next(&mut self) -> Result<Entry, ReadError> {
        if self.pending.is_some() {
            return Err(ReadError::Malformed("a block announced was neither entered nor skipped"));
        }
        loop {
            let id = self.read(self.scope().width)?;
            match id {
                END_BLOCK => {
                    if self.scopes.len() == 1 {
                        return Err(ReadError::Malformed("the end of a block at the top level"));
                    }
                    self.align32()?;
                    if self.bit != self.scope().end {
                        return Err(ReadError::Malformed("end of block disagrees with its size"));
                    }
                    self.scopes.pop();
                    return Ok(Entry::End);
                }
                ENTER_SUBBLOCK => {
                    let block = self.vbr(8)?;
                    self.pending = Some(block);
                    return Ok(Entry::Block(block));
                }
                DEFINE_ABBREV => {
                    let abbrev = self.define()?;
                    if self.scope().id == BLOCKINFO {
                        return Err(ReadError::Malformed("an abbreviation in BLOCKINFO before any SETBID"));
                    }
                    self.scopes.last_mut().expect("a scope").abbrevs.push(abbrev);
                }
                UNABBREV_RECORD => {
                    let code = self.vbr(6)?;
                    let n = self.vbr(6)?;
                    let mut ops = Vec::with_capacity(n.min(4096) as usize);
                    for _ in 0..n {
                        ops.push(self.vbr(6)?);
                    }
                    return Ok(Entry::Record(Record { code, ops, blob: None }));
                }
                id => {
                    let k = (id - 4) as usize;
                    let Some(abbrev) = self.scope().abbrevs.get(k).cloned() else {
                        self.undefined_abbreviation = Some((self.scope().id, id));
                        return Err(ReadError::Malformed("an abbreviation not defined"));
                    };
                    return Ok(Entry::Record(self.abbreviated(&abbrev)?));
                }
            }
        }
    }

    fn define(&mut self) -> Result<Vec<Op>, ReadError> {
        let n = self.vbr(5)?;
        // An operand takes at least four bits: a literal flag and an encoding.
        let remaining = self.scope().end.saturating_sub(self.bit);
        if n > (remaining / 4) as u64 {
            return Err(ReadError::Malformed("abbreviation operands do not fit in the block"));
        }
        let mut ops = Vec::with_capacity(n.min(64) as usize);
        let mut i = 0;
        while i < n {
            if self.read(1)? == 1 {
                ops.push(Op::Literal(self.vbr(8)?));
            } else {
                ops.push(match self.read(3)? {
                    1 => Op::Fixed(self.vbr(5)? as u32),
                    2 => Op::Vbr(self.vbr(5)? as u32),
                    3 => Op::Array,
                    4 => Op::Char6,
                    5 => Op::Blob,
                    _ => return Err(ReadError::Malformed("an operand encoding that does not exist")),
                });
            }
            i += 1;
        }
        // An array's element is the operand after it, and it is last.
        if let Some(at) = ops.iter().position(|o| *o == Op::Array)
            && at + 2 != ops.len()
        {
            return Err(ReadError::Malformed("an array that is not the last operand but one"));
        }
        Ok(ops)
    }

    fn scalar(&mut self, op: Op) -> Result<u64, ReadError> {
        match op {
            Op::Literal(v) => Ok(v),
            Op::Fixed(w) => self.read(w),
            Op::Vbr(w) => self.vbr(w),
            Op::Char6 => Ok(u64::from(char6(self.read(6)? as u8))),
            Op::Array | Op::Blob => Err(ReadError::Malformed("an array or blob as an array's element")),
        }
    }

    fn abbreviated(&mut self, abbrev: &[Op]) -> Result<Record, ReadError> {
        let mut fields: Vec<u64> = Vec::with_capacity(abbrev.len() + 8);
        let mut blob = None;
        let mut i = 0;
        while i < abbrev.len() {
            match abbrev[i] {
                Op::Array => {
                    let element = *abbrev.get(i + 1).ok_or(ReadError::Malformed("an array with no element"))?;
                    let n = self.vbr(6)?;
                    if matches!(element, Op::Literal(_) | Op::Fixed(0)) || n > (self.scope().end - self.bit) as u64 {
                        return Err(ReadError::Malformed("invalid abbreviated array"));
                    }
                    for _ in 0..n {
                        fields.push(self.scalar(element)?);
                    }
                    i += 2;
                    continue;
                }
                Op::Blob => {
                    let n = self.vbr(6)? as usize;
                    self.align32()?;
                    let start = self.bit / 8;
                    let end = start.checked_add(n).filter(|&e| e <= self.scope().end / 8).ok_or(ReadError::Truncated)?;
                    let bytes = self.bytes[start..end].to_vec();
                    self.bit += n * 8;
                    self.align32()?;
                    blob = Some(bytes);
                }
                op => fields.push(self.scalar(op)?),
            }
            i += 1;
        }
        if fields.is_empty() {
            return Err(ReadError::Malformed("a record with no code"));
        }
        let code = fields.remove(0);
        Ok(Record { code, ops: fields, blob })
    }

    fn header(&mut self) -> Result<(u64, u32, usize), ReadError> {
        let id = self.pending.take().ok_or(ReadError::Malformed("no block announced"))?;
        let width = self.vbr(4)?;
        if !(2..=32).contains(&width) {
            return Err(ReadError::Malformed("invalid block abbreviation width"));
        }
        self.align32()?;
        let words = self.read(32)? as usize;
        let end = words.checked_mul(32).and_then(|n| self.bit.checked_add(n))
            .filter(|&e| e <= self.scope().end).ok_or(ReadError::Truncated)?;
        Ok((id, width as u32, end))
    }

    /// Steps over the block [`Reader::next`] just announced.
    pub fn skip(&mut self) -> Result<(), ReadError> {
        let (_, _, end) = self.header()?;
        self.bit = end;
        Ok(())
    }

    /// Enters the block [`Reader::next`] just announced. A `BLOCKINFO`
    /// block is read whole here (its abbreviations kept for the blocks they
    /// name) and the reader is after it.
    pub fn enter(&mut self) -> Result<(), ReadError> {
        let (id, width, end) = self.header()?;
        let abbrevs = self.info.iter().find(|(b, _)| *b == id).map(|(_, a)| a.clone()).unwrap_or_default();
        self.scopes.push(Scope { width, abbrevs, id, end });
        if id == BLOCKINFO {
            self.blockinfo()?;
        }
        Ok(())
    }

    fn blockinfo(&mut self) -> Result<(), ReadError> {
        let mut current: Option<u64> = None;
        loop {
            let id = self.read(self.scope().width)?;
            match id {
                END_BLOCK => {
                    self.align32()?;
                    if self.bit != self.scope().end {
                        return Err(ReadError::Malformed("end of BLOCKINFO disagrees with its size"));
                    }
                    self.scopes.pop();
                    return Ok(());
                }
                ENTER_SUBBLOCK => {
                    self.vbr(8)?;
                    self.pending = Some(u64::MAX);
                    self.skip()?;
                }
                DEFINE_ABBREV => {
                    let abbrev = self.define()?;
                    let block = current.ok_or(ReadError::Malformed("an abbreviation in BLOCKINFO before any SETBID"))?;
                    match self.info.iter_mut().find(|(b, _)| *b == block) {
                        Some((_, list)) => list.push(abbrev),
                        None => self.info.push((block, vec![abbrev])),
                    }
                }
                UNABBREV_RECORD => {
                    let code = self.vbr(6)?;
                    let n = self.vbr(6)?;
                    let mut ops = Vec::new();
                    for _ in 0..n {
                        ops.push(self.vbr(6)?);
                    }
                    if code == BLOCKINFO_SETBID {
                        current = ops.first().copied();
                    }
                }
                _ => return Err(ReadError::Malformed("an abbreviated record in BLOCKINFO")),
            }
        }
    }
}

/// The character a 6-bit `Char6` value stands for.
fn char6(v: u8) -> u8 {
    match v {
        0..=25 => b'a' + v,
        26..=51 => b'A' + v - 26,
        52..=61 => b'0' + v - 52,
        62 => b'.',
        _ => b'_',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bitstream writer for the tests, with abbreviations (the crate's
    /// own writer has none).
    struct W {
        bytes: Vec<u8>,
        bit: usize,
    }

    impl W {
        fn new() -> Self {
            W { bytes: vec![b'B', b'C', 0xC0, 0xDE], bit: 32 }
        }
        fn put(&mut self, v: u64, width: u32) {
            for k in 0..width {
                if self.bit / 8 >= self.bytes.len() {
                    self.bytes.push(0);
                }
                if v >> k & 1 == 1 {
                    self.bytes[self.bit / 8] |= 1 << (self.bit % 8);
                }
                self.bit += 1;
            }
        }
        fn vbr(&mut self, mut v: u64, width: u32) {
            let high = 1u64 << (width - 1);
            loop {
                if v < high {
                    self.put(v, width);
                    return;
                }
                self.put(v & (high - 1) | high, width);
                v >>= width - 1;
            }
        }
        fn align(&mut self) {
            while self.bit % 32 != 0 {
                self.put(0, 1);
            }
        }
        /// Enters block `id` with abbreviation width `width`; returns where its length goes.
        fn enter(&mut self, outer: u32, id: u64, width: u32) -> usize {
            self.put(1, outer);
            self.vbr(id, 8);
            self.vbr(u64::from(width), 4);
            self.align();
            let at = self.bit / 8;
            self.put(0, 32);
            at
        }
        fn exit(&mut self, width: u32, at: usize) {
            self.put(0, width);
            self.align();
            let words = ((self.bit / 8 - at - 4) / 4) as u32;
            self.bytes[at..at + 4].copy_from_slice(&words.to_le_bytes());
        }
        fn unabbrev(&mut self, width: u32, code: u64, ops: &[u64]) {
            self.put(3, width);
            self.vbr(code, 6);
            self.vbr(ops.len() as u64, 6);
            for &o in ops {
                self.vbr(o, 6);
            }
        }
    }

    #[test]
    fn reads_abbreviated_and_unabbreviated_records() {
        let mut w = W::new();
        // BLOCKINFO: for block 9, an abbreviation [literal 7, fixed 3, array of char6].
        let info = w.enter(2, 0, 2);
        w.unabbrev(2, 1, &[9]);
        w.put(2, 2);
        w.vbr(4, 5);
        w.put(1, 1);
        w.vbr(7, 8);
        w.put(0, 1);
        w.put(1, 3);
        w.vbr(3, 5);
        w.put(0, 1);
        w.put(3, 3);
        w.put(0, 1);
        w.put(4, 3);
        w.exit(2, info);
        // Block 9, width 4: a skipped child block, a record by the BLOCKINFO
        // abbreviation, a local abbreviation [vbr 6, blob] and its record,
        // and an unabbreviated record.
        let b = w.enter(2, 9, 4);
        let child = w.enter(4, 12, 3);
        w.unabbrev(3, 1, &[1, 2, 3]);
        w.exit(3, child);
        w.put(4, 4);
        w.put(5, 3);
        w.vbr(5, 6);
        for c in [0u64, 26, 52, 62, 63] {
            w.put(c, 6);
        }
        w.put(2, 4);
        w.vbr(2, 5);
        w.put(0, 1);
        w.put(2, 3);
        w.vbr(6, 5);
        w.put(0, 1);
        w.put(5, 3);
        w.put(5, 4);
        w.vbr(1000, 6);
        w.vbr(3, 6);
        w.align();
        w.bytes.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        w.bit += 24;
        w.align();
        w.unabbrev(4, 40, &[u64::from(u32::MAX), 0, 1 << 40]);
        w.exit(4, b);
        while w.bytes.len() % 4 != 0 {
            w.bytes.push(0);
        }

        let mut r = Reader::new(&w.bytes);
        assert_eq!(r.next(), Ok(Entry::Block(0)));
        r.enter().unwrap();
        assert_eq!(r.next(), Ok(Entry::Block(9)));
        r.enter().unwrap();
        assert_eq!(r.next(), Ok(Entry::Block(12)));
        r.skip().unwrap();
        let rec = |code, ops: &[u64], blob: Option<Vec<u8>>| Entry::Record(Record { code, ops: ops.to_vec(), blob });
        assert_eq!(r.next(), Ok(rec(7, &[5, b'a' as u64, b'A' as u64, b'0' as u64, b'.' as u64, b'_' as u64], None)));
        assert_eq!(r.next(), Ok(rec(1000, &[], Some(vec![0xAA, 0xBB, 0xCC]))));
        assert_eq!(r.next(), Ok(rec(40, &[u64::from(u32::MAX), 0, 1 << 40], None)));
        assert_eq!(r.next(), Ok(Entry::End));
        assert!(r.at_end());
    }

    #[test]
    fn function_survey_reads_inherited_symbol_abbreviations() {
        for nested in [false, true] {
            let mut w = W::new();
            let mut module = nested.then(|| w.enter(2, 8, 3));
            let outer = if nested { 3 } else { 2 };
            let info = w.enter(outer, BLOCKINFO, 2);
            w.unabbrev(2, BLOCKINFO_SETBID, &[14]);
            // First abbreviation of the value symbol table:
            // [literal ENTRY, vbr id, array of char6].
            w.put(2, 2);
            w.vbr(4, 5);
            w.put(1, 1);
            w.vbr(1, 8);
            w.put(0, 1);
            w.put(2, 3);
            w.vbr(8, 5);
            w.put(0, 1);
            w.put(3, 3);
            w.put(0, 1);
            w.put(4, 3);
            w.exit(2, info);
            let module = *module.get_or_insert_with(|| w.enter(2, 8, 3));
            w.unabbrev(3, 8, &[0, 0, 1]);
            let symbols = w.enter(3, 14, 4);
            w.put(4, 4);
            w.vbr(0, 8);
            w.vbr(4, 6);
            for c in [12, 0, 8, 13] {
                w.put(c, 6);
            }
            w.exit(4, symbols);
            w.exit(3, module);
            let program = crate::DxilProgram {
                kind: crate::ShaderKind::Compute, shader_model: (6, 6),
                dxil_version: 0x106, bitcode: &w.bytes, prefix: &[], trailer: &[],
            };
            assert_eq!(program.functions(), Ok(vec![crate::dxil::Declared { name: "main".into(), body: false }]));
        }
    }

    #[test]
    fn function_survey_rejects_a_blockinfo_abbreviation_with_too_many_operands() {
        let mut w = W::new();
        let info = w.enter(2, BLOCKINFO, 2);
        w.unabbrev(2, BLOCKINFO_SETBID, &[14]);
        w.put(2, 2);
        w.vbr(u64::MAX, 5);
        w.exit(2, info);
        let program = crate::DxilProgram {
            kind: crate::ShaderKind::Compute,
            shader_model: (6, 6),
            dxil_version: 0x106,
            bitcode: &w.bytes,
            prefix: &[],
            trailer: &[],
        };
        assert_eq!(
            program.functions(),
            Err(crate::ShaderError::Malformed("abbreviation operands do not fit in the block")),
        );
    }

    #[test]
    fn refuses_what_is_cut_short() {
        let mut w = W::new();
        let b = w.enter(2, 8, 3);
        w.unabbrev(3, 1, &[1, 2]);
        w.exit(3, b);
        // Cut anywhere past the magic: some step reports the stream short.
        for cut in 5..w.bytes.len() {
            let mut r = Reader::new(&w.bytes[..cut]);
            let got = (|| {
                match r.next()? {
                    Entry::Block(_) => r.enter()?,
                    _ => return Ok(()),
                }
                loop {
                    if r.next()? == Entry::End {
                        return Ok(());
                    }
                }
            })();
            assert_eq!(got, Err(ReadError::Truncated), "cut at {cut}");
        }
    }
}
