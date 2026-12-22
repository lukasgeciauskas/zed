//! Convenience crate that re-exports GPUI's platform traits and the
//! `current_platform` constructor so consumers don't need `#[cfg]` gating.

pub use gpui::Platform;

#[cfg(target_family = "wasm")]
pub use gpui_web::WebBackendPreference;

/// Astryx patch R48: registering an unpackaged Windows app's notification activator, so a toast
/// clicked in the notification center or after the app quit reaches it.
#[cfg(target_os = "windows")]
pub use gpui_windows::{
    NOTIFICATION_ACTIVATED_ARGUMENT, NotificationActivation, notification_activator_clsid,
    register_notification_activation, unregister_notification_activation,
};

use std::rc::Rc;

/// Returns a background executor for the current platform.
pub fn background_executor() -> gpui::BackgroundExecutor {
    current_platform(true).background_executor()
}

pub fn application() -> gpui::Application {
    gpui::Application::with_platform(current_platform(false))
}

pub fn headless() -> gpui::Application {
    gpui::Application::with_platform(current_platform(true))
}

/// Returns a Linux app that may switch among `allowed_modes`.
///
/// It starts windowed in the process's own environment, or headless if that names no allowed
/// display server. Set another initial mode with [`gpui::Application::with_windowing`], and
/// switch later with [`gpui::App::request_windowing`].
#[cfg(all(
    any(target_os = "linux", target_os = "freebsd"),
    not(target_env = "ohos")
))]
pub fn linux(allowed_modes: gpui::WindowingModes) -> gpui::Application {
    gpui::Application::with_platform(gpui_linux::linux_platform(allowed_modes))
}

#[cfg(target_family = "wasm")]
pub fn application_with_web_backend(backend_preference: WebBackendPreference) -> gpui::Application {
    let platform = Rc::new(gpui_web::WebPlatform::new_with_backend(
        true,
        backend_preference,
    ));
    gpui::Application::with_platform(platform)
}

/// Unlike `application`, this function returns a single-threaded web application.
#[cfg(target_family = "wasm")]
pub fn single_threaded_web() -> gpui::Application {
    let platform = Rc::new(gpui_web::WebPlatform::new(false));
    gpui::Application::with_platform(platform)
}

/// Initializes panic hooks and logging for the web platform.
/// Call this before running the application in a wasm_bindgen entrypoint.
#[cfg(target_family = "wasm")]
pub fn web_init() {
    console_error_panic_hook::set_once();
    gpui_web::init_logging();
}

/// Returns the default [`Platform`] for the current OS.
pub fn current_platform(headless: bool) -> Rc<dyn Platform> {
    cfg_select! {
        target_os = "ios" => gpui_ios::current_platform(headless),
        target_os = "macos" => Rc::new(gpui_macos::MacPlatform::new(headless)),
        target_os = "windows" => Rc::new(
            gpui_windows::WindowsPlatform::new(headless)
                .expect("failed to initialize Windows platform"),
        ),
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(target_env = "ohos")
        ) => gpui_linux::current_platform(headless),
        target_family = "wasm" => {
            let _ = headless;
            Rc::new(gpui_web::WebPlatform::new_with_backend(
                true,
                gpui_web::WebBackendPreference::Auto,
            ))
        },
    }
}

/// Returns the current platform's text system for benchmark contexts, built once per
/// thread and shared by every context on it.
///
/// On Linux, builds [`gpui_wgpu::CosmicTextSystem`] directly so benchmarks get real text
/// shaping with `--features bench-support` alone, without requiring `x11`/`wayland` or
/// spawning a full platform dispatcher.
#[cfg(feature = "bench-support")]
pub fn bench_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
    thread_local! {
        static TEXT_SYSTEM: std::sync::Arc<dyn gpui::PlatformTextSystem> = {
            #[cfg(target_os = "linux")]
            {
                std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans"))
            }
            #[cfg(not(target_os = "linux"))]
            {
                current_platform(true).text_system()
            }
        };
    }
    TEXT_SYSTEM.with(|text_system| text_system.clone())
}

/// Returns a new [`HeadlessRenderer`] for the current platform, if available.
#[cfg(any(feature = "bench-support", feature = "test-support"))]
pub fn current_headless_renderer() -> anyhow::Result<Option<Box<dyn gpui::PlatformHeadlessRenderer>>>
{
    #[cfg(target_os = "macos")]
    {
        Ok(Some(Box::new(
            gpui_macos::metal_renderer::MetalHeadlessRenderer::new()?,
        )))
    }

    #[cfg(target_os = "linux")]
    {
        gpui_wgpu::WgpuHeadlessRenderer::new()
            .map(|renderer| Some(Box::new(renderer) as Box<dyn gpui::PlatformHeadlessRenderer>))
    }

    // DirectX into an offscreen texture (Astryx patch R26).
    #[cfg(target_os = "windows")]
    {
        gpui_windows::DirectXHeadlessRenderer::new()
            .map(|renderer| Some(Box::new(renderer) as Box<dyn gpui::PlatformHeadlessRenderer>))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(None)
    }
}

