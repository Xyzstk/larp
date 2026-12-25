//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and effective translation
//! settings, [`build`] / [`build_digest`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through rebuilds and version-only releases, and a rule by hash edited,
//! added or removed translates again only the programs it applies to. Entries
//! go through `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The build key excludes the crate version, canonicalizes translator
//! switches (`larp_shader::SWITCHES`) through [`collect_extra_switches`], and
//! omits off-by-default opt-in settings so cutting a patch release does not
//! invalidate cached translations and an unset or unread extra switch does not
//! perturb the settings digest.
//!
//! The entry is our own encoding (`VSH2`) of [`HostShader`] and [`NativeMeta`]:
//! a field added to either must be added to `encode_entry` and `decode_entry` too
//! (entries of older builds are ignored anyway).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use larp_pipeline::{Cache, CacheKey, Converter};
use larp_shader::emit::{self, HostShader, PromotedSrv, StaticSampler, UserData};
use larp_shader::native::StageIo;
use larp_shader::resource::RootIndexedView;
use larp_shader::{Container, FourCC, HwStage, NativeProgram, ResourceType, RootType, UsedResource};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Flushes any pending async shader cache writes to disk.
pub(crate) fn end() {
    if let Some(cache) = CACHE.get() {
        cache.flush();
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Offline, shader-only preparation. No PSO cache is opened or saved.
pub struct OfflineShaderCache(Cache);

impl OfflineShaderCache {
    /// Resolve the same graphics capabilities as gameplay before deriving keys.
    pub fn open(dir: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(crate::host::host().is_some(), "no supported D3D12 host");
        crate::descriptor::host::probe_view_limit();
        Ok(Self(Cache::open_persisted(dir)?))
    }

    /// Prepare a normal shader translation and wait until it is visible on disk.
    pub fn prepare(&self, bytes: &[u8]) -> Result<(), String> {
        translation_in(Some(&self.0), bytes, None, false, false, Form::Own).map(|_| ())
    }

    pub fn stats(&self) -> (u64, u64) {
        counts()
    }
}

const BUILD_KEY_DOMAIN: &[u8] = b"larp-shader-cache-build-v2";
const SETTINGS_KEY_DOMAIN: &[u8] = b"larp-shader-cache-settings-v1";

/// Canonical effective translation settings shared by [`build_digest`] and
/// [`settings_digest`]: every setting that changes emitted [`HostShader`]s,
/// independent of the translator sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SettingsKeyInputs<'a> {
    loop_limit: u32,
    view_heap_limit: u32,
    view_title_limit: u32,
    host_uses_wave32: bool,
    bvh_fences_enabled: bool,
    heap_first_lane_enabled: bool,
    coherent_views_enabled: bool,
    loop_exit: bool,
    join_edges: bool,
    /// Where a loop closed by jumps meets its limit (`LARP_LOOP_FOLD`).
    loop_fold: larp_shader::emit::LoopFold,
    defer_pixel_discards: bool,
    single_return: bool,
    no_live_quads: Option<&'a str>,
    /// The programs whose heap indices are all marked non-uniform (`LARP_HEAP_NONUNIFORM`): the
    /// default follows the card.
    heap_nonuniform_key: Option<&'a str>,
    /// The pixel programs whose killed lanes run on to the export (`LARP_KILLS_GO_ON`).
    kills_go_on: Option<&'a str>,
    host_float_bits: u32,
    host_nvidia: bool,
    shader_opt: u32,
    fast_buf_addr: bool,
    shader_d2: bool,
    shader_struct_lift: bool,
    /// Whether group barriers that order nothing are left out
    /// (`larp_shader::emit::w32_barrier_opt`).
    w32_barrier_opt: bool,
    loop_report: bool,
    mesh_edge_flags: bool,
    ps_keep_waterfall_enabled: bool,
    /// Whether the zero test of a legacy product is one compare
    /// (`larp_shader::emit::legacy_mul_one_compare`).
    legacy_mul_one_compare: bool,
    /// Whether the counter of the host's half waves is made without branches
    /// (`larp_shader::emit::plain_wave_counter`).
    plain_wave_counter: bool,
    /// Whether 16-bit float code is native `half` code (`larp_shader::emit::native_f16`).
    native_f16: bool,
    /// Whether f32 values narrowed toward zero to f16 use the host's conversion
    /// (`larp_shader::emit::host_f32tof16`).
    host_f32tof16: bool,
    /// Whether pixel programs read barycentrics from inputs of ours.
    barycentrics_emulated: bool,
    /// Whether the host is an Intel card, whose replaced programs take Intel's forms.
    host_is_intel: bool,
    /// The forms for an Intel card under Windows (`larp_shader::emit::intel_forms`): 0 where none is on.
    intel_forms: u8,
    /// Whether user data take the dense layout (`LARP_USER_DATA_DENSE`), as
    /// `larp_shader::emit::user_data_layout` answers it for the process.
    user_data_dense: bool,
    /// Whether list words go in the user data (`LARP_USER_TABLE_WORDS`): only
    /// with [`SettingsKeyInputs::user_data_dense`].
    user_table_words: bool,
    /// Which stages bind table buffer views as root views (`LARP_PROMOTE_SRVS`), as
    /// `larp_shader::emit::promote_srvs` answers it (`PromoteSrvs::key`): 0 none, 1 the
    /// switch's on word, 2 its word `all`.
    promote_srvs: u8,
    /// Whether f32 narrows to f16 by the card's own conversions
    /// (`larp_shader::emit::host_f16_conversion`).
    host_f16_conversion: bool,
    extra_switches: &'a BTreeMap<&'a str, Vec<u8>>,
}

/// Canonical inputs to [`build_digest`]: the translator's source digest and
/// the effective translation settings ([`SettingsKeyInputs`]) that change
/// emitted [`HostShader`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildKeyInputs<'a> {
    sources_digest: [u8; 32],
    settings: SettingsKeyInputs<'a>,
}

