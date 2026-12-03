//! The system tray: an icon in the taskbar's notification area, the macOS menu bar or a Linux
//! desktop's status area, with a tooltip and a menu (Astryx patch R47).
//!
//! An app shows one with [`App::set_tray_icon`](crate::App::set_tray_icon), changes it at run
//! time (a status colour, a new tooltip, a checked item) by setting it again or through
//! [`App::update_tray_icon`](crate::App::update_tray_icon), and hears clicks and menu choices
//! through [`App::on_tray_event`](crate::App::on_tray_event). While a tray icon is shown,
//! [`QuitMode::Default`](crate::QuitMode::Default) keeps the app running when its last window
//! closes, so closing the window hides the app to the tray.

use std::{fmt, sync::Arc};

use anyhow::{Context as _, Result, anyhow};
#[cfg(not(target_family = "wasm"))]
use image::ImageEncoder as _;
use image::{RgbaImage, imageops::FilterType};

use crate::SharedString;

/// The app's icon in the system tray: its picture, the tooltip shown over it and its menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayIcon {
    /// The picture, scaled by each platform to its tray's size.
    pub image: TrayIconImage,
    /// The text shown when the pointer rests on the icon (and read by screen readers).
    pub tooltip: SharedString,
    /// The menu opened by a right click (Windows, macOS) or by the desktop's status area (Linux).
    /// An empty menu opens nothing.
    pub menu: Vec<TrayMenuItem>,
}

impl TrayIcon {
    /// A tray icon with this picture, no tooltip and no menu.
    pub fn new(image: TrayIconImage) -> Self {
        Self {
            image,
            tooltip: SharedString::default(),
            menu: Vec::new(),
        }
    }

    /// Sets the tooltip.
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = tooltip.into();
        self
    }

    /// Sets the menu.
    pub fn menu(mut self, items: impl IntoIterator<Item = TrayMenuItem>) -> Self {
        self.menu = items.into_iter().collect();
        self
    }
}