/// The current platform's text system for a headless app context, built once per thread
/// (Astryx patch R26). On Windows it is DirectWrite on its own, with no platform around it.
#[cfg(feature = "test-support")]
pub fn headless_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
    thread_local! {
        static TEXT_SYSTEM: std::sync::Arc<dyn gpui::PlatformTextSystem> = {
            #[cfg(target_os = "windows")]
            {
                gpui_windows::headless_text_system().expect("creating the DirectWrite text system")
            }
            // Off the main thread too: a MacPlatform may only be made on the main thread.
            #[cfg(target_os = "macos")]
            {
                gpui_macos::headless_text_system()
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            {
                current_platform(true).text_system()
            }
        };
    }
    TEXT_SYSTEM.with(|text_system| text_system.clone())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use gpui::{AppContext, Empty, VisualTestAppContext};
    use std::cell::RefCell;
    use std::time::Duration;

    // Note: All VisualTestAppContext tests are ignored by default because they require
    // the macOS main thread. Standard Rust tests run on worker threads, which causes
    // SIGABRT when interacting with macOS AppKit/Cocoa APIs.
    //
    // To run these tests, use:
    // cargo test -p gpui visual_test_context -- --ignored --test-threads=1

    #[test]
    #[ignore] // Requires macOS main thread
    fn test_foreground_tasks_run_with_run_until_parked() {
        let mut cx = VisualTestAppContext::new(current_platform(false));

        let task_ran = Rc::new(RefCell::new(false));

        // Spawn a foreground task via the App's spawn method
        // This should use our TestDispatcher, not the MacDispatcher
        {
            let task_ran = task_ran.clone();
            cx.update(|cx| {
                cx.spawn(async move |_| {
                    *task_ran.borrow_mut() = true;
                })
                .detach();
            });
        }

        // The task should not have run yet
        assert!(!*task_ran.borrow());

        // Run until parked should execute the foreground task
        cx.run_until_parked();

        // Now the task should have run
        assert!(*task_ran.borrow());
    }

    #[test]
    #[ignore] // Requires macOS main thread
    fn test_advance_clock_triggers_delayed_tasks() {
        let mut cx = VisualTestAppContext::new(current_platform(false));

        let task_ran = Rc::new(RefCell::new(false));

        // Spawn a task that waits for a timer
        {
            let task_ran = task_ran.clone();
            let executor = cx.background_executor.clone();
            cx.update(|cx| {
                cx.spawn(async move |_| {
                    executor.timer(Duration::from_millis(500)).await;
                    *task_ran.borrow_mut() = true;
                })
                .detach();
            });
        }

        // Run until parked - the task should be waiting on the timer
        cx.run_until_parked();
        assert!(!*task_ran.borrow());

        // Advance clock past the timer duration
        cx.advance_clock(Duration::from_millis(600));

        // Now the task should have completed
        assert!(*task_ran.borrow());
    }

    #[test]
    #[ignore] // Requires macOS main thread - window creation fails on test threads
    fn test_window_spawn_uses_test_dispatcher() {
        let mut cx = VisualTestAppContext::new(current_platform(false));

        let task_ran = Rc::new(RefCell::new(false));

        let window = cx
            .open_offscreen_window_default(|_, cx| cx.new(|_| Empty))
            .expect("Failed to open window");

        // Spawn a task via window.spawn - this is the critical test case
        // for tooltip behavior, as tooltips use window.spawn for delayed show
        {
            let task_ran = task_ran.clone();
            cx.update_window(window.into(), |_, window, cx| {
                window
                    .spawn(cx, async move |_| {
                        *task_ran.borrow_mut() = true;
                    })
                    .detach();
            })
            .ok();
        }

        // The task should not have run yet
        assert!(!*task_ran.borrow());

        // Run until parked should execute the foreground task spawned via window
        cx.run_until_parked();

        // Now the task should have run
        assert!(*task_ran.borrow());
    }
}

/// Rendering with no window on Windows (Astryx patch R26).
#[cfg(all(test, target_os = "windows", feature = "test-support"))]
mod windows_headless_tests {
    use super::*;
    use gpui::{
        AppContext as _, Context, HeadlessAppContext, IntoElement, ParentElement as _, Render,
        Styled as _, Window, div, px, rgb, size,
    };
    use std::sync::Arc;

