//! The platform's own date and time pickers on Linux (Astryx patch R16),
//! built with GTK 4 behind the `gtk-pickers` feature.
//!
//! A date is a `GtkCalendar`; a time is spin buttons for the hour, the minute
//! and, when the request shows them, the seconds, on the locale's 12- or
//! 24-hour clock; a date and time is both. They open in a small GTK window of
//! their own. On X11 it is undecorated, transient for the GPUI window and
//! placed below the field. On Wayland a client can't place a toplevel, so it
//! is a dialog the compositor places, transient for the GPUI window through
//! xdg-foreign when the compositor offers it.
//!
//! A click on another day of the month shown answers a date at once, as
//! Windows' month calendar and the macOS calendar do; Enter answers with the
//! value; Escape dismisses. Any other close (focus going elsewhere, the window
//! manager closing it, the GPUI window going away) answers with the value
//! after a change and dismisses without one. The picker has no clear, so
//! `Cleared` never comes. `min` and `max` bound the value: a day outside them
//! can't be picked, and the calendar's arrows and the spin buttons stop at them.
//!
//! GPUI's event loop is calloop, not GLib's, so GTK runs on a thread of its
//! own, which runs GLib's default main context. It starts once, the first time
//! a window asks whether it has pickers. Where it can't start (no display, or
//! another thread owns GLib's default context), there are no pickers and
//! nothing panics. Requests reach it over a channel; answers come back through
//! each request's own channel.

mod toolkit;

use std::{
    collections::HashMap,
    ffi::{CStr, CString},
    sync::{OnceLock, mpsc},
    thread,
    time::Duration,
};

use futures::channel::{mpsc as channel, oneshot};
use gpui::{GraphicalEnvironment, NativePickerKind, NativePickerOutcome, NativePickerRequest};
use parking_lot::Mutex;

/// How long the first window waits for GTK to start.
const START_WAIT: Duration = Duration::from_secs(5);
/// How long a window waits for the picker thread to open its display.
const PROBE_WAIT: Duration = Duration::from_secs(2);
/// The gap between the field and a picker placed below or above it, in pixels.
#[cfg(feature = "x11")]
const GAP: i32 = 2;

/// A picker's value: a day and a time of day in the proleptic Gregorian
/// calendar. The fields compare in order, so values compare chronologically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Value {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// The day a time alone falls on.
const TIME_ONLY_DAY: (i32, u32, u32) = (2000, 1, 1);

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