/// A tray icon's picture: straight (not premultiplied) RGBA pixels, 8 bits a channel, rows from
/// the top.
#[derive(Clone, PartialEq, Eq)]
pub struct TrayIconImage {
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

impl fmt::Debug for TrayIconImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrayIconImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl TrayIconImage {
    /// A picture from straight RGBA pixels, `width * height * 4` bytes, rows from the top.
    pub fn from_rgba(width: u32, height: u32, rgba: impl Into<Arc<[u8]>>) -> Result<Self> {
        let rgba = rgba.into();
        if width == 0 || height == 0 {
            return Err(anyhow!("a tray icon needs at least one pixel"));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .context("the tray icon is too large")?;
        if rgba.len() != expected {
            return Err(anyhow!(
                "a {width} by {height} tray icon needs {expected} bytes of RGBA, not {}",
                rgba.len()
            ));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// A picture decoded from an image file's bytes: PNG, ICO (its largest picture), BMP, JPEG,
    /// GIF, WebP and the other formats GPUI decodes.
    #[cfg(not(target_family = "wasm"))]
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let decoded = image::load_from_memory(bytes)
            .context("failed to decode the tray icon")?
            .to_rgba8();
        let (width, height) = decoded.dimensions();
        Self::from_rgba(width, height, decoded.into_raw())
    }

    /// A picture decoded from an image file's bytes: not in a browser build, which has no tray
    /// and links no image decoder (Astryx patch R58); [`Self::from_rgba`] takes its pixels.
    #[cfg(target_family = "wasm")]
    pub fn from_bytes(_bytes: &[u8]) -> Result<Self> {
        Err(anyhow!(
            "a browser build of GPUI decodes no image file for a tray icon"
        ))
    }

    /// The width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The straight RGBA pixels, rows from the top.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// This picture scaled to `width` by `height` pixels (itself when it has that size). It is
    /// scaled with premultiplied alpha, so transparent pixels leave no dark fringe on the edges.
    pub fn resized(&self, width: u32, height: u32) -> Self {
        if (width, height) == (self.width, self.height) || width == 0 || height == 0 {
            return self.clone();
        }
        let mut premultiplied = self.rgba.to_vec();
        for pixel in premultiplied.chunks_exact_mut(4) {
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
        let Some(source) = RgbaImage::from_raw(self.width, self.height, premultiplied) else {
            return self.clone();
        };
        let mut scaled =
            image::imageops::resize(&source, width, height, FilterType::Lanczos3).into_raw();
        for pixel in scaled.chunks_exact_mut(4) {
            let alpha = u16::from(pixel[3]);
            if alpha == 0 {
                pixel[..3].fill(0);
                continue;
            }
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
        Self {
            width,
            height,
            rgba: scaled.into(),
        }
    }

    /// The picture encoded as a PNG file.
    #[cfg(not(target_family = "wasm"))]
    pub fn to_png(&self) -> Result<Vec<u8>> {
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                &self.rgba,
                self.width,
                self.height,
                image::ExtendedColorType::Rgba8,
            )
            .context("failed to encode the tray icon")?;
        Ok(png)
    }

    /// The picture encoded as a PNG file: not in a browser build, which has no tray and links
    /// no PNG codec (Astryx patch R58).
    #[cfg(target_family = "wasm")]
    pub fn to_png(&self) -> Result<Vec<u8>> {
        Err(anyhow!("a browser build of GPUI encodes no PNG"))
    }
}

/// An entry of a tray icon's menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayMenuItem {
    /// An item that reports [`TrayEvent::MenuItem`] with its `id` when chosen.
    Action {
        /// Reported when the item is chosen.
        id: SharedString,
        /// The item's text.
        label: SharedString,
        /// Whether it can be chosen; a disabled item is greyed out.
        enabled: bool,
        /// `Some` for an item with a check mark, ticked when `true`; `None` for a plain item.
        checked: Option<bool>,
    },
    /// A line between groups of items.
    Separator,
    /// An item that opens a menu of its own.
    Submenu {
        /// The item's text.
        label: SharedString,
        /// Whether it opens; a disabled submenu is greyed out.
        enabled: bool,
        /// Its items.
        items: Vec<TrayMenuItem>,
    },
}

impl TrayMenuItem {
    /// An enabled item without a check mark.
    pub fn action(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self::Action {
            id: id.into(),
            label: label.into(),
            enabled: true,
            checked: None,
        }
    }

    /// A separator.
    pub fn separator() -> Self {
        Self::Separator
    }

    /// An enabled submenu.
    pub fn submenu(
        label: impl Into<SharedString>,
        items: impl IntoIterator<Item = TrayMenuItem>,
    ) -> Self {
        Self::Submenu {
            label: label.into(),
            enabled: true,
            items: items.into_iter().collect(),
        }
    }

    /// Enables or disables an item or a submenu; a separator stays as it is.
    pub fn enabled(mut self, enabled: bool) -> Self {
        match &mut self {
            Self::Action { enabled: e, .. } | Self::Submenu { enabled: e, .. } => *e = enabled,
            Self::Separator => {}
        }
        self
    }

    /// Gives an item a check mark, ticked when `checked`; other entries stay as they are.
    pub fn checked(mut self, checked: bool) -> Self {
        if let Self::Action { checked: c, .. } = &mut self {
            *c = Some(checked);
        }
        self
    }
}

/// What the person did with the tray icon, reported to [`App::on_tray_event`](crate::App::on_tray_event).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    /// The icon was clicked with the primary button, or activated from the keyboard (Windows), or
    /// the desktop asked to activate it (Linux's `Activate`).
    Click,
    /// The icon was double-clicked (Windows, macOS). The click it completes is reported first.
    DoubleClick,
    /// The menu item with this id was chosen.
    MenuItem(SharedString),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_needs_four_bytes_a_pixel() {
        assert!(TrayIconImage::from_rgba(2, 2, vec![0; 16]).is_ok());
        assert!(TrayIconImage::from_rgba(2, 2, vec![0; 15]).is_err());
        assert!(TrayIconImage::from_rgba(0, 2, Vec::new()).is_err());
    }

    #[test]
    fn a_picture_round_trips_through_png() {
        let pixels: Vec<u8> = (0..4 * 4 * 4).map(|byte| byte as u8).collect();
        let image = TrayIconImage::from_rgba(4, 4, pixels.clone()).unwrap();
        let decoded = TrayIconImage::from_bytes(&image.to_png().unwrap()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (4, 4));
        assert_eq!(decoded.rgba(), pixels.as_slice());
    }

    #[test]
    fn scaling_leaves_no_dark_fringe() {
        // An opaque green square in the middle of a transparent 8 by 8 picture whose transparent
        // pixels are black: scaled straight, the edges would darken towards black.
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for y in 2..6 {
            for x in 2..6 {
                let offset = (y * 8 + x) * 4;
                pixels[offset..offset + 4].copy_from_slice(&[0x3f, 0xb9, 0x50, 0xff]);
            }
        }
        let image = TrayIconImage::from_rgba(8, 8, pixels).unwrap();
        let scaled = image.resized(5, 5);
        assert_eq!((scaled.width(), scaled.height()), (5, 5));
        for pixel in scaled.rgba().chunks_exact(4) {
            if pixel[3] > 16 {
                assert!(
                    pixel[1] > 0xa0,
                    "a partly covered pixel keeps the square's colour: {pixel:?}"
                );
            }
        }
        assert_eq!(image.resized(8, 8), image);
    }

    #[test]
    fn menu_items_are_built_as_described() {
        let menu = [
            TrayMenuItem::action("open", "Open LAM ASM"),
            TrayMenuItem::action("alerts", "Notifications").checked(true),
            TrayMenuItem::separator().enabled(false).checked(true),
            TrayMenuItem::submenu(
                "More",
                [TrayMenuItem::action("quit", "Quit").enabled(false)],
            )
            .enabled(false),
        ];
        assert_eq!(
            menu[1],
            TrayMenuItem::Action {
                id: "alerts".into(),
                label: "Notifications".into(),
                enabled: true,
                checked: Some(true),
            }
        );
        assert_eq!(menu[2], TrayMenuItem::Separator);
        let TrayMenuItem::Submenu { enabled, items, .. } = &menu[3] else {
            panic!("a submenu");
        };
        assert!(!enabled);
        assert!(matches!(
            items[0],
            TrayMenuItem::Action {
                enabled: false,
                checked: None,
                ..
            }
        ));
    }
}
