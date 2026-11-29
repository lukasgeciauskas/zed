use std::time::Duration;

use futures::channel::oneshot;
#[cfg(feature = "x11")]
use futures::{StreamExt as _, executor::block_on};
use gpui::{Bounds, NativePickerKind, NativePickerOutcome, NativePickerRequest};

use super::*;

fn request(
    kind: NativePickerKind,
    value: Option<&str>,
    min: Option<&str>,
    max: Option<&str>,
) -> NativePickerRequest {
    NativePickerRequest {
        kind,
        value: value.map(Into::into),
        min: min.map(Into::into),
        max: max.map(Into::into),
        seconds: false,
        anchor: Bounds::default(),
    }
}

fn value(text: &str, kind: NativePickerKind) -> Value {
    Value::parse(text, kind).unwrap()
}

/// Now, for a request without a value.
fn now() -> Value {
    value("2026-11-29T10:15:30", NativePickerKind::DateTime)
}

/// A picker's widgets without GTK: what they show and the answer they get.
struct FakePicker {
    session: Option<Session>,
    shown: Value,
    answer: oneshot::Receiver<NativePickerOutcome>,
    closed: bool,
}

impl FakePicker {
    fn open(request: NativePickerRequest) -> Self {
        let (sender, answer) = oneshot::channel();
        let session = Session::new(&request, now(), sender);
        Self {
            shown: session.value(),
            session: Some(session),
            answer,
            closed: false,
        }
    }

    fn event(&mut self, event: Event) {
        let session = self.session.as_mut().expect("the picker is open");
        match session.handle(event) {
            Step::Show(value) => self.shown = value,
            Step::Close => self.closed = true,
        }
    }

    fn click(&mut self, year: i32, month: u32, day: u32) {
        self.event(Event::DaySelected {
            year,
            month,
            day,
            by_pointer: true,
        });
    }

    fn navigate(&mut self, year: i32, month: u32, day: u32) {
        self.event(Event::DaySelected {
            year,
            month,
            day,
            by_pointer: false,
        });
    }

    fn time(&mut self, hour: u32, minute: u32, second: u32) {
        self.event(Event::TimeChanged {
            hour,
            minute,
            second,
        });
    }

    fn shown(&self, kind: NativePickerKind) -> String {
        self.shown.iso(kind, true)
    }

    /// The answer so far, if any.
    fn answer(&mut self) -> Option<NativePickerOutcome> {
        self.answer.try_recv().ok().flatten()
    }

    /// Takes the picker away, as its window goes.
    fn drop_session(&mut self) {
        self.session.take();
    }
}

#[test]
fn iso_values_round_trip() {
    for (text, kind, seconds) in [
        ("2026-11-25", NativePickerKind::Date, false),
        ("2024-02-29", NativePickerKind::Date, false),
        ("0001-01-01", NativePickerKind::Date, false),
        ("9999-12-31", NativePickerKind::Date, false),
        ("09:30", NativePickerKind::Time, false),
        ("23:59:59", NativePickerKind::Time, true),
        ("2026-03-21T14:30", NativePickerKind::DateTime, false),
        ("2026-03-21T14:30:05", NativePickerKind::DateTime, true),
    ] {
        assert_eq!(value(text, kind).iso(kind, seconds), text, "{text}");
    }
    // Seconds show only when the request shows them; a fraction is dropped.
    let time = value("14:30:05.250", NativePickerKind::Time);
    assert_eq!(time.iso(NativePickerKind::Time, true), "14:30:05");
    assert_eq!(time.iso(NativePickerKind::Time, false), "14:30");
    // A time alone falls on one fixed day.
    assert_eq!(
        time.iso(NativePickerKind::DateTime, false),
        "2000-01-01T14:30"
    );
}

