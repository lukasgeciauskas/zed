use crate::a11y::A11yMirror;
use crate::display::WebDisplay;
use crate::dom_overlays::WebDomOverlays;
use crate::events::{
    ClickState, EventListenerHandle, TouchIds, WebEventListeners, is_mac_platform,
};
use crate::ime_mirror::ImeMirror;
use crate::platform::WebWindowLifecycle;
use crate::viewport::WebViewport;
use std::sync::Arc;
use std::{cell::Cell, cell::RefCell, rc::Rc};

use gpui::{
    AnyWindowHandle, Bounds, Capslock, Decorations, DevicePixels, DispatchEventResult,
    FrameRequestSource, GpuSpecs, Modifiers, MouseButton, Pixels, PlatformAtlas, PlatformDisplay,
    PlatformInput, PlatformInputHandler, PlatformWindow, Point, PromptButton, PromptLevel,
    RequestFrameOptions, ResizeEdge, Scene, Size, TextInputConfiguration, TextInputStateChange,
    WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowControls,
    WindowDecorations, WindowInsets, WindowParams, WindowVisibility, px,
};
use gpui_wgpu::{WgpuContext, WgpuRenderer, WgpuSurfaceConfig, wgpu};
use wasm_bindgen::prelude::*;

#[derive(Default)]
pub(crate) struct WebWindowCallbacks {
    pub(crate) request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    pub(crate) input: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    pub(crate) active_status_change: Option<Box<dyn FnMut(bool)>>,
    pub(crate) visibility_change: Option<Box<dyn FnMut(WindowVisibility)>>,
    pub(crate) hover_status_change: Option<Box<dyn FnMut(bool)>>,
    pub(crate) resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    pub(crate) visual_viewport_changed: Option<Box<dyn FnMut()>>,
    pub(crate) moved: Option<Box<dyn FnMut()>>,
    pub(crate) should_close: Option<Box<dyn FnMut() -> bool>>,
    pub(crate) close: Option<Box<dyn FnOnce()>>,
    pub(crate) appearance_changed: Option<Box<dyn FnMut()>>,
    pub(crate) hit_test_window_control: Option<Box<dyn FnMut() -> Option<WindowControlArea>>>,
}

pub(crate) struct WebWindowMutableState {
    pub(crate) renderer: WgpuRenderer,
    background_appearance: WindowBackgroundAppearance,
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) scale_factor: f32,
    pub(crate) max_texture_dimension: u32,
    pub(crate) title: String,
    pub(crate) input_handler: Option<PlatformInputHandler>,
    pub(crate) is_fullscreen: bool,
    pub(crate) is_active: bool,
    pub(crate) visibility: WindowVisibility,
    pub(crate) is_hovered: bool,
    pub(crate) mouse_position: Point<Pixels>,
    pub(crate) modifiers: Modifiers,
    pub(crate) capslock: Capslock,
}

pub(crate) struct WebWindowInner {
    pub(crate) browser_window: web_sys::Window,
    pub(crate) canvas: web_sys::HtmlCanvasElement,
    pub(crate) ime_mirror: ImeMirror,
    /// The accessibility tree as hidden ARIA DOM (Astryx patch R44).
    pub(crate) a11y: A11yMirror,
    /// The platform elements over the canvas (Astryx patches R45 and R46).
    pub(crate) overlays: Rc<WebDomOverlays>,
    /// Whether GPUI's focus is in a text field, as `text_input_state_changed` last said.
    pub(crate) text_input_focused: Cell<bool>,
    pub(crate) focus_sync_scheduled: Cell<bool>,
    pub(crate) viewport: RefCell<WebViewport>,
    pub(crate) has_device_pixel_support: bool,
    pub(crate) is_mac: bool,
    /// Astryx patch R79: how a wheel event in pixels can be a mouse wheel's notch: in
    /// Chromium and Firefox off macOS, each its own way (`crate::wheel_notch`).
    pub(crate) pixel_wheel_notches: crate::wheel_notch::PixelNotches,
    pub(crate) touch_input: bool,
    pub(crate) state: RefCell<WebWindowMutableState>,
    pub(crate) callbacks: RefCell<WebWindowCallbacks>,
    pub(crate) click_state: RefCell<ClickState>,
    pub(crate) touch_ids: RefCell<TouchIds>,
    /// Whether the app took the last right press or context menu key (Astryx patch R22).
    pub(crate) context_menu_claimed: Cell<bool>,
    pub(crate) pressed_button: Cell<Option<MouseButton>>,
    /// Files are being dragged over the canvas (Astryx patch R8).
    pub(crate) file_drag: Cell<bool>,
    pub(crate) last_physical_size: Cell<(u32, u32)>,
    pub(crate) notify_scale: Cell<bool>,
    pub(crate) is_composing: Cell<bool>,
    /// Set while the hidden input is refocused to show or hide the keyboard.
    /// That is a keyboard-visibility hint, not a real activity change;
    /// letting the focus/blur listeners report it would re-enter GPUI
    /// synchronously from inside an input dispatch, and a `RefCell`
    /// double-borrow panic on wasm never unwinds, wedging the app.
    pub(crate) suppress_focus_status_events: Cell<bool>,
    /// The visual viewport height when the current pointer gesture began.
    /// A mid-gesture change means the software keyboard opened or closed and
    /// reflowed the layout, so the release position no longer refers to what
    /// the user aimed at.
    pub(crate) gesture_start_visual_viewport_height: Cell<f64>,
    /// A touch that may still resolve into a tap: its pointer id and starting
    /// position, cleared once it travels beyond touch slop. Virtual keyboard
    /// and IME focus may only change when a touch release completes a tap;
    /// pans must leave them untouched, or scrolling over editable content
    /// flickers the keyboard and drags the caret around.
    pub(crate) touch_tap_candidate: Cell<Option<(i32, Point<Pixels>)>>,
    mql_handle: RefCell<Option<MqlHandle>>,
    pending_physical_size: Cell<Option<(u32, u32)>>,
    raf_id: Cell<Option<i32>>,
    raf_function: RefCell<Option<js_sys::Function>>,
}