impl Value {
    /// A valid day and time; years run from 1 to 9999, as GLib's dates do.
    pub(crate) fn new(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> Option<Self> {
        let valid = (1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && (1..=days_in_month(year, month)).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60;
        valid.then_some(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }

    /// An ISO date, time or date-time, as `kind` has it: `2026-03-21`,
    /// `14:30` or `14:30:05` (a fraction of a second is ignored),
    /// `2026-03-21T14:30`. A time alone falls on [`TIME_ONLY_DAY`].
    pub(crate) fn parse(text: &str, kind: NativePickerKind) -> Option<Self> {
        let (date, time) = match kind {
            NativePickerKind::Date => (Some(text), None),
            NativePickerKind::Time => (None, Some(text)),
            NativePickerKind::DateTime => {
                let (date, time) = text.split_once('T')?;
                (Some(date), Some(time))
            }
        };
        let (year, month, day) = match date {
            Some(date) => {
                let mut parts = date.split('-');
                let parsed = (
                    parts.next()?.parse().ok()?,
                    parts.next()?.parse().ok()?,
                    parts.next()?.parse().ok()?,
                );
                if parts.next().is_some() {
                    return None;
                }
                parsed
            }
            None => TIME_ONLY_DAY,
        };
        let (hour, minute, second) = match time {
            Some(time) => {
                let mut parts = time.split(':');
                let hour = parts.next()?.parse().ok()?;
                let minute = parts.next()?.parse().ok()?;
                let second = match parts.next() {
                    Some(second) => second.split('.').next()?.parse().ok()?,
                    None => 0,
                };
                if parts.next().is_some() {
                    return None;
                }
                (hour, minute, second)
            }
            None => (0, 0, 0),
        };
        Self::new(year, month, day, hour, minute, second)
    }

    /// The ISO value a request of `kind` names, with seconds when it shows them.
    pub(crate) fn iso(self, kind: NativePickerKind, seconds: bool) -> String {
        let date = format!("{:04}-{:02}-{:02}", self.year, self.month, self.day);
        let time = if seconds {
            format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
        } else {
            format!("{:02}:{:02}", self.hour, self.minute)
        };
        match kind {
            NativePickerKind::Date => date,
            NativePickerKind::Time => time,
            NativePickerKind::DateTime => format!("{date}T{time}"),
        }
    }

    /// This time of day on another day.
    fn with_date(self, year: i32, month: u32, day: u32) -> Option<Self> {
        Self::new(year, month, day, self.hour, self.minute, self.second)
    }

    /// Another time of day on this day.
    fn with_time(self, hour: u32, minute: u32, second: u32) -> Option<Self> {
        Self::new(self.year, self.month, self.day, hour, minute, second)
    }

    /// The nearest value from `min` to `max`.
    fn clamp_to(self, min: Option<Self>, max: Option<Self>) -> Self {
        let mut value = self;
        if let Some(min) = min {
            value = value.max(min);
        }
        if let Some(max) = max {
            value = value.min(max);
        }
        value
    }
}

/// How a locale writes the hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HourCycle {
    /// 1 to 12, with AM and PM.
    Twelve,
    /// 0 to 23.
    TwentyFour,
}

impl HourCycle {
    /// The clock a `strftime` time format uses, as `nl_langinfo(T_FMT)` gives
    /// it: `%I`, `%l` (the hour from 1 to 12), `%r` (the time with AM or PM)
    /// or `%p` (AM or PM) make it a 12-hour clock.
    pub(crate) fn of_format(format: &str) -> Self {
        let mut chars = format.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                continue;
            }
            // Flags, a width and the E and O modifiers come before the conversion.
            let mut conversion = chars.next();
            while conversion.is_some_and(|c| {
                matches!(c, '-' | '_' | '0' | '^' | '#' | 'E' | 'O') || c.is_ascii_digit()
            }) {
                conversion = chars.next();
            }
            if matches!(conversion, Some('I' | 'l' | 'r' | 'p' | 'P')) {
                return Self::Twelve;
            }
        }
        Self::TwentyFour
    }

    /// The hour shown for `hour` (0 to 23), and whether it is PM.
    pub(crate) fn display(self, hour: u32) -> (u32, bool) {
        match self {
            Self::TwentyFour => (hour, false),
            Self::Twelve => (
                if hour.is_multiple_of(12) {
                    12
                } else {
                    hour % 12
                },
                hour >= 12,
            ),
        }
    }

    /// The hour (0 to 23) shown as `hour`, PM or not.
    pub(crate) fn hour(self, shown: u32, pm: bool) -> u32 {
        match self {
            Self::TwentyFour => shown,
            Self::Twelve => shown % 12 + if pm { 12 } else { 0 },
        }
    }
}

/// A locale's clock: its hour cycle and its words for AM and PM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClockLocale {
    pub cycle: HourCycle,
    pub am: String,
    pub pm: String,
}

impl ClockLocale {
    /// The clock of the locale `name` names (`""`: the one `LC_ALL`,
    /// `LC_TIME` and `LANG` name), or `None` when it isn't installed.
    pub(crate) fn of(name: &str) -> Option<Self> {
        let name = CString::new(name).ok()?;
        // SAFETY: `name` is NUL-terminated; the locale is freed after its strings are copied.
        unsafe {
            let locale = libc::newlocale(libc::LC_TIME_MASK, name.as_ptr(), std::ptr::null_mut());
            if locale.is_null() {
                return None;
            }
            let item = |item| {
                let text = libc::nl_langinfo_l(item, locale);
                if text.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(text).to_string_lossy().into_owned()
                }
            };
            let format = item(libc::T_FMT);
            let am = item(libc::AM_STR);
            let pm = item(libc::PM_STR);
            libc::freelocale(locale);
            let word = |word: String, fallback: &str| {
                if word.is_empty() {
                    fallback.to_string()
                } else {
                    word
                }
            };
            Some(Self {
                cycle: HourCycle::of_format(&format),
                am: word(am, "AM"),
                pm: word(pm, "PM"),
            })
        }
    }

    /// The user's clock, or the C locale's.
    pub(crate) fn user() -> Self {
        Self::of("").or_else(|| Self::of("C")).unwrap_or(Self {
            cycle: HourCycle::TwentyFour,
            am: "AM".into(),
            pm: "PM".into(),
        })
    }
}

