//! Both of larp's generators on a drawn scene whose inputs are right by construction: a car that stands still on
//! screen over a road that streams past under it, seen from a camera that follows it in a straight line. What a
//! generated frame shows wrong there is the generator's own, not the inputs'.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::host::transition;

const W: usize = 2560;
const H: usize = 1440;
const NEAR: f32 = 0.1;
const FAR: f32 = 1000.0;
/// Half the vertical field of view: 25 degrees.
const HALF_FOV: f32 = 0.436_332_3;
const CAMERA_HEIGHT: f32 = 2.0;
/// The car's rear, in front of the camera; its front; half its width; the bumper's lower edge and the roof.
const REAR: f32 = 6.0;
const FRONT: f32 = 10.0;
const HALF_WIDTH: f32 = 0.95;
const BUMPER: f32 = 0.3;
const ROOF: f32 = 1.4;

#[derive(Clone, Copy, PartialEq)]
enum What {
    Sky,
    Car,
    Road,
}

/// How the scene differs from the plain one.
#[derive(Clone, Copy, Default)]
struct Scene {
    /// The road's way between two of the title's frames.
    step: f32,
    /// The car's shadow on the road, which stays with the car.
    shadow: bool,
    /// The car's motion vectors are those of a thing at rest in the world (wrong on purpose).
    car_as_world: bool,
}

struct Drawn {
    rgb: Vec<[f32; 3]>,
    depth: Vec<f32>,
    /// The title's stencil: 0x42 a car's body, 0x40 its other parts.
    stencil: Vec<u8>,
    vectors: Vec<[f32; 2]>,
    what: Vec<What>,
}

fn focal() -> f32 {
    H as f32 / 2.0 / HALF_FOV.tan()
}

fn hash(x: i32, z: i32) -> f32 {
    let mut n = (x as u32).wrapping_mul(0x9E37_79B1) ^ (z as u32).wrapping_mul(0x85EB_CA77);
    n ^= n >> 15;
    n = n.wrapping_mul(0x2C1B_3C6D);
    n ^= n >> 12;
    n = n.wrapping_mul(0x297A_2D39);
    n ^= n >> 15;
    n as f32 / u32::MAX as f32
}

fn noise(x: f32, z: f32) -> f32 {
    let (xi, zi) = (x.floor(), z.floor());
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let (u, v) = (smooth(x - xi), smooth(z - zi));
    let at = |dx, dz| hash(xi as i32 + dx, zi as i32 + dz);
    (at(0, 0) * (1.0 - u) + at(1, 0) * u) * (1.0 - v) + (at(0, 1) * (1.0 - u) + at(1, 1) * u) * v
}

fn road(x: f32, z: f32, ahead: f32) -> f32 {
    let fade = |cell: f32| (1.0 - ahead * ahead / (focal() * CAMERA_HEIGHT * cell)).clamp(0.0, 1.0);
    let mut c = 0.35;
    for (cell, strength) in [(0.6, 0.14), (0.2, 0.12), (0.07, 0.08)] {
        c += strength * (noise(x / cell, z / cell) - 0.5) * 2.0 * fade(cell);
    }
    // Dashes 0.15 wide, 3 long, every 6: one under the car, one beside it.
    let dash = |at: f32| (x - at).abs() < 0.075 && z.rem_euclid(6.0) < 3.0;
    if dash(0.0) || dash(2.2) { 0.85 } else { c }
}

