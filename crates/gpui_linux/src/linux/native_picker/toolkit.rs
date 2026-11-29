//! The GTK side of the Linux pickers (Astryx patch R16). Everything here
//! runs on the picker thread, which owns GLib's default main context.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use futures::{
    StreamExt as _,
    channel::{mpsc::UnboundedReceiver, oneshot},
    future::{Either, select},
};
use gpui::NativePickerKind;
use gtk::{gdk, glib, prelude::*};
use gtk4 as gtk;

use super::{
    ClockLocale, DisplayName, Event, HourCycle, Job, Message, Placement, Session, Step, Toolkit,
    Value,
};

// GDK's backend calls, which gdk4-x11 and gdk4-wayland would wrap; they are
// in libgtk-4, which gtk4-sys links.
unsafe extern "C" {
    #[cfg(feature = "x11")]
    fn gdk_x11_surface_get_xid(surface: *mut gdk::ffi::GdkSurface) -> std::ffi::c_ulong;
    #[cfg(feature = "wayland")]
    fn gdk_wayland_toplevel_set_transient_for_exported(
        toplevel: *mut gdk::ffi::GdkToplevel,
        parent_handle_str: *const std::ffi::c_char,
    ) -> glib::ffi::gboolean;
}

/// GTK, started on the picker thread.
pub(crate) struct Gtk {
    clock: ClockLocale,
}

impl Toolkit for Gtk {
    fn start() -> Result<Self, String> {
        // GTK would set the process's locale, under GPUI's thread and the C
        // libraries it calls. The user's locale applies to this thread alone,
        // which is where GTK formats dates and translates its strings.
        gtk::disable_setlocale();
        // SAFETY: the locale lives for the thread's life, as `uselocale` needs.
        unsafe {
            let locale = libc::newlocale(libc::LC_ALL_MASK, c"".as_ptr(), std::ptr::null_mut());
            if !locale.is_null() {
                libc::uselocale(locale);
            }
        }
        gtk::init().map_err(|error| format!("GTK didn't start: {error}"))?;
        Ok(Self {
            clock: ClockLocale::user(),
        })
    }

    fn run(self, messages: UnboundedReceiver<Message>) {
        let main_loop = glib::MainLoop::new(None, false);
        let state = State {
            clock: self.clock,
            displays: RefCell::default(),
            #[cfg(feature = "x11")]
            links: RefCell::default(),
        };
        let quit = main_loop.clone();
        glib::MainContext::default().spawn_local(async move {
            let mut messages = messages;
            while let Some(message) = messages.next().await {
                match message {
                    Message::Probe(display, reply) => {
                        reply.send(state.display(&display).is_some()).ok();
                    }
                    Message::Open(job) => state.open(job),
                }
            }
            quit.quit();
        });
        main_loop.run();
    }
}

/// The picker thread's displays and, on X11, its own connections.
struct State {
    clock: ClockLocale,
    displays: RefCell<HashMap<DisplayName, Option<gdk::Display>>>,
    #[cfg(feature = "x11")]
    links: RefCell<HashMap<String, Option<Rc<x11::Link>>>>,
}

impl State {
    /// The GDK display `name` names, opened the first time.
    fn display(&self, name: &DisplayName) -> Option<gdk::Display> {
        self.displays
            .borrow_mut()
            .entry(name.clone())
            .or_insert_with(|| open_display(name))
            .clone()
    }

    #[cfg(feature = "x11")]
    fn link(&self, name: &str) -> Option<Rc<x11::Link>> {
        self.links
            .borrow_mut()
            .entry(name.to_owned())
            .or_insert_with(|| x11::Link::connect(name))
            .clone()
    }

    fn open(&self, job: Job) {
        let Some(display) = self.display(&job.display) else {
            // Dropping the job's sender tells the window it was dismissed.
            return;
        };
        Picker::open(self, &display, job);
    }
}