fn hash_bytes(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn hash_tagged(hash: &mut blake3::Hasher, domain: &[u8], key: &[u8], value: &[u8]) {
    hash_bytes(hash, domain);
    hash_bytes(hash, key);
    hash_bytes(hash, value);
}

/// Length-prefixed BLAKE3 digest of `larp_shader::sources()` and this file
/// (the cache entry encoding).
fn sources_digest() -> [u8; 32] {
    sources_digest_from(larp_shader::sources().iter().copied())
}

fn sources_digest_from<'a>(sources: impl IntoIterator<Item = &'a str>) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    for source in sources.into_iter().chain([include_str!("shader_cache.rs")]) {
        hash_bytes(&mut hash, source.as_bytes());
    }
    *hash.finalize().as_bytes()
}

/// Canonicalizes `larp_shader::SWITCHES` from `lookup`:
/// - `LARP_SHADER_LOOP_LIMIT`, `LARP_SHADER_OPT`, `LARP_SHADER_D2`,
///   `LARP_SHADER_STRUCT_LIFT`, `LARP_LOOP_REPORT`, `LARP_HOST_FLOAT`,
///   `LARP_FAST_BUF_ADDR`, `LARP_LEGACY_MUL_ONE_COMPARE`,
///   `LARP_MESH_EDGE_FLAGS`, `LARP_HOST_NATIVE16`, `LARP_HOST_F32TOF16`,
///   `LARP_PLAIN_WAVE_COUNTER`, `LARP_USER_DATA_DENSE`, `LARP_USER_TABLE_WORDS`,
///   `LARP_PROMOTE_SRVS` and `LARP_W32_BARRIER_OPT` are represented by typed
///   [`SettingsKeyInputs`] fields rather than raw strings.
/// - `LARP_WIDE_JOINS_ANY_GROUP`, `LARP_HEAT_HAZE`, `LARP_LAMP_CONTACT_SHADOWS` and `LARP_DEPTH_OF_FIELD` are keyed by
///   [`emit::static_rules_for`] and
///   [`emit::rules_for_with_code`] only for the programs it affects.
/// - Any other switch is omitted when unset (`None`), and otherwise included
///   by name and raw bytes (including present-empty `Some("")`, since `!= "0"`
///   switches treat an empty value as enabled).
fn collect_extra_switches<'a>(
    names: &[&'a str],
    mut lookup: impl FnMut(&str) -> Option<OsString>,
) -> BTreeMap<&'a str, Vec<u8>> {
    let mut extra = BTreeMap::<&'a str, Vec<u8>>::new();
    for &name in names {
        match name {
            "LARP_SHADER_LOOP_LIMIT"
            | "LARP_HOST_FLOAT"
            | "LARP_FAST_BUF_ADDR"
            | "LARP_SHADER_OPT"
            | "LARP_SHADER_D2"
            | "LARP_SHADER_STRUCT_LIFT"
            | "LARP_LOOP_REPORT"
            | "LARP_MESH_EDGE_FLAGS"
            | "LARP_LEGACY_MUL_ONE_COMPARE"
            | "LARP_PLAIN_WAVE_COUNTER"
            | "LARP_HOST_NATIVE16"
            | "LARP_HOST_F32TOF16"
            | "LARP_USER_DATA_DENSE"
            | "LARP_USER_TABLE_WORDS"
            | "LARP_PROMOTE_SRVS"
            | "LARP_W32_BARRIER_OPT" => {}
            "LARP_WIDE_JOINS_ANY_GROUP" | "LARP_HEAT_HAZE" | "LARP_LAMP_CONTACT_SHADOWS" => {}
            "LARP_DEPTH_OF_FIELD" => {}
            _ => match lookup(name) {
                Some(value) => {
                    extra.insert(name, value.as_encoded_bytes().to_vec());
                }
                None => {
                    extra.remove(name);
                }
            },
        }
    }
    extra
}

