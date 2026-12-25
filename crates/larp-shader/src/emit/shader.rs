//! A DXIL vertex, pixel, compute or mesh shader under construction: the module,
//! the `dx.op` declarations it calls, its signatures and bound resources,
//! and the metadata and container that wrap it up (SM 6.6, validator 1.6).

use super::bitcode::{Attr, FxHashMap, Md, Module, Ty, V};
use super::container::{self, Binding, Psv, SigElement};

#[cfg(test)]
thread_local! {
    /// `(sampler, nonuniform)` of each view-heap handle made on this thread
    /// ([`Shader::heap_handle`]), for tests.
    pub(crate) static HEAP_HANDLES: std::cell::RefCell<Vec<(bool, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// [`Module::listing`] of the last module finished on this thread, after
    /// its clean-up, for tests.
    pub(crate) static LISTING: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Where the shader reads its user data: `b0` in this space.
pub const USER_DATA_SPACE: u32 = 0;
/// Where immediate samplers are bound: `s<n>` in this space.
pub const SAMPLER_SPACE: u32 = 0;
/// Where root CBVs and SRVs are bound: `b<root parameter index>` and
/// `t<root parameter index>` in this space.
pub const ROOT_CBV_SPACE: u32 = 1;

/// The first register `t<PROMOTED_SRV_BASE + k>` in [`ROOT_CBV_SPACE`] of a
/// table's untyped buffer view bound as a root shader resource view
/// ([`super::HostShader::promoted_srvs`]): a raw buffer, as the title's own
/// root SRVs are. The title's root views are bound at their root parameter's
/// index, below it, and the host's own tables from `t248` up.
pub const PROMOTED_SRV_BASE: u8 = 128;
/// The most such views a program binds: each has two bits of the user-data
/// dword [`USER_PROMOTED_SHIFTS`].
pub const PROMOTED_SRV_MOST: u8 = 16;

/// The root SRV `t<SLOT_STRIDES>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads buffers through descriptors it picks from the view heap at an
/// index it computes (SM 6.6 dynamic resources): a raw buffer of
/// [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the bytes per
/// element of the buffer view at heap slot `i` (0: none or not a buffer).
/// The console's descriptor holds that stride and its hardware multiplies
/// the element index by it; the program's code does not say it, and the
/// used-resource list only names what tables hold. Heap access metadata
/// survives even when this root is removed by DCE. The dword's
/// top bits say more of a typed buffer view ([`VIEW_INTEGER`],
/// [`VIEW_SIGNED`]): a reader of the stride takes [`VIEW_STRIDE_BITS`].
pub const SLOT_STRIDES: u8 = 255;
/// Dwords of the [`SLOT_STRIDES`] buffer: heap indices are clamped to it.
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;
/// The bits of a [`SLOT_STRIDES`] dword that hold the stride.
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
/// In a [`SLOT_STRIDES`] dword: a typed buffer view of an integer format
/// (`UINT` or `SINT`), whose 16-bit typed accesses (`_d16`) move the
/// channels' low 16 bits, not halves converted to and from floats (the
/// face network keeps its tensors in `R16G16B16A16_UINT` and `R16_UINT`
/// views). After VIctory 4243a96a (by cool_fox 9a6c829d6).
pub const VIEW_INTEGER: u32 = 1 << 31;
/// With [`VIEW_INTEGER`]: a signed (`SINT`) format.
pub const VIEW_SIGNED: u32 = 1 << 30;

/// The root SRV `t<SLOT_SHIFTS>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads a buffer through a descriptor from a table or the view heap: a raw
/// buffer of [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the
/// bytes (0, 4, 8 or 12) by which the raw view at host view heap slot `i`
/// begins before the console's view it was made from (0 for any other
/// kind of view). D3D12 requires a raw view to begin on 16 bytes; the
/// console's untyped views (structured and raw) begin on any dword (the
/// instance culling's index lists), so the host makes each from
/// the 16 bytes at or below its start. The shader adds the dword to every
/// byte offset through such a view, except where the sum passes 2^32 (an
/// offset the console finds outside the view stays outside it), and takes
/// it from the bytes a size query reports. Root views have their own
/// dword for it ([`USER_VIEW_BIAS`]).
///
/// A slot that shows a host ray-tracing structure has [`SHIFT_STRUCTURE`]
/// there instead.
pub const SLOT_SHIFTS: u8 = 253;

/// The [`SLOT_SHIFTS`] dword of a host view heap slot that shows a host
/// ray-tracing structure (`larp_gpu::rt::show`), and of no other slot. A
/// replacement that picks a structure from the view heap by a slot it reads
/// from memory (a light record's) traces only a slot with it
/// (`shaders/replace/trace_shadow_rays.hlsli` `shows_structure`): any other
/// descriptor read as a structure is undefined, and on AMD RDNA 2 the walk
/// took its bytes as a node address, page-faulted in the descriptor range
/// and removed the device, or never ended and hung the GPU, at the world's
/// first frames. No raw read goes through such a slot, so no offset takes it.
pub const SHIFT_STRUCTURE: u32 = 0x80;

/// `t<SLOT_TABLES>` in [`ROOT_CBV_SPACE`] is a raw buffer of host view
/// slots the host binds for the stage: a view table's user-data dword is
/// the byte offset of the table's list there times 8, and the descriptor at
/// byte `b` of the table (its address as the console code computes it) is
/// the view at the heap slot in dword `b / 32` of the list. A stage that
/// reads a view table's descriptor lists the slot in
/// [`super::HostShader::root_srvs`]. Sampler tables are not read through
/// lists.
///
/// The dword of a constant view says where its constants lie, and the
/// shader reads them as raw bytes: with [`CONSTANTS_IN_HEAP`] set, at the
/// offset in its low 28 bits, in units of 16 bytes, of the raw view at
/// heap slot [`heap_view_slot`]; otherwise at byte 0 of the raw view at the
/// heap slot the dword names.
///
/// The dword of a buffer view may say the same of the view's bytes
/// ([`BYTES_IN_HEAP`]), except where the shader takes the dword as a slot
/// alone ([`super::HostShader::slot_views`]): the host then makes no view
/// of them.
pub const SLOT_TABLES: u8 = 252;

/// The bit of a constant view's dword in a table's list ([`SLOT_TABLES`])
/// that says its constants lie in title memory the card reads in place.
pub const CONSTANTS_IN_HEAP: u32 = 1 << 31;

/// The bit of a buffer view's dword in a table's list ([`SLOT_TABLES`])
/// that says its bytes lie in title memory the card reads in place, in the
/// form of [`CONSTANTS_IN_HEAP`]: the view's first byte is at the offset in
/// the dword's low 28 bits, in units of 16 bytes, of the raw view at heap
/// slot [`heap_view_slot`], and [`BYTES_PLACE`] steps of 4 bytes into that
/// unit. The view has no end there: a read past its bytes reads what lies
/// after them in the title's memory. At no entry of
/// [`super::HostShader::slot_views`].
pub const BYTES_IN_HEAP: u32 = CONSTANTS_IN_HEAP;

/// The bits of a [`BYTES_IN_HEAP`] dword that say how many steps of 4 bytes
/// into its first 16-byte unit the view's bytes begin. Clear in a
/// [`CONSTANTS_IN_HEAP`] dword: constants begin on 16 bytes.
pub const BYTES_PLACE: u32 = 0x3000_0000;

/// The most bytes the view at [`heap_view_slot`] may show: a list's dword
/// names an offset in 28 bits of 16 bytes ([`CONSTANTS_IN_HEAP`]), and the
/// translation keeps the byte offset of every raw load below 2^31 - 64.
pub const CONSTANTS_REACH: u64 = 0x7fff_0000;

/// The view-heap slot of the raw view of the title memory the card reads
/// in place (the title's graphics heap), which a table's constants are
/// read through by offset ([`CONSTANTS_IN_HEAP`]): the first slot past the
/// null slot that ends the title's slots ([`view_title_limit`]), the same
/// in every shader translated under one limit. The host makes the view
/// there once and never again.
pub fn heap_view_slot() -> u32 {
    view_title_limit() + 1
}

/// Entries of the loop report's buffer ([`loop_report_slot`]), a power of
/// two; an entry is four dwords.
pub const LOOP_REPORT_ENTRIES: u32 = 1 << 16;

/// The view-heap slot of the loop report's buffer ([`super::loop_report`]):
/// the slot after [`heap_view_slot`], the same in every shader translated
/// under one limit. The host shows the buffer there, writable; where it
/// does not, the slot is null and the stores do nothing.
pub fn loop_report_slot() -> u32 {
    heap_view_slot() + 1
}

/// What the loop at console offset `offset` of program `hash` stores when a
/// lane of it is stopped by the iteration limit: the entry it stores to,
/// and the entry's dwords (the hash's halves, the offset, and the three
/// exclusive-ored with a mark, by which [`loop_report_read`] tells an entry
/// two programs wrote at once from a whole one).
pub fn loop_report_entry(hash: u64, offset: u32) -> (u32, [u32; 4]) {
    let (hi, lo) = ((hash >> 32) as u32, hash as u32);
    let entry = (lo ^ offset.wrapping_mul(0x9e37_79b1)) & (LOOP_REPORT_ENTRIES - 1);
    (entry, [hi, lo, offset, hi ^ lo ^ offset ^ LOOP_REPORT_MARK])
}

const LOOP_REPORT_MARK: u32 = 0x4c4f_4f50;

/// The program and loop offset of a loop report entry, if it is whole
/// ([`loop_report_entry`]).
pub fn loop_report_read(d: [u32; 4]) -> Option<(u64, u32)> {
    (d[3] == d[0] ^ d[1] ^ d[2] ^ LOOP_REPORT_MARK).then(|| (u64::from(d[0]) << 32 | u64::from(d[1]), d[2]))
}

/// Title memory by address (`resource::MEMORY`): console code reads and
/// writes through raw 40-bit addresses it takes from root constants,
/// descriptors and other memory (the ray-tracing structure builder and the
/// programs that walk its structures). The host keeps copies of the title
/// memory shaders use; a shader with such an access finds the copy by the
/// address:
///
/// - the root SRV `t<SLOT_MEMORY>` in [`ROOT_CBV_SPACE`] is a directory of
///   [`MEMORY_PAGES`] entries of two dwords, one per 64 KiB of title
///   address space: the number of the host copy holding that page (0: none
///   yet) and the page's byte offset in that copy;
/// - copy `n` is the raw buffer view at view-heap slot `base + n`, `base`
///   the user-data dword of kind [`USER_MEMORY_BASE`]; slot `base` itself
///   reads zeros and drops writes;
/// - the root UAV `u<SLOT_FAULTS>` takes the page numbers of accesses that
///   found no copy ([`MEMORY_FAULTS`] dwords, dword 0 a sink), which the
///   host reads afterwards to make those copies for the frames to come.
pub const SLOT_MEMORY: u8 = 254;
/// See [`SLOT_MEMORY`].
pub const SLOT_FAULTS: u8 = 253;
/// Entries of the [`SLOT_MEMORY`] directory: title addresses below 128 GiB.
pub const MEMORY_PAGES: u32 = 1 << 21;
/// Dwords of the [`SLOT_FAULTS`] buffer.
pub const MEMORY_FAULTS: u32 = 4096;
/// `RootType::Other` code of a user-data dword the host computes: the view
/// heap slot of the memory copies' views ([`SLOT_MEMORY`]).
pub const USER_MEMORY_BASE: u32 = 0x100;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address of the buffer view at dword `dword` of the
/// descriptor table of root parameter `slot`; [`USER_VIEW_ADDRESS`] + 1:
/// its bits from 32 up. (Console code reads the address out of a buffer
/// descriptor and uses it as a pointer.)
pub const USER_VIEW_ADDRESS: u32 = 0x101;
/// `RootType::Other` code of a user-data dword the host computes: the
/// bytes (0 to 15) by which the raw view the host binds for the root view
/// of root parameter `slot` begins before the title's address. A raw view
/// begins on 16 bytes of its host buffer; the console's root views begin
/// anywhere (the structure builder's counters sit at addresses ending in
/// 4 and c). The shader adds the dword to every byte offset through that
/// view. Asked for every root UAV, and for the root SRVs of programs with
/// a spilled user-data table.
pub const USER_VIEW_BIAS: u32 = 0x103;
/// `RootType::Other` code of a user-data dword the host sets: the number of
/// the first thread group in x. The console dispatches any number of groups
/// in one dimension; the host at most 65,535, so a larger dispatch runs in
/// parts, each with the groups before it here. Asked for by compute programs
/// that are told the x number alone (the one-dimensional ones).
pub const USER_GROUP_BASE: u32 = 0x104;
/// `RootType::Other` code of a user-data dword the host sets: the pixels of
/// a 2 x 2 quad the draw enables (the title's quad sample mask), bit
/// `(x & 1) | (y & 1) << 1` for the pixel at window position (x, y). Asked
/// for by the quad mask variant of a pixel program
/// (`super::translate_quad_masked`) and by the pixel stage a pipeline
/// without one gets in its variant (`super::quad_mask_ps`).
/// (`sites::USER_RTAS` takes 0x105 to 0x108.)
pub const USER_QUAD_MASK: u32 = 0x109;
/// `RootType::Other` code of a user-data dword the host computes: for the
/// table buffer views the program reads as root shader resource views
/// ([`super::HostShader::promoted_srvs`]), bits `2k..2k + 2` the dwords (0
/// to 3) by which the root view at `t<PROMOTED_SRV_BASE + k>` begins before
/// the title's view. The host binds a raw root view on 16 bytes of its
/// buffer, as it binds the title's root SRVs ([`USER_VIEW_BIAS`]) and makes
/// its raw views ([`SLOT_SHIFTS`]); the console's untyped views begin on any
/// dword. The shader adds four times the two bits to every byte offset
/// through that view.
pub const USER_PROMOTED_SHIFTS: u32 = 0x10b;
/// `RootType::Other` code of a user-data dword the host computes, one for
/// each table buffer view the program reads as a root shader resource view
/// with checked reads (`super::PromotedSrv::sized`; its slot is the view's
/// place `register - PROMOTED_SRV_BASE`). Bits 2 and up, in place: the bytes
/// a read through the table's list finds from the view's first on
/// ([`promoted_size`]), whole dwords, at most [`PROMOTED_SIZE_MOST`]; 0 where
/// the host binds its buffer of zeros. Those are the view's own bytes; for
/// a view the list names by its place in the heap view ([`BYTES_IN_HEAP`]),
/// which keeps the view's start but not its end, the bytes to that view's end:
/// titles read there (compute culling passes do, and drop meshes given
/// zeros). Bits 0 and 1: the dwords behind those bytes, up to three, that
/// the host buffer has too, so that a load across the end may touch them.
/// A checked dword at byte `b` gives zero unless `b + 4` is within the size.
pub const USER_PROMOTED_SIZE: u32 = 0x10c;
/// The most a [`USER_PROMOTED_SIZE`] dword says: a checked read's byte,
/// plus the up to 12 bytes the root view begins early by, then stays below
/// the 2 GiB a raw access is clamped to.
pub const PROMOTED_SIZE_MOST: u32 = 0x7fff_ff00;

/// The [`USER_PROMOTED_SIZE`] dword of a view that holds `bytes` bytes at
/// the start of `room` bytes of its host buffer.
pub fn promoted_size(bytes: u64, room: u64) -> u32 {
    let bytes = bytes.min(room).min(u64::from(PROMOTED_SIZE_MOST)) & !3;
    let more = ((room - bytes) / 4).min(3);
    bytes as u32 | more as u32
}
/// `RootType::Other` code of a user-data dword the host sets to 0. On NVIDIA,
/// every other user-data read of a graphics stage adds it to its row
/// (`lower.rs` `user_at`, `user_zero_wanted`), so the
/// row is one the driver cannot know when it compiles the program: NVIDIA
/// drivers (seen on generations 20 to 50, drivers 566 to 621) return stale
/// values for some reads of root constants at a row the code names, in pixel
/// programs of mesh-shader pipelines (objects drawn black or flashing). The
/// same rows read at an unknown row are always right.
pub const USER_ZERO: u32 = 0x10a;

/// A user-data dword the host computes (`root` `Other`): the word of the
/// list of the view table at root parameter `slot` at entry `dword`, the
/// word the program would otherwise read from `t<SLOT_TABLES>`
/// (`LARP_USER_TABLE_WORDS`, `lower.rs` `heap_index`). The host takes it from
/// the list it builds for the bind, so the program reads it from its root
/// constants instead of a buffer.
pub const USER_TABLE_WORD: u32 = 0x110;

/// `ShaderFlags` bits (metadata) and their `SFI0` feature bits.
pub(crate) mod flags {
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const MIN_PRECISION: u64 = 1 << 5;
    pub const DOUBLES: u64 = 1 << 2;
    /// ForceEarlyDepthStencil (no `SFI0` bit).
    pub const EARLY_DEPTH: u64 = 1 << 3;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    pub const NATIVE_16BIT: u64 = 1 << 23;
    pub const INT64: u64 = 1 << 20;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    /// Inline ray queries (`crate::emit::sites`).
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
    /// Rasterizer-ordered views (`Shader::ordered_views`).
    pub const ROVS: u64 = 1 << 18;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
    pub res_ret_i32: Ty,
}

/// What a mesh shader declares beyond its thread-group size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
}

/// What a geometry shader declares: triangles in, triangle strips out on
/// stream 0, one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

/// The null slot every host view heap keeps at its end (0: no limit). Shaders translated while
/// it is set read that slot for any view index at or past it. A read past a heap's end is
/// undefined: a host that caps its heap (NVIDIA at 1 000 000 views; a retail game's heap is
/// larger) hung its GPU (GPU-based validation: "descriptor heap index out of bounds"), and AMD
/// RDNA3 took a page fault and removed the device.
static VIEW_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`VIEW_LIMIT`]: `null_slot` is the last slot of the host's view heap, kept null.
pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`VIEW_LIMIT`]: the null slot shaders translated now clamp view indices to (0: none).
pub fn view_heap_limit() -> u32 {
    #[cfg(test)]
    if let Some((heap, _)) = TEST_VIEW_LIMITS.get() {
        return heap;
    }
    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The end of the title's slots in the host's view heap, itself a null
/// slot (0: none). The host's own regions lie past it,
/// so an index a program computes into the heap (root type `ResourceHeap`)
/// is clamped to it; indices read from a table's list are not.
static TITLE_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`TITLE_LIMIT`].
pub fn set_view_title_limit(null_slot: u32) {
    TITLE_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    /// [`VIEW_LIMIT`] and [`TITLE_LIMIT`] for the translations of this thread only: tests run
    /// side by side, and a limit set for the process would change what the others translate.
    pub(super) static TEST_VIEW_LIMITS: std::cell::Cell<Option<(u32, u32)>> =
        const { std::cell::Cell::new(None) };
}

