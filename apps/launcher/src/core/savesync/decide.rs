// SPDX-License-Identifier: GPL-3.0-or-later
//! What a sync has to do, worked out from content and history alone. No clock time
//! takes part: the clocks of two PCs need not agree.
//!
//! Every upload names the uploads it came after. An upload that no other one came
//! after is a head. One head that came after this PC's last sync is simply newer;
//! anything else (two heads, a head that does not know of this PC's last sync,
//! changes on both sides) is for the player to settle.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// How many earlier uploads a record names. A PC that was away for longer than this
/// is asked instead of served, which is the safe side.
const MAX_HISTORY: usize = 500;

/// One upload, by its id and the hash of the saves in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Past {
    pub id: String,
    pub hash: String,
}

/// What is written beside each snapshot in the sync folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub format: u32,
    pub id: String,
    /// The folder name of the game's profile.
    pub profile: String,
    /// Of the saves themselves, not of the archive.
    pub hash: String,
    /// The uploads this one directly came after: one, none for a first upload, or
    /// more where the player settled a choice.
    pub follows: Vec<String>,
    /// All uploads before this one, oldest first.
    pub history: Vec<Past>,
    /// One more than the highest number among those it follows. Orders the clean-up.
    pub number: u64,
    pub pc_id: String,
    pub pc_name: String,
    /// For the player to read; nothing is decided by it.
    pub made_unix: u64,
    pub files: usize,
    pub bytes: u64,
    pub zip_bytes: u64,
    pub zip_sha256: String,
    /// Folders with nothing in them, which unpacking an archive leaves out.
    pub empty: Vec<String>,
}

/// The upload this PC's saves were the same as after its last sync.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub id: String,
    pub hash: String,
    pub number: u64,
    /// Every upload this PC has taken into account, oldest first.
    pub history: Vec<Past>,
    /// The version numbers LARP gives each save, by the save's folder.
    pub versions: BTreeMap<String, u64>,
    /// The profile folder it was about: other saves elsewhere have no part in it.
    pub folder: String,
}

/// Adds what is not there yet, keeps the order, and drops the oldest over the limit.
fn join(history: &mut Vec<Past>, more: impl IntoIterator<Item = Past>) {
    let mut seen: BTreeSet<String> = history.iter().map(|p| p.id.clone()).collect();
    history.extend(more.into_iter().filter(|p| seen.insert(p.id.clone())));
    let over = history.len().saturating_sub(MAX_HISTORY);
    history.drain(..over);
}

impl Record {
    pub fn past(&self) -> Past {
        Past {
            id: self.id.clone(),
            hash: self.hash.clone(),
        }
    }
    fn came_after(&self, id: &str) -> bool {
        self.follows.iter().any(|f| f == id) || self.history.iter().any(|p| p.id == id)
    }
}

impl Base {
    /// Whether this PC has taken the upload `id` into account already.
    pub fn knows(&self, id: &str) -> bool {
        self.id == id || self.history.iter().any(|p| p.id == id)
    }
}

/// The history of an upload, or of a base, that comes after `base` and `settled`.
pub fn history_after(base: Option<&Base>, settled: &[&Record]) -> Vec<Past> {
    let mut history = Vec::new();
    if let Some(b) = base {
        join(&mut history, b.history.iter().cloned());
        join(
            &mut history,
            [Past {
                id: b.id.clone(),
                hash: b.hash.clone(),
            }],
        );
    }
    for r in settled {
        join(&mut history, r.history.iter().cloned());
        join(&mut history, [r.past()]);
    }
    history
}

/// The uploads that no other one came after, in the order of their ids.
pub fn heads(records: &BTreeMap<String, Record>) -> Vec<&Record> {
    records
        .values()
        .filter(|r| !records.values().any(|other| other.came_after(&r.id)))
        .collect()
}

