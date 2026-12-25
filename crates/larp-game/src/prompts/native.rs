//! Prompts of the native keyboard and mouse mode: which key an action's
//! prompt shows, and the pictures that mode needs beside the ones
//! [`super::actions`] draws for every key.
//!
//! The mode hands its key table over as [`KeyRow`]s. A prompt names one or
//! more actions; each becomes the first key that does it now. Keys that
//! belong together are one picture: two opposite keys side by side or one
//! above the other, the four keys of a stick as a cluster. The pictures are
//! drawn when the title loads its icon movie, from the keys bound then; a
//! group of keys bound later shows its keys one by one.
//!
//! The title frames the icon of a hold prompt with a round ring. A square
//! cap's corners reach into it, so each key also has a round cap
//! ([`round_icon`]) that ends inside the ring.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};

use larp_formats::gfx::{self, Contour, Edge, Point, ShapeBody};

use super::actions::{self, FIRST_ICON, MAX_ICONS, SCROLL_ICON, UNBOUND_ICON};
use super::mouse_icons::{self, MouseMove};
use super::{BLACK, CELL_TWIPS, Glyph, WHITE, cap_in_box, label, parameter_label, space_symbol};

/// Key source numbers end here; the mouse's start at [`actions::MOUSE_LEFT`].
const KEYS: u32 = 0x100;
const SPACE: u32 = 0x20;
const WHEEL: [u32; 2] = [0x1008, 0x1009];
const MOUSE_X: u32 = 0x100A;
const MOUSE_Y: u32 = 0x100B;

const MOUSE_SIDEWAYS_ICON: u32 = 20_000;
const MOUSE_UP_DOWN_ICON: u32 = 20_001;
const MOUSE_MOVE_ICON: u32 = 20_002;
const MOUSE_CIRCLE_ICON: u32 = 20_003;
const FIRST_GROUP_ICON: u32 = 20_100;
/// Round caps: a key's at its number, then the unbound cap, then the groups.
const FIRST_ROUND_ICON: u32 = 30_000;
const ROUND_UNBOUND_ICON: u32 = FIRST_ROUND_ICON + KEYS;
const FIRST_ROUND_GROUP_ICON: u32 = 30_300;
/// The most key groups drawn: each is a sprite of the movie.
const MOST_GROUPS: usize = 64;

/// Half the width of what fits in the title's hold ring, whose inner edge
/// is 32 px (640 twips) from the icon's centre.
const ROUND_RADIUS_TWIPS: f64 = 610.0;

/// The minigames that read the right stick's position, so that the mouse is
/// moved in a circle.
const TURN_CONTEXTS: [u32; 2] = [0xD8F9_E406, 0xF4FD_C93B];

/// The title's prompt styles that ask for a stick to be turned round.
const TURN_STYLES: [i32; 2] = [3, 4];

/// The half of an axis a key moves. The order is the one of a key cluster:
/// top, left, middle, right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Left,
    Down,
    Right,
}

/// The pad's stick an axis action reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stick {
    Left,
    Right,
}

/// One line of the native key table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRow {
    /// The action's hash.
    pub action: u32,
    /// The half of the axis these keys move; `None` for a button.
    pub direction: Option<Direction>,
    /// The keys as the title numbers its sources, first choice first.
    pub keys: [Option<u32>; 2],
    /// The input contexts that own the action.
    pub contexts: Vec<u32>,
    /// The stick the action reads on a pad.
    pub stick: Option<Stick>,
    /// The pad buttons that do the action, sorted.
    pub buttons: Vec<u32>,
    /// The pad sources the title gives the action (a press, a hold...).
    pub pad_sources: Vec<u32>,
    /// A command of a menu, which keeps its own key everywhere.
    pub menu: bool,
}

/// What the prompts ask the native mode, on the title's threads: each must
/// answer at once and take no lock the title's code could wait on.
#[derive(Clone, Copy, Debug)]
pub struct Sources {
    /// Whether the keyboard or the mouse was used last.
    pub keyboard_in_use: fn() -> bool,
    /// The input contexts on now, the one asked first in front.
    pub contexts_on: fn() -> Vec<u32>,
    /// The key that does the action while its prompt is on screen, when the
    /// key table sends another key there than the action's own.
    pub routed_key: fn(u32) -> Option<u32>,
    /// The two sources to show for an action whose key is given, when a mouse
    /// button does the same now.
    pub with_click: fn(u32, u32) -> Option<[u32; 2]>,
}

/// The keys of an axis, by [`Direction`].
type Axis = [Option<u32>; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Button(Option<u32>),
    Axis(Axis),
}

#[derive(Debug, Default, PartialEq)]
struct KeyTable {
    rows: Vec<KeyRow>,
    by_action: HashMap<u32, Vec<usize>>,
}

impl KeyTable {
    fn new(rows: Vec<KeyRow>) -> Self {
        let mut by_action: HashMap<u32, Vec<usize>> = HashMap::new();
        for (at, row) in rows.iter().enumerate() {
            by_action.entry(row.action).or_default().push(at);
        }
        Self { rows, by_action }
    }

    fn rows_of(&self, action: u32) -> impl Iterator<Item = &KeyRow> {
        self.by_action.get(&action).into_iter().flatten().filter_map(|&at| self.rows.get(at))
    }

    /// What the action's prompt shows; `None` when the table does not have
    /// the action, whose prompt then stays the title's.
    fn shown(&self, action: u32, on: &[u32]) -> Option<Shown> {
        let is_on = |row: &KeyRow| row.contexts.iter().any(|context| on.contains(context));
        let any_on = self.rows_of(action).any(is_on);
        let mut rows = self.rows_of(action).filter(|row| !any_on || is_on(row)).peekable();
        rows.peek()?;
        let mut axis = Axis::default();
        let mut button = None;
        let mut has_direction = false;
        for row in rows {
            let key = row.keys.iter().flatten().next().copied();
            match row.direction {
                Some(direction) => {
                    has_direction = true;
                    let slot = &mut axis[direction as usize];
                    *slot = slot.or(key);
                }
                None => button = button.or(key),
            }
        }
        if has_direction && axis.iter().any(Option::is_some) {
            return Some(Shown::Axis(axis));
        }
        let borrowed = if any_on { None } else { self.borrowed_key(action, on) };
        Some(Shown::Button(borrowed.or(button)))
    }