/// Whether a translated function returns from one block only
/// (`bitcode::Module::single_return`): set under Wine, where vkd3d-proton's
/// dxil-spirv reads the code. A native D3D12 driver gets the code as before.
static SINGLE_RETURN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// See [`SINGLE_RETURN`].
pub fn set_single_return(on: bool) {
    SINGLE_RETURN.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// See [`SINGLE_RETURN`].
pub fn single_return() -> bool {
    SINGLE_RETURN.load(std::sync::atomic::Ordering::Relaxed)
}

/// See [`TITLE_LIMIT`].
pub fn view_title_limit() -> u32 {
    #[cfg(test)]
    if let Some((_, title)) = TEST_VIEW_LIMITS.get() {
        return title;
    }
    TITLE_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    /// A mesh shader's per-primitive outputs.
    pub prims: Vec<SigElement>,
    /// A mesh shader (`threads` is its thread-group size).
    pub mesh: Option<Mesh>,
    /// A geometry shader (the rectangle stage, `rect.rs`); `pixel` is false.
    pub geometry: Option<Geometry>,
    /// Dwords of user data the shader reads (0: no user-data buffer).
    pub user_data: u32,
    /// Immediate samplers, bound as `s0..` in [`SAMPLER_SPACE`].
    pub samplers: u32,
    /// Bit n: immediate sampler n is a comparison sampler.
    pub cmp_samplers: u64,
    // A definition in one arm need not dominate a sample in another.
    sampler_handles: FxHashMap<(usize, u32, bool), V>,
    /// Root CBVs read, by root parameter index, with their handles.
    pub root_cbvs: Vec<(u8, V)>,
    /// Root SRVs (raw buffers) read, likewise.
    pub root_srvs: Vec<(u8, V)>,
    /// Root UAVs (raw buffers) read or written, likewise.
    pub root_uavs: Vec<(u8, V)>,
    pub flags: u64,
    /// Every UAV heap handle is rasterizer ordered (`by_hash::ORDERED_VIEWS`).
    pub ordered_views: bool,
    /// Every UAV globally coherent (`Lower`: a compute program that hands data between its
    /// threads through memory across group barriers).
    pub coherent_views: bool,
    /// A compute shader with this thread-group size.
    pub threads: Option<[u32; 3]>,
    /// The wave size a compute shader requires (`WaveSize`).
    pub wave_size: Option<u32>,
    /// Thread-group shared memory, in dwords.
    pub lds_dwords: u32,
    lds: Option<V>,
    main: V,
    pub entry: usize,
}

impl Shader {
    /// Whether a compute shader's thread group is declared as one row (see
    /// [`Shader::host_threads`]).
    pub fn flat_group(&self) -> bool {
        match (self.threads, self.wave_size, self.mesh) {
            (Some(t), Some(wave), None) => {
                wave != 0 && t[0] % wave != 0 && t.iter().product::<u32>() % wave == 0
            }
            _ => false,
        }
    }

    /// The thread group the DXIL declares: the console's, except that a
    /// compute shader requiring a wave size its group's width is not a
    /// multiple of (8x4 threads in waves of 32) declares the same threads
    /// in one row, and takes each thread's place in the console's group
    /// from its flat index.
    ///
    /// Such a shader takes a host wave to hold a wave-aligned run of the
    /// group's flat thread indices (`Lower::thread_id`). D3D12 drivers form
    /// waves that way. Vulkan promises full subgroups only to a compute
    /// shader whose group width is a multiple of the subgroup size, and
    /// vkd3d-proton asks for them only then (`state.c`: `cs_workgroup_size[0]
    /// % subgroup_size_alignment`); otherwise the lanes of a wave are the
    /// driver's choice, two threads can take the same place in the group,
    /// and the title's ray-tracing programs, which keep a stack per thread
    /// in shared memory, never finish (seen
    /// under Proton on an NVIDIA GPU: the submission stood on
    /// the card until the title's watchdog ended the run).
    pub fn host_threads(&self) -> Option<[u32; 3]> {
        let t = self.threads?;
        Some(if self.flat_group() { [t.iter().product(), 1, 1] } else { t })
    }

    pub fn new(pixel: bool) -> Self {
        let mut m = Module::default();
        let void = m.void();
        let i1 = m.int(1);
        let i8 = m.int(8);
        let i32 = m.int(32);
        let f32 = m.float();
        let i8p = m.ptr(i8);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let res_ret = m.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let res_ret_i32 = m.named_struct("dx.types.ResRet.i32", vec![i32, i32, i32, i32, i32]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        Shader {
            m,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle,
                props,
                bind,
                cbuf_ret,
                res_ret,
                res_ret_i32,
            },
            pixel,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            geometry: None,
            user_data: 0,
            samplers: 0,
            cmp_samplers: 0,
            sampler_handles: FxHashMap::default(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            flags: 0,
            ordered_views: false,
            coherent_views: false,
            threads: None,
            wave_size: None,
            lds_dwords: 0,
            lds: None,
            main,
            entry,
        }
    }

    /// A compute shader written for waves of 64 lanes, rewritten for host waves of 32 whose
    /// threads each carry console lanes `n` and `n + 32` ([`super::bitcode`]'s lane pairs): it
    /// then requires waves of 32 and declares half the console's threads, in one row (a
    /// width that is a multiple of the wave size, so the host fills its waves). A group of
    /// several console waves gets one dword of group memory, from which its host waves take
    /// their console wave's number behind a group barrier of `mode` in the entry block, and
    /// can have no other group memory. A group of one console wave may have it: that group is
    /// one host wave, which holds all of the wave's lanes.
    pub fn pair_lanes(&mut self, mode: u32) -> Result<(), &'static str> {
        let threads = self.threads.map(|t| t.iter().product::<u32>());
        let no_memory = self.lds_dwords == 0 && self.lds.is_none();
        let group = match (threads, self.wave_size, self.mesh) {
            (Some(g), Some(64), None) if g % 64 == 0 && (no_memory || g == 64) => g,
            _ => {
                return Err(
                    "lane pairs: not a compute program of whole 64-lane waves, with group memory only in one wave",
                );
            }
        };
        let counter = if group > 64 {
            self.lds_dwords = 1;
            Some((self.lds(), 0, mode))
        } else {
            None
        };
        self.m.pair_lanes(counter)?;
        self.threads = Some([group / 2, 1, 1]);
        self.wave_size = Some(32);
        self.flags |= flags::WAVE_OPS;
        Ok(())
    }

    /// The thread-group shared memory: `[lds_dwords x i32]` in address
    /// space 3.
    pub fn lds(&mut self) -> V {
        if let Some(g) = self.lds {
            return g;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let g = self.m.global("lds", arr, 3);
        self.lds = Some(g);
        g
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        self.op_inner(block, name, attr, ret, opcode, args, true)
    }

    /// Calls `dx.op.rawBufferLoad.i32` (opcode 139) returning
    /// `%dx.types.ResRet.i32`. When `proven_in_bounds` is true, the caller has
    /// statically proved `byte_offset <= 0x7fff_ffc0`, so the Blackwell
    /// `UMin(0x7fff_ffc0)` clamp is safely omitted.
    pub fn raw_buffer_load_i32(
        &mut self,
        block: usize,
        handle: V,
        byte_offset: V,
        mask: u8,
        align: u32,
        proven_in_bounds: bool,
    ) -> V {
        let iu = self.m.undef(self.t.i32);
        let m = self.m.i8(mask);
        let a = self.m.i32(align);
        let ret = self.t.res_ret_i32;
        self.op_inner(
            block,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            ret,
            139,
            &[handle, byte_offset, iu, m, a],
            !proven_in_bounds,
        )
    }

    fn op_inner(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
        clamp: bool,
    ) -> V {
        #[cfg(test)]
        record(|| name.to_owned());
        // A buffer offset or element index stays below 2 GiB of bytes.
        // Offsets the title computes from data wrap to near 2^32 (a record
        // before the first, `(x - 1) * stride`); the console reads zeros
        // there and so does a host that bounds the access, but NVIDIA's
        // card under vkd3d-proton adds such an offset to the buffer's
        // address without bounding it: an MMU fault on memory that is no
        // buffer's, a submission that never ends, and the title's watchdog
        // (its breadcrumbs named a different program every run; the base
        // project's pull requests 526 and 542 measured the same on an RTX
        // 5090). Clamped, the access is still past every host buffer, which
        // is bounded as before.
        // Only raw buffer opcodes (139/140, cap 0x7fff_ffc0) may omit the
        // clamp when statically proven in bounds; typed ops (68/69, cap
        // 0x07ff_ffff) and atomics (78/79) always stay clamped.
        let clamp = clamp || !matches!(opcode, 139 | 140);
        let mut bounded_stack = [V::Const(0); 16];
        let bounded_heap: Vec<V>;
        let args = match opcode {
            // rawBufferLoad, rawBufferStore: bytes. bufferLoad, bufferStore:
            // elements of at most 16 bytes. atomicCompareExchange, atomicBinOp:
            // the first coordinate.
            139 | 140 | 68 | 69 | 79 | 78 if clamp => {
                let at = if opcode == 78 { 2 } else { 1 };
                let most = if matches!(opcode, 68 | 69) { 0x07ff_ffff } else { 0x7fff_ffc0 };
                let i32t = self.t.i32;
                if args.len() > at && self.m.type_of(args[at]) == i32t {
                    let last = self.m.i32(most);
                    let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[args[at], last]);
                    if args.len() <= bounded_stack.len() {
                        bounded_stack[..args.len()].copy_from_slice(args);
                        bounded_stack[at] = v;
                        &bounded_stack[..args.len()]
                    } else {
                        let mut all = args.to_vec();
                        all[at] = v;
                        bounded_heap = all;
                        &bounded_heap[..]
                    }
                } else {
                    args
                }
            }
            _ => args,
        };
        let f = if let Some(f) = self.m.existing_dx_op(name, ret, self.t.i32, args) {
            f
        } else {
            let mut params = Vec::with_capacity(1 + args.len());
            params.push(self.t.i32);
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            self.m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false)
        };
        let mut all = Vec::with_capacity(1 + args.len());
        all.push(self.m.i32(opcode));
        all.extend_from_slice(args);
        self.m.call(block, f, all)
    }

    /// The handle of the user-data constant buffer, made in the entry block.
    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2), // CBV
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        // The size is known in `finish`, which fixes this placeholder.
        self.annotate(block, h, 13, u32::MAX)
    }

    /// The handle of the root CBV of root parameter `slot`, made in the
    /// entry block.
    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.root_cbvs.push((slot, h));
        h
    }

    /// The handle of the root SRV (a raw buffer) of root parameter `slot`.
    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of the host ray-tracing structure `t<slot>` in [`ROOT_CBV_SPACE`]
    /// (`crate::emit::sites::SLOT_RTAS`), made in the entry block.
    pub fn rtas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        // (shape 16: a ray-tracing structure)
        let h = self.annotate(block, h, 16, 0);
        self.flags |= flags::RAW_BUFFERS | flags::RAYTRACING_TIER_1_1;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of the root UAV (a raw buffer) of root parameter `slot`:
    /// `u<slot>` in [`ROOT_CBV_SPACE`].
    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_uavs.push((slot, h));
        h
    }

    /// The handle of immediate sampler `n` (a comparison sampler when its
    /// bit in `cmp_samplers` is set).
    pub fn sampler_handle(&mut self, block: usize, n: u32) -> V {
        let comparison = self.cmp_samplers >> n & 1 != 0;
        let key = (block, n, comparison);
        if let Some(&handle) = self.sampler_handles.get(&key) {
            return handle;
        }
        let bind = [
            self.m.i32(n),
            self.m.i32(n),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3), // sampler
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(n), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if comparison { 0x8000 } else { 0 };
        let handle = self.annotate(block, h, 14 | cmp, 0);
        self.sampler_handles.insert(key, handle);
        handle
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        #[cfg(test)]
        record(|| format!("handle {props0:#x} {props1:#x}"));
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let p = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, p],
        )
    }

    /// A descriptor heap handle, annotated with `props`; `nonuniform` when
    /// the index may differ between lanes (`NonUniformResourceIndex`).
    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        self.heap_handle_with_first_lane(
            block,
            index,
            sampler,
            nonuniform,
            props,
            super::lower::heap_first_lane_enabled(),
        )
    }

    fn heap_handle_with_first_lane(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
        first_lane: bool,
    ) -> V {
        let nonuniform = super::lower::heap_index_differs(index, nonuniform);
        // On Windows AMD (`amdxc64.dll`, RDNA 2/3/4 — #151, #636): table-backed
        // descriptor indices come from `rawBufferLoad` (VGPR). Scalarizing a
        // non-constant, uniform pixel-shader index ahead of the clamp keeps the
        // handle load scalar and prevents out-of-bounds view-heap page faults.
        // Limited to pixel shaders so compute shaders keep per-lane values intact
        // (iceboerg00/larp-amd `5d7f95f`).
        let index = if first_lane
            && self.pixel
            && !nonuniform
            && !matches!(index, V::Const(_))
            && !super::lower::in_lane_pairs()
        {
            self.flags |= flags::WAVE_OPS;
            self.op(block, "waveReadLaneFirst.i32", Attr::NoUnwind, self.t.i32, 118, &[index])
        } else {
            index
        };
        // a view index past the host heap (`set_view_heap_limit`) reads its null slot instead
        let limit = view_heap_limit();
        // (as `dx.op.binary` UMin: a compare and select emitted here made the bitcode invalid)
        let index = if !sampler && limit != 0 {
            let null = self.m.i32(limit);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, null]);
            v
        } else if sampler {
            // A sampler heap has at most 2,048 samplers on any host: an
            // index past that (a number read from memory the host has not
            // got yet) stays inside the largest heap there is.
            // shortcut: not the bound heap's own count, which a title
            // heap smaller than 2,048 would need.
            let last = self.m.i32(2047);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
            v
        } else {
            index
        };
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        #[cfg(test)]
        HEAP_HANDLES.with(|h| h.borrow_mut().push((sampler, nonuniform)));
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let h = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        // a UAV (bit 12) of a program of ordered views: rasterizer ordered (bit 13)
        let props0 = if self.ordered_views && props.0 & 0x1000 != 0 {
            self.flags |= flags::ROVS;
            props.0 | 0x2000
        } else {
            props.0
        };
        // (bit 14: globally coherent)
        let props0 = if self.coherent_views && props0 & 0x1000 != 0 { props0 | 0x4000 } else { props0 };
        self.annotate(block, h, props0, props.1)
    }

    /// Stores, in `block`, the loop report's entry of the loop at console
    /// offset `offset` of program `hash` ([`loop_report_entry`]) through the
    /// view at [`loop_report_slot`]. Every lane that gets here stores the
    /// same dwords.
    pub fn report_loop(&mut self, block: usize, hash: u64, offset: u32) {
        let (entry, d) = loop_report_entry(hash, offset);
        let slot = self.m.i32(loop_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        // (a raw buffer, writable)
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        let at = self.m.i32(entry * 16);
        let undef = self.m.undef(self.t.i32);
        let [d0, d1, d2, d3] = d.map(|x| self.m.i32(x));
        let (all, align) = (self.m.i8(15), self.m.i32(4));
        let void = self.t.void;
        self.op(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[h, at, undef, d0, d1, d2, d3, all, align]);
    }

    /// Kills the pixel in `block` when its bit of `mask` (a [`USER_QUAD_MASK`]
    /// dword) is clear: bit `(x & 1) | (y & 1) << 1` of its window position,
    /// read from input element `position` (`SV_Position`, the pixel's
    /// centre). A killed pixel goes on as a helper of its quad: it writes no
    /// target, no depth or stencil and stores nothing.
    pub fn kill_by_quad_mask(&mut self, block: usize, position: usize, mask: V) {
        use super::bitcode::{Bin, Cast, pred};
        self.inputs[position].usage |= 0b11;
        let one = self.m.i32(1);
        let parity = |s: &mut Self, col: u8| {
            let args = [s.m.i32(position as u32), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            let f = s.op(block, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
            let i = s.m.cast(block, Cast::FpToUi, f, s.t.i32);
            s.m.bin(block, Bin::And, i, one)
        };
        let x = parity(self, 0);
        let y = parity(self, 1);
        let y = self.m.bin(block, Bin::Shl, y, one);
        let bit = self.m.bin(block, Bin::Or, x, y);
        let shifted = self.m.bin(block, Bin::LShr, mask, bit);
        let keep = self.m.bin(block, Bin::And, shifted, one);
        let zero = self.m.i32(0);
        let kill = self.m.cmp(block, pred::EQ, keep, zero);
        self.op(block, "discard", Attr::NoUnwind, self.t.void, 82, &[kill]);
    }

    /// On waves of 32 (NVIDIA, Intel): a mesh shader of 64, 96 or 128 lanes
    /// whose lanes never meet (no LDS, barriers, quad or wave exchanges but
    /// `waveReadLaneFirst`, no memory writes) runs as one wave of 32 that
    /// takes the lanes 32 at a time ([`super::bitcode::Module::fold_mesh_wave32`]),
    /// each pass the lanes one wave of the group had. A group then holds one
    /// wave, not four: on an RTX 4080 at the marina, -0.8 ms a frame on main
    /// (-0.3 ms with other open performance changes applied).
    ///
    /// Taken on Intel and NVIDIA. `LARP_MESH_FOLD` takes it on any host with waves of 32, and
    /// there also takes counts the program computes and thread 0's broadcast of them through
    /// group-shared memory ([`super::bitcode::Module::fold_mesh_wave32_with`]).
    pub(crate) fn try_fold_mesh_wave32(&mut self) -> bool {
        self.try_fold_mesh_wave32_with(super::host_nvidia())
    }

    fn try_fold_mesh_wave32_with(&mut self, nvidia: bool) -> bool {
        // A forced wave32 translation on a native wave64 host is not a
        // wave32-only adapter. Lane pairs also need the original group.
        if !(nvidia || super::host_is_intel() || mesh_fold_asked())
            || !super::lower::host_max_wave_is_32()
            || !super::host_uses_wave32()
        {
            return false;
        }
        let Some(mesh) = self.mesh else {
            return false;
        };
        // (Under `LARP_MESH_FOLD`, group-shared memory that only code run once before the
        // passes writes, such as thread 0's counts broadcast, is checked by the fold itself.)
        let shared_ok = mesh_fold_asked();
        if mesh.topology != 2 || (!shared_ok && (self.lds_dwords != 0 || self.lds.is_some())) {
            return false;
        }
        if self.wave_size.is_some_and(|w| w != 32) {
            return false;
        }
        let Some([threads, 1, 1]) = self.threads else {
            return false;
        };
        if threads <= 32 || threads % 32 != 0 || threads > 128 {
            return false;
        }
        let passes = threads / 32;
        // (`LARP_MESH_FOLD` also takes counts the program computes.)
        if self.m.fold_mesh_wave32_with(passes, self.t.i32, mesh_fold_asked()) {
            self.threads = Some([32, 1, 1]);
            #[cfg(test)]
            MESH_FOLDS.set(MESH_FOLDS.get() + 1);
            true
        } else {
            false
        }
    }

    /// The finished container.
    pub fn finish(self) -> Vec<u8> {
        self.finish_with_exits(None).0
    }

    fn finish_with_exits(self, exits: Option<(bool, bool)>) -> (Vec<u8>, usize) {
        self.finish_with_bindings(exits, None)
    }

    /// Return the root signature inputs from the same surviving bindings
    /// that populate DXIL resource metadata and PSV0.
    pub(super) fn finish_with_bindings(mut self, exits: Option<(bool, bool)>, srvs: Option<&mut Vec<u8>>) -> (Vec<u8>, usize) {
        let ud_size = (self.user_data * 4).next_multiple_of(16);
        self.fix_user_data_size(ud_size);
        // The clean-up, before anything is declared about the code: a
        // feature whose last use it removed must not be declared (the
        // validator compares the flags with what the code uses).
        let passes = super::shader_opt() & super::bitcode::opt::MODULE;
        self.m.heap_cleanup(
            self.pixel,
            super::lower::heap_first_lane_enabled(),
            super::lower::heap_index_per_lane_here(),
        );
        if passes != 0 {
            self.m.optimise_shader(passes, self.mesh.is_some(), super::shader_d2());
            let used = self.m.usage();
            for (flag, used) in [
                (flags::WAVE_OPS, used.wave_ops),
                (flags::INT64, used.int64),
                (flags::MIN_PRECISION | flags::NATIVE_16BIT, used.native_16bit),
                (flags::TYPED_UAV_LOADS, used.typed_uav_loads),
                (flags::RESOURCE_HEAP, used.heap_views),
                (flags::SAMPLER_HEAP, used.heap_samplers),
                (flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64, used.atomic64),
            ] {
                if !used {
                    self.flags &= !flag;
                }
            }
            if used.native_16bit {
                self.flags |= flags::MIN_PRECISION | flags::NATIVE_16BIT;
            }
        } else if self.m.usage().native_16bit {
            self.flags |= flags::MIN_PRECISION | flags::NATIVE_16BIT;
        } else {
            self.flags &= !(flags::MIN_PRECISION | flags::NATIVE_16BIT);
        }
        if self.mesh.is_none() && self.threads.is_some() && super::w32_barrier_opt() {
            self.m.drop_idle_meetings();
        }
        self.fix_road_normals();
        if super::legacy_mul_one_compare() {
            self.join_zero_tests();
        }
        #[cfg(test)]
        LISTING.with(|l| l.replace(self.m.listing()));
        let pixel = self.program_kind().1 == 0;
        // Tests can exercise both exit policies without changing process-wide switches.
        let (defer, single) =
            exits.unwrap_or_else(|| (pixel && super::defer_pixel_discards(), single_return()));
        let moved = self.m.join_exits(pixel && defer, single);
        if moved != 0 {
            larp_tracy::message!("LARP_DEFER_DISCARDS moved {} discard calls", moved);
        }
        // After the clean-up passes and before the metadata and PSV0, which
        // name the group size the fold may change. The fold removes the last
        // call of a declaration the clean-up kept (the thread index in the
        // group), which the validator refuses unused.
        if self.try_fold_mesh_wave32() {
            self.m.drop_unused_functions();
        }
        if let Some(srvs) = srvs {
            if !super::lower::host_runs_wave64()
                && self.root_srvs.iter().any(|r| r.0 == SLOT_STRIDES)
                && !self.m.has_srv_binding(SLOT_STRIDES, ROOT_CBV_SPACE)
            {
                self.root_srvs.retain(|r| r.0 != SLOT_STRIDES);
            }
            srvs.extend(self.root_srvs.iter().map(|r| r.0));
        }
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, v: u32| {
            let c = s.m.i32(v);
            s.m.md_value(c)
        };
        if self.user_data > 0
            || self.samplers > 0
            || !self.root_cbvs.is_empty()
            || !self.root_srvs.is_empty()
            || !self.root_uavs.is_empty()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let ty = self.m.named_struct("UserData", vec![arr]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let ops = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let ty = self.m.named_struct("RootCbv", vec![blob]);
            let p = self.m.ptr(ty);
            let u = self.m.undef(p);
            for (slot, _) in self.root_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut srvs = None;
            if !self.root_srvs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_srvs.clone().into_iter().enumerate() {
                    // A host ray-tracing structure (`crate::emit::sites`): shape 16, its element
                    // type (tag 0) i32 (4), as the HLSL compiler declares one.
                    let rtas = super::sites::is_rtas_slot(slot);
                    let (u, shape, extra) = if rtas {
                        let ty = self.m.named_struct("struct.RaytracingAccelerationStructure", vec![self.t.i32]);
                        let p = self.m.ptr(ty);
                        let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, 4))];
                        (self.m.undef(p), 16, Some(self.m.md_node(extra)))
                    } else {
                        (u, 11, None)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, shape)),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 4,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: shape,
                    });
                }
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_uavs.clone().into_iter().enumerate() {
                    // Id, variable, name, space, lower bound, range size,
                    // shape (11: raw buffer), globally coherent, counter,
                    // rasterizer ordered, no extra properties.
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(no),
                        Some(no),
                        Some(no),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 7,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 11,
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if self.samplers > 0 {
                let ty = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for n in 0..self.samplers {
                    let kind = (self.cmp_samplers >> n & 1) as u32;
                    let ops = vec![
                        Some(i32c(&mut self, n)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, n)),
                        Some(i32c(&mut self, 1)),
                        // Sampler kind: 1 comparison.
                        Some(i32c(&mut self, kind)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register: n,
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            // PSV0 lists them as the module does: CBVs, samplers, SRVs, UAVs.
            bindings.sort_by_key(|b| match b.kind {
                2 => 0,
                1 => 1,
                7 => 3,
                _ => 2,
            });
        }
        if let Some(r) = resources {
            self.m.named_md("dx.resources", vec![r]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        if graphics {
            // shortcut: every output is declared to depend on every input; the
            // exact sets need a dependence pass. Drivers read this state.
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            let mut view = vec![ni, no];
            // Mesh shaders have no inputs: then the primitive outputs' count.
            if self.mesh.is_some() {
                view.push(scalars(&self.prims));
            }
            for _ in 0..ni {
                for k in 0..no.div_ceil(32) {
                    let bits = (no - 32 * k).min(32);
                    view.push(if bits == 32 {
                        u32::MAX
                    } else {
                        (1 << bits) - 1
                    });
                }
            }
            // A geometry shader lists four streams: the other three have
            // no outputs.
            if self.geometry.is_some() {
                view.extend([0, 0, 0]);
            }
            let arr = self.m.array(view.len() as u32, self.t.i32);
            let elems: Vec<V> = view.iter().map(|&v| self.m.i32(v)).collect();
            let arr = self.m.aggregate(arr, &elems);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        let sigs = if graphics {
            let ins = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![ins, outs, prims]))
        } else {
            None
        };
        // A pixel shader with an SV_StencilRef output (as DXC collects it).
        if self.pixel && self.outputs.iter().any(|o| o.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        // Entry properties: shader flags (tag 0), geometry state (1),
        // thread-group size (4), wave size (11).
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let f = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(f));
        }
        if let Some(g) = self.geometry {
            // Input primitive (3: triangles), maximum vertices, stream
            // mask, output topology (5: triangle strips), instances.
            props.push(i32c(&mut self, 1));
            let state = [3, g.max_vertices, 1, 5, 1].map(|n| Some(i32c(&mut self, n)));
            props.push(self.m.md_node(state.to_vec()));
        }
        if let Some(threads) = self.host_threads() {
            let t = threads.map(|n| Some(i32c(&mut self, n)));
            let t = self.m.md_node(t.to_vec());
            match self.mesh {
                // Mesh state (tag 9): threads, maximum vertices and
                // primitives, topology, payload bytes.
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|n| Some(i32c(&mut self, n)));
                    let mut node = vec![Some(t)];
                    node.extend(state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(t);
                }
            }
        }
        if let Some(n) = self.wave_size {
            props.push(i32c(&mut self, 11));
            let n = Some(i32c(&mut self, n));
            props.push(self.m.md_node(vec![n]));
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("larp");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        let (name, kind) = self.program_kind();
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(six)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        // (`LARP_JOIN_EDGES`: one exit block for a loop whose exits all lead
        // to one join, as DXC writes them; before the latches are made one)
        if super::join_edges() {
            self.m.skip_empty_edges();
        }
        // dxil-spirv's structurizer (vkd3d-proton v3.1-83 and later) takes
        // the module as the lowering made it, once every loop has one latch.
        self.m.single_latches();
        let bitcode = self.m.write();
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::NATIVE_16BIT != 0 {
            features |= 0x4_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = container::signature(&self.inputs, true);
        let osg1 = container::signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs.iter().any(|o| (17..=19).contains(&o.kind))
        } else {
            self.outputs.iter().any(|o| o.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.map(|m| (m, self.lds_dwords * 4)),
            geometry: self.geometry.map(|g| g.max_vertices),
            bindings: &bindings,
            threads: self.host_threads().unwrap_or_default(),
            wave_size: self.wave_size,
        });
        let hash = [0u8; 20];
        let psg1 = container::signature(&self.prims, false);
        let mut parts: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            parts.push((b"PSG1", &psg1));
        }
        parts.extend([(b"PSV0", &psv0[..]), (b"HASH", &hash), (b"DXIL", &dxil)]);
        (container::build(&parts), moved)
    }

    /// The program's kind as DXIL names and numbers it: 0 pixel, 1 vertex,
    /// 2 geometry, 5 compute, 13 mesh.
    fn program_kind(&self) -> (&'static str, u32) {
        match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        }
    }

    /// The user-data buffer's annotation carries its size, known only now.
    fn fix_user_data_size(&mut self, size: u32) {
        let old = [self.m.i32(13), self.m.i32(u32::MAX)];
        let old = self.m.aggregate(self.t.props, &old);
        let new = [self.m.i32(13), self.m.i32(size)];
        let new = self.m.aggregate(self.t.props, &new);
        self.m.replace_const(old, new);
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, v: u32| {
                let c = s.m.i32(v);
                Some(s.m.md_value(c))
            };
            let c8 = |s: &mut Self, v: u8| {
                let c = s.m.i8(v);
                Some(s.m.md_value(c))
            };
            let idx = c32(self, e.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if e.usage != 0 {
                let (tag, mask) = (c32(self, 3), c32(self, u32::from(e.usage)));
                Some(self.m.md_node(vec![tag, mask]))
            } else {
                None
            };
            let ops = vec![
                c32(self, id as u32),
                Some(self.m.md_str(&e.name)),
                c8(self, e.comp),
                c8(self, e.kind),
                indices,
                c8(self, e.interp),
                c32(self, 1),
                c8(self, e.cols),
                c32(self, e.row.unwrap_or(u32::MAX)),
                c8(self, if e.row.is_some() { e.col } else { u8::MAX }),
                usage,
            ];
            list.push(Some(self.m.md_node(ops)));
        }
        Some(self.m.md_node(list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::lower::{heap_first_lane_for, with_lane_pairs};

    #[test]
    fn micro_sampler_reuse_is_local_to_block_index_and_comparison_kind() {
        let mut s = Shader::new(true);
        let e = s.entry;
        let other = s.m.new_block();
        let a = s.sampler_handle(e, 2);
        let b = s.sampler_handle(e, 3);
        assert_ne!(a, b);
        assert_ne!(s.sampler_handle(other, 2), a);
        assert_eq!(s.sampler_handle(e, 2), a);
        s.cmp_samplers |= 1 << 2;
        let cmp = s.sampler_handle(e, 2);
        assert_ne!(a, cmp);
        assert_eq!(s.sampler_handle(e, 2), cmp);
    }

    /// Pure decision table for `LARP_HEAP_FIRST_LANE`: the rule with the AMD
    /// Windows defaults off (the table) and on (after it); asked for, as asked.
    #[test]
    fn heap_first_lane_decision_table() {
        let cases = [
            // (is_amd, on_wine, env_override, expected)
            (true, false, None, false),
            (true, true, None, false),
            (false, false, None, false),
            (false, true, None, false),
            (true, false, Some(""), false),
            (true, false, Some("  "), false),
            (true, false, Some("0"), false),
            (true, false, Some(" 0 "), false),
            (true, true, Some("1"), true),
            (false, false, Some("1"), true),
            (false, true, Some(" 1 "), true),
            (false, false, Some("0"), false),
        ];
        for (is_amd, on_wine, override_val, expected) in cases {
            assert_eq!(
                heap_first_lane_for(
                    false,
                    is_amd,
                    on_wine,
                    larp_core::switch::asked_in(
                        "LARP_HEAP_FIRST_LANE",
                        override_val.map(std::ffi::OsStr::new)
                    )
                ),
                expected,
                "is_amd={is_amd} on_wine={on_wine} override={override_val:?}"
            );
        }
        // With the AMD Windows defaults on: on for an AMD host outside Wine
        // only, and still as asked.
        assert!(heap_first_lane_for(true, true, false, None));
        assert!(!heap_first_lane_for(true, true, true, None));
        assert!(!heap_first_lane_for(true, false, false, None));
        assert!(!heap_first_lane_for(true, true, false, Some(false)));
        // Read as larp_core reads them: each off word turns an on default
        // off; an empty or another value keeps it.
        let on_amd = |v: &str| {
            let value = Some(std::ffi::OsStr::new(v));
            let asked = larp_core::switch::asked_in("LARP_HEAP_FIRST_LANE", value);
            heap_first_lane_for(true, true, false, asked)
        };
        for off in ["0", "off", "false", "no", " OFF ", "No\r\n"] {
            assert!(!on_amd(off), "{off:?}");
        }
        for kept in ["", "  ", "2", "maybe"] {
            assert!(on_amd(kept), "{kept:?}");
        }
    }

    /// A program of `LARP_HEAP_NONUNIFORM`: every index that is no constant is marked, and
    /// none is read as one lane's.
    #[test]
    fn heap_indices_of_a_program_that_needs_it_are_marked() {
        let marks = |on| {
            crate::emit::lower::with_heap_index_per_lane(on, || {
                HEAP_HANDLES.take();
                let mut s = Shader::new(true);
                let entry = s.entry;
                let zero = s.m.i32(0);
                let index = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
                let fixed = s.m.i32(42);
                s.heap_handle_with_first_lane(entry, index, false, false, (11, 0), true);
                s.heap_handle_with_first_lane(entry, fixed, false, false, (11, 0), true);
                (HEAP_HANDLES.take(), s.flags & flags::WAVE_OPS != 0)
            })
        };
        assert_eq!(marks(false), (vec![(false, false), (false, false)], true));
        assert_eq!(marks(true), (vec![(false, true), (false, false)], false));
    }

    /// `heap_handle_with_first_lane` scalarizes non-constant, uniform
    /// pixel-shader heap indices with `WAVE_OPS` when enabled, while leaving
    /// disabled, non-pixel, non-uniform, constant, and lane-paired calls alone.
    /// Does not touch process-global `HOST_IS_AMD` or environment variables.
    #[test]
    fn heap_handle_first_lane_pixel_only() {
        // 1. Enabled + pixel + dynamic + uniform -> sets WAVE_OPS.
        let mut ps = Shader::new(true);
        let entry = ps.entry;
        let zero = ps.m.i32(0);
        let dyn_idx = ps.op(entry, "threadId.i32", Attr::ReadNone, ps.t.i32, 93, &[zero]);
        ps.heap_handle_with_first_lane(entry, dyn_idx, false, false, (11, 0), true);
        assert_ne!(ps.flags & flags::WAVE_OPS, 0);

        // 2. Disabled + pixel + dynamic + uniform -> never sets WAVE_OPS.
        let mut ps_off = Shader::new(true);
        let entry = ps_off.entry;
        let zero = ps_off.m.i32(0);
        let dyn_idx = ps_off.op(entry, "threadId.i32", Attr::ReadNone, ps_off.t.i32, 93, &[zero]);
        ps_off.heap_handle_with_first_lane(entry, dyn_idx, false, false, (11, 0), false);
        assert_eq!(ps_off.flags & flags::WAVE_OPS, 0);

        // 3. Enabled + pixel + non-uniform -> never sets WAVE_OPS.
        let mut ps_nu = Shader::new(true);
        let entry = ps_nu.entry;
        let zero = ps_nu.m.i32(0);
        let dyn_idx = ps_nu.op(entry, "threadId.i32", Attr::ReadNone, ps_nu.t.i32, 93, &[zero]);
        ps_nu.heap_handle_with_first_lane(entry, dyn_idx, false, true, (11, 0), true);
        assert_eq!(ps_nu.flags & flags::WAVE_OPS, 0);

        // 4. Enabled + pixel + constant index -> never sets WAVE_OPS.
        let mut ps_const = Shader::new(true);
        let entry = ps_const.entry;
        let c_idx = ps_const.m.i32(42);
        ps_const.heap_handle_with_first_lane(entry, c_idx, false, false, (11, 0), true);
        assert_eq!(ps_const.flags & flags::WAVE_OPS, 0);

        // 5. Enabled + non-pixel (compute/mesh) -> never sets WAVE_OPS.
        let mut cs = Shader::new(false);
        let entry = cs.entry;
        let zero = cs.m.i32(0);
        let dyn_idx = cs.op(entry, "threadId.i32", Attr::ReadNone, cs.t.i32, 93, &[zero]);
        cs.heap_handle_with_first_lane(entry, dyn_idx, false, false, (11, 0), true);
        assert_eq!(cs.flags & flags::WAVE_OPS, 0);

        // 6. Enabled + pixel inside lane-paired execution -> never sets WAVE_OPS.
        let mut ps_lp = Shader::new(true);
        let entry = ps_lp.entry;
        let zero = ps_lp.m.i32(0);
        let dyn_idx = ps_lp.op(entry, "threadId.i32", Attr::ReadNone, ps_lp.t.i32, 93, &[zero]);
        with_lane_pairs(|| {
            ps_lp.heap_handle_with_first_lane(entry, dyn_idx, false, false, (11, 0), true);
        });
        assert_eq!(ps_lp.flags & flags::WAVE_OPS, 0);
    }

    use crate::emit::bitcode::{Bin, Term};

    fn slow_op(
        s: &mut Shader,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let mut params = vec![s.t.i32];
        params.extend(args.iter().map(|&a| s.m.type_of(a)));
        let fty = s.m.func_ty(ret, params);
        s.m.ptr(fty);
        let f = s.m.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![s.m.i32(opcode)];
        all.extend(args);
        s.m.call(block, f, all)
    }

    fn build_shader(use_fast: bool) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let h_srv = s.root_srv_handle(0);
        let h_uav = s.root_uav_handle(1);
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let undef = s.m.undef(s.t.i32);
        let four = s.m.i32(4);
        let mask = s.m.i8(15);
        let i32t = s.t.i32;
        let res_ret = s.t.res_ret;
        let voidt = s.t.void;
        let mut acc = zero;
        for step in 0..16u32 {
            let off = s.m.i32(step * 4);
            let loaded = if use_fast {
                s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, off, undef, mask, four])
            } else {
                let last = s.m.i32(0x7fff_ffc0);
                let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[off, last]);
                slow_op(&mut s, b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, clamped, undef, mask, four])
            };
            let v0 = s.m.extract(b, loaded, 0);
            let sum = if use_fast {
                s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            } else {
                slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            };
            acc = s.m.bin(b, Bin::Add, sum, one);
        }
        let store_off = s.m.i32(64);
        if use_fast {
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, store_off, undef, acc, acc, acc, acc, mask, four]);
        } else {
            let last = s.m.i32(0x7fff_ffc0);
            let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[store_off, last]);
            slow_op(&mut s, b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, clamped, undef, acc, acc, acc, acc, mask, four]);
        }
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    #[test]
    fn slot_strides_pruned_only_after_last_use() {
        for live in [false, true] {
            let mut s = Shader::new(false);
            s.threads = Some([1, 1, 1]);
            let b = s.entry;
            let h = s.root_srv_handle(super::SLOT_STRIDES);
            let zero = s.m.i32(0);
            let r = s.raw_buffer_load_i32(b, h, zero, 1, 4, true);
            if live {
                let v = s.m.extract(b, r, 0);
                let out = s.root_uav_handle(1);
                let undef = s.m.undef(s.t.i32);
                let mask = s.m.i8(15);
                let four = s.m.i32(4);
                s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140,
                     &[out, zero, undef, v, v, v, v, mask, four]);
            }
            s.m.terminate(b, Term::Ret);
            let mut roots = Vec::new();
            s.finish_with_bindings(None, Some(&mut roots));
            assert_eq!(roots.contains(&super::SLOT_STRIDES), live);
        }
    }

    #[test]
    fn shader_op_fast_path_matches_slow_path_bit_exact() {
        assert_eq!(build_shader(true), build_shader(false));
    }

    #[test]
    fn translation_finalization_defers_discard_for_multi_return_pixel_shader() {
        // emit::translate reaches this finalization path through emit_program.
        // Build multiple reachable returns because the existing quad_mask_ps
        // fixture has one Ret and cannot exercise this transform.
        fn shader() -> Shader {
            let mut shader = Shader::new(true);
            let discard = shader.m.new_block();
            let normal = shader.m.new_block();
            let condition = shader.m.undef(shader.t.i1);
            shader
                .m
                .terminate(shader.entry, Term::CondBr(condition, discard, normal));
            let kill = shader.m.bool(true);
            shader.op(discard, "discard", Attr::NoUnwind, shader.t.void, 82, &[kill]);
            shader.m.terminate(discard, Term::Ret);
            shader.m.terminate(normal, Term::Ret);
            shader
        }

        for single in [false, true] {
            let (off, off_moved) = shader().finish_with_exits(Some((false, single)));
            let (again, _) = shader().finish_with_exits(Some((false, single)));
            let (on, on_moved) = shader().finish_with_exits(Some((true, single)));
            assert_eq!(off_moved, 0);
            assert_eq!(off, again, "disabled output changed, single={single}");
            assert_eq!(on_moved, 1, "single={single}");
            assert_ne!(off, on, "discard did not change DXIL, single={single}");
            eprintln!("single={single}: off={} bytes, on={} bytes", off.len(), on.len());
        }
    }
}