fn hash_settings(hash: &mut blake3::Hasher, settings: &SettingsKeyInputs<'_>) {
    hash_bytes(hash, &settings.loop_limit.to_le_bytes());
    hash_bytes(hash, &settings.view_heap_limit.to_le_bytes());
    hash_bytes(hash, &settings.view_title_limit.to_le_bytes());
    hash_bytes(hash, &[u8::from(settings.host_uses_wave32)]);
    hash_bytes(hash, &[
        u8::from(settings.bvh_fences_enabled),
        u8::from(settings.heap_first_lane_enabled),
        u8::from(settings.coherent_views_enabled),
        u8::from(settings.loop_exit),
        u8::from(settings.join_edges),
        u8::from(settings.defer_pixel_discards),
        u8::from(settings.single_return),
    ]);
    if let Some(key) = settings.loop_fold.key() {
        hash_tagged(hash, b"opt", b"loop_fold", key);
    }
    if let Some(key) = settings.no_live_quads {
        hash_tagged(hash, b"opt", b"no_live_quads", key.as_bytes());
    }
    if let Some(key) = settings.heap_nonuniform_key {
        hash_tagged(hash, b"opt", b"heap_nonuniform", key.as_bytes());
    }
    if let Some(key) = settings.kills_go_on {
        hash_tagged(hash, b"opt", b"kills_go_on", key.as_bytes());
    }
    hash_bytes(hash, &settings.host_float_bits.to_le_bytes());
    hash_bytes(hash, &[u8::from(settings.host_nvidia)]);
    hash_bytes(hash, &settings.shader_opt.to_le_bytes());

    if settings.fast_buf_addr {
        hash_tagged(hash, b"opt", b"fast_buf_addr", &[1]);
    }
    if settings.shader_d2 {
        hash_tagged(hash, b"opt", b"shader_d2", &[1]);
    }
    if settings.shader_struct_lift {
        hash_tagged(
            hash,
            b"opt",
            b"shader_struct_lift",
            larp_shader::emit::alike_source_digest(),
        );
    }
    if settings.w32_barrier_opt {
        hash_tagged(hash, b"opt", b"w32_barrier_opt", &[1]);
    }
    if settings.loop_report {
        hash_tagged(hash, b"opt", b"loop_report", &[1]);
    }
    if settings.mesh_edge_flags {
        hash_tagged(hash, b"opt", b"mesh_edge_flags", &[1]);
    }
    if settings.ps_keep_waterfall_enabled {
        hash_tagged(hash, b"opt", b"ps_keep_waterfall", &[1]);
    }
    if settings.legacy_mul_one_compare {
        hash_tagged(hash, b"opt", b"legacy_mul_one_compare", &[1]);
    }
    // Recorded only when on, so the keys of other hosts stay as they were.
    if settings.plain_wave_counter {
        hash_tagged(hash, b"opt", b"plain_wave_counter", &[1]);
    }
    if settings.native_f16 {
        hash_tagged(hash, b"opt", b"native_f16", &[1]);
    }
    if settings.host_f32tof16 {
        hash_tagged(hash, b"opt", b"host_f32tof16", &[1]);
    }
    if settings.barycentrics_emulated {
        hash_tagged(hash, b"opt", b"barycentrics_emulated", &[1]);
    }
    if settings.host_is_intel {
        hash_tagged(hash, b"opt", b"host_intel", &[1]);
    }
    if settings.intel_forms != 0 {
        hash_tagged(hash, b"opt", b"intel_forms", &[settings.intel_forms]);
    }
    // The layout's answers, not the switches' text: `0`, an empty value, or
    // list words without the dense layout keep the default key.
    if settings.user_data_dense {
        hash_tagged(hash, b"opt", b"user_data_dense", &[1]);
        if settings.user_table_words {
            hash_tagged(hash, b"opt", b"user_table_words", &[1]);
        }
    }
    if settings.promote_srvs != 0 {
        hash_tagged(hash, b"opt", b"promote_srvs", &[settings.promote_srvs]);
    }
    if settings.host_f16_conversion {
        hash_tagged(hash, b"opt", b"host_f16_conversion", &[1]);
    }

    for (&name, value) in settings.extra_switches {
        hash_tagged(hash, b"switch", name.as_bytes(), value.as_slice());
    }
}