fn draw(s: Scene, frame: f32) -> Drawn {
    let f = focal();
    let depth_of = |z: f32| NEAR / (FAR - NEAR) * (FAR / z - 1.0);
    let n = W * H;
    let mut out = Drawn { rgb: vec![[0.0; 3]; n], depth: vec![0.0; n], stencil: vec![0; n], vectors: vec![[0.0; 2]; n], what: vec![What::Sky; n] };
    for v in 0..H {
        for u in 0..W {
            let i = v * W + u;
            let (px, py) = (u as f32 + 0.5 - W as f32 / 2.0, v as f32 + 0.5 - H as f32 / 2.0);
            // The car's rear: a plane at REAR with two wheels under it, a little further.
            let (cx, cy) = (px * REAR / f, CAMERA_HEIGHT - py * REAR / f);
            let tread = REAR + 0.2;
            let (wx, wy) = (px * tread / f, CAMERA_HEIGHT - py * tread / f);
            let body = cx.abs() < HALF_WIDTH && cy > BUMPER && cy < ROOF;
            let wheel = (wx.abs() - 0.75).abs() < 0.12 && wy > 0.0 && wy <= BUMPER + 0.05;
            if body || wheel {
                let z = if body { REAR } else { tread };
                let c = if !body {
                    [0.05, 0.05, 0.05]
                } else if cy < BUMPER + 0.25 {
                    [0.75, 0.75, 0.78]
                } else {
                    [0.55 + 0.1 * (cx * 9.0).sin(), 0.08, 0.06]
                };
                out.rgb[i] = c;
                out.depth[i] = depth_of(z);
                out.stencil[i] = if body { 0x42 } else { 0x40 };
                out.what[i] = What::Car;
                if s.car_as_world {
                    let k = z / (z + s.step) - 1.0;
                    out.vectors[i] = [px * k, py * k];
                }
                continue;
            }
            if py <= 0.0 {
                let c = 0.55 + 0.3 * (v as f32 / H as f32);
                out.rgb[i] = [c * 0.8, c * 0.9, c];
                continue;
            }
            let z = CAMERA_HEIGHT * f / py;
            let x = px * z / f;
            let mut c = road(x, z + frame * s.step, z);
            if s.shadow {
                let inside = (HALF_WIDTH + 0.05 - x.abs()).min(z - (REAR - 0.35)).min(FRONT - z);
                c *= 1.0 - 0.8 * (inside / 0.15).clamp(0.0, 1.0);
            }
            out.rgb[i] = [c, c, c * 1.03];
            out.depth[i] = if z < FAR { depth_of(z) } else { 0.0 };
            out.what[i] = What::Road;
            // Where this point of the road was one frame earlier: one step further away.
            let k = z / (z + s.step) - 1.0;
            out.vectors[i] = [px * k, py * k];
        }
    }
    out
}

struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

impl Card {
    fn make(&self, desc: &D3D12_RESOURCE_DESC, kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let mut made = None;
        // SAFETY: plain creation into an out pointer of ours.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }.expect("a resource");
        made.expect("a resource")
    }

    fn texture(&self, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: W as u64,
            Height: H as u32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };
        self.make(&desc, D3D12_HEAP_TYPE_DEFAULT, state)
    }

    fn buffer(&self, bytes: usize, kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        self.make(&desc, kind, state)
    }

    /// Records with `record`, runs it and waits for it.
    fn run<T>(&self, record: impl FnOnce(&ID3D12GraphicsCommandList) -> T) -> T {
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        // SAFETY: a live device and queue; the list has run before anything it names is let go.
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            let out = record(&list);
            list.Close().expect("the list closed");
            self.queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            self.queue.Signal(&fence, 1).expect("the fence signalled");
            let event = CreateEventW(None, false, false, None).expect("an event");
            fence.SetEventOnCompletion(1, event).expect("the fence's event");
            assert_eq!(WaitForSingleObject(event, 60_000).0, 0, "the card did not finish in 60 s");
            let _ = windows::Win32::Foundation::CloseHandle(event);
            out
        }
    }
}

fn placed(buffer: &ID3D12Resource, format: DXGI_FORMAT, pitch: usize) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: W as u32, Height: H as u32, Depth: 1, RowPitch: pitch as u32 },
            },
        },
    }
}

fn plane(texture: &ID3D12Resource, plane: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as in [`placed`].
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane },
    }
}

fn whole(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    plane(texture, 0)
}

const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
/// 2560 pixels of 4 bytes: a multiple of the 256 a row must be.
const PITCH: usize = W * 4;

