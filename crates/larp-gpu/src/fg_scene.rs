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
    read_back_as(card, texture, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)
}

/// The texels of a texture of four bytes each that rests in `rest`.
fn read_back_as(card: &Card, texture: &ID3D12Resource, format: DXGI_FORMAT, rest: D3D12_RESOURCE_STATES) -> Vec<[u8; 4]> {
    let buffer = card.buffer(PITCH * H, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    // SAFETY: as in [`upload`].
    card.run(|list| unsafe {
        list.ResourceBarrier(&[transition(texture, rest, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyTextureRegion(&placed(&buffer, format, PITCH), 0, 0, 0, &whole(texture), None);
        list.ResourceBarrier(&[transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, rest)]);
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

/// The card's milliseconds of what `record` puts into a list.
fn timed(card: &Card, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> f64 {
    let back = card.buffer(16, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    let mut heap: Option<ID3D12QueryHeap> = None;
    let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 };
    // SAFETY: a live device and an out pointer of ours; `run` waits for the list, so the two stamps are written before
    // the buffer that holds them is read.
    unsafe {
        card.device.CreateQueryHeap(&desc, &mut heap).expect("a query heap");
        let heap = heap.expect("a query heap");
        card.run(|list| {
            list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            record(list);
            list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &back, 0);
        });
        let mut mapped = std::ptr::null_mut();
        back.Map(0, None, Some(&mut mapped)).expect("mapped");
        let [from, to] = mapped.cast::<[u64; 2]>().read();
        back.Unmap(0, None);
        (to - from) as f64 * 1000.0 / card.queue.GetTimestampFrequency().expect("the queue's clock") as f64
    }
}

/// What the car's mark costs the card for each of the title's frames, beside the generation it is made for, with a
/// car in the picture and with none. Run alone, as [`generators_on_a_drawn_drive`].
#[test]
#[ignore = "requires a hardware D3D12 device and AMD's FidelityFX runtime; run alone"]
fn the_cars_mark_on_the_cards_clock() {
    // SAFETY: as in `generators_on_a_drawn_drive`.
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
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let size = [W as u32, H as u32];
    let depth = card.texture(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, READ);
    let vectors = card.texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, READ);
    let picture = card.texture(format, D3D12_RESOURCE_FLAG_NONE, READ);
    let output = card.texture(format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    let d = draw(Scene { step: 1.0, shadow: true, ..Default::default() }, 0.0);
    upload(&card, &picture, 0, format, &bytes(&d.rgb));
    upload(&card, &depth, 0, DXGI_FORMAT_R32_FLOAT, &d.depth.iter().map(|v| v.to_ne_bytes()).collect::<Vec<_>>());
    let packed: Vec<[u8; 4]> =
        d.vectors.iter().map(|v| (u32::from(half(v[0])) | u32::from(half(v[1])) << 16).to_ne_bytes()).collect();
    upload(&card, &vectors, 0, DXGI_FORMAT_R16G16_FLOAT, &packed);
    let context = |car| {
        let flags = crate::fsrfg::flags(true, false, false, format);
        let fixes = crate::fgcar::swap::Wanted { car, edge: false };
        crate::fsrfg::Context::make_fixed(crate::ffx::Library::Amd, size, format, size, flags, fixes).expect("FSR")
    };
    let (plain, fixed) = (context(false), context(true));
    for (name, car) in [("a car", true), ("no car", false)] {
        let stencil: Vec<[u8; 1]> = d.stencil.iter().map(|v| [if car { *v } else { 0 }]).collect();
        upload(&card, &depth, 1, DXGI_FORMAT_R8_UINT, &stencil);
        let mut mask = crate::fgcar::mask::Mask::new(size).expect("a mask");
        let mut took = [const { Vec::new() }; 4];
        for frame in 0..80 {
            let first = frame == 0;
            let generate = |context: &crate::fsrfg::Context, distortion| {
                let f = crate::fsrfg::Frame {
                    swap_chain: std::ptr::null_mut(), depth: &depth, vectors: &vectors, picture: &picture,
                    output: Some(&output), size, format, render: size, jitter: [0.0; 2],
                    vectors_scale: [1.0; 2], planes: [FAR, NEAR], fov: 2.0 * HALF_FOV, frame_ms: 33.3,
                    reset: first, position: [0.0, CAMERA_HEIGHT, -(frame as f32)],
                    up: [0.0, 1.0, 0.0], right: [1.0, 0.0, 0.0], forward: [0.0, 0.0, -1.0], hudless: None, distortion,
                };
                timed(&card, |list| context.generate(list, &f).expect("generated"))
            };
            let mut field = None;
            let mark = timed(&card, |list| {
                let from = crate::fgcar::mask::Inputs {
                    depth: &depth, vectors: &vectors, render: size, vectors_size: size, vectors_scale: [1.0; 2],
                    depth_inverted: true, reset: first, shadow: true, fov: 2.0 * HALF_FOV,
                };
                field = Some(mask.record(list, &from).expect("the car's marks").clone());
            });
            let (theirs, ours) = (generate(&plain, None), generate(&fixed, field.as_ref()));
            let each = [mark, theirs, ours, mark + ours - theirs];
            // The first ones warm the card up.
            if frame >= 20 {
                took.iter_mut().zip(each).for_each(|(all, ms)| all.push(ms));
            }
        }
        for (what, mut ms) in ["the mark", "AMD's passes", "ours in their place", "the fix in all"].into_iter().zip(took) {
            ms.sort_by(f64::total_cmp);
            println!(
                "{name:7} {what:18} {:.3} ms (middle of {}; {:.3} to {:.3} between the tenths)",
                ms[ms.len() / 2], ms.len(), ms[ms.len() / 10], ms[ms.len() * 9 / 10]
            );
        }
    }
}

/// The car's marks as `fgcar/mask.hlsl` should make them of a picture where nothing moves, pixel by pixel: the body
/// near where the camera holds the car, spread over the vehicle's pixels in four rounds of rows and columns, and what
/// is under the car at its distance. `near` is the depth, 1 the nearest.
fn marks_of(stencil: &[u8], near: &[f32]) -> Vec<bool> {
    let vehicle = |i: usize| stencil[i] & 0x40 != 0;
    let within = |a: f32, b: f32, ratio: f32| a.max(b) <= a.min(b) * ratio;
    let from_anchor = |i: usize| {
        let (x, y) = ((i % W) as f32 + 0.5 - 0.5 * W as f32, (i / W) as f32 + 0.5 - 0.75 * H as f32);
        (x * x + y * y).sqrt()
    };
    let candidates: Vec<usize> =
        (0..W * H).filter(|&i| stencil[i] & 0x43 == 0x42 && from_anchor(i) <= 0.15 * H as f32).collect();
    let mut marks = vec![false; W * H];
    let Some(&nearest) = candidates.iter().min_by_key(|&&i| (from_anchor(i).round() as u32, near[i].to_bits() >> 11)) else {
        return marks;
    };
    let car = f32::from_bits(near[nearest].to_bits() >> 11 << 11);
    candidates.iter().filter(|&&i| within(near[i], car, 1.25)).for_each(|&i| marks[i] = true);
    let spread = |marks: &mut Vec<bool>, line: &mut dyn Iterator<Item = usize>| {
        let mut run: Vec<usize> = Vec::new();
        for i in line.map(Some).chain([None]) {
            let joined = i.is_some_and(|i| vehicle(i) && run.last().is_none_or(|&l| within(near[i], near[l], 1.04)));
            if !joined {
                if run.iter().any(|&i| marks[i]) {
                    run.iter().for_each(|&i| marks[i] = true);
                }
                run.clear();
            }
            run.extend(i.filter(|&i| vehicle(i)));
        }
    };
    for _ in 0..4 {
        (0..H).for_each(|y| spread(&mut marks, &mut (y * W..(y + 1) * W)));
        (0..W).for_each(|x| spread(&mut marks, &mut (x..W * H).step_by(W)));
    }
    let of = |i: usize| [i % W, i / W];
    let on = || (0..W * H).filter(|&i| marks[i]).map(of);
    let [x0, x1] = [on().map(|p| p[0]).min().unwrap(), on().map(|p| p[0]).max().unwrap()];
    let [y0, y1] = [on().map(|p| p[1]).min().unwrap(), on().map(|p| p[1]).max().unwrap()];
    // (A fortieth of the height below the box, nothing being in motion.)
    for i in ((y0 + y1) / 2..=(y1 + H / 40).min(H - 1)).flat_map(|y| (x0..=x1).map(move |x| y * W + x)) {
        marks[i] |= vehicle(i) && within(near[i], car, 1.25);
    }
    marks
}

/// The marks of pictures where nothing moves, made on the card one after another with one set of textures.
struct Marks {
    card: Card,
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    mask: crate::fgcar::mask::Mask,
}

impl Marks {
    fn new() -> Option<Marks> {
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no host GPU here");
            return None;
        };
        let device = host.device.clone();
        // SAFETY: a live device.
        let queue = unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }) }.expect("a queue");
        let card = Card { device, queue };
        let depth = card.texture(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, READ);
        let vectors = card.texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, READ);
        upload(&card, &vectors, 0, DXGI_FORMAT_R16G16_FLOAT, &vec![[0u8; 4]; W * H]);
        let mask = crate::fgcar::mask::Mask::new([W as u32, H as u32]).expect("a mask");
        Some(Marks { card, depth, vectors, mask })
    }

    /// Which pixels of the next picture are marked, and which are the car's in the field: now and a frame before.
    fn of(&mut self, picture: &Parts) -> (Vec<bool>, Vec<[bool; 2]>) {
        let near: Vec<_> = picture.near.iter().map(|v| v.to_ne_bytes()).collect();
        let stencil: Vec<_> = picture.stencil.iter().map(|v| [*v]).collect();
        upload(&self.card, &self.depth, 0, DXGI_FORMAT_R32_FLOAT, &near);
        upload(&self.card, &self.depth, 1, DXGI_FORMAT_R8_UINT, &stencil);
        let size = [W as u32, H as u32];
        let mut field = None;
        self.card.run(|list| {
            let from = crate::fgcar::mask::Inputs {
                depth: &self.depth, vectors: &self.vectors, render: size, vectors_size: size, vectors_scale: [1.0; 2],
                depth_inverted: true, reset: false, shadow: true, fov: 2.0 * HALF_FOV,
            };
            field = Some(self.mask.record(list, &from).expect("the car's marks").clone());
        });
        let marks = read_back_as(&self.card, self.mask.last(), DXGI_FORMAT_R32_UINT, READ);
        let field = read_back_as(&self.card, &field.expect("a field"), DXGI_FORMAT_R16G16_FLOAT, READ);
        // The strip under the car and the shadow's zone have at most 0.94 of the car's value.
        let car = half(0.97 * crate::fgcar::field_unit(size));
        (
            marks.into_iter().map(|m| u32::from_ne_bytes(m) != 0).collect(),
            field.into_iter().map(|[a, b, c, d]| [[a, b], [c, d]].map(|v| u16::from_ne_bytes(v) > car)).collect(),
        )
    }
}

/// A picture put together from boxes on a far ground.
struct Parts {
    stencil: Vec<u8>,
    near: Vec<f32>,
}

impl Parts {
    fn none() -> Parts {
        Parts { stencil: vec![0; W * H], near: vec![0.001; W * H] }
    }

    fn fill(&mut self, x: std::ops::Range<usize>, y: std::ops::Range<usize>, what: u8, z: f32) {
        for i in y.flat_map(|y| x.clone().map(move |x| y * W + x)) {
            (self.stencil[i], self.near[i]) = (what, z);
        }
    }

    /// A body wider than the seeds reach.
    fn car(middle: usize) -> Parts {
        let mut parts = Parts::none();
        parts.fill(middle - 350..middle + 350, 1000..1160, 0x42, 0.02);
        parts
    }
}

/// The first pixel where two pictures differ.
fn first_off<T: PartialEq + Copy>(got: &[T], want: &[T]) -> Option<(usize, usize, T)> {
    (0..W * H).find(|&i| got[i] != want[i]).map(|i| (i % W, i / W, want[i]))
}

/// Every pixel within two of a marked one, but for the corner that holds the zoom.
fn grown(marks: &[bool]) -> Vec<bool> {
    let mut out = vec![false; W * H];
    for i in (0..W * H).filter(|&i| marks[i]) {
        let (x, y) = (i % W, i / W);
        for y in y.saturating_sub(2)..=(y + 2).min(H - 1) {
            out[y * W + x.saturating_sub(2)..=y * W + (x + 2).min(W - 1)].fill(true);
        }
    }
    out[..16].fill(false);
    out
}

fn of_the_car(field: &[[bool; 2]], which: usize) -> Vec<bool> {
    field.iter().enumerate().map(|(i, v)| i >= 16 && v[which]).collect()
}

/// The marks are looked for inside their own box only. Parts that hang on the car by a stair of thin bars make the box
/// grow by one bar in each round; the marks have to come out as if every row and column had been looked at.
#[test]
fn the_cars_mark_reaches_what_hangs_on_the_car_and_nothing_else() {
    let Some(mut card) = Marks::new() else { return };
    // The car left and right of the middle, then gone.
    for middle in [Some(W / 2 + 90), Some(W / 2 - 120), None, Some(W / 2)] {
        let mut picture = middle.map_or_else(Parts::none, Parts::car);
        let mut stairs = Vec::new();
        if let Some(middle) = middle {
            // Six steps up from its right end and six from its left, each a bar out and a bar up.
            for n in 0..6 {
                let y = 1010 - 60 * n;
                picture.fill(middle + 350 + 60 * n..middle + 420 + 60 * n, y..y + 10, 0x40, 0.02);
                picture.fill(middle + 410 + 60 * n..middle + 420 + 60 * n, y - 60..y, 0x40, 0.02);
                picture.fill(middle - 420 - 60 * n..middle - 350 - 60 * n, y..y + 10, 0x40, 0.02);
                picture.fill(middle - 420 - 60 * n..middle - 410 - 60 * n, y - 60..y, 0x40, 0.02);
                stairs.push((y - 30) * W + middle + 415 + 60 * n);
                stairs.push((y - 30) * W + middle - 415 - 60 * n);
            }
            // Another car right behind its roof, and one apart from it.
            picture.fill(middle - 100..middle + 100, 900..1000, 0x42, 0.012);
            picture.fill(100..300, 700..800, 0x42, 0.02);
        }
        let want = marks_of(&picture.stencil, &picture.near);
        // Four steps of each stair are reached, the last two are not.
        assert!(stairs.iter().enumerate().all(|(n, &i)| want[i] == (n < 8)), "{middle:?}");
        assert_eq!(want.contains(&true), middle.is_some());
        let (got, _) = card.of(&picture);
        assert_eq!(first_off(&got, &want), None, "{middle:?}: the first pixel that is wrong");
    }
}

/// The spread ends when a pass adds nothing, but not before the columns were looked at too: the rows of a car that is
/// all seeds add nothing, and its aerial stands on it.
#[test]
fn the_cars_mark_goes_up_an_aerial_when_the_rows_add_nothing() {
    let Some(mut card) = Marks::new() else { return };
    let middle = W / 2;
    let mut picture = Parts::none();
    picture.fill(middle - 100..middle + 100, 1040..1140, 0x42, 0.02);
    picture.fill(middle - 5..middle + 5, 700..1040, 0x40, 0.02);
    let want = marks_of(&picture.stencil, &picture.near);
    assert!(want[710 * W + middle] && want[1050 * W + middle + 99]);
    assert_eq!(first_off(&card.of(&picture).0, &want), None, "the first pixel that is wrong");
}

/// The seeds are looked for in a square around the anchor only: a car anywhere in their reach is found.
#[test]
fn the_cars_mark_is_found_at_the_end_of_the_seeds_reach() {
    let Some(mut card) = Marks::new() else { return };
    let (x, y) = (W / 2, 3 * H / 4);
    // A reach of 216 pixels, and one row or column of each body in it.
    for [left, top] in [[x + 215, y], [x - 225, y], [x, y + 215], [x, y - 225]] {
        let mut picture = Parts::none();
        picture.fill(left..left + 10, top..top + 10, 0x42, 0.02);
        let want = marks_of(&picture.stencil, &picture.near);
        assert!(want.contains(&true));
        assert_eq!(first_off(&card.of(&picture).0, &want), None, "{left}, {top}: the first pixel that is wrong");
    }
}

/// The field looks for this frame's marks near their box only, and what hangs under the car lies below the box.
#[test]
fn the_field_holds_the_car_with_what_hangs_under_it() {
    let Some(mut card) = Marks::new() else { return };
    let middle = W / 2;
    let mut picture = Parts::car(middle);
    picture.fill(middle - 20..middle + 20, 1165..1190, 0x40, 0.02);
    let (marks, field) = card.of(&picture);
    assert!(marks[1185 * W + middle] && !marks[1162 * W + middle]);
    assert_eq!(first_off(&marks, &marks_of(&picture.stencil, &picture.near)), None, "the first mark that is wrong");
    assert_eq!(first_off(&of_the_car(&field, 0), &grown(&marks)), None, "the first pixel that is wrong");
}

/// The field looks for the previous frame's marks near the previous frame's box, wherever the car is by now.
#[test]
fn the_field_holds_the_car_of_the_frame_before() {
    let Some(mut card) = Marks::new() else { return };
    let mut before: Option<Vec<bool>> = None;
    for middle in [Some(W / 2 + 90), Some(W / 2 - 120), None, None, Some(W / 2)] {
        let (marks, field) = card.of(&middle.map_or_else(Parts::none, Parts::car));
        assert_eq!(marks.contains(&true), middle.is_some());
        // With no frame before it the first one stands for both.
        let want = grown(before.as_ref().unwrap_or(&marks));
        assert_eq!(first_off(&of_the_car(&field, 1), &want), None, "{middle:?}: the first pixel that is wrong");
        before = Some(marks);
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
