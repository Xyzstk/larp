//! Preserve an already-recorded input-view key across setters that leave
//! every used title view unchanged. The recording key, not title addresses
//! alone, is still compared at the next draw. No host view or owner is
//! stored here, and the draw's repeat-use notes are unaffected.

/// List/refresh generation, registry sequence, frame and vertex-slot mask.
/// Index recordings use a zero mask. A missing key is never made here.
pub(super) type InputKey = ((u64, u64), u64, u64, u32);
const SLOTS: usize = 32;

/// Only affected slots of the last recorded layout matter. Iterating the
/// mask avoids checking unused descriptors. The caller truncates the range
/// to the title-side array before shifting the mask.
#[inline]
fn active_changed<T: Eq>(
    before: &[T],
    mut active: u32,
    mut changed: impl FnMut(usize, &T) -> bool,
) -> bool {
    while active != 0 {
        let i = active.trailing_zeros() as usize;
        let Some(old) = before.get(i) else { break };
        if changed(i, old) {
            return true;
        }
        active &= active - 1;
    }
    false
}

/// Apply the title's vertex setter; retain the old recording only if its
/// selected slots did not change. Unused slots still receive their new
/// descriptors so a later pipeline mask change resolves them afresh.
#[inline]
pub(super) fn set_vertices<T: Copy + Eq>(
    slots: &mut [T; SLOTS],
    key: &mut Option<InputKey>,
    start: u32,
    views: &[T],
) {
    let Some(tail) = slots.get_mut(start as usize..) else {
        return;
    };
    let count = tail.len().min(views.len());
    if count == 0 {
        return;
    }
    let before = &mut tail[..count];
    let after = &views[..count];
    if let Some(recorded) = *key
        && active_changed(before, recorded.3 >> start, |i, old| *old != after[i])
    {
        *key = None;
    }
    before.copy_from_slice(after);
}

/// Apply a clear with the same bounded range as a vertex setter. Clearing
/// an already empty active slot or an inactive slot leaves the key alone.
#[inline]
pub(super) fn clear_vertices<T: Copy + Eq + Default>(
    slots: &mut [T; SLOTS],
    key: &mut Option<InputKey>,
    start: u32,
    count: u32,
) {
    let Some(tail) = slots.get_mut(start as usize..) else {
        return;
    };
    let count = tail.len().min(count as usize);
    if count == 0 {
        return;
    }
    let before = &mut tail[..count];
    let empty = T::default();
    if let Some(recorded) = *key
        && active_changed(before, recorded.3 >> start, |_, old| *old != empty)
    {
        *key = None;
    }
    before.fill(empty);
}