/// GTK's default display when it is the one named, else a new connection.
fn open_display(name: &DisplayName) -> Option<gdk::Display> {
    let (text, backend) = match name {
        #[cfg(feature = "x11")]
        DisplayName::X11(text) => (text.as_str(), "GdkX11Display"),
        #[cfg(feature = "wayland")]
        DisplayName::Wayland(text) => (text.as_str(), "GdkWaylandDisplay"),
    };
    let of_backend = |display: &gdk::Display| display.type_().name() == backend;
    if let Some(display) = gdk::Display::default()
        && of_backend(&display)
        && display.name().as_str() == text
    {
        return Some(display);
    }
    let display = gdk::Display::open(Some(text))?;
    if of_backend(&display) {
        Some(display)
    } else {
        display.close();
        None
    }
}

/// Today and now on the user's clock.
fn local_now() -> Value {
    glib::DateTime::now_local()
        .ok()
        .and_then(|now| {
            let (year, month, day) = now.ymd();
            Value::new(
                year,
                month as u32,
                day as u32,
                now.hour() as u32,
                now.minute() as u32,
                now.second() as u32,
            )
        })
        .unwrap_or(Value {
            year: 2000,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        })
}

thread_local! {
    /// The open pickers. Their widgets' handlers hold weak references, so a
    /// picker goes when it leaves this list.
    static OPEN: RefCell<Vec<Rc<Picker>>> = const { RefCell::new(Vec::new()) };
}

/// One open picker: its window, widgets and session.
struct Picker {
    session: RefCell<Session>,
    window: gtk::Window,
    calendar: Option<gtk::Calendar>,
    clock: Option<Clock>,
    /// The widgets are being set to the session's value.
    syncing: Cell<bool>,
    /// The last press was the pointer's, not a key's.
    pointer_last: Cell<bool>,
    /// The window has had focus, so losing it closes the picker.
    was_active: Cell<bool>,
    closed: Cell<bool>,
    /// Ends the watch on the GPUI window.
    done: RefCell<Option<oneshot::Sender<()>>>,
}