pub struct WebWindow {
    inner: Rc<WebWindowInner>,
    display: Rc<dyn PlatformDisplay>,
    lifecycle: Rc<Cell<WebWindowLifecycle>>,
    active_window: Rc<RefCell<Option<AnyWindowHandle>>>,
    _raf_closure: Closure<dyn FnMut()>,
    _resize_observer: Option<web_sys::ResizeObserver>,
    _resize_observer_closure: Closure<dyn FnMut(js_sys::Array)>,
    _safe_area_observer: Option<web_sys::ResizeObserver>,
    _safe_area_observer_closure: Closure<dyn FnMut(js_sys::Array)>,
    _event_listeners: WebEventListeners,
}

impl WebWindow {
    pub(crate) fn prepare_canvas(
        browser_window: &web_sys::Window,
    ) -> anyhow::Result<web_sys::HtmlCanvasElement> {
        let document = browser_window
            .document()
            .ok_or_else(|| anyhow::anyhow!("No `document` found on window"))?;
        let canvas: web_sys::HtmlCanvasElement = document
            .create_element("canvas")
            .map_err(|error| anyhow::anyhow!("Failed to create canvas element: {error:?}"))?
            .dyn_into()
            .map_err(|error| anyhow::anyhow!("Created element is not a canvas: {error:?}"))?;
        canvas.set_tab_index(-1);

        // Astryx patch R56: two fingers are the app's, or zoom the page where the app asked
        // for that, in which case the page's viewport must be allowed to scale.
        let touch_zoom = crate::touch_zoom();
        if touch_zoom == crate::TouchZoom::Page
            && let Ok(Some(meta)) = document.query_selector("meta[name=viewport]")
        {
            let content = meta.get_attribute("content").unwrap_or_default();
            meta.set_attribute("content", &crate::touch_zoom::scalable_viewport(&content))
                .ok();
        }
        let style = canvas.style();
        for (property, value) in [
            ("width", "100%"),
            ("height", "100%"),
            ("display", "block"),
            ("outline", "none"),
            ("touch-action", touch_zoom.touch_action()),
            ("-webkit-touch-callout", "none"),
            ("user-select", "none"),
            ("-webkit-user-select", "none"),
        ] {
            style.set_property(property, value).map_err(|error| {
                anyhow::anyhow!("Failed to set canvas {property} style: {error:?}")
            })?;
        }

        let body = document
            .body()
            .ok_or_else(|| anyhow::anyhow!("No `body` found on document"))?;
        body.append_child(&canvas)
            .map_err(|error| anyhow::anyhow!("Failed to append canvas to body: {error:?}"))?;
        Ok(canvas)
    }

