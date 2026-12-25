//! The prompts on the screen, as far as the routes by prompt need them: when
//! the title built each watched one, and whether it is still there.
//!
//! The title builds most prompts many times a second while they are shown,
//! so a fresh build is enough. Some it builds once and keeps: those rules
//! follow the prompt's own signal (`@shown`) or a context (`@ctx=`).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard};

use super::routes::Routes;
use crate::namehash::joaat;

/// A prompt built this recently is on screen: the title builds a shown one
/// 11 to 29 times a second.
pub(super) const PROMPT_WINDOW_US: u64 = 250_000;
/// The longest window a rule or `LARP_PROMPT_ROUTE_MS` may ask for.
const WINDOW_MAX_MS: u64 = 60_000;

/// How long a prompt counts as on screen after its last build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Lasts {
    /// This many microseconds; `None`: the common window.
    Window(Option<u64>),
    /// While one of these contexts is on, once built since it came on.
    Contexts(Vec<u32>),
    /// While its own signal, or else the contexts it was built in, stay on.
    Shown,
}

/// A rule of column 16, without its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PromptRule {
    /// The prompt's text must hold one of these, split by `|`; empty: any.
    pub marker: String,
    pub lasts: Lasts,
}

impl PromptRule {
    /// The rule lasts as long as its interaction, not a fixed time.
    pub(crate) fn lasts(&self) -> bool {
        !matches!(self.lasts, Lasts::Window(_))
    }

    fn window(&self) -> u64 {
        match self.lasts {
            Lasts::Window(Some(us)) => us,
            _ => *COMMON_WINDOW,
        }
    }
}

/// `MARKER`, `MARKER@MS`, `MARKER@ctx=HASH[,HASH]` or `MARKER@shown`.
pub(super) fn parse_prompt_rule(rule: &str) -> PromptRule {
    let (marker, tail) = rule.split_once('@').unwrap_or((rule, ""));
    let tail = tail.trim();
    let lasts = if tail.eq_ignore_ascii_case("shown") {
        Lasts::Shown
    } else if let Some(list) = tail.strip_prefix("ctx=") {
        let contexts: Vec<u32> = list.split(',').filter_map(|h| u32::from_str_radix(h.trim(), 16).ok()).collect();
        if contexts.is_empty() { Lasts::Window(None) } else { Lasts::Contexts(contexts) }
    } else {
        Lasts::Window(tail.parse::<u64>().ok().map(|ms| ms.min(WINDOW_MAX_MS) * 1000))
    };
    PromptRule { marker: marker.trim().to_owned(), lasts }
}

/// `LARP_PROMPT_ROUTE_MS`: the common window.
static COMMON_WINDOW: LazyLock<u64> = LazyLock::new(|| {
    larp_core::switch::number::<u64>("LARP_PROMPT_ROUTE_MS").map_or(PROMPT_WINDOW_US, |ms| ms.min(WINDOW_MAX_MS) * 1000)
});

/// A prompt built `ago` µs ago counts as on screen: with contexts of its own
/// (`@ctx=`), while one of them is on (`on`) and the prompt was built since
/// it came on (`on_for(context)`: how long it has been on), whatever the
/// time (the title builds the lock-on's prompt once and keeps it); else
/// within `window`.
fn prompt_shown_with(ago: u64, window: u64, while_on: Option<&[u32]>, on: &[u32], on_for: &dyn Fn(u32) -> Option<u64>) -> bool {
    match while_on {
        Some(contexts) => contexts.iter().any(|&c| context_held(c, ago, on, on_for)),
        None => ago <= window,
    }
}

/// `c` is on and has been since `ago` µs (no break since the prompt's build).
fn context_held(c: u32, ago: u64, on: &[u32], on_for: &dyn Fn(u32) -> Option<u64>) -> bool {
    on.contains(&c) && on_for(c).is_some_and(|d| ago <= d)
}

