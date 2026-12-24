use super::*;
use crate::neuralhub::HOST;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("vodka-ngx-amd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn staging_renames_the_library_and_follows_what_is_installed() {
    let from = Folder::new("from");
    let host = from.file(HOST, "library");
    let sr = from.file("nvngx_dlss.dll", "sr");
    let fg = from.file("nvngx_dlssg.dll", "fg");
    let to = from.0.join("stage");
    let models = |fg: Option<&PathBuf>| {
        [("nvngx_dlss.dll", Some(sr.clone())), ("nvngx_dlssd.dll", None), ("nvngx_dlssg.dll", fg.cloned())]
    };
    let library = stage(&host, &to, &models(Some(&fg)), true).unwrap();
    // Under its own name it would not start.
    assert_ne!(library.file_name().unwrap(), HOST);
    let read = |name: &str| std::fs::read_to_string(to.join(name)).ok();
    assert_eq!(std::fs::read_to_string(&library).unwrap(), "library");
    assert_eq!(read("nvngx_dlss.dll").as_deref(), Some("sr"));
    assert_eq!(read("nvngx_dlssd.dll"), None);
    assert!(read("neuralhub.ini").unwrap().contains("[FrameGeneration]\nProvider=DLSS-FG"));

    // The next start has a newer library, and no frame generation package.
    std::fs::remove_file(&host).unwrap();
    std::fs::write(&host, "newer library").unwrap();
    let library = stage(&host, &to, &models(None), false).unwrap();
    assert_eq!(std::fs::read_to_string(&library).unwrap(), "newer library");
    assert_eq!(read("nvngx_dlssg.dll"), None);
    assert!(read("neuralhub.ini").unwrap().contains("[FrameGeneration]\nProvider=Off"));
    // The player's own files are left as they were.
    assert_eq!(std::fs::read_to_string(&fg).unwrap(), "fg");
}

#[test]
fn raw_reflections_are_prepared_only_where_dlss_will_answer() {
    for chosen in [false, true] {
        assert!(answers(&State::Active, chosen) && answers(&State::BuiltIn, chosen));
        // Auto is FSR on a Radeon, which cannot clean them.
        assert_eq!(answers(&State::NotLoaded, chosen), chosen);
        for state in [State::NotRadeon, State::NotInstalled, State::Failed(String::new())] {
            assert!(!answers(&state, chosen), "{state:?}");
        }
    }
}

#[test]
fn an_installed_neuralhub_is_kept_unless_vodkas_own_runtimes_are_asked_for() {
    for (asked, packaged, neuralhub, built_in) in [
        (None, true, true, false),
        (Some("built-in"), true, true, true),
        (Some(" Built-In "), true, true, true),
        (None, true, false, true),
        (Some(""), true, true, false),
        (Some("neuralhub"), true, true, false),
        (Some(" NeuralHub "), true, true, false),
        // Asked for, but gone: the other one rather than nothing.
        (Some("built-in"), false, true, false),
        (None, false, true, false),
        (Some("neuralhub"), true, false, true),
        (None, false, false, true),
    ] {
        assert_eq!(picks_built_in(asked, packaged, neuralhub), built_in, "{asked:?} {packaged} {neuralhub}");
    }
}

#[test]
fn nothing_loads_unless_dlss_was_chosen() {
    load(false, true);
    assert!(LOADED.get().is_none() && !active() && !frames());
    // And whatever the card, there is a reason to show.
    assert!(missing().is_some());
}

