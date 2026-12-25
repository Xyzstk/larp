//! The keyboard and the mouse's buttons by action in the title's own input
//! mapper (`crate::nativekbm`).
//!
//! - The default table is data (`keymap_default.tsv`, described in
//!   docs/key-tables.md): per binding a group, an id (`INPUT_JUMP`;
//!   `INPUT_MOVE_UD:UP`: the key pushes the stick up; `0x1234ABCD`: an action
//!   without a known name), two keys, its pad source, the contexts it is on
//!   in, and its routes.
//! - The player's file (`keymappings.xml`, `LARP_KEYMAP_FILE`) holds only the
//!   bindings that differ.
//! - Each key of a binding is a named source of ours, mapped with the
//!   sequences the title's own pad mapping of the action uses (hold, double
//!   press); the menus part puts them in after each compile of the title's
//!   control data ([`plan_with_reel`]). A stick direction gets the flags that
//!   make the key give what the stick gives with the title's present invert
//!   and southpaw settings.
//! - The title only lets an action be on where its context allows it. Where
//!   one key still needs different places, the table has routes ([`Routes`]):
//!   by context, by the player's state, by the prompt on screen. Esc has a
//!   rule of its own: a "back" in the menus, the pause elsewhere, sent there
//!   as [`KEY_ESC_GAME`].
//!
//! Two states are kept apart: the table the player edits ([`bindings`],
//! [`set_key`]...), and what the mapper has ([`Live`]). An edit reaches the
//! second with [`apply`], once the mapper has compiled it; until then every
//! key goes where it went before.

mod conflicts;
mod file;
mod plan;
mod prompts;
mod routes;
mod table;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

pub use conflicts::Conflict;
pub(crate) use plan::{Plan, reel_aliases_exclusive};
pub(crate) use prompts::{fishing_prompt_live, fishing_prompt_tick, note_fishing_prompt, prompt_world_tick};
pub(crate) use routes::Routes;
pub(crate) use table::{KEY_ESC_GAME, KEY_ESCAPE};
pub use table::{Binding, Dir, Route, StateRoute, parse_key};

use file::Entry;
use table::{DEFAULT_TSV, MOUSE_END, MOUSE_FIRST, is_bindable, name_of, parse_default};

/// A set of bindings with everything worked out from it: never changed, so
/// that whoever reads it sees one state.
pub(crate) struct Live {
    pub bindings: Vec<Binding>,
    pub routes: Routes,
    analog: Vec<AnalogTrigger>,
    /// The actions Esc is a "back" of.
    esc: Vec<u32>,
}

impl Live {
    fn of(bindings: Vec<Binding>) -> Self {
        let routes = Routes::of(&bindings);
        let analog = analog_triggers(&bindings);
        let esc = esc_cancel_actions_of(&bindings, &routes);
        Self { bindings, routes, analog, esc }
    }

    /// The trigger actions the button reaches as a value with the contexts
    /// `on`; none: it goes as a key.
    pub(crate) fn analog_trigger_actions(&self, param: u32, on: &[u32]) -> impl Iterator<Item = u32> {
        analog_actions_of(&self.analog, param, on)
    }

    fn same_keys(&self, bindings: &[Binding]) -> bool {
        self.bindings.iter().map(|b| (&b.id, b.keys)).eq(bindings.iter().map(|b| (&b.id, b.keys)))
    }
}

/// The table as the player has it, maybe with edits the mapper has not.
struct Table {
    bindings: Vec<Binding>,
    by_id: HashMap<String, usize>,
    path: Option<PathBuf>,
    /// Entries of the player's file this version cannot use: written back.
    kept: Vec<Entry>,
}

static TABLE: LazyLock<Mutex<Table>> = LazyLock::new(|| Mutex::new(load()));
/// What the mapper has; before the first compile, the table as loaded.
static LIVE: LazyLock<Mutex<Arc<Live>>> =
    LazyLock::new(|| Mutex::new(Arc::new(Live::of(table().bindings.clone()))));
