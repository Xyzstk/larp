# caps-probe

A one-file D3D12 capability probe, for unsupported-GPU reports.

`play.log` can say *that* pipelines were refused. It cannot say whether the adapter lacks a
capability, or whether the runtime failed to expose one it has. This prints the feature fields
`crates/larp-gpu/src/host.rs` gates on, once against the inbox `d3d12.dll` and once through the
Agility runtime that ships in `bin\D3D12\`.

## Build

```bat
cl /nologo /EHsc /std:c++17 /O2 probe.cpp /link d3d12.lib dxgi.lib
```

Any recent Visual Studio / Build Tools prompt. No crate, no workspace member.

## Run

```bat
probe.exe            :: inbox d3d12.dll
probe.exe agility    :: needs D3D12\D3D12Core.dll beside probe.exe
probe.exe ver        :: the D3D12SDKVersion that D3D12Core.dll exports
```

For `agility`, copy `D3D12Core.dll` into `D3D12\` next to the exe and make sure
`D3D12SDKVersion` in the source holds the value `probe.exe ver` prints. A mismatch comes back as
`0x887e0003` (`DXGI_ERROR_SDK_COMPONENT_MISSING`) from `D3D12CreateDevice`.

## Which adapter it reports

It makes the same choice `create_host_device()` makes: `IDXGIFactory6::EnumAdapterByGpuPreference(
..., DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)`, software adapters skipped, first candidate that
creates a device with enhanced barriers, falling back to adapter 0 if no candidate passes. On a
hybrid machine adapter 0 is often the iGPU, so this matters: reporting the iGPU's capabilities
while the title runs on the dGPU would point triage at the wrong device. The `selection` line says
which path was taken and `adapter_luid` identifies the adapter, so a report can be compared with
the `host device: selected high-performance adapter` line in `play.log`.

D3D12 is loaded with `LoadLibraryW` and `GetProcAddress` rather than linked: a static import loads
`d3d12.dll` during process start-up, before `main()` can set `D3D12SDKVersion`, which silently turns
the `system` mode into the Agility one.

## Reading it

Where each key is checked, by function, in `crates/larp-gpu/src/host.rs` unless the row names
another file. Line numbers there move with most changes, so search for the function name:

| key | gate | where |
|---|---|---|
| `HighestShaderModel` | must be ≥ 6.6 | `mesh_shaders_supported`, through `require_shader_caps`; for the shader tests, `Host::new` in `crates/larp-shader/src/emit/host.rs` |
| `EnhancedBarriersSupported` | must be 1 | `enhanced_barriers`, from `create_host_device` |
| `BarycentricsSupported` | refusable, 101 pixel PSOs when 0 | `barycentrics_supported`, through `require_shader_caps` |
| `MeshShaderTier` | refusable, whole scene when 0 | `mesh_shaders_supported`, through `require_shader_caps` |
| `RaytracingTier` | refusable, 45 compute PSOs below 1.1 | `raytracing_tier`, through `require_ray_queries` |
| `WaveLaneCount*` | codegen only | `create` (the `host device: wave lanes` log line) |
| `DepthBoundsTestSupported`, `RelaxedFormatCastingSupported` | behaviour only | `Host::depth_bounds`, `Host::format_casting` |

`(query failed)` on `EnhancedBarriersSupported` means the runtime is older than the struct, not
that the adapter lacks it — the inbox runtime on Windows 10 does this, and it is also why the
inbox run falls back to `selection = default adapter 0`.

## What it printed on an "unsupported" card

RX 5700 XT 8 GB (RDNA 1, `0x731f`), Windows 10 19045, driver `32.0.21045.29003`:

| | inbox `d3d12.dll` | Agility `1.620.2` |
|---|---|---|
| `HighestShaderModel` | `0x65 (6.5)` | `0x68 (6.8)` |
| `EnhancedBarriersSupported` | query failed | 1 |
| `BarycentricsSupported` | 0 | 0 |
| `RaytracingTier` | 0.0 | 0.0 |
| `MeshShaderTier` | 0 | 0 |

The two columns are the point: the runtime changes, the three hardware zeros do not. A report
that only quotes `play.log` cannot tell those apart.

## Licence

GPL-3.0-or-later, like the rest of the repository. Source only, no binaries.