/// Whether saves with the versions `now` cannot be a continuation of those with
/// `before`. LARP counts up the version of a save each time it is written, so a game
/// that was started anew, or an older copy put back, shows lower numbers. One save
/// deleted and made again is not enough: the others went on.
pub fn went_back(before: &BTreeMap<String, u64>, now: &BTreeMap<String, u64>) -> bool {
    let shared: Vec<(u64, u64)> = before
        .iter()
        .filter_map(|(save, old)| Some((*old, *now.get(save)?)))
        .collect();
    if shared.is_empty() {
        return !before.is_empty() && !now.is_empty();
    }
    let lower = shared.iter().filter(|(old, new)| new < old).count();
    let higher = shared.iter().filter(|(old, new)| new > old).count();
    lower > higher
}

/// This PC's side of a decision.
#[derive(Clone, Copy, Debug)]
pub struct Here<'a> {
    /// `None`: there are no saves on this PC.
    pub hash: Option<&'a str>,
    /// `None`: this PC never synced these saves.
    pub base: Option<&'a Base>,
    pub went_back: bool,
}

/// Why the player has to choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Both sides changed since the last upload they have in common.
    Both,
    /// This PC never synced these saves, and the others are different.
    First,
    /// Nobody else changed anything, but this PC's saves are not a continuation.
    Back,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Both sides are the same, and this PC knows it.
    Nothing,
    /// Only this PC has something new.
    Upload,
    /// Take these saves. More than one id: uploads with the same content.
    BringIn(Vec<String>),
    /// The saves here are those of these uploads already: only to be noted.
    Same(Vec<String>),
    /// The player chooses between this PC's saves, if it has any, and these uploads.
    Ask(Why, Vec<String>),
}