impl Picker {
    #[cfg_attr(
        not(feature = "x11"),
        allow(unused_variables, reason = "only X11 opens a connection of its own")
    )]
    fn open(state: &State, display: &gdk::Display, job: Job) {
        let Job {
            request,
            display: display_name,
            placement,
            sender,
            closed,
        } = job;
        let kind = request.kind;
        let session = Session::new(&request, local_now(), sender);
        let value = session.value();

        let window = gtk::Window::new();
        window.set_display(display);
        window.set_resizable(false);
        window.set_title(Some(match kind {
            NativePickerKind::Date => "Date",
            NativePickerKind::Time => "Time",
            NativePickerKind::DateTime => "Date and time",
        }));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.set_margin_top(8);
        content.set_margin_bottom(8);
        content.set_margin_start(8);
        content.set_margin_end(8);
        let calendar = (kind != NativePickerKind::Time).then(|| {
            let calendar = gtk::Calendar::new();
            content.append(&calendar);
            calendar
        });
        let clock = (kind != NativePickerKind::Date).then(|| {
            let clock = Clock::new(&state.clock, request.seconds);
            content.append(&clock.row);
            clock
        });
        let undecorated = match &placement {
            #[cfg(feature = "x11")]
            Placement::X11 { .. } => true,
            #[cfg(feature = "wayland")]
            Placement::Wayland { .. } => false,
        };
        if undecorated {
            // A popup below the field, with a frame for its edge.
            window.set_decorated(false);
            let frame = gtk::Frame::new(None);
            frame.set_child(Some(&content));
            window.set_child(Some(&frame));
        } else {
            window.set_child(Some(&content));
        }
        if let Some(calendar) = &calendar {
            GtkWindowExt::set_focus(&window, Some(calendar));
        } else if let Some(clock) = &clock {
            GtkWindowExt::set_focus(&window, Some(&clock.hour));
        }

        let picker = Rc::new(Picker {
            session: RefCell::new(session),
            window: window.clone(),
            calendar,
            clock,
            syncing: Cell::new(false),
            pointer_last: Cell::new(false),
            was_active: Cell::new(false),
            closed: Cell::new(false),
            done: RefCell::new(None),
        });
        picker.show(value);
        picker.connect();

        match placement {
            #[cfg(feature = "x11")]
            Placement::X11 {
                window: parent,
                anchor,
            } => {
                let name = match &display_name {
                    DisplayName::X11(name) => Some(name.as_str()),
                    #[cfg(feature = "wayland")]
                    DisplayName::Wayland(_) => None,
                };
                if let Some(link) = name.and_then(|name| state.link(name)) {
                    window.connect_realize(move |window| link.place(window, parent, anchor));
                }
            }
            #[cfg(feature = "wayland")]
            Placement::Wayland { handle } => {
                if let Some(handle) = handle {
                    window
                        .connect_realize(move |window| set_transient_for_exported(window, &handle));
                }
            }
        }

        // The GPUI window going away closes the picker.
        let (done, finished) = oneshot::channel();
        *picker.done.borrow_mut() = Some(done);
        let weak = Rc::downgrade(&picker);
        glib::MainContext::default().spawn_local(async move {
            if let Either::Left(_) = select(closed, finished).await
                && let Some(picker) = weak.upgrade()
            {
                picker.handle(Event::Closed);
            }
        });

        OPEN.with_borrow_mut(|open| open.push(picker));
        window.present();
    }

    /// Wires the widgets to the session.
    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let legacy = gtk::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk::PropagationPhase::Capture);
        legacy.connect_event(move |_, event| {
            let Some(picker) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match event.event_type() {
                gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                    picker.pointer_last.set(true);
                }
                gdk::EventType::KeyPress => {
                    picker.pointer_last.set(false);
                    let key = event
                        .downcast_ref::<gdk::KeyEvent>()
                        .map(|key| key.keyval());
                    match key {
                        Some(gdk::Key::Escape) => {
                            picker.handle(Event::Escape);
                            return glib::Propagation::Stop;
                        }
                        Some(gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter) => {
                            // Typed text in a spin button counts.
                            if let Some(clock) = &picker.clock {
                                clock.commit();
                            }
                            picker.handle(Event::Enter);
                            return glib::Propagation::Stop;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        self.window.add_controller(legacy);

        if let Some(calendar) = &self.calendar {
            // A day pressed or chosen with Space.
            let weak = Rc::downgrade(self);
            calendar.connect_day_selected(move |calendar| {
                if let Some(picker) = weak.upgrade() {
                    let by_pointer = picker.pointer_last.get();
                    picker.handle(day_selected(calendar, by_pointer));
                }
            });
            // The arrows and Ctrl with the arrow keys move the date by a month
            // or a year, without `day-selected`.
            let moved = |picker: &std::rc::Weak<Picker>| {
                let weak = picker.clone();
                move |calendar: &gtk::Calendar| {
                    if let Some(picker) = weak.upgrade() {
                        picker.handle(day_selected(calendar, false));
                    }
                }
            };
            let weak = Rc::downgrade(self);
            calendar.connect_prev_month(moved(&weak));
            calendar.connect_next_month(moved(&weak));
            calendar.connect_prev_year(moved(&weak));
            calendar.connect_next_year(moved(&weak));
        }

        if let Some(clock) = &self.clock {
            for spin in clock.spins() {
                let weak = Rc::downgrade(self);
                spin.connect_value_changed(move |_| {
                    if let Some(picker) = weak.upgrade()
                        && let Some(clock) = &picker.clock
                    {
                        let (hour, minute, second) = clock.time();
                        picker.handle(Event::TimeChanged {
                            hour,
                            minute,
                            second,
                        });
                    }
                });
            }
        }

        let weak = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.handle(Event::Closed);
            }
            // `close` destroys the window.
            glib::Propagation::Stop
        });

        // Focus going elsewhere, as a click outside, closes it.
        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            let Some(picker) = weak.upgrade() else {
                return;
            };
            if window.is_active() {
                picker.was_active.set(true);
            } else if picker.was_active.get() {
                picker.handle(Event::Closed);
            }
        });
    }

    fn handle(self: &Rc<Self>, event: Event) {
        if self.syncing.get() {
            return;
        }
        let step = self.session.borrow_mut().handle(event);
        match step {
            Step::Show(value) => self.show(value),
            Step::Close => self.close(),
        }
    }

    /// Sets the widgets to `value` where they differ.
    fn show(&self, value: Value) {
        self.syncing.set(true);
        if let Some(calendar) = &self.calendar {
            let (year, month, day) = calendar.date().ymd();
            if (year, month as u32, day as u32) != (value.year, value.month, value.day)
                && let Ok(date) = glib::DateTime::from_utc(
                    value.year,
                    value.month as i32,
                    value.day as i32,
                    12,
                    0,
                    0.0,
                )
            {
                calendar.select_day(&date);
            }
        }
        if let Some(clock) = &self.clock {
            clock.show(value);
        }
        self.syncing.set(false);
    }

    fn close(self: &Rc<Self>) {
        if self.closed.replace(true) {
            return;
        }
        if let Some(done) = self.done.take() {
            done.send(()).ok();
        }
        // Not inside the handler that is running.
        let window = self.window.clone();
        glib::idle_add_local_once(move || window.destroy());
        OPEN.with_borrow_mut(|open| open.retain(|picker| !Rc::ptr_eq(picker, self)));
    }
}