#[test]
fn malformed_values_are_refused() {
    for (text, kind) in [
        ("2026-13-01", NativePickerKind::Date),
        ("2026-02-30", NativePickerKind::Date),
        ("2025-02-29", NativePickerKind::Date),
        ("0000-01-01", NativePickerKind::Date),
        ("10000-01-01", NativePickerKind::Date),
        ("2026-01-01-01", NativePickerKind::Date),
        ("25:00", NativePickerKind::Time),
        ("12:60", NativePickerKind::Time),
        ("12:30:60", NativePickerKind::Time),
        ("12", NativePickerKind::Time),
        ("2026-03-21", NativePickerKind::DateTime),
        ("soon", NativePickerKind::Time),
        ("", NativePickerKind::Date),
    ] {
        assert_eq!(Value::parse(text, kind), None, "{text}");
    }
}

#[test]
fn values_compare_in_time_and_clamp_to_min_and_max() {
    let kind = NativePickerKind::DateTime;
    let (min, max) = (
        value("2026-11-10T09:00", kind),
        value("2026-11-20T17:00", kind),
    );
    assert!(value("2026-11-09T23:59", kind) < min);
    assert!(value("2026-12-01T00:00", kind) > max);
    let clamp = |text| value(text, kind).clamp_to(Some(min), Some(max));
    assert_eq!(clamp("2026-11-01T12:00"), min);
    assert_eq!(clamp("2027-01-01T00:00"), max);
    assert_eq!(clamp("2026-11-15T12:00"), value("2026-11-15T12:00", kind));
    assert_eq!(
        value("2026-11-01T12:00", kind).clamp_to(None, Some(max)),
        value("2026-11-01T12:00", kind)
    );
}

#[test]
fn the_hour_cycle_follows_the_locale_time_format() {
    for (format, cycle) in [
        // en_US
        ("%r", HourCycle::Twelve),
        ("%I:%M:%S %p", HourCycle::Twelve),
        ("%l:%M %p", HourCycle::Twelve),
        ("%-I:%M", HourCycle::Twelve),
        // ko_KR
        ("%p %I시 %M분 %S초", HourCycle::Twelve),
        // de_DE, en_GB, C.UTF-8
        ("%T", HourCycle::TwentyFour),
        // C
        ("%H:%M:%S", HourCycle::TwentyFour),
        // ja_JP
        ("%H時%M分%S秒", HourCycle::TwentyFour),
        ("%k:%M", HourCycle::TwentyFour),
        // A literal percent sign before an I.
        ("%%I %H", HourCycle::TwentyFour),
        ("", HourCycle::TwentyFour),
    ] {
        assert_eq!(HourCycle::of_format(format), cycle, "{format}");
    }
}

#[test]
fn the_c_locale_has_a_24_hour_clock() {
    let c = ClockLocale::of("C").expect("the C locale is always there");
    assert_eq!(c.cycle, HourCycle::TwentyFour);
    assert_eq!((c.am.as_str(), c.pm.as_str()), ("AM", "PM"));
    assert_eq!(ClockLocale::of("POSIX"), Some(c));
    assert_eq!(ClockLocale::of("xx_NOWHERE.UTF-8"), None);
    // Whatever the environment names, there is a clock.
    let _ = ClockLocale::user();
}

#[test]
fn hours_convert_between_the_clocks() {
    let twelve = HourCycle::Twelve;
    for (hour, shown, pm) in [
        (0, 12, false),
        (1, 1, false),
        (11, 11, false),
        (12, 12, true),
        (13, 1, true),
        (23, 11, true),
    ] {
        assert_eq!(twelve.display(hour), (shown, pm), "{hour}");
        assert_eq!(twelve.hour(shown, pm), hour, "{hour}");
    }
    assert_eq!(HourCycle::TwentyFour.display(17), (17, false));
    assert_eq!(HourCycle::TwentyFour.hour(17, false), 17);
}

