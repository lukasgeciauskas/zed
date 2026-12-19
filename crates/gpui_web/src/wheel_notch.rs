//! Astryx patch R79: which browser wheel events are a mouse wheel's notches
//! ([`gpui::ScrollSource::Wheel`]), which a scroller glides over.

/// `WheelEvent.DOM_DELTA_PIXEL`.
const DOM_DELTA_PIXEL: u32 = 0;
/// A legacy `wheelDelta` tick (`WHEEL_DELTA`).
const TICK: f64 = 120.;
/// The least a notch moves, in CSS pixels a tick: a line. Chromium moves 100 px a notch on
/// Windows at the system's 3 lines (33 px at one line); Linux 53 px.
const NOTCH_PIXELS: f64 = 16.;
/// Firefox's legacy `wheelDelta` for an event that counted no ticks: three units a CSS pixel
/// (`WheelEvent::kTrustedDeltaToWheelDelta`).
const FIREFOX_UNITS_A_PIXEL: f64 = 3.;
/// `WheelEvent.DOM_DELTA_LINE`.
const DOM_DELTA_LINE: u32 = 1;
/// A line of a wheel event in lines, in CSS pixels: Firefox's own (its default font's line).
/// Its notch, the system's 3 lines at its 200% override, moves its pages 102 px (LAM ASM's wheel
/// driver, 2026-12-19), as Chromium's 100.
const LINE_PIXELS: f64 = 17.;

/// Astryx patch R79: a wheel event's movement in CSS pixels where it came in lines (Firefox's
/// mouse wheel, read `deltaMode` first), so a notch moves a page as far as in the browser's
/// own pages and reaches the app as Chromium's does, in pixels; else `None` (pixels, and
/// pages as before).
pub(crate) fn line_pixels(delta_mode: u32, delta: (f64, f64)) -> Option<(f64, f64)> {
    (delta_mode == DOM_DELTA_LINE).then(|| (delta.0 * LINE_PIXELS, delta.1 * LINE_PIXELS))
}

/// How a browser's wheel events in pixels carry a mouse wheel's notches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PixelNotches {
    /// Never: pixels are a trackpad's. Safari, and every browser on macOS (Chromium gives a
    /// Mac's trackpad whole ticks).
    None,
    /// Chromium off macOS: 100 px a notch on Windows, its legacy `wheelDeltaX`/`wheelDeltaY`
    /// a whole number of ticks against the movement.
    Chromium,
    /// Firefox off macOS (Astryx patch R79, Firefox's notches). A notch comes in lines when the
    /// page asks `deltaMode` before the deltas, as GPUI does; when a script on the page read a
    /// delta first, Firefox gives it in pixels instead (the lines times the line's height, 102
    /// px on Windows; bug 1392460, `WheelEvent::DeltaMode`). Its legacy field then still
    /// counts the wheel's ticks (120 a tick: Windows' `WM_MOUSEWHEEL`, GTK's scroll steps),
    /// while a trackpad's (a pan: DirectManipulation, GTK, macOS) counts none and is three
    /// units a pixel, a whole tick at 40 px.
    Firefox,
}

impl PixelNotches {
    /// The page's browser: `user_agent_data` is whether `navigator.userAgentData` exists
    /// (Chromium alone has it), `moz_inner_screen` whether `window.mozInnerScreenX` does
    /// (Firefox alone has it).
    pub(crate) fn of_browser(is_mac: bool, user_agent_data: bool, moz_inner_screen: bool) -> Self {
        if is_mac {
            PixelNotches::None
        } else if user_agent_data {
            PixelNotches::Chromium
        } else if moz_inner_screen {
            PixelNotches::Firefox
        } else {
            PixelNotches::None
        }
    }
}

