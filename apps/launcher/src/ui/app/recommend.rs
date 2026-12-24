// SPDX-License-Identifier: GPL-3.0-or-later
//! "Use recommended settings": the review, writing what the player agreed to, and
//! putting the values from before back.

use super::{App, Confirm, NoticeKind};
use crate::core::config::ConsoleProfile;
use crate::core::recommend::{self, Item, Review, Slot};
use crate::core::replaced::{At, Back, Files, Group, Record, Write};
use crate::core::settings_schema::{self, Target};
use crate::core::{config, failpoint, saves};
use std::collections::BTreeSet;

/// The variable for the texture detail of F10's file.
pub(super) const TEXTURE_DETAIL: &str = "LARP_TEXTURE_DETAIL";

/// Said when only a part was written.
const CUT_SHORT: &str = "\"Put my settings back\" in Settings returns them to what they were.";

impl App {
    /// Looks at the card and shows what would change. Nothing is written.
    pub fn review_recommended(&mut self) {
        match self.build_review() {
            Err((kind, why)) => self.notify(kind, why),
            Ok(review) if review.items.is_empty() => {
                self.notify(NoticeKind::Success, recommend::text("recommend.none"));
            }
            Ok(review) => self.recommended = Some(review),
        }
    }

    /// The review from the files, overrides and folders as they are at this moment, or
    /// why there is none.
    fn build_review(&mut self) -> Result<Review, (NoticeKind, String)> {
        let error = |why: &str| (NoticeKind::Error, why.to_owned());
        let Some(game) = self.game.as_ref().map(|g| g.exe.clone()) else {
            return Err(error("Choose your game folder first (Settings)."));
        };
        if self.game_open() {
            return Err(error(Self::GAME_OPEN));
        }
        self.reload_files();
        let Some(folders) = self.settings_folders.clone() else {
            return Err(error(
                "The game's MicrosoftGame.config could not be read, so the launcher does not know which settings are this game's.",
            ));
        };
        let hardware = self
            .gpu
            .primary()
            .and_then(|card| recommend::hardware(card, &self.sys, self.monitor, self.os));
        let Some(hardware) = hardware else {
            return Err((
                NoticeKind::Info,
                "The launcher cannot tell for certain which model your graphics card is and how much memory it has. In the game, F10 has the same: Recommend settings for my PC.".to_owned(),
            ));
        };
        let proposal = larp_recommend::propose(&hardware, None);
        if proposal.lines.is_empty() {
            let why = recommend::no_settings(&proposal.advice);
            return Err((NoticeKind::Info, format!("{}: {why}", self.gpu.summary())));
        }
        // As in the first setup: the two consoles do not share all they keep, so with
        // saves the player ticks the other console, not the launcher.
        let saves = saves::any(&self.places().data);
        // What the small graphics card profile sets while it is on needs no choice of
        // the player's.
        let profile = self.small_card_on();
        let items = larp_recommend::changes(&proposal, &|_, key| self.value_now(key))
            .into_iter()
            .filter(|c| !profile || larp_recommend::small_card(c.line.key).is_none())
            .map(|change| {
                let ask = saves && change.line.key == "console";
                Item {
                    left: self.left_alone(change.line.key),
                    on: !ask,
                    note: ask.then_some(
                        "Not ticked, because you already have saves and the two consoles do not share all they keep.",
                    ),
                    change,
                }
            })
            .collect();
        Ok(Review {
            card: self.gpu.summary(),
            items,
            game,
            folders,
            saves,
            again: None,
        })
    }

    /// What is set for a line of the table, as the table spells it.
    fn value_now(&self, key: &str) -> String {
        recommend::slots(key)
            .iter()
            .filter_map(|slot| self.slot_value(slot))
            .find(|v| v != "default")
            .unwrap_or_default()
    }

    /// Why the launcher must not or cannot change a line, if so.
    fn left_alone(&self, key: &str) -> Option<String> {
        recommend::slots(key).iter().find_map(|slot| {
            let setting = match slot {
                Slot::Row(setting) => setting,
                Slot::Line(_, line) if line == "texture_detail" => {
                    return self.texture_detail_fixed();
                }
                _ => return None,
            };
            if setting.target == Target::Options {
                return self.write_blocked(Target::Options);
            }
            self.setting_overruled(setting).or_else(|| {
                let value = self.setting_value(setting)?;
                (!setting.accepts(&value))
                    .then(|| format!("{value} was set by hand, so it is left as it is."))
            })
        })
    }

    /// The variable wins over F10's file, and the launcher has no row for it.
    fn texture_detail_fixed(&self) -> Option<String> {
        let own = self
            .env
            .get(TEXTURE_DETAIL)
            .is_some_and(|v| !v.trim().is_empty())
            .then(|| self.variables_file());
        let by = own.or_else(|| {
            let found = self.set_elsewhere.iter().find(|(k, _)| *k == TEXTURE_DETAIL);
            found.map(|(_, by)| *by)
        })?;
        Some(format!("{TEXTURE_DETAIL} in {by} sets it, so it is left as it is."))
    }

    fn slot_value(&self, slot: &Slot) -> Option<String> {
        match slot {
            Slot::Console => Some(
                match self.cfg.profile {
                    ConsoleProfile::SeriesX => "series-x",
                    ConsoleProfile::SeriesS => "series-s",
                }
                .to_owned(),
            ),
            Slot::Row(setting) => self.setting_value(setting),
            Slot::Line(store, key) => self.game_settings.as_ref()?.line(*store, key),
        }
    }