    pub(crate) fn new(
        _handle: AnyWindowHandle,
        _params: WindowParams,
        context: &WgpuContext,
        canvas: web_sys::HtmlCanvasElement,
        surface: wgpu::Surface<'static>,
        browser_window: web_sys::Window,
        lifecycle: Rc<Cell<WebWindowLifecycle>>,
        active_window: Rc<RefCell<Option<AnyWindowHandle>>>,
    ) -> anyhow::Result<Self> {
        let document = browser_window
            .document()
            .ok_or_else(|| anyhow::anyhow!("No `document` found on window"))?;
        let body = document
            .body()
            .ok_or_else(|| anyhow::anyhow!("No `body` found on document"))?;
        let dpr = browser_window.device_pixel_ratio() as f32;
        let max_texture_dimension = context.device.limits().max_texture_dimension_2d;
        let has_device_pixel_support = check_device_pixel_support();
        let renderer_config = WgpuSurfaceConfig {
            size: Size {
                width: DevicePixels(0),
                height: DevicePixels(0),
            },
            transparent: false,
            preferred_present_mode: None,
        };
        let renderer = WgpuRenderer::new_from_surface(context, surface, renderer_config)?;

        let touch_input = browser_window
            .match_media("(pointer: coarse)")
            .ok()
            .flatten()
            .is_some_and(|query| query.matches());
        let ime_mirror = ImeMirror::new(&document, &body, touch_input)?;
        // Astryx patches R44 to R46: the layers over the canvas and their style sheet.
        let style_sheet = document
            .create_element("style")
            .map_err(|error| anyhow::anyhow!("Failed to create a style sheet: {error:?}"))?;
        style_sheet.set_text_content(Some(crate::overlay_map::STYLE_SHEET));
        body.append_child(&style_sheet)
            .map_err(|error| anyhow::anyhow!("Failed to append a style sheet: {error:?}"))?;
        let a11y = A11yMirror::new(&document, &body)?;
        let overlays = WebDomOverlays::new(&document, &body)?;
        let mut viewport = WebViewport::new(&document)?;
        viewport.update(&browser_window, &canvas)?;

        let display: Rc<dyn PlatformDisplay> = Rc::new(WebDisplay::new(browser_window.clone()));

        let initial_bounds = Bounds {
            origin: Point::default(),
            size: Size::default(),
        };

        let mutable_state = WebWindowMutableState {
            renderer,
            background_appearance: WindowBackgroundAppearance::Opaque,
            bounds: initial_bounds,
            scale_factor: dpr,
            max_texture_dimension,
            title: String::new(),
            input_handler: None,
            is_fullscreen: false,
            is_active: document_is_active(&browser_window),
            visibility: document_visibility(&browser_window),
            is_hovered: false,
            mouse_position: Point::default(),
            modifiers: Modifiers::default(),
            capslock: Capslock::default(),
        };

        let is_mac = is_mac_platform(&browser_window);
        // Chromium alone has `navigator.userAgentData`, Firefox alone `window.mozInnerScreenX`.
        let has = |target: &JsValue, name: &str| {
            js_sys::Reflect::has(target, &JsValue::from_str(name)).unwrap_or(false)
        };
        let pixel_wheel_notches = crate::wheel_notch::PixelNotches::of_browser(
            is_mac,
            has(&browser_window.navigator(), "userAgentData"),
            has(&browser_window, "mozInnerScreenX"),
        );

        let inner = Rc::new(WebWindowInner {
            browser_window,
            canvas,
            ime_mirror,
            a11y,
            overlays,
            text_input_focused: Cell::new(false),
            focus_sync_scheduled: Cell::new(false),
            viewport: RefCell::new(viewport),
            has_device_pixel_support,
            is_mac,
            pixel_wheel_notches,
            touch_input,
            state: RefCell::new(mutable_state),
            callbacks: RefCell::new(WebWindowCallbacks::default()),
            click_state: RefCell::new(ClickState::default()),
            touch_ids: RefCell::new(TouchIds::default()),
            context_menu_claimed: Cell::new(false),
            pressed_button: Cell::new(None),
            file_drag: Cell::new(false),
            last_physical_size: Cell::new((0, 0)),
            notify_scale: Cell::new(false),
            is_composing: Cell::new(false),
            suppress_focus_status_events: Cell::new(false),
            gesture_start_visual_viewport_height: Cell::new(0.0),
            touch_tap_candidate: Cell::new(None),
            mql_handle: RefCell::new(None),
            pending_physical_size: Cell::new(None),
            raf_id: Cell::new(None),
            raf_function: RefCell::new(None),
        });

        inner.place_overlay_roots();
        let raf_closure = inner.create_raf_closure();
        inner.wake_frame_loop();

        let resize_observer_closure = Self::create_resize_observer_closure(Rc::clone(&inner));
        let resize_observer =
            web_sys::ResizeObserver::new(resize_observer_closure.as_ref().unchecked_ref()).ok();

        if let Some(ref observer) = resize_observer {
            inner.observe_canvas(observer);
            inner.watch_dpr_changes(observer);
        }

        let event_listeners = inner.register_event_listeners();
        let safe_area_observer_closure = Closure::wrap(Box::new({
            let inner = Rc::downgrade(&inner);
            move |_: js_sys::Array| {
                if let Some(inner) = inner.upgrade() {
                    inner.notify_viewport_changed();
                }
            }
        }) as Box<dyn FnMut(js_sys::Array)>);
        let safe_area_observer =
            match web_sys::ResizeObserver::new(safe_area_observer_closure.as_ref().unchecked_ref())
            {
                Ok(observer) => {
                    inner.viewport.borrow().observe_safe_area(&observer);
                    Some(observer)
                }
                Err(error) => {
                    log::warn!("Failed to observe safe area: {error:?}");
                    None
                }
            };

        Ok(Self {
            inner,
            display,
            lifecycle,
            active_window,
            _raf_closure: raf_closure,
            _resize_observer: resize_observer,
            _resize_observer_closure: resize_observer_closure,
            _event_listeners: event_listeners,
            _safe_area_observer: safe_area_observer,
            _safe_area_observer_closure: safe_area_observer_closure,
        })
    }