fn day_selected(calendar: &gtk::Calendar, by_pointer: bool) -> Event {
    let (year, month, day) = calendar.date().ymd();
    Event::DaySelected {
        year,
        month: month as u32,
        day: day as u32,
        by_pointer,
    }
}

/// Spin buttons for a time of day, on the locale's clock.
struct Clock {
    row: gtk::Box,
    cycle: HourCycle,
    hour: gtk::SpinButton,
    minute: gtk::SpinButton,
    second: Option<gtk::SpinButton>,
    /// AM (0) or PM (1), on a 12-hour clock.
    meridiem: Option<gtk::SpinButton>,
}

/// A vertical spin button that wraps, its number padded to two digits.
fn spin(min: f64, max: f64, padded: bool) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(min, max, 1.0);
    spin.set_orientation(gtk::Orientation::Vertical);
    spin.set_wrap(true);
    spin.set_numeric(true);
    spin.set_width_chars(2);
    if padded {
        spin.connect_output(|spin| {
            spin.set_text(&format!("{:02}", spin.value_as_int()));
            glib::Propagation::Stop
        });
    }
    spin
}

impl Clock {
    fn new(locale: &ClockLocale, seconds: bool) -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.set_halign(gtk::Align::Center);
        // Times read left to right in every locale.
        row.set_direction(gtk::TextDirection::Ltr);
        let separator = || gtk::Label::new(Some(":"));
        let twelve = locale.cycle == HourCycle::Twelve;
        let hour = if twelve {
            spin(1.0, 12.0, false)
        } else {
            spin(0.0, 23.0, true)
        };
        let minute = spin(0.0, 59.0, true);
        row.append(&hour);
        row.append(&separator());
        row.append(&minute);
        let second = seconds.then(|| {
            let second = spin(0.0, 59.0, true);
            row.append(&separator());
            row.append(&second);
            second
        });
        let meridiem = twelve.then(|| {
            let meridiem = gtk::SpinButton::with_range(0.0, 1.0, 1.0);
            meridiem.set_orientation(gtk::Orientation::Vertical);
            meridiem.set_wrap(true);
            let width = locale.am.chars().count().max(locale.pm.chars().count());
            meridiem.set_width_chars(width.max(2) as i32);
            let (am, pm) = (locale.am.clone(), locale.pm.clone());
            meridiem.connect_output(move |spin| {
                spin.set_text(if spin.value_as_int() == 1 { &pm } else { &am });
                glib::Propagation::Stop
            });
            let (am, pm) = (locale.am.to_lowercase(), locale.pm.to_lowercase());
            meridiem.connect_input(move |spin| {
                let text = spin.text().trim().to_lowercase();
                if text.is_empty() {
                    None
                } else if pm.starts_with(&text) {
                    Some(Ok(1.0))
                } else if am.starts_with(&text) {
                    Some(Ok(0.0))
                } else {
                    Some(Err(()))
                }
            });
            row.append(&meridiem);
            meridiem
        });
        Self {
            row,
            cycle: locale.cycle,
            hour,
            minute,
            second,
            meridiem,
        }
    }

    fn spins(&self) -> impl Iterator<Item = &gtk::SpinButton> {
        [
            Some(&self.hour),
            Some(&self.minute),
            self.second.as_ref(),
            self.meridiem.as_ref(),
        ]
        .into_iter()
        .flatten()
    }

    /// The time shown, on a 24-hour clock.
    fn time(&self) -> (u32, u32, u32) {
        let pm = self
            .meridiem
            .as_ref()
            .is_some_and(|spin| spin.value_as_int() == 1);
        let hour = self.cycle.hour(self.hour.value_as_int() as u32, pm);
        let second = self
            .second
            .as_ref()
            .map_or(0, |spin| spin.value_as_int() as u32);
        (hour, self.minute.value_as_int() as u32, second)
    }

    fn show(&self, value: Value) {
        let set = |spin: &gtk::SpinButton, value: u32| {
            if spin.value_as_int() != value as i32 {
                spin.set_value(f64::from(value));
            }
        };
        let (hour, pm) = self.cycle.display(value.hour);
        set(&self.hour, hour);
        set(&self.minute, value.minute);
        if let Some(second) = &self.second {
            set(second, value.second);
        }
        if let Some(meridiem) = &self.meridiem {
            set(meridiem, u32::from(pm));
        }
    }

    /// Takes in text typed into the spin buttons.
    fn commit(&self) {
        for spin in self.spins() {
            spin.update();
        }
    }
}