fn settings_digest_from(settings: &SettingsKeyInputs<'_>) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash_bytes(&mut hash, SETTINGS_KEY_DOMAIN);
    hash_settings(&mut hash, settings);
    *hash.finalize().as_bytes()
}

/// Deterministic build key for [`BuildKeyInputs`], independent of the crate
/// release version. Always-present settings use length-prefixed framing;
/// non-default optional settings and set extra switches follow as
/// length-prefixed `(domain, key, value)` records via [`hash_settings`].
fn build_digest(inputs: &BuildKeyInputs<'_>) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash_bytes(&mut hash, BUILD_KEY_DOMAIN);
    hash_bytes(&mut hash, &inputs.sources_digest);
    hash_settings(&mut hash, &inputs.settings);
    *hash.finalize().as_bytes()
}

fn with_current_settings<R>(f: impl FnOnce(&SettingsKeyInputs<'_>) -> R) -> R {
    let loop_limit = larp_shader::emit::loop_limit();
    // So are the view heap's null slot (it differs by host GPU) and the
    // null slot that ends the title's slots there (it follows from the
    // host's own regions, `descriptor/host.rs`): a translation cached
    // with another clamp must not be served.
    crate::descriptor::host::probe_view_limit();
    let extra_switches =
        collect_extra_switches(larp_shader::SWITCHES, |name| std::env::var_os(name));
    let quads = larp_shader::emit::no_live_quads_key();
    let heap_nonuniform = larp_shader::emit::heap_nonuniform_key();
    let kills = larp_shader::emit::kills_go_on_key();
    // The process's answer, not `user_data_dense()`: that one is off while a
    // console-layout translation runs (`host_shader_console_layout`), and a key
    // first made there would be the default key with dense translations under it.
    let (user_data_dense, user_table_words) = larp_shader::emit::user_data_layout();
    let settings = SettingsKeyInputs {
        bvh_fences_enabled: larp_shader::emit::bvh_fences_enabled(),
        heap_first_lane_enabled: larp_shader::emit::heap_first_lane_enabled(),
        coherent_views_enabled: larp_shader::emit::coherent_views_enabled(),
        loop_exit: larp_shader::emit::loop_exit(),
        join_edges: larp_shader::emit::join_edges(),
        loop_fold: larp_shader::emit::loop_fold(),
        defer_pixel_discards: larp_shader::emit::defer_pixel_discards(),
        single_return: larp_shader::emit::single_return(),
        no_live_quads: quads.as_deref(),
        heap_nonuniform_key: heap_nonuniform.as_deref(),
        kills_go_on: kills.as_deref(),
        loop_limit,
        view_heap_limit: larp_shader::emit::view_heap_limit(),
        view_title_limit: larp_shader::emit::view_title_limit(),
        host_uses_wave32: larp_shader::emit::host_uses_wave32(),
        host_float_bits: larp_shader::emit::host_float_bits(),
        // NVIDIA graphics stages read user data at rows the driver cannot know.
        host_nvidia: larp_shader::emit::host_nvidia(),
        shader_opt: larp_shader::emit::shader_opt(),
        fast_buf_addr: larp_shader::emit::fast_buf_addr(),
        shader_d2: larp_shader::emit::shader_d2(),
        shader_struct_lift: larp_shader::emit::shader_struct_lift(),
        w32_barrier_opt: larp_shader::emit::w32_barrier_opt(),
        loop_report: larp_shader::emit::loop_report(),
        mesh_edge_flags: larp_shader::emit::mesh_edge_flags(),
        ps_keep_waterfall_enabled: larp_shader::emit::ps_keep_waterfall_enabled(),
        legacy_mul_one_compare: larp_shader::emit::legacy_mul_one_compare(),
        plain_wave_counter: larp_shader::emit::plain_wave_counter(),
        native_f16: larp_shader::emit::native_f16(),
        host_f32tof16: larp_shader::emit::host_f32tof16(),
        barycentrics_emulated: larp_shader::emit::barycentrics_emulated(),
        host_is_intel: larp_shader::emit::host_is_intel(),
        intel_forms: larp_shader::emit::intel_forms(),
        user_data_dense,
        user_table_words,
        promote_srvs: emit::promote_srvs().key(),
        host_f16_conversion: larp_shader::emit::host_f16_conversion(),
        extra_switches: &extra_switches,
    };
    f(&settings)
}

/// Canonical digest of the current effective translation settings (without
/// [`sources_digest`]), shared with [`crate::pipeline::manifest`].
pub(crate) fn settings_digest() -> [u8; 32] {
    with_current_settings(settings_digest_from)
}

/// What identifies this translator: [`build_digest`] over the core translator
/// sources ([`larp_shader::sources`]), this file's cache encoding, and the
/// effective translation settings. Scoped subsystem sources and rules by
/// hash remain part of the per-program key ([`cached`]).
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        with_current_settings(|settings| {
            let limit = settings.loop_limit;
            if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
                tracing::info!(
                    limit,
                    "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
                );
            }
            build_digest(&BuildKeyInputs {
                sources_digest: sources_digest(),
                settings: *settings,
            })
        })
    })
}

