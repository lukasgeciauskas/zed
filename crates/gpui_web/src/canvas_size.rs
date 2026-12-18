//! Astryx patch R81: the canvas's size in device pixels, from what a ResizeObserver reports.
//!
//! A browser reports the canvas's device-pixel box (`devicePixelContentBoxSize`) and its CSS
//! box (`contentRect`); GPUI draws at the first and lays out at it divided by the page's
//! `devicePixelRatio`. Chrome's device emulation (DevTools' device mode, and the DevTools
//! protocol's `Emulation.setDeviceMetricsOverride` that headless measuring tools use) sets
//! `devicePixelRatio` to the emulated scale but reports the device-pixel box in CSS pixels
//! (a 390 x 844 phone at 3x: 390 x 844 device pixels, not 1170 x 2532). GPUI then laid the app
//! out for a window a third as wide and drew it three times too large. When the device-pixel box
//! is the CSS box although the ratio says it cannot be, the CSS box times the ratio is the size,
//! as on a browser without the device-pixel box (Safari); otherwise the device-pixel box stays,
//! exact to the pixel.

/// The canvas's size in device pixels: `device` (the device-pixel box) unless it is the CSS box
/// `css` under a ratio `dpr` that makes those differ by more than a pixel, then `css` times
/// `dpr`, rounded.
pub(crate) fn device_pixel_size(device: (u32, u32), css: (f64, f64), dpr: f64) -> (u32, u32) {
    let scaled = ((css.0 * dpr).round(), (css.1 * dpr).round());
    let near = |a: f64, b: f64| (a - b).abs() <= 1.0;
    let device_is_css = near(f64::from(device.0), css.0) && near(f64::from(device.1), css.1);
    let ratio_disagrees =
        !near(f64::from(device.0), scaled.0) || !near(f64::from(device.1), scaled.1);
    if device_is_css && ratio_disagrees {
        (scaled.0 as u32, scaled.1 as u32)
    } else {
        device
    }
}

#[cfg(test)]
mod tests {
    use super::device_pixel_size;

    #[test]
    fn a_browser_that_reports_device_pixels_keeps_them() {
        // A phone at 2.625x, a desktop at 1x and 1.25x: the box as reported, to the pixel.
        assert_eq!(
            device_pixel_size((1081, 2214), (412.0, 843.5), 2.625),
            (1081, 2214)
        );
        assert_eq!(
            device_pixel_size((1284, 805), (1284.0, 805.0), 1.0),
            (1284, 805)
        );
        assert_eq!(
            device_pixel_size((1601, 1001), (1280.8, 800.8), 1.25),
            (1601, 1001)
        );
    }

    #[test]
    fn an_emulated_ratio_with_a_css_sized_box_is_scaled() {
        // Chrome's emulation of a 390 x 844 phone at 3x reports 390 x 844 device pixels.
        assert_eq!(
            device_pixel_size((390, 844), (390.0, 844.0), 3.0),
            (1170, 2532)
        );
        assert_eq!(
            device_pixel_size((412, 915), (412.0, 915.0), 2.625),
            (1082, 2402)
        );
    }

    #[test]
    fn a_box_too_small_to_tell_is_the_same_either_way() {
        // At 1x the two agree; an empty canvas stays empty.
        assert_eq!(device_pixel_size((0, 0), (0.0, 0.0), 3.0), (0, 0));
        assert_eq!(device_pixel_size((1, 1), (1.0, 1.0), 1.0), (1, 1));
    }
}