/// Whether a wheel event is a notch: its delta in lines or pages (Firefox's mouse wheel, read
/// `deltaMode` first), or in pixels as `pixel_notches` says, the legacy
/// `wheelDeltaX`/`wheelDeltaY` a whole number of ticks against the movement on every axis that
/// moves, each tick moving a line or more. A trackpad's pixels are no whole number of ticks; a
/// synthetic event's are (Chrome DevTools gives every `mouseWheel` one tick), so a small one is
/// held to the line. In Firefox the ticks must be ones its pixels do not explain (three units a
/// pixel: a trackpad's 40 px is a tick). Elsewhere a pixel event is a trackpad's: macOS gives
/// its trackpads whole ticks.
pub(crate) fn is_wheel_notch(
    delta_mode: u32,
    delta: (f64, f64),
    wheel_delta: (Option<f64>, Option<f64>),
    pixel_notches: PixelNotches,
) -> bool {
    if delta_mode != DOM_DELTA_PIXEL {
        return delta.0 != 0. || delta.1 != 0.;
    }
    if pixel_notches == PixelNotches::None || (delta.0 == 0. && delta.1 == 0.) {
        return false;
    }
    pixel_axis_is_notch(delta.0, wheel_delta.0, pixel_notches)
        && pixel_axis_is_notch(delta.1, wheel_delta.1, pixel_notches)
}

