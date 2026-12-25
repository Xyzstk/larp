//! Native First-Person camera mode, driver head-bone vehicle attachment, and
//! pause-menu First-Person settings unlock (ported from ReVIctory 36463ab + 32ee289).

use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use larp_loader::{DetourError, call_site, detour, entry_now, patch};

const ACTION_VIEW_CYCLE_NEXT: u32 = 0xbd4a_4d8d;
const ACTION_VIEW_CYCLE_ALT: u32 = 0xb363_75c2;

/// Fields of the title's view state, build 1.0.2.1 (as in the build's
/// `larp_game::hooks::ViewStateLayout`).
const MODE_AT: usize = 0x98;
const DIRECTOR_OVERRIDE_AT: usize = 0xe9;
const FIRST_PERSON: i32 = 2;

static FP_JUST_EXITED: AtomicBool = AtomicBool::new(false);
/// Whether the last update showed first person, and the player's
/// ([`shows_players_first_person`]).
static FP_WAS_ACTIVE: AtomicBool = AtomicBool::new(false);
static FP_LOGGED_MODES: AtomicU32 = AtomicU32::new(0);

/// How much of the head's metadata block the port knows and copies.
const HEAD_META_KNOWN: usize = 0xc0;

/// The head's metadata as the title's helper is given it: the block's known
/// bytes, and zeros of ours for a helper that reads further.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct HeadMeta([u8; 0x400]);

/// What the title's helper is given for its own object: the metadata where the
/// class has it, and zeros of ours, past the known 0x60 bytes too.
#[repr(C, align(16))]
struct FakeBehavior {
    _prefix: [u8; 0x48],
    meta: *const HeadMeta,
    _suffix: [u8; 0x400 - 0x50],
}

impl FakeBehavior {
    const EMPTY: Self = Self {
        _prefix: [0; 0x48],
        meta: std::ptr::null(),
        _suffix: [0; 0x400 - 0x50],
    };
}

thread_local! {
    /// The object given to the title's helper, one for each thread that calls
    /// it. It is never freed: what the helper does with the pointer after its
    /// return is the title's and not known, and it must not reach a stack
    /// frame of ours that is gone.
    static STAND_IN: *mut FakeBehavior = Box::into_raw(Box::new(FakeBehavior::EMPTY));
}

const fn make_fallback_head_meta() -> HeadMeta {
    let mut buf = [0u8; 0x400];
    let bone = 0x796eu32.to_le_bytes(); // the skeleton's head bone
    buf[0x20] = bone[0];
    buf[0x21] = bone[1];
    buf[0x22] = bone[2];
    buf[0x23] = bone[3];
    HeadMeta(buf)
}

static FALLBACK_HEAD_META: HeadMeta = make_fallback_head_meta();

/// Rust-owned copy of the `0xc0`-byte `camFirstPersonPositionBehaviorMetadata` POD struct
/// captured by value during a live `mode == 0` call. No raw pointer into game-allocated
/// behavior or metadata memory is retained across calls.
static CACHED_HEAD_META: std::sync::OnceLock<HeadMeta> = std::sync::OnceLock::new();

static ADDR_COND_ATTR_ID: AtomicUsize = AtomicUsize::new(0);
static ADDR_TEXT_LOOKUP_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADDR_VIS_CHECK_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADDR_HAS_INPUT_ACTION: AtomicUsize = AtomicUsize::new(0);
static ADDR_CYCLE_VIEW_MODE: AtomicUsize = AtomicUsize::new(0);
static ADDR_ENFORCE_FP: AtomicUsize = AtomicUsize::new(0);
static ADDR_FOLLOW_VEHICLE_PTR: AtomicUsize = AtomicUsize::new(0);
static ADDR_HOOD_CAM_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADDR_FP_ATTACH_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADDR_FP_HEAD_POS: AtomicUsize = AtomicUsize::new(0);
static ADDR_FP_PITCH_OFFSET: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct FakeTextEntryVtable {
    dtor: extern "system" fn(*const FakeTextEntry),
    get_text: extern "system" fn(*const FakeTextEntry, u8, *mut u8) -> u8,
    get_flag_10: extern "system" fn(*const FakeTextEntry) -> u8,
    get_flag_18: extern "system" fn(*const FakeTextEntry) -> u8,
    get_flag_20: extern "system" fn(*const FakeTextEntry) -> u8,
    get_flag_28: extern "system" fn(*const FakeTextEntry) -> u8,
}

#[repr(C)]
struct FakeTextEntry {
    vtable: &'static FakeTextEntryVtable,
    text: *const c_char,
}

// The title reads these objects through the native ABI; pin their layout here.
const _: () = {
    assert!(std::mem::size_of::<usize>() == 8);
    assert!(std::mem::size_of::<HeadMeta>() >= HEAD_META_KNOWN);
    assert!(std::mem::align_of::<HeadMeta>() == 16);
    assert!(std::mem::size_of::<FakeBehavior>() >= 0x60);
    assert!(std::mem::align_of::<FakeBehavior>() == 16);
    assert!(std::mem::offset_of!(FakeBehavior, _prefix) == 0);
    assert!(std::mem::offset_of!(FakeBehavior, meta) == 0x48);
    assert!(std::mem::offset_of!(FakeBehavior, _suffix) == 0x50);

    assert!(std::mem::size_of::<FakeTextEntryVtable>() == 6 * std::mem::size_of::<usize>());
    assert!(std::mem::offset_of!(FakeTextEntryVtable, dtor) == 0);
    assert!(std::mem::offset_of!(FakeTextEntryVtable, get_text) == std::mem::size_of::<usize>());
    assert!(
        std::mem::offset_of!(FakeTextEntryVtable, get_flag_10) == 2 * std::mem::size_of::<usize>()
    );
    assert!(
        std::mem::offset_of!(FakeTextEntryVtable, get_flag_18) == 3 * std::mem::size_of::<usize>()
    );
    assert!(
        std::mem::offset_of!(FakeTextEntryVtable, get_flag_20) == 4 * std::mem::size_of::<usize>()
    );
    assert!(
        std::mem::offset_of!(FakeTextEntryVtable, get_flag_28) == 5 * std::mem::size_of::<usize>()
    );

    assert!(std::mem::size_of::<FakeTextEntry>() == 2 * std::mem::size_of::<usize>());
    assert!(std::mem::offset_of!(FakeTextEntry, vtable) == 0);
    assert!(std::mem::offset_of!(FakeTextEntry, text) == std::mem::size_of::<usize>());
};

// SAFETY: `FakeTextEntry` is immutable after construction and only points to
// a `'static` vtable and to NUL-terminated words that are never freed.
unsafe impl Sync for FakeTextEntry {}

extern "system" fn fake_dtor(_this: *const FakeTextEntry) {}

extern "system" fn fake_get_text(this: *const FakeTextEntry, _variant: u8, out_buf: *mut u8) -> u8 {
    if this.is_null() || out_buf.is_null() {
        return 0;
    }
    // SAFETY: `this` is a static entry returned by `text_lookup_hook`; the title
    // supplies a 32-byte result buffer with the `const char*` slot at +0x18.
    unsafe {
        out_buf
            .add(0x18)
            .cast::<*const c_char>()
            .write((*this).text);
    }
    1
}

extern "system" fn fake_flag_zero(_this: *const FakeTextEntry) -> u8 {
    0
}

static FAKE_VTABLE: FakeTextEntryVtable = FakeTextEntryVtable {
    dtor: fake_dtor,
    get_text: fake_get_text,
    get_flag_10: fake_flag_zero,
    get_flag_18: fake_flag_zero,
    get_flag_20: fake_flag_zero,
    get_flag_28: fake_flag_zero,
};

struct TextItem {
    hash: u32,
    /// The locale key of our words for it.
    words: &'static str,
}

const fn item(hash: u32, words: &'static str) -> TextItem {
    TextItem { hash, words }
}

/// The text keys of the unlocked native First-Person settings that the console
/// build has no words for, and ours for them (`locales/*.json`), sorted strictly
/// ascending by `hash` for binary search.
static TEXT_TABLE: &[TextItem] = &[
    item(0x01f0_6877, "first_person.vehicle_fov.label"),
    item(0x1551_c556, "first_person.combat_roll.about"),
    item(0x1968_611c, "first_person.control_scheme.label"),
    item(0x207c_42a3, "first_person.auto_level.about"),
    item(0x33b7_0478, "first_person.head_bobbing.about"),
    item(0x3f5a_ef60, "first_person.head_bobbing.label"),
    item(0x4228_4d54, "first_person.ragdoll.about"),
    item(0x4823_f6ea, "first_person.on_foot_fov.about"),
    item(0x56b9_4203, "first_person.auto_center.label"),
    item(0x7913_3599, "first_person.ragdoll.label"),
    item(0x7cc2_c84b, "first_person.underwater.about"),
    item(0x9a2d_44bb, "first_person.auto_level.label"),
    item(0xa0c6_63f9, "first_person.aim_curve.about"),
    item(0xc01f_7b03, "first_person.vehicle_fov.about"),
    item(0xc7a6_d2dd, "first_person.combat_roll.label"),
    item(0xd95a_c7f9, "first_person.on_foot_fov.label"),
    item(0xe017_741f, "first_person.third_person_cover.about"),
    item(0xe2fa_d124, "first_person.auto_center.about"),
    item(0xefd8_009a, "first_person.third_person_cover.label"),
];

/// The languages the title has texts of its own in and we have words in. Its
/// menus have the letters of the one it runs in; words in another could come
/// out as empty boxes.
const TITLE_LANGUAGES: [&str; 10] = ["en", "de", "fr", "it", "es", "pt-BR", "pl", "ru", "zh-CN", "zh-TW"];

/// The language of the rows' words for a title that runs in `locale`: its own,
/// English where it has none for that locale or we have no words.
fn words_language(locale: &str) -> &'static str {
    larp_core::i18n::language_tag(locale)
        .filter(|tag| TITLE_LANGUAGES.contains(tag))
        .unwrap_or("en")
}

/// The language the title was started in, by the locale it is told.
fn title_language() -> &'static str {
    static LANGUAGE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    LANGUAGE.get_or_init(|| {
        let mut name = [0u16; 85];
        let units = larp_hle::modules::kernel::GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32);
        // The count includes the closing NUL; 0 is no answer.
        let len = usize::try_from(units).unwrap_or(0).saturating_sub(1).min(name.len());
        words_language(&String::from_utf16_lossy(&name[..len]))
    })
}