fn upload<const N: usize>(card: &Card, texture: &ID3D12Resource, at: u32, format: DXGI_FORMAT, texels: &[[u8; N]]) {
    assert_eq!(texels.len(), W * H);
    let buffer = card.buffer(W * N * H, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
    // SAFETY: the mapped range is the buffer's own.
    unsafe {
        let mut mapped = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut mapped)).expect("mapped");
        std::ptr::copy_nonoverlapping(texels.as_ptr(), mapped.cast(), W * H);
        buffer.Unmap(0, None);
    }
    // SAFETY: an open list and live resources, run before they go.
    card.run(|list| unsafe {
        list.ResourceBarrier(&[transition(texture, READ, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list.CopyTextureRegion(&plane(texture, at), 0, 0, 0, &placed(&buffer, format, W * N), None);
        list.ResourceBarrier(&[transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, READ)]);
    });
}

fn read_back(card: &Card, texture: &ID3D12Resource) -> Vec<[u8; 4]> {
    let buffer = card.buffer(PITCH * H, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    // SAFETY: as in [`upload`].
    card.run(|list| unsafe {
        list.ResourceBarrier(&[transition(texture, uav, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyTextureRegion(&placed(&buffer, DXGI_FORMAT_R8G8B8A8_UNORM, PITCH), 0, 0, 0, &whole(texture), None);
        list.ResourceBarrier(&[transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, uav)]);
    });
    let mut out = vec![[0u8; 4]; W * H];
    // SAFETY: the mapped range is the buffer's own.
    unsafe {
        let mut mapped = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut mapped)).expect("mapped");
        std::ptr::copy_nonoverlapping(mapped.cast(), out.as_mut_ptr(), W * H);
        buffer.Unmap(0, None);
    }
    out
}

fn bytes(rgb: &[[f32; 3]]) -> Vec<[u8; 4]> {
    rgb.iter().map(|c| [0, 1, 2, 3].map(|k| if k == 3 { 255 } else { (c[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8 })).collect()
}

fn half(v: f32) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let e = ((b >> 23) & 0xff) as i32 - 112;
    if e <= 0 { sign } else { sign | ((e as u16) << 10) | ((b >> 13) & 0x3ff) as u16 }
}

/// Mean difference of `got` and `want` in 8-bit units over the pixels `of` picks.
fn wrong(got: &[[u8; 4]], want: &[[u8; 4]], of: impl Fn(usize, usize) -> bool) -> f64 {
    let (mut sum, mut n) = (0u64, 0u64);
    for i in 0..W * H {
        if of(i % W, i / W) {
            sum += (0..3).map(|k| u64::from(got[i][k].abs_diff(want[i][k]))).max().unwrap_or(0);
            n += 1;
        }
    }
    sum as f64 / n.max(1) as f64
}

/// Run alone, with `LARP_FSR_PATH` naming the runtime's folder and `FG_SCENE_OUT` one for the pictures.
#[test]
#[ignore = "requires a hardware D3D12 device and AMD's FidelityFX runtime; run alone"]
fn generators_on_a_drawn_drive() {
    // The passes can be swapped only on a device made with a fix asked for (`crate::fgcar::device_made`).
    // SAFETY: set before the host is made, on the one test thread that uses it.
    unsafe { std::env::set_var("LARP_FG_CAR_FIX", "1") };
    let Some(host) = crate::host::host() else {
        eprintln!("skipped: no host GPU here");
        return;
    };
    let device = host.device.clone();
    // SAFETY: a live device.
    let queue = unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }) }.expect("a queue");
    let card = Card { device, queue };
    println!("runtime: {:?}", crate::ffx::prepare(crate::ffx::Library::Amd));
    let folder = std::env::var("FG_SCENE_OUT").ok();
    let picture_format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let none = D3D12_RESOURCE_FLAG_NONE;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let size = [W as u32, H as u32];
    for (name, scene) in [
        ("slow", Scene { step: 0.1, shadow: true, ..Default::default() }),
        ("plain", Scene { step: 1.0, ..Default::default() }),
        ("shadow", Scene { step: 1.0, shadow: true, ..Default::default() }),
        ("carworld", Scene { step: 1.0, shadow: true, car_as_world: true }),
    ] {
        let truth = draw(scene, 3.5);
        let want = bytes(&truth.rgb);
        let last = bytes(&draw(scene, 4.0).rgb);
        let depth = card.texture(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, READ);
        let vectors = card.texture(DXGI_FORMAT_R16G16_FLOAT, none, READ);
        let picture = card.texture(picture_format, none, READ);
        let output = card.texture(picture_format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, uav);
        // Behind the bumper with the car's mark ("fsr-car"), for "fsr-lost" to be told from.
        let mut marked = None;
        for (generator, car, edge) in [
            ("mvfg", false, false),
            ("fsr", false, false),
            ("fsr-car", true, false),
            ("fsr-lost", true, false),
            ("fsr-edge", false, true),
        ] {
            let mvfg = (generator == "mvfg").then(|| crate::mvfg::Context::make(size, picture_format, size).expect("MVFG"));
            let fsr = (generator != "mvfg").then(|| {
                let flags = crate::fsrfg::flags(true, false, false, picture_format);
                let fixes = crate::fgcar::swap::Wanted { car, edge };
                crate::fsrfg::Context::make_fixed(crate::ffx::Library::Amd, size, picture_format, size, flags, fixes)
            });
            let fsr = match fsr {
                Some(Err(why)) => {
                    println!("{name}: no FSR: {why}");
                    continue;
                }
                Some(Ok(c)) => Some(c),
                None => None,
            };
            if let Some(c) = &fsr {
                println!("{name} {generator}: provider {}, swapped {:?}", c.provider, c.patched);
                assert_eq!((c.patched.disocclusion, c.patched.interpolation), (car, car || edge), "AMD's passes were not known");
            }
            let mut mask = car.then(|| crate::fgcar::mask::Mask::new(size).expect("a mask"));
            for frame in 0..=4 {
                let d = draw(scene, frame as f32);
                upload(&card, &picture, 0, picture_format, &bytes(&d.rgb));
                upload(&card, &depth, 0, DXGI_FORMAT_R32_FLOAT, &d.depth.iter().map(|v| v.to_ne_bytes()).collect::<Vec<_>>());
                upload(&card, &depth, 1, DXGI_FORMAT_R8_UINT, &d.stencil.iter().map(|v| [*v]).collect::<Vec<_>>());
                let packed: Vec<[u8; 4]> = d
                    .vectors
                    .iter()
                    .map(|v| (u32::from(half(v[0])) | u32::from(half(v[1])) << 16).to_ne_bytes())
                    .collect();
                upload(&card, &vectors, 0, DXGI_FORMAT_R16G16_FLOAT, &packed);
                let result = card.run(|list| {
                    if let Some(c) = &mvfg {
                        let f = crate::mvfg::Frame {
                            depth: &depth, vectors: &vectors, picture: &picture, outputs: std::slice::from_ref(&output), size,
                            format: picture_format, render: size, depth_size: size, vectors_scale: [1.0; 2],
                            planes: [FAR, NEAR], depth_inverted: true, reset: frame == 0, bare: false,
                        };
                        c.generate(list, &f).map(|_| ())
                    } else {
                        // "fsr-lost" has marks at first and none for the last two frames.
                        let given = generator != "fsr-lost" || frame < 3;
                        let distortion = mask.as_mut().filter(|_| given).map(|m| {
                            let from = crate::fgcar::mask::Inputs {
                                depth: &depth, vectors: &vectors, render: size, vectors_size: size, vectors_scale: [1.0; 2],
                                depth_inverted: true, reset: frame == 0, shadow: true, fov: 2.0 * HALF_FOV,
                            };
                            m.record(list, &from).expect("the car's marks")
                        });
                        let f = crate::fsrfg::Frame {
                            swap_chain: std::ptr::null_mut(), depth: &depth, vectors: &vectors, picture: &picture,
                            output: Some(&output), size, format: picture_format, render: size, jitter: [0.0; 2],
                            vectors_scale: [1.0; 2], planes: [FAR, NEAR], fov: 2.0 * HALF_FOV, frame_ms: 33.3,
                            reset: frame == 0, position: [0.0, CAMERA_HEIGHT, -(frame as f32) * scene.step],
                            up: [0.0, 1.0, 0.0], right: [1.0, 0.0, 0.0], forward: [0.0, 0.0, -1.0], hudless: None, distortion,
                        };
                        fsr.as_ref().expect("a context").generate(list, &f)
                    }
                });
                result.expect("generated");
            }
            let got = read_back(&card, &output);
            let near_car = |u: usize| u.abs_diff(W / 2) < 260;
            let what = |u: usize, v: usize| truth.what[v * W + u];
            let areas: [(&str, Box<dyn Fn(usize, usize) -> bool>); 4] = [
                ("car", Box::new(|u, v| what(u, v) == What::Car)),
                ("behind the bumper", Box::new(|u, v| what(u, v) == What::Road && near_car(u) && (1150..1320).contains(&v))),
                ("bottom 60 rows", Box::new(|_, v| v >= H - 60)),
                ("road beside", Box::new(|u, v| what(u, v) == What::Road && u.abs_diff(W / 2) > 400 && (900..1200).contains(&v))),
            ];
            for (area, of) in &areas {
                println!(
                    "{name:9} {generator:8} {area:18} off by {:6.2}; the title's next frame in its place {:6.2}",
                    wrong(&got, &want, of),
                    wrong(&last, &want, of)
                );
            }
            if name == "shadow" {
                let behind = wrong(&got, &want, &areas[1].1);
                match generator {
                    "fsr-car" => marked = Some(behind),
                    // The generator must not go on with the mark of an earlier frame.
                    "fsr-lost" => {
                        assert!(marked.is_some_and(|m| behind > m * 1.3), "a mark no longer given is still used: {behind} {marked:?}")
                    }
                    _ => {}
                }
            }
            if let Some(folder) = &folder {
                std::fs::write(format!("{folder}/{name}-{generator}.rgba"), got.as_flattened()).expect("written");
            }
        }
        if let Some(folder) = &folder {
            std::fs::write(format!("{folder}/{name}-truth.rgba"), want.as_flattened()).expect("written");
        }
    }
}

/// In a straight drive at a steady speed the depth and motion vectors of one frame are those of the frame before
/// it: a generator given the wrong frame's would show nothing wrong there.
#[test]
fn a_steady_drive_has_the_same_depth_and_vectors_in_every_frame() {
    let scene = Scene { step: 1.0, shadow: true, ..Default::default() };
    let (a, b) = (draw(scene, 0.0), draw(scene, 1.0));
    assert!(a.depth == b.depth && a.vectors == b.vectors);
    assert!(a.rgb != b.rgb, "the road moved");
}