#[test]
fn a_picker_opens_on_its_value_within_min_and_max() {
    let date = NativePickerKind::Date;
    let picker = FakePicker::open(request(date, Some("2026-11-25"), None, None));
    assert_eq!(picker.shown(date), "2026-11-25");
    let picker = FakePicker::open(request(date, Some("2026-11-25"), Some("2026-12-01"), None));
    assert_eq!(picker.shown(date), "2026-12-01");
    let picker = FakePicker::open(request(date, Some("2026-11-25"), None, Some("2026-11-20")));
    assert_eq!(picker.shown(date), "2026-11-20");
    // No value: today, or now for a time.
    let picker = FakePicker::open(request(date, None, None, None));
    assert_eq!(picker.shown(date), "2026-11-29");
    let picker = FakePicker::open(request(NativePickerKind::Time, None, None, None));
    assert_eq!(
        picker.shown(NativePickerKind::DateTime),
        "2000-01-01T10:15:30"
    );
    // A value it can't read opens on today too.
    let picker = FakePicker::open(request(date, Some("someday"), None, None));
    assert_eq!(picker.shown(date), "2026-11-29");
}

#[test]
fn a_click_on_another_day_answers_a_date_at_once() {
    let mut picker = FakePicker::open(request(
        NativePickerKind::Date,
        Some("2026-11-25"),
        None,
        None,
    ));
    picker.click(2026, 11, 27);
    assert!(picker.closed);
    assert_eq!(
        picker.answer(),
        Some(NativePickerOutcome::Picked("2026-11-27".into()))
    );
}

#[test]
fn the_arrows_and_the_keyboard_move_the_date_and_enter_answers() {
    let date = NativePickerKind::Date;
    let mut picker = FakePicker::open(request(date, Some("2026-11-25"), None, None));
    // The month arrow, then Space on a day: neither answers.
    picker.navigate(2026, 12, 25);
    picker.navigate(2026, 12, 3);
    assert!(!picker.closed);
    assert_eq!(picker.answer(), None);
    assert_eq!(picker.shown(date), "2026-12-03");
    picker.event(Event::Enter);
    assert!(picker.closed);
    assert_eq!(
        picker.answer(),
        Some(NativePickerOutcome::Picked("2026-12-03".into()))
    );
}

#[test]
fn a_click_on_a_day_of_the_next_month_shown_picks_it() {
    // GTK moves the month first, then selects the day.
    let mut picker = FakePicker::open(request(
        NativePickerKind::Date,
        Some("2026-11-25"),
        None,
        None,
    ));
    picker.navigate(2026, 12, 25);
    picker.click(2026, 12, 2);
    assert_eq!(
        picker.answer(),
        Some(NativePickerOutcome::Picked("2026-12-02".into()))
    );
}

#[test]
fn a_day_outside_min_and_max_cant_be_picked() {
    let date = NativePickerKind::Date;
    let mut picker = FakePicker::open(request(
        date,
        Some("2026-11-15"),
        Some("2026-11-10"),
        Some("2026-12-05"),
    ));
    picker.click(2026, 11, 3);
    assert!(!picker.closed);
    assert_eq!(picker.shown(date), "2026-11-15");
    // The arrows stop at the bounds.
    picker.navigate(2026, 12, 15);
    assert_eq!(picker.shown(date), "2026-12-05");
    picker.navigate(2027, 1, 5);
    assert_eq!(picker.shown(date), "2026-12-05");
    picker.navigate(2026, 10, 5);
    assert_eq!(picker.shown(date), "2026-11-10");
    assert_eq!(picker.answer(), None);
    picker.click(2026, 11, 12);
    assert_eq!(
        picker.answer(),
        Some(NativePickerOutcome::Picked("2026-11-12".into()))
    );
}

#[test]
fn escape_dismisses() {
    let mut picker = FakePicker::open(request(
        NativePickerKind::Date,
        Some("2026-11-25"),
        None,
        None,
    ));
    picker.navigate(2026, 12, 25);
    picker.event(Event::Escape);
    assert!(picker.closed);
    assert_eq!(picker.answer(), Some(NativePickerOutcome::Dismissed));
}

