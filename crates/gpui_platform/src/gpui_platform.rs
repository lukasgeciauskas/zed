//! Convenience crate that re-exports GPUI's platform traits and the
//! `current_platform` constructor so consumers don't need `#[cfg]` gating.

pub use gpui::Platform;

#[cfg(target_family = "wasm")]
pub use gpui_web::WebBackendPreference;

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
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        // Column 0 is a black stripe; at the cut edge's top it is blurred (darker than the
        // middle, as the clamped edge repeats the stripe), not left sharp by a corner that
        // isn't there.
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