#[cfg(test)]
thread_local! {
    /// While set ([`recording`]): the `dx.op` calls a translation on this
    /// thread emits, by name, and its handles' properties, in order.
    static RECORDED: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record(what: impl FnOnce() -> String) {
    RECORDED.with(|r| {
        if let Some(all) = r.borrow_mut().as_mut() {
            all.push(what());
        }
    });
}

/// Runs `f`, and gives what it emitted ([`RECORDED`]) with its result.
#[cfg(test)]
pub(crate) fn recording<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    RECORDED.with(|r| *r.borrow_mut() = Some(Vec::new()));
    let out = f();
    let all = RECORDED.with(|r| r.borrow_mut().take()).unwrap_or_default();
    (out, all)
}

#[cfg(test)]
thread_local! {
    /// How many mesh shaders [`Shader::try_fold_mesh_wave32`] folded on this thread, for tests.
    pub(crate) static MESH_FOLDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod mesh_fold_tests {
    use super::*;
    use super::super::bitcode::{Bin, Term, pred};

    #[test]
    fn a_mesh_whose_lanes_never_meet_folds_to_one_wave_of_32() {
        use super::super::lower::TEST_HOST_WAVE32;
        struct ResetWave(Option<bool>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _guard = ResetWave(TEST_HOST_WAVE32.replace(Some(true)));
        struct ResetIntel(Option<bool>);
        impl Drop for ResetIntel {
            fn drop(&mut self) {
                super::super::lower::TEST_HOST_INTEL.set(self.0);
            }
        }
        let _intel = ResetIntel(super::super::lower::TEST_HOST_INTEL.replace(Some(true)));

        let make_mesh = |out_rows: u32, with_lds: bool, with_barrier: bool, with_quad: bool, with_uav_store: bool| {
            let mut s = Shader::new(false);
            s.threads = Some([128, 1, 1]);
            s.mesh = Some(Mesh {
                max_vertices: 128,
                max_primitives: 128,
                topology: 2,
            });
            for row in 0..out_rows {
                s.outputs.push(SigElement {
                    name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                    index: if row == 0 { 0 } else { row - 1 },
                    kind: if row == 0 { 3 } else { 0 },
                    comp: 9,
                    interp: 0,
                    row: Some(row),
                    col: 0,
                    cols: 4,
                    usage: 0xF,
                    half: false,
                });
            }
            if with_lds {
                s.lds_dwords = 16;
                let _ = s.lds();
            }
            let b = s.entry;
            let void = s.t.void;
            let i32t = s.t.i32;
            let c128 = s.m.i32(128);
            s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[c128, c128]);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if with_barrier {
                let m9 = s.m.i32(9);
                s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m9]);
            }
            if with_quad {
                let lane0 = s.m.i32(0);
                let _ = s.op(b, "quadReadLaneAt.i32", Attr::NoUnwind, i32t, 122, &[tid, lane0]);
            }
            if with_uav_store {
                let uav = s.root_uav_handle(0);
                let zero = s.m.i32(0);
                let undef = s.m.undef(i32t);
                let mask = s.m.i8(1);
                let align = s.m.i32(4);
                s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, tid, undef, undef, undef, mask, align]);
            }
            let z = s.m.i32(0);
            let zero_f = s.m.f32(0);
            for col in 0..4u8 {
                let col = s.m.i8(col);
                let args = [z, z, col, zero_f, tid];
                s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
            s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[tid, z, z, z]);
            s.m.terminate(b, Term::Ret);
            s
        };
        // Every row the 32 lanes write over their passes: each of the 128 exactly once,
        // as the vertex of its SV_Position and as its primitive.
        let rows_written = |s: &Shader| {
            let mut vertices = Vec::new();
            let mut primitives = Vec::new();
            for lane in 0..32 {
                for (code, row) in s.m.mesh_rows_of_lane(lane) {
                    if code == 171 {
                        vertices.push(row);
                    } else {
                        primitives.push(row);
                    }
                }
            }
            vertices.sort_unstable();
            vertices.dedup();
            primitives.sort_unstable();
            (vertices, primitives)
        };
        let validate = |dxil: Vec<u8>, what: &str| {
            use super::super::validator::Validator;
            if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
                let mut copy = dxil;
                v.validate(&mut copy)
                    .unwrap_or_else(|e| panic!("{what}: DXIL validation failed: {e:?}"));
            }
        };

        // A wave32 host must also have a supported vendor.
        super::super::lower::TEST_HOST_INTEL.set(Some(false));
        let mut other = make_mesh(1, false, false, false, false);
        assert!(!other.try_fold_mesh_wave32_with(false));
        assert_eq!(other.threads, Some([128, 1, 1]));
        let mut nvidia = make_mesh(1, false, false, false, false);
        assert!(nvidia.try_fold_mesh_wave32_with(true));
        assert_eq!(nvidia.threads, Some([32, 1, 1]));
        super::super::lower::TEST_HOST_INTEL.set(Some(true));
        let mut intel = make_mesh(1, false, false, false, false);
        assert!(intel.try_fold_mesh_wave32_with(false));
        assert_eq!(intel.threads, Some([32, 1, 1]));

        // 1. Waves of 64 (AMD): left as it is.
        TEST_HOST_WAVE32.set(Some(false));
        let mut s_wave64 = make_mesh(1, false, false, false, false);
        assert!(!s_wave64.try_fold_mesh_wave32_with(false));
        assert_eq!(s_wave64.threads, Some([128, 1, 1]));
        TEST_HOST_WAVE32.set(Some(true));

        // 2. Waves of 32: folds, whatever its outputs' size.
        for rows in [1, 9, 16] {
            let mut s = make_mesh(rows, false, false, false, false);
            assert!(s.try_fold_mesh_wave32_with(false), "{rows} rows");
            assert_eq!(s.threads, Some([32, 1, 1]));
            let (counts_b0, counts_all, flat_calls, reached) = s.m.mesh_fold_summary();
            assert_eq!((counts_b0, counts_all), (1, 1), "setMeshOutputCounts once, in block 0");
            assert_eq!(flat_calls, 1, "flattenedThreadIdInGroup once, in block 0");
            assert!(reached >= 4, "entry, loop header, body, latch, exit");
            let (vertices, primitives) = rows_written(&s);
            let all: Vec<i64> = (0..128).collect();
            assert_eq!(vertices, all, "{rows} rows: each pass writes its own 32 vertices");
            assert_eq!(primitives, all, "{rows} rows: each primitive exactly once");
            let dxil = s.finish();
            assert!(!dxil.is_empty());
            validate(dxil, "folded");
        }

        // The control: unfolded, one lane writes only its own row.
        let unfolded = make_mesh(1, false, false, false, false);
        let five = vec![(171, 5), (171, 5), (171, 5), (171, 5), (169, 5)];
        assert_eq!(unfolded.m.mesh_rows_of_lane(5), five);
        validate(unfolded.finish(), "unfolded");

        // An early return beside waveReadLaneFirst: refused (the returning lane could start
        // its next pass before the others reconverge). Without waveReadLaneFirst it folds.
        let early_return = |read_first: bool| {
            let mut s = make_mesh(1, false, false, false, false);
            let i32t = s.t.i32;
            let entry = s.entry;
            let tid = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if read_first {
                let _ = s.op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[tid]);
            }
            // entry: if tid < 64 { early: ret } else { rest: ret }
            assert!(matches!(s.m.term(entry), Some(Term::Ret)), "the fixture ends in Ret");
            let rest = s.m.new_block();
            let early = s.m.new_block();
            let k64 = s.m.i32(64);
            let low = s.m.cmp(entry, super::super::bitcode::pred::IULT, tid, k64);
            s.m.terminate(entry, Term::CondBr(low, early, rest));
            s.m.terminate(early, Term::Ret);
            s.m.terminate(rest, Term::Ret);
            s
        };
        let mut refused = early_return(true);
        assert!(!refused.try_fold_mesh_wave32_with(false), "early return + waveReadLaneFirst: no fold");
        assert_eq!(refused.threads, Some([128, 1, 1]));
        let mut folds = early_return(false);
        assert!(folds.try_fold_mesh_wave32_with(false), "an early return alone still folds");
        // Under LARP_MESH_FOLD: an early return beside a lane read of a value every pass
        // shares (the group's) folds; one of a value of the thread still does not.
        {
            let _switch = Hosts::set(true, true, Some(true));
            let mut thread_read = early_return(true);
            assert!(
                !thread_read.try_fold_mesh_wave32(),
                "a lane read of the thread's value: no fold"
            );
            let mut group_read = early_return(false);
            {
                let entry = group_read.entry;
                let i32t = group_read.t.i32;
                let x = group_read.m.i32(0);
                let group = group_read.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[x]);
                let read = "waveReadLaneFirst.i32";
                let _ = group_read.op(entry, read, Attr::NoUnwind, i32t, 118, &[group]);
            }
            assert!(group_read.try_fold_mesh_wave32(), "a lane read of the group's value folds");
        }

        // 3. Never folded: LDS, barrier, quad ops, UAV stores,
        //    stateful RayQuery intrinsics, and WaveSize(64) declarations must all be rejected.
        let mut bad_rayquery = make_mesh(1, false, false, false, false);
        {
            let b = bad_rayquery.entry;
            let i32t = bad_rayquery.t.i32;
            let zero = bad_rayquery.m.i32(0);
            // Insert allocateRayQuery (178, Effect::Writes) before Ret.
            let _ = bad_rayquery.op(b, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[zero]);
        }
        let mut bad_wave64 = make_mesh(1, false, false, false, false);
        bad_wave64.wave_size = Some(64);

        for (label, mut bad) in [
            ("lds", make_mesh(1, true, false, false, false)),
            ("barrier", make_mesh(1, false, true, false, false)),
            ("quad", make_mesh(1, false, false, true, false)),
            ("uav_store", make_mesh(1, false, false, false, true)),
            ("allocateRayQuery", bad_rayquery),
            ("wave_size_64", bad_wave64),
        ] {
            assert!(!bad.try_fold_mesh_wave32_with(false), "{label} mesh must NEVER fold to LS=32");
            assert_eq!(bad.threads, Some([128, 1, 1]), "{label} must preserve threads=[128,1,1]");
        }
        // Nor under `LARP_MESH_FOLD` (on NVIDIA): a barrier after the counts (in every pass),
        // quad ops, UAV stores.
        let _switch = Hosts::set(true, false, Some(true));
        for (label, mut bad) in [
            ("barrier", make_mesh(1, false, true, false, false)),
            ("quad", make_mesh(1, false, false, true, false)),
            ("uav_store", make_mesh(1, false, false, false, true)),
        ] {
            assert!(!bad.try_fold_mesh_wave32(), "{label}, LARP_MESH_FOLD: no fold");
            assert_eq!(bad.threads, Some([128, 1, 1]), "{label}");
        }
    }

    /// The host and the switch the fold sees on this thread, put back when dropped, a failed
    /// assertion included.
    struct Hosts(Option<bool>, Option<bool>, Option<bool>);

    impl Hosts {
        fn set(wave32: bool, intel: bool, switch: Option<bool>) -> Self {
            use super::super::lower::{TEST_HOST_INTEL, TEST_HOST_WAVE32};
            Hosts(
                TEST_HOST_WAVE32.replace(Some(wave32)),
                TEST_HOST_INTEL.replace(Some(intel)),
                TEST_MESH_FOLD.replace(switch),
            )
        }
    }

    impl Drop for Hosts {
        fn drop(&mut self) {
            use super::super::lower::{TEST_HOST_INTEL, TEST_HOST_WAVE32};
            TEST_HOST_WAVE32.set(self.0);
            TEST_HOST_INTEL.set(self.1);
            TEST_MESH_FOLD.set(self.2);
        }
    }

    /// Mesh programs the fold takes with `LARP_MESH_FOLD` unset (on an Intel host), each
    /// with a part of the transform: values of the group hoisted before the passes (all), a
    /// branch on the thread joined by a phi (1), an early return (2), a lane read of a value
    /// of the group (3), groups of 64 and 96 threads (4, 5), and `threadIdInGroup.x` as the
    /// thread (6).
    fn pinned_fixture(kind: u32) -> Shader {
        let threads = match kind {
            4 => 64,
            5 => 96,
            _ => 128,
        };
        let mut s = Shader::new(false);
        s.threads = Some([threads, 1, 1]);
        s.mesh = Some(Mesh {
            max_vertices: threads,
            max_primitives: threads,
            topology: 2,
        });
        for row in 0..2u32 {
            s.outputs.push(SigElement {
                name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                index: if row == 0 { 0 } else { row - 1 },
                kind: if row == 0 { 3 } else { 0 },
                comp: 9,
                interp: 0,
                row: Some(row),
                col: 0,
                cols: 4,
                usage: 0xF,
                half: false,
            });
        }
        let b = s.entry;
        let (void, i32t) = (s.t.void, s.t.i32);
        let n = s.m.i32(threads);
        s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
        let zero = s.m.i32(0);
        let tid = if kind == 6 {
            s.op(b, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[zero])
        } else {
            s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[])
        };
        let group = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let three = s.m.i32(3);
        let scaled = s.m.bin(b, Bin::Mul, group, three);
        let nothing = s.m.bin(b, Bin::And, scaled, zero);
        let row = s.m.bin(b, Bin::Add, tid, nothing);
        let write = |s: &mut Shader, blk: usize, row: V| {
            let f0 = s.m.f32(0);
            for col in 0..4u8 {
                let col = s.m.i8(col);
                let args = [zero, zero, col, f0, row];
                s.op(blk, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
            s.op(blk, "emitIndices", Attr::NoUnwind, void, 169, &[row, zero, zero, zero]);
        };
        match kind {
            1 => {
                let (a, c, j) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
                let k64 = s.m.i32(64);
                let low = s.m.cmp(b, pred::IULT, tid, k64);
                s.m.terminate(b, Term::CondBr(low, a, c));
                let x = s.m.bin(a, Bin::Or, row, zero);
                s.m.terminate(a, Term::Br(j));
                let y = s.m.bin(c, Bin::Xor, row, zero);
                s.m.terminate(c, Term::Br(j));
                let p = s.m.phi(j, i32t);
                s.m.set_phi(p, vec![(x, a), (y, c)]);
                write(&mut s, j, p);
                s.m.terminate(j, Term::Ret);
            }
            2 => {
                let (early, rest) = (s.m.new_block(), s.m.new_block());
                let k64 = s.m.i32(64);
                let low = s.m.cmp(b, pred::IULT, tid, k64);
                s.m.terminate(b, Term::CondBr(low, early, rest));
                write(&mut s, early, row);
                s.m.terminate(early, Term::Ret);
                write(&mut s, rest, row);
                s.m.terminate(rest, Term::Ret);
            }
            3 => {
                let first = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[group]);
                let none = s.m.bin(b, Bin::And, first, zero);
                let row = s.m.bin(b, Bin::Add, row, none);
                write(&mut s, b, row);
                s.m.terminate(b, Term::Ret);
            }
            _ => {
                write(&mut s, b, row);
                s.m.terminate(b, Term::Ret);
            }
        }
        s
    }

    /// `blake3` of [`pinned_fixture`]'s module (`Module::write`), `(as built, as folded)`, from
    /// main at cc8ecda8e (the same programs, folded on an Intel host by main's fold).
    const MAIN_BYTES: [(&str, &str); 7] = [
        (
            "f40b9139b4a382b8118d46bccb2213606f8a9569f7fbb12b19fcc9d7a38a3d7d",
            "f35cca01fb6d4b7b3528200d3b509add02af8a09633fd1f4d3b88133ccfa16e1",
        ),
        (
            "f45e3d8477765f94a30087927459245aaf6df0324f91f4cf3b66273f99e4259d",
            "20aff1c5fa83d7a8d9402f85ee76f083c90e9c12d12956ce02b33dcf336491af",
        ),
        (
            "adfa5105a77cfacdc5228b746c53e83e9b1f9e21eb7bf50148a583c088147b59",
            "09aa203df1bcaa29d26616b89c34ba8d8bcb5d20261c7a136342411f2b93627c",
        ),
        (
            "cc528544650f23ef61d6d90b1c2ba7570b5586420be6b906342f3bf0553a2055",
            "1aaad73cf43ad6f92ef80612f589ba43a8133f8e8368b623ae7b8c3cfaddbde4",
        ),
        (
            "2838e983f6d850842964f49928bfa409455e4682adc39c3428e6c0dc7b0f9c3f",
            "2653a3b0377e449a790db5a35b777b280f1f86254b4fb4ebb45502e9e45b338a",
        ),
        (
            "458e63aa01763c60cffcd1659eddf7b3e017b7d2709994927b73786ae3530057",
            "ceef3db5211872903bc6e15071079bea6c8d87201e0acfafc289d2e8a44c05f1",
        ),
        (
            "b194786ffb9570961a844a13a1db2ec8837a9a8b96a074e4903a6e208dd906f5",
            "23b6f4caa5cfa73b4dec2bd154e88a55e7730587fa0c28061804126e0c3b2af3",
        ),
    ];

    fn digest(s: &Shader) -> String {
        blake3::hash(&s.m.write()).to_hex().to_string()
    }

    /// With `LARP_MESH_FOLD` unset the fold writes what main writes, byte for byte: on an Intel
    /// or NVIDIA host it folds each program exactly as main does on Intel, elsewhere it leaves
    /// it as it is. (If a
    /// change elsewhere moves these bytes on main too, take the new digests from main's output.)
    #[test]
    fn with_the_switch_unset_the_fold_writes_what_main_writes() {
        for (kind, (built, folded)) in (0u32..).zip(MAIN_BYTES) {
            {
                let _intel = Hosts::set(true, true, Some(false));
                let mut s = pinned_fixture(kind);
                assert_eq!(digest(&s), built, "kind {kind}: not the program main folded");
                assert!(s.try_fold_mesh_wave32(), "kind {kind}: Intel folds it");
                assert_eq!(digest(&s), folded, "kind {kind}: not main's fold, byte for byte");
                let mut direct = pinned_fixture(kind);
                let passes = direct.threads.map_or(0, |t| t[0] / 32);
                let i32t = direct.t.i32;
                assert!(direct.m.fold_mesh_wave32(passes, i32t), "kind {kind}");
                assert_eq!(digest(&direct), folded, "kind {kind}: Module::fold_mesh_wave32 alike");
            }
            let _not_intel = Hosts::set(true, false, Some(false));
            let mut s = pinned_fixture(kind);
            assert!(s.try_fold_mesh_wave32_with(true), "kind {kind}: NVIDIA folds it");
            assert_eq!(digest(&s), folded, "kind {kind}, NVIDIA: the fold Intel gets");
            let mut s = pinned_fixture(kind);
            assert!(!s.try_fold_mesh_wave32_with(false), "kind {kind}: another vendor, the switch unset: no fold");
            assert_eq!(digest(&s), built, "kind {kind}: left as it is");
        }
    }

    /// `LARP_MESH_FOLD` folds the same programs whoever made the card, and to
    /// the same bytes: constant counts in the entry block take no other path under the switch.
    /// Waves of 64 (AMD) are left as they are.
    #[test]
    fn the_switch_folds_constant_counts_on_nvidia_as_main_does_on_intel() {
        for (kind, (built, folded)) in (0u32..).zip(MAIN_BYTES) {
            for intel in [false, true] {
                let _hosts = Hosts::set(true, intel, Some(true));
                let mut s = pinned_fixture(kind);
                assert!(s.try_fold_mesh_wave32(), "kind {kind}, Intel {intel}: folds");
                assert_eq!(s.threads, Some([32, 1, 1]));
                assert_eq!(digest(&s), folded, "kind {kind}, Intel {intel}: main's fold");
            }
            let _amd = Hosts::set(false, false, Some(true));
            let mut s = pinned_fixture(kind);
            assert!(!s.try_fold_mesh_wave32(), "kind {kind}: waves of 64, no fold");
            assert_eq!(digest(&s), built);
        }
    }

    /// A mesh program of `threads` lanes with two output rows and no code yet.
    fn mesh_program(threads: u32) -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([threads, 1, 1]);
        s.mesh = Some(Mesh {
            max_vertices: threads,
            max_primitives: threads,
            topology: 2,
        });
        for row in 0..2u32 {
            s.outputs.push(SigElement {
                name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                index: if row == 0 { 0 } else { row - 1 },
                kind: if row == 0 { 3 } else { 0 },
                comp: 9,
                interp: 0,
                row: Some(row),
                col: 0,
                cols: 4,
                usage: 0xF,
                half: false,
            });
        }
        s
    }

    /// The thread's index in the group (`flattenedThreadIdInGroup`), in `block`.
    fn thread_id(s: &mut Shader, block: usize) -> V {
        let i32t = s.t.i32;
        s.op(block, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[])
    }

    /// The group's index (`groupId.x`), in `block`.
    fn group_id(s: &mut Shader, block: usize) -> V {
        let (i32t, x) = (s.t.i32, s.m.i32(0));
        s.op(block, "groupId.i32", Attr::ReadNone, i32t, 94, &[x])
    }

    /// `setMeshOutputCounts(vertices, primitives)` in `block`.
    fn set_counts(s: &mut Shader, block: usize, vertices: V, primitives: V) {
        let void = s.t.void;
        s.op(block, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[vertices, primitives]);
    }

    /// A group barrier (group-shared memory too) in `block`.
    fn barrier(s: &mut Shader, block: usize) {
        let (void, mode) = (s.t.void, s.m.i32(9));
        s.op(block, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }

    /// A branch from `block` on the thread (`tid < 64`) or on the group (`group < 4`), whose
    /// sides meet in a new block with the phi `x` (`0` on the first side, `64` on the other):
    /// gives the block and `x`.
    fn branch_to_phi(s: &mut Shader, block: usize, tid: V, on_thread: bool) -> (usize, V) {
        let group = group_id(s, block);
        let (low, join) = (s.m.new_block(), s.m.new_block());
        let (k4, k64) = (s.m.i32(4), s.m.i32(64));
        let c = if on_thread {
            s.m.cmp(block, pred::IULT, tid, k64)
        } else {
            s.m.cmp(block, pred::IULT, group, k4)
        };
        s.m.terminate(block, Term::CondBr(c, low, join));
        s.m.terminate(low, Term::Br(join));
        let i32t = s.t.i32;
        let x = s.m.phi(join, i32t);
        let zero = s.m.i32(0);
        s.m.set_phi(x, vec![(zero, low), (k64, block)]);
        (join, x)
    }

    /// `(tid & 63) | x`, in `block`.
    fn low_row_or(s: &mut Shader, block: usize, tid: V, x: V) -> V {
        let k63 = s.m.i32(63);
        let low = s.m.bin(block, Bin::And, tid, k63);
        s.m.bin(block, Bin::Or, low, x)
    }

    /// Writes row `row` in `block`: its vertex (the position) and its primitive.
    fn write_row(s: &mut Shader, block: usize, row: V) {
        let void = s.t.void;
        let (zero, f0) = (s.m.i32(0), s.m.f32(0));
        for col in 0..4u8 {
            let col = s.m.i8(col);
            let args = [zero, zero, col, f0, row];
            s.op(block, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
        }
        s.op(block, "emitIndices", Attr::NoUnwind, void, 169, &[row, zero, zero, zero]);
    }

    /// Ends `block`: row `tid` is written where it is below `n`, then the program returns.
    fn write_rows_below(s: &mut Shader, block: usize, tid: V, n: V) {
        let (write, done) = (s.m.new_block(), s.m.new_block());
        let below = s.m.cmp(block, pred::IULT, tid, n);
        s.m.terminate(block, Term::CondBr(below, write, done));
        write_row(s, write, tid);
        s.m.terminate(write, Term::Br(done));
        s.m.terminate(done, Term::Ret);
    }

    /// Every `(opcode, row)` the first `lanes` lanes of group `group` write, sorted: a folded
    /// program's wave of 32 over all its passes, or each thread of a program as it was. The
    /// lanes run in order over one group-shared memory, so thread 0's broadcast reaches the rest.
    fn rows_of(s: &Shader, lanes: i64, group: i64) -> Vec<(i64, i64)> {
        let mut lds = std::collections::HashMap::new();
        let mut all: Vec<(i64, i64)> = (0..lanes).flat_map(|l| s.m.mesh_rows_in(l, group, &mut lds)).collect();
        all.sort_unstable();
        all
    }

    /// Groups 0 and 63, for which the computed-count programs give 65 and 128 outputs.
    const GROUPS: [i64; 2] = [0, 63];

    /// Folds `s` and checks the fold: one wave of 32, the output counts set once and before
    /// every output (as DXIL asks), and the rows the program wrote before, each as often, in
    /// each of [`GROUPS`].
    fn folds_alike(mut s: Shader, what: &str) {
        let threads = s.threads.map_or(0, |t| t[0]);
        let before = GROUPS.map(|g| rows_of(&s, i64::from(threads), g));
        assert!(s.try_fold_mesh_wave32(), "{what}: folds");
        assert_eq!(s.threads, Some([32, 1, 1]), "{what}");
        assert!(s.m.mesh_counts_set_once_before_outputs(), "{what}: counts once, before outputs");
        for (g, before) in GROUPS.iter().zip(before) {
            assert_eq!(rows_of(&s, 32, *g), before, "{what}: the rows the program wrote in group {g}");
        }
    }

    /// The rows a program that writes the rows below `n` writes: each of `0..n` once as a
    /// primitive (169) and four times as a vertex column (171).
    fn rows_below(n: i64) -> Vec<(i64, i64)> {
        let mut rows: Vec<(i64, i64)> =
            (0..n).flat_map(|r| [(169, r), (171, r), (171, r), (171, r), (171, r)]).collect();
        rows.sort_unstable();
        rows
    }

    /// The computed counts reach the comparison that guards every row, before and after the
    /// fold: group 0 writes rows 0..65 and group 63 rows 0..128, for the counts computed in the
    /// entry block and for thread 0's broadcast of them through group-shared memory. (Counts
    /// read as 0 would write no row; a fold that set 128 would write every row in group 0.)
    #[test]
    fn computed_counts_guard_the_rows_before_and_after_the_fold() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn() -> Shader); 2] =
            [("in the entry block", computed_counts), ("thread 0's broadcast", || group_shared(Store::Thread0))];
        for (what, make) in forms {
            let mut s = make();
            for (g, n) in GROUPS.iter().zip([65, 128]) {
                assert_eq!(rows_of(&s, 128, *g), rows_below(n), "{what}: group {g} before the fold");
            }
            assert!(s.try_fold_mesh_wave32(), "{what}: folds");
            for (g, n) in GROUPS.iter().zip([65, 128]) {
                assert_eq!(rows_of(&s, 32, *g), rows_below(n), "{what}: group {g} after the fold");
            }
        }
    }

    /// Counts from the group (`(group & 63) + 65`, through `waveReadLaneFirst`), computed in the
    /// entry block; the rows below them are written.
    fn computed_counts() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let (k63, k65) = (s.m.i32(63), s.m.i32(65));
        let low = s.m.bin(b, Bin::And, group, k63);
        let n = s.m.bin(b, Bin::Add, low, k65);
        let i32t = s.t.i32;
        // (declared as the emitter declares its wave operations)
        s.flags |= flags::WAVE_OPS;
        let n = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[n]);
        set_counts(&mut s, b, n, n);
        write_rows_below(&mut s, b, tid, n);
        s
    }

    /// Counts set after a branch on the group, from the phi (64 or 128) where its sides meet.
    fn counts_after_a_group_branch() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let (other, join) = (s.m.new_block(), s.m.new_block());
        let four = s.m.i32(4);
        let few = s.m.cmp(b, pred::IULT, group, four);
        s.m.terminate(b, Term::CondBr(few, other, join));
        s.m.terminate(other, Term::Br(join));
        let i32t = s.t.i32;
        let n = s.m.phi(join, i32t);
        let (k64, k128) = (s.m.i32(64), s.m.i32(128));
        s.m.set_phi(n, vec![(k64, b), (k128, other)]);
        set_counts(&mut s, join, n, n);
        write_rows_below(&mut s, join, tid, n);
        s
    }

    /// `setMeshOutputCounts(tid + 1, tid + 1)`: counts no two threads agree on.
    fn thread_counts() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let one = s.m.i32(1);
        let n = s.m.bin(b, Bin::Add, tid, one);
        set_counts(&mut s, b, n, n);
        write_row(&mut s, b, tid);
        s.m.terminate(b, Term::Ret);
        s
    }

    /// A branch on the group joined by a phi of the thread's values, then constant counts in
    /// the join: the once-run form would have to take the phi again in each pass.
    fn thread_phi_before_counts() -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let (other, join) = (s.m.new_block(), s.m.new_block());
        let four = s.m.i32(4);
        let few = s.m.cmp(b, pred::IULT, group, four);
        s.m.terminate(b, Term::CondBr(few, other, join));
        let zero = s.m.i32(0);
        let same = s.m.bin(other, Bin::Or, tid, zero);
        s.m.terminate(other, Term::Br(join));
        let i32t = s.t.i32;
        let row = s.m.phi(join, i32t);
        s.m.set_phi(row, vec![(tid, b), (same, other)]);
        let k128 = s.m.i32(128);
        set_counts(&mut s, join, k128, k128);
        write_row(&mut s, join, row);
        s.m.terminate(join, Term::Ret);
        s
    }

    /// The phi of a branch, a barrier and constant counts where the branch's sides meet, then
    /// row `(tid & 63) | x`: the once-run form. On the thread, `x` is `0` in the first pass and
    /// `64` in the last two, so it cannot run once.
    fn phi_then_barrier(on_thread: bool) -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let tid = thread_id(&mut s, b);
        let (join, x) = branch_to_phi(&mut s, b, tid, on_thread);
        barrier(&mut s, join);
        let k128 = s.m.i32(128);
        set_counts(&mut s, join, k128, k128);
        let row = low_row_or(&mut s, join, tid, x);
        write_row(&mut s, join, row);
        s.m.terminate(join, Term::Ret);
        s
    }

    /// Constant counts, a branch whose sides meet in the phi `x`, a lane read of `x`, then the
    /// threads from 100 on return early, the others write row `(tid & 63) | read`. On the
    /// thread, `x` differs between the passes: a lane that returns early can start its next
    /// pass while the others are still at the read, which may then take that lane's `x`.
    fn lane_read_of_a_phi_then_an_early_return(on_thread: bool) -> Shader {
        let mut s = mesh_program(128);
        let b = s.entry;
        let k128 = s.m.i32(128);
        set_counts(&mut s, b, k128, k128);
        let tid = thread_id(&mut s, b);
        let (join, x) = branch_to_phi(&mut s, b, tid, on_thread);
        let i32t = s.t.i32;
        s.flags |= flags::WAVE_OPS;
        let read = s.op(join, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[x]);
        let (out, rest) = (s.m.new_block(), s.m.new_block());
        let k100 = s.m.i32(100);
        let past = s.m.cmp(join, pred::IUGE, tid, k100);
        s.m.terminate(join, Term::CondBr(past, out, rest));
        s.m.terminate(out, Term::Ret);
        let row = low_row_or(&mut s, rest, tid, read);
        write_row(&mut s, rest, row);
        s.m.terminate(rest, Term::Ret);
        s
    }

    /// Under `LARP_MESH_FOLD`, a phi that a branch on the thread decides depends on the thread,
    /// although each of its values is a constant: the once-run form does not take it (its
    /// value in the first pass would serve all four), nor a lane read of it where some lanes
    /// return early. The same programs branching on the group fold.
    #[test]
    fn the_switch_takes_a_phi_a_branch_on_the_thread_decides_as_the_threads() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn(bool) -> Shader); 2] = [
            ("a phi, a barrier and the counts", phi_then_barrier),
            ("a lane read of a phi, an early return", lane_read_of_a_phi_then_an_early_return),
        ];
        for (what, make) in forms {
            let mut s = make(true);
            assert!(!s.try_fold_mesh_wave32(), "{what}, on the thread: no fold");
            assert_eq!(s.threads, Some([128, 1, 1]), "{what}");
            folds_alike(make(false), &format!("{what}, on the group"));
        }
    }

    /// How [`group_shared`] writes group-shared memory before the counts.
    #[derive(Clone, Copy)]
    enum Store {
        /// `(group & 63) + 65` to slot 0, in a block entered where the thread is 0, then a
        /// barrier: thread 0's broadcast of the counts.
        Thread0,
        /// The same where the thread is 127, a thread the first pass does not hold.
        Thread127,
        /// Each thread its index to its own slot.
        SlotPerThread,
        /// Thread 0's broadcast, with a barrier in thread 0's block too.
        BarrierOfThread0,
        /// Thread 0's broadcast, and each thread's own slot read before the counts, for its row.
        LoadOfTheThread,
        /// The counts set first, in the entry block, then thread 0's broadcast.
        AfterTheCounts,
    }

    /// A program of 128 threads with 128 dwords of group-shared memory: written as `form`
    /// says, then a barrier, counts read back from slot 0 and row `tid` written.
    fn group_shared(form: Store) -> Shader {
        let mut s = mesh_program(128);
        s.lds_dwords = 128;
        let lds = s.lds();
        let b = s.entry;
        if let Store::AfterTheCounts = form {
            let k128 = s.m.i32(128);
            set_counts(&mut s, b, k128, k128);
        }
        let tid = thread_id(&mut s, b);
        let group = group_id(&mut s, b);
        let zero = s.m.i32(0);
        let join = s.m.new_block();
        if let Store::SlotPerThread = form {
            let slot = s.m.element(b, lds, tid);
            s.m.store(b, slot, tid);
            s.m.terminate(b, Term::Br(join));
        } else {
            let writer = s.m.i32(if let Store::Thread127 = form { 127 } else { 0 });
            let write = s.m.new_block();
            let is_writer = s.m.cmp(b, pred::EQ, tid, writer);
            s.m.terminate(b, Term::CondBr(is_writer, write, join));
            let (k63, k65) = (s.m.i32(63), s.m.i32(65));
            let low = s.m.bin(write, Bin::And, group, k63);
            let n = s.m.bin(write, Bin::Add, low, k65);
            let slot = s.m.element(write, lds, zero);
            s.m.store(write, slot, n);
            if let Store::BarrierOfThread0 = form {
                barrier(&mut s, write);
            }
            s.m.terminate(write, Term::Br(join));
        }
        barrier(&mut s, join);
        let slot0 = s.m.element(join, lds, zero);
        let n = s.m.load(join, slot0);
        let own = if let Store::LoadOfTheThread = form {
            let slot = s.m.element(join, lds, tid);
            Some(s.m.load(join, slot))
        } else {
            None
        };
        if !matches!(form, Store::AfterTheCounts) {
            set_counts(&mut s, join, n, n);
        }
        let row = match own {
            Some(x) => {
                let none = s.m.bin(join, Bin::And, x, zero);
                s.m.bin(join, Bin::Add, tid, none)
            }
            None => tid,
        };
        write_rows_below(&mut s, join, row, n);
        s
    }

    /// Under `LARP_MESH_FOLD`, thread 0's broadcast of the counts through group-shared memory
    /// folds: its store, the barrier and the counts run once, before the passes. Without the
    /// switch a program with group-shared memory does not fold.
    #[test]
    fn the_switch_folds_thread_0s_broadcast_of_the_counts() {
        {
            let _intel = Hosts::set(true, true, Some(false));
            let mut s = group_shared(Store::Thread0);
            assert!(!s.try_fold_mesh_wave32(), "no fold without the switch");
        }
        let _nvidia = Hosts::set(true, false, Some(true));
        folds_alike(group_shared(Store::Thread0), "thread 0's broadcast");
    }

    /// Under `LARP_MESH_FOLD`, group-shared memory that the first pass, run once, would not
    /// leave as the whole group did does not fold: a store of a thread the first pass does not
    /// hold, a store of every thread, a barrier only some threads reach, a load of the
    /// thread's own slot the passes would make again after the stores, and thread 0's store
    /// after the counts (which every pass would make).
    #[test]
    fn the_switch_refuses_group_shared_memory_the_first_pass_would_not_write_alike() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let folded: Vec<&str> = [
            ("thread 127's store", Store::Thread127),
            ("a slot per thread", Store::SlotPerThread),
            ("a barrier only thread 0 reaches", Store::BarrierOfThread0),
            ("a load of the thread's own slot before the counts", Store::LoadOfTheThread),
            ("thread 0's store after counts set in the entry block", Store::AfterTheCounts),
        ]
        .into_iter()
        .filter(|&(_, form)| group_shared(form).try_fold_mesh_wave32())
        .map(|(what, _)| what)
        .collect();
        assert!(folded.is_empty(), "folded: {folded:?}");
    }

    /// Under `LARP_MESH_FOLD`, output counts computed from values of the group fold, in the
    /// entry block and after a branch on the group: set once, before every output, and the
    /// program writes the rows it wrote before. Without the switch neither folds.
    #[test]
    fn the_switch_folds_counts_computed_from_the_group() {
        let forms: [(&str, fn() -> Shader); 2] = [
            ("counts in the entry block", computed_counts),
            ("counts after a branch on the group", counts_after_a_group_branch),
        ];
        for (what, make) in forms {
            {
                let _intel = Hosts::set(true, true, Some(false));
                let mut s = make();
                assert!(!s.try_fold_mesh_wave32(), "{what}: no fold without the switch");
            }
            let _nvidia = Hosts::set(true, false, Some(true));
            folds_alike(make(), what);
        }
    }

    /// Under `LARP_MESH_FOLD`, counts that depend on the thread do not fold, nor does a
    /// program whose counts could only stay in the passes (a phi of the thread's values before
    /// them). Both folded before, with `setMeshOutputCounts` set in the first pass alone,
    /// before none of the other passes' writes.
    #[test]
    fn the_switch_refuses_counts_of_the_thread_and_counts_left_in_the_passes() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn() -> Shader); 2] = [
            ("counts of tid + 1", thread_counts),
            ("a phi of the thread's values before the counts", thread_phi_before_counts),
        ];
        for (what, make) in forms {
            let mut s = make();
            assert!(!s.try_fold_mesh_wave32(), "{what}: no fold");
            assert_eq!(s.threads, Some([128, 1, 1]), "{what}");
        }
    }

    /// Runs `s` through `finish` as `emit` does (the fold runs there, after the clean-up
    /// passes), checks that it folded, and gives DXC's verdict on the container: `None` where
    /// no `dxil.dll` loads (`LARP_DXIL` names one; else the newest Windows SDK's is taken).
    fn finish_folded(s: Shader, what: &str) -> Option<Result<(), String>> {
        use super::super::validator::Validator;
        let before = MESH_FOLDS.get();
        let mut dxil = s.finish();
        assert!(MESH_FOLDS.get() > before, "{what}: folds in finish");
        let mut v = Validator::load(Validator::default_path().as_deref()).ok()?;
        Some(v.validate(&mut dxil))
    }

    /// NEEDS `dxil.dll` (DXC's validator) to check anything beyond the fold: the forms
    /// `LARP_MESH_FOLD` adds pass DXIL validation, whose rules include a single
    /// `setMeshOutputCounts` that dominates every output. Without a validator the test only
    /// checks that each form folds in `finish`, and says on stderr that nothing was validated.
    #[test]
    fn the_switch_forms_pass_dxil_validation_needs_dxil_dll() {
        let _nvidia = Hosts::set(true, false, Some(true));
        let forms: [(&str, fn() -> Shader); 6] = [
            ("constant counts", || pinned_fixture(1)),
            ("counts in the entry block", computed_counts),
            ("counts after a branch on the group", counts_after_a_group_branch),
            ("a group phi, a barrier and the counts", || phi_then_barrier(false)),
            ("a lane read, an early return", || lane_read_of_a_phi_then_an_early_return(false)),
            ("thread 0's broadcast of the counts", || group_shared(Store::Thread0)),
        ];
        let mut validated = 0;
        for (what, make) in forms {
            match finish_folded(make(), what) {
                Some(Ok(())) => validated += 1,
                Some(Err(e)) => panic!("{what}: DXIL validation failed: {e}"),
                None => {}
            }
        }
        if validated == 0 {
            eprintln!("no dxil.dll: the forms folded, none was validated (set LARP_DXIL)");
        }
    }
}

