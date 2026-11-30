//! The tray icon on Windows (Astryx patch R47): `Shell_NotifyIconW` (version 4) with a hidden
//! window of its own that takes the icon's messages, a popup menu built from the description on
//! each right click, and an `HICON` made from the picture at the taskbar's small icon size.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Once,
};

use anyhow::{Context as _, Result};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    ForegroundExecutor, SharedString, Task, TrayEvent, TrayIcon, TrayIconImage, TrayMenuItem,
};
use gpui_util::ResultExt as _;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi},
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, ChangeWindowMessageFilterEx, CreateIcon, CreatePopupMenu,
                CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
                GWLP_USERDATA, GetSystemMetrics, GetWindowLongPtrW, HICON, HMENU, KillTimer,
                MENU_ITEM_FLAGS, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
                MSGFLT_ALLOW, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
                SM_MENUDROPALIGNMENT, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
                TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN,
                TPM_RIGHTBUTTON, TrackPopupMenuEx, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU,
                WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_NULL, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{HSTRING, PCWSTR, w},
};

/// The one icon an app shows.
const TRAY_ICON_ID: u32 = 1;
/// The message the shell sends the tray window about its icon.
const WM_GPUI_TRAY: u32 = WM_APP + 1;
/// `NIN_SELECT | NINF_KEY`: the icon activated from the keyboard (Enter or Space).
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
/// The timer that retries adding the icon while the taskbar isn't there yet (at sign-in).
const ADD_RETRY_TIMER: usize = 1;
const ADD_RETRY_INTERVAL_MS: u32 = 2_000;
/// About a minute of retries; after that the icon waits for the taskbar's `TaskbarCreated`.
const ADD_RETRIES: u32 = 30;
const TRAY_WINDOW_CLASS: PCWSTR = w!("GPUI::TrayIcon");

/// The platform's tray: the icon's window while an icon is shown, and the app's event callback.
pub(crate) struct WindowsTray {
    window: Option<TrayWindow>,
    sender: mpsc::UnboundedSender<TrayEvent>,
    receiver: Option<mpsc::UnboundedReceiver<TrayEvent>>,
    callback: Rc<RefCell<Option<Box<dyn FnMut(TrayEvent)>>>>,
    _events: Option<Task<()>>,
}

impl WindowsTray {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded();
        Self {
            window: None,
            sender,
            receiver: Some(receiver),
            callback: Rc::new(RefCell::new(None)),
            _events: None,
        }
    }

    /// Shows the icon, changes it, or with `None` removes it.
    pub(crate) fn set(&mut self, icon: Option<&TrayIcon>) -> Result<()> {
        let Some(icon) = icon else {
            self.window = None;
            return Ok(());
        };
        if self.window.is_none() {
            self.window = Some(TrayWindow::new(self.sender.clone())?);
        }
        if let Some(window) = &self.window {
            window.show(icon)?;
        }
        Ok(())
    }

    /// Clicks and menu choices reach `callback` on the main thread, from a task: the window
    /// procedure never calls into the app, which may be busy when the shell sends a message.
    pub(crate) fn on_event(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(TrayEvent)>,
    ) {
        *self.callback.borrow_mut() = Some(callback);
        if let Some(mut receiver) = self.receiver.take() {
            let callback = self.callback.clone();
            self._events = Some(executor.spawn(async move {
                while let Some(event) = receiver.next().await {
                    // Taken out for the call: it may replace itself or change the icon.
                    let taken = callback.borrow_mut().take();
                    if let Some(mut taken) = taken {
                        taken(event);
                        callback.borrow_mut().get_or_insert(taken);
                    }
                }
            }));
        }
    }
}

/// The hidden top-level window that owns the icon. Top-level, not message-only: only top-level
/// windows hear the `TaskbarCreated` broadcast after Explorer restarts, and a popup menu needs a
/// window that can come to the foreground.
struct TrayWindow {
    hwnd: HWND,
    shared: Rc<TrayShared>,
}

struct TrayShared {
    events: mpsc::UnboundedSender<TrayEvent>,
    /// The icon as last described.
    shown: RefCell<Option<TrayIcon>>,
    hicon: Cell<Option<HICON>>,
    /// Whether the shell has the icon.
    added: Cell<bool>,
    retries: Cell<u32>,
    input: RefCell<TrayInput>,
    taskbar_created: u32,
}

