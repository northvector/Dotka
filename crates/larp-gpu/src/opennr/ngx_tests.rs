use super::*;
use crate::dlss::Map;

/// MSVC's sizes of the headers' structures, with every optional tail.
#[test]
fn the_layouts_are_the_headers() {
    assert_eq!(size_of::<Texture>(), 24);
    assert_eq!(std::mem::offset_of!(SrCreate, max_render), 32);
    assert_eq!(size_of::<SrCreate>(), 88);
    assert_eq!(std::mem::offset_of!(SrFrame, color), 40);
    assert_eq!(size_of::<SrFrame>(), 160);
    assert_eq!(size_of::<SrApi>(), 56);
    assert_eq!(size_of::<RrCreate>(), 88);
    assert_eq!(std::mem::offset_of!(RrFrame, color), 160);
    assert_eq!(std::mem::offset_of!(RrFrame, responsivity_mask), 504);
    assert_eq!(size_of::<RrFrame>(), 624);
    assert_eq!(size_of::<RrInfo>(), 556);
    // Eleven entries of ABI 1, three of ABI 2, one of ABI 3 and three of ABI 4.
    assert_eq!(size_of::<RrTable>(), 18 * 8);
    assert_eq!(std::mem::offset_of!(RrTable, record), 16 * 8);
}

#[test]
fn a_map_is_read_and_written_through_the_table_dlss_expects() {
    let layout = crate::dlss::probe(allocate, destroy).expect("a known layout");
    let mut params = std::ptr::null_mut();
    // SAFETY: a map of ours, given back at the end.
    unsafe {
        assert_eq!(allocate(&mut params), SUCCESS);
        let map = Map { params, layout };
        assert_eq!(map.get_u32(c"Width"), None);
        map.set_u32(c"Width", 1280);
        map.set_u32(c"Width", 1920);
        map.set_i32(c"Reset", -1);
        map.set_f32(c"MV.Scale.X", -2.5);
        map.set_resource(c"Color", 0x1234_5678_9abc_usize as *mut c_void);
        let matrix: [f32; 16] = std::array::from_fn(|i| i as f32);
        map.set_pointer(c"WorldToViewMatrix", matrix.as_ptr().cast());
        let values = Values::of(params);
        assert_eq!((map.get_u32(c"Width"), map.get_i32(c"Reset")), (Some(1920), Some(-1)));
        assert_eq!((values.f32(c"MV.Scale.X", 1.0), values.f32(c"MV.Scale.Y", 1.0)), (-2.5, 1.0));
        assert_eq!(values.texture(c"Color", READ).resource as usize, 0x1234_5678_9abc);
        assert!(values.texture(c"Depth", READ).resource.is_null());
        assert_eq!(values.matrix(c"WorldToViewMatrix"), matrix);
        map.set_pointer(c"WorldToViewMatrix", std::ptr::null());
        assert_eq!(values.matrix(c"WorldToViewMatrix"), [0.0; 16]);
        assert_eq!(destroy(params), SUCCESS);
    }
}

#[test]
fn creation_flags_and_presets_are_translated() {
    // What the game asks for: HDR, small vectors, inverted depth, its own exposure.
    assert_eq!(sr_flags(0x4b), SR_HDR | SR_MV_LOW_RES | SR_DEPTH_INVERTED | SR_AUTO_EXPOSURE);
    assert_eq!(sr_flags(0x04), SR_MV_JITTERED);
    assert_eq!([0, 10, 11, 12, 13].map(sr_preset), [0, 0, 0, 1, 2]);
    let params = Values::allocate();
    // SAFETY: a map of ours, given back at the end.
    unsafe {
        let map = Values::of(params);
        for (name, value) in [(c"DLSS.Feature.Create.Flags", 0x0b), (c"DLSS.Use.HW.Depth", 1), (c"DLSS.Roughness.Mode", 1)] {
            map.set(name, value);
        }
        assert_eq!(rr_flags(map), RR_HW_DEPTH | RR_DEPTH_INVERTED | RR_ROUGHNESS_PACKED);
        map.set(c"Reset", 1);
        assert_ne!(rr_flags(map) & RR_RESET, 0);
        destroy(params);
    }
}
