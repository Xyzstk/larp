//! The small performance panel, painted: the frame thread only records frame times ([`frame`]); a
//! shared overlay worker paints the latest sample (GDI, Windows' own fonts) into a picture the
//! overlay blends over the output. The drawing is the author's own, ported from his panels for
//! VIctory and Darner (`painted/*`).

mod canvas;
mod paint;
mod small;

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

use paint::Snapshot;

/// What the 1 % low is of.
const MINUTE_MS: f64 = 60_000.0;
/// After the panel opens, frames are not counted for this long (the first frames after a load or
/// a switch are not the game's usual ones).
const WARM_MS: f64 = 2000.0;
/// The shortest while a rate is figured over.
const MIN_RATE_MS: f64 = 100.0;

/// The frames recorded while the panel shows.
struct Recorder {
    start: Instant,
    /// The last minute's counted frames: when each ended (ms since `start`) and its time.
    minute: VecDeque<(f64, f32)>,
    /// The presents' count and the time at the last paint, and the title's frames since.
    counts: (super::perf::PresentCount, f64, u32),
    last_paint: Option<Instant>,
    /// When the last frame was noted.
    last_frame: Option<Instant>,
}

impl Recorder {
    fn new(presents: super::perf::PresentCount) -> Self {
        Self {
            start: Instant::now(),
            minute: VecDeque::with_capacity(super::perf::MINUTE_SAMPLES),
            counts: (presents, 0.0, 0),
            last_paint: None,
            last_frame: None,
        }
    }
}

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

/// One of the title's frames reached the host's present, while the small panel shows.
pub(super) fn frame(presents: super::perf::PresentCount) {
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    // The size is read again under the lock that hiding the panel takes: a present that read it
    // before F9 turned the panel off must not make a record anew.
    if super::perf::size() != super::perf::Size::Small {
        return;
    }
    let r = held.get_or_insert_with(|| Recorder::new(presents));
    let at = Instant::now();
    let now = at.duration_since(r.start).as_secs_f64() * 1000.0;
    // (The time since the last frame: none at the first.)
    let ms = r
        .last_frame
        .replace(at)
        .map_or(0.0, |last| at.duration_since(last).as_secs_f32() * 1000.0);
    r.counts.2 += 1;
    if ms > 0.0 && now >= WARM_MS {
        r.minute.push_back((now, ms));
        while r.minute.front().is_some_and(|f| now - f.0 > MINUTE_MS) {
            r.minute.pop_front();
        }
    }
    // (Not at the first frames: a rate over a few milliseconds is not one.)
    if !super::perf::refresh_due(r.last_paint, at) || now - r.counts.1 < MIN_RATE_MS {
        return;
    }
    r.last_paint = Some(at);
    let snapshot = r.snapshot(now, presents);
    super::put_content(super::Place::Corner, super::Content::Small(Small(snapshot)));
}

/// F9 or the menu changed the panel's size to `size`: the record goes with the panel.
pub(super) fn sized(size: super::perf::Size) {
    // The sampler lock precedes RECORDER, then the visibility lock. Drop the
    // old panel on every mode change, even before the first new sample.
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    if size != super::perf::Size::Small {
        *held = None;
    }
    super::hide_corner();
}

impl Recorder {
    fn snapshot(&mut self, now: f64, presents: super::perf::PresentCount) -> Snapshot {
        // Rates over the last paint's while.
        let (presents0, at0, frames) = self.counts;
        let secs = ((now - at0) / 1000.0).max(0.001);
        let title = f64::from(frames) / secs;
        let screen = presents.since(presents0).map(|count| count as f64 / secs);
        self.counts = (presents, now, 0);
        let lows = super::perf::frame_lows(self.minute.iter().map(|f| f.1));
        let (times, _, amd) = super::perf::generation();
        Snapshot {
            fps: title,
            frame_ms: if title > 0.0 { 1000.0 / title } else { 0.0 },
            low1_fps: lows.map_or(0.0, |[ms, _, _]| 1000.0 / f64::from(ms)),
            generation: (times, amd),
            // `PRESENTS` tracks NGX and Streamline; AMD's proxy uses DXGI's `GetLastPresentCount()`.
            screen_fps: if times > 1 {
                screen.unwrap_or(title)
            } else {
                title
            },
            counted: lows.is_some(),
        }
    }
}

/// Immutable statistics. The worker uses the requested output even if the
/// window changed size between sampling and drawing.
pub(super) struct Small(Snapshot);