#[test]
fn a_close_without_a_change_dismisses() {
    let mut picker = FakePicker::open(request(NativePickerKind::Time, Some("09:30"), None, None));
    picker.event(Event::Closed);
    assert!(picker.closed);
    assert_eq!(picker.answer(), Some(NativePickerOutcome::Dismissed));
}

#[test]
fn a_close_after_a_change_answers_with_the_value() {
    let mut picker = FakePicker::open(request(NativePickerKind::Time, Some("09:30"), None, None));
    picker.time(10, 45, 0);
    assert!(!picker.closed);
    picker.event(Event::Closed);
    assert_eq!(
        picker.answer(),
        Some(NativePickerOutcome::Picked("10:45".into()))
    );
}

#[test]
fn a_time_stays_within_min_and_max() {
    let time = NativePickerKind::Time;
    let mut picker = FakePicker::open(request(time, Some("09:30"), Some("08:00"), Some("18:00")));
    picker.time(7, 30, 0);
    assert_eq!(picker.shown.iso(time, false), "08:00");
    picker.time(19, 0, 0);
    assert_eq!(picker.shown.iso(time, false), "18:00");
    picker.time(12, 5, 0);
    picker.event(Event::Enter);
    assert_eq!(
        picker.answer(),
        Some(NativePickerOutcome::Picked("12:05".into()))
    );
}

#[test]
fn seconds_count_only_when_the_picker_shows_them() {
    let mut without = FakePicker::open(request(
        NativePickerKind::Time,
        Some("09:30:15"),
        None,
        None,
    ));
    without.time(9, 31, 45);
    without.event(Event::Enter);
    assert_eq!(
        without.answer(),
        Some(NativePickerOutcome::Picked("09:31".into()))
    );

    let mut with = FakePicker::open(NativePickerRequest {
        seconds: true,
        ..request(NativePickerKind::Time, Some("09:30:15"), None, None)
    });
    with.time(9, 31, 45);
    with.event(Event::Enter);
    assert_eq!(
        with.answer(),
        Some(NativePickerOutcome::Picked("09:31:45".into()))
    );
}

#[test]
fn a_date_and_time_stays_open_for_its_time_after_a_day_click() {
    let kind = NativePickerKind::DateTime;
    let mut picker = FakePicker::open(request(
        kind,
        Some("2026-11-25T09:30"),
        Some("2026-11-20T12:00"),
        None,
    ));
    picker.click(2026, 11, 27);
    assert!(!picker.closed);
    picker.time(14, 0, 0);
    // The first day allowed, with the time moved up to the bound.
    picker.click(2026, 11, 20);
    assert_eq!(picker.shown.iso(kind, false), "2026-11-20T14:00");
    picker.time(10, 0, 0);
    assert_eq!(picker.shown.iso(kind, false), "2026-11-20T12:00");
    picker.event(Event::Enter);
    assert_eq!(
        picker.answer(),
        Some(NativePickerOutcome::Picked("2026-11-20T12:00".into()))
    );
}

#[test]
fn a_picker_answers_once() {
    let mut picker = FakePicker::open(request(
        NativePickerKind::Date,
        Some("2026-11-25"),
        None,
        None,
    ));
    picker.event(Event::Escape);
    picker.click(2026, 11, 26);
    picker.event(Event::Enter);
    assert_eq!(picker.answer(), Some(NativePickerOutcome::Dismissed));
}

#[test]
fn a_picker_that_goes_unanswered_dismisses() {
    let mut picker = FakePicker::open(request(
        NativePickerKind::Date,
        Some("2026-11-25"),
        None,
        None,
    ));
    picker.navigate(2026, 12, 25);
    picker.drop_session();
    assert_eq!(picker.answer(), Some(NativePickerOutcome::Dismissed));
}