/// The entries made, by text key and language. The title keeps the pointers it
/// is given, so an entry and its words live as long as the process: at most one
/// for each key and language.
static TEXT_ENTRIES: std::sync::Mutex<Vec<(u32, &'static str, &'static FakeTextEntry)>> =
    std::sync::Mutex::new(Vec::new());

/// Our entry for the text key `hash` with the words of `language`; `None` for a
/// key that is not ours.
fn text_entry(hash: u32, language: &'static str) -> Option<&'static FakeTextEntry> {
    let idx = TEXT_TABLE.binary_search_by_key(&hash, |e| e.hash).ok()?;
    let words = larp_core::i18n::lookup_for(language, TEXT_TABLE[idx].words)?;
    let mut entries = TEXT_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, _, entry)) = entries.iter().find(|(h, l, _)| *h == hash && *l == language) {
        return Some(entry);
    }
    let text = std::ffi::CString::new(words).ok()?;
    let entry: &'static FakeTextEntry = Box::leak(Box::new(FakeTextEntry {
        vtable: &FAKE_VTABLE,
        text: text.into_raw(),
    }));
    entries.push((hash, language, entry));
    Some(entry)
}

unsafe extern "system" fn text_lookup_hook(
    this: *const u8,
    hash: u32,
    a3: usize,
    a4: usize,
) -> *const u8 {
    let orig_addr = ADDR_TEXT_LOOKUP_ORIG.load(Ordering::Acquire);
    if orig_addr != 0 {
        type OrigFn = unsafe extern "system" fn(*const u8, u32, usize, usize) -> *const u8;
        // SAFETY: `orig_addr` points to the displaced prologue + jump back of `FUN_1437580d0`.
        let res = unsafe {
            let orig: OrigFn = std::mem::transmute(orig_addr);
            orig(this, hash, a3, a4)
        };
        if !res.is_null() {
            return res;
        }
    }
    match text_entry(hash, title_language()) {
        Some(entry) => std::ptr::from_ref(entry).cast::<u8>(),
        None => std::ptr::null(),
    }
}

unsafe extern "system" fn vis_check_hook(widget: *mut u8) -> u8 {
    if !widget.is_null() {
        // SAFETY: `widget` is a valid settings widget passed to `FUN_1423a36d0`.
        unsafe {
            let par_member = widget.add(0x40).cast::<*const u8>().read();
            let attr_list: *const *const usize = if !par_member.is_null() {
                let member_data = par_member.add(8).cast::<*const u8>().read();
                if !member_data.is_null() {
                    member_data.cast::<*const *const usize>().read()
                } else {
                    std::ptr::null()
                }
            } else {
                let alt = widget.add(0x48).cast::<*const u8>().read();
                if !alt.is_null() {
                    alt.add(0x10).cast::<*const *const usize>().read()
                } else {
                    std::ptr::null()
                }
            };

            let cond_id_ptr = ADDR_COND_ATTR_ID.load(Ordering::Acquire) as *const u32;
            if !attr_list.is_null() && !cond_id_ptr.is_null() {
                let vtable = *attr_list;
                if !vtable.is_null() {
                    let get_attr_addr = *vtable.add(1);
                    if get_attr_addr != 0 {
                        type GetAttr =
                            unsafe extern "system" fn(*const *const usize, u32) -> *const [u8; 4];
                        let get_attr: GetAttr = std::mem::transmute(get_attr_addr);
                        let cond_ptr = get_attr(attr_list, *cond_id_ptr);
                        if !cond_ptr.is_null() {
                            let [en_cond, _en_exp, vis_cond, vis_exp] = *cond_ptr;
                            // Unlock console-hidden First-Person settings (`vis_cond == 29`).
                            if en_cond == 0 && vis_exp == 1 && vis_cond == 29 {
                                widget.add(0x38).write(0);
                                return 1;
                            }
                        }
                    }
                }
            }
        }
    }

    let orig_addr = ADDR_VIS_CHECK_ORIG.load(Ordering::Acquire);
    if orig_addr != 0 {
        type OrigFn = unsafe extern "system" fn(*mut u8) -> u8;
        // SAFETY: `orig_addr` points to the displaced prologue + jump back of `FUN_1423a36d0`.
        unsafe {
            let orig: OrigFn = std::mem::transmute(orig_addr);
            orig(widget)
        }
    } else {
        1
    }
}

unsafe extern "system" fn fp_toggle_input_check(
    count: u32,
    arr: *const *const u8,
    action_hash: u32,
) -> u8 {
    type HasInputAction = unsafe extern "system" fn(u32, *const *const u8, u32) -> u8;
    // The view at this check, as `larp_hle::firstperson`'s step saw it just before
    // in the same update. The check itself is not given the view state, and none
    // is kept from an earlier update: nothing here depends on how long it lives.
    let leavable = larp_hle::firstperson::take_leavable_view();
    let has_action_addr = ADDR_HAS_INPUT_ACTION.load(Ordering::Acquire);
    if has_action_addr == 0 {
        return 0;
    }
    // SAFETY: `has_action_addr` is `FUN_14014c9a0` and `(count, arr)` come from `FUN_1442240e0`.
    unsafe {
        let has_action: HasInputAction = std::mem::transmute(has_action_addr);
        if has_action(count, arr, action_hash) != 0 {
            return 1;
        }
        if !larp_hle::firstperson::on() {
            return 0;
        }
        // A camera button leaves first person as the title's own prompt does: only
        // a view that is the player's, never a scripted first-person camera.
        if leavable
            && (has_action(count, arr, ACTION_VIEW_CYCLE_NEXT) != 0
                || has_action(count, arr, ACTION_VIEW_CYCLE_ALT) != 0)
        {
            FP_JUST_EXITED.store(true, Ordering::Release);
            larp_hle::firstperson::left_by_player();
            return 1;
        }
    }
    0
}

unsafe extern "system" fn fp_cycle_view_mode(mgr: *mut u8) {
    type CycleFn = unsafe extern "system" fn(*mut u8);
    if mgr.is_null() {
        return;
    }
    let cycle_addr = ADDR_CYCLE_VIEW_MODE.load(Ordering::Acquire);
    if cycle_addr == 0 {
        return;
    }
    // SAFETY: `mgr` is the live `camViewModeManager` singleton.
    unsafe {
        if FP_JUST_EXITED.swap(false, Ordering::AcqRel) {
            mgr.add(0xac).cast::<i32>().write(0);
            mgr.add(0xd9).write(0);
            return;
        }
        let prev_ac = mgr.add(0xac).cast::<i32>().read();
        let cycle: CycleFn = std::mem::transmute(cycle_addr);
        cycle(mgr);

        // Under a director override the state is a scripted camera's.
        if larp_hle::firstperson::on() && mgr.add(DIRECTOR_OVERRIDE_AT).read() == 0 {
            let new_ac = mgr.add(0xac).cast::<i32>().read();
            let new_d9 = mgr.add(0xd9).read();
            if prev_ac < 2 && (new_ac != prev_ac + 1 || new_d9 != 0) {
                mgr.add(0xac).cast::<i32>().write((prev_ac + 1).max(0));
                mgr.add(0xd9).write(0);
            }
            // The view itself is not switched here. With the option on and third
            // person shown, `larp_hle::firstperson`'s step is waiting: for the
            // gameplay camera, or for whatever suppresses first person to end. It
            // enters first person in the update in which that holds.
        }
    }
}

/// Whether the view state `mgr` shows first person, and the player's. Under a
/// director override it is a scripted camera's, and the port leaves it alone.
///
/// # Safety
/// `mgr` is the live view state.
unsafe fn shows_players_first_person(mgr: *const u8) -> bool {
    // SAFETY: the caller's.
    unsafe {
        larp_hle::firstperson::on()
            && mgr.add(MODE_AT).cast::<i32>().read() == FIRST_PERSON
            && mgr.add(DIRECTOR_OVERRIDE_AT).read() == 0
    }
}

unsafe extern "system" fn fp_enforce_restrictions(mgr: *mut u8) {
    type EnforceFn = unsafe extern "system" fn(*mut u8);
    if mgr.is_null() {
        return;
    }
    FP_JUST_EXITED.store(false, Ordering::Release);

    let enforce_addr = ADDR_ENFORCE_FP.load(Ordering::Acquire);
    if enforce_addr == 0 {
        return;
    }

    // A change of the option switches no view here. `larp_hle::firstperson`'s step,
    // earlier in this update, enters first person once the gameplay camera is the
    // one shown, nothing suppresses the view and the character allows it, and it
    // leaves a scripted first-person camera alone when the option goes off.
    //
    // SAFETY: `mgr` is the live `camViewModeManager` (`0x2b95ea5e`).
    unsafe {
        let enforce: EnforceFn = std::mem::transmute(enforce_addr);
        // The title's own enforcement, on the state as the title has it: what
        // suppresses first person in a scene stays in force with the option on.
        enforce(mgr);

        let now_fp = shows_players_first_person(mgr);
        if now_fp {
            if mgr.add(0xd9).read() != 0 {
                mgr.add(0xd9).write(0);
            }
            if mgr.add(0xac).cast::<i32>().read() > 2 {
                mgr.add(0xac).cast::<i32>().write(0);
            }
        }
        if FP_WAS_ACTIVE.swap(now_fp, Ordering::AcqRel) != now_fp {
            let vehicle = ADDR_FOLLOW_VEHICLE_PTR.load(Ordering::Acquire) as *const usize;
            tracing::debug!(
                active = now_fp,
                in_veh = !vehicle.is_null() && vehicle.read() != 0,
                "first_person: view mode state changed"
            );
        }
    }
}

unsafe extern "system" fn fp_is_hood_cam(mgr: *const u8) -> u8 {
    type HoodCamFn = unsafe extern "system" fn(*const u8) -> u8;
    let orig_addr = ADDR_HOOD_CAM_ORIG.load(Ordering::Acquire);
    // SAFETY: `mgr` is the view state the title asks about.
    if mgr.is_null() || orig_addr == 0 || unsafe { shows_players_first_person(mgr) } {
        return 0;
    }
    // SAFETY: the title's own function (`FUN_14510c6b0`), as the detour kept it.
    unsafe { std::mem::transmute::<usize, HoodCamFn>(orig_addr)(mgr) }
}