/// What a picker's widgets report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// The calendar selected a day: by a press of the pointer, or by the
    /// keyboard or its month and year arrows.
    DaySelected {
        year: i32,
        month: u32,
        day: u32,
        by_pointer: bool,
    },
    /// The spin buttons show this time of day.
    TimeChanged { hour: u32, minute: u32, second: u32 },
    /// Enter.
    Enter,
    /// Escape.
    Escape,
    /// Focus left the picker, the window manager closed it, or its GPUI
    /// window went away.
    Closed,
}

/// What a picker does after an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Stay open, showing this value.
    Show(Value),
    /// It answered: close it.
    Close,
}

/// One picker's state, from opening to its answer.
pub(crate) struct Session {
    kind: NativePickerKind,
    seconds: bool,
    min: Option<Value>,
    max: Option<Value>,
    value: Value,
    changed: bool,
    sender: Option<oneshot::Sender<NativePickerOutcome>>,
}

impl Session {
    /// A picker for `request`, opening on its value (or `now`) within its
    /// `min` and `max`.
    pub(crate) fn new(
        request: &NativePickerRequest,
        now: Value,
        sender: oneshot::Sender<NativePickerOutcome>,
    ) -> Self {
        let kind = request.kind;
        let parse =
            |text: &Option<String>| text.as_deref().and_then(|text| Value::parse(text, kind));
        let (min, max) = (parse(&request.min), parse(&request.max));
        let now = if kind == NativePickerKind::Time {
            let (year, month, day) = TIME_ONLY_DAY;
            now.with_date(year, month, day).unwrap_or(now)
        } else {
            now
        };
        let value = parse(&request.value).unwrap_or(now).clamp_to(min, max);
        Self {
            kind,
            seconds: request.seconds,
            min,
            max,
            value,
            changed: false,
            sender: Some(sender),
        }
    }

    /// The value shown.
    pub(crate) fn value(&self) -> Value {
        self.value
    }

    fn allows(&self, value: Value) -> bool {
        value.clamp_to(self.min, self.max) == value
    }

    fn set(&mut self, value: Value) {
        if value != self.value {
            self.value = value;
            self.changed = true;
        }
    }

    fn answer(&mut self, outcome: NativePickerOutcome) -> Step {
        if let Some(sender) = self.sender.take() {
            sender.send(outcome).ok();
        }
        Step::Close
    }

    fn picked(&self) -> NativePickerOutcome {
        NativePickerOutcome::Picked(self.value.iso(self.kind, self.seconds))
    }

    /// Takes an event from the widgets; the first answer closes the picker.
    pub(crate) fn handle(&mut self, event: Event) -> Step {
        if self.sender.is_none() {
            return Step::Close;
        }
        match event {
            Event::DaySelected {
                year,
                month,
                day,
                by_pointer,
            } => {
                let previous = self.value;
                let Some(selected) = previous.with_date(year, month, day) else {
                    return Step::Show(previous);
                };
                // A press on a day of the month shown; the arrows and the
                // keyboard move the date instead.
                let clicked = by_pointer && (year, month) == (previous.year, previous.month);
                let date = self.kind == NativePickerKind::Date;
                if date && clicked && !self.allows(selected) {
                    // A day outside min and max can't be picked.
                    return Step::Show(previous);
                }
                let value = selected.clamp_to(self.min, self.max);
                self.set(value);
                if date && clicked && value.day != previous.day {
                    return self.answer(self.picked());
                }
                Step::Show(value)
            }
            Event::TimeChanged {
                hour,
                minute,
                second,
            } => {
                let second = if self.seconds {
                    second
                } else {
                    self.value.second
                };
                let Some(time) = self.value.with_time(hour, minute, second) else {
                    return Step::Show(self.value);
                };
                let value = time.clamp_to(self.min, self.max);
                self.set(value);
                Step::Show(value)
            }
            Event::Enter => self.answer(self.picked()),
            Event::Escape => self.answer(NativePickerOutcome::Dismissed),
            Event::Closed => {
                let outcome = if self.changed {
                    self.picked()
                } else {
                    NativePickerOutcome::Dismissed
                };
                self.answer(outcome)
            }
        }
    }
}