/// The base contexts (a slot's own: on foot, in a vehicle) are left out of
/// a prompt's build contexts (`@shown`): they hold whatever is on screen.
const BASE_CONTEXTS: [u32; 2] = [joaat("OnFoot"), joaat("InVehicle")];
const _: () = assert!(BASE_CONTEXTS[0] == 0xf5a6_38b9 && BASE_CONTEXTS[1] == 0x579f_fac8);
/// Below this no address is an object of the title.
const LOWEST: usize = 0x1_0000;

/// The contexts a prompt was built in, the base ones left out (`@shown`).
fn build_contexts(steady: &[u32]) -> Vec<u32> {
    steady.iter().copied().filter(|c| !BASE_CONTEXTS.contains(c)).collect()
}

/// A `@shown` prompt built `ago` µs ago in the contexts `built_in` (base
/// ones left out) counts as on screen while ALL of them are still on without
/// a break since the build, whatever the time (the title builds a lock-on's
/// or an aim's prompt once and keeps it while that interaction lasts); off
/// at once when one goes off. Built with none but the base contexts: the
/// common window, as a plain rule.
fn shown_while_built(ago: u64, window: u64, built_in: &[u32], on: &[u32], on_for: &dyn Fn(u32) -> Option<u64>) -> bool {
    if built_in.is_empty() {
        return ago <= window;
    }
    built_in.iter().all(|&c| context_held(c, ago, on, on_for))
}

/// A world prompt: the title writes its frame count here every frame while
/// the prompt is on screen.
const WORLD_STAMP: usize = 0xc78;
/// Updates in a row the stamp may stand still before the prompt is gone.
const STAMP_STILL_GONE: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorldLife {
    at: usize,
    stamp: Option<u32>,
    still: u32,
}

impl WorldLife {
    const fn new(at: usize) -> Self {
        Self { at, stamp: None, still: 0 }
    }

    /// A read of the stamp at a mapper update (`None`: unreadable). `false`: the prompt is gone.
    fn observe(&mut self, stamp: Option<u32>) -> bool {
        match (stamp, self.stamp) {
            (None, _) => return false,
            (Some(s), Some(last)) if s == last => self.still += 1,
            (Some(s), _) => {
                self.stamp = Some(s);
                self.still = 0;
            }
        }
        self.still < STAMP_STILL_GONE
    }
}

/// A widget's prompt id and its live byte.
///
/// In 1.0.2.1, 0xb1e8d0 copies the prompt id before calling 0xb1ea80,
/// but sets the live byte only on return. 0x6fc300 clears that byte by id,
/// then 0x6faf10 invalidates the id. Check both on subsequent mapper ticks:
/// an unchanged id is normal, and a live slot can have a different occupant.
const WIDGET_ID: usize = 0x2ec;
const WIDGET_LIVE: usize = 0x2f2;

/// The mapper can run while the UI thread is still inside 0xb1ea80.
/// A build that never publishes its live byte must also retire.
const WIDGET_START_TICKS: u8 = 2;

fn widget_state(at: usize) -> Option<(u32, bool)> {
    let mut bytes = [0; WIDGET_LIVE - WIDGET_ID + 1];
    // SAFETY: read-only guarded copy of the widget fields, including after retirement.
    unsafe { crate::memcheck::read_bytes(at.checked_add(WIDGET_ID)?, &mut bytes) }.then(|| {
        let [a, b, c, d, _, _, live] = bytes;
        (u32::from_le_bytes([a, b, c, d]), live == 1)
    })
}

/// One owner per action. Only a new build can revive an ended prompt,
/// never a reused slot or another test of the same action elsewhere.
enum Signal {
    World(WorldLife),
    Widget { at: usize, id: u32, seen_live: bool, pending: u8 },
    Interaction,
}

#[derive(Default)]
struct PromptLives {
    active: HashMap<u32, Signal>,
    ended: HashSet<u32>,
}