fn pixel_axis_is_notch(delta: f64, wheel_delta: Option<f64>, pixel_notches: PixelNotches) -> bool {
    if delta == 0. {
        return true;
    }
    let Some(wheel_delta) = wheel_delta else {
        return false;
    };
    let ticks = wheel_delta / TICK;
    let whole_ticks = ticks != 0.
        && ticks.fract() == 0.
        && ticks.signum() == -delta.signum()
        && delta.abs() / ticks.abs() >= NOTCH_PIXELS;
    match pixel_notches {
        PixelNotches::None => false,
        PixelNotches::Chromium => whole_ticks,
        PixelNotches::Firefox => {
            whole_ticks && (wheel_delta + (delta * FIREFOX_UNITS_A_PIXEL).round()).abs() > 1.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PixelNotches, is_wheel_notch, line_pixels};

    const PIXELS: u32 = 0;
    const LINES: u32 = 1;
    const PAGES: u32 = 2;

    #[test]
    fn chromiums_notches_are_notches_and_a_trackpad_is_not() {
        // Chrome on Windows: 100 px and one tick against it, a notch (also two at once).
        assert!(is_wheel_notch(
            PIXELS,
            (0., 100.),
            (Some(0.), Some(-120.)),
            PixelNotches::Chromium
        ));
        assert!(is_wheel_notch(
            PIXELS,
            (0., -200.),
            (Some(0.), Some(240.)),
            PixelNotches::Chromium
        ));
        // Shift turns it sideways.
        assert!(is_wheel_notch(
            PIXELS,
            (100., 0.),
            (Some(-120.), Some(0.)),
            PixelNotches::Chromium
        ));
        // At one line a notch.
        assert!(is_wheel_notch(
            PIXELS,
            (0., 33.),
            (Some(0.), Some(-120.)),
            PixelNotches::Chromium
        ));
        // A precision touchpad: fractions of a tick.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 4.5),
            (Some(0.), Some(-16.)),
            PixelNotches::Chromium
        ));
        assert!(!is_wheel_notch(
            PIXELS,
            (2., 7.),
            (Some(-3.), Some(-10.)),
            PixelNotches::Chromium
        ));
        // DevTools' mouseWheel: one tick whatever it moves; 4 px is no notch.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 4.),
            (Some(0.), Some(-120.)),
            PixelNotches::Chromium
        ));
        assert!(is_wheel_notch(
            PIXELS,
            (0., 100.),
            (Some(0.), Some(-120.)),
            PixelNotches::Chromium
        ));
        // A tick with the movement, not against it: no notch.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 100.),
            (Some(0.), Some(120.)),
            PixelNotches::Chromium
        ));
        // A browser without the legacy fields.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 100.),
            (None, None),
            PixelNotches::Chromium
        ));
        // Firefox (or Chromium on macOS): pixels are a trackpad's, whatever the legacy field.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 40.),
            (Some(0.), Some(-120.)),
            PixelNotches::None
        ));
        // Nothing moved.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 0.),
            (Some(0.), Some(-120.)),
            PixelNotches::Chromium
        ));
    }

    #[test]
    fn lines_and_pages_are_notches_everywhere_and_pixels_only_in_chromium_off_macos() {
        assert!(is_wheel_notch(
            LINES,
            (0., 3.),
            (None, None),
            PixelNotches::Chromium
        ));
        assert!(is_wheel_notch(
            PAGES,
            (0., -1.),
            (None, None),
            PixelNotches::None
        ));
        assert!(is_wheel_notch(
            LINES,
            (0., 3.),
            (None, None),
            PixelNotches::None
        ));
        assert!(!is_wheel_notch(
            LINES,
            (0., 0.),
            (None, None),
            PixelNotches::Chromium
        ));
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 120.),
            (Some(0.), Some(-360.)),
            PixelNotches::None
        ));
    }

    /// One wheel event as a page reads it: `deltaMode`, `(deltaX, deltaY)` and the legacy
    /// `(wheelDeltaX, wheelDeltaY)`.
    type Read = (u32, (f64, f64), (Option<f64>, Option<f64>));

    /// A vertical event.
    fn y(mode: u32, delta_y: f64, wheel_delta_y: f64) -> Read {
        (mode, (0., delta_y), (Some(0.), Some(wheel_delta_y)))
    }

    /// Firefox's legacy field for an event that counted no ticks (`WheelEvent::WheelDeltaY`).
    fn firefox_field(pixels: f64) -> f64 {
        -(pixels * 3.).round()
    }

    /// Firefox 161 on Windows, a mouse notch about every 60 ms, as the lead's wheel driver sent
    /// them (2026-12-19, `ff-wheel-design.json` and `ff-wheel-customize.json`): the reader's own
    /// listener read `deltaY` before `deltaMode`, so Firefox gave each notch in pixels (the
    /// system's 3 lines at Firefox's 200% override, 17 px a line), one event a notch, and on a
    /// busy page several notches coalesced into one event, its deltas summed and its ticks the
    /// first notch's (`CoalescedWheelData::Coalesce`). The reader logged no `wheelDeltaY`:
    /// Firefox's is the notch's ticks, -120 a notch down (`WinMouseScrollHandler`'s
    /// `mWheelTicksY`, `WheelEvent::WheelDeltaY`).
    fn firefox_notches_deltas_read_first() -> Vec<Read> {
        let mut reads = Vec::new();
        reads.extend((0..10).map(|_| y(PIXELS, 102., -120.)));
        reads.extend((0..10).map(|_| y(PIXELS, -102., 120.)));
        for coalesced in [204., 816., -408., -102., -204.] {
            reads.push(y(PIXELS, coalesced, -120. * f64::signum(coalesced)));
        }
        reads
    }

    /// The same notches where the page asks `deltaMode` first, as GPUI does: lines, 6 a notch
    /// (the system's 3 at Firefox's 200% override), the field as above.
    fn firefox_notches_mode_read_first() -> Vec<Read> {
        let mut reads = Vec::new();
        reads.extend((0..10).map(|_| y(LINES, 6., -120.)));
        reads.extend((0..10).map(|_| y(LINES, -6., 120.)));
        reads.push(y(LINES, 48., -120.));
        reads
    }

    /// A trackpad in Firefox: a pan (DirectManipulation on Windows, GTK, macOS) comes in pixels
    /// with no ticks, so its field is three units a pixel; a flick speeds up and slows down,
    /// both ways, and at 40 and 80 px its field is a whole number of ticks. Then a touchpad
    /// whose driver posts `WM_MOUSEWHEEL` fractions of a notch, read deltas first: its pixels
    /// are its lines', its field its fractional ticks.
    fn firefox_trackpad() -> Vec<Read> {
        let mut reads = Vec::new();
        for pixels in [
            0.75, 2.25, 4.5, 9., 13.5, 20., 26.5, 40., 33.25, 80., 52.5, 18., 6., 3., 1.5, 0.75,
        ] {
            for direction in [1., -1.] {
                let pixels = pixels * direction;
                reads.push(y(PIXELS, pixels, firefox_field(pixels)));
            }
        }
        // Diagonal, and sideways at 40 px.
        reads.push((
            PIXELS,
            (7.5, 12.),
            (Some(firefox_field(7.5)), Some(firefox_field(12.))),
        ));
        reads.push((PIXELS, (40., 0.), (Some(firefox_field(40.)), Some(0.))));
        for (ticks, direction) in [(0.125, 1.), (0.25, -1.), (0.5, 1.), (0.375, -1.)] {
            let pixels = ticks * 102. * direction;
            reads.push(y(PIXELS, pixels, -(ticks * 120. * direction).trunc()));
        }
        reads
    }

    /// Chrome on Windows: 100 px a notch, one tick against it (Rustryx's `browser-check
    /// --wheel-glide`), two coalesced, and Shift's sideways notch.
    fn chrome_notches() -> Vec<Read> {
        let mut reads = Vec::new();
        reads.extend((0..10).map(|_| y(PIXELS, 100., -120.)));
        reads.extend((0..10).map(|_| y(PIXELS, -100., 120.)));
        reads.push(y(PIXELS, 200., -240.));
        reads.push((PIXELS, (100., 0.), (Some(-120.), Some(0.))));
        reads
    }

    /// Chrome and a precision touchpad: fractions of a tick (R79's recorded pairs), and
    /// DevTools' synthetic `mouseWheel` of 4 px with a whole tick.
    fn chrome_trackpad() -> Vec<Read> {
        vec![
            y(PIXELS, 4.5, -16.),
            y(PIXELS, -4.5, 16.),
            (PIXELS, (2., 7.), (Some(-3.), Some(-10.))),
            y(PIXELS, 4., -120.),
        ]
    }

    fn notches(reads: &[Read], pixel_notches: PixelNotches) -> Vec<bool> {
        reads
            .iter()
            .map(|&(mode, delta, wheel_delta)| {
                is_wheel_notch(mode, delta, wheel_delta, pixel_notches)
            })
            .collect()
    }

    #[test]
    fn a_firefox_notch_is_a_notch_however_the_page_read_it() {
        let deltas_first = firefox_notches_deltas_read_first();
        assert!(
            notches(&deltas_first, PixelNotches::Firefox)
                .iter()
                .all(|&notch| notch)
        );
        // Before, Firefox's pixels were a trackpad's: the notches jumped.
        assert!(
            notches(&deltas_first, PixelNotches::None)
                .iter()
                .all(|&notch| !notch)
        );
        let mode_first = firefox_notches_mode_read_first();
        for pixel_notches in [PixelNotches::Firefox, PixelNotches::None] {
            assert!(
                notches(&mode_first, pixel_notches)
                    .iter()
                    .all(|&notch| notch)
            );
        }
    }

    #[test]
    fn a_firefox_trackpad_is_never_a_notch() {
        let trackpad = firefox_trackpad();
        assert_eq!(
            notches(&trackpad, PixelNotches::Firefox),
            vec![false; trackpad.len()],
            "{trackpad:?}"
        );
        // At 40 px its field is a whole tick against the movement, as Chromium's notch's is.
        assert!(is_wheel_notch(
            PIXELS,
            (0., 40.),
            (Some(0.), Some(firefox_field(40.))),
            PixelNotches::Chromium
        ));
        // A notch of 40 px a tick, which its pixels explain, is taken for a trackpad's (it
        // jumps, as before).
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 80.),
            (Some(0.), Some(-240.)),
            PixelNotches::Firefox
        ));
    }

    #[test]
    fn chromes_reads_are_classified_as_before() {
        let notch_reads = chrome_notches();
        assert!(
            notches(&notch_reads, PixelNotches::Chromium)
                .iter()
                .all(|&notch| notch)
        );
        let trackpad = chrome_trackpad();
        assert_eq!(
            notches(&trackpad, PixelNotches::Chromium),
            vec![false; trackpad.len()]
        );
    }

    /// R79's rule before Firefox's notches, kept to hold Chromium's and the other browsers'
    /// answers to it.
    fn r79_is_wheel_notch(
        delta_mode: u32,
        delta: (f64, f64),
        wheel_delta: (Option<f64>, Option<f64>),
        pixel_notches: bool,
    ) -> bool {
        fn axis(delta: f64, wheel_delta: Option<f64>) -> bool {
            if delta == 0. {
                return true;
            }
            let Some(wheel_delta) = wheel_delta else {
                return false;
            };
            let ticks = wheel_delta / 120.;
            ticks != 0.
                && ticks.fract() == 0.
                && ticks.signum() == -delta.signum()
                && delta.abs() / ticks.abs() >= 16.
        }
        if delta_mode != PIXELS {
            return delta.0 != 0. || delta.1 != 0.;
        }
        if !pixel_notches || (delta.0 == 0. && delta.1 == 0.) {
            return false;
        }
        axis(delta.0, wheel_delta.0) && axis(delta.1, wheel_delta.1)
    }

    /// The equivalence test: every read recorded here and a grid of deltas and fields (both
    /// axes, every mode, with and without the legacy fields) gets R79's answer from the
    /// Chromium and no-pixel-notch rules; the Firefox rule differs from the no-pixel-notch
    /// rule only on pixels with whole ticks its pixels do not explain.
    #[test]
    fn chromium_and_the_other_browsers_answer_as_r79_did() {
        let check = |(mode, delta, wheel_delta): Read| {
            assert_eq!(
                is_wheel_notch(mode, delta, wheel_delta, PixelNotches::Chromium),
                r79_is_wheel_notch(mode, delta, wheel_delta, true),
                "{mode} {delta:?} {wheel_delta:?}"
            );
            let before = r79_is_wheel_notch(mode, delta, wheel_delta, false);
            assert_eq!(
                is_wheel_notch(mode, delta, wheel_delta, PixelNotches::None),
                before
            );
            let firefox = is_wheel_notch(mode, delta, wheel_delta, PixelNotches::Firefox);
            if firefox != before {
                let unexplained = |delta: f64, field: Option<f64>| {
                    delta == 0.
                        || field.is_some_and(|field| (field + (delta * 3.).round()).abs() > 1.)
                };
                assert!(
                    firefox
                        && mode == PIXELS
                        && r79_is_wheel_notch(mode, delta, wheel_delta, true)
                        && unexplained(delta.0, wheel_delta.0)
                        && unexplained(delta.1, wheel_delta.1),
                    "{mode} {delta:?} {wheel_delta:?}"
                );
            }
        };
        for list in [
            firefox_notches_deltas_read_first(),
            firefox_notches_mode_read_first(),
            firefox_trackpad(),
            chrome_notches(),
            chrome_trackpad(),
        ] {
            list.into_iter().for_each(check);
        }
        let fields: Vec<Option<f64>> = (-50..=50)
            .map(|unit| Some(f64::from(unit) * 12.))
            .chain([Some(-16.), Some(5.), None])
            .collect();
        for quarter in -1200..=1200 {
            let delta = f64::from(quarter) / 4.;
            for &field in &fields {
                for mode in [PIXELS, LINES, PAGES] {
                    check((mode, (0., delta), (Some(0.), field)));
                    check((mode, (delta, 0.), (field, Some(0.))));
                    check((mode, (delta, delta / 2.), (field, field)));
                }
            }
        }
    }

    #[test]
    fn a_notch_in_lines_moves_as_far_as_in_firefoxs_own_pages() {
        // Firefox's notch, read deltaMode first: 6 lines, 102 px as its own pages move.
        for read in firefox_notches_mode_read_first() {
            let (mode, delta, _) = read;
            let pixels = line_pixels(mode, delta).expect("in lines");
            assert_eq!(pixels, (0., delta.1 * 17.));
        }
        assert_eq!(line_pixels(LINES, (0., 6.)), Some((0., 102.)));
        assert_eq!(line_pixels(LINES, (-3., 0.)), Some((-51., 0.)));
        // Pixels (Chromium's notch, a trackpad) and pages are left as they came.
        for read in chrome_notches().into_iter().chain(firefox_trackpad()) {
            assert_eq!(line_pixels(read.0, read.1), None);
        }
        assert_eq!(line_pixels(PAGES, (0., 1.)), None);
    }

    #[test]
    fn the_rule_follows_the_browser() {
        // Chromium, Firefox, another browser, each off and on macOS.
        assert_eq!(
            PixelNotches::of_browser(false, true, false),
            PixelNotches::Chromium
        );
        assert_eq!(
            PixelNotches::of_browser(false, false, true),
            PixelNotches::Firefox
        );
        assert_eq!(
            PixelNotches::of_browser(false, false, false),
            PixelNotches::None
        );
        for (user_agent_data, moz_inner_screen) in [(true, false), (false, true), (false, false)] {
            assert_eq!(
                PixelNotches::of_browser(true, user_agent_data, moz_inner_screen),
                PixelNotches::None
            );
        }
    }
}