/// Streamline's frame generation on the card, at every rate VODKA offers.
/// It shows a small window, which needs the focus: Streamline generates
/// nothing for one in the background. The packages are read from `LARP_DLSS_PATH` and `LARP_STREAMLINE_DIR`.
#[test]
#[ignore = "requires a Radeon, NeuralHub, DLSS and Streamline, and the process to itself"]
fn dlss_generates_frames_on_a_radeon() {
    use crate::host::transition;
    use crate::streamline::{self, Constants, Extent, Tag};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*, Dxgi::*};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{Interface, w};

    crate::dlssfg::ask_generator(Some(1));
    crate::dlssfg::ask(3);
    let host = crate::host::host().unwrap();
    let device = &host.device;
    assert_eq!(state(), State::Active);
    assert!(streamline::active(), "{:?}", streamline::status());
    println!("{}", crate::dlss::prepare().unwrap());
    assert!(crate::dlss::rr_available());

    const SIZE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let whole = Extent { top: 0, left: 0, width: SIZE[0], height: SIZE[1] };
    // SAFETY: a window and D3D12 objects of this test, which all outlive the
    // fence of the last list that names them.
    unsafe {
        let window: HWND = CreateWindowExW(
            WS_EX_TOPMOST,
            w!("STATIC"),
            w!("VODKA DLSS test"),
            WS_POPUP | WS_VISIBLE,
            40,
            40,
            SIZE[0] as i32,
            SIZE[1] as i32,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let _ = SetForegroundWindow(window);
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
        let plain: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let factory = streamline::upgrade_factory(&plain).unwrap();
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: SIZE[0],
            Height: SIZE[1],
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: streamline::buffers(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let chain: IDXGISwapChain3 =
            factory.CreateSwapChainForHwnd(&queue, window, &desc, None, None).unwrap().cast().unwrap();
        let texture = |format| {
            let mut made: Option<ID3D12Resource> = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(SIZE[0]),
                Height: SIZE[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut made)
                .unwrap();
            made.unwrap()
        };
        let (color, depth, vectors) =
            (texture(format), texture(DXGI_FORMAT_R32_FLOAT), texture(DXGI_FORMAT_R16G16_FLOAT));
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 3,
                ..Default::default()
            })
            .unwrap();
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let rtv = |slot: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + slot * step,
        };
        for (slot, target) in [&color, &depth, &vectors].into_iter().enumerate() {
            device.CreateRenderTargetView(target, None, rtv(slot));
        }
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
        list.Close().unwrap();
        assert!(streamline::reflex_mode(1, 0));
        let formats = streamline::normalize_dlssg_formats(format, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT);
        let (read, target) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let mut frame = 0u64;
        let mut run = |each: Option<u32>, frames: u32| {
            let (mut shown, mut most, mut bad, mut behind) = (0, 0, 0, 0);
            let began = std::time::Instant::now();
            for n in 0..frames {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                frame += 1;
                streamline::reflex_sleep(frame);
                (0..=2).for_each(|kind| drop(streamline::marker(kind, frame)));
                let taken = streamline::dlssg(each.map(|_| formats), each.unwrap_or(1), false);
                assert_eq!(taken, Some(each.unwrap_or(1)));
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                list.ClearRenderTargetView(rtv(0), &[0.1, 0.2, 0.3, 1.0], None);
                let left = (frame * 8 % 1000) as i32;
                let bar = windows::Win32::Foundation::RECT { left, top: 200, right: left + 120, bottom: 500 };
                list.ClearRenderTargetView(rtv(0), &[0.9, 0.7, 0.2, 1.0], Some(&[bar]));
                list.ClearRenderTargetView(rtv(1), &[0.5; 4], None);
                list.ClearRenderTargetView(rtv(2), &[0.0; 4], None);
                // The bar's own motion, back to where it was, in pixels.
                list.ClearRenderTargetView(rtv(2), &[-8.0, 0.0, 0.0, 0.0], Some(&[bar]));
                let back: ID3D12Resource = chain.GetBuffer(chain.GetCurrentBackBufferIndex()).unwrap();
                list.ResourceBarrier(&[
                    transition(&color, target, read),
                    transition(&depth, target, read),
                    transition(&vectors, target, read),
                    transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(&back, &color);
                list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)]);
                let (near, far, fov, aspect) = (0.1f32, 1000.0f32, 1.0f32, SIZE[0] as f32 / SIZE[1] as f32);
                let (y, a) = (1.0 / (fov * 0.5).tan(), far / (far - near));
                let mut constants = Constants::default();
                constants.view_to_clip =
                    [[y / aspect, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, -near * a, 0.0]];
                constants.clip_to_view = [
                    [aspect / y, 0.0, 0.0, 0.0],
                    [0.0, 1.0 / y, 0.0, 0.0],
                    [0.0, 0.0, 0.0, -1.0 / (near * a)],
                    [0.0, 0.0, 1.0, 1.0 / near],
                ];
                constants.mvec_scale = [1.0 / SIZE[0] as f32, 1.0 / SIZE[1] as f32];
                (constants.near, constants.far, constants.fov, constants.aspect) = (near, far, fov, aspect);
                constants.reset = u8::from(n == 0);
                assert!(streamline::set_constants(frame, &constants));
                let tag = |texture| Tag { texture, state: read.0 as u32, extent: whole };
                assert!(streamline::tag(frame, &list, tag(&depth), tag(&vectors), Some(tag(&color)), None));
                list.ResourceBarrier(&[
                    transition(&color, read, target),
                    transition(&depth, read, target),
                    transition(&vectors, read, target),
                ]);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                (3..=4).for_each(|kind| drop(streamline::marker(kind, frame)));
                chain.Present(0, DXGI_PRESENT(0)).ok().unwrap();
                streamline::marker(5, frame);
                queue.Signal(&fence, frame).unwrap();
                while fence.GetCompletedValue() < frame {
                    device.GetDeviceRemovedReason().unwrap();
                    std::thread::yield_now();
                }
                std::thread::sleep(std::time::Duration::from_millis(12));
                let (status, count, can) = streamline::dlssg_state().unwrap();
                shown += count;
                behind += u32::from(GetForegroundWindow() != window);
                most = most.max(can);
                bad |= status;
            }
            println!(
                "generated to each: {each:?}; {frames} frames presented, {shown} shown, most {most}, status {bad:#x}, {behind} without the focus, {:.2} s",
                began.elapsed().as_secs_f32()
            );
            assert!(each.is_none() || behind == 0, "the window lost the focus for {behind} frames, run this again");
            (shown, most, bad)
        };
        let off = run(None, 60);
        assert!(off.0 <= 61, "{off:?}");
        assert_eq!(GetForegroundWindow(), window, "the window did not get the focus");
        for each in 1..=3 {
            let (shown, most, bad) = run(Some(each), 120);
            assert_eq!(bad, 0);
            assert!(most >= 3, "{most}");
            // The first few frames after a change are not generated to.
            assert!(shown >= (each + 1) * 100, "{shown} shown at {}x", each + 1);
        }
        run(None, 30);
        let _ = DestroyWindow(window);
        device.GetDeviceRemovedReason().unwrap();
    }
}