/// Compact native-program metadata stored in `VSH2` alongside [`HostShader`] so
/// warm shader-cache hits perform zero `zlib_rs` decompression and zero GFX10 ISA decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeMeta {
    pub(crate) used: Vec<UsedResource>,
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) stores_images: bool,
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) depth_first: bool,
    pub(crate) diag: Option<(u32, [u32; 3])>,
}

struct CachedEntry {
    shader: HostShader,
    meta: NativeMeta,
    code_key: Option<(u32, u64)>,
    /// What the rules' scoped tags read of the program ([`emit::ProgramFacts`]).
    facts: emit::ProgramFacts,
    rules: [u8; 32],
}

/// What [`cached_with`] translates on a miss: the translation, its metadata, and what
/// [`emit::rules_for_with_code`] needs to check the entry's rules on a hit.
type Translated = (HostShader, NativeMeta, Option<(u32, u64)>, emit::ProgramFacts, [u8; 32]);

/// Single-pass inspection of a console program's GFX10 ISA for buffer, raw-address,
/// and image stores/atomics.
pub(crate) fn inspect_stores(program: &NativeProgram) -> (bool, bool, bool) {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true, true);
    };
    let (mut stores, mut by_addr, mut images) = (false, false, false);
    for i in &code {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf => {
                if name.is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                }) {
                    stores = true;
                }
            }
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                if name.is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                }) {
                    stores = true;
                    by_addr = true;
                }
            }
            Encoding::Sop1 => {
                if name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")) {
                    stores = true;
                    by_addr = true;
                }
            }
            Encoding::Mimg => {
                if name.is_none_or(|n| n.contains("store") || n.contains("atomic")) {
                    images = true;
                }
            }
            _ => {}
        }
        if stores && by_addr && images {
            break;
        }
    }
    (stores, by_addr, images)
}

pub(crate) fn depth_first_of(programs: &[NativeProgram]) -> bool {
    programs.iter().any(|p| {
        matches!(
            (p.stage, &p.io),
            (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
                if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0
        )
    })
}

pub(crate) fn native_meta(programs: &[NativeProgram], diag: Option<(u32, [u32; 3])>) -> NativeMeta {
    let (mut stores, mut stores_by_address, mut stores_images) = if programs.is_empty() {
        (true, true, true)
    } else {
        (false, false, false)
    };
    for p in programs {
        let (s, sa, si) = inspect_stores(p);
        stores |= s;
        stores_by_address |= sa;
        stores_images |= si;
        if stores && stores_by_address && stores_images {
            break;
        }
    }
    let threads = programs.iter().find_map(|p| match p.io {
        StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let depth_first = depth_first_of(programs);
    let used = programs
        .iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))
        .map(|p| p.used.clone())
        .unwrap_or_default();
    NativeMeta {
        used,
        stores,
        stores_by_address,
        stores_images,
        threads,
        depth_first,
        diag,
    }
}

/// The translation and native metadata of a console shader container, from the
/// cache when there is one. `plain`: its translation with plain bindings
/// ([`plain_bindings`]).
pub(crate) fn host_shader(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
    plain: bool,
) -> Result<(HostShader, NativeMeta), String> {
    translation(container, full_hash, false, plain, Form::Own)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation. `plain`:
/// as for [`host_shader`].
pub(crate) fn host_shader_quad_masked(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
    plain: bool,
) -> Result<(HostShader, NativeMeta), String> {
    translation(container, full_hash, true, plain, Form::Own)
}

/// Whether the program with hash `hash64` is translated with plain bindings
/// (`larp_shader::emit::with_plain_bindings`: no table buffer view bound as
/// a root view, whatever `LARP_PROMOTE_SRVS` asks): where the caller asks
/// (`asked`: a pipeline whose root signature has no room for the root views,
/// `crate::pipeline::host`), and for every program the replacements' folder
/// has a file for, whose code binds what the translation without the switch
/// binds (`crate::shader_replace`). Never without the switch: every
/// translation is plain then, and keeps the one entry it had.
fn plain_bindings(asked: bool, hash64: u64) -> bool {
    let switched = emit::promote_srvs() != emit::PromoteSrvs::Off;
    switched && (asked || crate::shader_replace::replaces(hash64))
}

/// What a program is translated for, which the settings' key does not tell: the callers scope it
/// around the translation, so each form needs entries of its own ([`entry_id`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    /// The program as it is.
    Own,
    /// With its user data at the console layout's places ([`host_shader_console_layout`]).
    ConsoleLayout,
    /// For a mesh pipeline on a host without barycentrics ([`host_shader_triangles`]).
    Triangles,
}

/// The cache's name for a translation: the program's, its quad mask
/// variant's, and each with plain bindings ([`plain_bindings`]), four
/// entries apart, in each [`Form`] that is made so.
fn entry_id(form: Form, quad_masked: bool, plain: bool) -> &'static str {
    match (form, quad_masked, plain) {
        (Form::Own, false, false) => "shader.dxil",
        (Form::Own, true, false) => "shader-quad-mask.dxil",
        (Form::Own, false, true) => "shader-plain.dxil",
        (Form::Own, true, true) => "shader-quad-mask-plain.dxil",
        (Form::Triangles, false, false) => "shader-triangles.dxil",
        (Form::Triangles, true, false) => "shader-triangles-quad-mask.dxil",
        (Form::Triangles, false, true) => "shader-triangles-plain.dxil",
        (Form::Triangles, true, true) => "shader-triangles-quad-mask-plain.dxil",
        // Made of replaced programs only, which bind plainly and have no quad mask variant.
        (Form::ConsoleLayout, _, _) => "shader-console-layout.dxil",
    }
}