    /// The key for an action the title names only for its pad button: a
    /// gameplay hint can draw a menu's action because on a pad both are the
    /// same button. The first context on that owns actions of that button
    /// decides, if they all have one and the same key.
    fn borrowed_key(&self, action: u32, on: &[u32]) -> Option<u32> {
        let own = self.rows_of(action).next()?;
        if own.menu || own.buttons.is_empty() {
            return None;
        }
        let mut same = on
            .iter()
            .map(|context| {
                self.rows.iter().filter(move |row| {
                    row.action != action
                        && !row.menu
                        && row.contexts.contains(context)
                        && row.buttons == own.buttons
                        && row.pad_sources.iter().any(|source| own.pad_sources.contains(source))
                })
            })
            .find_map(|rows| {
                let mut rows = rows.peekable();
                rows.peek().is_some().then_some(rows)
            })?;
        let key = same.next()?.keys.iter().flatten().next().copied()?;
        same.all(|row| row.keys.iter().flatten().next() == Some(&key)).then_some(key)
    }

    /// The keys of `stick` in the first context on that uses it.
    fn stick(&self, stick: Stick, on: &[u32]) -> Option<Shown> {
        on.iter().find_map(|context| {
            let mut axis = Axis::default();
            let mut mouse = None;
            for row in self.rows.iter().filter(|row| row.stick == Some(stick) && row.contexts.contains(context)) {
                let key = row.keys.iter().flatten().next().copied();
                match row.direction {
                    Some(direction) => {
                        let slot = &mut axis[direction as usize];
                        *slot = slot.or(key);
                    }
                    None => mouse = mouse.or(key),
                }
            }
            if mouse.is_some_and(|key| [MOUSE_X, MOUSE_Y].contains(&key)) {
                return Some(Shown::Button(mouse));
            }
            axis.iter().all(Option::is_some).then_some(Shown::Axis(axis))
        })
    }

    /// The key groups to draw: what each axis action shows, and the four
    /// keys of two axis actions of one context.
    fn groups(&self) -> BTreeSet<Axis> {
        let mut by_context: HashMap<Option<u32>, BTreeSet<Axis>> = HashMap::new();
        for &action in self.by_action.keys() {
            let contexts: BTreeSet<u32> = self.rows_of(action).flat_map(|row| row.contexts.iter().copied()).collect();
            for context in contexts.into_iter().map(Some).chain([None]) {
                if let Some(Shown::Axis(axis)) = self.shown(action, context.as_slice()) {
                    by_context.entry(context).or_default().insert(axis);
                }
            }
        }
        let mut groups = BTreeSet::new();
        for (context, axes) in by_context {
            groups.extend(axes.iter().copied());
            if context.is_some() {
                groups.extend(axes.iter().flat_map(|a| axes.iter().filter_map(|b| joined(*a, *b))));
            }
        }
        groups.retain(|group| layout(*group).is_some());
        groups
    }
}

/// Two axes as one, when no direction has a key in both.
fn joined(a: Axis, b: Axis) -> Option<Axis> {
    let mut both = a;
    for (slot, key) in both.iter_mut().zip(b) {
        if slot.is_some() && key.is_some() {
            return None;
        }
        *slot = slot.or(key);
    }
    Some(both)
}

/// How a group of keyboard keys is drawn as one picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Cluster([u32; 4]),
    Above([u32; 2]),
    Beside([u32; 2]),
}

/// `None` for a group that is not one picture: a lone key, half an axis
/// beside half of another, or a mouse source among the keys.
fn layout(axis: Axis) -> Option<Layout> {
    if axis.iter().flatten().any(|&key| key >= KEYS) {
        return None;
    }
    match axis {
        [Some(up), Some(left), Some(down), Some(right)] => Some(Layout::Cluster([up, left, down, right])),
        [Some(up), None, Some(down), None] => Some(Layout::Above([up, down])),
        [None, Some(left), None, Some(right)] => Some(Layout::Beside([left, right])),
        _ => None,
    }
}

/// The pictures the icon movie got.
#[derive(Debug, Default)]
struct Art {
    singles: HashSet<u32>,
    groups: HashMap<Axis, u32>,
    round: HashSet<u32>,
}

struct Native {
    table: RwLock<Arc<KeyTable>>,
    sources: Sources,
}

static NATIVE: OnceLock<Native> = OnceLock::new();
static ART: OnceLock<Art> = OnceLock::new();

/// Has the prompts show the keys of the native mode. Called before the
/// prompt hook is placed; `false` when called already.
pub fn use_native_keys(rows: Vec<KeyRow>, sources: Sources) -> bool {
    NATIVE.set(Native { table: RwLock::new(Arc::new(KeyTable::new(rows))), sources }).is_ok()
}

/// Puts another key table in use, for the prompts built from now on.
/// `false` when nothing changed or the mode is off.
pub fn set_keys(rows: Vec<KeyRow>) -> bool {
    let Some(native) = NATIVE.get() else { return false };
    let table = KeyTable::new(rows);
    let mut current = native.table.write().unwrap_or_else(|e| e.into_inner());
    if **current == table {
        return false;
    }
    *current = Arc::new(table);
    true
}

pub(super) fn configured() -> bool {
    NATIVE.get().is_some()
}

impl Native {
    /// The key table, while the prompts show keys: `movie_ready` says that
    /// the title shows the icon movie with our pictures.
    fn shown_table(&self, movie_ready: bool) -> Option<Arc<KeyTable>> {
        (movie_ready && (self.sources.keyboard_in_use)())
            .then(|| self.table.read().unwrap_or_else(|e| e.into_inner()).clone())
    }

    fn icons(&self, movie_ready: bool, art: &Art, hashes: impl FnOnce() -> Option<Vec<u32>>, style: i32) -> Option<Vec<u32>> {
        let table = self.shown_table(movie_ready)?;
        let on = (self.sources.contexts_on)();
        let icons = icons_of(&hashes()?, &table, &on, self.sources.routed_key, self.sources.with_click, art)?;
        if TURN_STYLES.contains(&style) && icons == [MOUSE_MOVE_ICON] {
            return Some(vec![MOUSE_CIRCLE_ICON]);
        }
        Some(icons)
    }
}