/// Our mappings went into the mapper at least once.
static INJECTED: AtomicBool = AtomicBool::new(false);
/// A compile is asked for, done at the start of the mapper's next update.
static RECOMPILE: AtomicBool = AtomicBool::new(false);
/// Counts the times other keys went into the mapper.
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn table() -> MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The bindings and routes the mapper has.
pub(crate) fn in_mapper() -> Arc<Live> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The native mode was asked for, so its key table counts.
pub fn requested() -> bool {
    crate::nativekbm::asked()
}

/// The keys go to the title's mapper by action now: the device is attached
/// and our mappings are in.
pub(crate) fn live() -> bool {
    INJECTED.load(Ordering::Relaxed) && crate::nativekbm::on() && crate::input_state::keyboard_attached()
}

/// The virtual pad presses nothing for the keyboard.
pub(crate) fn pad_keys_off() -> bool {
    live()
}

/// Reads the table and the player's file: before the title runs, so that no
/// thread of it waits for the disk.
pub(crate) fn read_files() {
    let live = in_mapper();
    let left_out = live.routes.left_out();
    if left_out != 0 {
        tracing::warn!(left_out, "key mappings: too many keys with two uses, some of them do both everywhere");
    }
}

pub(crate) fn note_injected() {
    INJECTED.store(true, Ordering::Relaxed);
}

/// Asks for a compile whatever the keys are (the reel's aliases failed their
/// check: the plain bindings go back in).
pub(crate) fn queue_stock_recompile() {
    RECOMPILE.store(true, Ordering::Release);
}

/// Takes the wish for a compile, at the start of the mapper's update.
pub(crate) fn take_recompile() -> bool {
    RECOMPILE.swap(false, Ordering::AcqRel)
}

/// A compile is asked for and not done yet.
pub(crate) fn recompile_asked() -> bool {
    RECOMPILE.load(Ordering::Acquire)
}

/// The keys of `plan` are in the mapper: called once its mappings were found
/// there, so that a compile that stopped early changes nothing here. True
/// when they differ from the ones before.
pub(crate) fn note_in_mapper(plan: &Plan) -> bool {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if Arc::ptr_eq(&live, &plan.made_from) || live.same_keys(&plan.made_from.bindings) {
        return false;
    }
    *live = plan.made_from.clone();
    drop(live);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    true
}

/// Changes when other keys went into the mapper, not when the table is
/// edited: who keeps something made from [`in_mapper`] makes it again then.
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Where a press goes.
// ---------------------------------------------------------------------------

/// The parameter a press of `key` goes to the mapper as, with the contexts
/// `on` ([`Routes::param`]).
pub(crate) fn press_param(key: u32, on: &[u32]) -> u32 {
    let live = in_mapper();
    if !live.routes.has(key) {
        return key;
    }
    let shown = prompts::on_screen(&live.routes, live.routes.aliases_of(key).filter_map(|(_, r)| r.prompt), on);
    live.routes.param(key, on, &shown, crate::input_state::player_bits())
}

fn contexts_on() -> Arc<[u32]> {
    crate::inputcontexts::active_contexts().unwrap_or_default()
}

/// The alias of `action`'s route by prompt while its prompt is on screen:
/// the key that does the action now, for its icon.
pub(crate) fn prompt_alias_on_screen(action: u32) -> Option<u32> {
    let live = in_mapper();
    let alias = live.routes.prompt_alias(action)?;
    (!prompts::on_screen(&live.routes, std::iter::once(action), &contexts_on()).is_empty()).then_some(alias)
}

/// The action has a route by prompt.
pub(crate) fn prompt_watched(action: u32) -> bool {
    in_mapper().routes.rule(action).is_some()
}

/// The title built a prompt of `action` with this text, by its owner
/// (widget, world prompt; 0: not known).
pub(crate) fn note_prompt_from(action: u32, text: &str, owner: (usize, usize)) {
    prompts::note(&in_mapper().routes, action, text, owner);
}

/// The key an alias stands for.
pub(crate) fn alias_key(param: u32) -> Option<u32> {
    in_mapper().routes.alias_key(param)
}

/// A pad trigger's action the minigames' scripts read as a value, on a key.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AnalogTrigger {
    key: u32,
    action: u32,
    /// The minigames it is on in.
    contexts: Vec<u32>,
}

