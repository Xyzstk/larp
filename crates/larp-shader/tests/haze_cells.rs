//! `haze_cells` (`shaders/replace/haze_cells.hlsli`): which cells of the water's haze volumes a group of
//! 8 x 8 pixels stores. A cell that no group stores has no haze, one that two groups store depends on
//! which of them came last.

const WATER: &str = include_str!("../../../shaders/replace/926c46bab3b86bd6.compute.hlsl");

/// The code of `source`: no comments, no space around a line.
fn code(source: &str) -> String {
    let lines = source.lines().map(|line| line.split("//").next().unwrap_or_default().trim());
    lines.filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_water_stores_its_haze_in_every_cell_of_the_group() {
    let water = code(WATER);
    for part in [
        "#include \"haze_cells.hlsli\"",
        "k.fx = haze_cells(uint(lmul(c1d0.x, k.u)), gid.x, asfloat(cbv_u(b1e0, 0x28u)), c1d0.x);",
        "k.fy = haze_cells(uint(lmul(c1d0.y, k.v)), gid.y, asfloat(cbv_u(b1e0, 0x2cu)), c1d0.y);",
        "for (uint y = fy.x; y < fy.y; y++) {\n\
         for (uint x = fx.x; x < fx.y; x++) {\n\
         v120[uint3(x, y, uint(z))] = float4(aS, 0.0f);\n\
         v140[uint3(x, y, uint(z))] = float4(aT, 0.0f);\n\
         }\n}",
    ] {
        assert_eq!(water.matches(part).count(), 1, "{part}");
    }
    // Nothing else stores into the two volumes.
    for volume in ["v120[", "v140["] {
        assert_eq!(water.matches(volume).count(), 1, "{volume}");
    }
}

/// Runs the header's own code on every adapter there is, for one axis each of several images and volumes.
#[cfg(windows)]
#[test]
fn every_cell_is_stored_by_one_group_and_a_coarse_volume_as_the_title_does() {
    const CELLS: &str = include_str!("../../../shaders/replace/haze_cells.hlsli");
    // (pixels, cells) of an axis. First more cells than groups, then a cell for each group or fewer.
    const FINE: [(u32, u32); 10] = [
        (960, 160),
        (540, 91),
        (1114, 160),
        (626, 91),
        (1920, 480),
        (1080, 136),
        (853, 853),
        (2560, 321),
        (3840, 1920),
        (541, 69),
    ];
    const COARSE: [(u32, u32); 7] = [(960, 120), (540, 68), (1114, 140), (626, 79), (1920, 160), (1080, 91), (8, 1)];
    /// Groups the probe runs for each axis; the largest image has 480.
    const GROUPS: usize = 512;
    /// What the probe hands in as the title's own cell; no volume above is this wide.
    const OWN: u32 = 5000;

    let axes: Vec<(u32, u32)> = FINE.iter().chain(&COARSE).copied().collect();
    let table: Vec<String> = axes
        .iter()
        .map(|&(pixels, cells)| format!("uint2({:#x}u, {cells}u)", (1.0 / pixels as f32).to_bits()))
        .collect();
    let probe = format!(
        "{CELLS}\n\
         RWByteAddressBuffer found : register(u0);\n\
         static const uint2 AXES[{count}] = {{ {table} }};\n\
         [RootSignature(\"UAV(u0)\")]\n\
         [numthreads(64, 1, 1)]\n\
         void main(uint3 id : SV_DispatchThreadID)\n\
         {{\n\
             uint2 axis = AXES[id.y];\n\
             uint2 cells = haze_cells({OWN}u + id.x, id.x, asfloat(axis.x), float(axis.y));\n\
             found.Store2((id.y * {GROUPS}u + id.x) * 8u, cells);\n\
         }}\n",
        count = axes.len(),
        table = table.join(", "),
    );
    let program = match probe::compile(&probe) {
        Ok(program) => program,
        Err(why) => {
            eprintln!("the cells of the groups were not computed: {why}");
            return;
        }
    };
    let runs = probe::run(&program, [(GROUPS / 64) as u32, axes.len() as u32, 1], axes.len() * GROUPS * 2);
    if runs.is_empty() {
        eprintln!("the cells of the groups were not computed: no adapter with shader model 6");
    }
    for (adapter, words) in runs {
        eprintln!("ran on {adapter}");
        for (at, &(pixels, cells)) in axes.iter().enumerate() {
            let groups = pixels.div_ceil(8) as usize;
            let ranges: Vec<(u32, u32)> =
                words[at * GROUPS * 2..][..groups * 2].chunks_exact(2).map(|range| (range[0], range[1])).collect();
            let what = format!("{adapter}: {cells} cells on {pixels} pixels");
            if at >= FINE.len() {
                for (group, &range) in ranges.iter().enumerate() {
                    let own = OWN + group as u32;
                    assert_eq!(range, (own, own + 1), "{what}, group {group}");
                }
                continue;
            }
            let mut stored = vec![0u32; cells as usize];
            for (group, &(first, end)) in ranges.iter().enumerate() {
                assert!(first <= end && end <= cells, "{what}, group {group}: {first}..{end}");
                stored[first as usize..end as usize].iter_mut().for_each(|n| *n += 1);
            }
            assert!(stored.iter().all(|&n| n == 1), "{what}: stored {stored:?} times");
        }
    }
}

#[cfg(windows)]
mod probe {
    use std::mem::ManuallyDrop;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    /// The dxc named in `DXC`, else the newest of the Windows SDKs.
    fn dxc() -> Option<PathBuf> {
        if let Some(named) = std::env::var_os("DXC").filter(|v| !v.is_empty()) {
            return Some(named.into());
        }
        let kits = std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin").ok()?;
        kits.flatten().map(|kit| kit.path().join("x64").join("dxc.exe")).filter(|exe| exe.is_file()).max()
    }

    /// `source` compiled as a compute shader; an error where there is no compiler to run.
    pub fn compile(source: &str) -> Result<Vec<u8>, String> {
        let dxc = dxc().ok_or("no dxc.exe in DXC or the Windows SDKs")?;
        let since = std::time::UNIX_EPOCH.elapsed().map_err(|e| e.to_string())?;
        let dir = std::env::temp_dir().join(format!("larp-haze-cells-{}-{}", std::process::id(), since.as_nanos()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let (from, to) = (dir.join("probe.hlsl"), dir.join("probe.dxil"));
        std::fs::write(&from, source).map_err(|e| format!("{}: {e}", from.display()))?;
        let ran = Command::new(&dxc)
            .args(["-nologo", "-T", "cs_6_0", "-E", "main", "-HV", "2021", "-O3"])
            .arg(&from)
            .arg("-Fo")
            .arg(&to)
            .output();
        let program = std::fs::read(&to);
        let _ = std::fs::remove_dir_all(&dir);
        let ran = ran.map_err(|e| format!("{}: {e}", dxc.display()))?;
        assert!(ran.status.success(), "dxc: {}", String::from_utf8_lossy(&ran.stderr));
        program.map_err(|e| e.to_string())
    }

    /// Runs `program` (its root signature: a UAV at `u0`) on each adapter with shader model 6 and on the
    /// software one: the adapter's name and the first `words` words of the buffer.
    pub fn run(program: &[u8], groups: [u32; 3], words: usize) -> Vec<(String, Vec<u32>)> {
        let mut done = Vec::new();
        // SAFETY: plain enumeration; every pointer is a live local.
        unsafe {
            let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) else {
                return done;
            };
            let mut adapters: Vec<IDXGIAdapter1> = Vec::new();
            for at in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(at) else { break };
                let software = adapter.GetDesc1().is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
                if !software {
                    adapters.push(adapter);
                }
            }
            adapters.extend(factory.EnumWarpAdapter::<IDXGIAdapter1>());
            for adapter in adapters {
                let Ok(desc) = adapter.GetDesc1() else { continue };
                let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_owned();
                let mut device: Option<ID3D12Device> = None;
                if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                    continue;
                }
                let Some(device) = device else { continue };
                let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_0 };
                let size = size_of_val(&model) as u32;
                let asked = device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size);
                if asked.is_err() || model.HighestShaderModel.0 < D3D_SHADER_MODEL_6_0.0 {
                    eprintln!("{name}: no shader model 6");
                    continue;
                }
                let read = on_device(&device, program, groups, words);
                done.push((name, read));
            }
        }
        done
    }

    /// # Safety
    /// `program` is a compute shader with a root signature of one UAV, of which it writes `words` words.
    unsafe fn on_device(device: &ID3D12Device, program: &[u8], groups: [u32; 3], words: usize) -> Vec<u32> {
        let bytes = (words * 4) as u64;
        let buffer = |kind, flags, state| {
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation into an out pointer of ours.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
                .expect("a buffer");
            made.expect("a buffer")
        };
        let writable = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let found = buffer(D3D12_HEAP_TYPE_DEFAULT, writable, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: a live device; every resource lives past the fence's wait; the read is of the mapped range.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, program).expect("the probe's root signature");
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: program.as_ptr().cast(), BytecodeLength: program.len() },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateComputePipelineState(&desc).expect("the probe's pipeline");
            let kind = D3D12_COMMAND_LIST_TYPE_COMPUTE;
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, kind, &allocator, &pipeline).expect("a list");
            list.SetComputeRootSignature(&root);
            list.SetComputeRootUnorderedAccessView(0, found.GetGPUVirtualAddress());
            list.Dispatch(groups[0], groups[1], groups[2]);
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&found),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
                ..Default::default()
            }]);
            list.CopyResource(&readback, &found);
            list.Close().expect("the list");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
            queue.Signal(&fence, 1).expect("the signal");
            let end = Instant::now() + Duration::from_secs(30);
            while fence.GetCompletedValue() == 0 {
                assert!(Instant::now() < end, "the probe did not end");
                std::thread::sleep(Duration::from_millis(1));
            }
            device.GetDeviceRemovedReason().expect("the device");
            let mut mapped = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut mapped)).expect("the buffer mapped");
            let read = std::slice::from_raw_parts(mapped.cast::<u32>(), words).to_vec();
            readback.Unmap(0, None);
            read
        }
    }
}