unsafe extern "system" fn fp_veh_attach_pos(
    behavior: *mut u8,
    out_pos: *mut [f32; 4],
    ped: *const u8,
    veh: *const u8,
    offset: *mut [f32; 4],
) {
    type AttachOrigFn =
        unsafe extern "system" fn(*mut u8, *mut [f32; 4], *const u8, *const u8, *mut [f32; 4]);
    type HeadPosFn =
        unsafe extern "system" fn(*mut u8, *mut [f32; 4], *const u8, *const u8, *mut [f32; 4]);
    type PitchCurveFn = unsafe extern "system" fn(*mut u8, *mut [f32; 4]);

    let (meta, mode) = if !behavior.is_null() {
        // SAFETY: `*(behavior + 0x48)` points to `0x44c410da` metadata with attach-mode enum at `+0x1c`.
        unsafe {
            let meta = behavior.add(0x48).cast::<*const u8>().read();
            let mode = if !meta.is_null() {
                meta.add(0x1c).cast::<u32>().read()
            } else {
                u32::MAX
            };
            (meta, mode)
        }
    } else {
        (std::ptr::null(), u32::MAX)
    };

    if mode == 0 && !meta.is_null() {
        // SAFETY: `meta` is the live behavior object's +0x48 metadata pointer, which the
        // title keeps through this synchronous call; the known bytes are copied by value
        // and no game-owned pointer is retained.
        unsafe { cache_head_meta_from_live_call(meta) };
    }

    let redirect_veh_to_head = should_redirect_veh_to_head(
        mode,
        // A scripted camera's seat view stays the title's.
        larp_hle::firstperson::on() && FP_WAS_ACTIVE.load(Ordering::Acquire),
        !out_pos.is_null(),
        !offset.is_null(),
        !ped.is_null(),
        !veh.is_null(),
        ped != veh,
    );

    if redirect_veh_to_head {
        let head_fn_addr = ADDR_FP_HEAD_POS.load(Ordering::Acquire);
        let pitch_fn_addr = ADDR_FP_PITCH_OFFSET.load(Ordering::Acquire);
        if head_fn_addr != 0 && pitch_fn_addr != 0 {
            let (head_meta, used_cached_meta) = active_head_meta();
            let head_meta_ptr = std::ptr::addr_of!(*head_meta).cast::<u8>();
            let stand_in = STAND_IN.with(|at| *at);
            let mut head_pos = [0.0f32; 4];
            let mut head_off = [0.0f32; 4];
            // SAFETY: `stand_in` is this thread's own object and nothing of ours refers to
            // it. `head_fn` (`FUN_14427e850`) transforms the driver's head bone into
            // `veh`-local space; `ped` and `veh` are live game objects supplied for this
            // synchronous call. What the helper reads of its object besides the metadata at
            // +0x48 is not known: it finds zeros there.
            unsafe {
                stand_in.write(FakeBehavior { meta: head_meta, ..FakeBehavior::EMPTY });
                let head_fn: HeadPosFn = std::mem::transmute(head_fn_addr);
                head_fn(stand_in.cast(), &mut head_pos, ped, veh, &mut head_off);
            }
            if is_a_head_position(&head_pos) {
                // SAFETY: `out_pos` and `offset` were verified non-null by `should_redirect_veh_to_head`;
                // `head_meta_ptr` points to `'static` Rust-owned `HeadMeta`.
                unsafe {
                    let head_meta_off = head_meta_ptr.add(0x40).cast::<[f32; 4]>().read();
                    out_pos.write(head_pos);
                    offset.write(head_meta_off);
                    let pitch_fn: PitchCurveFn = std::mem::transmute(pitch_fn_addr);
                    pitch_fn(behavior, offset);

                    let bit = 1u32 << mode;
                    if (FP_LOGGED_MODES.fetch_or(bit, Ordering::AcqRel) & bit) == 0 {
                        let head_bone = head_meta_ptr.add(0x20).cast::<u32>().read();
                        tracing::info!(
                            mode,
                            used_cached_meta,
                            head_bone = format_args!("0x{head_bone:08x}"),
                            head_pos = ?head_pos,
                            "first_person: redirected vehicle attach to driver head bone"
                        );
                    }
                }
                return;
            }
        }
    }

    let orig_addr = ADDR_FP_ATTACH_ORIG.load(Ordering::Acquire);
    if orig_addr != 0 {
        // SAFETY: `orig_addr` is the original trampoline of `FUN_14427e590`.
        unsafe {
            let orig: AttachOrigFn = std::mem::transmute(orig_addr);
            orig(behavior, out_pos, ped, veh, offset);
        }
    }
}

/// Whether the title's helper gave a place a driver's head can be at: in the
/// vehicle's own space, no further from its origin than any vehicle reaches.
/// Without one the title's own attachment stands.
fn is_a_head_position(at: &[f32; 4]) -> bool {
    let [x, y, z, _] = *at;
    [x, y, z].iter().all(|c| c.is_finite() && c.abs() <= 100.0) && (x != 0.0 || y != 0.0 || z != 0.0)
}

struct AppliedPatch {
    target: usize,
    patched: Vec<u8>,
    original: Vec<u8>,
}

fn reset_runtime_state() {
    ADDR_COND_ATTR_ID.store(0, Ordering::Release);
    ADDR_TEXT_LOOKUP_ORIG.store(0, Ordering::Release);
    ADDR_VIS_CHECK_ORIG.store(0, Ordering::Release);
    ADDR_HAS_INPUT_ACTION.store(0, Ordering::Release);
    ADDR_CYCLE_VIEW_MODE.store(0, Ordering::Release);
    ADDR_ENFORCE_FP.store(0, Ordering::Release);
    ADDR_FOLLOW_VEHICLE_PTR.store(0, Ordering::Release);
    ADDR_HOOD_CAM_ORIG.store(0, Ordering::Release);
    ADDR_FP_ATTACH_ORIG.store(0, Ordering::Release);
    ADDR_FP_HEAD_POS.store(0, Ordering::Release);
    ADDR_FP_PITCH_OFFSET.store(0, Ordering::Release);
    larp_hle::firstperson::hook_toggle_check(false);

    FP_JUST_EXITED.store(false, Ordering::Release);
    FP_WAS_ACTIVE.store(false, Ordering::Release);
    FP_LOGGED_MODES.store(0, Ordering::Release);
}

/// After a failed install: with every place put back nothing is kept. A hook
/// that could not be taken out goes on being called, and without the title's
/// functions it would answer for them with nothing.
fn after_rollback(all_back: bool, fp: &larp_game::hooks::FirstPerson, base: usize) {
    if all_back {
        reset_runtime_state();
    } else {
        publish_addrs(fp, base);
    }
}

fn publish_addrs(fp: &larp_game::hooks::FirstPerson, base: usize) {
    ADDR_COND_ATTR_ID.store(base + fp.cond_attr_id_at, Ordering::Release);
    ADDR_HAS_INPUT_ACTION.store(base + fp.has_input_action, Ordering::Release);
    ADDR_CYCLE_VIEW_MODE.store(base + fp.cycle_view_mode, Ordering::Release);
    ADDR_ENFORCE_FP.store(base + fp.enforce_restrictions, Ordering::Release);
    ADDR_FOLLOW_VEHICLE_PTR.store(base + fp.follow_vehicle_ptr_at, Ordering::Release);
    ADDR_FP_HEAD_POS.store(base + fp.head_pos, Ordering::Release);
    ADDR_FP_PITCH_OFFSET.store(base + fp.pitch_offset, Ordering::Release);
    larp_hle::firstperson::hook_toggle_check(true);

    FP_JUST_EXITED.store(false, Ordering::Release);
    FP_WAS_ACTIVE.store(false, Ordering::Release);
    FP_LOGGED_MODES.store(0, Ordering::Release);
}

/// # Safety
/// `target` must be mapped and readable for `expected.len()` bytes.
unsafe fn verify_target_bytes(
    target: usize,
    expected: &[u8],
    rip_relative: &[usize],
) -> Result<(), DetourError> {
    let len = expected.len();
    if !(5..=19).contains(&len) {
        return Err(DetourError::Length(len));
    }
    if let Some(&at) = rip_relative.iter().find(|&&at| at + 4 > len) {
        return Err(DetourError::Displacement(at));
    }
    // SAFETY: Caller guarantees `target` is mapped for `len` bytes.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != expected {
        return Err(DetourError::OtherCode(target));
    }
    Ok(())
}