impl Drop for Session {
    /// A picker that goes away without an answer dismisses.
    fn drop(&mut self) {
        self.answer(NativePickerOutcome::Dismissed);
    }
}

/// A rectangle in a display's root-window pixels.
#[cfg(feature = "x11")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[cfg(feature = "x11")]
impl ScreenRect {
    fn contains(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }
}

/// Where a picker of `size` goes for the field `anchor`: below it, or above
/// it when `area` (the anchor's monitor) has no room below, and moved left to
/// stay on the monitor.
#[cfg(feature = "x11")]
pub(crate) fn place_below(
    anchor: ScreenRect,
    size: (i32, i32),
    area: Option<ScreenRect>,
) -> (i32, i32) {
    let (width, height) = size;
    let mut x = anchor.x;
    let mut y = anchor.y + anchor.height + GAP;
    if let Some(area) = area {
        let above = anchor.y - GAP - height;
        if y + height > area.y + area.height && above >= area.y {
            y = above;
        }
        x = x.min(area.x + area.width - width).max(area.x);
    }
    (x, y)
}

/// The display a GPUI window is on, which the picker thread opens too.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DisplayName {
    /// An X display name, as `DISPLAY` has it.
    #[cfg(feature = "x11")]
    X11(String),
    /// A Wayland socket name or path, as `WAYLAND_DISPLAY` has it.
    #[cfg(feature = "wayland")]
    Wayland(String),
}

impl DisplayName {
    #[cfg(feature = "x11")]
    pub(crate) fn x11(environment: &GraphicalEnvironment) -> Option<Self> {
        let name = environment.x11_display.as_ref()?.to_str()?;
        (!name.is_empty()).then(|| Self::X11(name.to_owned()))
    }

    /// A relative name is in `environment`'s runtime directory: when that isn't
    /// this process's, where GTK would look, the name becomes a path.
    #[cfg(feature = "wayland")]
    pub(crate) fn wayland(environment: &GraphicalEnvironment) -> Option<Self> {
        let name = environment
            .wayland_display
            .as_ref()
            .filter(|name| !name.is_empty())?;
        let relative = std::path::Path::new(name).is_relative();
        let name = match &environment.xdg_runtime_dir {
            Some(dir) if relative && std::env::var_os("XDG_RUNTIME_DIR").as_ref() != Some(dir) => {
                std::path::Path::new(dir).join(name).into_os_string()
            }
            _ => name.clone(),
        };
        Some(Self::Wayland(name.into_string().ok()?))
    }
}

/// Where a picker opens.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Placement {
    /// Below `anchor` (the field, in root-window pixels), transient for the
    /// GPUI window `window`.
    #[cfg(feature = "x11")]
    X11 { window: u32, anchor: ScreenRect },
    /// A dialog the compositor places, transient for the window that the
    /// xdg-foreign `handle` names, once the compositor has given one.
    #[cfg(feature = "wayland")]
    Wayland { handle: Option<String> },
}

/// A picker to open.
pub(crate) struct Job {
    pub request: NativePickerRequest,
    pub display: DisplayName,
    pub placement: Placement,
    pub sender: oneshot::Sender<NativePickerOutcome>,
    /// Ends when the GPUI window goes away.
    pub closed: oneshot::Receiver<()>,
}

/// What the picker thread is asked.
pub(crate) enum Message {
    /// Open the display if it isn't open, and say whether it is.
    Probe(DisplayName, mpsc::Sender<bool>),
    /// Open a picker.
    Open(Job),
}

/// The toolkit a picker thread runs: GTK, or a fake in tests.
pub(crate) trait Toolkit: Sized + 'static {
    /// Starts the toolkit on the picker thread; an error means there are no pickers.
    fn start() -> Result<Self, String>;
    /// Runs the toolkit's loop, taking messages for as long as they come.
    fn run(self, messages: channel::UnboundedReceiver<Message>);
}