#[cfg(test)]
mod promoted_size_tests {
    use super::{PROMOTED_SIZE_MOST, promoted_size};

    #[test]
    fn a_views_size_is_whole_dwords_with_the_dwords_behind_it_in_the_low_bits() {
        for (bytes, room, size, more) in [
            (64, 1024, 64, 3), (64, 76, 64, 3), (64, 72, 64, 2), (64, 64, 64, 0),
            // A view past its buffer ends with it; a last part of a dword is no dword.
            (64, 40, 40, 0), (66, 1024, 64, 3), (66, 66, 64, 0),
            (0, 1024, 0, 3), (0, 0, 0, 0),
            (1 << 33, 1 << 33, PROMOTED_SIZE_MOST, 3),
        ] {
            assert_eq!(promoted_size(bytes, room), size | more, "{bytes} of {room}");
        }
    }
}

/// Whether `LARP_MESH_FOLD` (`1`/`on`) asks for the wider [`Shader::try_fold_mesh_wave32`], on
/// any host with waves of 32. Part of the translation: the shader cache
/// keys on it ([`crate::SWITCHES`]).
fn mesh_fold_asked() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_MESH_FOLD.with(|c| c.get()) {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::word("LARP_MESH_FOLD", &["1", "on"]).is_some())
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_MESH_FOLD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
