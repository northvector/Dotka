//! On the card, with `LARP_OPENNR_PATH` and `LARP_DLSS_PATH` set and
//! `LARP_CACHE_DIR` a folder of its own:
//! `cargo test -p larp-gpu --lib opennr -- --ignored --test-threads=1`
//!
//! A pattern whose right answer is known goes through each network and is read
//! back, so a motion vector of the wrong sign or scale fails.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::dlss::{Map, Params};
use crate::host::{Host, HostList, transition};

const OUTPUT: [u32; 2] = [1920, 1080];
const RENDER: [u32; 2] = [960, 540];
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

fn host() -> &'static Host {
    let host = crate::host::host().expect("D3D12 device");
    super::load().expect("the package");
    host
}

/// Smooth waves with no period a small wrong shift would hide behind, at a
/// place in output pixels.
fn wave(x: f32, y: f32, channel: usize) -> f32 {
    let c = channel as f32;
    let a = (x / (37.0 + 5.0 * c) + c).sin() * (y / 53.0).cos();
    let b = (x / 191.0 - y / 97.0 + c).sin();
    0.4 + 0.2 * a + 0.12 * b
}

fn buffer(host: &Host, kind: D3D12_HEAP_TYPE, bytes: u64) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let state = if kind == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COPY_DEST };
    let mut made = None;
    // SAFETY: plain object creation.
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.unwrap();
    made.unwrap()
}

/// Copies between `texture`, in the state of a copy, and `rows`.
fn copy(host: &Host, list: &HostList, texture: &ID3D12Resource, rows: &ID3D12Resource, upload: bool) {
    let mut placed = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    // SAFETY: live resources; the locations borrow them for the call.
    unsafe {
        host.device.GetCopyableFootprints(&texture.GetDesc(), 0, 1, 0, Some(&mut placed), None, None, None);
        let of_rows = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(rows),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: placed },
        };
        let of_texture = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let (to, from) = if upload { (&of_texture, &of_rows) } else { (&of_rows, &of_texture) };
        list.list.CopyTextureRegion(to, 0, 0, 0, from, None);
    }
}

/// Runs what `record` records and waits for it.
fn run(host: &Host, record: impl FnOnce(&HostList)) {
    let list = host.new_list().unwrap();
    record(&list);
    // A list without work is not sent.
    list.note_gpu_work();
    list.close();
    host.wait_for_test(&[&list]);
    list.release();
}

fn pitch(width: u32, texel: usize) -> usize {
    (width as usize * texel).next_multiple_of(256)
}

/// A texture of `size` with `texel` of each place, resting in [`READ`].
fn filled<const N: usize>(host: &Host, size: [u32; 2], format: DXGI_FORMAT, texel: impl Fn(u32, u32) -> [u8; N]) -> ID3D12Resource {
    let texture = crate::rr::test_texture(&host.device, size, format).unwrap();
    let row = pitch(size[0], N);
    let rows = buffer(host, D3D12_HEAP_TYPE_UPLOAD, (row * size[1] as usize) as u64);
    let mut at = std::ptr::null_mut();
    // SAFETY: an upload buffer of `row` bytes to each row.
    unsafe {
        rows.Map(0, None, Some(&mut at)).unwrap();
        for y in 0..size[1] {
            for x in 0..size[0] {
                at.cast::<u8>().add(y as usize * row + x as usize * N).cast::<[u8; N]>().write_unaligned(texel(x, y));
            }
        }
        rows.Unmap(0, None);
    }
    run(host, |list| {
        // SAFETY: a new texture in the state `test_texture` leaves it in.
        unsafe { list.list.ResourceBarrier(&[transition(&texture, D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]) };
        copy(host, list, &texture, &rows, true);
        // SAFETY: as above.
        unsafe { list.list.ResourceBarrier(&[transition(&texture, D3D12_RESOURCE_STATE_COPY_DEST, READ)]) };
    });
    texture
}

fn written(host: &Host, size: [u32; 2], format: DXGI_FORMAT) -> ID3D12Resource {
    let texture = crate::rr::test_texture(&host.device, size, format).unwrap();
    run(host, |list| {
        // SAFETY: as in `filled`.
        unsafe { list.list.ResourceBarrier(&[transition(&texture, D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE, WRITE)]) };
    });
    texture
}

/// Decibels of `texture`, resting in [`WRITE`], against the wave moved by `shift`, away from the edges.
fn psnr<const N: usize>(host: &Host, texture: &ID3D12Resource, shift: f32, read: impl Fn([u8; N]) -> [f32; 3]) -> f32 {
    let row = pitch(OUTPUT[0], N);
    let rows = buffer(host, D3D12_HEAP_TYPE_READBACK, (row * OUTPUT[1] as usize) as u64);
    run(host, |list| {
        // SAFETY: a texture in the state named.
        unsafe { list.list.ResourceBarrier(&[transition(texture, WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE)]) };
        copy(host, list, texture, &rows, false);
        // SAFETY: as above.
        unsafe { list.list.ResourceBarrier(&[transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, WRITE)]) };
    });
    let mut at = std::ptr::null_mut();
    let (mut sum, mut count) = (0f64, 0f64);
    // SAFETY: a readback buffer of `row` bytes to each row, whose copy has run.
    unsafe {
        rows.Map(0, None, Some(&mut at)).unwrap();
        for y in (64..OUTPUT[1] - 64).step_by(3) {
            for x in (64..OUTPUT[0] - 64).step_by(3) {
                let texel = read(at.cast::<u8>().add(y as usize * row + x as usize * N).cast::<[u8; N]>().read_unaligned());
                for (channel, value) in texel.into_iter().enumerate() {
                    let right = wave(x as f32 + 0.5 - shift, y as f32 + 0.5, channel);
                    sum += f64::from(value - right).powi(2);
                    count += 1.0;
                }
            }
        }
        rows.Unmap(0, None);
    }
    (-10.0 * (sum / count).max(1e-12).log10()) as f32
}