/// # Safety
/// Every target described by `fp` relative to `base` must point to mapped title code
/// while no title thread is executing it.
unsafe fn install_with(fp: &larp_game::hooks::FirstPerson, base: usize) -> Result<(), DetourError> {
    if fp.input_call.bytes[0] != 0xE8 {
        return Err(DetourError::OtherCode(base + fp.input_call.rva));
    }
    if fp.cycle_call.bytes[0] != 0xE8 {
        return Err(DetourError::OtherCode(base + fp.cycle_call.rva));
    }
    if fp.enforce_call.bytes[0] != 0xE8 {
        return Err(DetourError::OtherCode(base + fp.enforce_call.rva));
    }

    // Pre-flight check all 7 target byte signatures before mutating any code or globals.
    // The text lookup may already have a detour of ours (the words of other settings
    // rows): it stays, and the port's goes in front of it.
    // SAFETY: Caller guarantees all hook targets are mapped.
    let (text_entry, text_relative) = unsafe {
        let text = entry_now(base + fp.text_lookup.rva, fp.text_lookup.entry)?;
        verify_target_bytes(
            base + fp.vis_check.rva,
            fp.vis_check.entry,
            fp.vis_check.rip_relative,
        )?;
        verify_target_bytes(base + fp.input_call.rva, &fp.input_call.bytes, &[])?;
        verify_target_bytes(base + fp.cycle_call.rva, &fp.cycle_call.bytes, &[])?;
        verify_target_bytes(base + fp.enforce_call.rva, &fp.enforce_call.bytes, &[])?;
        verify_target_bytes(
            base + fp.is_hood_cam.rva,
            fp.is_hood_cam.entry,
            fp.is_hood_cam.rip_relative,
        )?;
        verify_target_bytes(
            base + fp.attach_pos.rva,
            fp.attach_pos.entry,
            fp.attach_pos.rip_relative,
        )?;
        text
    };

    let mut applied: Vec<AppliedPatch> = Vec::with_capacity(7);
    let record_step = |applied: &mut Vec<AppliedPatch>,
                       target: usize,
                       orig_bytes: &[u8],
                       step: Result<(), DetourError>|
     -> Result<(), DetourError> {
        step?;
        // SAFETY: `step` just wrote `orig_bytes.len()` bytes at `target`.
        let patched =
            unsafe { std::slice::from_raw_parts(target as *const u8, orig_bytes.len()).to_vec() };
        applied.push(AppliedPatch {
            target,
            patched,
            original: orig_bytes.to_vec(),
        });
        Ok(())
    };

    // SAFETY: Targets were verified above and no title code is executing.
    let result = unsafe {
        let t_text = base + fp.text_lookup.rva;
        record_step(
            &mut applied,
            t_text,
            &text_entry,
            detour(
                t_text,
                &text_entry,
                text_relative,
                text_lookup_hook as *const () as usize,
                &ADDR_TEXT_LOOKUP_ORIG,
            ),
        )
        .and_then(|()| {
            let t_vis = base + fp.vis_check.rva;
            record_step(
                &mut applied,
                t_vis,
                fp.vis_check.entry,
                detour(
                    t_vis,
                    fp.vis_check.entry,
                    fp.vis_check.rip_relative,
                    vis_check_hook as *const () as usize,
                    &ADDR_VIS_CHECK_ORIG,
                ),
            )
        })
        .and_then(|()| {
            let t_in = base + fp.input_call.rva;
            record_step(
                &mut applied,
                t_in,
                &fp.input_call.bytes,
                call_site(
                    t_in,
                    &fp.input_call.bytes,
                    fp_toggle_input_check as *const () as usize,
                ),
            )
        })
        .and_then(|()| {
            let t_cyc = base + fp.cycle_call.rva;
            record_step(
                &mut applied,
                t_cyc,
                &fp.cycle_call.bytes,
                call_site(
                    t_cyc,
                    &fp.cycle_call.bytes,
                    fp_cycle_view_mode as *const () as usize,
                ),
            )
        })
        .and_then(|()| {
            let t_enf = base + fp.enforce_call.rva;
            record_step(
                &mut applied,
                t_enf,
                &fp.enforce_call.bytes,
                call_site(
                    t_enf,
                    &fp.enforce_call.bytes,
                    fp_enforce_restrictions as *const () as usize,
                ),
            )
        })
        .and_then(|()| {
            let t_hood = base + fp.is_hood_cam.rva;
            record_step(
                &mut applied,
                t_hood,
                fp.is_hood_cam.entry,
                detour(
                    t_hood,
                    fp.is_hood_cam.entry,
                    fp.is_hood_cam.rip_relative,
                    fp_is_hood_cam as *const () as usize,
                    &ADDR_HOOD_CAM_ORIG,
                ),
            )
        })
        .and_then(|()| {
            let t_att = base + fp.attach_pos.rva;
            record_step(
                &mut applied,
                t_att,
                fp.attach_pos.entry,
                detour(
                    t_att,
                    fp.attach_pos.entry,
                    fp.attach_pos.rip_relative,
                    fp_veh_attach_pos as *const () as usize,
                    &ADDR_FP_ATTACH_ORIG,
                ),
            )
        })
    };

    match result {
        Ok(()) => {
            publish_addrs(fp, base);
            Ok(())
        }
        Err(err) => {
            let mut all_back = true;
            for entry in applied.iter().rev() {
                // SAFETY: Reverts our just-written patch back to its exact original bytes.
                if let Err(rb_err) = unsafe { patch(entry.target, &entry.patched, &entry.original) }
                {
                    all_back = false;
                    tracing::error!(
                        target = format_args!("{:#x}", entry.target),
                        error = %rb_err,
                        "hook: failed to roll back partial first-person patch"
                    );
                }
            }
            after_rollback(all_back, fp, base);
            Err(err)
        }
    }
}

pub fn install(blake3_hex: &str, base: usize) {
    if !larp_core::switch::exact_on("LARP_FP_PORT", "1") {
        return;
    }
    let Some(fp) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.first_person.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (LARP_FP_PORT): the first-person port is not placed"
        );
        return;
    };

    // SAFETY: The table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; `install_with` validates all sites and rolls back on any error.
    match unsafe { install_with(fp, base) } {
        Ok(()) => tracing::debug!(
            "hook: native first-person view cycle, driver head-bone vehicle camera, and camera menu settings active"
        ),
        Err(e) => tracing::warn!(
            "hook: the first-person port (LARP_FP_PORT) is not placed: {e}; first person works as without it"
        ),
    }
}
fn should_redirect_veh_to_head(
    mode: u32,
    fp_on: bool,
    out_pos_valid: bool,
    offset_valid: bool,
    ped_valid: bool,
    veh_valid: bool,
    distinct_entities: bool,
) -> bool {
    matches!(mode, 1..=3)
        && fp_on
        && out_pos_valid
        && offset_valid
        && ped_valid
        && veh_valid
        && distinct_entities
}

/// Copies the known bytes of the metadata by value during a live `mode == 0` call so no raw
/// pointer into title-owned memory is retained after the call returns.
///
/// # Safety
/// `meta` is the metadata pointer of the behavior the title is in a call on, which keeps the
/// block for the duration of this call.
unsafe fn cache_head_meta_from_live_call(meta: *const u8) {
    if CACHED_HEAD_META.get().is_some() {
        return;
    }
    // SAFETY: the title keeps the block through this call (the caller's); how long it is
    // comes from the port, so the memory is asked for first.
    if !unsafe { larp_hle::memcheck::readable(meta as usize, HEAD_META_KNOWN) } {
        return;
    }
    let mut copy = [0u8; size_of::<HeadMeta>()];
    // SAFETY: `HEAD_META_KNOWN` readable bytes, into a longer array of ours.
    unsafe { std::ptr::copy_nonoverlapping(meta, copy.as_mut_ptr(), HEAD_META_KNOWN) };
    if copy[0x20..0x24] != [0; 4] {
        let _ = CACHED_HEAD_META.set(HeadMeta(copy));
    }
}

fn active_head_meta() -> (&'static HeadMeta, bool) {
    match CACHED_HEAD_META.get() {
        Some(cached) => (cached, true),
        None => (&FALLBACK_HEAD_META, false),
    }
}