/// The translation of a mesh pipeline's program for a host without barycentrics, whose mesh
/// program hands its triangles to the pixel program (`larp_shader::emit::with_triangles`), from
/// the cache when there is one: entries of their own, beside the program's translations. `plain`:
/// as for [`host_shader`], where the pipeline is made from the stages' plain translations.
pub(crate) fn host_shader_triangles(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
    quad_masked: bool,
    plain: bool,
) -> Result<HostShader, String> {
    emit::with_triangles(|| translation(container, full_hash, quad_masked, plain, Form::Triangles))
        .map(|(shader, _)| shader)
}

/// The translation of a program whose code is replaced by our own
/// (`crate::shader_replace`), with its user data at the console layout's
/// places (`larp_shader::emit::with_console_layout`), from the cache when
/// there is one: an entry of its own, so the dense translation of the same
/// container is never taken for it. Needed only while the dense layout is on
/// (`LARP_USER_DATA_DENSE`); otherwise this is the program's translation.
pub(crate) fn host_shader_console_layout(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
) -> Result<(HostShader, NativeMeta), String> {
    if !emit::user_data_dense() {
        return host_shader(container, full_hash, false);
    }
    emit::with_console_layout(|| translation(container, full_hash, false, false, Form::ConsoleLayout))
}

fn translate_cold(
    c: &Container<'_>,
    hash64: u64,
    quad_masked: bool,
    with_diag: bool,
) -> Result<Translated, String> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or_else(|| larp_shader::ShaderError::Malformed("no DXIL part").to_string())?;
    let programs = larp_shader::native_programs(dxil.data).map_err(|e| e.to_string())?;
    let native = programs
        .iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))
        .ok_or_else(|| {
            larp_shader::ShaderError::Unsupported {
                offset: 0,
                what: "a container without a vertex, pixel, compute or mesh program",
            }
            .to_string()
        })?;
    let code_key = u32::try_from(native.code.len())
        .ok()
        .map(|len| (len, emit::code_key(&native.code)));
    let facts = emit::ProgramFacts::of(Some(native));
    let rules = emit::rules_for_with_code(c, hash64, code_key, facts);
    match emit::depth_of_field_left_out(hash64, native) {
        None => {}
        Some(true) => tracing::info!("LARP_DEPTH_OF_FIELD: program {hash64:016x} translated without its blur"),
        Some(false) => tracing::warn!(
            "LARP_DEPTH_OF_FIELD: program {hash64:016x} is not as expected and keeps its blur; \
             the picture may be wrong with the depth of field off"
        ),
    }
    let (shader, diag) =
        emit::translate_native(c, hash64, native, quad_masked, with_diag).map_err(|e| e.to_string())?;
    let meta = native_meta(&programs, diag);
    Ok((shader, meta, code_key, facts, rules))
}

