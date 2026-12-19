//! Astryx patch R79: which browser wheel events are a mouse wheel's notches
//! ([`gpui::ScrollSource::Wheel`]), which a scroller glides over.

/// `WheelEvent.DOM_DELTA_PIXEL`.
const DOM_DELTA_PIXEL: u32 = 0;
/// A legacy `wheelDelta` tick (`WHEEL_DELTA`).
const TICK: f64 = 120.;
/// The least a notch moves, in CSS pixels a tick: a line. Chromium moves 100 px a notch on
/// Windows at the system's 3 lines (33 px at one line); Linux 53 px.
const NOTCH_PIXELS: f64 = 16.;

/// Whether a wheel event is a notch: its delta in lines or pages (Firefox's mouse wheel), or,
/// where `pixel_notches` (Chromium off macOS), in pixels with the legacy
/// `wheelDeltaX`/`wheelDeltaY` a whole number of ticks against the movement on every axis that
/// moves, each tick moving a line or more. A trackpad's pixels are no whole number of ticks; a
/// synthetic event's are (Chrome DevTools gives every `mouseWheel` one tick), so a small one is
/// held to the line. Elsewhere a pixel event is a trackpad's: macOS gives its trackpads whole
/// ticks, and Firefox's legacy field follows its pixels (three units a pixel).
pub(crate) fn is_wheel_notch(
    delta_mode: u32,
    delta: (f64, f64),
    wheel_delta: (Option<f64>, Option<f64>),
    pixel_notches: bool,
) -> bool {
    if delta_mode != DOM_DELTA_PIXEL {
        return delta.0 != 0. || delta.1 != 0.;
    }
    if !pixel_notches || (delta.0 == 0. && delta.1 == 0.) {
        return false;
    }
    pixel_axis_is_notch(delta.0, wheel_delta.0) && pixel_axis_is_notch(delta.1, wheel_delta.1)
}

fn pixel_axis_is_notch(delta: f64, wheel_delta: Option<f64>) -> bool {
    if delta == 0. {
        return true;
    }
    let Some(wheel_delta) = wheel_delta else {
        return false;
    };
    let ticks = wheel_delta / TICK;
    ticks != 0.
        && ticks.fract() == 0.
        && ticks.signum() == -delta.signum()
        && delta.abs() / ticks.abs() >= NOTCH_PIXELS
}

#[cfg(test)]
mod tests {
    use super::is_wheel_notch;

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
            true
        ));
        assert!(is_wheel_notch(
            PIXELS,
            (0., -200.),
            (Some(0.), Some(240.)),
            true
        ));
        // Shift turns it sideways.
        assert!(is_wheel_notch(
            PIXELS,
            (100., 0.),
            (Some(-120.), Some(0.)),
            true
        ));
        // At one line a notch.
        assert!(is_wheel_notch(
            PIXELS,
            (0., 33.),
            (Some(0.), Some(-120.)),
            true
        ));
        // A precision touchpad: fractions of a tick.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 4.5),
            (Some(0.), Some(-16.)),
            true
        ));
        assert!(!is_wheel_notch(
            PIXELS,
            (2., 7.),
            (Some(-3.), Some(-10.)),
            true
        ));
        // DevTools' mouseWheel: one tick whatever it moves; 4 px is no notch.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 4.),
            (Some(0.), Some(-120.)),
            true
        ));
        assert!(is_wheel_notch(
            PIXELS,
            (0., 100.),
            (Some(0.), Some(-120.)),
            true
        ));
        // A tick with the movement, not against it: no notch.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 100.),
            (Some(0.), Some(120.)),
            true
        ));
        // A browser without the legacy fields.
        assert!(!is_wheel_notch(PIXELS, (0., 100.), (None, None), true));
        // Firefox (or Chromium on macOS): pixels are a trackpad's, whatever the legacy field.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 40.),
            (Some(0.), Some(-120.)),
            false
        ));
        // Nothing moved.
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 0.),
            (Some(0.), Some(-120.)),
            true
        ));
    }

    #[test]
    fn lines_and_pages_are_notches_everywhere_and_pixels_only_in_chromium_off_macos() {
        assert!(is_wheel_notch(LINES, (0., 3.), (None, None), true));
        assert!(is_wheel_notch(PAGES, (0., -1.), (None, None), false));
        assert!(is_wheel_notch(LINES, (0., 3.), (None, None), false));
        assert!(!is_wheel_notch(LINES, (0., 0.), (None, None), true));
        assert!(!is_wheel_notch(
            PIXELS,
            (0., 120.),
            (Some(0.), Some(-360.)),
            false
        ));
    }
}
