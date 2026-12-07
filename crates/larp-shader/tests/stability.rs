mod common;

use larp_shader::{Container, DxilProgram, FourCC, HwStage, ShaderError, ShaderKind, emit};

#[test]
fn translates_synthetic_compute_mesh_and_pixel() {
    for (fixture, stage, kind) in [
        (common::rtz(), HwStage::Cs, ShaderKind::Compute),
        (common::mesh(), HwStage::Ms, ShaderKind::Mesh),
        (common::pixel(), HwStage::Ps, ShaderKind::Pixel),
    ] {
        let shader = emit::translate(&fixture).unwrap_or_else(|e| panic!("{stage:?}: {e}"));
        assert_eq!(shader.stage, stage);
        let output = Container::parse(&shader.dxil).unwrap();
        assert_eq!(output.size, shader.dxil.len());
        assert_ne!(output.digest, [0; 16]);
        assert!(output.part(FourCC::PSV0).is_some());
        let program = DxilProgram::parse(output.part(FourCC::DXIL).unwrap().data).unwrap();
        assert_eq!(program.kind, kind);
        if stage == HwStage::Cs {
            assert_eq!(shader.root_uavs, [0]);
        } else if stage == HwStage::Ms {
            let outputs = output.part(FourCC::OSG1).unwrap().data;
            // The position row is a system value, with all four components written.
            assert_eq!(u32::from_le_bytes(outputs[20..24].try_into().unwrap()), 1);
            assert_eq!(&outputs[32..34], &[0xf, 0]);
        } else {
            assert!(output.part(FourCC::OSG1).is_some());
        }
    }
}

#[test]
fn rejects_truncated_and_corrupt_containers() {
    let source = common::rtz();
    for len in 0..source.len() {
        assert!(emit::translate(&source[..len]).is_err(), "length {len}");
    }
    let dxil = Container::parse(&source).unwrap().part(FourCC::DXIL).unwrap().offset + 8;
    for (offset, value) in [(0x1c, u32::MAX), (0x28, u32::MAX), (0x34, 0), (0x40, u32::MAX)] {
        let mut broken = source.clone();
        broken[dxil + offset..dxil + offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(matches!(emit::translate(&broken), Err(ShaderError::Malformed(_))), "{offset:#x}");
    }
}

#[test]
fn rejects_adversarial_instruction_boundaries() {
    for words in [
        &[][..],
        &[0xbf82_7fff],                                  // branch past the code
        &[0xbf82_fffe],                                  // branch before the code
        &[0x7e00_02ff],                                  // missing literal
        &[0xbf84_0001, 0x7e00_02ff, 0xbf81_0000, 0xbf81_0000], // branch into a literal
    ] {
        let mut code = common::Code::default();
        code.emit(words);
        let source = common::container(HwStage::Cs, &code.bytes(), false);
        assert!(matches!(emit::translate(&source), Err(ShaderError::Isa { .. })), "{words:x?}");
    }
}

#[test]
fn translates_control_flow_and_aliasing_memory() {
    for fixture in [common::loop_alias(), common::raw_wrap()] {
        let shader = emit::translate(&fixture).unwrap();
        assert_eq!(shader.root_uavs, [0]);
        assert!(shader.user_data_dwords() > 0);
    }
}

#[test]
fn translates_large_material_programs() {
    for (fixture, stage) in [
        (common::material_tile(1), HwStage::Cs),
        (common::material_mesh(1), HwStage::Ms),
        (common::material_pixel(1), HwStage::Ps),
    ] {
        let container = Container::parse(&fixture).unwrap();
        let programs = larp_shader::native_programs(container.part(FourCC::DXIL).unwrap().data).unwrap();
        let code = larp_shader::gfx10::decode(&programs[0].code).unwrap();
        assert!(code.len() >= 350, "{stage:?}: {} native instructions", code.len());
        assert_eq!(code.iter().filter(|op| op.name() == Some("buffer_load_format_x")).count(), 32);
        assert_eq!(emit::translate(&fixture).unwrap_or_else(|e| panic!("{stage:?}: {e}")).stage, stage);
    }
}