/// Makes a Wayland picker a child of the GPUI window that `handle` names.
#[cfg(feature = "wayland")]
fn set_transient_for_exported(window: &gtk::Window, handle: &str) {
    let (Some(surface), Ok(handle)) = (window.surface(), std::ffi::CString::new(handle)) else {
        return;
    };
    // SAFETY: the surface is the realized window's toplevel; the handle is NUL-terminated.
    let parented = unsafe {
        gdk_wayland_toplevel_set_transient_for_exported(
            surface.as_ptr().cast::<gdk::ffi::GdkToplevel>(),
            handle.as_ptr(),
        )
    };
    if parented == glib::ffi::GFALSE {
        log::info!("the compositor has no xdg-foreign importer: the picker opens on its own");
    }
}

#[cfg(feature = "x11")]
mod x11 {
    use std::{
        cell::RefCell,
        collections::HashMap,
        ffi::CString,
        rc::Rc,
        time::{Duration, Instant},
    };

    use gtk::{gdk, glib, prelude::*};
    use gtk4 as gtk;
    use x11rb::{
        connection::Connection as _,
        protocol::{
            Event,
            xproto::{self, ConnectionExt as _},
        },
        wrapper::ConnectionExt as _,
        xcb_ffi::XCBConnection,
    };

    use super::super::{ScreenRect, place_below};

    x11rb::atom_manager! {
        Atoms: AtomsCookie {
            _NET_WM_WINDOW_TYPE,
            _NET_WM_WINDOW_TYPE_DIALOG,
        }
    }

    /// How long a picker waits for the window manager to map it.
    const MAP_WAIT: Duration = Duration::from_secs(3);

    /// The picker thread's own connection to an X display, beside GDK's:
    /// GDK can neither place a toplevel nor name another client's window as
    /// its parent.
    pub(super) struct Link {
        connection: XCBConnection,
        atoms: Atoms,
        /// Pickers waiting for their `MapNotify`, and where they go.
        moves: RefCell<HashMap<u32, (i32, i32)>>,
    }