/// The mode, its table and its pictures, while they are what prompts show.
fn in_use() -> Option<(&'static Native, Arc<KeyTable>, &'static Art)> {
    let native = NATIVE.get()?;
    let art = ART.get()?;
    Some((native, native.shown_table(actions::is_ready())?, art))
}

/// The icon number of a key or mouse source, if the icon movie has one.
pub fn key_icon(source: u32) -> Option<u32> {
    ART.get()?.singles.contains(&source).then_some(FIRST_ICON + source)
}

/// Whether the prompts can show the circling mouse now.
pub fn turn_icon_ready() -> bool {
    in_use().is_some()
}

/// The icon to show where the title draws `stick` itself, in a context on
/// now; `None` leaves the title's picture.
pub fn stick_icon(stick: Stick) -> Option<u32> {
    let (native, table, art) = in_use()?;
    let on = (native.sources.contexts_on)();
    match table.stick(stick, &on)? {
        Shown::Button(_) if on.iter().any(|context| TURN_CONTEXTS.contains(context)) => Some(MOUSE_CIRCLE_ICON),
        Shown::Button(_) => Some(MOUSE_MOVE_ICON),
        Shown::Axis(axis) => art.groups.get(&axis).copied(),
    }
}

/// The round cap for an icon of ours; `None` for an icon that has none:
/// the title's own, and the mouse pictures, which fit the ring as they are.
pub fn round_icon(icon: u32) -> Option<u32> {
    round_of(icon, ART.get()?)
}

fn round_of(icon: u32, art: &Art) -> Option<u32> {
    let round = match icon {
        UNBOUND_ICON => ROUND_UNBOUND_ICON,
        FIRST_GROUP_ICON.. => (icon - FIRST_GROUP_ICON).checked_add(FIRST_ROUND_GROUP_ICON)?,
        FIRST_ICON.. => icon - FIRST_ICON + FIRST_ROUND_ICON,
        _ => return None,
    };
    art.round.contains(&round).then_some(round)
}

/// The icons of a prompt's token, for the title's prompt `style`.
pub(super) fn input_icons(token: &[u8], style: i32, group: impl FnMut(&[u8]) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    NATIVE.get()?.icons(actions::is_ready(), ART.get()?, || actions::token_actions(token, group), style)
}

fn icons_of(
    hashes: &[u32],
    table: &KeyTable,
    on: &[u32],
    routed_key: impl Fn(u32) -> Option<u32>,
    with_click: impl Fn(u32, u32) -> Option<[u32; 2]>,
    art: &Art,
) -> Option<Vec<u32>> {
    if hashes.is_empty() {
        return None;
    }
    let mut groups: Vec<Shown> = Vec::new();
    for &hash in hashes {
        let shown = match routed_key(hash) {
            Some(key) => Shown::Button(Some(key)),
            None => table.shown(hash, on)?,
        };
        if let Shown::Button(Some(key)) = shown
            && let Some(both) = with_click(hash, key)
        {
            groups.extend(both.map(|source| Shown::Button(Some(source))));
            continue;
        }
        if let (Shown::Axis(axis), Some(Shown::Axis(last))) = (shown, groups.last_mut())
            && let Some(both) = joined(*last, axis)
        {
            *last = both;
        } else {
            groups.push(shown);
        }
    }
    let mut icons = Vec::new();
    let mut add = |icon: u32| {
        if !icons.contains(&icon) && icons.len() < MAX_ICONS {
            icons.push(icon);
        }
    };
    let single = |key: u32| match key {
        MOUSE_X => Some(MOUSE_SIDEWAYS_ICON),
        MOUSE_Y => Some(MOUSE_UP_DOWN_ICON),
        _ => art.singles.contains(&key).then_some(FIRST_ICON + key),
    };
    for shown in groups {
        match shown {
            Shown::Button(Some(key)) => add(single(key)?),
            Shown::Button(None) => {}
            Shown::Axis(axis) => {
                let keys: Vec<u32> = axis.iter().flatten().copied().collect();
                if let Some(&icon) = art.groups.get(&axis) {
                    add(icon);
                } else if keys.len() == 2 && WHEEL.iter().all(|wheel| keys.contains(wheel)) {
                    add(FIRST_ICON + SCROLL_ICON);
                } else {
                    for key in keys {
                        add(single(key)?);
                    }
                }
            }
        }
    }
    let both = [MOUSE_SIDEWAYS_ICON, MOUSE_UP_DOWN_ICON];
    if both.iter().all(|icon| icons.contains(icon)) {
        let at = icons.iter().position(|icon| both.contains(icon))?;
        icons.retain(|icon| !both.contains(icon));
        icons.insert(at, MOUSE_MOVE_ICON);
    }
    if icons.is_empty() {
        icons.push(UNBOUND_ICON);
    }
    Some(icons)
}

/// A new picture: its icon number and its shapes, back to front.
pub(super) type Picture = (u32, Vec<ShapeBody>);

/// The pictures of the native mode for the keys bound now, with `drawn` the
/// single icons the movie has. Empty while the mode is off. The first
/// movie's pictures are the ones the prompts choose from; the title has one
/// icon movie.
pub(super) fn pictures(drawn: &HashSet<u32>, glyphs: &HashMap<char, Glyph>) -> Vec<Picture> {
    let Some(native) = NATIVE.get() else { return Vec::new() };
    let table = native.table.read().unwrap_or_else(|e| e.into_inner()).clone();
    let (pictures, art) = draw(&table, drawn, glyphs);
    let left_out = table.groups().len().saturating_sub(MOST_GROUPS);
    if left_out > 0 {
        tracing::warn!(left_out, "prompts: too many different key pairs and clusters; the rest show key by key");
    }
    tracing::info!(
        pictures = pictures.len(),
        groups = art.groups.len(),
        "prompts: pictures of the native keyboard and mouse mode added"
    );
    let _ = ART.set(art);
    pictures
}