fn translation(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
    quad_masked: bool,
    plain: bool,
    form: Form,
) -> Result<(HostShader, NativeMeta), String> {
    translation_in(CACHE.get(), container, full_hash, quad_masked, plain, form)
}

fn translation_in(
    cache: Option<&Cache>,
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
    quad_masked: bool,
    plain: bool,
    form: Form,
) -> Result<(HostShader, NativeMeta), String> {
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let hash64 = match full_hash {
        Some(h) if c.raw.len() == container.len() => {
            u64::from_be_bytes(h[..8].try_into().expect("8 bytes"))
        }
        _ => emit::container_hash(&c),
    };
    let with_diag = cfg!(feature = "diagnostics") && !quad_masked;
    let plain = plain_bindings(plain, hash64);
    let translate = || {
        if plain {
            emit::with_plain_bindings(|| translate_cold(&c, hash64, quad_masked, with_diag))
        } else {
            translate_cold(&c, hash64, quad_masked, with_diag)
        }
    };
    match cache {
        Some(cache) => cached_with(
            cache,
            entry_id(form, quad_masked, plain),
            build(),
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics_hash(hash64),
            &c,
            hash64,
            container,
            translate,
        ),
        None => {
            let (shader, meta, _, _, _) = translate()?;
            Ok((shader, meta))
        }
    }
}

struct KeyConverter {
    id: &'static str,
}

impl Converter for KeyConverter {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        // Version 2 was VSH1 (HostShader only; required XBCH inflate + ISA decode on hits).
        // Version 3 was VSH2 (HostShader + compact NativeMeta + code rule verification).
        // Version 4 keeps the program's `ProgramFacts` with it, for the scoped rule tags.
        4
    }
    fn convert(&self, _input: &[u8]) -> anyhow::Result<Vec<u8>> {
        unreachable!("shader cache streams inputs via get_or_insert_with")
    }
}

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them.
#[allow(clippy::too_many_arguments)]
fn cached_with(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    c: &Container<'_>,
    hash64: u64,
    container: &[u8],
    translate_fn: impl FnOnce() -> Result<Translated, String>,
) -> Result<(HostShader, NativeMeta), String> {
    let static_rules = emit::static_rules_for(c, hash64);
    cached_entry(
        cache, id, build, wave32, diagnostics, &static_rules, container,
        |entry| emit::rules_for_with_code(c, hash64, entry.code_key, entry.facts),
        translate_fn,
    )
}

#[allow(clippy::too_many_arguments)]
fn cached_entry(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    static_rules: &[u8; 32],
    container: &[u8],
    expected_rules: impl Fn(&CachedEntry) -> [u8; 32],
    translate_fn: impl FnOnce() -> Result<Translated, String>,
) -> Result<(HostShader, NativeMeta), String> {
    let wave_byte = [u8::from(wave32)];
    let diag_byte = [u8::from(diagnostics)];
    let key = CacheKey::from_parts(
        &KeyConverter { id },
        &[build, &wave_byte, &diag_byte, static_rules, container],
    );
    let path = cache.path_for(&key);
    let ((shader, meta), hit) = cache
        .get_or_insert_with(
            &key,
            |bytes| {
                let entry = decode_entry(bytes)?;
                let expected = expected_rules(&entry);
                (entry.rules == expected).then_some((entry.shader, entry.meta))
            },
            || {
                let (shader, meta, code_key, facts, rules) = translate_fn().map_err(anyhow::Error::msg)?;
                let bytes = {
                    let _zone = larp_tracy::zone!("shader cache: encode");
                    encode_entry(&shader, &meta, code_key, facts, &rules)
                };
                Ok(((shader, meta), bytes))
            },
        )
        .map_err(|e| format!("{e:#}"))?;
    let (counter, what) = if hit {
        (&HITS, "from the cache")
    } else {
        (&MISSES, "translated and cached")
    };
    counter.fetch_add(1, Ordering::Relaxed);
    tracing::trace!(path = %path.display(), "shader cache: {what}");
    Ok((shader, meta))
}

const MAGIC: &[u8; 4] = b"VSH2";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

fn resource_code(k: ResourceType) -> u32 {
    match k {
        ResourceType::Srv => 0,
        ResourceType::Sampler => 1,
        ResourceType::Cbv => 2,
        ResourceType::Uav => 3,
        ResourceType::Other(x) => 4 + u32::from(x),
    }
}