fn half(value: f32) -> [u8; 2] {
    // Every value here is a normal half: between 2^-14 and 65504, or zero.
    let bits = value.to_bits();
    let small = if value == 0.0 { 0 } else { ((bits >> 16) & 0x8000) | (((bits & 0x7fff_ffff) - 0x3800_0000 + 0x1000) >> 13) };
    (small as u16).to_le_bytes()
}

fn from_half([a, b]: [u8; 2]) -> f32 {
    let bits = u32::from(u16::from_le_bytes([a, b]));
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let (exponent, fraction) = ((bits >> 10) & 31, (bits & 0x3ff) as f32 / 1024.0);
    sign * if exponent == 0 { fraction * 2f32.powi(-14) } else { (1.0 + fraction) * 2f32.powi(exponent as i32 - 15) }
}

fn halves(v: [f32; 4]) -> [u8; 8] {
    let mut out = [0; 8];
    v.iter().zip(out.chunks_mut(2)).for_each(|(v, o)| o.copy_from_slice(&half(*v)));
    out
}

/// Runs `feature` (1 upscales, 13 is Ray Reconstruction) over a wave that moves
/// by eight output pixels a frame. The decibels of its last frame.
fn upscaled(host: &Host, feature: i32) -> f32 {
    use super::ngx::function;
    type Allocate = unsafe extern "C" fn(*mut *mut Params) -> u32;
    type Create = unsafe extern "C" fn(*mut c_void, i32, *mut Params, *mut *mut c_void) -> u32;
    type Evaluate = unsafe extern "C" fn(*mut c_void, *const c_void, *const Params, *const c_void) -> u32;
    // SAFETY: these functions of ours have these signatures.
    let (init, capability, allocate, destroy, create, evaluate, release) = unsafe {
        use std::mem::transmute;
        (
            transmute::<usize, unsafe extern "C" fn(*const u8, i32, *const u8, *const u16, *mut c_void, u32, *const c_void) -> u32>(
                function(c"NVSDK_NGX_D3D12_Init_ProjectID").unwrap(),
            ),
            transmute::<usize, Allocate>(function(c"NVSDK_NGX_D3D12_GetCapabilityParameters").unwrap()),
            transmute::<usize, Allocate>(function(c"NVSDK_NGX_D3D12_AllocateParameters").unwrap()),
            transmute::<usize, unsafe extern "C" fn(*mut Params) -> u32>(function(c"NVSDK_NGX_D3D12_DestroyParameters").unwrap()),
            transmute::<usize, Create>(function(c"NVSDK_NGX_D3D12_CreateFeature").unwrap()),
            transmute::<usize, Evaluate>(function(c"NVSDK_NGX_D3D12_EvaluateFeature").unwrap()),
            transmute::<usize, unsafe extern "C" fn(*mut c_void) -> u32>(function(c"NVSDK_NGX_D3D12_ReleaseFeature").unwrap()),
        )
    };
    let layout = crate::dlss::probe(allocate, destroy).unwrap();
    let mut params = std::ptr::null_mut();
    // SAFETY: the host's device, and slots of ours.
    unsafe {
        init(std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), host.device.as_raw(), 0, std::ptr::null());
        assert_eq!(capability(&mut params), 1);
    }
    let map = Map { params, layout };
    assert_eq!(map.get_i32(c"SuperSampling.Available"), Some(1));
    assert_eq!(map.get_i32(c"SuperSamplingDenoising.Available"), Some(1));
    let [w, h] = RENDER;
    for (name, value) in [(c"Width", w), (c"Height", h), (c"OutWidth", OUTPUT[0]), (c"OutHeight", OUTPUT[1])] {
        map.set_u32(name, value);
    }
    // HDR, vectors of the render size, inverted depth.
    map.set_i32(c"DLSS.Feature.Create.Flags", 0x0b);
    map.set_u32(c"DLSS.Use.HW.Depth", 1);
    let mut handle = std::ptr::null_mut();
    let started = Instant::now();
    // SAFETY: a map of ours. The list is not read.
    assert_eq!(unsafe { create(std::ptr::null_mut(), feature, params, &mut handle) }, 1);
    eprintln!("feature {feature}: made in {:?}", started.elapsed());
    while super::building(handle as usize) {
        assert!(started.elapsed() < Duration::from_secs(60), "the kernels are not built");
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!("feature {feature}: built after {:?}", started.elapsed());

    let half4 = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let step = 8.0;
    let depth = filled(host, RENDER, DXGI_FORMAT_R32_FLOAT, |_, _| 0.01f32.to_le_bytes());
    let vectors = filled(host, RENDER, half4, |_, _| halves([-step / 2.0, 0.0, 0.0, 0.0]));
    let albedo = filled(host, RENDER, half4, |_, _| halves([0.5, 0.5, 0.5, 1.0]));
    let normals = filled(host, RENDER, half4, |_, _| halves([0.0, 0.0, 1.0, 0.5]));
    let roughness = filled(host, RENDER, DXGI_FORMAT_R32_FLOAT, |_, _| 0.5f32.to_le_bytes());
    let output = written(host, OUTPUT, half4);
    let world_to_view: [f32; 16] = std::array::from_fn(|i| f32::from(u8::from(i % 5 == 0)));
    let view_to_clip: [f32; 16] =
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.78, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.1, 0.0];
    const FRAMES: u32 = 24;
    // Halton's first eight, as render pixels around the middle.
    const JITTER: [[f32; 2]; 8] = [
        [0.0, -0.1667], [-0.25, 0.1667], [0.25, -0.3889], [-0.375, -0.0556],
        [0.125, 0.2778], [-0.125, -0.2778], [0.375, 0.0556], [-0.4375, 0.3889],
    ];
    let mut last = None;
    let mut spent = Duration::ZERO;
    for frame in 0..FRAMES {
        let shift = step * frame as f32;
        let jitter = JITTER[frame as usize % 8];
        let color = filled(host, RENDER, half4, |x, y| {
            let at = |v: u32, j: f32| (v as f32 + 0.5 - j) * 2.0;
            let (x, y) = (at(x, jitter[0]) - shift, at(y, jitter[1]));
            halves([wave(x, y, 0), wave(x, y, 1), wave(x, y, 2), 1.0])
        });
        crate::dlss::set_eval_common(
            &map, color.as_raw(), output.as_raw(), depth.as_raw(), vectors.as_raw(), None,
            jitter, [1.0; 2], RENDER, 16.67, 1.0, frame == 0,
        );
        for (name, guide) in [
            (c"DLSS.Input.DiffuseAlbedo", &albedo), (c"DLSS.Input.SpecularAlbedo", &albedo),
            (c"GBuffer.Normals", &normals), (c"GBuffer.Roughness", &roughness), (c"GBuffer.SpecularMvec", &vectors),
        ] {
            map.set_resource(name, guide.as_raw());
        }
        map.set_pointer(c"WorldToViewMatrix", world_to_view.as_ptr().cast());
        map.set_pointer(c"ViewToClipMatrix", view_to_clip.as_ptr().cast());
        run(host, |list| {
            let started = Instant::now();
            // SAFETY: an open list, and textures in the states `dlss.rs` hands over.
            let result = unsafe { evaluate(list.list.as_raw(), handle, params, std::ptr::null()) };
            spent += started.elapsed();
            super::hold_recorded(list);
            assert_eq!(result, 1, "frame {frame}");
        });
        last = Some(color);
    }
    let quality = psnr(host, &output, step * (FRAMES - 1) as f32, |t: [u8; 8]| {
        [0, 2, 4].map(|i| from_half([t[i], t[i + 1]]))
    });
    eprintln!("feature {feature}: {quality:.1} dB, {:?} to record a frame", spent / FRAMES);
    // More frames than OpenRR has places for: it has to learn that the first are done.
    for frame in 0..160 {
        run(host, |list| {
            // SAFETY: as above, over the last frame's textures.
            let result = unsafe { evaluate(list.list.as_raw(), handle, params, std::ptr::null()) };
            super::hold_recorded(list);
            assert_eq!(result, 1, "repeated frame {frame}");
        });
    }
    // SAFETY: a feature whose lists have run, and a map of ours.
    unsafe {
        assert_eq!(release(handle), 1);
        destroy(params);
    }
    drop(last);
    quality
}