impl Small {
    pub(super) fn paint(&self, height: u32, scale: f32) -> (u32, u32, Vec<[u8; 4]>) {
        let mut canvas = small::paint(&self.0, height, scale);
        shade_straight(
            &mut canvas.px,
            canvas.w,
            0.9 * super::panels::opacity(),
            super::panels::background(),
        );
        (canvas.w, canvas.h, canvas.into_pixels())
    }
}

/// Apply the background gradient and convert premultiplied pixels to straight alpha in one pass.
fn shade_straight(px: &mut [[u8; 4]], w: u32, strength: f32, colour: [[f32; 3]; 4]) {
    let width = w as usize;
    if width == 0 {
        return;
    }
    let rows = px.len() / width;
    let strength = strength.clamp(0.0, 1.0);
    // The old two-pass shade skipped only s <= 0.0; NaN still entered
    // the body. Preserve that comparison for all float inputs.
    let shade = strength > 0.0 || strength.is_nan();
    for (y, row) in px.chunks_exact_mut(width).enumerate() {
        let fy = y as f32 / rows.max(2).saturating_sub(1) as f32;
        for (x, p) in row.iter_mut().enumerate() {
            if shade {
                let fx = x as f32 / w.max(2).saturating_sub(1) as f32;
                let a = f32::from(p[3]) / 255.0;
                let under = strength * (1.0 - a);
                for i in 0..3 {
                    let top = colour[0][i] + (colour[1][i] - colour[0][i]) * fx;
                    let bottom = colour[2][i] + (colour[3][i] - colour[2][i]) * fx;
                    let at = top + (bottom - top) * fy;
                    p[i] = (f32::from(p[i]) + under * at).round().min(255.0) as u8;
                }
                p[3] = ((a + under) * 255.0).round() as u8;
            }

            // Straight alpha is needed by the texture upload; do it before leaving this cache line.
            let alpha = p[3];
            if alpha == 0 {
                *p = [0; 4];
            } else {
                // Keep the integer fast path, but match the old f32 rounding at exact half ties.
                let alpha_u32 = u32::from(alpha);
                let un = |c: u8| {
                    let scaled = u32::from(c) * 255;
                    let whole = scaled / alpha_u32;
                    let remainder = scaled % alpha_u32;
                    if remainder * 2 == alpha_u32 {
                        (f32::from(c) / (f32::from(alpha) / 255.0))
                            .round()
                            .min(255.0) as u8
                    } else {
                        let rounded = if remainder * 2 > alpha_u32 {
                            whole + 1
                        } else {
                            whole
                        };
                        rounded.min(255) as u8
                    }
                };
                p[0] = un(p[0]);
                p[1] = un(p[1]);
                p[2] = un(p[2]);
            }
        }
    }
}

// The shaded raster panel keeps its two-pass byte-buffer path. The small
// GDI painter above uses the fused pixel path.
/// The background's colour gradient under a premultiplied picture `w` wide, `strength(row)` (0 to
/// 1) at each row.
pub(super) fn shade(px: &mut [u8], w: u32, strength: impl Fn(usize) -> f32) {
    // The colour chosen in the menu, at the picture's corners (top left, top right, bottom left,
    // bottom right).
    let colour = super::panels::background();
    let rows = px.len() / (w as usize * 4).max(1);
    for (y, row) in px.chunks_exact_mut((w * 4) as usize).enumerate() {
        let s = strength(y).clamp(0.0, 1.0);
        if s <= 0.0 {
            continue;
        }
        let fy = y as f32 / rows.max(2).saturating_sub(1) as f32;
        for (x, p) in row.chunks_exact_mut(4).enumerate() {
            let fx = x as f32 / w.max(2).saturating_sub(1) as f32;
            let a = f32::from(p[3]) / 255.0;
            let under = s * (1.0 - a);
            for i in 0..3 {
                let top = colour[0][i] + (colour[1][i] - colour[0][i]) * fx;
                let bottom = colour[2][i] + (colour[3][i] - colour[2][i]) * fx;
                let at = top + (bottom - top) * fy;
                p[i] = (f32::from(p[i]) + under * at).round().min(255.0) as u8;
            }
            p[3] = ((a + under) * 255.0).round() as u8;
        }
    }
}

