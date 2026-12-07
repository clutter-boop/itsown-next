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
    build_container(stage, code, uav, None, 1)
}

fn build_container(stage: HwStage, code: &[u8], uav: bool, heap_sgpr: Option<u8>, threads: u32) -> Vec<u8> {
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
    let layout_count = u32::from(uav) + u32::from(heap_sgpr.is_some());
    match stage {
        HwStage::Cs => {
            let user_sgprs = heap_sgpr.map_or(2 * u32::from(uav), |sgpr| u32::from(sgpr) + 2);
            word(payload, data + 0x24, user_sgprs << 1);
            for (at, size) in [(0x28, threads), (0x2c, 1), (0x30, 1)] {
                word(payload, data + at, size);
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
    if layout_count != 0 {
        let layout = code_at + code.len();
        wide(payload, record + 0x28, layout as u64);
        wide(payload, record + 0x30, layout as u64 + 20 * u64::from(layout_count));
        word(payload, record + 0x38, layout_count);
    }
    if uav {
        word(payload, record + 0x3c, 1);
    }
    fssm.extend_from_slice(code);
    if uav {
        let mut layout = [0; 20];
        word(&mut layout, 0, 1);
        word(&mut layout, 8, 2);
        fssm.extend_from_slice(&layout);
    }
    if let Some(sgpr) = heap_sgpr {
        let mut layout = [0; 20];
        word(&mut layout, 0, 5); // ResourceHeap
        word(&mut layout, 8, 2);
        layout[16] = sgpr;
        layout[17] = u8::from(uav);
        fssm.extend_from_slice(&layout);
    }
    if uav {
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
    triangle(&mut c, None);
    c.finish(HwStage::Ms, false)
}

fn triangle(c: &mut Code, x_offset: Option<u32>) {
    c.mov(1, (-0.75f32).to_bits());
    c.mov(2, 0.75f32.to_bits());
    c.emit(&[0x7d84_0000 | 129]);
    c.vop2(1, 3, 257, 2);
    if let Some(offset) = x_offset {
        c.vop2(3, 3, 256 + offset, 3); // v_add_f32
    }
    c.emit(&[0x7d84_0000 | 130]);
    c.vop2(1, 4, 257, 2);
    c.mov(5, 0);
    c.mov(6, 1.0f32.to_bits());
    c.mov(7, 0 | 1 << 10 | 2 << 20);
    c.export(12, 15, false, [3, 4, 5, 6]);
    c.export(20, 1, true, [7, 0, 0, 0]);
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

pub const MATERIAL_ELEMENTS: usize = 64;
pub const TILE_THREADS: usize = 32;
const MATERIAL_TAPS: u32 = 32;

pub fn material_texel(view: u32, index: u32) -> f32 {
    (1 + (index * 11 + view * 31) % 127) as f32 / 128.
}

fn material_reference(mut value: u32) -> u32 {
    for tap in 0..MATERIAL_TAPS {
        let index = (value ^ (value >> 7) ^ tap) & 63;
        value = (value ^ material_texel(tap & 1, index).to_bits())
            .rotate_left(5).wrapping_add(0x9e37_79b9 ^ tap);
    }
    value
}

/// Read from two adjacent typed views in the directly indexed resource heap.
/// Each tap's address depends on the preceding load and changes with both the
/// material and the lane; the whole chain contributes to a visible result.
/// Rather than padding the code with no-ops, this exercises dependent loads,
/// live registers, and descriptor reuse in hundreds of source instructions.
fn material(c: &mut Code, heap_pair: u32) {
    c.emit(&[0xbe80_0380 | (heap_pair + 1) << 16]); // a heap's offset is 32-bit
    for view in 0..2 {
        // s_load_dwordx4 s[16+4*view:19+4*view], heap_pair, view * 32
        c.emit(&[0xf408_0000 | (16 + 4 * view) << 6 | heap_pair / 2, 0xfa00_0000 | view * 32]);
    }
    c.sopp(12, 0);
    for tap in 0..MATERIAL_TAPS {
        c.vop2(0x16, 10, 135, 9); // v10 = v9 >> 7
        c.vop2(0x1d, 10, 265, 10);
        c.vop2(0x1d, 10, 128 + tap, 10);
        c.vop2(0x1b, 10, 191, 10);
        // buffer_load_format_x v11, v10, s[16+4*(tap&1):...], 0 idxen
        c.emit(&[0xe000_2000, 128 << 24 | (4 + (tap & 1)) << 16 | 11 << 8 | 10]);
        c.sopp(12, 0);
        c.vop2(0x1d, 9, 267, 9);
        c.vop2(0x16, 10, 155, 9); // rotate left by 5
        c.vop2(0x1a, 9, 133, 9);
        c.vop2(0x1c, 9, 266, 9);
        c.vop2(0x25, 9, 255, 9);
        c.emit(&[0x9e37_79b9 ^ tap]);
    }
}

fn material_f32(c: &mut Code, mask: u32, scale: f32) {
    c.vop2(0x1b, 9, 128 + mask, 9);
    c.emit(&[0x7e12_0d09]); // v_cvt_f32_u32 v9, v9
    c.mov(10, scale.to_bits());
    c.vop2(8, 9, 266, 9); // v_mul_f32
}

pub fn material_mesh(seed: u32) -> Vec<u8> {
    let mut c = Code::default();
    c.mov(9, seed);
    material(&mut c, 8);
    material_f32(&mut c, 7, 1. / 64.);
    c.emit(&[0xd765_0000, 193 | 128 << 9]); // v0 = lane
    triangle(&mut c, Some(9));
    c.sopp(1, 0);
    build_container(HwStage::Ms, &c.bytes(), false, Some(0), 1)
}

pub fn material_pixel(seed: u32) -> Vec<u8> {
    let mut c = Code::default();
    c.mov(9, seed);
    material(&mut c, 0);
    material_f32(&mut c, 63, 1. / 64.);
    c.mov(1, 0);
    c.mov(2, 1.0f32.to_bits());
    c.export(0, 15, true, [9, 1, 1, 2]);
    c.sopp(1, 0);
    build_container(HwStage::Ps, &c.bytes(), false, Some(0), 1)
}

pub fn material_red(seed: u32) -> f32 {
    (material_reference(seed) & 63) as f32 / 64.
}

/// The accumulator survives two real back edges. Outer iterations drop lanes
/// whose tile has no more batches, and inner iterations drop lanes with shorter
/// material lists. A first-active-lane broadcast seeds each tile before it
/// diverges. Stores run after reconvergence, once per lane.
pub fn material_tile(seed: u32) -> Vec<u8> {
    let mut c = Code::default();
    c.root_buffer();
    c.vop2(0x1b, 2, 131, 0); // lane % 4
    c.vop2(0x25, 9, 255, 2);
    c.emit(&[seed]);
    c.emit(&[0x7e0c_0509]); // v_readfirstlane_b32 s6, v9
    c.vop2(0x25, 9, 6, 0);
    c.emit(&[0xbe84_0380]); // s4 = 0
    let outer = c.label();
    c.emit(&[0x7da6_0404]); // v_cmpx_le_u32 exec, s4, v2
    c.vop2(0x25, 3, 4, 0); // (lane + outer) % 4
    c.vop2(0x1b, 3, 131, 3);
    c.emit(&[0xbe8a_037e, 0xbe85_0380]); // save outer EXEC_LO in s10; s5 = 0
    let inner = c.label();
    c.emit(&[0x7da6_0605]); // v_cmpx_le_u32 exec, s5, v3
    material(&mut c, 12);
    c.emit(&[0xbefe_030a, 0x8005_8105, 0xbf06_8405]); // restore outer EXEC_LO; ++s5 != 4
    c.jump(4, inner);
    c.emit(&[0xbefe_03c1, 0x8004_8104, 0xbf06_8404]); // restore all 32 lanes; ++s4 != 4
    c.jump(4, outer);
    c.vop2(0x1a, 12, 130, 0);
    c.buffer(0x1c, 9, 12, 0);
    c.sopp(1, 0);
    build_container(HwStage::Cs, &c.bytes(), true, Some(12), TILE_THREADS as u32)
}

pub fn tile_reference(seed: u32, lane: u32) -> u32 {
    let mut value = seed.wrapping_add(lane);
    for outer in 0..=lane % 4 {
        for _ in 0..=(lane + outer) % 4 {
            value = material_reference(value);
        }
    }
    value
}