    fn create_resize_observer_closure(
        inner: Rc<WebWindowInner>,
    ) -> Closure<dyn FnMut(js_sys::Array)> {
        Closure::new(move |entries: js_sys::Array| {
            let entry: web_sys::ResizeObserverEntry = match entries.get(0).dyn_into().ok() {
                Some(entry) => entry,
                None => return,
            };

            let dpr = inner.browser_window.device_pixel_ratio();
            let dpr_f32 = dpr as f32;

            let (physical_width, physical_height, logical_width, logical_height) =
                if inner.has_device_pixel_support {
                    let size: web_sys::ResizeObserverSize = entry
                        .device_pixel_content_box_size()
                        .get(0)
                        .unchecked_into();
                    // Astryx patch R81: Chrome's device emulation reports this box in CSS
                    // pixels; the content rect times the ratio is the size then.
                    let rect = entry.content_rect();
                    let (pw, ph) = crate::canvas_size::device_pixel_size(
                        (size.inline_size() as u32, size.block_size() as u32),
                        (rect.width(), rect.height()),
                        dpr,
                    );
                    let lw = pw as f64 / dpr;
                    let lh = ph as f64 / dpr;
                    (pw, ph, lw as f32, lh as f32)
                } else {
                    // Safari fallback: use contentRect (always CSS px).
                    let rect = entry.content_rect();
                    let lw = rect.width() as f32;
                    let lh = rect.height() as f32;
                    let pw = (lw as f64 * dpr).round() as u32;
                    let ph = (lh as f64 * dpr).round() as u32;
                    (pw, ph, lw, lh)
                };

            let scale_changed = inner.notify_scale.replace(false);
            let prev = inner.last_physical_size.get();
            let size_changed = prev != (physical_width, physical_height);

            if !scale_changed && !size_changed {
                return;
            }
            inner.place_overlay_roots();
            inner
                .last_physical_size
                .set((physical_width, physical_height));

            // Skip rendering to a zero-size canvas (e.g. display:none).
            if physical_width == 0 || physical_height == 0 {
                {
                    let mut s = inner.state.borrow_mut();
                    s.bounds.size = Size::default();
                    s.scale_factor = dpr_f32;
                }
                // Still fire the callback so GPUI knows the window is gone.
                inner.with_callback(
                    |callbacks| &mut callbacks.resize,
                    |callback| callback(Size::default(), dpr_f32),
                );
                return;
            }

            let max_texture_dimension = inner.state.borrow().max_texture_dimension;
            let clamped_width = physical_width.min(max_texture_dimension);
            let clamped_height = physical_height.min(max_texture_dimension);

            // Recompute the logical size from the clamped physical size so
            // that scale_factor still maps GPUI's logical bounds exactly onto
            // the surface; otherwise clamping would silently distort the
            // effective scale.
            let (logical_width, logical_height) =
                if (clamped_width, clamped_height) != (physical_width, physical_height) {
                    (
                        (clamped_width as f64 / dpr) as f32,
                        (clamped_height as f64 / dpr) as f32,
                    )
                } else {
                    (logical_width, logical_height)
                };

            inner
                .pending_physical_size
                .set(Some((clamped_width, clamped_height)));

            {
                let mut s = inner.state.borrow_mut();
                s.bounds.size = Size {
                    width: px(logical_width),
                    height: px(logical_height),
                };
                s.scale_factor = dpr_f32;
            }

            let new_size = Size {
                width: px(logical_width),
                height: px(logical_height),
            };

            inner.with_callback(
                |callbacks| &mut callbacks.resize,
                |callback| callback(new_size, dpr_f32),
            );

            // ResizeObserver runs after layout but before the browser paints.
            // Render synchronously here so the newly resized CSS canvas is
            // never presented with its previous backing image stretched into
            // the new viewport dimensions.
            inner.with_callback(
                |callbacks| &mut callbacks.request_frame,
                |callback| {
                    callback(RequestFrameOptions {
                        require_presentation: true,
                        force_render: true,
                        signal_at: None,
                        signal_source: FrameRequestSource::NativeCallback,
                    })
                },
            );
        })
    }
}

impl WebWindowInner {
    fn sample_viewport(&self) -> bool {
        match self
            .viewport
            .borrow_mut()
            .update(&self.browser_window, &self.canvas)
        {
            Ok(changed) => {
                if changed {
                    self.place_overlay_roots();
                }
                changed
            }
            Err(error) => {
                log::warn!("Failed to update browser viewport: {error:#}");
                false
            }
        }
    }

    /// Lays the accessibility mirror (R44) and the platform elements' layer (R45, R46)
    /// over the canvas, wherever the page has it.
    pub(crate) fn place_overlay_roots(&self) {
        let rect = self.canvas.get_bounding_client_rect();
        for root in [self.a11y.root(), self.overlays.root()] {
            let style = root.style();
            for (property, value) in [
                ("left", rect.left()),
                ("top", rect.top()),
                ("width", rect.width()),
                ("height", rect.height()),
            ] {
                style.set_property(property, &format!("{value}px")).ok();
            }
        }
    }

    pub(crate) fn notify_viewport_changed(&self) {
        self.with_callback(
            |callbacks| &mut callbacks.visual_viewport_changed,
            |callback| callback(),
        );
    }

    pub(crate) fn refresh_active_status(&self) {
        let active = document_is_active(&self.browser_window);
        if std::mem::replace(&mut self.state.borrow_mut().is_active, active) != active {
            self.with_callback(
                |callbacks| &mut callbacks.active_status_change,
                |callback| callback(active),
            );
        }
    }

    /// Invokes a registered callback with take/call/restore semantics.
    ///
    /// The callback is removed from the slot for the duration of the call, so
    /// the `RefCell` is not borrowed while user code runs: a callback that
    /// re-enters the platform window (dispatching input, registering
    /// handlers) would otherwise panic with a `BorrowMutError`. A re-entrant
    /// invocation of the same callback finds the slot empty and is a no-op.
    pub(crate) fn with_callback<C, R>(
        &self,
        select: impl Fn(&mut WebWindowCallbacks) -> &mut Option<C>,
        invoke: impl FnOnce(&mut C) -> R,
    ) -> Option<R> {
        let mut callback = select(&mut self.callbacks.borrow_mut()).take()?;
        let result = invoke(&mut callback);
        *select(&mut self.callbacks.borrow_mut()) = Some(callback);
        Some(result)
    }

    fn create_raf_closure(self: &Rc<Self>) -> Closure<dyn FnMut()> {
        let this = Rc::clone(self);
        let closure = Closure::new(move || {
            // The request that fired is no longer pending; clear it before
            // running the frame so wakeups issued while the frame executes
            // (e.g. views invalidated during draw) schedule the next request
            // instead of being swallowed.
            this.raf_id.set(None);
            this.with_callback(
                |callbacks| &mut callbacks.request_frame,
                |callback| {
                    callback(RequestFrameOptions {
                        require_presentation: false,
                        force_render: false,
                        signal_at: None,
                        signal_source: FrameRequestSource::NativeCallback,
                    })
                },
            );
        });

        let js_func: js_sys::Function =
            closure.as_ref().unchecked_ref::<js_sys::Function>().clone();
        *self.raf_function.borrow_mut() = Some(js_func);

        closure
    }

    pub(crate) fn wake_frame_loop(&self) {
        if self.raf_id.get().is_some() {
            return;
        }
        let raf_function = self.raf_function.borrow();
        if let Some(func) = raf_function.as_ref() {
            self.raf_id
                .set(self.browser_window.request_animation_frame(func).ok());
        }
    }