fn resource_type(code: u32) -> Option<ResourceType> {
    match code {
        0 => Some(ResourceType::Srv),
        1 => Some(ResourceType::Sampler),
        2 => Some(ResourceType::Cbv),
        3 => Some(ResourceType::Uav),
        x => u8::try_from(x - 4).ok().map(ResourceType::Other),
    }
}

/// Little-endian words and length-prefixed lists (`VSH2`: [`HostShader`] + [`NativeMeta`] + rule verification).
fn encode_entry(
    s: &HostShader,
    meta: &NativeMeta,
    code_key: Option<(u32, u64)>,
    facts: emit::ProgramFacts,
    rules: &[u8; 32],
) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    word(&mut out, s.promoted_srvs.len() as u32);
    for &PromotedSrv { register, slot, entry, reach, sized } in &s.promoted_srvs {
        word(&mut out, u32::from(register));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
        word(&mut out, reach);
        word(&mut out, u32::from(sized));
    }

    let flags = u32::from(meta.stores)
        | (u32::from(meta.stores_by_address) << 1)
        | (u32::from(meta.stores_images) << 2)
        | (u32::from(meta.depth_first) << 3)
        | (u32::from(meta.threads.is_some()) << 4)
        | (u32::from(meta.diag.is_some()) << 5)
        | (u32::from(code_key.is_some()) << 6)
        | (u32::from(facts.bits()) << 8);
    word(&mut out, flags);
    if let Some(threads) = meta.threads {
        for n in threads {
            word(&mut out, n);
        }
    }
    if let Some((kills, lane_reads)) = meta.diag {
        word(&mut out, kills);
        for n in lane_reads {
            word(&mut out, n);
        }
    }
    if let Some((len, fnv)) = code_key {
        word(&mut out, len);
        out.extend(fnv.to_le_bytes());
    }
    out.extend_from_slice(rules);
    word(&mut out, meta.used.len() as u32);
    for u in &meta.used {
        word(&mut out, resource_code(u.kind));
        word(&mut out, root_code(u.root));
        word(&mut out, u.table_offset_dwords);
        word(&mut out, u.lower_bound);
        word(&mut out, u.stride);
        let packed =
            u32::from(u.dwords) | (u32::from(u.user_data) << 8) | (u32::from(u.slot) << 16);
        word(&mut out, packed);
    }
    out
}

fn decode_entry(bytes: &[u8]) -> Option<CachedEntry> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn qword(&mut self) -> Option<u64> {
            Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut promoted_srvs = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        promoted_srvs.push(PromotedSrv {
            register: u8::try_from(r.word()?).ok()?,
            slot: u8::try_from(r.word()?).ok()?,
            entry: r.word()?,
            reach: r.word()?,
            sized: match r.word()? {
                0 => false,
                1 => true,
                _ => return None,
            },
        });
    }

    let flags = r.word()?;
    if flags & !0xFF7F != 0 {
        return None;
    }
    let facts = emit::ProgramFacts::from_bits((flags >> 8) as u8)?;
    let threads = if flags & (1 << 4) != 0 {
        Some([r.word()?, r.word()?, r.word()?])
    } else {
        None
    };
    let diag = if flags & (1 << 5) != 0 {
        Some((r.word()?, [r.word()?, r.word()?, r.word()?]))
    } else {
        None
    };
    let code_key = if flags & (1 << 6) != 0 {
        Some((r.word()?, r.qword()?))
    } else {
        None
    };
    let rules: [u8; 32] = r.take(32)?.try_into().ok()?;
    let n = r.word()? as usize;
    let mut used = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        let kind = resource_type(r.word()?)?;
        let root = root_type(r.word()?);
        let table_offset_dwords = r.word()?;
        let lower_bound = r.word()?;
        let stride = r.word()?;
        let packed = r.word()?;
        if packed >> 24 != 0 {
            return None;
        }
        used.push(UsedResource {
            kind,
            root,
            table_offset_dwords,
            lower_bound,
            stride,
            dwords: packed as u8,
            user_data: (packed >> 8) as u8,
            slot: (packed >> 16) as u8,
        });
    }

    r.0.is_empty().then_some(CachedEntry {
        shader: HostShader {
            stage,
            dxil,
            user_data,
            samplers,
            static_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            root_indexed_views,
            half_views,
            half_accesses,
            lds_meetings,
            constant_reads,
            slot_views,
            promoted_srvs,
        },
        meta: NativeMeta {
            used,
            stores: flags & 1 != 0,
            stores_by_address: flags & (1 << 1) != 0,
            stores_images: flags & (1 << 2) != 0,
            threads,
            depth_first: flags & (1 << 3) != 0,
            diag,
        },
        code_key,
        facts,
        rules,
    })
}

#[cfg(test)]
pub(crate) mod tests;