/// An index setter changes the recording only if its title view changed.
#[inline]
pub(super) fn set_index<T: Copy + Eq + Default>(
    current: &mut T,
    key: &mut Option<InputKey>,
    view: Option<&T>,
) {
    let next = view.copied().unwrap_or_default();
    if *current != next {
        *key = None;
        *current = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{hint::black_box, time::Instant};

    // Same fields and size as title VertexView/IndexView (not a buffer).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    struct View {
        address: u64,
        size: u32,
        stride_or_format: u32,
    }

    fn view(n: u32) -> View {
        View {
            address: u64::from(n) * 4096,
            size: n + 4,
            stride_or_format: n + 5,
        }
    }

    fn key(mask: u32) -> InputKey {
        ((19, 3), 7, 11, mask)
    }

    #[test]
    fn exact_active_descriptors_and_bounds_control_vertex_invalidation() {
        let mut slots = [View::default(); 32];
        slots[3] = view(1);
        slots[31] = view(2);
        let saved = key((1 << 3) | (1 << 31));
        let mut recorded = Some(saved);
        set_vertices(&mut slots, &mut recorded, 3, &[view(1)]);
        assert_eq!(recorded, Some(saved));
        set_vertices(&mut slots, &mut recorded, 4, &[view(6), view(7)]);
        assert_eq!(recorded, Some(saved));
        assert_eq!(
            &slots[4..6],
            &[view(6), view(7)],
            "inactive slots still updated"
        );

        // A later pipeline that reads slot 4 cannot match the old key.
        assert_ne!(recorded, Some(key(saved.3 | (1 << 4))));
        for changed in [
            ((20, 3), 7, 11, saved.3),
            ((19, 4), 7, 11, saved.3),
            ((19, 3), 8, 11, saved.3),
            ((19, 3), 7, 12, saved.3),
        ] {
            assert_ne!(recorded, Some(changed));
        }

        // Every field matters, not just title address.
        for changed in [
            View {
                address: 0x9000,
                ..view(1)
            },
            View {
                size: 18,
                ..view(1)
            },
            View {
                stride_or_format: 20,
                ..view(1)
            },
        ] {
            slots[3] = view(1);
            recorded = Some(saved);
            set_vertices(&mut slots, &mut recorded, 3, &[changed]);
            assert_eq!(recorded, None);
            assert_eq!(slots[3], changed);
        }

        // Truncate at slot 31 rather than shifting by 32 or reading beyond.
        recorded = Some(saved);
        set_vertices(&mut slots, &mut recorded, 31, &[view(2), view(9)]);
        assert_eq!(recorded, Some(saved));
        set_vertices(&mut slots, &mut recorded, 32, &[view(9)]);
        set_vertices(&mut slots, &mut recorded, u32::MAX, &[view(9)]);
        clear_vertices(&mut slots, &mut recorded, 32, u32::MAX);
        assert_eq!(recorded, Some(saved));
        clear_vertices(&mut slots, &mut recorded, 4, 2);
        assert_eq!(recorded, Some(saved));
        assert_eq!(&slots[4..6], &[View::default(); 2]);
        clear_vertices(&mut slots, &mut recorded, 31, u32::MAX);
        assert_eq!(recorded, None);
        assert_eq!(slots[31], View::default());
        // Never invent a key after a refused/partial initial resolution.
        set_vertices(&mut slots, &mut recorded, 3, &[view(1)]);
        assert_eq!(recorded, None);
    }

    #[test]
    fn index_format_size_and_address_are_exact_and_none_is_a_clear() {
        let mut current = view(2);
        let mut recorded = Some(key(0));
        set_index(&mut current, &mut recorded, Some(&view(2)));
        assert_eq!(recorded, Some(key(0)));
        for changed in [
            View {
                address: 99,
                ..view(2)
            },
            View {
                size: 99,
                ..view(2)
            },
            View {
                stride_or_format: 99,
                ..view(2)
            },
        ] {
            current = view(2);
            recorded = Some(key(0));
            set_index(&mut current, &mut recorded, Some(&changed));
            assert_eq!(recorded, None);
            assert_eq!(current, changed);
        }
        recorded = Some(key(0));
        set_index(&mut current, &mut recorded, None);
        assert_eq!(current, View::default());
        assert_eq!(recorded, None);
        set_index(&mut current, &mut recorded, None);
        assert_eq!(recorded, None);
    }

    #[test]
    fn no_reused_key_observes_different_active_title_views() {
        let mut now = [View::default(); 32];
        let mut sent = now;
        let mut recorded = None;
        let mut seed = 0x5678u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        let mut epoch = key(0);
        for step in 0..10_000 {
            let from = next() % 35;
            let count = next() % 10;
            let incoming: Vec<_> = (0..count)
                .map(|_| {
                    if next() % 4 == 0 {
                        View::default()
                    } else {
                        view(next() % 8)
                    }
                })
                .collect();
            let before = now;
            let was = recorded;
            if step % 4 == 0 {
                clear_vertices(&mut now, &mut recorded, from, count);
            } else {
                set_vertices(&mut now, &mut recorded, from, &incoming);
            }
            if let Some(k) = was {
                let active_changed = (0..32).any(|i| k.3 & (1u32 << i) != 0 && before[i] != now[i]);
                assert_eq!(recorded, if active_changed { None } else { Some(k) });
            }
            // Independently model draw's existing key test. A mask/registry/
            // list/refresh/frame change or a failed resolution never reuses.
            if step % 5 == 0 {
                epoch.3 = next();
            }
            if step % 13 == 0 {
                epoch.0.0 += 1;
            }
            if step % 7 == 0 {
                epoch.0.1 += 1;
            }
            if step % 9 == 0 {
                epoch.1 += 1;
            }
            if step % 11 == 0 {
                epoch.2 += 1;
            }
            if recorded == Some(epoch) {
                for i in 0..32 {
                    if epoch.3 & (1u32 << i) != 0 {
                        assert_eq!(now[i], sent[i]);
                    }
                }
            } else {
                sent = now;
                recorded = (step % 17 != 0).then_some(epoch);
            }
        }
    }

    // Baseline setter behavior: write in-bounds slots, always invalidate.
    fn old_set(slots: &mut [View; 32], key: &mut Option<InputKey>, start: u32, views: &[View]) {
        *key = None;
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = slots.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    /// cargo test --release -p larp-gpu --lib input_key_component_bench -- --ignored --nocapture
    #[test]
    #[ignore = "CPU metadata timing and number of avoided invalidations only"]
    fn input_key_component_bench() {
        const DRAWS: usize = 200_000;
        for (count, change) in [
            (1, 0),
            (1, 1),
            (2, 0),
            (2, 1),
            (8, 0),
            (8, 1),
            (8, 2),
            (32, 0),
            (32, 1),
            (32, 2),
            (8, 3),
        ] {
            // change: 0 repeated, 1 active single field, 2 inactive slot,
            // 3 no standing key across setters. All cases write fresh title
            // metadata exactly, no mock GPU/driver cost is timed.
            let mut active = u32::MAX >> (32 - count);
            if change == 2 {
                active &= !(1 << (count - 1));
            }
            let recorded = key(active);
            let initial = [view(1); 32];
            let run = |new: bool| {
                let mut slots = initial;
                let mut cached = (change != 3).then_some(recorded);
                let mut incoming = initial;
                let mut records = 0usize;
                let start = Instant::now();
                for draw in 0..DRAWS {
                    if change == 1 {
                        incoming[0].size = (draw & 1) as u32 + 40;
                    }
                    if change == 2 {
                        incoming[count - 1].size = (draw & 1) as u32 + 40;
                    }
                    let data = black_box(&incoming[..count]);
                    if new {
                        set_vertices(&mut slots, &mut cached, 0, data);
                    } else {
                        old_set(&mut slots, &mut cached, 0, data);
                    }
                    if black_box(cached) != Some(black_box(recorded)) {
                        records += 1;
                        if change != 3 {
                            cached = Some(recorded);
                        }
                    }
                    black_box(&slots);
                }
                (start.elapsed().as_nanos() as f64 / DRAWS as f64, records)
            };
            let _ = run(false);
            let _ = run(true);
            let mut a = Vec::new();
            let mut b = Vec::new();
            for pair in 0..7 {
                if pair % 2 == 0 {
                    a.push(run(false));
                    b.push(run(true));
                } else {
                    b.push(run(true));
                    a.push(run(false));
                }
            }
            a.sort_by(|x, y| x.0.total_cmp(&y.0));
            b.sort_by(|x, y| x.0.total_cmp(&y.0));
            assert_eq!(a[3].1, DRAWS);
            assert_eq!(b[3].1, if change == 0 || change == 2 { 0 } else { DRAWS });
            println!(
                "{count} slots case {change}: old {:?}, new {:?}, medians ns {:.2}->{:.2}, recordings {}->{}",
                a, b, a[3].0, b[3].0, a[3].1, b[3].1
            );
        }
    }
}