    fn observe_canvas(&self, observer: &web_sys::ResizeObserver) {
        observer.unobserve(&self.canvas);
        if self.has_device_pixel_support {
            let options = web_sys::ResizeObserverOptions::new();
            options.set_box(web_sys::ResizeObserverBoxOptions::DevicePixelContentBox);
            observer.observe_with_options(&self.canvas, &options);
        } else {
            observer.observe(&self.canvas);
        }
    }

    fn watch_dpr_changes(self: &Rc<Self>, observer: &web_sys::ResizeObserver) {
        let current_dpr = self.browser_window.device_pixel_ratio();
        let media_query =
            format!("(resolution: {current_dpr}dppx), (-webkit-device-pixel-ratio: {current_dpr})");
        let Some(mql) = self.browser_window.match_media(&media_query).ok().flatten() else {
            return;
        };

        let this = Rc::clone(self);
        let observer = observer.clone();

        let closure = Closure::<dyn FnMut(JsValue)>::new(move |_event: JsValue| {
            this.notify_scale.set(true);
            this.observe_canvas(&observer);
            this.watch_dpr_changes(&observer);
        });

        mql.add_event_listener_with_callback("change", closure.as_ref().unchecked_ref())
            .ok();

        *self.mql_handle.borrow_mut() = Some(MqlHandle {
            mql,
            _closure: closure,
        });
    }

    pub(crate) fn register_visibility_change(self: &Rc<Self>) -> Option<EventListenerHandle> {
        let document = self.browser_window.document()?;
        let this = Rc::clone(self);

        Some(EventListenerHandle::add(
            document.as_ref(),
            "visibilitychange",
            move |_event: JsValue| {
                let visibility = document_visibility(&this.browser_window);
                let visibility_changed = {
                    let mut state = this.state.borrow_mut();
                    std::mem::replace(&mut state.visibility, visibility) != visibility
                };
                this.refresh_active_status();
                if visibility_changed {
                    this.with_callback(
                        |callbacks| &mut callbacks.visibility_change,
                        |callback| callback(visibility),
                    );
                }
            },
        ))
    }

    /// Tracks `fullscreenchange` instead of toggling a local flag: the user
    /// can exit fullscreen with Esc, and `requestFullscreen` can be rejected,
    /// so the document is the only reliable source of truth.
    pub(crate) fn register_fullscreen_change(self: &Rc<Self>) -> Option<EventListenerHandle> {
        let document = self.browser_window.document()?;
        let this = Rc::clone(self);

        Some(EventListenerHandle::add(
            document.as_ref(),
            "fullscreenchange",
            move |_event: JsValue| {
                let is_fullscreen = this
                    .browser_window
                    .document()
                    .is_some_and(|document| document.fullscreen_element().is_some());
                this.state.borrow_mut().is_fullscreen = is_fullscreen;
            },
        ))
    }

    pub(crate) fn with_input_handler<R>(
        &self,
        f: impl FnOnce(&mut PlatformInputHandler) -> R,
    ) -> Option<R> {
        let mut handler = self.state.borrow_mut().input_handler.take()?;
        let result = f(&mut handler);
        self.state.borrow_mut().input_handler = Some(handler);
        Some(result)
    }

    pub(crate) fn register_appearance_change(self: &Rc<Self>) -> Option<EventListenerHandle> {
        let mql = self
            .browser_window
            .match_media("(prefers-color-scheme: dark)")
            .ok()??;

        let this = Rc::clone(self);
        Some(EventListenerHandle::add(
            mql.as_ref(),
            "change",
            move |_event: JsValue| {
                this.with_callback(
                    |callbacks| &mut callbacks.appearance_changed,
                    |callback| callback(),
                );
            },
        ))
    }
}

impl Drop for WebWindow {
    fn drop(&mut self) {
        // Cancel the pending requestAnimationFrame callback before
        // `_raf_closure` is freed, and disconnect the resize observer before
        // `_resize_observer_closure` is freed; a late invocation of either
        // would throw "closure invoked after being dropped".
        if let Some(raf_id) = self.inner.raf_id.take() {
            self.inner
                .browser_window
                .cancel_animation_frame(raf_id)
                .ok();
        }
        // A frame waker that outlives this window must not re-schedule the
        // freed closure; without a stored function, `wake_frame_loop` no-ops.
        self.inner.raf_function.borrow_mut().take();
        if let Some(ref observer) = self._resize_observer {
            observer.disconnect();
        }
        if let Some(observer) = &self._safe_area_observer {
            observer.disconnect();
        }

        // The DPR media-query closure captures an `Rc<WebWindowInner>` and is
        // stored inside the inner itself, forming a reference cycle; take it
        // out so the inner can actually be freed.
        self.inner.mql_handle.borrow_mut().take();

        let canvas: &web_sys::Element = self.inner.canvas.as_ref();
        canvas.remove();
        self.inner.ime_mirror.remove();
        self.inner.a11y.remove();
        self.inner.overlays.remove();
        self.active_window.borrow_mut().take();
        self.lifecycle.set(WebWindowLifecycle::Closed);
    }
}

fn current_appearance(browser_window: &web_sys::Window) -> WindowAppearance {
    let is_dark = browser_window
        .match_media("(prefers-color-scheme: dark)")
        .ok()
        .flatten()
        .map(|mql| mql.matches())
        .unwrap_or(false);

    if is_dark {
        WindowAppearance::Dark
    } else {
        WindowAppearance::Light
    }
}