#[cfg(feature = "x11")]
#[test]
fn pickers_go_below_the_field_or_above_it_near_the_edge() {
    let monitor = ScreenRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let field = ScreenRect {
        x: 100,
        y: 200,
        width: 240,
        height: 32,
    };
    assert_eq!(place_below(field, (300, 280), Some(monitor)), (100, 234));
    assert_eq!(place_below(field, (300, 280), None), (100, 234));
    // No room below: above.
    let low = ScreenRect { y: 900, ..field };
    assert_eq!(place_below(low, (300, 280), Some(monitor)), (100, 618));
    // No room either way: below.
    let tall = (300, 1000);
    assert_eq!(place_below(low, tall, Some(monitor)), (100, 934));
    // Kept on the monitor's width; a second monitor to the right.
    let right = ScreenRect { x: 1800, ..field };
    assert_eq!(place_below(right, (300, 280), Some(monitor)), (1620, 234));
    let second = ScreenRect { x: 1920, ..monitor };
    let on_second = ScreenRect { x: 1930, ..field };
    assert_eq!(
        place_below(on_second, (300, 280), Some(second)),
        (1930, 234)
    );
}

#[cfg(feature = "x11")]
#[test]
fn display_names_come_from_the_environment() {
    let environment =
        |x11: Option<&str>, wayland: Option<&str>, runtime: Option<&str>| GraphicalEnvironment {
            x11_display: x11.map(Into::into),
            wayland_display: wayland.map(Into::into),
            xdg_runtime_dir: runtime.map(Into::into),
            current_desktop: None,
            activation_token: None,
        };
    assert_eq!(
        DisplayName::x11(&environment(Some(":1"), None, None)),
        Some(DisplayName::X11(":1".into()))
    );
    assert_eq!(DisplayName::x11(&environment(Some(""), None, None)), None);
    assert_eq!(
        DisplayName::x11(&environment(None, Some("wayland-0"), None)),
        None
    );
    #[cfg(feature = "wayland")]
    {
        let wayland = |name: &str| Some(DisplayName::Wayland(name.into()));
        assert_eq!(
            DisplayName::wayland(&environment(None, Some("/run/w/wayland-1"), Some("/other"))),
            wayland("/run/w/wayland-1")
        );
        // A runtime directory other than this process's makes the name a path.
        let elsewhere = "/nowhere-but-this-test";
        assert_eq!(
            DisplayName::wayland(&environment(None, Some("wayland-1"), Some(elsewhere))),
            wayland("/nowhere-but-this-test/wayland-1")
        );
        assert_eq!(
            DisplayName::wayland(&environment(None, Some("wayland-1"), None)),
            wayland("wayland-1")
        );
        assert_eq!(
            DisplayName::wayland(&environment(Some(":0"), None, None)),
            None
        );
    }
}

/// A toolkit that can't start, as GTK without a display.
struct Broken;

impl Toolkit for Broken {
    fn start() -> Result<Self, String> {
        Err("no display".into())
    }

    fn run(self, _: channel::UnboundedReceiver<Message>) {
        unreachable!("a toolkit that didn't start doesn't run");
    }
}

#[test]
fn a_toolkit_that_cant_start_leaves_no_pickers() {
    assert!(PickerThread::spawn::<Broken>("test-broken", Duration::from_secs(5)).is_none());
}

/// A toolkit with fake pickers: it opens the display `:fake` only, and each
/// picker clicks the day after its value, or waits for its window to go.
#[cfg(feature = "x11")]
struct Fake;

#[cfg(feature = "x11")]
const FAKE: &str = ":fake";

#[cfg(feature = "x11")]
impl Toolkit for Fake {
    fn start() -> Result<Self, String> {
        Ok(Self)
    }