#[cfg(test)]
mod restriction_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static SEEN_EXPR: AtomicUsize = AtomicUsize::new(0);
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn observe_enforcement(mgr: *mut u8) {
        // SAFETY: the isolated test calls the hook with its own aligned, live fixture.
        let expr = unsafe { mgr.add(0x30).cast::<usize>().read() };
        SEEN_EXPR.store(expr, Ordering::Relaxed);
        CALLS.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn enforce_needs_no_diagnostic_target() {
        // The hook and HLE preference use process globals; run this test alone.
        // A reintroduced invalid dereference cannot terminate the parent test binary.
        const ALONE: &str = "TEST_FP_ENFORCE_DIAGNOSTIC_CHILD";
        if std::env::var_os(ALONE).is_none() {
            let name = format!(
                "{}::enforce_needs_no_diagnostic_target",
                module_path!().split_once("::").unwrap().1
            );
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--test-threads=1", "--nocapture"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&child.stdout);
            let err = String::from_utf8_lossy(&child.stderr);
            assert!(
                child.status.success() && out.contains("1 passed;"),
                "{out}\n{err}"
            );
            return;
        }

        reset_runtime_state();
        larp_hle::firstperson::left_by_player();
        assert!(larp_hle::firstperson::toggle_current());
        ADDR_ENFORCE_FP.store(observe_enforcement as *const () as usize, Ordering::Release);
        let mut words = [0u64; 32];
        words[0x30 / 8] = 0x1234;
        // A non-null bit pattern that is not a readable target. The restriction
        // callback has no reason to follow this adjacent diagnostic field.
        words[0x38 / 8] = 1;
        words[0x98 / 8] = 2;
        let mgr = words.as_mut_ptr().cast::<u8>();

        // SAFETY: the fixture is aligned and covers every manager field read or
        // written here; the only callable address is our synchronous observer.
        unsafe { fp_enforce_restrictions(mgr) };
        // What suppresses first person in a scene stays in force with the option on.
        assert_eq!(SEEN_EXPR.load(Ordering::Relaxed), 0x1234);
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(words[0x30 / 8], 0x1234, "leave the title's expression");
        assert_eq!(words[0x38 / 8], 1, "leave the unused target untouched");

        larp_hle::firstperson::left_by_player();
        // SAFETY: the same live fixture and observer, now with the port's view off.
        unsafe { fp_enforce_restrictions(mgr) };
        assert_eq!(SEEN_EXPR.load(Ordering::Relaxed), 0x1234);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
        assert_eq!(words[0x98 / 8], 2, "leave a scripted camera to the title");
        reset_runtime_state();
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;
    use larp_game::hooks::{FirstPerson, FirstPersonCall, Function, ViewStateLayout};

    /// The title's own first-person prompt, which the hooked check asks for.
    const TITLE_PROMPT: u32 = 0x5596_a781;

    static ENFORCED: AtomicUsize = AtomicUsize::new(0);
    /// The one prompt that has fired.
    static PRESSED: AtomicU32 = AtomicU32::new(0);
    /// What the title's cycle leaves: the distance step and the bonnet flag.
    static CYCLE_STEP: AtomicU32 = AtomicU32::new(0);
    static CYCLE_BONNET: AtomicU32 = AtomicU32::new(0);

    const LAYOUT: ViewStateLayout = ViewStateLayout {
        suppress_owner_at: 0x30,
        suppress_flag_ptr_at: 0x38,
        mode_at: 0x98,
        override_target_at: 0xA8,
        suppress_frame_at: 0xD3,
        suspended_fp_at: 0xD4,
        override_active_at: 0xD6,
        pref_tp_at: 0xD8,
        ped_forbids_fp_at: 0xDE,
        user_toggled_at: 0xDF,
        use_pref_dist_at: 0xE8,
        director_override_at: 0xE9,
    };

    /// A view state of the test's own, with the fields of build 1.0.2.1.
    #[repr(C, align(16))]
    struct ViewState([u8; 0x100]);

    impl ViewState {
        fn new(mode: i32) -> Self {
            let mut vs = Self([0; 0x100]);
            vs.set_i32(0x98, mode);
            vs
        }
        fn i32_at(&self, at: usize) -> i32 {
            i32::from_le_bytes(self.0[at..at + 4].try_into().unwrap())
        }
        fn set_i32(&mut self, at: usize, value: i32) {
            self.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn mode(&self) -> i32 {
            self.i32_at(0x98)
        }
        fn ptr(&mut self) -> *mut u8 {
            self.0.as_mut_ptr()
        }
    }

    unsafe extern "system" fn title_set_mode(vs: *mut u8, mode: i32) {
        // SAFETY: the test's own view state.
        unsafe { vs.add(0x98).cast::<i32>().write(mode) };
    }

    unsafe extern "system" fn title_enforce(_vs: *mut u8) {
        ENFORCED.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "system" fn title_cycle(vs: *mut u8) {
        // SAFETY: the test's own view state.
        unsafe {
            vs.add(0xac).cast::<i32>().write(CYCLE_STEP.load(Ordering::Relaxed) as i32);
            vs.add(0xd9).write(CYCLE_BONNET.load(Ordering::Relaxed) as u8);
        }
    }

    unsafe extern "system" fn title_is_hood_cam(vs: *const u8) -> u8 {
        // SAFETY: the test's own view state.
        unsafe { vs.add(0xd9).read() }
    }

    /// What the title's head helper answers, on every axis.
    static HEAD_AT: AtomicU32 = AtomicU32::new(0);
    static HELPER_OBJECT: AtomicUsize = AtomicUsize::new(0);
    static OWN_ATTACHMENTS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn title_head_pos(
        this: *mut u8,
        out: *mut [f32; 4],
        _ped: *const u8,
        _veh: *const u8,
        _offset: *mut [f32; 4],
    ) {
        // SAFETY: the port's own stand-in and result, for the length it promises.
        unsafe {
            let object = std::slice::from_raw_parts(this, 0x400);
            assert!(object[..0x48].iter().chain(&object[0x50..]).all(|byte| *byte == 0));
            let meta = this.add(0x48).cast::<*const u8>().read();
            let meta = std::slice::from_raw_parts(meta, 0x400);
            assert_eq!(meta[0x20..0x24], 0x796eu32.to_le_bytes(), "the head bone");
            assert!(meta[0xc0..].iter().all(|byte| *byte == 0));
            // A helper that writes to its object finds it clean at the next call.
            this.add(0x3ff).write(7);
            HELPER_OBJECT.store(this as usize, Ordering::Relaxed);
            out.write([f32::from_bits(HEAD_AT.load(Ordering::Relaxed)); 4]);
        }
    }

    unsafe extern "system" fn title_pitch(_behavior: *mut u8, _offset: *mut [f32; 4]) {}

    unsafe extern "system" fn title_attach(
        _behavior: *mut u8,
        out: *mut [f32; 4],
        _ped: *const u8,
        _veh: *const u8,
        _offset: *mut [f32; 4],
    ) {
        OWN_ATTACHMENTS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the test's own result.
        unsafe { out.write([-1.0; 4]) };
    }

    unsafe extern "system" fn title_has_action(
        _count: u32,
        _list: *const *const u8,
        hash: u32,
    ) -> u8 {
        u8::from(hash == PRESSED.load(Ordering::Relaxed))
    }

    /// The table as `install_with` publishes it, with the title's functions
    /// replaced by the ones above (image base 0) and no global to read.
    fn table() -> FirstPerson {
        const NO_FUNCTION: Function = Function { rva: 0, entry: &[], rip_relative: &[] };
        const NO_CALL: FirstPersonCall = FirstPersonCall { rva: 0, bytes: [0; 5] };
        FirstPerson {
            view_state_pre_toggle_call: 0,
            view_state_pre_toggle_target: 0,
            register_prompt_call: 0,
            register_prompt_target: 0,
            native_prompt_allow_patch: 0,
            cam_postfx_start_call: 0,
            cam_postfx_start_target: 0,
            prompt_mgr: 0,
            prompt_fired: 0,
            dominant_director: 0,
            gameplay_director: 0,
            // The port has no use for it. Were it taken up again to switch the
            // view, these tests would see their view state change.
            set_view_mode: title_set_mode as *const () as usize,
            get_pref_dist: 0,
            apply_dist_mode: 0,
            update_presets: 0,
            view_state_layout: LAYOUT,
            text_lookup: NO_FUNCTION,
            vis_check: NO_FUNCTION,
            cond_attr_id_at: 0,
            input_call: NO_CALL,
            has_input_action: title_has_action as *const () as usize,
            cycle_call: NO_CALL,
            cycle_view_mode: title_cycle as *const () as usize,
            enforce_call: NO_CALL,
            enforce_restrictions: title_enforce as *const () as usize,
            follow_vehicle_ptr_at: 0,
            is_hood_cam: NO_FUNCTION,
            attach_pos: NO_FUNCTION,
            head_pos: title_head_pos as *const () as usize,
            pitch_offset: title_pitch as *const () as usize,
        }
    }

    /// The hooks' addresses and the first-person option are the process's:
    /// each of these tests runs in a test process of its own.
    fn alone(test: &str, body: fn()) {
        const ALONE: &str = "TEST_FP_PORT_VIEW_CHILD";
        if std::env::var_os(ALONE).is_some() {
            body();
            return;
        }
        let name = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1", "--nocapture"])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&child.stdout);
        let err = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && out.contains("1 passed;"), "{out}\n{err}");
    }

    /// The port as installed, with the option off.
    fn installed() {
        reset_runtime_state();
        larp_hle::firstperson::left_by_player();
        publish_addrs(&table(), 0);
    }

    #[test]
    fn a_change_of_the_option_switches_no_view() {
        alone("a_change_of_the_option_switches_no_view", || {
            installed();
            // Third person, and the character forbids first person: the step of
            // `larp_hle::firstperson` waits, so the view has to stay as it is.
            let mut vs = ViewState::new(0);
            vs.0[0xde] = 1;
            vs.set_i32(0xac, 1);
            assert!(larp_hle::firstperson::toggle_current());
            // SAFETY: the test's own view state and the functions above.
            unsafe { fp_enforce_restrictions(vs.ptr()) };
            assert_eq!(vs.mode(), 0, "first person is not entered past the step's conditions");
            assert_eq!(vs.i32_at(0xac), 1);
            assert_eq!(ENFORCED.load(Ordering::Relaxed), 1);

            // A scripted first-person camera while the option goes off: the title's.
            let mut vs = ViewState::new(2);
            vs.0[0xe9] = 1;
            larp_hle::firstperson::left_by_player();
            // SAFETY: as above.
            unsafe { fp_enforce_restrictions(vs.ptr()) };
            assert_eq!(vs.mode(), 2, "a scripted camera is not switched to third person");
            assert_eq!(vs.0[0xd8], 0, "nor is third person made the preference behind it");
            assert_eq!(ENFORCED.load(Ordering::Relaxed), 2);
            reset_runtime_state();
        });
    }

    #[test]
    fn the_cycle_enters_no_first_person_while_the_step_waits() {
        alone("the_cycle_enters_no_first_person_while_the_step_waits", || {
            installed();
            assert!(larp_hle::firstperson::toggle_current());
            // Option on, third person at the far distance, first person suspended
            // (a character swap): the title's cycle wraps to the near distance.
            let mut vs = ViewState::new(0);
            vs.0[0xd4] = 1;
            vs.set_i32(0xac, 2);
            CYCLE_STEP.store(0, Ordering::Relaxed);
            // SAFETY: the test's own view state and the functions above.
            unsafe { fp_cycle_view_mode(vs.ptr()) };
            assert_eq!(vs.mode(), 0, "the suspended view is not forced back");
            assert_eq!(vs.i32_at(0xac), 0, "the title's own step stands");

            // What stays of the port's cycle: near, middle, far, without the bonnet view.
            vs.set_i32(0xac, 0);
            CYCLE_STEP.store(3, Ordering::Relaxed);
            CYCLE_BONNET.store(1, Ordering::Relaxed);
            // SAFETY: as above.
            unsafe { fp_cycle_view_mode(vs.ptr()) };
            assert_eq!((vs.mode(), vs.i32_at(0xac), vs.0[0xd9]), (0, 1, 0));
            reset_runtime_state();
        });
    }

    #[test]
    fn a_scripted_first_person_camera_is_left_as_the_title_has_it() {
        alone("a_scripted_first_person_camera_is_left_as_the_title_has_it", || {
            installed();
            ADDR_HOOD_CAM_ORIG.store(title_is_hood_cam as *const () as usize, Ordering::Release);
            assert!(larp_hle::firstperson::toggle_current());
            // First person with the bonnet flag and a distance past the last one,
            // under a director override: not a byte of it is the port's.
            let mut vs = ViewState::new(2);
            vs.0[0x30] = 0x55;
            vs.0[0xd9] = 1;
            vs.set_i32(0xac, 3);
            vs.0[DIRECTOR_OVERRIDE_AT] = 1;
            let before = vs.0;
            // SAFETY: the test's own view state and the functions above.
            unsafe { fp_enforce_restrictions(vs.ptr()) };
            assert!(vs.0 == before);
            assert!(!FP_WAS_ACTIVE.load(Ordering::Relaxed), "the seat view stays the title's");
            // SAFETY: as above.
            assert_eq!(unsafe { fp_is_hood_cam(vs.ptr()) }, 1, "the title's own answer");
            // The title's own step stands, bonnet view and all; the port's would be 2.
            vs.set_i32(0xac, 1);
            CYCLE_STEP.store(3, Ordering::Relaxed);
            CYCLE_BONNET.store(1, Ordering::Relaxed);
            // SAFETY: as above.
            unsafe { fp_cycle_view_mode(vs.ptr()) };
            assert!(vs.0 == before);

            // The same view as the player's: no bonnet view, and a distance to go back to.
            vs.0[DIRECTOR_OVERRIDE_AT] = 0;
            // SAFETY: as above.
            unsafe { fp_enforce_restrictions(vs.ptr()) };
            assert_eq!((vs.mode(), vs.i32_at(0xac), vs.0[0xd9], vs.0[0x30]), (2, 0, 0, 0x55));
            assert!(FP_WAS_ACTIVE.load(Ordering::Relaxed));
            vs.0[0xd9] = 1;
            // SAFETY: as above.
            assert_eq!(unsafe { fp_is_hood_cam(vs.ptr()) }, 0);

            // With the option off every answer is the title's.
            larp_hle::firstperson::left_by_player();
            // SAFETY: as above.
            assert_eq!(unsafe { fp_is_hood_cam(vs.ptr()) }, 1);
            reset_runtime_state();
        });
    }

    #[test]
    fn the_drivers_head_is_asked_for_with_an_object_that_stays() {
        alone("the_drivers_head_is_asked_for_with_an_object_that_stays", || {
            installed();
            ADDR_FP_ATTACH_ORIG.store(title_attach as *const () as usize, Ordering::Release);
            assert!(larp_hle::firstperson::toggle_current());
            // The behavior of a vehicle camera (mode 1), as far as the port reads it.
            let mut meta = [0u32; 0x40];
            meta[0x1c / 4] = 1;
            let mut behavior = [0usize; 0x10];
            behavior[0x48 / 8] = meta.as_ptr() as usize;
            let mut attach = |head: f32| {
                HEAD_AT.store(head.to_bits(), Ordering::Relaxed);
                let (mut at, mut offset) = ([0.0f32; 4], [0.0f32; 4]);
                // SAFETY: the test's own behavior and the functions above; the person
                // and the vehicle are only told apart.
                unsafe {
                    fp_veh_attach_pos(
                        behavior.as_mut_ptr().cast(),
                        &mut at,
                        0x10 as *const u8,
                        0x20 as *const u8,
                        &mut offset,
                    );
                }
                at[0]
            };

            // No first person of the player's in this update: the title's own.
            assert_eq!(attach(0.5), -1.0);
            assert_eq!(OWN_ATTACHMENTS.load(Ordering::Relaxed), 1);

            // The player's: the driver's head, twice from the same object.
            FP_WAS_ACTIVE.store(true, Ordering::Release);
            assert_eq!(attach(0.5), 0.5);
            let object = HELPER_OBJECT.load(Ordering::Relaxed);
            assert_ne!(object, 0);
            assert_eq!(attach(0.75), 0.75);
            assert_eq!(HELPER_OBJECT.load(Ordering::Relaxed), object);
            assert_eq!(OWN_ATTACHMENTS.load(Ordering::Relaxed), 1);

            // No place a head can be at: the title's own.
            for nowhere in [0.0, 1.0e6, f32::NAN, f32::INFINITY] {
                assert_eq!(attach(nowhere), -1.0, "{nowhere}");
            }
            assert_eq!(OWN_ATTACHMENTS.load(Ordering::Relaxed), 5);
            reset_runtime_state();
        });
    }

    #[test]
    fn the_fields_are_where_the_builds_table_has_them() {
        let fp = larp_game::hooks::hooks(crate::hooks::RETAIL_BUILD)
            .and_then(|h| h.first_person)
            .expect("the build's entry");
        assert_eq!(fp.view_state_layout.mode_at, MODE_AT);
        assert_eq!(fp.view_state_layout.director_override_at, DIRECTOR_OVERRIDE_AT);
    }

    #[test]
    fn a_camera_button_leaves_only_the_players_first_person_and_for_good() {
        alone("a_camera_button_leaves_only_the_players_first_person_and_for_good", || {
            installed();
            let mut vs = ViewState::new(0);
            // One update: the step's record of the view, then the title's check.
            let update = |vs: &mut ViewState| {
                // SAFETY: the test's own view state with build 1.0.2.1's fields.
                unsafe {
                    larp_hle::firstperson::note_toggle_check(vs.ptr(), &LAYOUT);
                    fp_toggle_input_check(0, std::ptr::null(), TITLE_PROMPT)
                }
            };

            // Option off: the title's prompt is answered as the title answers it,
            // and a camera button is none of the check's business.
            PRESSED.store(TITLE_PROMPT, Ordering::Relaxed);
            assert_eq!(update(&mut vs), 1);
            PRESSED.store(ACTION_VIEW_CYCLE_NEXT, Ordering::Relaxed);
            assert_eq!(update(&mut vs), 0);

            // First person in play: the button leaves it, and the option goes off
            // with it, so the next update does not bring first person back.
            assert!(larp_hle::firstperson::toggle_current());
            vs.set_i32(0x98, 2);
            assert_eq!(update(&mut vs), 1);
            assert!(!larp_hle::firstperson::on());
            vs.set_i32(0x98, 0);
            assert_eq!(update(&mut vs), 0);

            // A first-person camera under a director override is the title's own:
            // the button neither leaves it nor changes the option.
            assert!(larp_hle::firstperson::toggle_current());
            vs.set_i32(0x98, 2);
            vs.0[0xe9] = 1;
            assert_eq!(update(&mut vs), 0);
            assert!(larp_hle::firstperson::on());

            // A check whose update recorded no view follows no earlier one.
            vs.0[0xe9] = 0;
            // SAFETY: the function above stands in for the title's.
            assert_eq!(unsafe { fp_toggle_input_check(0, std::ptr::null(), TITLE_PROMPT) }, 0);
            assert!(larp_hle::firstperson::on());

            // The other camera button leaves as well.
            PRESSED.store(ACTION_VIEW_CYCLE_ALT, Ordering::Relaxed);
            assert_eq!(update(&mut vs), 1);
            assert!(!larp_hle::firstperson::on());
            reset_runtime_state();
        });
    }
}

#[cfg(test)]
mod veh_attach_tests {
    use super::{active_head_meta, cache_head_meta_from_live_call, should_redirect_veh_to_head};

    #[test]
    fn falls_back_to_original_attach_when_offset_is_null() {
        assert!(!should_redirect_veh_to_head(
            1, true, true, false, true, true, true
        ));
        assert!(!should_redirect_veh_to_head(
            2, true, false, true, true, true, true
        ));
        assert!(should_redirect_veh_to_head(
            1, true, true, true, true, true, true
        ));
    }

    #[test]
    fn survives_repeated_behavior_create_destroy_reattach_cycles() {
        let expected_bone: u32 = 0x796e;
        let expected_offset: [f32; 4] = [0.02, 0.14, 0.67, 0.0];

        // Cycle 1: allocate temporary heap behavior + metadata, capture by value, then destroy both.
        {
            let mut live_meta = Box::new([0u8; 0xc0]);
            live_meta[0x20..0x24].copy_from_slice(&expected_bone.to_le_bytes());
            for (idx, val) in expected_offset.iter().enumerate() {
                let start = 0x40 + idx * 4;
                live_meta[start..start + 4].copy_from_slice(&val.to_le_bytes());
            }
            let mut live_behavior = vec![0usize; 12];
            live_behavior[0x48 / std::mem::size_of::<usize>()] = live_meta.as_ptr() as usize;

            // SAFETY: `live_meta` is valid for `0xc0` bytes during this call.
            unsafe { cache_head_meta_from_live_call(live_meta.as_ptr()) };
            drop(live_behavior);
            drop(live_meta);
        }

        // Cycles 2..=5: destroy and recreate transient behaviors, then reattach using `'static` copy.
        for _ in 0..4 {
            let transient_meta = Box::new([0xFFu8; 0xc0]);
            let (resolved, used_cached) = active_head_meta();
            assert!(used_cached);
            let ptr = std::ptr::addr_of!(*resolved).cast::<u8>();
            // SAFETY: `resolved` is `'static` Rust-owned `HeadMeta`.
            unsafe {
                let bone = ptr.add(0x20).cast::<u32>().read();
                let off = ptr.add(0x40).cast::<[f32; 4]>().read();
                assert_eq!(bone, expected_bone);
                assert_eq!(off, expected_offset);
            }
            drop(transient_meta);
        }
    }

    #[test]
    fn text_table_is_strictly_ascending_with_unique_hashes() {
        use super::TEXT_TABLE;
        assert!(!TEXT_TABLE.is_empty(), "TEXT_TABLE must not be empty");
        for pair in TEXT_TABLE.windows(2) {
            assert!(
                pair[0].hash < pair[1].hash,
                "TEXT_TABLE is not strictly ascending at 0x{:08x} >= 0x{:08x}",
                pair[0].hash,
                pair[1].hash,
            );
        }
    }

    #[test]
    fn fake_text_entry_vtable_returns_expected_static_text() {
        use super::{FakeTextEntryVtable, text_entry};
        use std::ffi::c_char;
        let target_hash = 0x01f0_6877;
        let expected = larp_core::i18n::lookup_for("en", "first_person.vehicle_fov.label")
            .expect("the catalog has the words");
        let entry_ptr = std::ptr::from_ref(
            text_entry(target_hash, "en").expect("target hash must exist in TEXT_TABLE"),
        );

        // SAFETY: `entry_ptr` points to a `'static` `FakeTextEntry` whose first field
        // is a pointer/reference to `FAKE_VTABLE` and whose `get_text` slot writes a
        // `'static` NUL-terminated C string pointer into `out_buf + 0x18`.
        unsafe {
            let vtable = *entry_ptr.cast::<*const FakeTextEntryVtable>();
            // Aligned as the title's own result is: the pointer goes in at +0x18.
            let mut out_buf = [0u64; 4];
            let ok = ((*vtable).get_text)(entry_ptr, 0, out_buf.as_mut_ptr().cast());
            assert_eq!(ok, 1);

            let text_ptr = out_buf[3] as *const c_char;
            assert!(!text_ptr.is_null());
            let actual = std::ffi::CStr::from_ptr(text_ptr)
                .to_str()
                .expect("fallback text must be valid UTF-8");
            assert_eq!(actual, expected);

            assert_eq!(((*vtable).get_flag_10)(entry_ptr), 0);
            assert_eq!(((*vtable).get_flag_18)(entry_ptr), 0);
            assert_eq!(((*vtable).get_flag_20)(entry_ptr), 0);
            assert_eq!(((*vtable).get_flag_28)(entry_ptr), 0);
            ((*vtable).dtor)(entry_ptr);
        }
    }
}

#[cfg(test)]
mod text_tests {
    use super::{FAKE_VTABLE, FakeTextEntry, TEXT_TABLE, TITLE_LANGUAGES, text_entry, text_lookup_hook, words_language};

    /// The words of an entry, as the title reads them (a 32-byte result, text at +0x18).
    fn words_of(entry: *const FakeTextEntry) -> Option<String> {
        if entry.is_null() {
            return None;
        }
        let mut out = [0u64; 4];
        assert_eq!((FAKE_VTABLE.get_text)(entry, 0, out.as_mut_ptr().cast()), 1);
        // SAFETY: the entry's function wrote the pointer of its words, which are never freed.
        let text = unsafe { std::ffi::CStr::from_ptr(out[3] as *const std::ffi::c_char) };
        Some(text.to_str().expect("UTF-8").to_owned())
    }

    #[test]
    fn the_rows_are_worded_in_every_language_of_the_title() {
        let words = |hash, language| words_of(text_entry(hash, language).map_or(std::ptr::null(), std::ptr::from_ref));
        assert_eq!(words(0x01f0_6877, "en").as_deref(), Some("First Person Vehicle Field of View"));
        assert_eq!(words(0x0000_0001, "en"), None, "a key of the title's stays the title's");
        for language in TITLE_LANGUAGES {
            assert_eq!(larp_core::i18n::language_tag(language), Some(language), "a catalog of ours");
            for item in TEXT_TABLE {
                let ours = words(item.hash, language).unwrap();
                assert!(!ours.is_empty(), "{language}: {}", item.words);
                if language != "en" {
                    assert_ne!(Some(&ours), words(item.hash, "en").as_ref(), "{language}: {} is not translated", item.words);
                }
            }
            // One entry for a key and a language: the title may keep the pointer.
            let first = text_entry(TEXT_TABLE[0].hash, language).map(std::ptr::from_ref);
            assert_eq!(first, text_entry(TEXT_TABLE[0].hash, language).map(std::ptr::from_ref));
        }
    }

    #[test]
    fn the_words_are_in_the_language_the_title_runs_in() {
        for (locale, language) in [
            ("en-US", "en"),
            ("de-DE", "de"),
            ("es-MX", "es"),
            ("pt-BR", "pt-BR"),
            ("zh-TW", "zh-TW"),
            // The title has no Turkish, and we have no Korean words.
            ("tr-TR", "en"),
            ("ko-KR", "en"),
            ("", "en"),
        ] {
            assert_eq!(words_language(locale), language, "{locale:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_lookup_follows_the_titles_language_and_not_the_layers() {
        // Both languages are the process's: a test process of its own.
        const ALONE: &str = "TEST_FP_PORT_TEXT_CHILD";
        if std::env::var_os(ALONE).is_none() {
            let name = format!(
                "{}::the_lookup_follows_the_titles_language_and_not_the_layers",
                module_path!().split_once("::").unwrap().1
            );
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--test-threads=1", "--nocapture"])
                .env(ALONE, "1")
                .env("LARP_GAME_LANGUAGE", "pl-PL")
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&child.stdout);
            let err = String::from_utf8_lossy(&child.stderr);
            assert!(child.status.success() && out.contains("1 passed;"), "{out}\n{err}");
            return;
        }
        larp_core::i18n::set_language(Some("de"));
        // SAFETY: no original is published, so the hook answers from our table.
        let entry = unsafe { text_lookup_hook(std::ptr::null(), 0x01f0_6877, 0, 0) };
        let polish = larp_core::i18n::lookup_for("pl", "first_person.vehicle_fov.label");
        assert_eq!(words_of(entry.cast()).as_deref(), polish);
    }
}

#[cfg(all(test, windows))]
mod install_tests {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use larp_game::hooks::{FirstPerson, FirstPersonCall, Function};
    use larp_loader::{DetourError, detour};

    use super::{
        ADDR_COND_ATTR_ID, ADDR_CYCLE_VIEW_MODE, ADDR_ENFORCE_FP, ADDR_FOLLOW_VEHICLE_PTR,
        ADDR_FP_ATTACH_ORIG, ADDR_FP_HEAD_POS, ADDR_FP_PITCH_OFFSET, ADDR_HAS_INPUT_ACTION,
        ADDR_HOOD_CAM_ORIG, ADDR_TEXT_LOOKUP_ORIG, ADDR_VIS_CHECK_ORIG, TEXT_TABLE, after_rollback,
        install, install_with, reset_runtime_state,
    };

    const PAGE_SIZE: usize = 0x1000;
    const ALLOC_GRANULARITY: usize = 0x10000;
    const INVALID_HANDLE_VALUE: isize = -1;
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;
    const FILE_MAP_WRITE: u32 = 0x0002;
    const FILE_MAP_READ: u32 = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(
            addr: *mut c_void,
            size: usize,
            alloc_type: u32,
            protect: u32,
        ) -> *mut c_void;
        fn VirtualProtect(
            addr: *mut c_void,
            size: usize,
            new_protect: u32,
            old_protect: *mut u32,
        ) -> i32;
        fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
        fn CreateFileMappingW(
            file: isize,
            attrs: *const c_void,
            protect: u32,
            max_size_high: u32,
            max_size_low: u32,
            name: *const u16,
        ) -> isize;
        fn MapViewOfFile(
            mapping: isize,
            desired_access: u32,
            offset_high: u32,
            offset_low: u32,
            num_bytes: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(base_addr: *const c_void) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    fn assert_all_addrs_zero() {
        assert_eq!(ADDR_COND_ATTR_ID.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_TEXT_LOOKUP_ORIG.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_VIS_CHECK_ORIG.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_HAS_INPUT_ACTION.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_CYCLE_VIEW_MODE.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_ENFORCE_FP.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_HOOD_CAM_ORIG.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_FOLLOW_VEHICLE_PTR.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_FP_ATTACH_ORIG.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_FP_HEAD_POS.load(Ordering::Acquire), 0);
        assert_eq!(ADDR_FP_PITCH_OFFSET.load(Ordering::Acquire), 0);
    }

    /// The build's own table.
    fn build() -> FirstPerson {
        larp_game::hooks::hooks(crate::hooks::RETAIL_BUILD)
            .and_then(|h| h.first_person)
            .expect("the build's entry")
    }

    /// The seven places of the title's code the port changes, and the bytes there.
    fn sites() -> [(usize, Vec<u8>); 7] {
        let fp = build();
        let function = |f: Function| (f.rva, f.entry.to_vec());
        let call = |c: FirstPersonCall| (c.rva, c.bytes.to_vec());
        [
            function(fp.text_lookup),
            function(fp.vis_check),
            call(fp.input_call),
            call(fp.cycle_call),
            call(fp.enforce_call),
            function(fp.is_hood_cam),
            function(fp.attach_pos),
        ]
    }

    /// Address space for every offset of the build's table. None of it is
    /// memory but the pages of [`Image::with`]: a read or a write anywhere
    /// else ends the process.
    struct Image(usize);

    impl Image {
        const SIZE: usize = 0x0C00_0000;

        fn empty() -> Self {
            // SAFETY: address space of the test's own.
            let at = unsafe { VirtualAlloc(std::ptr::null_mut(), Self::SIZE, MEM_RESERVE, PAGE_NOACCESS) };
            assert!(!at.is_null());
            Self(at as usize)
        }

        /// With these bytes at these places, and read-only code around them.
        fn with(sites: &[(usize, Vec<u8>)]) -> Self {
            let image = Self::empty();
            let page = |rva: usize| ((image.0 + rva) & !(PAGE_SIZE - 1)) as *mut c_void;
            // SAFETY: pages of the reservation above, each site within two of them.
            unsafe {
                for (rva, bytes) in sites {
                    assert!(!VirtualAlloc(page(*rva), 2 * PAGE_SIZE, MEM_COMMIT, PAGE_READWRITE).is_null());
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), (image.0 + rva) as *mut u8, bytes.len());
                }
                for (rva, _) in sites {
                    let mut old = 0u32;
                    assert_ne!(VirtualProtect(page(*rva), 2 * PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);
                }
            }
            image
        }

        /// The bytes at the port's places now.
        fn now(&self) -> Vec<Vec<u8>> {
            // SAFETY: committed by `with`.
            let read = |(rva, bytes): (usize, Vec<u8>)| unsafe {
                std::slice::from_raw_parts((self.0 + rva) as *const u8, bytes.len()).to_vec()
            };
            sites().into_iter().map(read).collect()
        }
    }

    impl Drop for Image {
        fn drop(&mut self) {
            // SAFETY: the reservation, whole.
            unsafe { VirtualFree(self.0 as *mut c_void, 0, MEM_RELEASE) };
        }
    }

    /// Runs `body` in a test process of its own with `LARP_FP_PORT` as given.
    fn alone_with(test: &str, port: Option<&str>, body: fn()) {
        const ALONE: &str = "TEST_FP_PORT_INSTALL_CHILD";
        if std::env::var_os(ALONE).is_some() {
            body();
            return;
        }
        let name = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", &name, "--test-threads=1", "--nocapture"]).env(ALONE, "1");
        match port {
            Some(word) => child.env("LARP_FP_PORT", word),
            None => child.env_remove("LARP_FP_PORT"),
        };
        let child = child.output().unwrap();
        let out = String::from_utf8_lossy(&child.stdout);
        let err = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && out.contains("1 passed;"), "{port:?}\n{out}\n{err}");
    }

    /// Only the word `1` places the port. Unset, off, or anything else, no
    /// detour is placed, no address is kept and no byte of the title is read.
    #[test]
    fn unless_asked_for_nothing_is_placed_and_nothing_of_the_title_is_read() {
        for port in [None, Some(""), Some("0"), Some("off"), Some("on"), Some("true"), Some("2")] {
            alone_with("unless_asked_for_nothing_is_placed_and_nothing_of_the_title_is_read", port, || {
                // No memory at any offset of the table: a look at it ends this process.
                let nowhere = Image::empty();
                install(crate::hooks::RETAIL_BUILD, nowhere.0);
                assert_all_addrs_zero();
                // The view-state step of every update records nothing for the port.
                // SAFETY: not read while no toggle check is hooked, which this asks.
                unsafe {
                    larp_hle::firstperson::note_toggle_check(nowhere.0 as *const u8, &build().view_state_layout);
                }
                assert!(!larp_hle::firstperson::take_leavable_view());

                // And where the title's code is, it stays as it is.
                let image = Image::with(&sites());
                install(crate::hooks::RETAIL_BUILD, image.0);
                assert_eq!(image.now(), sites().map(|(_, bytes)| bytes));
                assert_all_addrs_zero();
            });
        }
    }

    /// Asked for, the port takes all its places, and none of them where one
    /// byte at any is not the build's.
    #[test]
    fn asked_for_the_port_takes_all_its_places_or_none() {
        alone_with("asked_for_the_port_takes_all_its_places_or_none", Some("1"), || {
            for other in 0..sites().len() {
                let mut theirs = sites();
                *theirs[other].1.last_mut().unwrap() ^= 0x10;
                let image = Image::with(&theirs);
                install(crate::hooks::RETAIL_BUILD, image.0);
                assert_eq!(image.now(), theirs.map(|(_, bytes)| bytes), "place {other}");
                assert_all_addrs_zero();
            }

            let image = Image::with(&sites());
            install(crate::hooks::RETAIL_BUILD, image.0);
            for (now, (rva, before)) in image.now().iter().zip(sites()) {
                assert_ne!(*now, before, "{rva:#x}");
            }
            for original in [&ADDR_TEXT_LOOKUP_ORIG, &ADDR_VIS_CHECK_ORIG, &ADDR_HOOD_CAM_ORIG, &ADDR_FP_ATTACH_ORIG] {
                assert_ne!(original.load(Ordering::Acquire), 0);
            }
            assert_eq!(ADDR_ENFORCE_FP.load(Ordering::Acquire), image.0 + build().enforce_restrictions);
            reset_runtime_state();
        });
    }

    /// Another part of ours words other rows through the same lookup and is placed
    /// first. Both answer, the title before either; and an install that fails
    /// leaves the other's detour as it was.
    #[test]
    fn a_detour_of_ours_at_the_text_lookup_stays_behind_the_ports() {
        type Lookup = unsafe extern "system" fn(*const u8, u32, usize, usize) -> *const u8;
        static EARLIER: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn earlier(this: *const u8, hash: u32, a3: usize, a4: usize) -> *const u8 {
            // SAFETY: the title's lookup, as the detour kept it.
            let own = unsafe {
                std::mem::transmute::<usize, Lookup>(EARLIER.load(Ordering::Acquire))(this, hash, a3, a4)
            };
            if own.is_null() && hash == 9 { 0x99 as *const u8 } else { own }
        }
        alone_with("a_detour_of_ours_at_the_text_lookup_stays_behind_the_ports", Some("1"), || {
            // The lookup's four pushes, the pops, and an answer of 0x77 for the key 7 alone.
            const REST: [u8; 18] = [
                0x41, 0x5C, 0x41, 0x5D, 0x41, 0x5E, 0x41, 0x5F, 0x31, 0xC0, 0x83, 0xFA, 7, 0x75, 2, 0xB0, 0x77, 0xC3,
            ];
            let ours = TEXT_TABLE[0].hash;
            for fails in [true, false] {
                let mut code = sites();
                code[0].1.extend(REST);
                if fails {
                    *code[6].1.last_mut().unwrap() ^= 0x10;
                }
                let image = Image::with(&code);
                let lookup = image.0 + code[0].0;
                // SAFETY: the test's own code, which nothing runs meanwhile.
                unsafe {
                    detour(lookup, &code[0].1[..6], &[], earlier as *const () as usize, &EARLIER).unwrap();
                }
                let before = image.now();
                install(crate::hooks::RETAIL_BUILD, image.0);
                // SAFETY: the detoured lookup, which reads none of its arguments but the key.
                let ask = |key| unsafe {
                    std::mem::transmute::<usize, Lookup>(lookup)(std::ptr::null(), key, 0, 0) as usize
                };
                if fails {
                    assert_eq!(image.now(), before);
                    assert_all_addrs_zero();
                } else {
                    assert!(image.now().iter().zip(&before).all(|(now, before)| now != before));
                }
                assert_eq!(ask(7), 0x77, "the title's own answer");
                assert_eq!(ask(9), 0x99, "the earlier detour's");
                assert_eq!(ask(1), 0, "nobody's");
                assert_eq!(ask(ours) != 0, !fails, "the port's");
                reset_runtime_state();
            }
        });
    }

    /// What cannot be taken out again still finds the title's functions.
    #[test]
    fn a_hook_that_stays_after_a_failed_install_keeps_the_titles_functions() {
        alone_with("a_hook_that_stays_after_a_failed_install_keeps_the_titles_functions", None, || {
            let fp = build();
            ADDR_TEXT_LOOKUP_ORIG.store(5, Ordering::Release);
            after_rollback(false, &fp, 0x1000);
            assert_eq!(ADDR_TEXT_LOOKUP_ORIG.load(Ordering::Acquire), 5);
            assert_eq!(ADDR_ENFORCE_FP.load(Ordering::Acquire), 0x1000 + fp.enforce_restrictions);
            assert_eq!(ADDR_HAS_INPUT_ACTION.load(Ordering::Acquire), 0x1000 + fp.has_input_action);
            after_rollback(true, &fp, 0x1000);
            assert_all_addrs_zero();
        });
    }

    #[test]
    fn install_rolls_back_earlier_patches_and_clears_addrs_on_late_failure() {
        const TEXT_ENTRY: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
        const VIS_ENTRY: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28];
        const INPUT_BYTES: [u8; 5] = [0xE8, 0x10, 0x00, 0x00, 0x00];
        const CYCLE_BYTES: [u8; 5] = [0xE8, 0x20, 0x00, 0x00, 0x00];
        const ENFORCE_BYTES: [u8; 5] = [0xE8, 0x30, 0x00, 0x00, 0x00];
        const HOOD_ENTRY: &[u8] = &[0x80, 0xB9, 0xDC, 0x00, 0x00, 0x00, 0x01];
        const ATTACH_ENTRY: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0xC5, 0xF8, 0x57, 0xC0];

        // SAFETY: Maps a read-only section view for hook 7 (`attach_pos`) so `VirtualProtect`
        // fails deterministically after hooks 1..=6 succeed on an RX page below it.
        unsafe {
            reset_runtime_state();

            let mapping = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                PAGE_SIZE as u32,
                std::ptr::null(),
            );
            assert_ne!(mapping, 0);

            let rw = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, PAGE_SIZE);
            assert!(!rw.is_null());
            std::ptr::copy_nonoverlapping(
                ATTACH_ENTRY.as_ptr(),
                rw.cast::<u8>(),
                ATTACH_ENTRY.len(),
            );
            assert_ne!(UnmapViewOfFile(rw), 0);

            let ro = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, PAGE_SIZE);
            assert!(!ro.is_null());
            let ro_addr = ro as usize;

            // Allocate the RX page for hooks 1..=6 at a lower virtual address so `ro_addr - base`
            // is a valid positive RVA without wrapping.
            let mut region = std::ptr::null_mut();
            let mut candidate =
                (ro_addr & !(ALLOC_GRANULARITY - 1)).saturating_sub(ALLOC_GRANULARITY);
            while candidate >= ALLOC_GRANULARITY {
                let ptr = VirtualAlloc(
                    candidate as *mut c_void,
                    PAGE_SIZE,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                );
                if !ptr.is_null() {
                    region = ptr;
                    break;
                }
                candidate = candidate.saturating_sub(ALLOC_GRANULARITY);
            }
            assert!(!region.is_null());
            let base = region as usize;
            assert!(ro_addr > base);

            let rva_text = 0x000usize;
            let rva_vis = 0x040usize;
            let rva_input = 0x080usize;
            let rva_cycle = 0x0C0usize;
            let rva_enforce = 0x100usize;
            let rva_hood = 0x140usize;
            let rva_attach = ro_addr - base;

            std::ptr::copy_nonoverlapping(
                TEXT_ENTRY.as_ptr(),
                (base + rva_text) as *mut u8,
                TEXT_ENTRY.len(),
            );
            std::ptr::copy_nonoverlapping(
                VIS_ENTRY.as_ptr(),
                (base + rva_vis) as *mut u8,
                VIS_ENTRY.len(),
            );
            std::ptr::copy_nonoverlapping(
                INPUT_BYTES.as_ptr(),
                (base + rva_input) as *mut u8,
                INPUT_BYTES.len(),
            );
            std::ptr::copy_nonoverlapping(
                CYCLE_BYTES.as_ptr(),
                (base + rva_cycle) as *mut u8,
                CYCLE_BYTES.len(),
            );
            std::ptr::copy_nonoverlapping(
                ENFORCE_BYTES.as_ptr(),
                (base + rva_enforce) as *mut u8,
                ENFORCE_BYTES.len(),
            );
            std::ptr::copy_nonoverlapping(
                HOOD_ENTRY.as_ptr(),
                (base + rva_hood) as *mut u8,
                HOOD_ENTRY.len(),
            );

            let mut old_prot = 0u32;
            assert_ne!(
                VirtualProtect(region, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old_prot),
                0
            );

            let fp = FirstPerson {
                view_state_pre_toggle_call: 0,
                view_state_pre_toggle_target: 0,
                register_prompt_call: 0,
                register_prompt_target: 0,
                native_prompt_allow_patch: 0,
                cam_postfx_start_call: 0,
                cam_postfx_start_target: 0,
                prompt_mgr: 0,
                prompt_fired: 0,
                dominant_director: 0,
                text_lookup: Function {
                    rva: rva_text,
                    entry: TEXT_ENTRY,
                    rip_relative: &[],
                },
                vis_check: Function {
                    rva: rva_vis,
                    entry: VIS_ENTRY,
                    rip_relative: &[],
                },
                cond_attr_id_at: 0x200,
                input_call: FirstPersonCall {
                    rva: rva_input,
                    bytes: INPUT_BYTES,
                },
                has_input_action: 0x300,
                cycle_call: FirstPersonCall {
                    rva: rva_cycle,
                    bytes: CYCLE_BYTES,
                },
                cycle_view_mode: 0x400,
                enforce_call: FirstPersonCall {
                    rva: rva_enforce,
                    bytes: ENFORCE_BYTES,
                },
                enforce_restrictions: 0x500,
                set_view_mode: 0x600,
                gameplay_director: 0x700,
                get_pref_dist: 0,
                apply_dist_mode: 0,
                update_presets: 0,
                view_state_layout: larp_game::hooks::ViewStateLayout {
                    suppress_owner_at: 0,
                    suppress_flag_ptr_at: 0,
                    mode_at: 0,
                    override_target_at: 0,
                    suppress_frame_at: 0,
                    suspended_fp_at: 0,
                    override_active_at: 0,
                    pref_tp_at: 0,
                    ped_forbids_fp_at: 0,
                    user_toggled_at: 0,
                    use_pref_dist_at: 0,
                    director_override_at: 0,
                },
                follow_vehicle_ptr_at: 0x800,
                is_hood_cam: Function {
                    rva: rva_hood,
                    entry: HOOD_ENTRY,
                    rip_relative: &[],
                },
                attach_pos: Function {
                    rva: rva_attach,
                    entry: ATTACH_ENTRY,
                    rip_relative: &[],
                },
                head_pos: 0x900,
                pitch_offset: 0xA00,
            };

            let err = install_with(&fp, base)
                .expect_err("attach_pos in FILE_MAP_READ view must fail VirtualProtect");
            assert!(
                matches!(err, DetourError::Protect(addr) if addr == ro_addr),
                "unexpected error: {err:?}"
            );

            // All 6 preceding patches must have been rolled back to their exact original bytes.
            assert_eq!(
                std::slice::from_raw_parts((base + rva_text) as *const u8, TEXT_ENTRY.len()),
                TEXT_ENTRY
            );
            assert_eq!(
                std::slice::from_raw_parts((base + rva_vis) as *const u8, VIS_ENTRY.len()),
                VIS_ENTRY
            );
            assert_eq!(
                std::slice::from_raw_parts((base + rva_input) as *const u8, INPUT_BYTES.len()),
                INPUT_BYTES
            );
            assert_eq!(
                std::slice::from_raw_parts((base + rva_cycle) as *const u8, CYCLE_BYTES.len()),
                CYCLE_BYTES
            );
            assert_eq!(
                std::slice::from_raw_parts((base + rva_enforce) as *const u8, ENFORCE_BYTES.len()),
                ENFORCE_BYTES
            );
            assert_eq!(
                std::slice::from_raw_parts((base + rva_hood) as *const u8, HOOD_ENTRY.len()),
                HOOD_ENTRY
            );
            assert_eq!(
                std::slice::from_raw_parts(ro.cast::<u8>(), ATTACH_ENTRY.len()),
                ATTACH_ENTRY
            );

            assert_all_addrs_zero();
            reset_runtime_state();
            assert_ne!(VirtualFree(region, 0, MEM_RELEASE), 0);
            assert_ne!(UnmapViewOfFile(ro), 0);
            assert_ne!(CloseHandle(mapping), 0);
        }
    }
}