    /// Changes the lines of one slot in `files`: the one that holds the choice, and for
    /// a choice that moves to F10's file the variable that would win over it.
    fn stage(
        &self,
        files: &mut Files,
        slot: &Slot,
        value: Option<&str>,
    ) -> Result<Vec<Write>, String> {
        let mut writes = Vec::new();
        match slot {
            // Kept in the launcher's own settings, not in a file of LARP's.
            Slot::Console => {}
            Slot::Line(store, key) => writes.push(files.set((*store).into(), key, value)?),
            Slot::Row(setting) => {
                if let Some(entry) = self.in_game_file(setting) {
                    let text = value.map(|v| entry.written(v)).transpose()?;
                    writes.push(files.set(entry.store.into(), entry.key, text.as_deref())?);
                    if setting.file_on(self.os) == Some(Target::Env) {
                        writes.push(files.set(At::Variables, setting.key, None)?);
                    }
                } else {
                    let file = match setting.file_on(self.os) {
                        Some(Target::Env) => At::Variables,
                        Some(Target::Options) => At::Options,
                        _ => return Err(format!("{}: {}", setting.label, settings_schema::NOT_ON_LINUX)),
                    };
                    if value.is_some_and(|v| !setting.accepts(v)) {
                        return Err(format!("{value:?} is not a value {} accepts.", setting.label));
                    }
                    writes.push(files.set(file, setting.key, value)?);
                }
            }
        }
        Ok(writes.into_iter().flatten().collect())
    }

    /// Sets the lines of the review that are ticked. If anything is not as the player
    /// saw it, nothing is written and the review is shown again.
    pub fn apply_recommended(&mut self, seen: &Review) {
        let mut review = match self.build_review() {
            Ok(review) => review,
            Err((kind, why)) => {
                self.notify(kind, why);
                return;
            }
        };
        if let Some(why) = review.differs(seen) {
            if review.items.is_empty() {
                let none = recommend::text("recommend.none");
                self.notify(NoticeKind::Info, format!("{why} Nothing was set. {none}"));
            } else {
                review.keep_ticks(seen);
                review.again = Some(why);
                self.recommended = Some(review);
            }
            return;
        }
        let done = self.set_lines(seen);
        self.reload_files();
        match done {
            Ok(0) => {}
            Ok(count) => self.notify(
                NoticeKind::Success,
                format!("Recommended settings set: {count}. They count at the next start. \"Put my settings back\" in Settings undoes this."),
            ),
            Err(e) => self.notify(NoticeKind::Error, e),
        }
    }

    fn set_lines(&mut self, review: &Review) -> Result<usize, String> {
        let mut files = Files::new(&review.folders, self.os);
        let mut record = Record {
            folders: review.folders.clone(),
            pending: true,
            console: None,
            groups: Vec::new(),
        };
        let mut console = None;
        let mut count = 0;
        for item in review.items.iter().filter(|i| i.on && i.left.is_none()) {
            let line = item.change.line;
            if line.key == "console" {
                let to = match line.value {
                    "series-s" => ConsoleProfile::SeriesS,
                    _ => ConsoleProfile::SeriesX,
                };
                console = Some((self.cfg.profile, to));
            } else {
                let value = (line.value != "default").then_some(line.value);
                let mut writes = Vec::new();
                for slot in recommend::slots(line.key) {
                    writes.extend(self.stage(&mut files, &slot, value)?);
                }
                record.groups.push(Group {
                    key: line.key.to_owned(),
                    writes,
                });
            }
            count += 1;
        }
        if count == 0 {
            return Ok(0);
        }
        // The game need not ask the same question at its first start.
        let asked = files.set(At::Menu, recommend::ASKED, Some("done"))?;
        record.groups.push(Group {
            key: recommend::ASKED.to_owned(),
            writes: asked.into_iter().collect(),
        });

        // The way back is on disk before the first file changes.
        self.cfg.recommended_undo.push(record);
        if let Err(e) = self.save_cfg_checked("record") {
            self.cfg.recommended_undo.pop();
            return Err(format!("{e} Nothing was changed."));
        }
        let written = if self.game_open() {
            Err((false, Self::GAME_OPEN.to_owned()))
        } else {
            files.save()
        };
        match written {
            Ok(()) => {}
            Err((false, e)) => {
                self.cfg.recommended_undo.pop();
                self.save_cfg();
                return Err(e);
            }
            Err((true, e)) => return Err(format!("{e} {CUT_SHORT}")),
        }
        let before = self.cfg.clone();
        if let Some((_, to)) = console {
            self.cfg.profile = to;
        }
        if let Some(record) = self.cfg.recommended_undo.last_mut() {
            record.pending = false;
            record.console = console;
        }
        if let Err(e) = self.save_cfg_checked("done") {
            self.cfg = before;
            return Err(format!("{e} {CUT_SHORT}"));
        }
        Ok(count)
    }

    /// Saves the launcher's own settings and reads them back: what is to be put back is
    /// in there, so nothing else may change when this fails.
    fn save_cfg_checked(&self, step: &str) -> Result<(), String> {
        let path = self.dirs.config_file();
        if self.settings_frozen {
            return Err(format!(
                "{} could not be read at the start, so the launcher cannot note there what to put back.",
                path.display()
            ));
        }
        failpoint::check("save", step)
            .and_then(|_| self.cfg.save(&self.dirs))
            .map_err(|e| format!("Could not write {}: {e}.", path.display()))?;
        match config::read_json_strict::<config::Config>(&path) {
            Ok(Some(saved))
                if saved.profile == self.cfg.profile
                    && saved.recommended_undo == self.cfg.recommended_undo =>
            {
                Ok(())
            }
            _ => Err(format!("{} was not saved as it should be.", path.display())),
        }
    }

    /// The newest record of this installation and profile.
    fn last_record(&self) -> Option<usize> {
        let here = self.settings_folders.as_ref()?;
        let records = &self.cfg.recommended_undo;
        records.iter().rposition(|r| r.folders == *here)
    }

    /// Whether there is something to put back in the folders in use.
    pub fn undo_offered(&self) -> bool {
        self.last_record().is_some()
    }

    /// Tells the player when setting or putting back did not get to its end.
    pub(super) fn say_if_cut_short(&mut self) {
        let last = self.last_record().map(|i| &self.cfg.recommended_undo[i]);
        if last.is_some_and(|r| r.pending) {
            self.notify(
                NoticeKind::Error,
                format!("The recommended settings were changed only in part. {CUT_SHORT}"),
            );
        }
    }