fn draw(table: &KeyTable, drawn: &HashSet<u32>, glyphs: &HashMap<char, Glyph>) -> (Vec<Picture>, Art) {
    let mut pictures = Vec::new();
    let mut art = Art { singles: drawn.clone(), ..Art::default() };
    for (icon, layers) in [
        (MOUSE_SIDEWAYS_ICON, mouse_icons::move_layers(MouseMove::Horizontal)),
        (MOUSE_UP_DOWN_ICON, mouse_icons::move_layers(MouseMove::Vertical)),
        (MOUSE_MOVE_ICON, mouse_icons::move_layers(MouseMove::All)),
        (MOUSE_CIRCLE_ICON, mouse_icons::circle_layers()),
    ] {
        pictures.extend(mouse_icons::render_mouse_layers(&layers, &[0; 3]).map(|shapes| (icon, shapes)));
    }
    let keys = (0..KEYS)
        .filter(|key| drawn.contains(key))
        .map(|key| (FIRST_ROUND_ICON + key, key_label_contours(key, glyphs)))
        .chain([(ROUND_UNBOUND_ICON, label(&["--"], glyphs))]);
    for (icon, ink) in keys {
        if let Some(shapes) = ink.and_then(|ink| round_cap(&ink)) {
            art.round.insert(icon);
            pictures.push((icon, shapes));
        }
    }
    for ((axis, layout), at) in
        table.groups().into_iter().filter_map(|axis| Some((axis, layout(axis)?))).take(MOST_GROUPS).zip(0..)
    {
        let Some((caps, ink)) = group_contours(layout, glyphs) else { continue };
        let Some(shapes) = two_shapes(&caps, &ink) else { continue };
        let (small_caps, small_ink) = fitted_in_ring(&caps, &ink);
        if let Some(small) = two_shapes(&small_caps, &small_ink) {
            art.round.insert(FIRST_ROUND_GROUP_ICON + at);
            pictures.push((FIRST_ROUND_GROUP_ICON + at, small));
        }
        art.groups.insert(axis, FIRST_GROUP_ICON + at);
        pictures.push((FIRST_GROUP_ICON + at, shapes));
    }
    (pictures, art)
}

fn two_shapes(caps: &[Contour], ink: &[Contour]) -> Option<Vec<ShapeBody>> {
    Some(vec![gfx::shape(0, WHITE, caps)?, gfx::shape(0, BLACK, ink)?])
}

fn round_cap(ink: &[Contour]) -> Option<Vec<ShapeBody>> {
    two_shapes(&[disc()], ink)
}

fn key_label_contours(key: u32, glyphs: &HashMap<char, Glyph>) -> Option<Vec<Contour>> {
    if key == SPACE {
        return Some(vec![space_symbol()]);
    }
    text_contours(&parameter_label(key)?, glyphs)
}

/// The label for `text`. Labels are drawn as large as the cap allows; a
/// small sign alone keeps its size and height, or it would be a blot no one
/// can tell from another.
fn text_contours(text: &str, glyphs: &HashMap<char, Glyph>) -> Option<Vec<Contour>> {
    const SMALL: f64 = 0.45;
    const RAISED: f64 = -220.0;
    let ink = label(&[&text.replace(' ', "\n")], glyphs)?;
    let mut letters = text.chars();
    let shift = match (letters.next(), letters.next()) {
        (Some('`' | '\'' | '"' | '^' | '~' | '´' | '¨' | '°'), None) => RAISED,
        (Some(',' | '.' | '_'), None) => -RAISED,
        (Some('-'), None) => 0.0,
        _ => return Some(ink),
    };
    let middle = f64::from(CELL_TWIPS) / 2.0;
    let small = |at: i32| middle + (f64::from(at) - middle) * SMALL;
    Some(ink.iter().map(|contour| contour.map(|p| twips(small(p.x), small(p.y) + shift))).collect())
}

#[expect(clippy::cast_possible_truncation, reason = "a position inside one icon cell")]
fn twips(x: f64, y: f64) -> Point {
    Point { x: x.round() as i32, y: y.round() as i32 }
}

/// A round cap that ends inside the hold ring, clockwise.
fn disc() -> Contour {
    const ARCS: u32 = 16;
    let middle = f64::from(CELL_TWIPS) / 2.0;
    let half = std::f64::consts::PI / f64::from(ARCS);
    let at = |step: f64, radius: f64| {
        let (sin, cos) = (step * 2.0 * half).sin_cos();
        twips(middle + radius * cos, middle + radius * sin)
    };
    let start = at(0.0, ROUND_RADIUS_TWIPS);
    let edges = (0..ARCS)
        .map(|arc| Edge::Curve {
            control: at(f64::from(arc) + 0.5, ROUND_RADIUS_TWIPS / half.cos()),
            to: if arc + 1 == ARCS { start } else { at(f64::from(arc) + 1.0, ROUND_RADIUS_TWIPS) },
        })
        .collect();
    Contour { start, edges }
}

/// The caps and the labels of a key group.
fn group_contours(layout: Layout, glyphs: &HashMap<char, Glyph>) -> Option<(Vec<Contour>, Vec<Contour>)> {
    /// The cell without the margin a single cap has.
    const LOW: f64 = 50.0;
    const HIGH: f64 = 1230.0;
    const GAP: f64 = 30.0;
    let third = (HIGH - LOW - 2.0 * GAP) / 3.0;
    let half = (HIGH - LOW - GAP) / 2.0;
    let square = |left: f64, top: f64, side: f64| [left, top, left + side, top + side];
    let middle = f64::from(CELL_TWIPS) / 2.0;
    let keys: Vec<(u32, [f64; 4])> = match layout {
        Layout::Cluster([up, left, down, right]) => {
            let columns = [LOW, LOW + third + GAP, LOW + 2.0 * (third + GAP)];
            let (top, bottom) = (middle - GAP / 2.0 - third, middle + GAP / 2.0);
            vec![
                (up, square(columns[1], top, third)),
                (left, square(columns[0], bottom, third)),
                (down, square(columns[1], bottom, third)),
                (right, square(columns[2], bottom, third)),
            ]
        }
        Layout::Above([up, down]) => vec![
            (up, square(middle - half / 2.0, LOW, half)),
            (down, square(middle - half / 2.0, LOW + half + GAP, half)),
        ],
        Layout::Beside([left, right]) => vec![
            (left, square(LOW, middle - half / 2.0, half)),
            (right, square(LOW + half + GAP, middle - half / 2.0, half)),
        ],
    };
    let mut caps = Vec::new();
    let mut ink = Vec::new();
    for (key, cell) in keys {
        caps.push(cap_in_box(cell));
        // A small cap has less empty edge than a cap that fills the icon.
        let [left, top, right, bottom] = cell;
        let scale = (right - left) / f64::from(CELL_TWIPS) * 1.2;
        ink.extend(key_label_contours(key, glyphs)?.iter().map(|contour| {
            contour.map(|p| {
                let (x, y) = (f64::from(p.x) - middle, f64::from(p.y) - middle);
                twips((left + right) / 2.0 + x * scale, (top + bottom) / 2.0 + y * scale)
            })
        }));
    }
    Some((caps, ink))
}