#[test]
#[ignore = "requires a Radeon RX 7000 or 9000 card, the OpenNR package and NVIDIA's DLSS files"]
fn opensr_upscales_what_moves() {
    let quality = upscaled(host(), 1);
    assert!(quality > 30.0, "{quality} dB");
}

#[test]
#[ignore = "requires a Radeon RX 7000 or 9000 card, the OpenNR package and NVIDIA's DLSS files"]
fn openrr_reconstructs_what_moves() {
    let quality = upscaled(host(), 13);
    assert!(quality > 25.0, "{quality} dB");
}

#[test]
#[ignore = "requires a Radeon RX 7000 or 9000 card, the OpenNR package and NVIDIA's DLSS files"]
fn openfg_makes_the_frame_between() {
    use super::fg::{Context, Frame, available};
    let host = host();
    available().unwrap();
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let started = Instant::now();
    let context = Context::make(&host.device, OUTPUT, format, false).unwrap();
    eprintln!("OpenFG: made in {:?}", started.elapsed());
    let step = 24.0;
    let depth = filled(host, RENDER, DXGI_FORMAT_R32_FLOAT, |_, _| 0.01f32.to_le_bytes());
    let vectors = filled(host, RENDER, DXGI_FORMAT_R16G16B16A16_FLOAT, |_, _| halves([-step / 2.0, 0.0, 0.0, 0.0]));
    let output = written(host, OUTPUT, format);
    let identity: [[f32; 4]; 4] = std::array::from_fn(|r| std::array::from_fn(|c| f32::from(u8::from(r == c))));
    const FRAMES: u32 = 6;
    for frame in 0..FRAMES {
        let shift = step * frame as f32;
        let picture = filled(host, OUTPUT, format, |x, y| {
            let at = |channel| (wave(x as f32 + 0.5 - shift, y as f32 + 0.5, channel) * 255.0 + 0.5) as u8;
            [at(0), at(1), at(2), 255]
        });
        run(host, |list| {
            let frame = Frame {
                depth: &depth,
                vectors: &vectors,
                picture: &picture,
                output: &output,
                render: RENDER,
                vectors_scale: [1.0 / RENDER[0] as f32, 1.0 / RENDER[1] as f32],
                clip_to_prev_clip: identity,
                prev_clip_to_clip: identity,
                depth_inverted: true,
                reset: frame == 0,
            };
            context.generate(&list.list, &frame).unwrap();
        });
    }
    let read = |t: [u8; 4]| [t[0], t[1], t[2]].map(|v| f32::from(v) / 255.0);
    let last = step * (FRAMES - 1) as f32;
    let [between, now, before] = [0.5, 0.0, 1.0].map(|back| psnr(host, &output, last - step * back, read));
    eprintln!("OpenFG: {between:.1} dB as the frame between, {now:.1} as this one, {before:.1} as the last");
    assert!(between > 30.0 && between > now + 6.0 && between > before + 6.0);
}

#[test]
#[ignore = "requires a D3D12 device"]
fn a_picture_comes_back_as_it_was_put() {
    let host = crate::host::host().expect("D3D12 device");
    let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let there = filled(host, OUTPUT, format, |x, y| {
        let at = |channel| wave(x as f32 + 0.5, y as f32 + 0.5, channel);
        halves([at(0), at(1), at(2), 1.0])
    });
    run(host, |list| {
        // SAFETY: `filled` leaves it in `READ`.
        unsafe { list.list.ResourceBarrier(&[transition(&there, READ, WRITE)]) };
    });
    let quality = psnr(host, &there, 0.0, |t: [u8; 8]| [0, 2, 4].map(|i| from_half([t[i], t[i + 1]])));
    assert!(quality > 60.0, "{quality} dB");
}