    /// The tests take turns: each makes its own Direct3D device, and devices made at once
    /// on parallel threads under memory pressure have crashed the driver.
    pub(super) static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn turn() -> std::sync::MutexGuard<'static, ()> {
        TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .bg(rgb(0xff0000))
                .child(div().w(px(10.)).h(px(10.)).bg(rgb(0x0000ff)))
        }
    }

    #[test]
    fn renders_a_scene_without_a_window() {
        let _turn = turn();
        let mut cx = HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        );
        let window = cx
            .open_window(size(px(64.), px(32.)), |_, cx| cx.new(|_| Page))
            .unwrap();
        cx.run_until_parked();
        // The test window's scale factor is 2.
        let image = cx.capture_screenshot(window.into()).unwrap();
        assert_eq!(image.dimensions(), (128, 64));
        assert_eq!(image.get_pixel(80, 40).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(6, 6).0, [0, 0, 255, 255]);
        // A second frame at another size resizes the target.
        cx.update_window(window.into(), |_, window, _| window.refresh())
            .unwrap();
        cx.run_until_parked();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let again = cx.capture_screenshot(window.into()).unwrap();
        assert_eq!(again.dimensions(), (64, 32));
        assert_eq!(again.get_pixel(3, 3).0, [0, 0, 255, 255]);
    }
    struct Toggle {
        on: bool,
    }

    impl Render for Toggle {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};
            div().size_full().bg(rgb(0xffffff)).child(
                div()
                    .id("press")
                    .debug_selector(|| "press".into())
                    .role(gpui::Role::Button)
                    .aria_label("Press")
                    .w(px(20.))
                    .h(px(20.))
                    .bg(if self.on {
                        rgb(0x00ff00)
                    } else {
                        rgb(0x0000ff)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.on = !this.on;
                        cx.notify();
                    })),
            )
        }
    }

    #[test]
    fn finds_clicks_and_reads_an_element_without_a_window() {
        let _turn = turn();
        use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
        let mut cx = HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        );
        let window = cx
            .open_window(size(px(64.), px(32.)), |_, cx| {
                cx.new(|_| Toggle { on: false })
            })
            .unwrap();
        let any: gpui::AnyWindowHandle = window.into();
        cx.run_until_parked();
        assert!(cx.activate_accessibility(any));
        cx.update_window(any, |_, window, _| window.refresh())
            .unwrap();
        cx.simulate_scheduled_frame(any);
        cx.run_until_parked();
        let tree = cx.accessibility_tree(any).expect("an accessibility tree");
        assert!(
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some("Press")),
            "{tree:?}"
        );
        let bounds = cx.debug_bounds(any, "press").expect("the button's bounds");
        let center = bounds.center();
        for event in [
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: center,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: center,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        ] {
            cx.simulate_event(any, event);
        }
        cx.run_until_parked();
        cx.simulate_scheduled_frame(any);
        let image = cx.capture_screenshot(any).unwrap();
        assert_eq!(image.get_pixel(6, 6).0, [0, 255, 0, 255]);
    }

    struct Frosted;

    impl Render for Frosted {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .bg(rgb(0xffffff))
                .children((0..32).map(|i| {
                    div()
                        .absolute()
                        .left(px(i as f32 * 2.))
                        .top_0()
                        .w(px(1.))
                        .h_full()
                        .bg(rgb(0x000000))
                }))
                .child(
                    div()
                        .absolute()
                        .left(px(8.))
                        .top(px(4.))
                        .w(px(40.))
                        .h(px(20.))
                        .rounded(px(8.))
                        .backdrop_blur(px(4.))
                        // An opaque square in front of the blur, which mustn't be in it.
                        .child(
                            div()
                                .absolute()
                                .left(px(17.))
                                .top(px(7.))
                                .w(px(6.))
                                .h(px(6.))
                                .bg(rgb(0xff0000)),
                        ),
                )
        }
    }

    /// Astryx patch R2: what is behind the panel blurs, inside its rounded rectangle only.
    #[test]
    fn blurs_what_is_behind_an_element() {
        let _turn = turn();
        let mut cx = HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        );
        let window = cx
            .open_window(size(px(64.), px(32.)), |_, cx| cx.new(|_| Frosted))
            .unwrap();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        let gray = |x: u32, y: u32| image.get_pixel(x, y).0[0] as i32;
        // Inside: the stripes average out.
        for x in (12..22).chain(34..44) {
            assert!(
                (gray(x, 14) - 128).abs() < 40,
                "inside at {x}: {}",
                gray(x, 14)
            );
        }
        // Outside: the stripes stay sharp.
        assert!(gray(56, 14) < 20 || gray(56, 14) > 235);
        assert!(gray(57, 14) < 20 || gray(57, 14) > 235);
        assert_ne!(gray(56, 14) > 128, gray(57, 14) > 128);
        // The square is in front, and none of its red is in the blur around it.
        assert_eq!(image.get_pixel(28, 14).0, [255, 0, 0, 255]);
        for (x, y) in [(22, 14), (35, 14), (28, 9), (28, 20)] {
            let [r, g, b, _] = image.get_pixel(x, y).0;
            assert!(
                (r as i32 - g as i32).abs() < 12 && (r as i32 - b as i32).abs() < 12,
                "red in the blur at {x},{y}: {r},{g},{b}"
            );
        }
        // The panel's rounded corner leaves the stripes sharp there too.
        assert!(
            gray(8, 4) < 20 || gray(8, 4) > 235,
            "corner: {}",
            gray(8, 4)
        );
    }

    struct MaskedFrost;

    impl Render for MaskedFrost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .bg(rgb(0xffffff))
                .children((0..32).map(|i| {
                    div()
                        .absolute()
                        .left(px(i as f32 * 2.))
                        .top_0()
                        .w(px(1.))
                        .h_full()
                        .bg(rgb(0x000000))
                }))
                .child(
                    div()
                        .absolute()
                        .left(px(8.))
                        .top(px(0.))
                        .w(px(48.))
                        .h(px(32.))
                        .backdrop_blur(px(4.))
                        .mask_linear(
                            gpui::LinearMask::new(180.)
                                .stop(gpui::MaskStop::new(0.0, 0.0))
                                .stop(gpui::MaskStop::new(1.0, 1.0)),
                        ),
                )
        }
    }

    struct CutFrost;

    impl Render for CutFrost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .bg(rgb(0xffffff))
                .children((0..32).map(|i| {
                    div()
                        .absolute()
                        .left(px(i as f32 * 2.))
                        .top_0()
                        .w(px(1.))
                        .h_full()
                        .bg(rgb(0x000000))
                }))
                .child(
                    div()
                        .absolute()
                        .left(px(-10.))
                        .top(px(4.))
                        .w(px(40.))
                        .h(px(20.))
                        .rounded(px(8.))
                        .backdrop_blur(px(4.)),
                )
        }
    }

    /// Astryx patch R2: where the window cuts a blurred element, the cut edge is not
    /// rounded; only the element's own corners are.
    #[test]
    fn a_blur_cut_by_the_window_rounds_only_its_own_corners() {
        let _turn = turn();
        let mut cx = HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        );
        let window = cx
            .open_window(size(px(64.), px(32.)), |_, cx| cx.new(|_| CutFrost))
            .unwrap();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        let gray = |x: u32, y: u32| image.get_pixel(x, y).0[0] as i32;
        // Column 0 is a black stripe; at the cut edge's top it is blurred (the mirrored
        // edge doubles the stripe, so a little darker than the middle), not left sharp by a
        // corner that isn't there.
        assert!((20..235).contains(&gray(0, 5)), "cut edge {}", gray(0, 5));
        // The element's own top-right corner still rounds: its very corner stays sharp.
        assert!(
            gray(29, 4) < 20 || gray(29, 4) > 235,
            "corner {}",
            gray(29, 4)
        );
    }

    /// Astryx patch R2: an element with a mask blurs what is behind it, faded by the mask.
    #[test]
    fn a_masked_backdrop_blur_fades_with_its_mask() {
        let _turn = turn();
        let mut cx = HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        );
        let window = cx
            .open_window(size(px(64.), px(32.)), |_, cx| cx.new(|_| MaskedFrost))
            .unwrap();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        // Contrast between neighboring columns: the stripes' at the top, little at the bottom.
        let contrast = |y: u32| {
            (24..40)
                .map(|x| {
                    (image.get_pixel(x, y).0[0] as i32 - image.get_pixel(x + 1, y).0[0] as i32)
                        .abs()
                })
                .sum::<i32>()
                / 16
        };
        let (top, bottom) = (contrast(1), contrast(30));
        assert!(top > 180, "top contrast {top}");
        assert!(bottom < 80, "bottom contrast {bottom}");
    }
}

