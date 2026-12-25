use super::*;

const PLACE_A: [u8; 32] = [0xA1; 32];
const PLACE_B: [u8; 32] = [0xB2; 32];
const SETTINGS: [u8; 32] = [0x11; 32];
const PART: [Proof; 2] = [[7; 8], [9; 8]];
/// The driver was given them all, and no start has looked since; and one has.
const GIVEN: Record = Record::Whole { seen: false };
const SEEN: Record = Record::Whole { seen: true };

fn key(first: u8) -> Key {
    let mut key = [0; 16];
    key[0] = first;
    key
}

/// Pipelines with the keys 1, 2, 3, ... in place of real ones, each with its rules.
fn keys(n: u8) -> Vec<(Key, u8)> {
    (1..=n).map(|first| (key(first), 0)).collect()
}

fn rules(rules: &u8, hash: &mut blake3::Hasher) {
    hash.update(&[*rules]);
}

fn proofs(list: &[(Key, u8)]) -> Vec<Proof> {
    list.iter().map(|one| proof(one, rules)).collect()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "larp-refill-test-{}-{}",
            std::process::id(),
            MADE.fetch_add(1, Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_ways_to_write_one_path_are_one_place_and_another_folder_is_not() {
    let plain = r"d:\games\larp\bin\larp.exe";
    for same in [
        r"D:\Games\Larp\bin\larp.exe",
        r"d:/games/larp/bin/LARP.EXE",
        r"\\?\D:\Games\Larp\bin\larp.exe",
    ] {
        assert_eq!(spelled(same), plain, "{same}");
    }
    let share = r"\\nas\games\larp\bin\larp.exe";
    for same in [r"\\NAS\Games\Larp\bin\larp.exe", r"\\?\UNC\nas\games\larp\bin\larp.exe"] {
        assert_eq!(spelled(same), share, "{same}");
    }
    // Another drive, a renamed folder, another program.
    for other in [
        r"F:\Games\Larp\bin\larp.exe",
        r"D:\Games\Larp-old\bin\larp.exe",
        r"D:\Games\Larp\bin\larp2.exe",
    ] {
        assert_ne!(spelled(other), plain, "{other}");
    }
}

#[test]
fn a_record_is_read_back_only_whole_and_only_for_its_place() {
    for record in [Record::Pending, Record::Filling, GIVEN, SEEN, Record::NotKept] {
        let given: &[Proof] = if record == Record::Filling { &PART[..] } else { &[] };
        let bytes = encode(&PLACE_A, record, given);
        assert_eq!(decode(&bytes, &PLACE_A), Some((record, given.to_vec())));
        assert_eq!(decode(&bytes, &PLACE_B), None, "another path's");
        for len in 0..bytes.len() {
            assert_eq!(decode(&bytes[..len], &PLACE_A), None, "cut to {len}");
        }
        let longer = [&bytes[..], &[0]].concat();
        assert_eq!(decode(&longer, &PLACE_A), None);
        for at in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[at] ^= 0x01;
            assert_eq!(decode(&damaged, &PLACE_A), None, "damaged at {at}");
        }
        // A part names pipelines, and nothing else does.
        let other: &[Proof] = if record == Record::Filling { &[] } else { &PART[..] };
        assert_eq!(decode(&encode(&PLACE_A, record, other), &PLACE_A), None, "{record:?}");
    }
}

/// With the checksum of what is in it.
fn summed(mut bytes: Vec<u8>) -> Vec<u8> {
    let body = bytes.len() - SUM;
    let sum = blake3::hash(&bytes[..body]);
    bytes[body..].copy_from_slice(&sum.as_bytes()[..SUM]);
    bytes
}

/// A state of a later version, or half a pipeline, with everything else in order.
#[test]
fn a_record_of_an_unknown_form_is_none() {
    let mut bytes = encode(&PLACE_A, GIVEN, &[]);
    bytes[MAGIC.len() + 32] = 9;
    assert_eq!(decode(&summed(bytes), &PLACE_A), None);
    let mut bytes = encode(&PLACE_A, Record::Filling, &PART);
    bytes.push(0);
    assert_eq!(decode(&summed(bytes), &PLACE_A), None);
}

#[test]
fn each_program_path_has_its_own_record_beside_the_blobs() {
    let dir = Scratch::new();
    let [here, moved] = [r"D:\Larp\bin\larp.exe", r"F:\Larp\bin\larp.exe"];
    let first = Place::at(&dir.0, here, &SETTINGS, false);
    assert_eq!(first.at_start, None);
    assert!(first.save(SEEN, &[]));
    assert_eq!(Place::at(&dir.0, r"\\?\d:\larp\bin\LARP.exe", &SETTINGS, false).at_start, Some(SEEN));

    // The copy in another folder knows nothing yet, and what it learns leaves
    // the first one's record alone.
    let second = Place::at(&dir.0, moved, &SETTINGS, false);
    assert_eq!(second.at_start, None);
    assert!(second.save(Record::Filling, &PART));
    let again = Place::at(&dir.0, moved, &SETTINGS, false);
    assert_eq!((again.at_start, again.given), (Some(Record::Filling), PART.to_vec()));
    assert_eq!(Place::at(&dir.0, here, &SETTINGS, false).at_start, Some(SEEN));

    // Under the other's name: still not its record.
    std::fs::copy(&first.path, &second.path).unwrap();
    assert_eq!(Place::at(&dir.0, moved, &SETTINGS, false).at_start, None);
}

#[test]
fn a_record_that_cannot_be_read_or_written_stops_nothing() {
    let dir = Scratch::new();
    let exe = r"D:\Larp\bin\larp.exe";
    let place = Place::at(&dir.0, exe, &SETTINGS, false);
    std::fs::write(&place.path, b"LARP").unwrap();
    assert_eq!(Place::at(&dir.0, exe, &SETTINGS, false).at_start, None, "cut off");
    assert!(place.save(Record::NotKept, &[]), "and written over");
    assert_eq!(Place::at(&dir.0, exe, &SETTINGS, false).at_start, Some(Record::NotKept));

    // A file where the folder should be.
    let blocked = dir.0.join("file");
    std::fs::write(&blocked, b"").unwrap();
    let place = Place::at(&blocked, exe, &SETTINGS, false);
    assert_eq!(place.at_start, None);
    assert!(!place.save(GIVEN, &[]));
}

#[test]
fn the_sample_is_spread_over_the_whole_list() {
    for (len, offset) in [(78_039, 0), (78_039, 12_345), (78_039, usize::MAX), (SAMPLE + 1, 50), (SAMPLE, 3), (5, 99)] {
        let mut at: Vec<_> = sampled(len, offset).collect();
        at.sort_unstable();
        at.dedup();
        assert_eq!(at.len(), len.min(SAMPLE), "{len} {offset}: each once");
        assert!(at.iter().all(|&i| i < len));
        // No stretch of two steps without one.
        let step = len / at.len() + 1;
        assert!(at.windows(2).all(|w| w[1] - w[0] <= 2 * step), "{len} {offset}");
        assert!(at[0] <= 2 * step && len - at[at.len() - 1] <= 2 * step, "{len} {offset}");
    }
    assert_eq!(sampled(0, 7).count(), 0);
    assert_ne!(sampled(78_039, 0).next(), sampled(78_039, 12_345).next(), "the offset moves it");
}

/// The shares measured on an NVIDIA card: of the pipelines created from their
/// blobs in play, 2 to 6 in 100 were slow with the driver's caches in place, and 30
/// to 66 in 100 after the folder was moved.
#[test]
fn the_driver_is_without_them_when_many_more_than_usual_are_slow() {
    for percent in [0, 2, 6] {
        assert!(!cold(SAMPLE, SAMPLE * percent / 100), "{percent} %");
    }
    for percent in [30, 66, 100] {
        assert!(cold(SAMPLE, SAMPLE * percent / 100), "{percent} %");
    }
    assert!(!cold(0, 0), "nothing timed says nothing");
}

#[test]
fn an_updated_folder_is_left_alone_and_a_moved_one_is_filled() {
    let part = Some(Record::Filling);
    // No record: the sample tells the two apart.
    assert_eq!(verdict(None, false), Verdict::Whole);
    assert_eq!(verdict(None, true), Verdict::Fill);
    // Part of them given: on with the rest, unless the driver lost that part.
    assert_eq!(verdict(part, false), Verdict::Fill);
    assert_eq!(verdict(part, true), Verdict::NotKept);
    for cold in [false, true] {
        assert_eq!(verdict(Some(Record::NotKept), cold), Verdict::NotKept);
    }
}

/// The driver's cache can go while larp stays where it is (one RX 9060 XT had
/// it in one run and not in the next of the same day). It is filled again, but
/// not at every start for a driver that keeps nothing.
#[test]
fn a_cache_lost_later_is_filled_again_and_one_never_kept_is_not() {
    for record in [GIVEN, SEEN] {
        assert_eq!(verdict(Some(record), false), Verdict::Whole);
    }
    assert_eq!(verdict(Some(SEEN), true), Verdict::Fill, "it was there, and is gone");
    assert_eq!(verdict(Some(GIVEN), true), Verdict::NotKept, "gone at the first look");
    // All again: a record of the whole names none that is left out.
    assert_eq!(split(keys(9), &[], rules), (vec![], keys(9)));
}

/// The keys of new pipelines fall anywhere among the old ones, and the list is longer
/// at nearly every start: what was given before is not given again for that.
#[test]
fn only_what_the_record_does_not_name_is_created() {
    let list = keys(9);
    let mut named = proofs(&[list[1], list[2], list[6]]);
    named.sort_unstable();
    let left = |list: &[(Key, u8)]| {
        let (given, rest) = split(list.to_vec(), &named, rules);
        assert_eq!(given.len() + rest.len(), list.len());
        rest
    };
    let firsts = |rest: Vec<(Key, u8)>| rest.iter().map(|(key, _)| key[0]).collect::<Vec<_>>();
    assert_eq!(firsts(left(&list)), [1, 4, 5, 6, 8, 9]);
    // New ones below, between and behind them.
    let mut longer = list.clone();
    for new in [0, 20, 30] {
        longer.push((key(new), 0));
    }
    longer.sort_unstable();
    longer.insert(3, ([2; 16], 0));
    assert_eq!(firsts(left(&longer)), [0, 1, 2, 4, 5, 6, 8, 9, 20, 30]);
    // One with other rules or another replacement is another pipeline.
    let mut changed = list.clone();
    changed[2].1 = 1;
    assert_eq!(firsts(left(&changed)), [1, 3, 4, 5, 6, 8, 9]);
    // One that is gone, the last named among them, changes nothing for the others.
    assert_eq!(firsts(left(&list[..6])), [1, 4, 5, 6]);
}

#[test]
fn the_warm_up_creates_only_what_the_driver_may_be_without() {
    let part = Some(Record::Filling);
    let at = |record, preload, drawn| created_in_warm_up(record, preload, || drawn);
    // Nothing known: those drawn before.
    assert!(at(None, false, true));
    assert!(!at(None, false, false));
    // Something known: any start but a preload run leaves it to the background.
    for record in [part, Some(GIVEN), Some(SEEN), Some(Record::NotKept)] {
        assert!(!at(record, false, true), "{record:?}");
    }
    // A preload run creates all: what is known may not hold any more.
    for record in [None, part, Some(GIVEN), Some(SEEN), Some(Record::NotKept)] {
        assert!(at(record, true, false), "{record:?}");
    }
}

/// A sample in which nothing, or little, could be timed says nothing: not that
/// the driver has them all, nor that it keeps none.
#[test]
fn a_sample_of_too_few_decides_nothing() {
    assert_eq!(judged(SAMPLE, 0, 0), None);
    assert_eq!(judged(SAMPLE, SAMPLE / 2 - 1, 0), None);
    assert_eq!(judged(SAMPLE, SAMPLE / 2 - 1, SAMPLE / 2 - 1), None);
    // One without a time among them does not spoil the rest.
    assert_eq!(judged(SAMPLE, SAMPLE - 1, 0), Some(false));
    assert_eq!(judged(SAMPLE, SAMPLE - 1, SAMPLE / 2), Some(true));
    assert_eq!(judged(SAMPLE, SAMPLE / 2, 0), Some(false));
    // A short list has no more to give.
    assert_eq!(judged(1, 1, 1), Some(true));
    assert_eq!(judged(0, 0, 0), None);
}

/// One that failed, or that a draw asked for and nobody saw made, is not named by the
/// record, those behind it are, and the whole is never claimed.
#[test]
fn a_failed_creation_is_not_recorded_and_the_only_one_tried_again() {
    let exe = r"D:\Larp\bin\larp.exe";
    let created = DriverCreation::VerifiedSuccess(Some(Duration::from_millis(3)));
    for not_done in [DriverCreation::Failed, DriverCreation::Asked, DriverCreation::Retry] {
        let dir = Scratch::new();
        let place = Place::at(&dir.0, exe, &SETTINGS, false);
        let list = keys(6);
        let start = Instant::now();
        let fill = Fill::new(&place, &list, start, rules);
        assert!(fill.took(0, created, start));
        // (made by the title, or without a time: given to the driver all the same)
        assert!(fill.took(1, DriverCreation::AlreadyCreated, start));
        assert!(fill.took(2, DriverCreation::VerifiedSuccess(None), start));
        assert!(!fill.took(3, not_done, start), "{not_done:?}");
        assert!(fill.took(4, created, start + SETTLE));
        assert!(fill.took(5, created, start + SETTLE * 2));
        let next = Place::at(&dir.0, exe, &SETTINGS, false);
        assert_eq!(next.at_start, Some(Record::Filling), "{not_done:?}");
        // The last one was only just created.
        assert_eq!(split(list.clone(), &next.given, rules).1, [list[3], list[5]], "{not_done:?}");
        // At the end of the work it has settled too.
        fill.save_part();
        let next = Place::at(&dir.0, exe, &SETTINGS, false);
        assert_eq!(split(list.clone(), &next.given, rules).1, [list[3]], "{not_done:?}");
        assert!(!fill.whole(), "{not_done:?}");
        // The next start creates that one, and then has them all.
        let rest = [list[3]];
        let fill = Fill::new(&next, &rest, start, rules);
        assert!(!fill.whole());
        assert!(fill.took(0, created, start));
        assert!(fill.whole());
    }
}

/// A run that ends early, and the next one with a longer list: the record names what
/// both did.
#[test]
fn a_run_goes_on_where_the_last_one_ended() {
    let dir = Scratch::new();
    let exe = r"D:\Larp\bin\larp.exe";
    let created = DriverCreation::VerifiedSuccess(None);
    let start = Instant::now();
    let list = keys(5);
    let first = Place::at(&dir.0, exe, &SETTINGS, false);
    let fill = Fill::new(&first, &list, start, rules);
    for at in 0..3u32 {
        assert!(fill.took(at as usize, created, start + SETTLE * at));
    }
    let second = Place::at(&dir.0, exe, &SETTINGS, false);
    let longer = keys(7);
    let (given, rest) = split(longer.clone(), &second.given, rules);
    assert_eq!((given, &rest[..]), (list[..2].to_vec(), &longer[2..]));
    let fill = Fill::new(&second, &rest, start, rules);
    // Nothing new to say: the record stays as it is.
    fill.save_part();
    assert_eq!(Place::at(&dir.0, exe, &SETTINGS, false).given, second.given);
    for at in 0..3u32 {
        assert!(fill.took(at as usize, created, start + SETTLE * at));
    }
    let third = Place::at(&dir.0, exe, &SETTINGS, false);
    assert_eq!(third.at_start, Some(Record::Filling));
    assert_eq!(split(longer.clone(), &third.given, rules).1, longer[4..]);
}

/// The threads end out of order, and the driver may write its cache late: a
/// record names only what was done a claim ago.
#[test]
fn a_record_never_says_more_than_was_done() {
    let start = Instant::now();
    let after = |n: u32| start + SETTLE * n;
    let named = |marks: &mut Marks, now| marks.claim(now).map(<[Proof]>::to_vec);
    let mut marks = Marks::new(Vec::new(), start);
    marks.given.push([3; 8]);
    assert_eq!(named(&mut marks, after(1) - Duration::from_millis(1)), None, "too soon");
    assert_eq!(named(&mut marks, after(1)), None, "done, but not a claim ago");
    marks.given.push([1; 8]);
    assert_eq!(named(&mut marks, after(1)), None, "just claimed");
    assert_eq!(named(&mut marks, after(2)), Some(vec![[3; 8]]));
    assert_eq!(named(&mut marks, after(9)), Some(vec![[3; 8], [1; 8]]));
    // What earlier runs did has settled long ago.
    let mut marks = Marks::new(PART.to_vec(), start);
    marks.given.push([1; 8]);
    assert_eq!(named(&mut marks, after(1)), Some(PART.to_vec()));
}

#[test]
fn the_title_comes_first() {
    let now = Now { stage: Stage::Menu, workers: 9, title_waits: false, short_of_memory: false };
    assert_eq!(threads(&now), 7);
    assert_eq!(threads(&Now { stage: Stage::Play, ..now }), 2);
    assert_eq!(threads(&Now { stage: Stage::Loading, ..now }), 0);
    for stage in [Stage::Menu, Stage::Loading, Stage::Play] {
        assert_eq!(threads(&Now { stage, title_waits: true, ..now }), 0, "{stage:?}");
        assert_eq!(threads(&Now { stage, short_of_memory: true, ..now }), 0, "{stage:?}");
    }
    // A small PC: one at the menu, none in play.
    let small = Now { workers: 2, ..now };
    assert_eq!(threads(&small), 1);
    assert_eq!(threads(&Now { stage: Stage::Play, ..small }), 0);
    assert_eq!(threads(&Now { stage: Stage::Play, workers: 4, ..now }), 1);
}

#[test]
fn an_unseen_title_counts_as_in_play() {
    assert_eq!(Stage::of(true, false, false), Stage::Menu);
    assert_eq!(Stage::of(true, true, false), Stage::Loading);
    assert_eq!(Stage::of(true, false, true), Stage::Play);
    assert_eq!(Stage::of(true, true, true), Stage::Loading, "another world");
    for (building, built) in [(false, false), (true, false), (false, true)] {
        assert_eq!(Stage::of(false, building, built), Stage::Play);
    }
}

#[test]
fn little_free_memory_pauses_and_an_unknown_amount_does_not() {
    assert!(short_of_ram(Some(FREE_RAM - 1)));
    assert!(!short_of_ram(Some(FREE_RAM)));
    assert!(!short_of_ram(None));
}

/// By Tang000010: a setting that changes the shaders and is taken back.
#[test]
fn each_set_of_translation_settings_has_its_own_record() {
    let exe = r"D:\Larp\bin\larp.exe";
    let others = [0x22; 32];
    for saved in [GIVEN, Record::Filling, Record::NotKept, SEEN] {
        let given: &[Proof] = if saved == Record::Filling { &PART[..] } else { &[] };
        let dir = Scratch::new();
        let first = Place::at(&dir.0, exe, &SETTINGS, false);
        assert!(first.save(saved, given), "{saved:?}");

        let other = Place::at(&dir.0, exe, &others, false);
        assert_eq!(other.at_start, None, "{saved:?}");
        let other_saved = if saved == Record::NotKept { GIVEN } else { Record::NotKept };
        assert!(other.save(other_saved, &[]), "{saved:?}");
        assert_eq!(Place::at(&dir.0, exe, &others, false).at_start, Some(other_saved), "{saved:?}");
        let first = Place::at(&dir.0, exe, &SETTINGS, false);
        assert_eq!((first.at_start, &first.given[..]), (Some(saved), given), "{saved:?}");

        // Nor does one count under the other's file name.
        std::fs::copy(&first.path, &other.path).unwrap();
        assert_eq!(Place::at(&dir.0, exe, &others, false).at_start, None, "{saved:?}");
    }
}

/// The list grows with every session: a record that ended with that would let a
/// driver that keeps nothing be given everything at every start. So the
/// configuration a record is found by has no part of the list in it.
#[test]
fn a_record_is_of_one_configuration_and_translator() {
    let dir = Scratch::new();
    let exe = r"D:\Larp\bin\larp.exe";
    let by = |scope: [u8; 32]| Place::at(&dir.0, exe, &scope, false);
    let (config, other) = ([0xC3; 32], [0xD4; 32]);
    assert!(by(record_scope(config, ["emit", "decode"])).save(Record::NotKept, &[]));
    assert_eq!(by(record_scope(config, ["emit", "decode"])).at_start, Some(Record::NotKept));
    for after in [
        record_scope(config, ["emit", "decode 2"]),
        record_scope(config, ["emit"]),
        record_scope(config, ["emitd", "ecode"]),
        record_scope(other, ["emit", "decode"]),
    ] {
        assert_eq!(by(after).at_start, None);
    }
}

#[test]
fn old_record_formats_cannot_authorize_progress_in_the_new_format() {
    let dir = Scratch::new();
    let exe = r"D:\Larp\bin\larp.exe";
    let place = Place::at(&dir.0, exe, &SETTINGS, false);
    for (old_name, version) in [("v1", b"LARPDRC1"), ("v2", b"LARPDRC2"), ("v3", b"LARPDRC3")] {
        let mut bytes = encode(&place.name, GIVEN, &[]);
        bytes[..MAGIC.len()].copy_from_slice(version);
        let bytes = summed(bytes);
        assert_eq!(decode(&bytes, &place.name), None);
        let old_path = place.path.with_file_name(place.path.file_name().unwrap().to_string_lossy().replace("v4", old_name));
        std::fs::write(old_path, &bytes).unwrap();
        assert_eq!(Place::at(&dir.0, exe, &SETTINGS, false).at_start, None);
        std::fs::write(&place.path, &bytes).unwrap();
        assert_eq!(Place::at(&dir.0, exe, &SETTINGS, false).at_start, None, "old format renamed");
        std::fs::remove_file(&place.path).unwrap();
    }
}

#[test]
fn every_nonempty_whole_set_is_sampled_and_a_short_part_resumes() {
    for count in [1, 5, SAMPLE - 1, SAMPLE, SAMPLE + 1] {
        for record in [GIVEN, SEEN] {
            assert_eq!(sample_len(Some(record), 0, count), count);
            assert_eq!(sampled(count, 7).count(), count.min(SAMPLE));
            assert_eq!(judged(count.min(SAMPLE), 0, 0), None);
        }
        assert_eq!(sample_len(None, 0, count), count);
    }
    let part = Some(Record::Filling);
    assert_eq!(sample_len(part, SAMPLE - 1, SAMPLE + 1), 0);
    assert_eq!(sample_len(part, SAMPLE, SAMPLE + 1), SAMPLE);
    assert_eq!(sample_len(Some(Record::Pending), 0, SAMPLE + 1), 0);
    assert_eq!(verdict(Some(Record::Pending), false), Verdict::Fill);
}

#[test]
fn a_menu_worker_rechecks_its_index_before_a_play_retry() {
    use WorkerAdmission::*;
    let menu = Now { stage: Stage::Menu, workers: 9, title_waits: false, short_of_memory: false };
    let play = Now { stage: Stage::Play, ..menu };
    for index in 0..7 {
        assert!(matches!(worker_admission(index, &menu), Run));
        if index < 2 {
            assert!(matches!(worker_admission(index, &play), Run));
        } else {
            assert!(matches!(worker_admission(index, &play), Retire));
        }
    }
    assert!(matches!(worker_admission(0, &Now { title_waits: true, ..play }), Pause));
    assert!(matches!(worker_admission(1, &Now { stage: Stage::Loading, ..menu }), Pause));
}