    fn run(self, mut messages: channel::UnboundedReceiver<Message>) {
        block_on(async {
            while let Some(message) = messages.next().await {
                match message {
                    Message::Probe(display, reply) => {
                        reply.send(display == fake_display(FAKE)).ok();
                    }
                    Message::Open(job) => {
                        let mut session = Session::new(&job.request, now(), job.sender);
                        if job.request.value.as_deref() == Some("wait") {
                            // Stays open until its window goes away.
                            job.closed.await.ok();
                            session.handle(Event::Closed);
                        } else {
                            let next = session.value().day + 1;
                            let Value { year, month, .. } = session.value();
                            session.handle(Event::DaySelected {
                                year,
                                month,
                                day: next,
                                by_pointer: true,
                            });
                        }
                    }
                }
            }
        });
    }
}

// The thread tests name X displays, which the default features build.
#[cfg(feature = "x11")]
fn fake_display(name: &str) -> DisplayName {
    DisplayName::X11(name.into())
}

#[cfg(feature = "x11")]
fn fake_placement() -> Placement {
    Placement::X11 {
        window: 1,
        anchor: ScreenRect {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        },
    }
}

#[cfg(feature = "x11")]
#[test]
fn requests_reach_the_picker_thread_and_answers_come_back() {
    let thread =
        PickerThread::spawn::<Fake>("test-fake", Duration::from_secs(5)).expect("the fake starts");
    assert!(thread.supports(&fake_display(FAKE)));
    assert!(!thread.supports(&fake_display(":other")));
    // Asked once per display.
    assert_eq!(thread.displays.lock().len(), 2);
    assert!(thread.supports(&fake_display(FAKE)));

    let mut guards = PickerHost::default();
    let answer = thread
        .open(
            request(NativePickerKind::Date, Some("2026-11-25"), None, None),
            fake_display(FAKE),
            fake_placement(),
            guards.guard(),
        )
        .expect("the thread takes it");
    assert_eq!(
        block_on(answer),
        Ok(NativePickerOutcome::Picked("2026-11-26".into()))
    );
}

#[cfg(feature = "x11")]
#[test]
fn a_picker_closes_when_its_window_goes() {
    let thread = PickerThread::spawn::<Fake>("test-fake-window", Duration::from_secs(5))
        .expect("the fake starts");
    let mut guards = PickerHost::default();
    let answer = thread
        .open(
            request(NativePickerKind::Date, Some("wait"), None, None),
            fake_display(FAKE),
            fake_placement(),
            guards.guard(),
        )
        .expect("the thread takes it");
    drop(guards);
    assert_eq!(block_on(answer), Ok(NativePickerOutcome::Dismissed));
}

#[test]
fn a_window_forgets_pickers_that_have_closed() {
    let mut host = PickerHost::default();
    let first = host.guard();
    let _second = host.guard();
    drop(first);
    let _third = host.guard();
    assert_eq!(host.guards.len(), 2);
}

#[cfg(feature = "x11")]
#[test]
fn a_window_finds_its_display_once() {
    let mut host = PickerHost::default();
    assert_eq!(host.display(|| None), None);
    let display = fake_display(":1");
    assert_eq!(
        host.display(|| Some(display.clone())),
        Some(display.clone())
    );
    assert_eq!(
        host.display(|| unreachable!("the display is known")),
        Some(display)
    );
}

/// The real GTK, where this test runs without a display (as in WSL 1 and CI):
/// it doesn't start, the check says so, and nothing panics.
#[cfg(feature = "x11")]
#[test]
fn without_a_display_there_are_no_pickers() {
    let has_display = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if has_display("DISPLAY") || has_display("WAYLAND_DISPLAY") {
        eprintln!("skipped: this session has a display");
        return;
    }
    let display = fake_display(":0");
    assert!(!supported(&display));
    // Started once: asking again is the same answer, at once.
    assert!(!supported(&display));
    assert!(
        show(
            request(NativePickerKind::Date, None, None, None),
            display,
            fake_placement(),
            PickerHost::default().guard()
        )
        .is_none()
    );
}