/// What is known of a `@shown` prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Life {
    /// Its signal says it is on screen.
    On,
    /// Its signal stopped: gone.
    Gone,
    /// No signal of its own (the common window rules).
    Unknown,
}

impl PromptLives {
    fn built_widget(&mut self, action: u32, at: usize) {
        if let Some((id, seen_live)) = widget_state(at) {
            self.ended.remove(&action);
            self.active.insert(action, Signal::Widget { at, id, seen_live, pending: 0 });
        } else {
            self.active.remove(&action);
            self.ended.insert(action);
        }
    }

    /// A world stamp applies inside a minigame too. A plain text pass
    /// must not displace an object already tracking this action.
    fn built(&mut self, action: u32, world: usize, base_only: bool, option_now: bool) {
        self.ended.remove(&action);
        if world >= LOWEST {
            if matches!(self.active.get(&action), Some(Signal::World(w)) if w.at == world) {
                return;
            }
            self.active.insert(action, Signal::World(WorldLife::new(world)));
            return;
        }
        if matches!(self.active.get(&action), Some(Signal::World(_) | Signal::Widget { .. })) {
            return;
        }
        if base_only && option_now {
            self.active.insert(action, Signal::Interaction);
        } else {
            self.active.remove(&action);
        }
    }

    /// A mapper update: `stamp(at)` reads a world prompt's stamp, `option(action)` says whether the
    /// title tested the action's option in the last frames. A prompt whose signal stopped ends.
    fn tick(&mut self, stamp: impl Fn(usize) -> Option<u32>, option: impl Fn(u32) -> bool) {
        let ended = &mut self.ended;
        self.active.retain(|&action, signal| {
            let alive = match signal {
                Signal::World(w) => w.observe(stamp(w.at)),
                Signal::Widget { at, id, seen_live, pending } => match widget_state(*at) {
                    Some((current, true)) if current == *id => {
                        *seen_live = true;
                        true
                    }
                    Some((current, false)) if current == *id && !*seen_live && *pending < WIDGET_START_TICKS => {
                        *pending += 1;
                        true
                    }
                    _ => false,
                },
                Signal::Interaction => option(action),
            };
            if !alive {
                ended.insert(action);
            }
            alive
        });
    }

    /// The prompts that last while the title tests their option.
    fn interactions(&self) -> Vec<u32> {
        self.active.iter().filter(|(_, s)| matches!(s, Signal::Interaction)).map(|(&a, _)| a).collect()
    }

    fn life(&self, action: u32) -> Life {
        if self.ended.contains(&action) {
            Life::Gone
        } else if self.active.contains_key(&action) {
            Life::On
        } else {
            Life::Unknown
        }
    }
}

/// A `@shown` prompt: its own signal decides ([`Life`]); without one, [`shown_while_built`] (the
/// common window, or the contexts it was built in). Gone by its own signal: gone wherever it was
/// built; on by its signal with contexts of its build: while they stay on too.
fn shown_by_life(life: Life, ago: u64, window: u64, built_in: &[u32], on: &[u32], on_for: &dyn Fn(u32) -> Option<u64>) -> bool {
    match life {
        Life::On if built_in.is_empty() => true,
        Life::Gone => false,
        _ => shown_while_built(ago, window, built_in, on, on_for),
    }
}

/// A rule's marker is in the prompt's text: empty = any text; `A|B` = any of
/// them (the `PromptId=` rules: `CTX_AIM|CTX_GRIP|CTX_PROLO_AIM` all aim).
fn marker_matches(marker: &str, text: &str) -> bool {
    marker.is_empty() || marker.split('|').map(str::trim).any(|m| !m.is_empty() && text.contains(m))
}


/// How long a context has been on without a break, `None` when it is off.
type OnFor<'a> = &'a dyn Fn(u32) -> Option<u64>;

/// A watched prompt's last build.
struct Seen {
    at_us: u64,
    /// The contexts on then, the base ones left out.
    built_in: Vec<u32>,
}