/// Premultiplied RGBA bytes as straight-alpha pixels.
pub(super) fn straight(px: &[u8]) -> Vec<[u8; 4]> {
    px.chunks_exact(4)
        .map(|p| {
            let a = p[3];
            if a == 0 {
                [0, 0, 0, 0]
            } else {
                let un =
                    |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                [un(p[0]), un(p[1]), un(p[2]), a]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_alpha_matches_float_reference_for_every_channel_and_alpha() {
        let mut actual = Vec::with_capacity(256 * 256);
        for alpha in 0..=u8::MAX {
            for channel in 0..=u8::MAX {
                actual.push([channel, channel, channel, alpha]);
            }
        }

        let mut expected = actual.clone();
        for pixel in &mut expected {
            let a = f32::from(pixel[3]) / 255.0;
            if a == 0.0 {
                *pixel = [0; 4];
            } else {
                for channel in &mut pixel[..3] {
                    *channel = (f32::from(*channel) / a).round().min(255.0) as u8;
                }
            }
        }

        shade_straight(&mut actual, 256, 0.0, [[0.0; 3]; 4]);
        assert_eq!(actual, expected);
    }

    #[test]
    fn fused_shade_matches_the_original_two_pass_result() {
        let colour: [[f32; 3]; 4] = [
            [13.0, 23.0, 31.0],
            [41.0, 53.0, 67.0],
            [71.0, 83.0, 97.0],
            [101.0, 113.0, 127.0],
        ];
        let source = vec![
            [0, 0, 0, 0],
            [1, 2, 3, 4],
            [20, 30, 40, 64],
            [40, 60, 80, 128],
            [10, 20, 30, 255],
            [3, 5, 7, 0],
            [80, 70, 60, 32],
            [100, 90, 80, 192],
            [15, 25, 35, 96],
            [45, 55, 65, 160],
            [75, 85, 95, 224],
            [105, 115, 125, 255],
        ];
        let width: u32 = 4;
        for strength in [
            0.0f32,
            0.35,
            0.9,
            1.0,
            f32::NAN,
            f32::NEG_INFINITY,
            f32::INFINITY,
        ] {
            let mut expected = source.clone();
            let rows = expected.len() / width as usize;
            for (y, row) in expected.chunks_exact_mut(width as usize).enumerate() {
                let fy = y as f32 / rows.max(2).saturating_sub(1) as f32;
                for (x, p) in row.iter_mut().enumerate() {
                    let s = strength.clamp(0.0, 1.0);
                    if s <= 0.0 {
                        continue;
                    }
                    let fx = x as f32 / width.max(2).saturating_sub(1) as f32;
                    let a = f32::from(p[3]) / 255.0;
                    let under = s * (1.0 - a);
                    for i in 0..3 {
                        let top = colour[0][i] + (colour[1][i] - colour[0][i]) * fx;
                        let bottom = colour[2][i] + (colour[3][i] - colour[2][i]) * fx;
                        let at = top + (bottom - top) * fy;
                        p[i] = (f32::from(p[i]) + under * at).round().min(255.0) as u8;
                    }
                    p[3] = ((a + under) * 255.0).round() as u8;
                }
            }
            let expected: Vec<[u8; 4]> = expected
                .into_iter()
                .map(|p| {
                    let alpha = p[3];
                    if alpha == 0 {
                        [0; 4]
                    } else {
                        // Match the original float unpremultiply path at exact half ties.
                        let a = f32::from(alpha) / 255.0;
                        let un = |c: u8| (f32::from(c) / a).round().min(255.0) as u8;
                        [un(p[0]), un(p[1]), un(p[2]), alpha]
                    }
                })
                .collect();
            let mut actual = source.clone();
            shade_straight(&mut actual, width, strength, colour);
            assert_eq!(actual, expected, "strength {strength}");
        }
    }

    #[test]
    fn small_panel_paint_renders_through_gdi() {
        let (width, height, pixels) = Small(Snapshot {
            fps: 144.0,
            frame_ms: 6.9,
            low1_fps: 120.0,
            generation: (2, false),
            screen_fps: 144.0,
            counted: true,
        })
        .paint(1440, 1.0);

        assert!(
            width > 0 && height > 0,
            "small panel returned empty dimensions"
        );
        assert_eq!(pixels.len(), width as usize * height as usize);
        assert!(
            pixels.iter().any(|pixel| pixel[3] != 0),
            "GDI-backed panel paint produced no visible pixels"
        );
    }
    #[test]
    #[ignore = "manual Windows benchmark; compare this exact test on base and candidate"]
    fn small_panel_paint_benchmark() {
        fn snapshot() -> Snapshot {
            Snapshot {
                fps: 144.0,
                frame_ms: 6.9,
                low1_fps: 120.0,
                generation: (2, false),
                screen_fps: 144.0,
                counted: true,
            }
        }
        for _ in 0..32 {
            std::hint::black_box(Small(snapshot()).paint(1440, 1.0));
        }
        const ITERATIONS: usize = 512;
        let (mut capacity, mut len) = (0usize, 0usize);
        let start = Instant::now();
        for _ in 0..ITERATIONS {
            let painted = Small(snapshot()).paint(1440, 1.0);
            capacity = capacity.max(painted.2.capacity());
            len = len.max(painted.2.len());
            std::hint::black_box(painted);
        }
        let elapsed = start.elapsed();
        println!(
            "small panel paint: {:.2} us/paint ({ITERATIONS} iterations), peak exported pixels len={len}, capacity={capacity}",
            elapsed.as_secs_f64() * 1_000_000.0 / ITERATIONS as f64
        );
    }
    #[test]
    fn recorder_reserves_a_minute_without_growth_at_500_fps() {
        let mut recorder = Recorder::new(super::super::perf::PresentCount::Layer(0));
        let capacity = recorder.minute.capacity();
        assert!(capacity >= super::super::perf::MINUTE_SAMPLES);
        for _ in 0..super::super::perf::MINUTE_SAMPLES {
            recorder.minute.push_back((0.0, 1.0));
        }
        assert_eq!(recorder.minute.capacity(), capacity);
    }

    /// A recorder with `frames` counted frames in its last minute, as 10 ms ones.
    fn recorder_with(frames: usize) -> Recorder {
        Recorder {
            start: Instant::now(),
            minute: (0..frames).map(|i| (i as f64, 10.0)).collect(),
            counts: (super::super::perf::PresentCount::Layer(0), 0.0, 0),
            last_paint: None,
            last_frame: None,
        }
    }

    /// The 1 % low is shown from 100 frames and includes the whole slow tail.
    #[test]
    fn low_needs_enough_frames() {
        let zero = super::super::perf::PresentCount::Layer(0);
        assert!(!recorder_with(0).snapshot(1000.0, zero).counted);
        assert!(!recorder_with(1).snapshot(1000.0, zero).counted);
        assert!(!recorder_with(99).snapshot(1000.0, zero).counted);
        assert!(recorder_with(100).snapshot(1000.0, zero).counted);
        let mut r = recorder_with(200);
        r.minute[0].1 = 90.0;
        assert_eq!(r.snapshot(2000.0, zero).low1_fps, 20.0);
    }

    /// The panel over a grey picture, at several screens' sizes, written where
    /// `LARP_PANEL_PICTURES` says (nothing is written without it).
    #[test]
    fn pictures() {
        let Some(dir) = std::env::var_os("LARP_PANEL_PICTURES") else {
            return;
        };
        for (w, h) in [
            (1280u32, 720u32),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (2560, 1600),
        ] {
            let s = Snapshot {
                fps: 60.0,
                frame_ms: 16.7,
                low1_fps: 56.0,
                generation: (2, false),
                screen_fps: 120.0,
                counted: true,
            };
            let mut canvas = small::paint(&s, h, super::super::panels::scale());
            shade_straight(
                &mut canvas.px,
                canvas.w,
                0.9 * super::super::panels::opacity(),
                super::super::panels::background(),
            );
            let mut px = vec![[70u8, 80, 90]; (w * h) as usize];
            let (x0, y0) =
                super::super::panels::place((canvas.w, canvas.h), (w, h), (14 * h).div_ceil(941));
            for y in 0..canvas.h.min(h.saturating_sub(y0)) {
                for x in 0..canvas.w.min(w.saturating_sub(x0)) {
                    let [r, g, b, a] = canvas.px[(y * canvas.w + x) as usize];
                    let d = &mut px[((y0 + y) * w + x0 + x) as usize];
                    let mix = |o: u8, c: u8| {
                        ((u32::from(c) * u32::from(a) + u32::from(o) * (255 - u32::from(a))) / 255)
                            as u8
                    };
                    *d = [mix(d[0], r), mix(d[1], g), mix(d[2], b)];
                }
            }
            let mut out = format!("P6 {w} {h} 255\n").into_bytes();
            out.extend(px.iter().flatten());
            std::fs::write(
                std::path::Path::new(&dir).join(format!("small-{w}x{h}.ppm")),
                out,
            )
            .expect("written");
        }
    }
}