/// The rows whose key goes as a trigger's partial pressure in a minigame.
/// Only the scripts' pad mirror and the minigames' own actions: the title's
/// other actions on a trigger are read as pressed or not even there, and a
/// falling value would keep them pressed after the release.
fn analog_triggers(bindings: &[Binding]) -> Vec<AnalogTrigger> {
    bindings
        .iter()
        .filter(|b| b.action.starts_with("INPUT_SCRIPT_") || b.action.starts_with("INPUT_MINIGAME_"))
        .filter(|b| matches!(b.pad.split('/').next(), Some("PAD_L2" | "PAD_R2")))
        .flat_map(|b| {
            let contexts: Vec<u32> =
                b.own_contexts.iter().copied().filter(|&c| crate::inputrules::is_minigame(c)).collect();
            b.keys.iter().flatten().map(move |&key| AnalogTrigger { key, action: b.action_hash, contexts: contexts.clone() })
        })
        .filter(|t| !t.contexts.is_empty())
        .collect()
}

fn analog_actions_of(rows: &[AnalogTrigger], param: u32, on: &[u32]) -> impl Iterator<Item = u32> {
    rows.iter().filter(move |t| t.key == param && t.contexts.iter().any(|c| on.contains(c))).map(|t| t.action)
}

/// A script's pad mirror (`INPUT_SCRIPT_*`): on Esc it is a "back" only in a
/// minigame's context (`crate::inputrules::esc_route`).
pub(crate) fn script_pad_action(action: u32) -> bool {
    in_mapper().bindings.iter().any(|b| b.action_hash == action && b.action.starts_with("INPUT_SCRIPT_"))
}

/// The actions Esc is a "back" of: a binding with Esc that does not reach
/// the mapper as the pause's.
pub(crate) fn esc_cancel_actions() -> Vec<u32> {
    in_mapper().esc.clone()
}

fn esc_cancel_actions_of(bindings: &[Binding], routes: &Routes) -> Vec<u32> {
    let mut out: Vec<u32> = bindings
        .iter()
        .filter(|b| b.keys.contains(&Some(KEY_ESCAPE)) && routes.slot_param(b, KEY_ESCAPE) == KEY_ESCAPE)
        .map(|b| b.action_hash)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// The table, for the key page.
// ---------------------------------------------------------------------------

fn load() -> Table {
    let (bindings, bad) = parse_default(DEFAULT_TSV);
    if let Some(first) = bad.first() {
        tracing::warn!(count = bad.len(), first, "key mappings: lines of the default table not used");
    }
    let by_id = bindings.iter().enumerate().map(|(i, b)| (b.id.clone(), i)).collect();
    let mut t = Table { bindings, by_id, path: None, kept: Vec::new() };
    // The player's file counts only for the mode that uses it.
    if requested() {
        t.path = file::user_path();
        read_user(&mut t);
    }
    t
}

fn read_user(t: &mut Table) {
    let Some(path) = t.path.clone() else { return };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(%error, "key mappings: keymappings.xml cannot be read (it must be UTF-8), the default keys are used and it stays as it is");
            // Not ours to overwrite either (another encoding, no right to
            // read it): a save goes nowhere until it is mended.
            t.path = None;
            return;
        }
    };
    match file::parse_user(text.trim_start_matches('\u{feff}')) {
        Ok(entries) => {
            let (used, kept) = file::apply_user(&mut t.bindings, &t.by_id, entries);
            if !kept.is_empty() {
                let ids: Vec<&str> = kept.iter().map(|(id, _)| id.as_str()).collect();
                tracing::warn!(
                    entries = %ids.join(", "),
                    "key mappings: keymappings.xml has entries with an action or key this version does not know; they keep their default keys and stay in the file"
                );
            }
            tracing::info!(changed = used, "key mappings: read from keymappings.xml");
            t.kept = kept;
        }
        Err(why) => {
            tracing::warn!(why, "key mappings: keymappings.xml is not in the expected form, the default keys are used");
            // Not ours to overwrite: a save goes nowhere until it is mended.
            t.path = None;
        }
    }
}

/// The bindings with the player's edits, in the table's order.
pub fn bindings() -> Vec<Binding> {
    table().bindings.clone()
}

/// The bindings with the keys the mapper has: what the prompts show.
pub(crate) fn bindings_in_mapper() -> Vec<Binding> {
    in_mapper().bindings.clone()
}

