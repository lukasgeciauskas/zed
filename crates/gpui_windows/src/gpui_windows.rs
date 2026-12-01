#![cfg(target_os = "windows")]

mod clipboard;
mod destination_list;
mod dialog;
mod direct_manipulation;
mod direct_write;
mod directx_atlas;
mod directx_devices;
mod directx_renderer;
mod dispatcher;
mod display;
mod events;
/// Astryx patch R51: frames on demand.
mod frame_demand;
mod keyboard;
mod native_picker;
mod platform;
mod system_notifications;
mod system_settings;
/// Astryx patch R47: the tray icon.
mod tray;
mod util;
mod vsync;
mod window;
mod wrapper;

pub(crate) use clipboard::*;
pub(crate) use destination_list::*;
pub(crate) use direct_write::*;
pub(crate) use directx_atlas::*;
pub(crate) use directx_devices::*;
pub(crate) use directx_renderer::*;
pub(crate) use dispatcher::*;
pub(crate) use display::*;
pub(crate) use events::*;
pub(crate) use frame_demand::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
pub(crate) use system_notifications::*;
pub(crate) use system_settings::*;
pub(crate) use tray::WindowsTray;
pub(crate) use util::*;
pub(crate) use vsync::*;
pub(crate) use window::*;
pub(crate) use wrapper::*;

pub use platform::WindowsPlatform;
/// Astryx patch R48: registering an unpackaged app's notification activator.
pub use system_notifications::{
    NOTIFICATION_ACTIVATED_ARGUMENT, NotificationActivation, notification_activator_clsid,
    register_notification_activation, unregister_notification_activation,
};

#[cfg(feature = "test-support")]
pub use directx_renderer::DirectXHeadlessRenderer;

/// The Windows text system (DirectWrite) on its own, for a headless app that renders with
/// [`DirectXHeadlessRenderer`] (Astryx patch R26).
#[cfg(feature = "test-support")]
pub fn headless_text_system() -> anyhow::Result<std::sync::Arc<dyn gpui::PlatformTextSystem>> {
    Ok(std::sync::Arc::new(
        direct_write::DirectWriteTextSystem::new()?,
    ))
}

pub(crate) use windows::Win32::Foundation::HWND;