/// The Page Visibility API: `hidden` when the tab is in the background or the
/// browser window is minimized. A missing document reads as visible.
fn document_visibility(browser_window: &web_sys::Window) -> WindowVisibility {
    let is_visible = browser_window
        .document()
        .and_then(|document| js_sys::Reflect::get(&document, &"visibilityState".into()).ok())
        .and_then(|value| value.as_string())
        .is_none_or(|state| state == "visible");

    if is_visible {
        WindowVisibility::Visible
    } else {
        WindowVisibility::Hidden
    }
}

fn document_is_active(browser_window: &web_sys::Window) -> bool {
    document_visibility(browser_window).is_visible()
        && browser_window
            .document()
            .and_then(|document| document.has_focus().ok())
            .unwrap_or(true)
}

struct MqlHandle {
    mql: web_sys::MediaQueryList,
    _closure: Closure<dyn FnMut(JsValue)>,
}

impl Drop for MqlHandle {
    fn drop(&mut self) {
        self.mql
            .remove_event_listener_with_callback("change", self._closure.as_ref().unchecked_ref())
            .ok();
    }
}

// Safari does not support `devicePixelContentBoxSize`, so detect whether it's available.
fn check_device_pixel_support() -> bool {
    let global: JsValue = js_sys::global().into();
    let Ok(constructor) = js_sys::Reflect::get(&global, &"ResizeObserverEntry".into()) else {
        return false;
    };
    let Ok(prototype) = js_sys::Reflect::get(&constructor, &"prototype".into()) else {
        return false;
    };
    let descriptor = js_sys::Object::get_own_property_descriptor(
        &prototype.unchecked_into::<js_sys::Object>(),
        &"devicePixelContentBoxSize".into(),
    );
    !descriptor.is_undefined()
}

impl raw_window_handle::HasWindowHandle for WebWindow {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let canvas_ref: &JsValue = self.inner.canvas.as_ref();
        let obj = std::ptr::NonNull::from(canvas_ref).cast::<std::ffi::c_void>();
        let handle = raw_window_handle::WebCanvasWindowHandle::new(obj);
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl raw_window_handle::HasDisplayHandle for WebWindow {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::web())
    }
}