    impl Link {
        pub(super) fn connect(name: &str) -> Option<Rc<Self>> {
            let name = CString::new(name).ok()?;
            let (connection, _) = XCBConnection::connect(Some(&name))
                .map_err(|error| log::warn!("pickers can't reach the X display: {error}"))
                .ok()?;
            let atoms = Atoms::new(&connection).ok()?.reply().ok()?;
            Some(Rc::new(Self {
                connection,
                atoms,
                moves: RefCell::default(),
            }))
        }

        /// Makes the picker's window a dialog transient for `parent` and
        /// places it below `anchor`: as it is realized, before the window
        /// manager maps it, and again once it has, since GDK gives the window
        /// manager no position to keep.
        pub(super) fn place(
            self: &Rc<Self>,
            window: &gtk::Window,
            parent: u32,
            anchor: ScreenRect,
        ) {
            let Some(surface) = window.surface() else {
                return;
            };
            // SAFETY: the window is realized on an X11 display, so its surface is an X11 one.
            let xid = unsafe { super::gdk_x11_surface_get_xid(surface.as_ptr()) } as u32;
            let scale = surface.scale_factor();
            let (_, natural) = window.preferred_size();
            let size = (natural.width() * scale, natural.height() * scale);
            let area = monitor_at(&WidgetExt::display(window), anchor);
            let (x, y) = place_below(anchor, size, area);

            let connection = &self.connection;
            let placed = (|| -> Result<(), Box<dyn std::error::Error>> {
                connection.change_property32(
                    xproto::PropMode::REPLACE,
                    xid,
                    xproto::AtomEnum::WM_TRANSIENT_FOR,
                    xproto::AtomEnum::WINDOW,
                    &[parent],
                )?;
                connection.change_property32(
                    xproto::PropMode::REPLACE,
                    xid,
                    self.atoms._NET_WM_WINDOW_TYPE,
                    xproto::AtomEnum::ATOM,
                    &[self.atoms._NET_WM_WINDOW_TYPE_DIALOG],
                )?;
                connection.change_window_attributes(
                    xid,
                    &xproto::ChangeWindowAttributesAux::new()
                        .event_mask(xproto::EventMask::STRUCTURE_NOTIFY),
                )?;
                connection.configure_window(xid, &xproto::ConfigureWindowAux::new().x(x).y(y))?;
                // A round trip: these land before GDK, on its own connection, maps the window.
                connection.get_input_focus()?.reply()?;
                Ok(())
            })();
            if let Err(error) = placed {
                log::warn!("couldn't place the picker: {error}");
                return;
            }
            self.moves.borrow_mut().insert(xid, (x, y));
            self.drain();
            let link = self.clone();
            let deadline = Instant::now() + MAP_WAIT;
            glib::timeout_add_local(Duration::from_millis(10), move || {
                link.drain();
                if !link.moves.borrow().contains_key(&xid) {
                    glib::ControlFlow::Break
                } else if Instant::now() > deadline {
                    link.moves.borrow_mut().remove(&xid);
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        }

        /// Moves each picker the window manager has mapped to its place.
        fn drain(&self) {
            while let Ok(Some(event)) = self.connection.poll_for_event() {
                let Event::MapNotify(map) = event else {
                    continue;
                };
                let Some((x, y)) = self.moves.borrow_mut().remove(&map.window) else {
                    continue;
                };
                self.connection
                    .configure_window(map.window, &xproto::ConfigureWindowAux::new().x(x).y(y))
                    .ok();
                self.connection.flush().ok();
            }
        }
    }

    /// The monitor the field is on, in root-window pixels.
    fn monitor_at(display: &gdk::Display, anchor: ScreenRect) -> Option<ScreenRect> {
        let monitors = display.monitors();
        (0..monitors.n_items())
            .filter_map(|index| monitors.item(index).and_downcast::<gdk::Monitor>())
            .map(|monitor| {
                let geometry = monitor.geometry();
                let scale = monitor.scale_factor();
                ScreenRect {
                    x: geometry.x() * scale,
                    y: geometry.y() * scale,
                    width: geometry.width() * scale,
                    height: geometry.height() * scale,
                }
            })
            .find(|area| area.contains(anchor.x, anchor.y))
    }
}