impl TrayWindow {
    fn new(events: mpsc::UnboundedSender<TrayEvent>) -> Result<Self> {
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(tray_window_procedure),
                lpszClassName: TRAY_WINDOW_CLASS,
                ..Default::default()
            };
            RegisterClassW(&class);
        });
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0),
                TRAY_WINDOW_CLASS,
                w!("GPUI tray icon"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .context("failed to create the tray icon's window")?;
        if taskbar_created != 0 {
            // An elevated app still hears Explorer's broadcast.
            unsafe { ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None) }
                .log_err();
        }
        let shared = Rc::new(TrayShared {
            events,
            shown: RefCell::new(None),
            hicon: Cell::new(None),
            added: Cell::new(false),
            retries: Cell::new(0),
            input: RefCell::new(TrayInput::default()),
            taskbar_created,
        });
        // The window holds a count of the state, given back when the window goes.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize) };
        Ok(Self { hwnd, shared })
    }

    fn show(&self, icon: &TrayIcon) -> Result<()> {
        let image_changed = self
            .shared
            .shown
            .borrow()
            .as_ref()
            .is_none_or(|shown| shown.image != icon.image);
        let replaced = if image_changed {
            let size = small_icon_size();
            let hicon = create_icon(&icon.image.resized(size, size))?;
            self.shared.hicon.replace(Some(hicon))
        } else {
            None
        };
        *self.shared.shown.borrow_mut() = Some(icon.clone());
        if self.shared.added.get() {
            let data = self.shared.notify_data(self.hwnd);
            if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
                // The shell lost the icon (Explorer restarted, say): add it again.
                self.shared.added.set(false);
                self.shared.add(self.hwnd);
            }
        } else {
            self.shared.add(self.hwnd);
        }
        if let Some(replaced) = replaced {
            unsafe { DestroyIcon(replaced) }.log_err();
        }
        Ok(())
    }
}

impl Drop for TrayWindow {
    fn drop(&mut self) {
        unsafe {
            if self.shared.added.get() {
                let data = self.shared.notify_data(self.hwnd);
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
            let _ = KillTimer(Some(self.hwnd), ADD_RETRY_TIMER);
            let state = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) as *const TrayShared;
            if !state.is_null() {
                drop(Rc::from_raw(state));
            }
            DestroyWindow(self.hwnd).log_err();
            if let Some(hicon) = self.shared.hicon.take() {
                DestroyIcon(hicon).log_err();
            }
        }
    }
}

impl TrayShared {
    fn notify_data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_GPUI_TRAY,
            hIcon: self.hicon.get().unwrap_or_default(),
            ..Default::default()
        };
        if let Some(icon) = self.shown.borrow().as_ref() {
            data.szTip = tooltip_buffer(&icon.tooltip);
        }
        data
    }

    /// Adds the icon to the notification area; while the taskbar isn't there yet (an app that
    /// starts at sign-in), retries on a timer and then on Explorer's `TaskbarCreated`.
    fn add(&self, hwnd: HWND) {
        let mut data = self.notify_data(hwnd);
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
            self.added.set(true);
            self.retries.set(0);
            unsafe {
                let _ = KillTimer(Some(hwnd), ADD_RETRY_TIMER);
            }
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            if !unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) }.as_bool() {
                log::warn!("the shell refused the tray icon's version 4 messages");
            }
        } else if self.retries.get() < ADD_RETRIES {
            if self.retries.get() == 0 {
                log::info!("the taskbar took no tray icon yet; retrying");
            }
            self.retries.set(self.retries.get() + 1);
            unsafe { SetTimer(Some(hwnd), ADD_RETRY_TIMER, ADD_RETRY_INTERVAL_MS, None) };
        } else {
            log::warn!("the taskbar took no tray icon; waiting for it to restart");
            unsafe {
                let _ = KillTimer(Some(hwnd), ADD_RETRY_TIMER);
            }
        }
    }

    fn handle_message(&self, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        match message {
            WM_GPUI_TRAY => {
                // Version 4: the event in the low word of `lparam`, the icon's anchor point (in
                // screen coordinates) in `wparam`.
                let event = (lparam.0 as u32) & 0xffff;
                let action = self.input.borrow_mut().on_message(event);
                match action {
                    Some(TrayInputAction::Event(event)) => {
                        self.events.unbounded_send(event).ok();
                    }
                    Some(TrayInputAction::OpenMenu) => {
                        let x = (wparam.0 & 0xffff) as u16 as i16 as i32;
                        let y = ((wparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
                        self.open_menu(hwnd, x, y);
                    }
                    None => {}
                }
                true
            }
            WM_TIMER if wparam.0 == ADD_RETRY_TIMER => {
                if !self.added.get() {
                    self.add(hwnd);
                }
                true
            }
            _ if message != 0 && message == self.taskbar_created => {
                // Explorer started again with an empty notification area.
                if self.shown.borrow().is_some() {
                    self.added.set(false);
                    self.retries.set(0);
                    self.add(hwnd);
                }
                true
            }
            _ => false,
        }
    }

    fn open_menu(&self, hwnd: HWND, x: i32, y: i32) {
        let items = match self.shown.borrow().as_ref() {
            Some(icon) if !icon.menu.is_empty() => icon.menu.clone(),
            _ => return,
        };
        let mut ids = Vec::new();
        let Some(menu) = build_menu(&items, &mut ids).log_err() else {
            return;
        };
        let command = unsafe {
            // The menu closes when it loses the foreground only if its window has it (KB135788).
            let _ = SetForegroundWindow(hwnd);
            let alignment = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
                TPM_RIGHTALIGN
            } else {
                TPM_LEFTALIGN
            };
            let command = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | alignment).0,
                x,
                y,
                hwnd,
                None,
            );
            PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)).log_err();
            DestroyMenu(menu).log_err();
            command.0 as usize
        };
        if let Some(id) = command.checked_sub(1).and_then(|index| ids.get(index)) {
            self.events
                .unbounded_send(TrayEvent::MenuItem(id.clone()))
                .ok();
        }
    }
}

