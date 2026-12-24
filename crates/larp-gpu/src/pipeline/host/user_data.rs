//! Immutable user-data read order for a translated stage. Table-list words
//! are filled first; all other reads keep their original order. The plan
//! contains descriptions, never resolved title values or host addresses.
use larp_shader::RootType;
use larp_shader::emit::{USER_TABLE_WORD, UserData};

/// Immutable read order shared by the host pipelines of one translation.
pub(crate) struct UserDataPlan {
    reads: Box<[UserData]>,
    words: usize,
}

impl UserDataPlan {
    /// Classify the immutable translation once, preserving order in each
    /// phase. Every bind still reads the values from its current roots.
    pub(super) fn of(data: &[UserData]) -> Self {
        let is_word = |u: &UserData| u.root == RootType::Other(USER_TABLE_WORD);
        let mut reads = Vec::with_capacity(data.len());
        reads.extend(data.iter().filter(|u| is_word(u)).copied());
        let words = reads.len();
        reads.extend(data.iter().filter(|u| !is_word(u)).copied());
        Self {
            reads: reads.into_boxed_slice(),
            words,
        }
    }

    /// Whether this stage reads any of the lists' words through user data.
    pub(crate) fn has_words(&self) -> bool {
        self.words != 0
    }

    /// Fill the list-word phase from this bind's current table lists (or
    /// their ordinary lookup). Even repeated destinations are written in
    /// the order the translation specified.
    #[inline]
    pub(crate) fn fill_words(&self, out: &mut [u32], mut read: impl FnMut(UserData) -> u32) {
        for &u in &self.reads[..self.words] {
            out[u.index as usize] = read(u);
        }
    }