/// Backdrop blurs (Astryx patch R2) drawn by Metal's headless renderer on macOS and
/// wgpu's on Linux: the cases of `windows_headless_tests`.
#[cfg(all(
    test,
    feature = "test-support",
    any(target_os = "macos", target_os = "linux")
))]
mod backdrop_blur_headless_tests {
    use super::*;
    use gpui::{
        AppContext as _, Context, HeadlessAppContext, IntoElement, ParentElement as _, Render,
        Styled as _, Window, div, px, rgb, size,
    };
    use std::sync::Arc;

    fn headless_context() -> HeadlessAppContext {
        HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        )
    }

    /// Black one-pixel stripes every other column on white.
    fn stripes() -> gpui::Div {
        div()
            .size_full()
            .relative()
            .bg(rgb(0xffffff))
            .children((0..32).map(|i| {
                div()
                    .absolute()
                    .left(px(i as f32 * 2.))
                    .top_0()
                    .w(px(1.))
                    .h_full()
                    .bg(rgb(0x000000))
            }))
    }

    struct Frosted;

    impl Render for Frosted {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            stripes().child(
                div()
                    .absolute()
                    .left(px(8.))
                    .top(px(4.))
                    .w(px(40.))
                    .h(px(20.))
                    .rounded(px(8.))
                    .backdrop_blur(px(4.))
                    // An opaque square in front of the blur, which mustn't be in it.
                    .child(
                        div()
                            .absolute()
                            .left(px(17.))
                            .top(px(7.))
                            .w(px(6.))
                            .h(px(6.))
                            .bg(rgb(0xff0000)),
                    ),
            )
        }
    }

    /// What is behind the panel blurs, inside its rounded rectangle only.
    #[test]
    fn blurs_what_is_behind_an_element() {
        let mut cx = headless_context();
        let window = cx
            .open_window(size(px(64.), px(32.)), |_, cx| cx.new(|_| Frosted))
            .unwrap();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        let gray = |x: u32, y: u32| image.get_pixel(x, y).0[0] as i32;
        // Inside: the stripes average out.
        for x in (12..22).chain(34..44) {
            assert!(
                (gray(x, 14) - 128).abs() < 40,
                "inside at {x}: {}",
                gray(x, 14)
            );
        }
        // Outside: the stripes stay sharp.
        assert!(gray(56, 14) < 20 || gray(56, 14) > 235);
        assert!(gray(57, 14) < 20 || gray(57, 14) > 235);
        assert_ne!(gray(56, 14) > 128, gray(57, 14) > 128);
        // The square is in front, and none of its red is in the blur around it.
        assert_eq!(image.get_pixel(28, 14).0, [255, 0, 0, 255]);
        for (x, y) in [(22, 14), (35, 14), (28, 9), (28, 20)] {
            let [r, g, b, _] = image.get_pixel(x, y).0;
            assert!(
                (r as i32 - g as i32).abs() < 12 && (r as i32 - b as i32).abs() < 12,
                "red in the blur at {x},{y}: {r},{g},{b}"
            );
        }
        // The panel's rounded corner leaves the stripes sharp there too.
        assert!(
            gray(8, 4) < 20 || gray(8, 4) > 235,
            "corner: {}",
            gray(8, 4)
        );
    }

    struct MaskedFrost;

    impl Render for MaskedFrost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            stripes().child(
                div()
                    .absolute()
                    .left(px(8.))
                    .top(px(0.))
                    .w(px(48.))
                    .h(px(32.))
                    .backdrop_blur(px(4.))
                    .mask_linear(
                        gpui::LinearMask::new(180.)
                            .stop(gpui::MaskStop::new(0.0, 0.0))
                            .stop(gpui::MaskStop::new(1.0, 1.0)),
                    ),
            )
        }
    }

    /// An element with a mask blurs what is behind it, faded by the mask.
    #[test]
    fn a_masked_backdrop_blur_fades_with_its_mask() {
        let mut cx = headless_context();
        let window = cx
            .open_window(size(px(64.), px(32.)), |_, cx| cx.new(|_| MaskedFrost))
            .unwrap();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        // Contrast between neighboring columns: the stripes' at the top, little at the bottom.
        let contrast = |y: u32| {
            (24..40)
                .map(|x| {
                    (image.get_pixel(x, y).0[0] as i32 - image.get_pixel(x + 1, y).0[0] as i32)
                        .abs()
                })
                .sum::<i32>()
                / 16
        };
        let (top, bottom) = (contrast(1), contrast(30));
        assert!(top > 180, "top contrast {top}");
        assert!(bottom < 80, "bottom contrast {bottom}");
    }
}