unsafe extern "system" fn tray_window_procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const TrayShared;
    if !state.is_null() {
        // A count of its own for the call: a menu choice may lead the app to remove the icon
        // while its menu is open.
        let shared = unsafe {
            Rc::increment_strong_count(state);
            Rc::from_raw(state)
        };
        if shared.handle_message(hwnd, message, wparam, lparam) {
            return LRESULT(0);
        }
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// What the shell's messages about the icon mean, as version 4 sends them: `NIN_SELECT` for a
/// click, `NIN_KEYSELECT` for Enter or Space, `WM_LBUTTONDBLCLK` for a double click and
/// `WM_CONTEXTMENU` for a right click or the menu key.
#[derive(Default)]
struct TrayInput {
    /// A double click's second press ends with a `NIN_SELECT` too; it is no click of its own.
    after_double_click: bool,
}

#[derive(Debug, PartialEq)]
enum TrayInputAction {
    Event(TrayEvent),
    OpenMenu,
}

impl TrayInput {
    fn on_message(&mut self, message: u32) -> Option<TrayInputAction> {
        match message {
            WM_LBUTTONDOWN => {
                self.after_double_click = false;
                None
            }
            WM_LBUTTONDBLCLK => {
                self.after_double_click = true;
                Some(TrayInputAction::Event(TrayEvent::DoubleClick))
            }
            NIN_SELECT if std::mem::take(&mut self.after_double_click) => None,
            NIN_SELECT | NIN_KEYSELECT => Some(TrayInputAction::Event(TrayEvent::Click)),
            WM_CONTEXTMENU => Some(TrayInputAction::OpenMenu),
            _ => None,
        }
    }
}

/// The taskbar's small icon size, in pixels, at the system's DPI.
fn small_icon_size() -> u32 {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
    size.max(16) as u32
}

/// An icon handle with the picture's pixels, alpha included.
fn create_icon(image: &TrayIconImage) -> Result<HICON> {
    let (width, height) = (image.width(), image.height());
    let mut bgra = Vec::with_capacity(image.rgba().len());
    for pixel in image.rgba().chunks_exact(4) {
        bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
    }
    let mask = transparency_mask(image);
    unsafe {
        CreateIcon(
            None,
            width as i32,
            height as i32,
            1,
            32,
            mask.as_ptr(),
            bgra.as_ptr(),
        )
    }
    .context("failed to create the tray icon's picture")
}

/// The icon's AND mask: one bit a pixel, set where the picture is transparent, in rows padded
/// to 16 bits as monochrome bitmaps are.
fn transparency_mask(image: &TrayIconImage) -> Vec<u8> {
    let (width, height) = (image.width() as usize, image.height() as usize);
    let stride = width.div_ceil(16) * 2;
    let mut mask = vec![0u8; stride * height];
    for (index, pixel) in image.rgba().chunks_exact(4).enumerate() {
        let (x, y) = (index % width, index / width);
        if pixel[3] == 0 {
            mask[y * stride + x / 8] |= 0x80 >> (x % 8);
        }
    }
    mask
}

/// The tooltip as the shell's 128 UTF-16 units, cut at a character and NUL-terminated.
fn tooltip_buffer(text: &str) -> [u16; 128] {
    let mut buffer = [0u16; 128];
    let mut length = 0;
    for character in text.chars() {
        let mut units = [0u16; 2];
        let units = character.encode_utf16(&mut units);
        if length + units.len() > buffer.len() - 1 {
            break;
        }
        buffer[length..length + units.len()].copy_from_slice(units);
        length += units.len();
    }
    buffer
}

/// A menu label with its ampersands doubled: Windows reads a single one as a mnemonic.
fn menu_label(label: &str) -> HSTRING {
    HSTRING::from(label.replace('&', "&&"))
}

/// A popup menu for `items`. Each item's command is its place in `ids` plus one (zero is
/// "nothing chosen"), in the order of a depth-first walk.
fn build_menu(items: &[TrayMenuItem], ids: &mut Vec<SharedString>) -> Result<HMENU> {
    let menu = unsafe { CreatePopupMenu() }.context("failed to create the tray menu")?;
    if let Err(error) = append_items(menu, items, ids) {
        unsafe { DestroyMenu(menu) }.log_err();
        return Err(error);
    }
    Ok(menu)
}

fn append_items(menu: HMENU, items: &[TrayMenuItem], ids: &mut Vec<SharedString>) -> Result<()> {
    for item in items {
        match item {
            TrayMenuItem::Action {
                id,
                label,
                enabled,
                checked,
            } => {
                ids.push(id.clone());
                let mut flags = MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                if *checked == Some(true) {
                    flags |= MF_CHECKED;
                }
                unsafe { AppendMenuW(menu, flags, ids.len(), &menu_label(label)) }?;
            }
            TrayMenuItem::Separator => unsafe {
                AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?
            },
            TrayMenuItem::Submenu {
                label,
                enabled,
                items,
            } => {
                // The parent owns the submenu once appended, and destroys it with itself.
                let submenu = build_menu(items, ids)?;
                let mut flags: MENU_ITEM_FLAGS = MF_POPUP | MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                if let Err(error) =
                    unsafe { AppendMenuW(menu, flags, submenu.0 as usize, &menu_label(label)) }
                {
                    unsafe { DestroyMenu(submenu) }.log_err();
                    return Err(error.into());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW},
        UI::WindowsAndMessaging::{
            GetIconInfo, GetMenuItemCount, GetMenuItemID, GetMenuState, GetMenuStringW, GetSubMenu,
            ICONINFO, IsWindowVisible, MF_BYPOSITION, SendMessageW,
        },
    };

    fn picture(size: u32) -> TrayIconImage {
        let mut pixels = Vec::new();
        for index in 0..size * size {
            let opaque = index % size >= size / 2;
            pixels.extend_from_slice(&[0x3f, 0xb9, 0x50, if opaque { 0xff } else { 0 }]);
        }
        TrayIconImage::from_rgba(size, size, pixels).unwrap()
    }

    // Astryx patch R47: the icon handle holds the picture at its size with 32-bit colour (its
    // alpha), and a mask set where it is transparent.
    #[test]
    fn the_icon_has_the_pictures_size_and_alpha() {
        let image = picture(20);
        let mask = transparency_mask(&image);
        assert_eq!(mask.len(), 4 * 20, "rows padded to 16 bits");
        assert_eq!(mask[0], 0xff, "the left half is transparent");
        assert_eq!(mask[1] & 0xc0, 0xc0);
        assert_eq!(mask[1] & 0x03, 0, "the right half is opaque");

        let icon = create_icon(&image).unwrap();
        let mut info = ICONINFO::default();
        unsafe { GetIconInfo(icon, &mut info) }.unwrap();
        let mut bitmap = BITMAP::default();
        let read = unsafe {
            GetObjectW(
                info.hbmColor.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bitmap as *mut BITMAP as *mut _),
            )
        };
        assert!(read > 0);
        assert_eq!((bitmap.bmWidth, bitmap.bmHeight), (20, 20));
        assert_eq!(bitmap.bmBitsPixel, 32);
        unsafe {
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
            DestroyIcon(icon).unwrap();
        }
    }

    fn menu_text(menu: HMENU, position: u32) -> String {
        let mut buffer = [0u16; 64];
        let length = unsafe { GetMenuStringW(menu, position, Some(&mut buffer), MF_BYPOSITION) };
        String::from_utf16_lossy(&buffer[..length as usize])
    }

    // The menu holds the described items: labels (ampersands kept), commands in a depth-first
    // order, greyed and checked states, separators and submenus.
    #[test]
    fn the_menu_holds_the_items_described() {
        let items = [
            TrayMenuItem::action("open", "Open LAM ASM"),
            TrayMenuItem::action("alerts", "Alerts & updates").checked(true),
            TrayMenuItem::separator(),
            TrayMenuItem::submenu(
                "Accounts",
                [
                    TrayMenuItem::action("demo", "Demo").enabled(false),
                    TrayMenuItem::action("live", "Live").checked(false),
                ],
            ),
            TrayMenuItem::action("close", "Close the window"),
        ];
        let mut ids = Vec::new();
        let menu = build_menu(&items, &mut ids).unwrap();
        assert_eq!(
            ids,
            ["open", "alerts", "demo", "live", "close"].map(SharedString::from)
        );
        unsafe {
            assert_eq!(GetMenuItemCount(Some(menu)), 5);
            assert_eq!(menu_text(menu, 0), "Open LAM ASM");
            assert_eq!(GetMenuItemID(menu, 0), 1);
            assert_eq!(menu_text(menu, 1), "Alerts && updates");
            assert_ne!(GetMenuState(menu, 1, MF_BYPOSITION) & MF_CHECKED.0, 0);
            assert_ne!(GetMenuState(menu, 2, MF_BYPOSITION) & MF_SEPARATOR.0, 0);
            let submenu = GetSubMenu(menu, 3);
            assert!(!submenu.is_invalid());
            assert_eq!(menu_text(menu, 3), "Accounts");
            assert_eq!(GetMenuItemID(submenu, 0), 3);
            assert_ne!(GetMenuState(submenu, 0, MF_BYPOSITION) & MF_GRAYED.0, 0);
            assert_eq!(GetMenuState(submenu, 1, MF_BYPOSITION) & MF_CHECKED.0, 0);
            assert_eq!(GetMenuItemID(menu, 4), 5);
            DestroyMenu(menu).unwrap();
        }
    }

    // The shell's version 4 messages: a click, a double click reported after the click it
    // completes (and not as a third click), the keyboard's Enter, and the menu.
    #[test]
    fn the_shells_messages_become_clicks_and_the_menu() {
        let mut input = TrayInput::default();
        let mut events = Vec::new();
        for message in [
            WM_LBUTTONDOWN,
            NIN_SELECT,
            WM_LBUTTONDBLCLK,
            NIN_SELECT,
            WM_LBUTTONDOWN,
            NIN_SELECT,
            NIN_KEYSELECT,
            WM_CONTEXTMENU,
        ] {
            events.extend(input.on_message(message));
        }
        assert_eq!(
            events,
            [
                TrayInputAction::Event(TrayEvent::Click),
                TrayInputAction::Event(TrayEvent::DoubleClick),
                TrayInputAction::Event(TrayEvent::Click),
                TrayInputAction::Event(TrayEvent::Click),
                TrayInputAction::OpenMenu,
            ]
        );
    }

    // The tooltip fits the shell's buffer and is never cut inside a character.
    #[test]
    fn the_tooltip_fits_the_shells_buffer() {
        let short = tooltip_buffer("LAM ASM: 2 of 2 accounts connected");
        assert_eq!(
            String::from_utf16_lossy(&short[..34]),
            "LAM ASM: 2 of 2 accounts connected"
        );
        assert_eq!(short[34], 0);

        let long = format!("{}\u{1F7E2}", "a".repeat(126));
        let buffer = tooltip_buffer(&long);
        assert_eq!(buffer[125], u16::from(b'a'));
        assert_eq!(
            buffer[126], 0,
            "the emoji's two units don't fit in the last one"
        );
        assert_eq!(buffer[127], 0);
    }

    // The icon's window is never shown, and the shell's messages to it reach the app as events.
    #[test]
    fn the_hidden_window_hears_the_icons_messages() {
        let (sender, mut receiver) = mpsc::unbounded();
        let window = TrayWindow::new(sender).unwrap();
        assert!(!unsafe { IsWindowVisible(window.hwnd) }.as_bool());
        unsafe {
            SendMessageW(
                window.hwnd,
                WM_GPUI_TRAY,
                Some(WPARAM(0)),
                Some(LPARAM(NIN_SELECT as isize)),
            );
            SendMessageW(
                window.hwnd,
                WM_GPUI_TRAY,
                Some(WPARAM(0)),
                Some(LPARAM(WM_LBUTTONDBLCLK as isize)),
            );
        }
        assert_eq!(receiver.try_recv().ok(), Some(TrayEvent::Click));
        assert_eq!(receiver.try_recv().ok(), Some(TrayEvent::DoubleClick));
        assert!(
            !window.shared.added.get(),
            "nothing reached the notification area"
        );
        drop(window);
        assert!(
            receiver.try_recv().is_err_and(|error| error.is_closed()),
            "the channel closes with the window"
        );
    }
}