    /// Fill all remaining user data. Only table roots may use this bind's
    /// freshly made table offsets; other root kinds must not search them.
    /// The caller resolves the ordinary root, host word or view bias live.
    #[inline]
    pub(crate) fn fill_values(
        &self,
        out: &mut [u32],
        made: &[(u8, u32)],
        mut read: impl FnMut(UserData) -> u32,
    ) {
        for &u in &self.reads[self.words..] {
            let listed = if u.root == RootType::Table {
                made.iter().find(|m| m.0 == u.slot).map(|m| m.1)
            } else {
                None
            };
            out[u.index as usize] = listed.unwrap_or_else(|| read(u));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_shader::emit::USER_VIEW_BIAS;
    use std::hint::black_box;

    fn at(index: u32, slot: u8, root: RootType, dword: u32) -> UserData {
        UserData {
            index,
            slot,
            root,
            dword,
        }
    }

    #[test]
    fn phases_resolve_current_values_and_only_table_roots_take_offsets() {
        let plan = UserDataPlan::of(&[
            at(0, 3, RootType::Table, 2),
            at(1, 3, RootType::Constants, 5),
            at(2, 4, RootType::Other(USER_VIEW_BIAS), 7),
            at(4, 3, RootType::Other(USER_TABLE_WORD), 8),
            at(3, 5, RootType::Table, 9),
            at(4, 6, RootType::Other(67), 10),
            at(5, 3, RootType::Other(USER_TABLE_WORD), 11),
            at(6, 3, RootType::Descriptor, 12),
        ]);
        assert!(plan.has_words());
        let mut out = [0; 8];
        let mut called = Vec::new();
        // Table word is filled before the normal value at destination 4.
        plan.fill_words(&mut out, |u| {
            called.push((u.index, u.slot, u.dword));
            100 + u.dword
        });
        assert_eq!(out, [0, 0, 0, 0, 108, 111, 0, 0]);
        // Duplicate made slots: first wins, exactly like the old search.
        // Slot 3's offset is not a constant, bias, descriptor or host word.
        plan.fill_values(&mut out, &[(3, 700), (3, 701), (4, 800)], |u| {
            called.push((u.index, u.slot, u.dword));
            200 + u.dword
        });
        assert_eq!(out, [700, 205, 207, 209, 210, 111, 212, 0]);
        assert_eq!(
            called,
            [
                (4, 3, 8),
                (5, 3, 11),
                (1, 3, 5),
                (2, 4, 7),
                (3, 5, 9),
                (4, 6, 10),
                (6, 3, 12)
            ]
        );

        // A later bind has a different made list and different live values.
        out.fill(0);
        plan.fill_words(&mut out, |u| 300 + u.dword);
        plan.fill_values(&mut out, &[(5, 900)], |u| 400 + u.dword);
        assert_eq!(out, [402, 405, 407, 900, 410, 311, 412, 0]);
    }

    #[test]
    fn no_table_word_phase_and_zero_or_high_slots() {
        let plan = UserDataPlan::of(&[
            at(0, 255, RootType::Table, 0),
            at(1, 0, RootType::ResourceHeap, 1),
            at(2, 255, RootType::ImmediateSampler, 2),
            at(3, 0, RootType::SamplerHeap, 3),
        ]);
        assert!(!plan.has_words());
        let mut out = [0; 4];
        plan.fill_words(&mut out, |_| panic!("empty phase"));
        plan.fill_values(&mut out, &[(255, 0), (0, 99)], |u| 10 + u.dword);
        assert_eq!(out, [0, 11, 12, 13]);
        let empty = UserDataPlan::of(&[]);
        empty.fill_words(&mut out, |_| panic!("empty words"));
        empty.fill_values(&mut out, &[], |_| panic!("empty values"));
        assert_eq!(out, [0, 11, 12, 13]);
    }

    #[derive(Clone, Copy)]
    enum ReadKind {
        Bias,
        Host(u32),
        Title,
    }

    fn read_kind(u: UserData) -> ReadKind {
        if u.root == RootType::Other(USER_VIEW_BIAS) {
            ReadKind::Bias
        } else if let RootType::Other(kind) = u.root {
            ReadKind::Host(kind)
        } else {
            ReadKind::Title
        }
    }

    fn typed_result(u: UserData, kind: ReadKind, salt: u32) -> u32 {
        // Distinct work per callback kind keeps the dispatch comparisons in
        // both old and new timed loops, rather than optimizing them away.
        let kind = match kind {
            ReadKind::Bias => 11,
            ReadKind::Host(k) => k.wrapping_add(17),
            ReadKind::Title => 23,
        };
        result(u, salt ^ kind)
    }

    // The old two passes and search reproduce the released bind's scheduling
    // and made-list semantics. The resolver is a deterministic substitute
    // for the title/host callbacks, not a D3D12 benchmark.
    fn legacy(
        data: &[UserData],
        words: bool,
        made: &[(u8, u32)],
        out: &mut [u32],
        mut word: impl FnMut(UserData) -> u32,
        mut read: impl FnMut(UserData, ReadKind) -> u32,
    ) {
        if words {
            for &u in data {
                if u.root == RootType::Other(USER_TABLE_WORD) {
                    out[u.index as usize] = word(u);
                }
            }
        }
        for &u in data {
            if u.root == RootType::Other(USER_VIEW_BIAS) {
                out[u.index as usize] = read(u, ReadKind::Bias);
                continue;
            }
            if u.root == RootType::Other(USER_TABLE_WORD) {
                continue;
            }
            if let RootType::Other(kind) = u.root {
                out[u.index as usize] = read(u, ReadKind::Host(kind));
                continue;
            }
            let listed = made
                .iter()
                .find(|m| m.0 == u.slot && u.root == RootType::Table);
            out[u.index as usize] = match listed {
                Some(&(_, offset)) => offset,
                None => read(u, ReadKind::Title),
            };
        }
    }

    fn result(u: UserData, salt: u32) -> u32 {
        u.index.wrapping_mul(3) ^ (u.slot as u32).wrapping_mul(5) ^ u.dword ^ salt
    }

    #[test]
    fn compiled_read_order_matches_legacy_for_all_root_kinds_and_mixed_lists() {
        let kinds = [
            RootType::Constants,
            RootType::Descriptor,
            RootType::Table,
            RootType::ImmediateSampler,
            RootType::ResourceHeap,
            RootType::SamplerHeap,
            RootType::Other(USER_VIEW_BIAS),
            RootType::Other(USER_TABLE_WORD),
            RootType::Other(13),
        ];
        let mut seed = 0x1234_5678u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        for size in [0, 1, 4, 16, 64, 128] {
            for _ in 0..64 {
                let data: Vec<_> = (0..size)
                    .map(|_| {
                        at(
                            next() % 64,
                            (next() % 16) as u8,
                            kinds[next() as usize % kinds.len()],
                            next(),
                        )
                    })
                    .collect();
                let plan = UserDataPlan::of(&data);
                assert_eq!(
                    plan.has_words(),
                    data.iter()
                        .any(|u| u.root == RootType::Other(USER_TABLE_WORD))
                );
                for count in [0, 1, 8, 24] {
                    let made: Vec<_> = (0..count).map(|_| ((next() % 16) as u8, next())).collect();
                    let mut before = [0x5a5a; 64];
                    let mut after = before;
                    legacy(
                        &data,
                        plan.has_words(),
                        &made,
                        &mut before,
                        |u| result(u, 1),
                        |u, kind| typed_result(u, kind, 2),
                    );
                    plan.fill_words(&mut after, |u| result(u, 1));
                    plan.fill_values(&mut after, &made, |u| typed_result(u, read_kind(u), 2));
                    assert_eq!(before, after);
                }
            }
        }
    }

    /// cargo test --release -p larp-gpu --lib user_data_plan_component_bench -- --ignored --nocapture
    #[test]
    #[ignore = "component timing; no GPU or game"]
    fn user_data_plan_component_bench() {
        use std::time::Instant;
        const RUNS: usize = 200_000;
        println!(
            "metadata bytes: UserData={}, UserDataPlan={}",
            std::mem::size_of::<UserData>(),
            std::mem::size_of::<UserDataPlan>()
        );
        for (size, words, tables) in [
            (1, 0, 0),
            (1, 0, 1),
            (2, 0, 2),
            (8, 0, 2),
            (24, 0, 8),
            (24, 6, 8),
            (64, 16, 8),
        ] {
            let data: Vec<_> = (0..size)
                .map(|i| {
                    let root = if i < words {
                        RootType::Other(USER_TABLE_WORD)
                    } else if i % 5 == 0 {
                        RootType::Table
                    } else if i % 7 == 0 {
                        RootType::Other(USER_VIEW_BIAS)
                    } else if i % 11 == 0 {
                        RootType::Other(15)
                    } else {
                        RootType::Constants
                    };
                    at(i, (i % 16) as u8, root, i * 2)
                })
                .collect();
            let made: Vec<_> = (0..tables).map(|i| (i as u8, i as u32 * 128)).collect();
            let plan = UserDataPlan::of(&data);
            let mut out = vec![0; size as usize];
            let has_words = plan.has_words();
            let mut run = |new: bool| {
                let start = Instant::now();
                for i in 0..RUNS {
                    let salt = black_box(i as u32);
                    let made = black_box(&made[..]);
                    if new {
                        let p = black_box(&plan);
                        p.fill_words(&mut out, |u| result(u, salt));
                        p.fill_values(&mut out, made, |u| typed_result(u, read_kind(u), salt ^ 1));
                    } else {
                        legacy(
                            black_box(&data),
                            black_box(has_words),
                            made,
                            &mut out,
                            |u| result(u, salt),
                            |u, kind| typed_result(u, kind, salt ^ 1),
                        );
                    }
                    black_box(&out);
                }
                start.elapsed().as_nanos() as f64 / RUNS as f64
            };
            let _ = run(false);
            let _ = run(true);
            let mut old = Vec::new();
            let mut new = Vec::new();
            for pair in 0..7 {
                if pair % 2 == 0 {
                    old.push(run(false));
                    new.push(run(true));
                } else {
                    new.push(run(true));
                    old.push(run(false));
                }
            }
            old.sort_by(f64::total_cmp);
            new.sort_by(f64::total_cmp);
            println!(
                "{size} data ({words} list words, {tables} made): old {:?} ns, plan {:?} ns; median {:.2} -> {:.2} ns",
                old, new, old[3], new[3]
            );
        }
    }
}