/// Backdrop filters as Chromium draws them (Astryx patch R35), through elements' styles:
/// mirrored edges, a large blur against the exact Gaussian, and `saturate()`,
/// `brightness()` and `contrast()`. DirectX draws them on Windows, Metal's headless
/// renderer on macOS and wgpu's on Linux.
#[cfg(all(
    test,
    feature = "test-support",
    any(target_os = "windows", target_os = "macos", target_os = "linux")
))]
mod backdrop_filter_headless_tests {
    use super::*;
    use gpui::{
        AppContext as _, Context, HeadlessAppContext, IntoElement, ParentElement as _, Render,
        Styled as _, Window, div, px, rgb, size,
    };
    use std::sync::{Arc, Mutex, MutexGuard};

    #[cfg(not(target_os = "windows"))]
    static TURN: Mutex<()> = Mutex::new(());

    /// One test at a time, taking turns with the other headless tests on Windows, whose
    /// Direct3D devices made at once have crashed the driver.
    fn turn() -> MutexGuard<'static, ()> {
        #[cfg(target_os = "windows")]
        let turn: &Mutex<()> = &super::windows_headless_tests::TURN;
        #[cfg(not(target_os = "windows"))]
        let turn: &Mutex<()> = &TURN;
        turn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `view` drawn with no window, `width` by `height` pixels at scale 1: its pixels.
    fn draw<V: Render + 'static>(width: f32, height: f32, view: V) -> impl Fn(u32, u32) -> [u8; 4] {
        let _turn = turn();
        let mut cx = HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        );
        let window = cx
            .open_window(size(px(width), px(height)), |_, cx| cx.new(|_| view))
            .unwrap();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        move |x, y| image.get_pixel(x, y).0
    }

    /// The exact Gaussian of standard deviation `sigma` across `row`, its pixels beyond
    /// either end read through `edge` (which maps an index outside to one inside).
    fn gaussian(row: &[f32], sigma: f32, edge: impl Fn(i64) -> i64) -> Vec<f32> {
        let radius = (sigma * 4.0).ceil() as i64;
        (0..row.len() as i64)
            .map(|x| {
                let (mut sum, mut total) = (0.0, 0.0);
                for k in -radius..=radius {
                    let weight = (-((k * k) as f32) / (2.0 * sigma * sigma)).exp();
                    sum += weight * row[edge(x + k) as usize];
                    total += weight;
                }
                sum / total
            })
            .collect()
    }

    /// Chromium's mirror: the pixels beyond an end are those before it, reversed.
    fn mirrored(len: usize) -> impl Fn(i64) -> i64 {
        let len = len as i64;
        move |index| {
            let index = index.rem_euclid(2 * len);
            if index < len {
                index
            } else {
                2 * len - 1 - index
            }
        }
    }

    /// Repeating the end pixels, as backdrop blurs did before patch R35.
    fn clamped(len: usize) -> impl Fn(i64) -> i64 {
        let last = len as i64 - 1;
        move |index| index.clamp(0, last)
    }

    fn block(x: f32, y: f32, width: f32, height: f32) -> gpui::Div {
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(width))
            .h(px(height))
    }

    /// A one-pixel black line at the blurred element's left edge, white after it and red
    /// left of it.
    struct EdgeLine;

    impl Render for EdgeLine {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .bg(rgb(0xffffff))
                .child(block(0., 0., 16., 32.).bg(rgb(0xff0000)))
                .child(block(16., 0., 1., 32.).bg(rgb(0x000000)))
                .child(block(16., 0., 32., 32.).backdrop_blur(px(4.)))
        }
    }

    /// Next to a sharp edge the blur keeps the color near the edge, as Chromium's mirror
    /// does; repeating the edge pixel would darken the edge to about half.
    #[test]
    fn a_backdrop_blur_mirrors_the_pixels_at_its_edges() {
        let pixel = draw(64., 32., EdgeLine);
        let row: Vec<f32> = (0..32).map(|x| if x == 0 { 0.0 } else { 1.0 }).collect();
        let mirror = gaussian(&row, 4.0, mirrored(row.len()));
        let clamp = gaussian(&row, 4.0, clamped(row.len()));
        for y in [1, 16, 30] {
            for (x, expected) in mirror.iter().enumerate().take(12) {
                let [r, g, b, _] = pixel(16 + x as u32, y);
                let expected = expected * 255.0;
                assert!(
                    (r as f32 - expected).abs() <= 3.0,
                    "({x}, {y}): {r}, the mirrored Gaussian's {expected:.1}"
                );
                // Nothing of the red outside is read.
                assert!(
                    r.abs_diff(g) <= 2 && r.abs_diff(b) <= 2,
                    "({x}, {y}): {r}, {g}, {b}"
                );
            }
        }
        // The case tells the two apart: about 205 at the edge mirrored, 115 clamped.
        assert!(mirror[0] * 255.0 - clamp[0] * 255.0 > 60.0);
    }

    /// A white band at the blurred element's left edge, black, then white from its middle;
    /// red left of it and blue right of it.
    struct Bands;

    impl Render for Bands {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .bg(rgb(0xffffff))
                .child(block(0., 0., 16., 48.).bg(rgb(0xff0000)))
                .child(block(176., 0., 16., 48.).bg(rgb(0x0000ff)))
                .child(block(24., 0., 72., 48.).bg(rgb(0x000000)))
                .child(block(16., 8., 160., 32.).backdrop_blur(px(16.)))
        }
    }

    /// A large blur (16 pixels, its copy halved twice) stays within a few levels of the
    /// exact Gaussian, the mirrored edges included.
    #[test]
    fn a_large_backdrop_blur_stays_close_to_the_exact_gaussian() {
        let pixel = draw(192., 48., Bands);
        let row: Vec<f32> = (0..160)
            .map(|x| if (8..80).contains(&x) { 0.0 } else { 1.0 })
            .collect();
        let exact = gaussian(&row, 16.0, mirrored(row.len()));
        for y in [9, 24, 38] {
            for (x, expected) in exact.iter().enumerate() {
                let [r, g, b, _] = pixel(16 + x as u32, y);
                let expected = expected * 255.0;
                assert!(
                    (r as f32 - expected).abs() <= 4.0,
                    "({x}, {y}): {r}, the exact Gaussian's {expected:.1}"
                );
                assert!(
                    r.abs_diff(g) <= 2 && r.abs_diff(b) <= 2,
                    "({x}, {y}): {r}, {g}, {b}"
                );
            }
        }
        // Outside, the page stays sharp.
        assert_eq!(pixel(8, 24), [255, 0, 0, 255]);
        assert_eq!(pixel(184, 24), [0, 0, 255, 255]);
        assert_eq!(pixel(40, 4), [0, 0, 0, 255]);
    }

    /// rgb(160, 120, 100) behind elements with each backdrop color filter; the last
    /// column's elements have an (opaque) mask, so a layer of their own.
    struct Recolored;

    impl Render for Recolored {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let opaque = || {
                gpui::LinearMask::new(180.)
                    .stop(gpui::MaskStop::new(0.0, 1.0))
                    .stop(gpui::MaskStop::new(1.0, 1.0))
            };
            div()
                .size_full()
                .relative()
                .bg(rgb(0xa07864))
                .child(block(0., 0., 32., 16.).backdrop_saturate(0.))
                .child(block(32., 0., 32., 16.).backdrop_saturate(1.8))
                // The lab TabBar's `blur(16px) saturate(180%)`.
                .child(
                    block(64., 0., 32., 16.)
                        .backdrop_blur(px(16.))
                        .backdrop_saturate(1.8),
                )
                .child(
                    block(96., 0., 32., 16.)
                        .backdrop_saturate(0.)
                        .mask_linear(opaque()),
                )
                .child(block(0., 16., 32., 16.).backdrop_brightness(0.5))
                .child(block(32., 16., 32., 16.).backdrop_contrast(0.5))
                .child(block(64., 16., 32., 16.).backdrop_blur(px(16.)))
                .child(
                    block(96., 16., 32., 16.)
                        .backdrop_blur(px(16.))
                        .backdrop_saturate(1.8)
                        .mask_linear(opaque()),
                )
        }
    }

    /// CSS `saturate()`, `brightness()` and `contrast()` recolor what is behind, after
    /// the blur: saturate(0) turns a color into its luminance, saturate(180%) moves it
    /// further from it.
    #[test]
    fn backdrop_color_filters_recolor_what_is_behind() {
        let pixel = draw(128., 32., Recolored);
        let near = |x: u32, y: u32, expected: [f32; 3]| {
            let actual = pixel(x, y);
            assert!(
                (0..3).all(|i| (actual[i] as f32 - expected[i]).abs() <= 3.0),
                "({x}, {y}) was {actual:?}, expected {expected:?}"
            );
        };
        // Luminance 0.213 * 160 + 0.715 * 120 + 0.072 * 100.
        near(16, 8, [127.1, 127.1, 127.1]);
        near(48, 8, [186.3, 114.3, 78.3]);
        // A blur of one color is that color, then saturated alike.
        near(80, 8, [186.3, 114.3, 78.3]);
        near(112, 8, [127.1, 127.1, 127.1]);
        near(16, 24, [80.0, 60.0, 50.0]);
        // Half the distance from middle gray.
        near(48, 24, [143.8, 123.8, 113.8]);
        near(80, 24, [160.0, 120.0, 100.0]);
        near(112, 24, [186.3, 114.3, 78.3]);
    }
}