impl PlatformWindow for WebWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.inner.state.borrow().bounds
    }

    fn is_maximized(&self) -> bool {
        false
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }

    fn content_size(&self) -> Size<Pixels> {
        self.inner.state.borrow().bounds.size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let style = self.inner.canvas.style();
        style
            .set_property("width", &format!("{}px", f32::from(size.width)))
            .ok();
        self.inner
            .viewport
            .borrow_mut()
            .set_canvas_height(&self.inner.canvas, &format!("{}px", f32::from(size.height)));
    }

    fn scale_factor(&self) -> f32 {
        self.inner.state.borrow().scale_factor
    }

    fn appearance(&self) -> WindowAppearance {
        current_appearance(&self.inner.browser_window)
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(self.display.clone())
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.inner.state.borrow().mouse_position
    }

    fn modifiers(&self) -> Modifiers {
        self.inner.state.borrow().modifiers
    }

    fn capslock(&self) -> Capslock {
        self.inner.state.borrow().capslock
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.inner.state.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.inner.state.borrow_mut().input_handler.take()
    }

    fn set_text_input_configuration(&mut self, configuration: TextInputConfiguration) {
        self.inner.ime_mirror.apply_configuration(&configuration);
    }

    fn show_soft_keyboard(&self) {
        self.inner.show_virtual_keyboard();
    }

    fn hide_soft_keyboard(&self) {
        if !self.inner.touch_input {
            return;
        }
        self.inner.set_virtual_keyboard_enabled(false);
        // Restart the browser input session without a software keyboard, but
        // keep receiving hardware keys that can move the caret back into an
        // editable region. GPUI focus, not this DOM element, owns their target.
        self.inner.suppress_focus_status_events.set(true);
        self.inner.ime_mirror.blur();
        self.inner.suppress_focus_status_events.set(false);
        // Chrome can coalesce a same-task blur/focus and leave the keyboard
        // visible. Restore the hardware-key receiver after this task instead.
        let callback = Closure::once_into_js({
            let inner = Rc::downgrade(&self.inner);
            move || {
                if let Some(inner) = inner.upgrade()
                    && !inner.ime_mirror.virtual_keyboard_enabled()
                    && inner.state.borrow().is_active
                    // Astryx patches R44 and R45: not from a mirrored element or a
                    // credential field's input that took the focus meanwhile.
                    && !inner.keyboard_focus_is_held()
                {
                    inner.suppress_focus_status_events.set(true);
                    inner.ime_mirror.focus();
                    inner.suppress_focus_status_events.set(false);
                }
            }
        });
        if let Err(error) = self
            .inner
            .browser_window
            .set_timeout_with_callback(callback.unchecked_ref())
        {
            log::warn!("failed to restore keyboard event receiver: {error:?}");
        }
    }

    fn visual_viewport_bounds(&self) -> Bounds<Pixels> {
        self.inner.viewport.borrow().visible_bounds
    }

    fn prepare_frame(&self) -> bool {
        self.inner.sample_viewport()
    }

    fn on_visual_viewport_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().visual_viewport_changed = Some(callback);
    }

    fn insets(&self) -> WindowInsets {
        self.inner.viewport.borrow().insets.clone()
    }

    fn text_input_state_changed(&self, change: TextInputStateChange) {
        // Astryx patches R44 and R45: the browser's focus follows a text field's (the
        // textarea's, or a credential field's input) once the frame is done.
        match change {
            TextInputStateChange::FocusGained => self.inner.text_input_focused.set(true),
            TextInputStateChange::FocusLost => self.inner.text_input_focused.set(false),
            TextInputStateChange::SelectionChanged | TextInputStateChange::ContentChanged => {}
        }
        if matches!(
            change,
            TextInputStateChange::FocusGained | TextInputStateChange::FocusLost
        ) {
            self.inner.schedule_focus_sync();
        }
        // React to editability transitions, not each frame: manually dismissing
        // the keyboard must remain effective until another editing gesture.
        // On desktop, the DOM input remains the keyboard event receiver even
        // when GPUI focuses a read-only surface. Blurring it would also disable
        // hardware shortcuts, unlike a native window.
        if self.inner.touch_input {
            match change {
                // A credential field's input has its own keyboard up (Astryx patch R45).
                TextInputStateChange::FocusGained
                    if self.inner.overlays.focused_input().is_some() => {}
                TextInputStateChange::FocusGained => self.inner.show_virtual_keyboard(),
                TextInputStateChange::FocusLost => self.hide_soft_keyboard(),
                TextInputStateChange::SelectionChanged | TextInputStateChange::ContentChanged => {}
            }
            return;
        }
        match change {
            TextInputStateChange::FocusGained => {
                self.inner.ime_mirror.set_read_only(false);
                // A credential field's input takes its keys itself (Astryx patch R45).
                if !self.inner.ime_mirror.is_focused()
                    && self.inner.overlays.focused_input().is_none()
                {
                    self.inner.focus_ime_mirror();
                }
            }
            TextInputStateChange::FocusLost => {
                self.inner.ime_mirror.set_read_only(true);
            }
            TextInputStateChange::SelectionChanged | TextInputStateChange::ContentChanged => {}
        }
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        None
    }

    fn native_picker_supported(&self, _kind: gpui::NativePickerKind) -> bool {
        true
    }

    // Astryx patch R16: the browser's own picker, through a hidden
    // `<input type="date|time|datetime-local">` laid over the field and
    // opened with `showPicker()` (focus alone raises it on touch browsers).
    // A pick reports `change`; Escape, `cancel` or focus leaving it closes
    // it without a value.
    fn show_native_picker(
        &self,
        request: gpui::NativePickerRequest,
    ) -> Option<futures::channel::oneshot::Receiver<gpui::NativePickerOutcome>> {
        use gpui::{NativePickerKind, NativePickerOutcome};
        use wasm_bindgen::JsCast as _;

        let document = self.inner.browser_window.document()?;
        let input = document
            .create_element("input")
            .ok()?
            .dyn_into::<web_sys::HtmlInputElement>()
            .ok()?;
        input.set_type(match request.kind {
            NativePickerKind::Date => "date",
            NativePickerKind::Time => "time",
            NativePickerKind::DateTime => "datetime-local",
        });
        if request.seconds {
            input.set_step("1");
        }
        if let Some(value) = &request.value {
            input.set_value(value);
        }
        if let Some(min) = &request.min {
            input.set_min(min);
        }
        if let Some(max) = &request.max {
            input.set_max(max);
        }
        let rect = self.inner.canvas.get_bounding_client_rect();
        let anchor = request.anchor;
        let style = input.style();
        for (property, value) in [
            ("position", "fixed".to_string()),
            (
                "left",
                format!("{}px", rect.left() + f64::from(f32::from(anchor.origin.x))),
            ),
            (
                "top",
                format!("{}px", rect.top() + f64::from(f32::from(anchor.origin.y))),
            ),
            ("width", format!("{}px", f32::from(anchor.size.width))),
            ("height", format!("{}px", f32::from(anchor.size.height))),
            ("opacity", "0".to_string()),
            ("pointer-events", "none".to_string()),
            ("border", "0".to_string()),
            ("padding", "0".to_string()),
            ("margin", "0".to_string()),
        ] {
            style.set_property(property, &value).ok();
        }
        document.body()?.append_child(&input).ok()?;

        let (tx, rx) = futures::channel::oneshot::channel();
        let tx = Rc::new(RefCell::new(Some(tx)));
        let finish = {
            let (input, inner) = (input.clone(), self.inner.clone());
            Rc::new(move |outcome: NativePickerOutcome| {
                if let Some(tx) = tx.borrow_mut().take() {
                    input.remove();
                    inner.ime_mirror.focus();
                    tx.send(outcome).ok();
                }
            })
        };
        let on_change = {
            let (finish, input) = (finish.clone(), input.clone());
            Closure::<dyn FnMut()>::new(move || {
                let value = input.value();
                finish(if value.is_empty() {
                    NativePickerOutcome::Cleared
                } else {
                    NativePickerOutcome::Picked(value)
                });
            })
        };
        let on_close = {
            let finish = finish.clone();
            Closure::<dyn FnMut()>::new(move || finish(NativePickerOutcome::Dismissed))
        };
        let on_key = {
            Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
                move |event: web_sys::KeyboardEvent| {
                    if event.key() == "Escape" {
                        finish(NativePickerOutcome::Dismissed);
                    }
                },
            )
        };
        input
            .add_event_listener_with_callback("change", on_change.as_ref().unchecked_ref())
            .ok();
        for event in ["cancel", "blur"] {
            input
                .add_event_listener_with_callback(event, on_close.as_ref().unchecked_ref())
                .ok();
        }
        input
            .add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref())
            .ok();
        // The input owns its listeners: the first outcome removes it.
        on_change.forget();
        on_close.forget();
        on_key.forget();
        input.focus().ok();
        // `showPicker` throws without a user gesture; the focus above is
        // the fallback, and what raises the picker on touch browsers.
        input.show_picker().ok();
        Some(rx)
    }

    fn activate(&self) {
        self.inner.state.borrow_mut().is_active = true;
    }

    // Astryx patch R44: the accessibility tree as hidden ARIA DOM.
    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        let scale_factor = f64::from(self.inner.state.borrow().scale_factor);
        self.inner.a11y.init(callbacks, scale_factor);
    }

    fn a11y_tree_update(&self, tree_update: accesskit::TreeUpdate) {
        let scale_factor = f64::from(self.inner.state.borrow().scale_factor);
        self.inner.a11y.update(tree_update, scale_factor);
        let a11y = &self.inner.a11y;
        self.inner.overlays.describe_inputs(|id| a11y.node(id));
        self.inner.schedule_focus_sync();
    }

    // Astryx patches R45 and R46: credential fields and DOM hosts over the canvas.
    fn supports_dom_overlays(&self) -> bool {
        true
    }

    fn update_dom_overlays(&self, overlays: Vec<gpui::DomOverlay>) {
        self.inner.overlays.update(overlays);
        let (owners, stand_ins) = self.inner.overlays.a11y_owners();
        self.inner.a11y.set_overlays(owners, stand_ins);
        let a11y = &self.inner.a11y;
        self.inner.overlays.describe_inputs(|id| a11y.node(id));
        self.inner.schedule_focus_sync();
    }

    fn on_dom_overlay_event(&self, callback: Box<dyn FnMut(gpui::DomOverlayEvent)>) {
        self.inner.overlays.set_callback(callback);
    }

    fn is_active(&self) -> bool {
        self.inner.state.borrow().is_active
    }

    fn visibility(&self) -> WindowVisibility {
        self.inner.state.borrow().visibility
    }

    fn is_hovered(&self) -> bool {
        self.inner.state.borrow().is_hovered
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.inner.state.borrow().background_appearance
    }

    fn set_title(&mut self, title: &str) {
        self.inner.state.borrow_mut().title = title.to_owned();
        if let Some(document) = self.inner.browser_window.document() {
            document.set_title(title);
        }
    }

    fn set_background_appearance(&self, background: WindowBackgroundAppearance) {
        let mut state = self.inner.state.borrow_mut();
        state.background_appearance = background;
        state
            .renderer
            .update_transparency(background != WindowBackgroundAppearance::Opaque);
    }

    fn minimize(&self) {
        log::warn!("WebWindow::minimize is not supported in the browser");
    }

    fn zoom(&self) {
        log::warn!("WebWindow::zoom is not supported in the browser");
    }

    fn toggle_fullscreen(&self) {
        let Some(document) = self.inner.browser_window.document() else {
            return;
        };

        // `is_fullscreen` is updated by the `fullscreenchange` listener once
        // the transition actually happens (or not, if the request fails).
        if document.fullscreen_element().is_some() {
            document.exit_fullscreen();
        } else {
            let canvas: &web_sys::Element = self.inner.canvas.as_ref();
            canvas.request_fullscreen().ok();
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.inner.state.borrow().is_fullscreen
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        // Hold the inner window weakly: the waker is stored in the window's
        // invalidator, and `callbacks.request_frame` captures a clone of that
        // invalidator, so a strong reference here would form a cycle and leak
        // the window on close.
        let inner = Rc::downgrade(&self.inner);
        Some(Rc::new(move || {
            if let Some(inner) = inner.upgrade() {
                inner.wake_frame_loop();
            }
        }))
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.inner.callbacks.borrow_mut().request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.inner.callbacks.borrow_mut().input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner.callbacks.borrow_mut().active_status_change = Some(callback);
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.inner.callbacks.borrow_mut().visibility_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner.callbacks.borrow_mut().hover_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.inner.callbacks.borrow_mut().resize = Some(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().moved = Some(callback);
    }

    // The browser is the only display, and it never changes.
    fn on_display_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.callbacks.borrow_mut().should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.inner.callbacks.borrow_mut().close = Some(callback);
    }

    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.inner.callbacks.borrow_mut().hit_test_window_control = Some(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.callbacks.borrow_mut().appearance_changed = Some(callback);
    }

    fn draw(&self, scene: &Scene) {
        if let Some((width, height)) = self.inner.pending_physical_size.take() {
            if self.inner.canvas.width() != width || self.inner.canvas.height() != height {
                self.inner.canvas.set_width(width);
                self.inner.canvas.set_height(height);
            }

            let mut state = self.inner.state.borrow_mut();
            state.renderer.update_drawable_size(Size {
                width: DevicePixels(width as i32),
                height: DevicePixels(height as i32),
            });
            drop(state);
        }

        self.inner.state.borrow_mut().renderer.draw(scene);
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.inner.state.borrow().renderer.sprite_atlas().clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        self.inner
            .state
            .borrow()
            .renderer
            .supports_dual_source_blending()
    }

    /// Offscreen layers are drawn by the wgpu renderer (Astryx patch R3).
    fn supports_offscreen_layers(&self) -> bool {
        true
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.inner.state.borrow().renderer.gpu_specs()
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}

    fn request_decorations(&self, _decorations: WindowDecorations) {}

    fn show_window_menu(&self, _position: Point<Pixels>) {}

    fn start_window_move(&self) {}

    fn start_window_resize(&self, _edge: ResizeEdge) {}

    fn window_decorations(&self) -> Decorations {
        Decorations::Server
    }

    fn set_app_id(&mut self, _app_id: &str) {}

    fn window_controls(&self) -> WindowControls {
        WindowControls {
            fullscreen: true,
            maximize: false,
            minimize: false,
            window_menu: false,
        }
    }

    fn set_client_inset(&self, _inset: Pixels) {}
}