/// The group made small enough for the hold ring.
fn fitted_in_ring(caps: &[Contour], ink: &[Contour]) -> (Vec<Contour>, Vec<Contour>) {
    let middle = f64::from(CELL_TWIPS) / 2.0;
    let from_middle = |p: Point| (f64::from(p.x) - middle, f64::from(p.y) - middle);
    let reach = caps
        .iter()
        .flat_map(Contour::points)
        .map(|p| {
            let (x, y) = from_middle(p);
            x.hypot(y)
        })
        .fold(ROUND_RADIUS_TWIPS, f64::max);
    let scale = ROUND_RADIUS_TWIPS / reach;
    let small = |contours: &[Contour]| {
        contours
            .iter()
            .map(|contour| {
                contour.map(|p| {
                    let (x, y) = from_middle(p);
                    twips(middle + x * scale, middle + y * scale)
                })
            })
            .collect()
    };
    (small(caps), small(ink))
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::{icon_movie, known_icons};
    use super::*;

    const ON_FOOT: u32 = 0xF007;
    const IN_CAR: u32 = 0xCA12;
    const MENU: u32 = 0x3E00;
    const MOVE_SIDEWAYS: u32 = 1;
    const MOVE_AHEAD: u32 = 2;
    const JUMP: u32 = 3;
    const HINT: u32 = 4;
    const HEAL: u32 = 5;
    const LOOK_X: u32 = 6;
    const LOOK_Y: u32 = 7;
    const NO_KEY: u32 = 8;
    const ZOOM: u32 = 9;
    const X_BUTTON: u32 = 0x3002;

    fn key(letter: u8) -> u32 {
        u32::from(letter)
    }

    fn button(action: u32, keys: [Option<u32>; 2], context: u32) -> KeyRow {
        KeyRow { action, direction: None, keys, contexts: vec![context], stick: None, buttons: Vec::new(), pad_sources: Vec::new(), menu: false }
    }

    /// An action on the pad's X button.
    fn on_x(action: u32, letter: u8, context: u32) -> KeyRow {
        KeyRow { buttons: vec![X_BUTTON], pad_sources: vec![1], ..button(action, [Some(key(letter)), None], context) }
    }

    fn half(action: u32, direction: Direction, keys: [Option<u32>; 2]) -> KeyRow {
        KeyRow { direction: Some(direction), stick: Some(Stick::Left), ..button(action, keys, ON_FOOT) }
    }

    fn look(action: u32, source: u32) -> KeyRow {
        KeyRow { stick: Some(Stick::Right), ..button(action, [Some(source), None], ON_FOOT) }
    }

    fn rows() -> Vec<KeyRow> {
        vec![
            half(MOVE_SIDEWAYS, Direction::Left, [Some(key(b'A')), Some(0x25)]),
            half(MOVE_SIDEWAYS, Direction::Right, [Some(key(b'D')), Some(0x27)]),
            half(MOVE_AHEAD, Direction::Down, [Some(key(b'S')), Some(0x28)]),
            half(MOVE_AHEAD, Direction::Up, [Some(key(b'W')), Some(0x26)]),
            button(JUMP, [Some(SPACE), None], ON_FOOT),
            button(JUMP, [None, Some(key(b'J'))], IN_CAR),
            on_x(HINT, b'F', MENU),
            on_x(HEAL, b'R', ON_FOOT),
            look(LOOK_X, MOUSE_X),
            look(LOOK_Y, MOUSE_Y),
            button(NO_KEY, [None, None], ON_FOOT),
            KeyRow { stick: None, ..half(ZOOM, Direction::Up, [Some(WHEEL[0]), None]) },
            KeyRow { stick: None, ..half(ZOOM, Direction::Down, [Some(WHEEL[1]), None]) },
        ]
    }

    fn square(_: char) -> Option<Glyph> {
        Some(Glyph {
            contours: vec![Contour {
                start: [0.0, 0.0],
                edges: [[0.0, 0.5], [0.5, 0.5], [0.5, 0.0], [0.0, 0.0]].map(Edge::Line).to_vec(),
            }],
            advance_ems: 0.6,
        })
    }

    fn glyphs() -> HashMap<char, Glyph> {
        (0..KEYS)
            .filter_map(parameter_label)
            .flat_map(|text| text.chars().collect::<Vec<_>>())
            .chain(['-'])
            .filter_map(|c| Some((c, square(c)?)))
            .collect()
    }

    fn every_source() -> HashSet<u32> {
        (0..KEYS).chain([0x1000, 0x1001]).chain(WHEEL).collect()
    }

    fn art(table: &KeyTable) -> Art {
        draw(table, &every_source(), &glyphs()).1
    }

    fn icons(hashes: &[u32], on: &[u32]) -> Option<Vec<u32>> {
        let table = KeyTable::new(rows());
        icons_of(hashes, &table, on, |_| None, |_, _| None, &art(&table))
    }

    fn group_icon(table: &KeyTable, keys: Axis) -> u32 {
        art(table).groups[&keys]
    }

    #[test]
    fn a_button_shows_the_first_key_of_the_context_on() {
        assert_eq!(icons(&[JUMP], &[ON_FOOT]), Some(vec![FIRST_ICON + SPACE]));
        assert_eq!(icons(&[JUMP], &[IN_CAR]), Some(vec![FIRST_ICON + key(b'J')]), "the second key when the first is empty");
        assert_eq!(icons(&[JUMP], &[]), Some(vec![FIRST_ICON + SPACE]), "a hint outside every context");
    }

    #[test]
    fn an_action_the_table_lacks_keeps_the_titles_prompt() {
        assert_eq!(icons(&[0xDEAD], &[ON_FOOT]), None);
        assert_eq!(icons(&[JUMP, 0xDEAD], &[ON_FOOT]), None);
        assert_eq!(icons(&[], &[ON_FOOT]), None);
    }

    #[test]
    fn an_action_without_a_key_shows_the_unbound_cap() {
        assert_eq!(icons(&[NO_KEY], &[ON_FOOT]), Some(vec![UNBOUND_ICON]));
    }

    #[test]
    fn an_axis_shows_its_two_keys_as_one_picture_and_a_stick_its_four() {
        let table = KeyTable::new(rows());
        let sideways = group_icon(&table, [None, Some(key(b'A')), None, Some(key(b'D'))]);
        let cluster = group_icon(&table, [Some(key(b'W')), Some(key(b'A')), Some(key(b'S')), Some(key(b'D'))]);
        assert_ne!(sideways, cluster);
        assert_eq!(icons(&[MOVE_SIDEWAYS], &[ON_FOOT]), Some(vec![sideways]));
        for pair in [[MOVE_SIDEWAYS, MOVE_AHEAD], [MOVE_AHEAD, MOVE_SIDEWAYS]] {
            assert_eq!(icons(&pair, &[ON_FOOT]), Some(vec![cluster]));
        }
    }

    #[test]
    fn keys_bound_after_the_movie_was_drawn_show_one_by_one() {
        let drawn = art(&KeyTable::new(rows()));
        let mut changed = rows();
        changed[0].keys = [Some(key(b'Q')), None];
        let table = KeyTable::new(changed);
        assert_eq!(
            icons_of(&[MOVE_SIDEWAYS], &table, &[ON_FOOT], |_| None, |_, _| None, &drawn),
            Some(vec![FIRST_ICON + key(b'Q'), FIRST_ICON + key(b'D')])
        );
    }

    #[test]
    fn the_wheel_and_the_mouses_movement_have_pictures_of_their_own() {
        assert_eq!(icons(&[ZOOM], &[ON_FOOT]), Some(vec![FIRST_ICON + SCROLL_ICON]));
        assert_eq!(icons(&[LOOK_X], &[ON_FOOT]), Some(vec![MOUSE_SIDEWAYS_ICON]));
        assert_eq!(icons(&[LOOK_Y], &[ON_FOOT]), Some(vec![MOUSE_UP_DOWN_ICON]));
        assert_eq!(icons(&[LOOK_X, LOOK_Y], &[ON_FOOT]), Some(vec![MOUSE_MOVE_ICON]));
        assert_eq!(icons(&[JUMP, LOOK_X, LOOK_Y], &[ON_FOOT]), Some(vec![FIRST_ICON + SPACE, MOUSE_MOVE_ICON]));
    }

    #[test]
    fn a_hint_shows_the_key_of_the_action_that_shares_its_pad_button_here() {
        assert_eq!(icons(&[HINT], &[ON_FOOT]), Some(vec![FIRST_ICON + key(b'R')]));
        assert_eq!(icons(&[HINT], &[MENU]), Some(vec![FIRST_ICON + key(b'F')]), "its own context is on");
        assert_eq!(icons(&[HINT], &[IN_CAR]), Some(vec![FIRST_ICON + key(b'F')]), "nobody shares the button there");
    }

    #[test]
    fn a_menu_command_and_a_disputed_button_borrow_no_key() {
        let mut menu = rows();
        menu[6].menu = true;
        assert_eq!(KeyTable::new(menu).borrowed_key(HINT, &[ON_FOOT]), None);
        let mut disputed = rows();
        disputed.push(on_x(0x99, b'T', ON_FOOT));
        assert_eq!(KeyTable::new(disputed).borrowed_key(HINT, &[ON_FOOT]), None);
        assert_eq!(KeyTable::new(rows()).borrowed_key(HINT, &[ON_FOOT]), Some(key(b'R')));
    }

    /// `None` is what leaves a prompt as the title built it.
    #[test]
    fn a_prompt_changes_only_with_the_keyboard_in_use_and_our_movie_shown() {
        let native = |keyboard_in_use| Native {
            table: RwLock::new(Arc::new(KeyTable::new(rows()))),
            sources: Sources { keyboard_in_use, contexts_on: || vec![ON_FOOT], routed_key: |_| None, with_click: |_, _| None },
        };
        let art = art(&KeyTable::new(rows()));
        let show = |native: &Native, ready, hashes: &[u32], style| native.icons(ready, &art, || Some(hashes.to_vec()), style);
        let (keyboard, pad) = (native(|| true), native(|| false));
        assert_eq!(show(&keyboard, true, &[JUMP], 0), Some(vec![FIRST_ICON + SPACE]));
        assert_eq!(show(&pad, true, &[JUMP], 0), None);
        assert_eq!(show(&keyboard, false, &[JUMP], 0), None);
        for style in TURN_STYLES {
            assert_eq!(show(&keyboard, true, &[LOOK_X, LOOK_Y], style), Some(vec![MOUSE_CIRCLE_ICON]));
            assert_eq!(show(&keyboard, true, &[JUMP], style), Some(vec![FIRST_ICON + SPACE]), "only the mouse turns");
            assert_eq!(show(&pad, true, &[LOOK_X, LOOK_Y], style), None);
        }
        assert_eq!(show(&keyboard, true, &[LOOK_X, LOOK_Y], 0), Some(vec![MOUSE_MOVE_ICON]));
    }

    #[test]
    fn a_click_that_does_the_same_shows_beside_the_key() {
        const LEFT: u32 = 0x1000;
        let table = KeyTable::new(rows());
        let mut drawn = art(&table);
        drawn.singles.insert(LEFT);
        let click = |action, key| (action == JUMP).then_some([key, LEFT]);
        let shown = |hash| icons_of(&[hash], &table, &[ON_FOOT], |_| None, click, &drawn);
        assert_eq!(shown(JUMP), Some(vec![FIRST_ICON + SPACE, FIRST_ICON + LEFT]));
        assert_eq!(shown(HEAL), Some(vec![FIRST_ICON + key(b'R')]));
    }

    #[test]
    fn a_routed_key_goes_before_the_actions_own() {
        let table = KeyTable::new(rows());
        let routed = |action| (action == JUMP).then_some(key(b'E'));
        assert_eq!(icons_of(&[JUMP], &table, &[ON_FOOT], routed, |_, _| None, &art(&table)), Some(vec![FIRST_ICON + key(b'E')]));
        assert_eq!(icons_of(&[HEAL], &table, &[ON_FOOT], routed, |_, _| None, &art(&table)), Some(vec![FIRST_ICON + key(b'R')]));
    }

    #[test]
    fn a_stick_is_the_mouse_or_the_four_keys_of_a_context_on() {
        let table = KeyTable::new(rows());
        assert!(matches!(table.stick(Stick::Right, &[ON_FOOT]), Some(Shown::Button(Some(MOUSE_X | MOUSE_Y)))));
        let wasd = [Some(key(b'W')), Some(key(b'A')), Some(key(b'S')), Some(key(b'D'))];
        assert_eq!(table.stick(Stick::Left, &[MENU, ON_FOOT]), Some(Shown::Axis(wasd)));
        assert_eq!(table.stick(Stick::Left, &[MENU]), None);
    }

    #[test]
    fn a_prompt_never_shows_more_icons_than_the_titles_list_holds() {
        let many: Vec<KeyRow> = (0..9).map(|n| button(n, [Some(key(b'A') + n), None], ON_FOOT)).collect();
        let table = KeyTable::new(many);
        let shown = icons_of(&(0..9).collect::<Vec<_>>(), &table, &[ON_FOOT], |_| None, |_, _| None, &art(&table)).unwrap();
        assert_eq!(shown, (0..6).map(|n| FIRST_ICON + key(b'A') + n).collect::<Vec<_>>());
    }

    #[test]
    fn only_our_icons_that_need_one_have_a_round_cap() {
        let table = KeyTable::new(rows());
        let art = art(&table);
        assert_eq!(round_of(FIRST_ICON + key(b'E'), &art), Some(FIRST_ROUND_ICON + key(b'E')));
        assert_eq!(round_of(UNBOUND_ICON, &art), Some(ROUND_UNBOUND_ICON));
        for &group in art.groups.values() {
            assert!(round_of(group, &art).is_some_and(|round| round >= FIRST_ROUND_GROUP_ICON));
        }
        for icon in (0..64).chain([FIRST_ICON + 0x1000, FIRST_ICON + SCROLL_ICON, 10_003, MOUSE_MOVE_ICON, MOUSE_CIRCLE_ICON]) {
            assert_eq!(round_of(icon, &art), None, "icon {icon}");
        }
        for round in art.round.clone() {
            assert_eq!(round_of(round, &art), None, "a round cap is not made round again");
        }
    }

    fn reach(contours: &[Contour]) -> f64 {
        contours.iter().flat_map(Contour::points).map(|p| f64::from(p.x - 640).hypot(f64::from(p.y - 640))).fold(0.0, f64::max)
    }

    #[test]
    fn what_stands_in_the_hold_ring_ends_inside_it() {
        // The ring's inner edge.
        const RING: f64 = 640.0;
        let glyphs = glyphs();
        let wide = KeyTable::new(rows()).groups();
        assert!(!wide.is_empty());
        assert!(reach(&[super::super::cap()]) > RING, "a square cap does not fit, or no round one would be needed");
        {
            let contour = disc();
            let end = match contour.edges.last().unwrap() {
                Edge::Line(to) | Edge::Curve { to, .. } => *to,
            };
            assert_eq!(end, contour.start, "a closed outline");
            // The controls of the curves lie outside the circle they bend to.
            assert!(contour.edges.iter().all(|edge| {
                let (Edge::Line(to) | Edge::Curve { to, .. }) = edge;
                f64::from(to.x - 640).hypot(f64::from(to.y - 640)) < RING
            }));
        }
        for key in 0..KEYS {
            let ink = key_label_contours(key, &glyphs).unwrap();
            assert!(reach(&ink) < ROUND_RADIUS_TWIPS, "{key:#x} {}", reach(&ink));
        }
        for axis in wide {
            let (caps, ink) = group_contours(layout(axis).unwrap(), &glyphs).unwrap();
            let (caps, ink) = fitted_in_ring(&caps, &ink);
            assert!(reach(&caps) < RING && reach(&ink) < RING);
        }
        let circle = mouse_icons::circle_layers();
        assert!(reach(&circle.casing) < RING, "{}", reach(&circle.casing));
    }

    #[test]
    fn a_small_sign_stays_small_and_where_a_key_has_it() {
        let glyphs = glyphs();
        let rows = |text| {
            let ink = text_contours(text, &glyphs).unwrap();
            let y: Vec<i32> = ink.iter().flat_map(Contour::points).map(|p| p.y).collect();
            (*y.iter().min().unwrap(), *y.iter().max().unwrap())
        };
        let (quote, comma, letter) = (rows("'"), rows(","), rows("W"));
        assert!(quote.1 < 640 && comma.0 > 640, "above and below the middle: {quote:?} {comma:?}");
        assert!((quote.1 - quote.0) * 2 < letter.1 - letter.0, "{quote:?} {letter:?}");
    }

    #[test]
    fn every_picture_stays_in_its_cell() {
        let glyphs = glyphs();
        for axis in KeyTable::new(rows()).groups() {
            let (caps, ink) = group_contours(layout(axis).unwrap(), &glyphs).unwrap();
            for p in caps.iter().chain(&ink).flat_map(Contour::points) {
                assert!((0..=CELL_TWIPS).contains(&p.x) && (0..=CELL_TWIPS).contains(&p.y), "{axis:?} {p:?}");
            }
        }
    }

    #[test]
    fn the_icon_movie_takes_the_pictures_under_names_of_their_own() {
        let original = icon_movie(&known_icons());
        let movie = gfx::Movie::parse(&original).unwrap();
        let (pictures, _) = draw(&KeyTable::new(rows()), &every_source(), &glyphs());
        let count = pictures.len();
        assert!(count > 200, "{count}");
        let numbers: HashSet<u32> = pictures.iter().map(|(number, _)| *number).collect();
        assert_eq!(numbers.len(), count, "two pictures share a number");
        // The kinds of other prompts of ours, and what a class number can hold.
        assert!(numbers.iter().all(|&n| n > 10_014 && n < 0xFFFF));
        let named: Vec<_> = pictures.into_iter().map(|(n, shapes)| (format!("Main_Button_{n}"), shapes)).collect();
        let grown = movie.append_symbols(&named).unwrap();
        assert_eq!(gfx::Movie::parse(&grown).unwrap().classes().unwrap().len(), movie.classes().unwrap().len() + count);
    }

    /// Draws the caps with this computer's font into
    /// `LARP_TEST_PICTURES\native-prompts.ppm`, to be looked at.
    #[cfg(windows)]
    #[test]
    #[ignore = "writes a picture for a person to look at"]
    fn a_sheet_of_the_pictures() {
        const SIDE: usize = 128;
        const COLUMNS: usize = 12;
        type Layers = Vec<([u8; 3], Vec<Contour>)>;
        let folder = std::env::var_os("LARP_TEST_PICTURES").expect("LARP_TEST_PICTURES names a folder");
        let fonts = super::super::font::Fonts::open();
        let glyphs: HashMap<char, Glyph> = (0..KEYS)
            .filter_map(parameter_label)
            .flat_map(|text| text.chars().collect::<Vec<_>>())
            .chain("ÖÉß^´".chars())
            .filter_map(|c| Some((c, fonts.glyph(c)?)))
            .collect();
        let (white, black, pink) = ([255; 3], [0; 3], [255, 62, 165]);
        let caps = |cap: Contour, ink: Vec<Contour>| vec![(white, vec![cap]), (black, ink)];
        let mut cells: Vec<Layers> = Vec::new();
        let keys: Vec<u32> = [b'W', b'E', b'8']
            .map(key)
            .into_iter()
            .chain([0x08, 0x09, 0x0D, 0x13, 0x14, 0x1B, 0x20, 0x21, 0x22, 0x2C, 0x2E, 0x26, 0x5D, 0x61, 0x6B, 0x7B, 0x90, 0x91])
            .chain([0xA0, 0xA1, 0xA2, 0xA3, 0xA5, 0xBA, 0xC0, 0xDE, 0xE2, 0xFD])
            .collect();
        for &key in &keys {
            let ink = key_label_contours(key, &glyphs).unwrap();
            cells.push(caps(super::super::cap(), ink.clone()));
            cells.push(caps(disc(), ink));
        }
        for letter in ["Ö", "É", "ß", "^", "´", ",", ".", "-"] {
            cells.push(caps(super::super::cap(), text_contours(letter, &glyphs).unwrap()));
        }
        for layout in [
            Layout::Cluster([b'W', b'A', b'S', b'D'].map(key)),
            Layout::Cluster([0x26, 0x25, 0x28, 0x27]),
            Layout::Cluster([0x68, 0x64, 0x65, 0x66]),
            Layout::Above([key(b'W'), key(b'S')]),
            Layout::Beside([key(b'A'), key(b'D')]),
            Layout::Beside([0xA0, 0xA3]),
        ] {
            let (caps, ink) = group_contours(layout, &glyphs).unwrap();
            let (small_caps, small_ink) = fitted_in_ring(&caps, &ink);
            cells.push(vec![(white, caps), (black, ink)]);
            cells.push(vec![(white, small_caps), (black, small_ink)]);
        }
        for layers in [
            mouse_icons::move_layers(MouseMove::Horizontal),
            mouse_icons::move_layers(MouseMove::Vertical),
            mouse_icons::move_layers(MouseMove::All),
            mouse_icons::circle_layers(),
        ] {
            cells.push(vec![(black, layers.casing), (white, layers.inactive), (pink, layers.active)]);
        }
        let rows = cells.len().div_ceil(COLUMNS);
        let (width, height) = (COLUMNS * SIDE, rows * SIDE);
        let mut pixels = vec![[96u8, 110, 120]; width * height];
        for (at, layers) in cells.iter().enumerate() {
            for (color, contours) in layers {
                let lines = flattened(contours);
                for y in 0..SIDE {
                    for x in 0..SIDE {
                        let covered = covered(&lines, x, y, SIDE);
                        let pixel = &mut pixels[(at / COLUMNS * SIDE + y) * width + at % COLUMNS * SIDE + x];
                        for (old, new) in pixel.iter_mut().zip(color) {
                            *old = (f64::from(*old) * (1.0 - covered) + f64::from(*new) * covered).round() as u8;
                        }
                    }
                }
            }
        }
        let mut file = format!("P6\n{width} {height}\n255\n").into_bytes();
        file.extend(pixels.iter().flatten());
        std::fs::write(std::path::Path::new(&folder).join("native-prompts.ppm"), file).unwrap();
    }

    #[cfg(windows)]
    fn flattened(contours: &[Contour]) -> Vec<[f64; 4]> {
        let point = |p: Point| [f64::from(p.x), f64::from(p.y)];
        let mut lines = Vec::new();
        for contour in contours {
            let mut from = point(contour.start);
            for edge in &contour.edges {
                let (control, to) = match *edge {
                    Edge::Line(to) => (None, point(to)),
                    Edge::Curve { control, to } => (Some(point(control)), point(to)),
                };
                let start = from;
                for step in 1..=8 {
                    let t = f64::from(step) / 8.0;
                    let c = control.unwrap_or([(start[0] + to[0]) / 2.0, (start[1] + to[1]) / 2.0]);
                    let next: [f64; 2] = std::array::from_fn(|i| {
                        (1.0 - t).powi(2) * start[i] + 2.0 * t * (1.0 - t) * c[i] + t * t * to[i]
                    });
                    lines.push([from[0], from[1], next[0], next[1]]);
                    from = next;
                }
            }
        }
        lines
    }

    /// How much of the pixel the lines enclose, holes running the other way.
    #[cfg(windows)]
    fn covered(lines: &[[f64; 4]], x: usize, y: usize, side: usize) -> f64 {
        const PARTS: usize = 3;
        let scale = f64::from(CELL_TWIPS) / side as f64;
        let mut inside = 0;
        for part in 0..PARTS * PARTS {
            let px = (x as f64 + ((part % PARTS) as f64 + 0.5) / PARTS as f64) * scale;
            let py = (y as f64 + ((part / PARTS) as f64 + 0.5) / PARTS as f64) * scale;
            let mut winding = 0;
            for &[x0, y0, x1, y1] in lines {
                if (y0 <= py) != (y1 <= py) && x0 + (py - y0) / (y1 - y0) * (x1 - x0) > px {
                    winding += if y1 > y0 { 1 } else { -1 };
                }
            }
            inside += usize::from(winding != 0);
        }
        inside as f64 / (PARTS * PARTS) as f64
    }
}