/// Multi-stop gradients, gradient borders, a line's glow and the bevel (Astryx patch R88),
/// drawn by each platform's headless renderer: Direct3D, Metal and wgpu.
#[cfg(all(
    test,
    feature = "test-support",
    any(target_os = "windows", target_os = "macos", target_os = "linux")
))]
mod gradient_headless_tests {
    use super::*;
    use gpui::{
        AnyElement, AppContext as _, Background, Context, HeadlessAppContext, Hsla, IntoElement,
        LinearColorStop, ParentElement as _, Render, Styled as _, Window, div, hsla,
        linear_color_stop, linear_gradient_stops, px, rgb, size,
    };
    use std::sync::Arc;

    struct Page(fn() -> AnyElement);

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .bg(rgb(0x000000))
                .child((self.0)())
        }
    }

    /// A picture's pixels, RGBA by row.
    #[derive(PartialEq)]
    struct Picture(Vec<u8>);

    impl Picture {
        fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
            let at = ((y * 100 + x) * 4) as usize;
            [0, 1, 2, 3].map(|channel| self.0[at + channel])
        }
    }

    /// `page` on black, 100 by 60 at a scale of 1.
    fn draw(page: fn() -> AnyElement) -> Picture {
        #[cfg(target_os = "windows")]
        let _turn = super::windows_headless_tests::TURN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut cx = HeadlessAppContext::with_platform(
            headless_text_system(),
            Arc::new(()),
            current_headless_renderer,
        );
        let window = cx
            .open_window(size(px(100.), px(60.)), |_, cx| cx.new(|_| Page(page)))
            .unwrap();
        cx.simulate_window_scale_factor_change(window.into(), 1.0);
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        assert_eq!((image.width(), image.height()), (100, 60));
        Picture(image.into_raw())
    }

    #[track_caller]
    fn assert_gray(image: &Picture, x: u32, y: u32, expected: i32, tolerance: i32) {
        let [red, green, blue, _] = image.pixel(x, y);
        assert!(
            [red, green, blue]
                .iter()
                .all(|channel| (*channel as i32 - expected).abs() <= tolerance),
            "pixel ({x}, {y}) was {red} {green} {blue}, expected {expected}"
        );
    }

    fn white(alpha: f32) -> Hsla {
        hsla(0., 0., 1., alpha)
    }

    fn stops<const COUNT: usize>(stops: [(f32, f32); COUNT]) -> [LinearColorStop; COUNT] {
        stops.map(|(alpha, place)| linear_color_stop(white(alpha), place))
    }

    fn staircase(angle: f32) -> Background {
        linear_gradient_stops(
            angle,
            stops([(0.2, 0.), (0.8, 0.25), (0.4, 0.5), (1.0, 0.75), (0.0, 1.0)]),
        )
    }

    #[test]
    fn a_background_draws_five_stops() {
        let image = draw(|| {
            div()
                .absolute()
                .left_0()
                .top(px(10.))
                .w(px(100.))
                .h(px(20.))
                .bg(staircase(90.))
                .into_any_element()
        });
        // Pixel x is at (x + 0.5) %.
        for (x, alpha) in [
            (0, 0.212),
            (12, 0.5),
            (25, 0.792),
            (37, 0.6),
            (50, 0.412),
            (62, 0.7),
            (75, 0.98),
            (87, 0.5),
            (99, 0.02),
        ] {
            assert_gray(&image, x, 20, (alpha * 255.0_f32).round() as i32, 2);
        }
        assert_gray(&image, 50, 5, 0, 0);
        assert_gray(&image, 50, 35, 0, 0);
    }

    #[test]
    fn a_gradient_line_has_css_length_at_an_angle() {
        // At 45 degrees over 60 x 40 the line runs from corner to corner; its middle is the
        // box's middle and a corner off the line is also half way along it only in a square.
        let image = draw(|| {
            div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(60.))
                .h(px(40.))
                .bg(linear_gradient_stops(45., stops([(0., 0.), (1., 1.)])))
                .into_any_element()
        });
        // t = 0.5 + ((x - 30) * sin 45 - (y - 20) * cos 45) / ((60 + 40) * sin 45)
        for (x, y) in [(1_u32, 38_u32), (30, 20), (58, 1), (10, 10), (50, 30)] {
            let t = 0.5 + ((x as f32 + 0.5 - 30.) - (y as f32 + 0.5 - 20.)) / 100.;
            assert_gray(&image, x, y, (t * 255.).round() as i32, 2);
        }
    }

    #[test]
    fn a_square_border_draws_the_gradient_and_nothing_inside() {
        let image = draw(|| {
            div()
                .absolute()
                .left(px(10.))
                .top(px(10.))
                .w(px(80.))
                .h(px(40.))
                .border_2()
                .border_gradient(staircase(90.))
                .into_any_element()
        });
        // The top edge, then the bottom one: one gradient across the whole box.
        for (x, alpha) in [(20, 0.515), (30, 0.79), (50, 0.415), (70, 0.985)] {
            for y in [10, 11, 48, 49] {
                assert_gray(&image, x, y, (alpha * 255.0_f32).round() as i32, 3);
            }
        }
        // The left edge is the first stop.
        assert_gray(&image, 10, 30, 54, 3);
        assert_gray(&image, 12, 30, 0, 0);
        assert_gray(&image, 50, 12, 0, 0);
        assert_gray(&image, 50, 30, 0, 0);
        assert_gray(&image, 9, 30, 0, 0);
    }

    #[test]
    fn a_rounded_border_draws_the_gradient_over_its_background() {
        let image = draw(|| {
            div()
                .absolute()
                .left(px(10.))
                .top(px(10.))
                .w(px(80.))
                .h(px(40.))
                .rounded(px(8.))
                .bg(rgb(0x202020))
                .border_2()
                .border_gradient(staircase(90.))
                .into_any_element()
        });
        // Over the background, as a flat border is.
        let over = |alpha: f32| (alpha * 255. + (1. - alpha) * 32.).round() as i32;
        for (x, alpha) in [(30, 0.79), (50, 0.415), (70, 0.985)] {
            assert_gray(&image, x, 10, over(alpha), 3);
            assert_gray(&image, x, 49, over(alpha), 3);
        }
        assert_gray(&image, 50, 30, 32, 0);
        // Outside the corner.
        assert_gray(&image, 10, 10, 0, 0);
        assert_gray(&image, 89, 49, 0, 0);
    }

    #[test]
    fn a_line_glows_along_its_gradient_and_fades_around_it() {
        let image = draw(|| {
            div()
                .absolute()
                .left(px(20.))
                .top(px(30.))
                .w(px(60.))
                .h(px(1.))
                .glow(
                    px(10.),
                    linear_gradient_stops(90., stops([(0.8, 0.), (0.2, 1.)])),
                )
                .into_any_element()
        });
        let gray = |x: u32, y: u32| image.pixel(x, y)[0] as i32;
        // Along the line it follows the gradient.
        assert_gray(&image, 21, 30, 200, 4);
        assert_gray(&image, 50, 30, 128, 4);
        assert_gray(&image, 78, 30, 56, 4);
        // Around it, it fades to nothing at its radius, alike above and below.
        for (near, far) in [(30, 32), (32, 35), (35, 39)] {
            assert!(gray(30, near) > gray(30, far), "{near} {far}");
        }
        assert!((gray(30, 26) - gray(30, 34)).abs() <= 1);
        assert_gray(&image, 30, 42, 0, 0);
        assert_gray(&image, 30, 18, 0, 0);
        assert_gray(&image, 8, 30, 0, 0);
    }

    #[test]
    fn grain_is_fine_still_and_within_its_strength() {
        fn page() -> AnyElement {
            div()
                .size_full()
                .bg(Background::from(rgb(0x808080)).grain(0.04))
                .into_any_element()
        }
        let image = draw(page);
        let grays: Vec<i32> = image.0.chunks(4).map(|pixel| pixel[0] as i32).collect();
        let mean = grays.iter().sum::<i32>() as f32 / grays.len() as f32;
        assert!((mean - 128.).abs() < 1., "mean {mean}");
        assert!(grays.iter().all(|gray| (gray - 128).abs() <= 11));
        assert!(grays.iter().any(|gray| (gray - 128).abs() >= 8));
        assert!(draw(page) == image, "the grain moved");
    }

    #[test]
    fn a_bevel_lights_the_top_and_darkens_the_bottom() {
        let image = draw(|| {
            div()
                .absolute()
                .left(px(10.))
                .top(px(10.))
                .w(px(80.))
                .h(px(40.))
                .bg(rgb(0x404040))
                .bevel(white(0.2), hsla(0., 0., 0., 0.5))
                .into_any_element()
        });
        assert_gray(&image, 50, 10, 102, 1);
        assert_gray(&image, 50, 11, 64, 0);
        assert_gray(&image, 50, 48, 64, 0);
        assert_gray(&image, 50, 49, 32, 1);
        assert_gray(&image, 10, 30, 64, 0);
        assert_gray(&image, 50, 9, 0, 0);
    }
}