#[derive(Default)]
pub(super) struct Screen {
    seen: HashMap<u32, Seen>,
    lives: PromptLives,
    /// The reel's prompt, apart: it moves no key.
    reel: PromptLives,
}

impl Screen {
    /// The title built `action`'s prompt with a text the rule wants.
    pub(super) fn built(&mut self, action: u32, built_in: Vec<u32>, now: u64) {
        self.seen.insert(action, Seen { at_us: now, built_in });
    }

    /// `action`'s prompt is on screen by its rule.
    pub(super) fn shows(&self, action: u32, rule: &PromptRule, now: u64, on: &[u32], on_for: OnFor) -> bool {
        let Some(seen) = self.seen.get(&action) else { return false };
        let ago = now.saturating_sub(seen.at_us);
        match &rule.lasts {
            Lasts::Shown => shown_by_life(self.lives.life(action), ago, rule.window(), &seen.built_in, on, on_for),
            Lasts::Contexts(c) => prompt_shown_with(ago, rule.window(), Some(c), on, on_for),
            Lasts::Window(_) => ago <= rule.window(),
        }
    }
}

static SCREEN: LazyLock<Mutex<Screen>> = LazyLock::new(|| Mutex::new(Screen::default()));

fn screen() -> MutexGuard<'static, Screen> {
    SCREEN.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_us() -> u64 {
    static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
    u64::try_from(START.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// The frames an interaction option the title tests every frame may go
/// untested and still count as on screen.
const OPTION_FRAMES: u64 = 3;

fn option_now(action: u32) -> bool {
    crate::nativekbm::ui::option_tested_within(action, OPTION_FRAMES)
}

/// The title built a prompt of `action` with `text`, in `widget` or in the
/// world prompt `world` (0: neither is known).
pub(super) fn note(routes: &Routes, action: u32, text: &str, (widget, world): (usize, usize)) {
    let Some(rule) = routes.rule(action).filter(|r| marker_matches(&r.marker, text)) else { return };
    let mut built_in = Vec::new();
    if rule.lasts == Lasts::Shown {
        built_in = build_contexts(&crate::inputcontexts::steady_contexts().unwrap_or_default());
        let base_only = built_in.is_empty();
        // Asked before our lock: the other part has one of its own.
        let option = widget < LOWEST && world < LOWEST && base_only && option_now(action);
        let mut screen = screen();
        if widget >= LOWEST {
            screen.lives.built_widget(action, widget);
        } else {
            screen.lives.built(action, world, base_only, option);
        }
    }
    screen().built(action, built_in, now_us());
}

/// The title built the reel's own prompt.
pub(crate) fn note_fishing_prompt(widget: usize, world: usize) {
    let mut screen = screen();
    if widget >= LOWEST {
        screen.reel.built_widget(crate::fishing_mouse::X, widget);
    } else {
        screen.reel.built(crate::fishing_mouse::X, world, false, false);
    }
}

pub(crate) fn fishing_prompt_live() -> bool {
    screen().reel.life(crate::fishing_mouse::X) == Life::On
}

/// Every mapper update, before the reel's motion is sent.
pub(crate) fn fishing_prompt_tick() {
    if !fishing_prompt_live() {
        return;
    }
    if crate::fishing_mouse::context_now() {
        screen().reel.tick(world_stamp, |_| false);
    } else {
        screen().reel = PromptLives::default();
    }
}

/// Every mapper update: asks each kept prompt's signal.
pub(crate) fn prompt_world_tick() {
    let asked = {
        let screen = screen();
        if screen.lives.active.is_empty() {
            return;
        }
        screen.lives.interactions()
    };
    let tested: Vec<u32> = asked.into_iter().filter(|&a| option_now(a)).collect();
    let mut screen = screen();
    // One that came in meanwhile has just been tested.
    let known: HashSet<u32> = tested.into_iter().collect();
    screen.lives.tick(world_stamp, |a| known.contains(&a));
}

fn world_stamp(at: usize) -> Option<u32> {
    // SAFETY: a world prompt of the title's heap its builder worked on, read
    // through `crate::memcheck`'s guarded copy (a page gone fails the read).
    unsafe { crate::memcheck::read::<u32>(at.checked_add(WORLD_STAMP)?) }
}

/// The actions among `asked` whose prompt is on screen now.
pub(super) fn on_screen(routes: &Routes, asked: impl Iterator<Item = u32>, on: &[u32]) -> Vec<u32> {
    let asked: Vec<(u32, &PromptRule)> = asked.filter_map(|a| Some((a, routes.rule(a)?))).collect();
    if asked.is_empty() {
        return Vec::new();
    }
    // The contexts' lock is taken inside: `inputcontexts` never asks for ours.
    let screen = screen();
    let now = now_us();
    asked
        .into_iter()
        .filter(|(a, rule)| screen.shows(*a, rule, now, on, &crate::inputcontexts::context_on_for))
        .map(|(a, _)| a)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON_FOOT: u32 = BASE_CONTEXTS[0];
    const AIM: u32 = 0x9e5e_209e;
    const LOCK: u32 = 0xbf02_50a2;
    const MINIGAME: u32 = 0x6b05_72b8;
    const ACTION: u32 = joaat("INPUT_INTERACT_LOCKON_POS");
    const OTHER: u32 = 0x26a1_8f47;
    const WORLD: usize = 0x1_3153_2740;
    const WINDOW: u64 = PROMPT_WINDOW_US;

    /// A widget's fields in memory of ours, read as the title's are.
    struct Widget(Box<[u8; 0x2f8]>);

    impl Widget {
        fn new(id: u32, live: bool) -> Self {
            let mut w = Self(Box::new([0; 0x2f8]));
            w.set(id, live);
            w
        }

        fn set(&mut self, id: u32, live: bool) {
            self.0[WIDGET_ID..WIDGET_ID + 4].copy_from_slice(&id.to_le_bytes());
            self.0[WIDGET_LIVE] = u8::from(live);
            std::hint::black_box(&self.0);
        }

        fn at(&self) -> usize {
            self.0.as_ptr() as usize
        }
    }

    fn quiet(lives: &mut PromptLives) {
        lives.tick(|_| None, |_| false);
    }

    fn rule(lasts: Lasts) -> PromptRule {
        PromptRule { marker: String::new(), lasts }
    }

    #[test]
    fn a_rule_says_how_long_its_prompt_lasts() {
        let parsed = |t: &str| {
            let r = parse_prompt_rule(t);
            (r.marker, r.lasts)
        };
        assert_eq!(parsed("BLIP_X"), ("BLIP_X".to_owned(), Lasts::Window(None)));
        assert_eq!(parsed("@1200"), (String::new(), Lasts::Window(Some(1_200_000))));
        assert_eq!(parsed("@shown"), (String::new(), Lasts::Shown));
        assert_eq!(parsed("A|B@ctx=BF0250A2,579FFAC8"), ("A|B".to_owned(), Lasts::Contexts(vec![LOCK, 0x579f_fac8])));
        // A number past any use does not overflow; a list without one is a plain rule.
        assert_eq!(parsed("@18446744073709551615").1, Lasts::Window(Some(WINDOW_MAX_MS * 1000)));
        assert_eq!(parsed("@ctx=zz").1, Lasts::Window(None));
    }

    #[test]
    fn a_marker_is_looked_for_as_a_whole_choice() {
        assert!(marker_matches("PromptId=A_AIM|PromptId=A_GRIP", "x|PromptId=A_GRIP,y"));
        assert!(!marker_matches("PromptId=A_AIM", "x|PromptId=A_B_AIM"));
        assert!(marker_matches("", "anything"));
    }

    /// `@ctx=`: a prompt built once counts while the context stays on.
    #[test]
    fn a_prompt_can_last_with_a_context() {
        let locked_3s = |c: u32| (c == LOCK).then_some(3_000_000);
        let ctx = Some(&[LOCK][..]);
        assert!(prompt_shown_with(1_213_000, WINDOW, ctx, &[ON_FOOT, LOCK], &locked_3s));
        assert!(!prompt_shown_with(1_213_000, WINDOW, None, &[ON_FOOT, LOCK], &locked_3s), "a plain rule's time");
        assert!(!prompt_shown_with(10_000, WINDOW, ctx, &[ON_FOOT], &locked_3s), "the context off");
        assert!(!prompt_shown_with(4_000_000, WINDOW, ctx, &[ON_FOOT, LOCK], &locked_3s), "built before it came on");
        assert!(!prompt_shown_with(10_000, WINDOW, ctx, &[ON_FOOT, LOCK], &|_| None), "contexts not read");
    }

    /// `@shown` without a signal: all the contexts of the build stay on.
    #[test]
    fn a_prompt_lasts_with_the_contexts_it_was_built_in() {
        assert_eq!(build_contexts(&[ON_FOOT, AIM]), vec![AIM]);
        assert!(build_contexts(&BASE_CONTEXTS).is_empty());
        let on_for = |c: u32| Some(if c == LOCK { 1_000_000 } else { 5_000_000 });
        assert!(shown_while_built(2_000_000, WINDOW, &[AIM], &[ON_FOOT, AIM], &on_for));
        assert!(!shown_while_built(50_000, WINDOW, &[AIM], &[ON_FOOT], &on_for));
        assert!(!shown_while_built(2_000_000, WINDOW, &[AIM, LOCK], &[ON_FOOT, AIM, LOCK], &on_for), "one came on again");
        assert!(shown_while_built(WINDOW, WINDOW, &[], &[ON_FOOT], &on_for));
        assert!(!shown_while_built(WINDOW + 1, WINDOW, &[], &[ON_FOOT], &on_for));
    }

    /// The time decides for a plain rule, its own window first.
    #[test]
    fn a_plain_prompt_lasts_its_window() {
        let mut screen = Screen::default();
        screen.built(ACTION, Vec::new(), 1_000);
        let on_for = |_: u32| None;
        let shows = |lasts: Lasts, now| screen.shows(ACTION, &rule(lasts), now, &[ON_FOOT], &on_for);
        assert!(shows(Lasts::Window(Some(750_000)), 1_000 + 750_000));
        assert!(!shows(Lasts::Window(Some(750_000)), 1_001 + 750_000));
        assert!(!screen.shows(OTHER, &rule(Lasts::Window(None)), 1_000, &[ON_FOOT], &on_for), "never built");
    }

    #[test]
    fn a_widgets_prompt_ends_with_it() {
        let mut lives = PromptLives::default();
        let mut widget = Widget::new(42, false);
        lives.built_widget(ACTION, widget.at());
        quiet(&mut lives);
        assert_eq!(lives.life(ACTION), Life::On, "its live byte comes after the build");
        widget.set(42, true);
        for _ in 0..8 {
            quiet(&mut lives);
        }
        lives.built(ACTION, 0, false, true);
        quiet(&mut lives);
        assert_eq!(lives.life(ACTION), Life::On, "a pass of its text does not replace it");
        widget.set(42, false);
        quiet(&mut lives);
        assert_eq!(lives.life(ACTION), Life::Gone);
        // The slot is live again: another prompt's, until this one is built.
        widget.set(42, true);
        quiet(&mut lives);
        assert_eq!(lives.life(ACTION), Life::Gone);
        lives.built_widget(ACTION, widget.at());
        quiet(&mut lives);
        assert_eq!(lives.life(ACTION), Life::On);
        widget.set(43, true);
        quiet(&mut lives);
        assert_eq!(lives.life(ACTION), Life::Gone, "another occupant");
        lives.built_widget(ACTION, usize::MAX);
        assert_eq!(lives.life(ACTION), Life::Gone, "not readable");
    }

    #[test]
    fn a_widget_that_never_goes_live_is_given_up() {
        let mut lives = PromptLives::default();
        let widget = Widget::new(1, false);
        lives.built_widget(ACTION, widget.at());
        for _ in 0..WIDGET_START_TICKS {
            quiet(&mut lives);
            assert_eq!(lives.life(ACTION), Life::On);
        }
        quiet(&mut lives);
        assert_eq!(lives.life(ACTION), Life::Gone);
    }

    #[test]
    fn a_world_prompt_lives_while_its_stamp_moves() {
        let mut life = WorldLife::new(WORLD);
        assert!((0..500).all(|s| life.observe(Some(s))));
        assert!((1..STAMP_STILL_GONE).all(|_| life.observe(Some(499))), "a skipped frame or two");
        assert!(!life.observe(Some(499)));
        assert!(!WorldLife::new(WORLD).observe(None), "not readable");
    }

    /// Only a new build brings an ended prompt back: not its object in other
    /// use, nor the title testing the action elsewhere.
    #[test]
    fn a_gone_prompt_stays_gone_until_it_is_built_again() {
        let mut lives = PromptLives::default();
        lives.built(OTHER, WORLD, true, false);
        for s in 0..14 {
            lives.tick(|_| Some(s), |_| true);
            assert_eq!(lives.life(OTHER), Life::On);
        }
        for _ in 0..STAMP_STILL_GONE {
            lives.tick(|_| Some(13), |_| true);
        }
        assert_eq!(lives.life(OTHER), Life::Gone);
        for s in [0xa6db_6df9, 0x27b3_1500, 0x24cd_c3c0] {
            lives.tick(|_| Some(s), |_| true);
            assert_eq!(lives.life(OTHER), Life::Gone);
        }
        lives.built(OTHER, WORLD, true, false);
        assert_eq!(lives.life(OTHER), Life::On);
    }

    /// Without an object: while the title tests the action's option, when it
    /// did at the build and only base contexts were on.
    #[test]
    fn an_interaction_lasts_while_the_title_tests_it() {
        let mut lives = PromptLives::default();
        lives.built(ACTION, 0, true, true);
        assert_eq!(lives.interactions(), vec![ACTION]);
        lives.tick(|_| None, |a| a == ACTION);
        assert_eq!(lives.life(ACTION), Life::On);
        quiet(&mut lives);
        lives.tick(|_| None, |_| true);
        assert_eq!(lives.life(ACTION), Life::Gone);
        lives.built(OTHER, 0, true, false);
        assert_eq!(lives.life(OTHER), Life::Unknown);
        lives.built(OTHER, 0, false, true);
        assert_eq!(lives.life(OTHER), Life::Unknown, "in a context of its own the contexts decide");
    }

    #[test]
    fn a_signal_decides_before_the_time() {
        let held = |_: u32| Some(u64::MAX);
        let shown = |life, ago, built_in: &[u32], on: &[u32]| shown_by_life(life, ago, WINDOW, built_in, on, &held);
        assert!(shown(Life::On, 30_000_000, &[], &[ON_FOOT]));
        assert!(!shown(Life::Gone, 0, &[], &[ON_FOOT]));
        assert!(shown(Life::Unknown, WINDOW, &[], &[ON_FOOT]));
        assert!(!shown(Life::Unknown, WINDOW + 1, &[], &[ON_FOOT]));
        // Built in a minigame: with it, unless its own signal stopped.
        let on = [ON_FOOT, MINIGAME];
        assert!(shown(Life::On, 30_000_000, &[MINIGAME], &on) && shown(Life::Unknown, 30_000_000, &[MINIGAME], &on));
        assert!(!shown(Life::Gone, 0, &[MINIGAME], &on));
        assert!(!shown(Life::On, 0, &[MINIGAME], &[ON_FOOT]));
    }
}