pub fn decide(here: Here, records: &BTreeMap<String, Record>) -> Decision {
    let ids = |rs: &[&Record]| rs.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    let one_content = |rs: &[&Record]| rs.windows(2).all(|w| w[0].hash == w[1].hash);
    let heads = heads(records);
    let (known, others): (Vec<&Record>, Vec<&Record>) = heads
        .into_iter()
        .partition(|r| here.base.is_some_and(|b| b.knows(&r.id)));

    let Some(hash) = here.hash else {
        // Nothing here that could be lost.
        let from = if others.is_empty() { known } else { others };
        return if from.is_empty() {
            Decision::Nothing
        } else if one_content(&from) {
            Decision::BringIn(ids(&from))
        } else {
            Decision::Ask(Why::Both, ids(&from))
        };
    };

    if others.is_empty() {
        let Some(base) = here.base else {
            return Decision::Upload;
        };
        return if !records.contains_key(&base.id) {
            // Another folder was chosen, or somebody emptied this one.
            Decision::Upload
        } else if hash == base.hash && !one_content(&known) {
            // Settled here, but the folder does not say so yet: the other PC would ask.
            Decision::Upload
        } else if hash == base.hash {
            Decision::Nothing
        } else if here.went_back {
            Decision::Ask(Why::Back, vec![base.id.clone()])
        } else {
            Decision::Upload
        };
    }

    let different: Vec<&Record> = others.iter().copied().filter(|r| r.hash != hash).collect();
    if different.is_empty() {
        return Decision::Same(ids(&others));
    }
    let newer = match here.base {
        Some(base) => hash == base.hash && others.iter().any(|r| r.came_after(&base.id)),
        // Never synced, but these very saves are among what the upload came after.
        None => others
            .iter()
            .any(|r| r.history.iter().any(|p| p.hash == hash)),
    };
    if newer && one_content(&others) {
        return Decision::BringIn(ids(&others));
    }
    let why = if here.base.is_some() {
        Why::Both
    } else {
        Why::First
    };
    Decision::Ask(why, ids(&different))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An upload `id` with content `hash` that came after `follows`.
    fn record(id: &str, hash: &str, follows: &[&Record]) -> Record {
        Record {
            format: 1,
            id: id.into(),
            profile: "P".into(),
            hash: hash.into(),
            follows: follows.iter().map(|r| r.id.clone()).collect(),
            history: history_after(None, follows),
            number: follows.iter().map(|r| r.number).max().unwrap_or(0) + 1,
            pc_id: String::new(),
            pc_name: String::new(),
            made_unix: 0,
            files: 1,
            bytes: 1,
            zip_bytes: 1,
            zip_sha256: String::new(),
            empty: Vec::new(),
        }
    }
    fn folder(records: &[&Record]) -> BTreeMap<String, Record> {
        records
            .iter()
            .map(|r| (r.id.clone(), (*r).clone()))
            .collect()
    }
    fn base(r: &Record) -> Base {
        Base {
            id: r.id.clone(),
            hash: r.hash.clone(),
            number: r.number,
            history: r.history.clone(),
            ..Base::default()
        }
    }
    fn go(hash: Option<&str>, base: Option<&Base>, records: &[&Record]) -> Decision {
        decide(
            Here {
                hash,
                base,
                went_back: false,
            },
            &folder(records),
        )
    }
    fn list(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|i| (*i).to_owned()).collect()
    }

    /// Every combination of: what is here (nothing, as synced, changed, the same as
    /// the upload there), what is there, and what this PC knows of the past.
    #[test]
    fn the_decision_table() {
        use Decision::*;
        let r1 = record("1", "A", &[]);
        let r2 = record("2", "B", &[&r1]);
        let stranger = record("9", "Z", &[]);
        let b1 = base(&r1);

        // First sync of this PC, empty folder.
        assert_eq!(go(None, None, &[]), Nothing);
        assert_eq!(go(Some("A"), None, &[]), Upload);
        // First sync of this PC, saves there already.
        assert_eq!(go(None, None, &[&r1, &r2]), BringIn(list(&["2"])));
        assert_eq!(go(Some("B"), None, &[&r1, &r2]), Same(list(&["2"])));
        assert_eq!(go(Some("X"), None, &[&r1, &r2]), Ask(Why::First, list(&["2"])));
        // The saves here are an earlier upload of the same line.
        assert_eq!(go(Some("A"), None, &[&r1, &r2]), BringIn(list(&["2"])));
        assert_eq!(go(Some("A"), None, &[&r2]), BringIn(list(&["2"])), "also once it was cleaned up");

        // Synced before, nothing new there: unchanged, changed, gone.
        assert_eq!(go(Some("A"), Some(&b1), &[&r1]), Nothing);
        assert_eq!(go(Some("X"), Some(&b1), &[&r1]), Upload);
        assert_eq!(go(None, Some(&b1), &[&r1]), BringIn(list(&["1"])));
        // Synced before, a newer upload there: unchanged, changed, the same, gone.
        for there in [&[&r1, &r2][..], &[&r2][..]] {
            assert_eq!(go(Some("A"), Some(&b1), there), BringIn(list(&["2"])));
            assert_eq!(go(Some("X"), Some(&b1), there), Ask(Why::Both, list(&["2"])));
            assert_eq!(go(Some("B"), Some(&b1), there), Same(list(&["2"])));
            assert_eq!(go(None, Some(&b1), there), BringIn(list(&["2"])));
        }
        // Synced before, and an upload there that does not know of it.
        for there in [&[&r1, &stranger][..], &[&stranger][..]] {
            assert_eq!(go(Some("A"), Some(&b1), there), Ask(Why::Both, list(&["9"])));
            assert_eq!(go(Some("X"), Some(&b1), there), Ask(Why::Both, list(&["9"])));
            assert_eq!(go(Some("Z"), Some(&b1), there), Same(list(&["9"])));
            assert_eq!(go(None, Some(&b1), there), BringIn(list(&["9"])));
        }
        // Synced before, and the folder is empty or lost this PC's upload.
        assert_eq!(go(Some("A"), Some(&b1), &[]), Upload);
        assert_eq!(go(Some("X"), Some(&b1), &[]), Upload);
        assert_eq!(go(None, Some(&b1), &[]), Nothing);
        let b2 = base(&r2);
        assert_eq!(go(Some("B"), Some(&b2), &[&r1]), Upload);
        assert_eq!(go(Some("X"), Some(&b2), &[&r1]), Upload);
    }

    #[test]
    fn two_pcs_that_went_on_apart_are_never_settled_by_the_launcher() {
        use Decision::*;
        let r1 = record("1", "A", &[]);
        let mine = record("2", "B", &[&r1]);
        let theirs = record("3", "C", &[&r1]);
        let b = base(&mine);
        // My upload is a head too; it makes no difference that nothing changed since.
        assert_eq!(
            go(Some("B"), Some(&b), &[&r1, &mine, &theirs]),
            Ask(Why::Both, list(&["3"]))
        );
        // Going back to an old state on purpose and playing on elsewhere is the same.
        let back = record("4", "A", &[&mine]);
        assert_eq!(
            go(Some("A"), Some(&base(&back)), &[&back, &theirs]),
            Ask(Why::Both, list(&["3"]))
        );
        // Three PCs: every other version is offered, one that is the same as here is not.
        let third = record("5", "D", &[&r1]);
        assert_eq!(
            go(Some("B"), Some(&b), &[&mine, &theirs, &third]),
            Ask(Why::Both, list(&["3", "5"]))
        );
        assert_eq!(
            go(Some("D"), Some(&base(&r1)), &[&theirs, &third]),
            Ask(Why::Both, list(&["3"]))
        );
        assert_eq!(
            go(None, None, &[&theirs, &third]),
            Ask(Why::Both, list(&["3", "5"]))
        );
        // Two uploads of the same content are one version.
        let same = record("6", "C", &[&r1]);
        assert_eq!(
            go(Some("A"), Some(&base(&r1)), &[&theirs, &same]),
            BringIn(list(&["3", "6"]))
        );
        // Chosen here, and not written down yet.
        let mut chose = base(&theirs);
        chose.history.push(mine.past());
        assert_eq!(go(Some("C"), Some(&chose), &[&mine, &theirs]), Upload);
        // Once somebody chose, the choice comes after both and is simply newer.
        let settled = record("7", "C", &[&mine, &theirs]);
        assert_eq!(
            go(Some("B"), Some(&b), &[&mine, &theirs, &settled]),
            BringIn(list(&["7"]))
        );
        assert_eq!(
            go(Some("C"), Some(&base(&theirs)), &[&mine, &theirs, &settled]),
            Same(list(&["7"]))
        );
    }

    #[test]
    fn saves_that_are_no_continuation_are_not_sent_without_asking() {
        let r1 = record("1", "A", &[]);
        let b = base(&r1);
        let there = folder(&[&r1]);
        let here = Here {
            hash: Some("X"),
            base: Some(&b),
            went_back: true,
        };
        assert_eq!(decide(here, &there), Decision::Ask(Why::Back, list(&["1"])));

        let versions = |v: &[(&str, u64)]| -> BTreeMap<String, u64> {
            v.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
        };
        let old = versions(&[("player", 190), ("auto", 371), ("settings", 7), ("slot0", 1)]);
        let went = |v: &[(&str, u64)]| went_back(&old, &versions(v));
        // Played on; played on with a slot deleted and made again.
        assert!(!went(&[("player", 191), ("auto", 380), ("settings", 7), ("slot0", 1)]));
        assert!(!went(&[("player", 191), ("auto", 380), ("settings", 1), ("slot0", 1)]));
        assert!(!went(&[("player", 190), ("auto", 371), ("settings", 7)]));
        // A new game in the same folder, an older copy, another set altogether.
        assert!(went(&[("player", 3), ("auto", 5), ("settings", 1), ("slot0", 2)]));
        assert!(went(&[("player", 190), ("auto", 360), ("settings", 7), ("slot0", 1)]));
        assert!(went(&[("other", 4)]));
        // Saves without version numbers say nothing.
        assert!(!went_back(&versions(&[]), &versions(&[("player", 1)])));
        assert!(!went(&[]));
    }

    #[test]
    fn the_history_keeps_its_order_and_its_limit() {
        let mut last = record("0", "h0", &[]);
        for i in 1..=MAX_HISTORY + 5 {
            last = record(&i.to_string(), &format!("h{i}"), &[&last]);
        }
        assert_eq!(last.history.len(), MAX_HISTORY);
        assert_eq!(last.history.last().unwrap().id, (MAX_HISTORY + 4).to_string());
        assert_eq!(last.number, MAX_HISTORY as u64 + 6);
        // A PC that was away for longer than the history reaches is asked.
        let old = base(&record("0", "h0", &[]));
        assert_eq!(
            go(Some("h0"), Some(&old), &[&last]),
            Decision::Ask(Why::Both, list(&[last.id.as_str()]))
        );
    }
}