/// A thread running a toolkit, and the displays it has opened.
pub(crate) struct PickerThread {
    messages: channel::UnboundedSender<Message>,
    displays: Mutex<HashMap<DisplayName, bool>>,
}

impl PickerThread {
    /// Starts `T` on a thread of its own, waiting up to `wait` for it.
    pub(crate) fn spawn<T: Toolkit>(name: &str, wait: Duration) -> Option<Self> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (messages, receiver) = channel::unbounded();
        let spawned = thread::Builder::new()
            .name(name.into())
            .spawn(move || match T::start() {
                Ok(toolkit) => {
                    ready_tx.send(Ok(())).ok();
                    toolkit.run(receiver);
                }
                Err(error) => {
                    ready_tx.send(Err(error)).ok();
                }
            });
        if let Err(error) = spawned {
            log::warn!("native pickers are off: no thread for them: {error}");
            return None;
        }
        match ready_rx.recv_timeout(wait) {
            Ok(Ok(())) => Some(Self {
                messages,
                displays: Mutex::default(),
            }),
            Ok(Err(error)) => {
                log::info!("native pickers are off: {error}");
                None
            }
            Err(_) => {
                log::warn!("native pickers are off: GTK didn't start within {wait:?}");
                None
            }
        }
    }

    /// Whether the thread has `display` open, asking it the first time.
    pub(crate) fn supports(&self, display: &DisplayName) -> bool {
        if let Some(&known) = self.displays.lock().get(display) {
            return known;
        }
        let (reply, answer) = mpsc::channel();
        let supported = self
            .messages
            .unbounded_send(Message::Probe(display.clone(), reply))
            .is_ok()
            && answer.recv_timeout(PROBE_WAIT).unwrap_or(false);
        self.displays.lock().insert(display.clone(), supported);
        supported
    }

    /// Sends a picker to the thread; the receiver hears its answer.
    pub(crate) fn open(
        &self,
        request: NativePickerRequest,
        display: DisplayName,
        placement: Placement,
        closed: oneshot::Receiver<()>,
    ) -> Option<oneshot::Receiver<NativePickerOutcome>> {
        let (sender, receiver) = oneshot::channel();
        let job = Job {
            request,
            display,
            placement,
            sender,
            closed,
        };
        self.messages.unbounded_send(Message::Open(job)).ok()?;
        Some(receiver)
    }
}

/// The GTK thread, started by the first question.
fn gtk() -> Option<&'static PickerThread> {
    static GTK: OnceLock<Option<PickerThread>> = OnceLock::new();
    GTK.get_or_init(|| PickerThread::spawn::<toolkit::Gtk>("gpui-gtk-pickers", START_WAIT))
        .as_ref()
}

/// Whether pickers open on `display`: GTK started and opened it.
pub(crate) fn supported(display: &DisplayName) -> bool {
    gtk().is_some_and(|thread| thread.supports(display))
}

/// Opens a picker; `None` when there are no pickers on `display`.
pub(crate) fn show(
    request: NativePickerRequest,
    display: DisplayName,
    placement: Placement,
    closed: oneshot::Receiver<()>,
) -> Option<oneshot::Receiver<NativePickerOutcome>> {
    let thread = gtk()?;
    if !thread.supports(&display) {
        return None;
    }
    thread.open(request, display, placement, closed)
}

/// A window's side of the pickers: the display it is on, once found, and its
/// open pickers, which close when it drops this as it closes.
#[derive(Default)]
pub(crate) struct PickerHost {
    display: Option<DisplayName>,
    guards: Vec<oneshot::Sender<()>>,
}

impl PickerHost {
    /// The window's display, found the first time it's asked for.
    pub(crate) fn display(
        &mut self,
        find: impl FnOnce() -> Option<DisplayName>,
    ) -> Option<DisplayName> {
        if self.display.is_none() {
            self.display = find();
        }
        self.display.clone()
    }

    /// The receiver for one more picker, which ends when the window goes.
    pub(crate) fn guard(&mut self) -> oneshot::Receiver<()> {
        self.guards.retain(|sender| !sender.is_canceled());
        let (sender, receiver) = oneshot::channel();
        self.guards.push(sender);
        receiver
    }
}

#[cfg(test)]
mod tests;