/// The key's name for files, pages and logs (`KEY_SPACE`, `MOUSE_LEFT`).
pub fn key_name(param: u32) -> String {
    in_mapper().routes.name(param)
}

/// The keys a binding can take.
pub fn bindable_keys() -> Vec<(u32, String)> {
    (0u32..0x100)
        .chain(MOUSE_FIRST..MOUSE_END)
        .filter(|&p| is_bindable(p))
        .filter_map(|p| crate::inputnames::first_name(p).map(|n| (p, n.to_owned())))
        .collect()
}

/// Backspace and Delete are the key page's own "default" and "clear" keys: a
/// binding has them only where the table does.
pub fn reserved_key(k: u32) -> bool {
    matches!(k, 0x08 | 0x2e)
}

/// F9 and F10 show the layer's own panels in every mode of the input, so an
/// action on one of them would run together with that.
pub fn layer_key(k: u32) -> bool {
    matches!(k, 0x78 | 0x79)
}

fn check_edit(b: &Binding, slot: usize, key: Option<u32>) -> Result<(), String> {
    if slot > 1 {
        return Err(format!("slot {slot}: 0 or 1"));
    }
    match key {
        Some(k) if !is_bindable(k) => Err(format!("{k:#x} is not a key or a mouse button")),
        Some(k) if layer_key(k) => Err(format!("{} opens a panel of larp's own", name_of(k))),
        Some(k) if reserved_key(k) && b.defaults[slot] != Some(k) => {
            Err(format!("{} is a key of the key page itself", name_of(k)))
        }
        _ => Ok(()),
    }
}

/// Puts `key` (`None`: none) in `slot` (0 or 1) of binding `id`. Takes
/// effect with [`apply`]; kept with [`save`].
pub fn set_key(id: &str, slot: usize, key: Option<u32>) -> Result<(), String> {
    let mut t = table();
    let i = *t.by_id.get(id).ok_or_else(|| format!("no binding {id}"))?;
    check_edit(&t.bindings[i], slot, key)?;
    t.bindings[i].keys[slot] = key;
    Ok(())
}

/// Back to the table's keys for `id`.
pub fn reset(id: &str) -> Result<(), String> {
    let mut t = table();
    let i = *t.by_id.get(id).ok_or_else(|| format!("no binding {id}"))?;
    t.bindings[i].keys = t.bindings[i].defaults;
    Ok(())
}

/// Every binding back to the table's keys.
pub fn reset_all() {
    for b in &mut table().bindings {
        b.keys = b.defaults;
    }
}

/// Keys on two bindings of different actions that the title has on together.
pub fn conflicts() -> Vec<Conflict> {
    conflicts_with(&[])
}

/// [`conflicts`] with these bindings' keys put in; nothing changes.
pub fn conflicts_with(edits: &[(&str, [Option<u32>; 2])]) -> Vec<Conflict> {
    let mut all = bindings();
    for b in &mut all {
        if let Some((_, keys)) = edits.iter().find(|(id, _)| *id == b.id) {
            b.keys = *keys;
        }
    }
    conflicts::conflicts_of(&all, &Routes::of(&all))
}

/// Writes the player's file: only what differs, and what was in it that
/// this version does not know.
pub fn save() -> Result<PathBuf, String> {
    let t = table();
    let path = t.path.clone().ok_or("not saved: there is no place for keymappings.xml, or the one there could not be read")?;
    let text = file::render_user(&t.bindings, &t.kept);
    drop(t);
    let tmp = path.with_extension("xml.new");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Asks for the compile that puts the edited keys into the mapper, at the
/// start of its next update. No compile when it has them already: one
/// builds every binding of the title again. `false`: the mode is not on.
pub fn apply() -> bool {
    if !crate::nativekbm::on() {
        return false;
    }
    if !in_mapper().same_keys(&table().bindings) {
        RECOMPILE.store(true, Ordering::Release);
    }
    true
}

/// What goes into the mapper for the table as it is now.
pub(crate) fn plan_with_reel(
    sequences: &dyn Fn(u32) -> Vec<u32>,
    stick: &dyn Fn(u32, u32) -> Option<u8>,
    native_reel: bool,
) -> Plan {
    plan::plan_of(Arc::new(Live::of(bindings())), sequences, stick, native_reel)
}