    /// The console after everything is put back. There is one for all folders, so it
    /// stays as it is from the first record that the player has changed it after, or
    /// that belongs to other folders: that one was the later choice.
    fn console_before(&self) -> ConsoleProfile {
        let here = self.settings_folders.as_ref();
        let records = self.cfg.recommended_undo.iter().rev();
        records
            .filter_map(|r| Some((&r.folders, r.console?)))
            .try_fold(self.cfg.profile, |at, (folders, (was, now))| {
                if Some(folders) == here && at == now {
                    Ok(was)
                } else {
                    Err(at)
                }
            })
            .unwrap_or_else(|at| at)
    }

    /// Puts back what the recommendation replaced. Asks first when that changes the
    /// console of a player with saves.
    pub fn undo_recommended(&mut self) {
        self.reload_files();
        if self.undo_offered()
            && self.console_before() != self.cfg.profile
            && saves::any(&self.places().data)
        {
            self.confirm = Some(Confirm::PutSettingsBack);
        } else {
            self.put_settings_back();
        }
    }

    /// A choice the player has changed since keeps the newer value, whatever older
    /// records say of it.
    pub(super) fn put_settings_back(&mut self) {
        self.reload_files();
        let (mut back, mut newer) = (BTreeSet::new(), BTreeSet::new());
        let mut done = Ok(());
        // The newest first, and each as a whole, so that a failure leaves a record that
        // says what the files have.
        while let Some(i) = self.last_record() {
            done = self.put_record_back(i, &mut back, &mut newer);
            if done.is_err() {
                break;
            }
        }
        self.reload_files();
        if let Err(e) = done {
            self.notify(NoticeKind::Error, e);
            return;
        }
        let named = |keys: &BTreeSet<String>| -> Vec<&'static str> {
            let labels = keys.iter().map(|k| recommend::label(k));
            labels.filter(|l| !l.is_empty()).collect()
        };
        let mut said = format!(
            "Settings put back to what they were: {}.",
            named(&back).len()
        );
        newer.retain(|key| !back.contains(key));
        if !newer.is_empty() {
            said.push_str(&format!(
                " Changed since or not known to be ours, and left as they are: {}.",
                named(&newer).join(", ")
            ));
        }
        self.notify(NoticeKind::Success, said);
    }

    fn put_record_back(
        &mut self,
        i: usize,
        back: &mut BTreeSet<String>,
        newer: &mut BTreeSet<String>,
    ) -> Result<(), String> {
        let before = self.cfg.clone();
        let mut record = before.recommended_undo[i].clone();
        let mut files = Files::new(&record.folders, self.os);
        let mut kept = Vec::new();
        let mut own = BTreeSet::new();
        for group in std::mem::take(&mut record.groups) {
            match files.put_back(&group, record.pending)? {
                Back::Newer => {
                    own.insert(group.key);
                    continue;
                }
                Back::Done => {
                    back.insert(group.key.clone());
                }
                Back::Nothing => {}
            }
            kept.push(group);
        }
        // There is one console for all folders, so a later record of others counts too.
        // Those of these folders are gone by now.
        let set_later = before.recommended_undo[i + 1..].iter().any(|r| r.console.is_some());
        let own_console = record
            .console
            .is_some_and(|(_, now)| set_later || now != self.cfg.profile);
        if own_console {
            record.console = None;
        }
        // Until all files are written, any of these lines may be as it was or as it is
        // to be. What stays as the player has it is no longer in the record, nor in an
        // older one, which may have set the very value the player has chosen now.
        record.groups = kept;
        record.pending = true;
        let console = record.console;
        for older in &mut self.cfg.recommended_undo[..i] {
            if older.folders == record.folders {
                older.groups.retain(|group| !own.contains(&group.key));
            }
            if own_console {
                older.console = None;
            }
        }
        self.cfg.recommended_undo[i] = record;
        newer.append(&mut own);
        if own_console {
            newer.insert("console".to_owned());
        }
        if let Err(e) = self.save_cfg_checked("undo") {
            self.cfg = before;
            return Err(format!("{e} Nothing was changed."));
        }
        let written = if self.game_open() {
            Err((false, Self::GAME_OPEN.to_owned()))
        } else {
            files.save()
        };
        if let Err((any, e)) = written {
            if any {
                return Err(format!("{e} {CUT_SHORT}"));
            }
            self.cfg = before;
            self.save_cfg();
            return Err(e);
        }
        let half = self.cfg.clone();
        self.cfg.recommended_undo.remove(i);
        if let Some((was, _)) = console {
            self.cfg.profile = was;
            back.insert("console".to_owned());
        }
        if let Err(e) = self.save_cfg_checked("undone") {
            self.cfg = half;
            return Err(format!("{e} {CUT_SHORT}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Os;
    use crate::core::gamesettings::{GameFile, Store};
    use crate::core::gpu::{Adapter, GpuInfo, Vendor};
    use crate::core::net::Net;
    use crate::core::ziputil::temp_dir;
    use crate::demo;
    use std::fs;
    use std::path::{Path, PathBuf};

    const SETTINGS: &str = "; mine\n[picture]\nresolution = 3840x2160 ; big\nupscaler_mode = native ; for photos\nhdr = on\n";
    const MENU: &str = "display_mode = borderless\nstream_budget = 6000\nstyle = new\n";
    const OPTIONS: &str = "frame_rate = 30\r\n; my cap\r\nstream_budget = 5000 ; tried\r\nwave_lanes = 2";
    const VARIABLES: &str = "# mine\nLARP_UPSCALER_SCALE=quality\nLARP_DLSS_PRESET=K\n";

    struct Fixture {
        demo: demo::Demo,
        app: App,
    }

    fn card(name: &str, gb: u64) -> GpuInfo {
        GpuInfo::from_adapters(vec![Adapter {
            name: format!("NVIDIA GeForce RTX {name}"),
            vendor: Vendor::Nvidia,
            vram: gb << 30,
            driver: String::new(),
        }])
    }

    fn start(demo: &demo::Demo) -> App {
        let mut app = App::new(demo.dirs.clone(), Net::new(true), card("3070", 8));
        app.dry_open = true;
        app.os = Os::Windows;
        app.reload_files();
        app
    }

    /// The choice of the upscaler is in user.env and F10's file, that of the budget in
    /// options.ini and F10's other file.
    fn fixture(tag: &str) -> Fixture {
        let demo = demo::build(&temp_dir(tag));
        let app = App::new(demo.dirs.clone(), Net::new(true), GpuInfo::default());
        // The demo made its profile in the host's data folder.
        if app.os != Os::Windows {
            fs::rename(app.data_dir(), demo.larp_root.join("data")).unwrap();
        }
        let all = [SETTINGS, MENU, OPTIONS, VARIABLES];
        for (path, text) in files(&demo.larp_root).iter().zip(all) {
            fs::write(path, text).unwrap();
        }
        let app = start(&demo);
        Fixture { demo, app }
    }

    fn files(larp: &Path) -> [PathBuf; 4] {
        let profile = larp.join("data").join(demo::PROFILE);
        [
            profile.join("settings.ini"),
            profile.join("menu_style.ini"),
            larp.join("options.ini"),
            larp.join("user.env"),
        ]
    }

    fn texts(larp: &Path) -> [String; 4] {
        files(larp).map(|f| fs::read_to_string(f).unwrap())
    }

    fn originals() -> [String; 4] {
        [SETTINGS, MENU, OPTIONS, VARIABLES].map(str::to_owned)
    }

    /// The review with every line ticked, the console too.
    fn reviewed(app: &mut App) -> Review {
        app.review_recommended();
        let mut review = app.recommended.take().expect("there is something to change");
        review.items.iter_mut().for_each(|i| i.on = true);
        review
    }

    fn set_all(app: &mut App) {
        let review = reviewed(app);
        app.apply_recommended(&review);
    }

    fn said(app: &App) -> &str {
        &app.notices.last().expect("a notice").text
    }

    #[test]
    fn everything_goes_back_byte_for_byte() {
        let mut f = fixture("rec-back");
        set_all(&mut f.app);
        assert_eq!(f.app.cfg.profile, ConsoleProfile::SeriesS);
        let set = texts(&f.demo.larp_root);
        for (now, before) in set.iter().zip(originals()) {
            assert_ne!(*now, before);
        }
        assert!(set[0].contains("upscaler_mode = balanced ; for photos\n"), "{}", set[0]);
        assert_eq!(set[3], "# mine\nLARP_DLSS_PRESET=K\n");
        assert!(!f.app.cfg.recommended_undo[0].pending);
        let mut app = start(&f.demo);
        app.put_settings_back();
        assert_eq!(texts(&f.demo.larp_root), originals());
        assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);
        assert!(!app.undo_offered());
    }

    /// The profile sets these lines itself, and the player's own values are kept for
    /// when it is off.
    #[test]
    fn nothing_the_small_card_profile_holds_is_recommended() {
        let mut f = fixture("rec-small-card");
        fs::write(f.demo.larp_root.join("BUILD.txt"), "LarpCity v1.4-rc.4 - Windows\r\n").unwrap();
        let mut app = start(&f.demo);
        app.gpu = card("4050 Laptop GPU", 6);
        let switch = settings_schema::Setting::by_key("LARP_SMALL_CARD").unwrap();
        app.set_setting(switch, Some("1"));
        assert!(app.small_card_on());
        let before = texts(&f.demo.larp_root);
        app.review_recommended();
        assert!(app.recommended.is_none());
        assert_eq!(said(&app), recommend::text("recommend.none"));
        assert_eq!(texts(&f.demo.larp_root), before);

        app.set_setting(switch, None);
        f.app = app;
        let keys: Vec<_> = reviewed(&mut f.app).items.iter().map(|i| i.change.line.key).collect();
        assert_eq!(keys, ["console", "resolution", "texture_detail", "stream_budget"]);
    }

    #[test]
    fn setting_that_is_cut_short_can_be_put_back_after_the_next_start() {
        for (place, changed) in [
            ("save record", false),
            ("write settings.ini", false),
            ("written settings.ini", true),
            ("write menu_style.ini", true),
            ("written menu_style.ini", true),
            ("write options.ini", true),
            ("written options.ini", true),
            ("write user.env", true),
            ("written user.env", true),
            ("save done", true),
        ] {
            let mut f = fixture("rec-cut");
            let review = reviewed(&mut f.app);
            failpoint::arm(&[place]);
            f.app.apply_recommended(&review);
            failpoint::disarm();
            assert!(said(&f.app).contains(place), "{place}: {}", said(&f.app));
            assert_eq!(texts(&f.demo.larp_root) != originals(), changed, "{place}");
            assert_eq!(f.app.undo_offered(), changed, "{place}");

            let mut app = start(&f.demo);
            assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX, "{place}");
            assert_eq!(app.undo_offered(), changed, "{place}");
            let told = app.notices.iter().any(|n| n.text.contains("only in part"));
            // On another system the folders of this made-up one are known only later.
            assert!(told == changed || Os::current() != Os::Windows, "{place}");
            app.put_settings_back();
            assert_eq!(texts(&f.demo.larp_root), originals(), "{place}");
            assert!(app.cfg.recommended_undo.is_empty(), "{place}");
        }
    }

    #[test]
    fn putting_back_that_is_cut_short_is_finished_the_next_time() {
        for place in [
            "save undo",
            "write settings.ini",
            "written settings.ini",
            "written menu_style.ini",
            "written options.ini",
            "written user.env",
            "save undone",
        ] {
            let mut f = fixture("rec-back-cut");
            set_all(&mut f.app);
            failpoint::arm(&[place]);
            f.app.put_settings_back();
            failpoint::disarm();
            assert!(said(&f.app).contains(place), "{place}: {}", said(&f.app));
            let mut app = start(&f.demo);
            assert_eq!(app.cfg.profile, ConsoleProfile::SeriesS, "{place}");
            assert!(app.undo_offered(), "{place}");
            app.put_settings_back();
            assert_eq!(texts(&f.demo.larp_root), originals(), "{place}");
            assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX, "{place}");
            assert!(app.cfg.recommended_undo.is_empty(), "{place}");
        }
    }

    #[test]
    fn a_second_recommendation_that_is_cut_short_leads_back_to_the_first_values() {
        let mut f = fixture("rec-second-cut");
        set_all(&mut f.app);
        f.app.gpu = card("4080", 16);
        let review = reviewed(&mut f.app);
        failpoint::arm(&["written settings.ini"]);
        f.app.apply_recommended(&review);
        failpoint::disarm();
        assert_eq!(f.app.cfg.recommended_undo.len(), 2);
        let mut app = start(&f.demo);
        app.put_settings_back();
        assert_eq!(texts(&f.demo.larp_root), originals());
        assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);
    }

    #[test]
    fn a_choice_changed_since_stays_in_both_of_its_files() {
        for cut in [None, Some("written user.env")] {
            let mut f = fixture("rec-newer");
            let review = reviewed(&mut f.app);
            failpoint::arm(cut.as_slice());
            f.app.apply_recommended(&review);
            failpoint::disarm();
            let [settings, menu, options, variables] = files(&f.demo.larp_root);
            // One of the two lines of the budget, and one of the two of the upscaler.
            let own_menu = format!("{}stream_budget = 4000\n", fs::read_to_string(&menu).unwrap());
            fs::write(&menu, &own_menu).unwrap();
            let own_variables = "# mine\nLARP_UPSCALER_SCALE=performance\n";
            fs::write(&variables, own_variables).unwrap();
            let options_now = fs::read_to_string(&options).unwrap();
            let mut app = start(&f.demo);
            app.put_settings_back();
            assert!(said(&app).contains("left as they are"), "{}", said(&app));
            assert_eq!(fs::read_to_string(&options).unwrap(), options_now);
            assert_eq!(fs::read_to_string(&variables).unwrap(), own_variables);
            let menu_now = fs::read_to_string(&menu).unwrap();
            assert!(menu_now.contains("stream_budget = 4000\n"), "{menu_now}");
            let settings_now = fs::read_to_string(&settings).unwrap();
            assert!(settings_now.contains("upscaler_mode = balanced"), "{settings_now}");
            // The other choices did go back.
            assert!(settings_now.contains("resolution = 3840x2160 ; big"), "{settings_now}");
            assert!(!settings_now.contains("texture_detail"), "{settings_now}");
        }
    }

    /// Two recommendations, native -> balanced -> quality and Series X -> S -> X, and
    /// then the player chooses what the first one had set.
    #[test]
    fn a_choice_made_since_is_kept_from_the_older_records_too() {
        for cut in [
            None,
            Some("save undo"),
            Some("write settings.ini"),
            Some("written settings.ini"),
            Some("written options.ini"),
            Some("save undone"),
        ] {
            let mut f = fixture("rec-chain");
            set_all(&mut f.app);
            f.app.gpu = card("4080", 16);
            set_all(&mut f.app);
            let (x, s) = (ConsoleProfile::SeriesX, ConsoleProfile::SeriesS);
            let records = &mut f.app.cfg.recommended_undo;
            assert_eq!(records.len(), 2);
            assert_eq!(records[0].console, Some((x, s)));
            // The table has no Series X for any card yet, so this one is made here.
            records[1].console = Some((s, x));
            let settings = &files(&f.demo.larp_root)[0];
            let second = fs::read_to_string(settings).unwrap();
            assert!(second.contains("upscaler_mode = quality ; for photos\n"), "{second}");
            let own = second.replace("upscaler_mode = quality", "upscaler_mode = balanced");
            fs::write(settings, own).unwrap();
            f.app.cfg.profile = s;
            f.app.save_cfg();
            let mut app = start(&f.demo);
            assert_eq!(app.console_before(), s);
            failpoint::arm(cut.as_slice());
            app.put_settings_back();
            failpoint::disarm();
            if let Some(place) = cut {
                assert!(said(&app).contains(place), "{place}: {}", said(&app));
                app = start(&f.demo);
                app.put_settings_back();
            }
            let mut expected = originals();
            expected[0] = SETTINGS.replace("= native", "= balanced");
            // The variable that would win over the player's choice stays out.
            expected[3] = "# mine\nLARP_DLSS_PRESET=K\n".to_owned();
            assert_eq!(texts(&f.demo.larp_root), expected, "{cut:?}");
            assert_eq!(app.cfg.profile, s, "{cut:?}");
            assert!(app.cfg.recommended_undo.is_empty(), "{cut:?}");
            if cut.is_none() {
                let (_, kept) = said(&app).split_once("left as they are: ").expect("what stays");
                assert!(kept.contains("Console") && kept.matches(',').count() == 1, "{kept}");
            }
        }
    }

    #[test]
    fn a_line_with_the_same_value_that_the_player_has_edited_stays() {
        let edits: [fn(&str) -> String; 3] = [
            |t| t.replace("balanced ; for photos", "balanced ; I like this one"),
            |t| t.replace("balanced ; for photos", "balanced"),
            |t| format!("{t}upscaler_mode = balanced\n"),
        ];
        for edit in edits {
            let mut f = fixture("rec-same");
            set_all(&mut f.app);
            let [settings, _, _, variables] = files(&f.demo.larp_root);
            let set = fs::read_to_string(&settings).unwrap();
            let own = edit(&set);
            assert_ne!(own, set);
            fs::write(&settings, &own).unwrap();
            f.app.put_settings_back();
            let now = fs::read_to_string(&settings).unwrap();
            let lines = |text: &str| -> Vec<String> {
                let own = text.lines().filter(|l| l.starts_with("upscaler_mode"));
                own.map(str::to_owned).collect()
            };
            assert_eq!(lines(&now), lines(&own));
            assert!(!fs::read_to_string(&variables).unwrap().contains("UPSCALER_SCALE"));
            assert!(now.contains("resolution = 3840x2160 ; big\n"), "{now}");
            assert!(said(&f.app).contains("left as they are"), "{}", said(&f.app));
        }
    }

    /// F10 ends every line with LF, and writes `menu_style.ini` sorted and trimmed.
    #[test]
    fn files_that_f10_has_written_anew_are_still_put_back() {
        let mut f = fixture("rec-f10");
        let [settings, menu, ..] = files(&f.demo.larp_root);
        fs::write(&settings, SETTINGS.replace('\n', "\r\n")).unwrap();
        fs::write(&menu, "stream_budget=6000\ncard_budget=9000\nstyle=new\n").unwrap();
        set_all(&mut f.app);
        let set = fs::read_to_string(&settings).unwrap();
        assert!(set.contains("upscaler_mode = balanced ; for photos\r\n"), "{set}");
        fs::write(&settings, set.replace("\r\n", "\n")).unwrap();
        let by_f10 = |text: String| {
            let entries = text.lines().filter_map(|l| l.split_once('='));
            let mut lines: Vec<_> = entries
                .map(|(k, v)| format!("{} = {}\n", k.trim(), v.trim()))
                .collect();
            lines.sort();
            lines.concat()
        };
        fs::write(&menu, by_f10(fs::read_to_string(&menu).unwrap())).unwrap();
        f.app.put_settings_back();
        assert!(!said(&f.app).contains("left as they are"), "{}", said(&f.app));
        let back = fs::read_to_string(&settings).unwrap();
        assert_eq!(back.replace("\r\n", "\n"), SETTINGS);
        assert_eq!(
            by_f10(fs::read_to_string(&menu).unwrap()),
            "card_budget = 9000\nstream_budget = 6000\nstyle = new\n"
        );
    }

    #[test]
    fn nothing_changes_when_the_launchers_own_settings_cannot_be_saved() {
        let mut f = fixture("rec-config");
        let review = reviewed(&mut f.app);
        let config = f.demo.dirs.config_file();
        let kept = fs::read(&config).unwrap();
        let unchanged = |app: &App| {
            assert_eq!(app.notices.last().unwrap().kind, NoticeKind::Error);
            assert_eq!(texts(&f.demo.larp_root), originals());
            assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);
            assert!(!app.undo_offered());
        };
        // A folder in its place: the file cannot be written.
        fs::remove_file(&config).unwrap();
        fs::create_dir(&config).unwrap();
        fs::write(config.join("in the way"), "").unwrap();
        f.app.apply_recommended(&review);
        unchanged(&f.app);
        fs::remove_dir_all(&config).unwrap();
        fs::write(&config, &kept).unwrap();
        f.app.settings_frozen = true;
        f.app.apply_recommended(&review);
        unchanged(&f.app);
        assert_eq!(fs::read(&config).unwrap(), kept);
        // Positive control.
        f.app.settings_frozen = false;
        f.app.apply_recommended(&review);
        assert!(f.app.undo_offered());
        // Nor does putting back begin then.
        let set = texts(&f.demo.larp_root);
        f.app.settings_frozen = true;
        f.app.put_settings_back();
        assert_eq!(texts(&f.demo.larp_root), set);
        assert!(f.app.undo_offered());
    }

    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap().flatten() {
            let (from, to) = (entry.path(), to.join(entry.file_name()));
            if from.is_dir() {
                copy(&from, &to);
            } else {
                fs::copy(&from, &to).unwrap();
            }
        }
    }

    #[test]
    fn another_installation_or_data_folder_is_never_put_back() {
        let mut f = fixture("rec-other");
        set_all(&mut f.app);
        // The same values in every file of the second installation.
        let other = f.demo.home.join("Second Larp");
        copy(&f.demo.larp_root, &other);
        let set = texts(&other);
        f.app.cfg.larp_root = other.to_string_lossy().into_owned();
        f.app.reload_files();
        assert!(!f.app.undo_offered());
        f.app.undo_recommended();
        f.app.put_settings_back();
        assert_eq!((texts(&other), texts(&f.demo.larp_root)), (set.clone(), set.clone()));

        // The first installation again, spelled another way, with other data.
        let again = f.demo.larp_root.join("bin").join("..");
        f.app.cfg.larp_root = again.to_string_lossy().into_owned();
        let variables = &files(&f.demo.larp_root)[3];
        fs::write(variables, format!("LARP_DATA_DIR={}\n", other.join("data").display())).unwrap();
        f.app.reload_files();
        assert!(!f.app.undo_offered());
        f.app.put_settings_back();
        assert_eq!(texts(&other), set);
        fs::write(variables, &set[3]).unwrap();
        f.app.reload_files();
        assert!(f.app.undo_offered());
        f.app.put_settings_back();
        assert_eq!(texts(&f.demo.larp_root), originals());
        assert_eq!(texts(&other), set);
    }

    /// Series S from the recommendation in one installation, X by hand, and S again from
    /// that in another: the first one's way back does not touch the later choice.
    #[test]
    fn the_console_set_later_in_another_installation_stays() {
        let (x, s) = (ConsoleProfile::SeriesX, ConsoleProfile::SeriesS);
        for cut in [
            None,
            Some("save undo"),
            Some("written settings.ini"),
            Some("save undone"),
        ] {
            let mut f = fixture("rec-two");
            let first = f.demo.larp_root.clone();
            let second = f.demo.home.join("Second Larp");
            copy(&first, &second);
            let switch = |app: &mut App, larp: &Path| {
                app.cfg.larp_root = larp.to_string_lossy().into_owned();
                app.save_cfg();
                app.reload_files();
            };
            set_all(&mut f.app);
            f.app.cfg.profile = x;
            switch(&mut f.app, &second);
            set_all(&mut f.app);
            assert_eq!(f.app.cfg.profile, s);
            let later = f.app.cfg.recommended_undo[1].clone();
            assert_eq!(later.console, Some((x, s)));

            switch(&mut f.app, &first);
            let mut app = start(&f.demo);
            assert_eq!(app.console_before(), s, "nothing to ask about");
            failpoint::arm(cut.as_slice());
            app.undo_recommended();
            failpoint::disarm();
            assert_eq!(app.confirm, None);
            if let Some(place) = cut {
                assert!(said(&app).contains(place), "{place}: {}", said(&app));
                app = start(&f.demo);
                app.undo_recommended();
                assert_eq!(app.confirm, None);
            }
            assert_eq!(app.cfg.profile, s, "{cut:?}");
            if cut.is_none() {
                assert!(said(&app).contains("left as they are: Console."), "{}", said(&app));
            }
            assert_eq!(texts(&first), originals(), "{cut:?}");
            assert_eq!(app.cfg.recommended_undo, [later]);

            // The later one still leads back to what was chosen by hand.
            switch(&mut app, &second);
            assert_eq!(app.console_before(), x);
            app.put_settings_back();
            assert_eq!(app.cfg.profile, x);
            assert_eq!(texts(&second), originals());
            assert!(app.cfg.recommended_undo.is_empty());
        }
    }

    /// Recreate the value-only journal of an earlier test build, or only
    /// the two selected records to exercise a mixed old and new journal.
    fn forget_written_lines(json: &mut serde_json::Value, all: bool) -> usize {
        match json {
            serde_json::Value::Object(map) => {
                let file = map.get("file").and_then(|v| v.as_str());
                let key = map.get("key").and_then(|v| v.as_str());
                let selected = all
                    || (file, key) == (Some("Settings"), Some("upscaler_mode"))
                    || (file, key) == (Some("Menu"), Some(recommend::ASKED));
                let had = usize::from(
                    selected && map.contains_key("now") && map.remove("set").is_some(),
                );
                had + map.values_mut().map(|v| forget_written_lines(v, all)).sum::<usize>()
            }
            serde_json::Value::Array(list) => {
                list.iter_mut().map(|v| forget_written_lines(v, all)).sum()
            }
            _ => 0,
        }
    }

    /// The old journal remains readable. Ambiguous raw groups stay, while
    /// the menu's value-only marker and the recorded Console can go back.
    #[test]
    fn a_record_without_the_written_lines_is_still_read() {
        let mut f = fixture("rec-older");
        set_all(&mut f.app);
        let config = f.demo.dirs.config_file();
        let mut json = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert!(forget_written_lines(&mut json, true) > 3);
        fs::write(&config, serde_json::to_vec(&json).unwrap()).unwrap();

        let settings = &files(&f.demo.larp_root)[0];
        let written = fs::read_to_string(settings).unwrap();
        let own = written.replace("balanced ; for photos", "balanced ; newer comment");
        assert_ne!(own, written);
        fs::write(settings, own).unwrap();
        let after = texts(&f.demo.larp_root);
        let menu = |text: &str| {
            GameFile::parse(text, Store::Menu)
                .get(recommend::ASKED)
                .map(str::to_owned)
        };
        assert_eq!(menu(&after[1]).as_deref(), Some("done"));

        let mut app = start(&f.demo);
        assert!(!app.settings_frozen && app.undo_offered());
        app.put_settings_back();
        let now = texts(&f.demo.larp_root);
        for at in [0, 2, 3] {
            assert_eq!(now[at], after[at], "ambiguous raw groups stay");
        }
        assert_eq!(menu(&now[1]), None);
        assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);
        assert!(!app.undo_offered());
    }

    /// A legacy raw group with a same-value comment edit is left as a whole,
    /// without touching unrelated groups or a later Console in another folder.
    #[test]
    fn a_legacy_raw_group_keeps_the_later_console_and_other_groups_go_back() {
        let (x, s) = (ConsoleProfile::SeriesX, ConsoleProfile::SeriesS);
        let mut f = fixture("rec-legacy-two");
        let first = f.demo.larp_root.clone();
        let second = f.demo.home.join("Second Larp");
        copy(&first, &second);
        set_all(&mut f.app);
        let config = f.demo.dirs.config_file();
        let mut json = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(forget_written_lines(&mut json, false), 2);
        fs::write(&config, serde_json::to_vec(&json).unwrap()).unwrap();

        let [settings, _, _, variables] = files(&first);
        let written = fs::read_to_string(&settings).unwrap();
        let own = written.replace("balanced ; for photos", "balanced ; newer comment");
        assert_ne!(own, written);
        fs::write(&settings, own).unwrap();
        let own_variables = fs::read_to_string(&variables).unwrap();
        let switch = |app: &mut App, root: &Path| {
            app.cfg.larp_root = root.to_string_lossy().into_owned();
            app.save_cfg();
            app.reload_files();
        };

        let mut app = start(&f.demo);
        assert!(!app.settings_frozen && app.undo_offered());
        app.cfg.profile = x;
        switch(&mut app, &second);
        set_all(&mut app);
        let later = app.cfg.recommended_undo[1].clone();
        assert_eq!(later.console, Some((x, s)));
        let later_texts = texts(&second);

        switch(&mut app, &first);
        assert_eq!(app.console_before(), s);
        app.put_settings_back();
        let mut expected = originals();
        expected[0] = expected[0].replace("native ; for photos", "balanced ; newer comment");
        expected[3] = own_variables;
        assert_eq!(texts(&first), expected);
        assert_eq!(texts(&second), later_texts);
        assert_eq!(app.cfg.profile, s);
        assert_eq!(app.cfg.recommended_undo, [later]);

        switch(&mut app, &second);
        assert_eq!(app.console_before(), x);
        app.put_settings_back();
        assert_eq!(app.cfg.profile, x);
        assert_eq!(texts(&second), originals());
        assert_eq!(texts(&first), expected);
        assert!(app.cfg.recommended_undo.is_empty());
    }

    #[test]
    fn what_changed_since_the_review_is_shown_again_and_nothing_is_set() {
        type Change = fn(&Path);
        let cases: [(&str, &str, Change); 5] = [
            ("a value", "setting", |larp| {
                let path = &files(larp)[2];
                fs::write(path, OPTIONS.replace("5000", "4500")).unwrap();
            }),
            ("a variable", "setting", |larp| {
                let path = &files(larp)[3];
                fs::write(path, format!("{VARIABLES}LARP_TEXTURE_DETAIL=full\n")).unwrap();
            }),
            ("user.ps1", "setting", |larp| {
                fs::write(larp.join("user.ps1"), "$env:LARP_RESOLUTION = '4k'\n").unwrap();
            }),
            ("the data folder", "folder", |larp| {
                copy(&larp.join("data"), &larp.join("data2"));
                let path = &files(larp)[3];
                fs::write(path, format!("{VARIABLES}LARP_DATA_DIR=data2\n")).unwrap();
            }),
            ("saves", "Saves", |larp| {
                let saves = larp.join("data").join(demo::PROFILE).join("saves/0001");
                fs::create_dir_all(&saves).unwrap();
                fs::write(saves.join("slot.bin"), "x").unwrap();
            }),
        ];
        for (what, why, change) in cases {
            let mut f = fixture("rec-stale");
            let larp = f.demo.larp_root.clone();
            for part in ["saves", "storage"] {
                fs::remove_dir_all(larp.join("data").join(demo::PROFILE).join(part)).unwrap();
            }
            let mut review = reviewed(&mut f.app);
            // A tick of the player's that has nothing to do with the change.
            let mode = |r: &Review| r.items.iter().position(|i| i.change.line.key == "upscaler_mode").unwrap();
            let at = mode(&review);
            review.items[at].on = false;
            change(&larp);
            let before = texts(&larp);
            f.app.apply_recommended(&review);
            assert_eq!(texts(&larp), before, "{what}");
            assert_eq!(f.app.cfg.profile, ConsoleProfile::SeriesX, "{what}");
            assert!(f.app.cfg.recommended_undo.is_empty(), "{what}");
            let again = f.app.recommended.take().expect(what);
            assert!(again.again.unwrap().contains(why), "{what}: {:?}", again.again);
            assert!(!again.items[mode(&again)].on, "{what}");
            let console = &again.items[0];
            assert_eq!((console.on, console.note.is_none()), (what != "saves", what != "saves"));
            // What the player sees now can be set.
            f.app.apply_recommended(&again);
            assert_ne!(texts(&larp), before, "{what}");
            assert!(f.app.undo_offered(), "{what}");
        }
    }

    #[test]
    fn a_line_changed_since_the_review_that_is_not_in_it_survives() {
        let mut f = fixture("rec-unrelated");
        let review = reviewed(&mut f.app);
        let [_, menu, options, variables] = files(&f.demo.larp_root);
        fs::write(&options, OPTIONS.replace("frame_rate = 30", "frame_rate = 60")).unwrap();
        fs::write(&menu, format!("{MENU}theme = dark\n")).unwrap();
        fs::write(&variables, VARIABLES.replace("PRESET=K", "PRESET=M")).unwrap();
        f.app.apply_recommended(&review);
        assert_eq!(f.app.cfg.profile, ConsoleProfile::SeriesS);
        assert_eq!(
            fs::read_to_string(&options).unwrap(),
            "frame_rate = 60\r\n; my cap\r\nwave_lanes = 2"
        );
        assert!(fs::read_to_string(&menu).unwrap().contains("theme = dark\n"));
        assert_eq!(
            fs::read_to_string(&variables).unwrap(),
            "# mine\nLARP_DLSS_PRESET=M\n"
        );
    }

    #[test]
    fn the_console_of_a_player_with_saves_goes_back_only_after_asking() {
        let mut f = fixture("rec-console");
        set_all(&mut f.app);
        let set = texts(&f.demo.larp_root);
        f.app.undo_recommended();
        assert_eq!(f.app.confirm.take(), Some(Confirm::PutSettingsBack));
        assert_eq!(texts(&f.demo.larp_root), set);
        assert_eq!(f.app.cfg.profile, ConsoleProfile::SeriesS);
        f.app.confirmed(Confirm::PutSettingsBack);
        assert_eq!(texts(&f.demo.larp_root), originals());
        assert_eq!(f.app.cfg.profile, ConsoleProfile::SeriesX);

        // Without saves, or without a change of console, there is nothing to ask.
        for (saves, console) in [(false, true), (true, false)] {
            let mut f = fixture("rec-console-free");
            if !saves {
                for part in ["saves", "storage"] {
                    let profile = f.demo.larp_root.join("data").join(demo::PROFILE);
                    fs::remove_dir_all(profile.join(part)).unwrap();
                }
            }
            let mut review = reviewed(&mut f.app);
            review.items[0].on = console;
            f.app.apply_recommended(&review);
            f.app.undo_recommended();
            assert_eq!(f.app.confirm, None);
            assert_eq!(texts(&f.demo.larp_root), originals());
        }
    }

    #[test]
    fn a_card_of_unknown_memory_gets_the_hint_to_f10() {
        let mut f = fixture("rec-memory");
        f.app.gpu = card("4090", 0);
        f.app.review_recommended();
        assert!(f.app.recommended.is_none());
        assert!(said(&f.app).contains("F10"), "{}", said(&f.app));
    }

    /// Windows does not let a running program's file be opened for writing.
    #[cfg(windows)]
    #[test]
    fn a_game_started_after_the_review_keeps_the_files_as_they_are() {
        use std::os::windows::fs::OpenOptionsExt;
        let mut f = fixture("rec-game");
        let review = reviewed(&mut f.app);
        let exe = f.demo.larp_root.join("bin").join("larp.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "stand-in").unwrap();
        let open = fs::OpenOptions::new().read(true).share_mode(1).open(&exe).unwrap();
        f.app.apply_recommended(&review);
        assert_eq!(said(&f.app), App::GAME_OPEN);
        // The game can also start after the last look at the settings.
        assert_eq!(f.app.set_lines(&review), Err(App::GAME_OPEN.to_owned()));
        assert_eq!(texts(&f.demo.larp_root), originals());
        assert!(!f.app.undo_offered());
        drop(open);
        f.app.apply_recommended(&review);
        assert!(f.app.undo_offered());
    }
}
