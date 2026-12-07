use larp_shader::HwStage;

fn word(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn wide(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn signature(name: &[u8], kind: u32, register: u32) -> Vec<u8> {
    let mut sig = vec![0; 40];
    for (at, value) in [(0, 1), (4, 8), (12, 40), (20, kind), (24, 3), (28, register)] {
        word(&mut sig, at, value);
    }
    sig[32] = 15;
    sig.extend_from_slice(name);
    sig.push(0);
    sig
}

pub fn container(stage: HwStage, code: &[u8], uav: bool) -> Vec<u8> {
    let (slot, stage_size) = match stage {
        HwStage::Cs => (0x60, 0x34),
        HwStage::Ms => (0x48, 0x45c),
        HwStage::Ps => (0x30, 0x14c + 8 * 404),
        _ => panic!("no synthetic {stage:?} layout"),
    };
    let record = 0x68;
    let data = record + 0x54;
    let code_at = data + stage_size;
    let mut fssm = vec![0; 16 + code_at];
    fssm[..4].copy_from_slice(b"FSSM");
    word(&mut fssm, 4, 0x101);
    let payload = &mut fssm[16..];
    wide(payload, 0, 6);
    for at in [0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x48, 0x60] {
        wide(payload, at, 0xdead_beef_dead_beef);
    }
    wide(payload, slot, record as u64);
    wide(payload, record, code_at as u64);
    wide(payload, record + 8, code.len() as u64);
    word(payload, record + 0x14, 1 << 5);
    word(payload, record + 0x50, 16);
    match stage {
        HwStage::Cs => {
            word(payload, data + 0x24, if uav { 2 << 1 } else { 0 });
            for at in [0x28, 0x2c, 0x30] {
                word(payload, data + at, 1);
            }
        }
        HwStage::Ms => {
            payload[data + 0x448..data + 0x450].copy_from_slice(&[3, 0, 3, 0, 1, 0, 0, 2]);
        }
        HwStage::Ps => {
            for mrt in 0..8 {
                word(payload, data + 0x14c + mrt * 404, u32::MAX);
            }
        }
        _ => unreachable!(),
    }
    if uav {
        let layout = code_at + code.len();
        wide(payload, record + 0x28, layout as u64);
        wide(payload, record + 0x30, layout as u64 + 20);
        word(payload, record + 0x38, 1);
        word(payload, record + 0x3c, 1);
    }
    fssm.extend_from_slice(code);
    if uav {
        let mut layout = [0; 20];
        word(&mut layout, 0, 1);
        word(&mut layout, 8, 2);
        fssm.extend_from_slice(&layout);
        let mut used = [0; 20];
        used[0] = 3;
        used[1] = 1;
        used[16] = 4;
        fssm.extend_from_slice(&used);
    }
    let payload_len = fssm.len() - 16;
    wide(&mut fssm, 8, payload_len as u64);
    let mut packed = vec![0; fssm.len() + 128];
    let (packed, status) = zlib_rs::compress_slice(&mut packed, &fssm, zlib_rs::DeflateConfig::default());
    assert_eq!(status, zlib_rs::ReturnCode::Ok);
    let mut dxil = vec![0; 0x30 + 24];
    dxil[0x18..0x1c].copy_from_slice(b"XDAT");
    for (at, value) in [(0x1c, 1), (0x20, 0x24), (0x24, 0x0d), (0x28, 0x30), (0x2c, 24 + packed.len() as u32)] {
        word(&mut dxil, at, value);
    }
    dxil[0x30..0x34].copy_from_slice(b"XBCH");
    word(&mut dxil, 0x34, 3);
    wide(&mut dxil, 0x38, packed.len() as u64);
    wide(&mut dxil, 0x40, fssm.len() as u64);
    dxil.extend_from_slice(packed);
    let mut parts = vec![(*b"DXIL", dxil)];
    match stage {
        HwStage::Ms => parts.push((*b"OSG1", signature(b"SV_Position", 1, 0))),
        HwStage::Ps => parts.push((*b"OSG1", signature(b"SV_Target", 64, 0))),
        _ => {}
    }
    let mut out = vec![0; 0x20 + 4 * parts.len()];
    out[..4].copy_from_slice(b"DXBC");
    word(&mut out, 0x14, 1);
    word(&mut out, 0x1c, parts.len() as u32);
    for (i, (tag, data)) in parts.into_iter().enumerate() {
        let offset = out.len();
        word(&mut out, 0x20 + 4 * i, offset as u32);
        out.extend_from_slice(&tag);
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
    }
    let len = out.len();
    word(&mut out, 0x18, len as u32);
    out
}

#[derive(Default)]
pub struct Code(Vec<u32>);

impl Code {
    pub fn emit(&mut self, words: &[u32]) {
        self.0.extend_from_slice(words);
    }

    pub fn mov(&mut self, dst: u32, bits: u32) {
        self.emit(&[0x7e00_02ff | dst << 17, bits]);
    }

    pub fn vop2(&mut self, op: u32, dst: u32, src0: u32, src1: u32) {
        self.emit(&[op << 25 | dst << 17 | src1 << 9 | src0]);
    }

    pub fn export(&mut self, target: u32, mask: u32, done: bool, regs: [u8; 4]) {
        self.emit(&[0xf800_0000 | target << 4 | mask | u32::from(done) << 11, u32::from_le_bytes(regs)]);
    }

    pub fn sopp(&mut self, op: u32, imm: i16) {
        self.emit(&[0xbf80_0000 | op << 16 | u32::from(imm as u16)]);
    }

    pub fn jump(&mut self, op: u32, label: usize) {
        let delta = label as isize - self.0.len() as isize - 1;
        self.sopp(op, i16::try_from(delta).unwrap());
    }

    pub fn label(&self) -> usize {
        self.0.len()
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.0.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    pub fn finish(mut self, stage: HwStage, uav: bool) -> Vec<u8> {
        self.sopp(1, 0);
        container(stage, &self.bytes(), uav)
    }

    fn buffer(&mut self, op: u32, data: u32, addr: u32, offset: u32) {
        self.emit(&[0xe000_1000 | op << 18 | offset, 128 << 24 | data << 8 | addr]);
    }

    fn root_buffer(&mut self) {
        // Complete the raw descriptor whose address is supplied in s[0:1].
        self.emit(&[0xbe82_0380, 0xbe83_0380]);
    }
}

pub fn pixel() -> Vec<u8> {
    let mut c = Code::default();
    c.mov(0, 1.0f32.to_bits());
    c.mov(1, 0);
    c.export(0, 15, true, [0, 1, 1, 0]);
    c.finish(HwStage::Ps, false)
}

pub fn mesh() -> Vec<u8> {
    let mut c = Code::default();
    // v0 = lane; lanes 1 and 2 move the right/top corners respectively.
    c.emit(&[0xd765_0000, 193 | 128 << 9]);
    c.mov(1, (-0.75f32).to_bits());
    c.mov(2, 0.75f32.to_bits());
    c.emit(&[0x7d84_0000 | 129]);
    c.vop2(1, 3, 257, 2);
    c.emit(&[0x7d84_0000 | 130]);
    c.vop2(1, 4, 257, 2);
    c.mov(5, 0);
    c.mov(6, 1.0f32.to_bits());
    c.mov(7, 0 | 1 << 10 | 2 << 20);
    c.export(12, 15, false, [3, 4, 5, 6]);
    c.export(20, 1, true, [7, 0, 0, 0]);
    c.finish(HwStage::Ms, false)
}

pub fn rtz() -> Vec<u8> {
    let mut c = Code::default();
    c.root_buffer();
    c.mov(0, 0);
    for (i, [a, b]) in [[0x3300_0001, 0x7fc0_2000], [0x3fc0_0000, 0xc000_0000]].into_iter().enumerate() {
        c.mov(1, a);
        c.mov(2, b);
        c.vop2(0x2f, 3, 257, 2);
        c.buffer(0x1c, 3, 0, 4 * i as u32);
    }
    c.finish(HwStage::Cs, true)
}

pub fn raw_wrap() -> Vec<u8> {
    let mut c = Code::default();
    c.root_buffer();
    c.mov(0, u32::MAX - 3);
    c.buffer(0x0d, 1, 0, 4);
    c.sopp(12, 0);
    c.mov(0, 0);
    c.buffer(0x1d, 1, 0, 8);
    c.finish(HwStage::Cs, true)
}

pub fn loop_alias() -> Vec<u8> {
    let mut c = Code::default();
    c.root_buffer();
    c.mov(0, 0);
    c.emit(&[0xbe84_0380]); // s_mov_b32 s4, 0
    let head = c.label();
    c.buffer(0x0c, 1, 0, 0);
    c.sopp(12, 0);
    c.vop2(0x25, 1, 129, 1); // v_add_nc_u32 v1, 1, v1
    c.buffer(0x1c, 1, 0, 0);
    c.sopp(12, 0);
    c.emit(&[0x8004_8104, 0xbf06_8304]); // s_add_u32 s4, s4, 1; s_cmp_eq_u32 s4, 3
    c.jump(4, head);
    c.finish(HwStage::Cs, true)
}
