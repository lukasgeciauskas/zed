use crate::{
    Action, AnyView, AnyWindowHandle, App, AppCell, AppContext, AsyncApp, AvailableSpace,
    BackgroundExecutor, BorrowAppContext, Bounds, Capslock, ClipboardItem, ClipboardWriteError,
    CursorStyle, Decorations, DisplayId, DrawPhase, Drawable, Element, Empty, EntityId,
    EventEmitter, ForegroundExecutor, Global, InputEvent, Keystroke, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Platform, PlatformTextSystem, Point, Render, Result, SharedString, Size, SystemNotification,
    SystemNotificationResponse, Task, TestDispatcher, TestPlatform, TestScreenCaptureSource,
    TestWindow, TextSystem, VisualContext, Window, WindowBounds, WindowHandle, WindowOptions,
    WindowVisibility, app::GpuiMode, window::ElementArenaScope,
};
use anyhow::{anyhow, bail};
use futures::{Stream, StreamExt, channel::oneshot};

use std::{
    cell::RefCell, future::Future, ops::Deref, path::PathBuf, rc::Rc, sync::Arc, time::Duration,
};

pub(crate) fn test_window(app: &AppCell, window: AnyWindowHandle) -> TestWindow {
    app.borrow_mut()
        .windows
        .get_mut(window.id)
        .expect("window not found")
        .as_deref_mut()
        .expect("window is being updated")
        .platform_window
        .as_test()
        .expect("window is not a TestWindow")
        .clone()
}

/// A TestAppContext is provided to tests created with `#[gpui::test]`, it provides
/// an implementation of `Context` with additional methods that are useful in tests.
#[derive(Clone)]
pub struct TestAppContext {
    #[doc(hidden)]
    pub background_executor: BackgroundExecutor,
    #[doc(hidden)]
    pub foreground_executor: ForegroundExecutor,
    #[doc(hidden)]
    pub dispatcher: TestDispatcher,
    test_platform: Rc<TestPlatform>,
    text_system: Arc<TextSystem>,
    fn_name: Option<&'static str>,
    on_quit: Rc<RefCell<Vec<Box<dyn FnOnce() + 'static>>>>,
    #[doc(hidden)]
    pub app: Rc<AppCell>,
}

impl AppContext for TestAppContext {
    fn new<T: 'static>(&mut self, build_entity: impl FnOnce(&mut Context<T>) -> T) -> Entity<T> {
        let mut app = self.app.borrow_mut();
        app.new(build_entity)
    }

    fn reserve_entity<T: 'static>(&mut self) -> crate::Reservation<T> {
        let mut app = self.app.borrow_mut();
        app.reserve_entity()
    }

    fn insert_entity<T: 'static>(
        &mut self,
        reservation: crate::Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Entity<T> {
        let mut app = self.app.borrow_mut();
        app.insert_entity(reservation, build_entity)
    }

    fn update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        let mut app = self.app.borrow_mut();
        app.update_entity(handle, update)
    }

    fn as_mut<'a, T>(&'a mut self, _: &Entity<T>) -> super::GpuiBorrow<'a, T>
    where
        T: 'static,
    {
        panic!("Cannot use as_mut with a test app context. Try calling update() first")
    }

    fn read_entity<T, R>(&self, handle: &Entity<T>, read: impl FnOnce(&T, &App) -> R) -> R
    where
        T: 'static,
    {
        let app = self.app.borrow();
        app.read_entity(handle, read)
    }

    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        let mut lock = self.app.borrow_mut();
        lock.update_window(window, f)
    }

    fn with_window<R>(
        &mut self,
        entity_id: EntityId,
        f: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Option<R> {
        let mut lock = self.app.borrow_mut();
        lock.with_window(entity_id, f)
    }

    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        let app = self.app.borrow();
        app.read_window(window, read)
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.background_executor.spawn(future)
    }

    fn read_global<G, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> R
    where
        G: Global,
    {
        let app = self.app.borrow();
        app.read_global(callback)
    }
}

impl TestAppContext {
    /// Sets the runtime identity used by this test's application.
    pub fn set_platform_info(&mut self, platform_info: crate::PlatformInfo) {
        self.test_platform.platform_info.set(platform_info);
    }

    /// Creates a new `TestAppContext`. Usually you can rely on `#[gpui::test]` to do this for you.
    pub fn build(dispatcher: TestDispatcher, fn_name: Option<&'static str>) -> Self {
        let arc_dispatcher = Arc::new(dispatcher.clone());
        let background_executor = BackgroundExecutor::new(arc_dispatcher.clone());
        let foreground_executor = ForegroundExecutor::new(arc_dispatcher);
        let platform = TestPlatform::new(background_executor.clone(), foreground_executor.clone());
        Self::build_with_platform(
            dispatcher,
            fn_name,
            background_executor,
            foreground_executor,
            platform,
        )
    }

    /// Creates a test context backed by the provided platform text system.
    pub fn build_with_text_system(
        dispatcher: TestDispatcher,
        fn_name: Option<&'static str>,
        platform_text_system: Arc<dyn PlatformTextSystem>,
    ) -> Self {
        let arc_dispatcher = Arc::new(dispatcher.clone());
        let background_executor = BackgroundExecutor::new(arc_dispatcher.clone());
        let foreground_executor = ForegroundExecutor::new(arc_dispatcher);
        let platform = TestPlatform::with_text_system(
            background_executor.clone(),
            foreground_executor.clone(),
            platform_text_system,
        );
        Self::build_with_platform(
            dispatcher,
            fn_name,
            background_executor,
            foreground_executor,
            platform,
        )
    }

    fn build_with_platform(
        dispatcher: TestDispatcher,
        fn_name: Option<&'static str>,
        background_executor: BackgroundExecutor,
        foreground_executor: ForegroundExecutor,
        platform: Rc<TestPlatform>,
    ) -> Self {
        let asset_source = Arc::new(());
        let http_client = http_client::FakeHttpClient::with_404_response();
        let text_system = Arc::new(TextSystem::new(platform.text_system()));

        let app = App::new_app(platform.clone(), asset_source, http_client);
        app.borrow_mut().mode = GpuiMode::test();

        Self {
            app,
            background_executor,
            foreground_executor,
            dispatcher,
            test_platform: platform,
            text_system,
            fn_name,
            on_quit: Rc::new(RefCell::new(Vec::default())),
        }
    }

    /// Disables accessibility for subsequently created test windows.
    pub fn disable_accessibility(&mut self) {
        self.update(|cx| cx.accessibility_force_disabled = true);
    }

    /// Skip all drawing operations for the duration of this test.
    pub fn skip_drawing(&mut self) {
        self.app.borrow_mut().mode = GpuiMode::Test { skip_drawing: true };
    }

    /// Create a single TestAppContext, for non-multi-client tests
    pub fn single() -> Self {
        let dispatcher = TestDispatcher::new(0);
        Self::build(dispatcher, None)
    }

    /// The name of the test function that created this `TestAppContext`
    pub fn test_function_name(&self) -> Option<&'static str> {
        self.fn_name
    }

    /// Checks whether there have been any new path prompts received by the platform.
    pub fn did_prompt_for_new_path(&self) -> bool {
        self.test_platform.did_prompt_for_new_path()
    }

    /// Returns the number of active idle sleep prevention tokens.
    pub fn active_idle_sleep_preventions(&self) -> usize {
        self.test_platform.active_idle_sleep_preventions()
    }

    /// Sets the delay for subsequent idle sleep prevention acquisitions.
    pub fn set_idle_sleep_prevention_delay(&self, delay: Duration) {
        self.test_platform.set_idle_sleep_prevention_delay(delay);
    }

    /// Makes subsequent idle sleep prevention acquisitions fail or succeed.
    pub fn set_idle_sleep_prevention_fails(&self, fails: bool) {
        self.test_platform.set_idle_sleep_prevention_fails(fails);
    }

    /// Makes subsequent clipboard writes fail with `error`, or succeed again with `None`
    /// (Astryx patch R40). A failing write leaves the clipboard as it was, and
    /// `App::write_to_clipboard_async` resolves with the error, as a browser's rejected
    /// `navigator.clipboard.writeText` does.
    pub fn set_clipboard_write_error(&self, error: Option<ClipboardWriteError>) {
        self.test_platform.set_clipboard_write_error(error);
    }

    /// The cursor style the app last asked the platform for (Astryx patch R39), as the pointer
    /// over a hovered window shows it: `CursorStyle::None` while it is hidden.
    pub fn cursor_style(&self) -> CursorStyle {
        self.test_platform.cursor_style()
    }

    /// returns a new `TestAppContext` re-using the same executors to interleave tasks.
    pub fn new_app(&self) -> TestAppContext {
        Self::build(self.dispatcher.clone(), self.fn_name)
    }

    /// Called by the test helper to end the test.
    /// public so the macro can call it.
    pub fn quit(&self) {
        self.on_quit.borrow_mut().drain(..).for_each(|f| f());
        self.app.borrow_mut().shutdown();
    }

    /// Register cleanup to run when the test ends.
    pub fn on_quit(&mut self, f: impl FnOnce() + 'static) {
        self.on_quit.borrow_mut().push(Box::new(f));
    }

    /// Schedules all windows to be redrawn on the next effect cycle.
    pub fn refresh(&mut self) -> Result<()> {
        let mut app = self.app.borrow_mut();
        app.refresh_windows();
        Ok(())
    }

    /// Returns an executor (for running tasks in the background)
    pub fn executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    /// Returns an executor (for running tasks on the main thread)
    pub fn foreground_executor(&self) -> &ForegroundExecutor {
        &self.foreground_executor
    }

    /// Gives you an `&mut App` for the duration of the closure
    pub fn update<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        let mut cx = self.app.borrow_mut();
        cx.update(f)
    }

    /// Gives you an `&App` for the duration of the closure
    pub fn read<R>(&self, f: impl FnOnce(&App) -> R) -> R {
        let cx = self.app.borrow();
        f(&cx)
    }

    /// Adds a new window. The Window will always be backed by a `TestWindow` which
    /// can be retrieved with `self.test_window(handle)`
    pub fn add_window<F, V>(&mut self, build_window: F) -> WindowHandle<V>
    where
        F: FnOnce(&mut Window, &mut Context<V>) -> V,
        V: 'static + Render,
    {
        let mut cx = self.app.borrow_mut();

        // Some tests rely on the window size matching the bounds of the test display
        let bounds = Bounds::maximized(None, &cx);
        cx.open_window_sync(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| build_window(window, cx)),
        )
        .unwrap()
    }

    /// Opens a new window with a specific size.
    ///
    /// Unlike `add_window` which uses maximized bounds, this allows controlling
    /// the window dimensions, which is important for layout-sensitive tests.
    pub fn open_window<F, V>(
        &mut self,
        window_size: Size<Pixels>,
        build_window: F,
    ) -> WindowHandle<V>
    where
        F: FnOnce(&mut Window, &mut Context<V>) -> V,
        V: 'static + Render,
    {
        let mut cx = self.app.borrow_mut();
        cx.open_window_sync(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::default(),
                    size: window_size,
                })),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| build_window(window, cx)),
        )
        .unwrap()
    }

    /// Adds a new window with no content.
    pub fn add_empty_window(&mut self) -> &mut VisualTestContext {
        let mut cx = self.app.borrow_mut();
        let bounds = Bounds::maximized(None, &cx);
        let window = cx
            .open_window_sync(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Empty),
            )
            .unwrap();
        drop(cx);
        let cx = VisualTestContext::from_window(*window.deref(), self).into_mut();
        cx.run_until_parked();
        cx
    }

    /// Adds a new window, and returns its root view and a `VisualTestContext` which can be used
    /// as a `Window` and `App` for the rest of the test. Typically you would shadow this context with
    /// the returned one. `let (view, cx) = cx.add_window_view(...);`
    pub fn add_window_view<F, V>(
        &mut self,
        build_root_view: F,
    ) -> (Entity<V>, &mut VisualTestContext)
    where
        F: FnOnce(&mut Window, &mut Context<V>) -> V,
        V: 'static + Render,
    {
        let mut cx = self.app.borrow_mut();
        let bounds = Bounds::maximized(None, &cx);
        let window = cx
            .open_window_sync(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| build_root_view(window, cx)),
            )
            .unwrap();
        drop(cx);
        let view = window.root(self).unwrap();
        let cx = VisualTestContext::from_window(*window.deref(), self).into_mut();
        cx.run_until_parked();

        // it might be nice to try and cleanup these at the end of each test.
        (view, cx)
    }

    /// returns the TextSystem
    pub fn text_system(&self) -> &Arc<TextSystem> {
        &self.text_system
    }

    /// Simulates writing to the platform clipboard
    pub fn write_to_clipboard(&self, item: ClipboardItem) {
        self.test_platform.write_to_clipboard(item)
    }

    /// Simulates reading from the platform clipboard.
    /// This will return the most recent value from `write_to_clipboard`.
    pub fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.test_platform.read_from_clipboard()
    }

    /// Simulates choosing a File in the platform's "Open" dialog.
    pub fn simulate_new_path_selection(
        &self,
        select_path: impl FnOnce(&std::path::Path) -> Option<std::path::PathBuf>,
    ) {
        self.test_platform.simulate_new_path_selection(select_path);
    }

    /// Simulates responding to a `prompt_for_paths` ("Open") dialog.
    pub fn simulate_path_prompt_response(
        &self,
        select_paths: impl FnOnce(&crate::PathPromptOptions) -> Option<Vec<std::path::PathBuf>>,
    ) {
        self.test_platform
            .simulate_path_prompt_response(select_paths);
    }

    /// Returns true if there's a path selection dialog pending.
    pub fn did_prompt_for_paths(&self) -> bool {
        self.test_platform.did_prompt_for_paths()
    }

    /// Simulates clicking a button in an platform-level alert dialog.
    #[track_caller]
    pub fn simulate_prompt_answer(&self, button: &str) {
        self.test_platform.simulate_prompt_answer(button);
    }

    /// Lets this app's windows open native date and time pickers, which a
    /// test then answers with [`Self::simulate_native_picker`] (Astryx patch
    /// R16). Off by default: a component then falls back to its own picker.
    pub fn set_native_pickers_supported(&self, supported: bool) {
        self.test_platform.set_native_pickers_supported(supported);
    }

    /// Whether this app's windows draw offscreen layers (Astryx patch R3).
    /// On by default; off, they paint layers' subtrees directly, as a
    /// renderer without layers (Metal) does.
    pub fn set_offscreen_layers_supported(&self, supported: bool) {
        self.test_platform.set_offscreen_layers_supported(supported);
    }

    /// The native picker a window opened and nothing has answered yet.
    pub fn native_picker_request(&self) -> Option<crate::NativePickerRequest> {
        self.test_platform.native_picker_request()
    }

    /// Answers the open native picker.
    pub fn simulate_native_picker(&self, outcome: crate::NativePickerOutcome) {
        self.test_platform.simulate_native_picker(outcome);
    }

    /// Returns true if there's an alert dialog open.
    pub fn has_pending_prompt(&self) -> bool {
        self.test_platform.has_pending_prompt()
    }

    /// Returns true if there's an alert dialog open.
    pub fn pending_prompt(&self) -> Option<(String, String)> {
        self.test_platform.pending_prompt()
    }

    /// All the urls that have been opened with cx.open_url() during this test.
    pub fn opened_url(&self) -> Option<String> {
        self.test_platform.opened_url.borrow().clone()
    }

    /// The path that was opened with cx.open_with_system() during this test.
    pub fn opened_path(&self) -> Option<PathBuf> {
        self.test_platform.opened_path.borrow().clone()
    }

    /// Returns the application identity configured during this test.
    pub fn app_identity(&self) -> Option<(SharedString, SharedString)> {
        self.test_platform.app_identity()
    }

    /// Returns all system notifications shown during this test, in order.
    pub fn shown_system_notifications(&self) -> Vec<SystemNotification> {
        self.test_platform.shown_system_notifications()
    }

    /// Returns the system notifications currently delivered by the test platform.
    pub fn delivered_system_notifications(&self) -> Vec<SystemNotification> {
        self.test_platform.delivered_system_notifications()
    }

    /// Returns the tags of all system notifications dismissed during this test, in order.
    pub fn dismissed_system_notifications(&self) -> Vec<SharedString> {
        self.test_platform.dismissed_system_notifications()
    }

    /// Simulates the user activating a system notification.
    pub fn simulate_system_notification_response(&self, response: SystemNotificationResponse) {
        self.test_platform
            .simulate_system_notification_response(response);
    }

    /// Sets what the platform answers when the app asks for permission to show notifications
    /// (Astryx patch R48); it grants it unless a test says otherwise.
    pub fn set_notification_permission(&self, permission: crate::NotificationPermission) {
        self.test_platform.set_notification_permission(permission);
    }

    /// How many times the app asked for permission to show notifications (Astryx patch R48).
    pub fn notification_permission_requests(&self) -> usize {
        self.test_platform.notification_permission_requests()
    }

    /// How many times the app asked the platform to quit ([`App::quit`], or its last window
    /// closing under [`crate::QuitMode::LastWindowClosed`]).
    pub fn quit_requests(&self) -> usize {
        self.test_platform.quit_requests()
    }

    /// Turns the test platform's system tray on (the default) or off (Astryx patch R47).
    pub fn set_tray_supported(&self, supported: bool) {
        self.test_platform.set_tray_supported(supported);
    }

    /// The tray icon the platform shows, if any (Astryx patch R47).
    pub fn tray_icon(&self) -> Option<crate::TrayIcon> {
        self.test_platform.tray_icon()
    }

    /// Every tray icon the platform was given, in order, with `None` for a removal (Astryx
    /// patch R47).
    pub fn tray_icon_history(&self) -> Vec<Option<crate::TrayIcon>> {
        self.test_platform.tray_icon_history()
    }

    /// Simulates a click on the tray icon or a choice from its menu (Astryx patch R47).
    pub fn simulate_tray_event(&self, event: crate::TrayEvent) {
        self.test_platform.simulate_tray_event(event);
    }

    /// Simulates the user resizing the window to the new size.
    pub fn simulate_window_resize(&self, window_handle: AnyWindowHandle, size: Size<Pixels>) {
        self.test_window(window_handle).simulate_resize(size);
    }

    /// Simulates a change in whether the platform is presenting the window.
    pub fn simulate_window_visibility_change(
        &self,
        window_handle: AnyWindowHandle,
        visibility: WindowVisibility,
    ) {
        self.test_window(window_handle)
            .simulate_visibility_change(visibility);
    }

    /// Simulates the platform changing how the window is decorated.
    pub fn simulate_window_decorations_change(
        &self,
        window_handle: AnyWindowHandle,
        decorations: Decorations,
    ) {
        self.test_window(window_handle)
            .simulate_decorations_change(decorations);
    }

    /// Simulates connecting a display.
    pub fn simulate_display_added(
        &self,
        display_id: DisplayId,
        refresh_interval: Option<std::time::Duration>,
    ) {
        self.test_platform
            .simulate_display_added(display_id, refresh_interval);
    }

    #[cfg(test)]
    pub(crate) fn test_platform(&self) -> &TestPlatform {
        &self.test_platform
    }

    /// Simulates disconnecting a display.
    pub fn simulate_display_removed(&self, display_id: DisplayId) {
        self.test_platform.simulate_display_removed(display_id);
    }

    /// Simulates a connected display changing its refresh interval.
    pub fn simulate_display_refresh_interval_change(
        &self,
        display_id: DisplayId,
        refresh_interval: Option<std::time::Duration>,
    ) {
        self.test_platform
            .simulate_display_refresh_interval_change(display_id, refresh_interval);
    }

    /// Simulates visible viewport changes without resizing the window's layout area.
    pub fn simulate_window_visual_viewport_change(
        &self,
        window_handle: AnyWindowHandle,
        bounds: Bounds<Pixels>,
    ) {
        self.test_window(window_handle)
            .simulate_visual_viewport_change(bounds);
    }

    /// Simulates the window moving to a display with a different scale factor.
    pub fn simulate_window_scale_factor_change(
        &self,
        window_handle: AnyWindowHandle,
        scale_factor: f32,
    ) {
        self.test_window(window_handle)
            .simulate_scale_factor_change(scale_factor);
    }

    /// Returns true if there's an alert dialog open.
    pub fn expect_restart(&self) -> oneshot::Receiver<(Option<PathBuf>, Vec<std::ffi::OsString>)> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.test_platform.expect_restart.borrow_mut().replace(tx);
        rx
    }

    /// Causes the given sources to be returned if the application queries for screen
    /// capture sources.
    pub fn set_screen_capture_sources(&self, sources: Vec<TestScreenCaptureSource>) {
        self.test_platform.set_screen_capture_sources(sources);
    }

    /// Returns all windows open in the test.
    pub fn windows(&self) -> Vec<AnyWindowHandle> {
        self.app.borrow().windows()
    }

    /// Run the given task on the main thread.
    #[track_caller]
    pub fn spawn<Fut, R>(&self, f: impl FnOnce(AsyncApp) -> Fut) -> Task<R>
    where
        Fut: Future<Output = R> + 'static,
        R: 'static,
    {
        self.foreground_executor.spawn(f(self.to_async()))
    }

    /// true if the given global is defined
    pub fn has_global<G: Global>(&self) -> bool {
        let app = self.app.borrow();
        app.has_global::<G>()
    }

    /// runs the given closure with a reference to the global
    /// panics if `has_global` would return false.
    pub fn read_global<G: Global, R>(&self, read: impl FnOnce(&G, &App) -> R) -> R {
        let app = self.app.borrow();
        read(app.global(), &app)
    }

    /// runs the given closure with a reference to the global (if set)
    pub fn try_read_global<G: Global, R>(&self, read: impl FnOnce(&G, &App) -> R) -> Option<R> {
        let lock = self.app.borrow();
        Some(read(lock.try_global()?, &lock))
    }

    /// sets the global in this context.
    pub fn set_global<G: Global>(&mut self, global: G) {
        let mut lock = self.app.borrow_mut();
        lock.update(|cx| cx.set_global(global))
    }

    /// updates the global in this context. (panics if `has_global` would return false)
    pub fn update_global<G: Global, R>(&mut self, update: impl FnOnce(&mut G, &mut App) -> R) -> R {
        let mut lock = self.app.borrow_mut();
        lock.update(|cx| cx.update_global(update))
    }

    /// Returns an `AsyncApp` which can be used to run tasks that expect to be on a background
    /// thread on the current thread in tests.
    pub fn to_async(&self) -> AsyncApp {
        AsyncApp {
            app: Rc::downgrade(&self.app),
            background_executor: self.background_executor.clone(),
            foreground_executor: self.foreground_executor.clone(),
        }
    }

    /// Wait until there are no more pending tasks.
    pub fn run_until_parked(&self) {
        self.dispatcher.run_until_parked();
    }

    /// Simulate dispatching an action to the currently focused node in the window.
    pub fn dispatch_action<A>(&mut self, window: AnyWindowHandle, action: A)
    where
        A: Action,
    {
        window
            .update(self, |_, window, cx| {
                window.dispatch_action(action.boxed_clone(), cx)
            })
            .unwrap();

        self.background_executor.run_until_parked()
    }

    /// simulate_keystrokes takes a space-separated list of keys to type.
    /// cx.simulate_keystrokes("cmd-shift-p b k s p enter")
    /// in Zed, this will run backspace on the current editor through the command palette.
    /// This will also run the background executor until it's parked.
    pub fn simulate_keystrokes(&mut self, window: AnyWindowHandle, keystrokes: &str) {
        let os = self.read(|cx| cx.platform_info().os);
        for keystroke in keystrokes
            .split(' ')
            .map(|source| Keystroke::parse_with_os(source, os))
            .map(Result::unwrap)
        {
            self.dispatch_keystroke(window, keystroke);
        }

        self.background_executor.run_until_parked()
    }

    /// simulate_input takes a string of text to type.
    /// cx.simulate_input("abc")
    /// will type abc into your current editor
    /// This will also run the background executor until it's parked.
    pub fn simulate_input(&mut self, window: AnyWindowHandle, input: &str) {
        let os = self.read(|cx| cx.platform_info().os);
        for keystroke in input
            .split("")
            .map(|source| Keystroke::parse_with_os(source, os))
            .map(Result::unwrap)
        {
            self.dispatch_keystroke(window, keystroke);
        }

        self.background_executor.run_until_parked()
    }

    /// dispatches a single Keystroke (see also `simulate_keystrokes` and `simulate_input`)
    pub fn dispatch_keystroke(&mut self, window: AnyWindowHandle, keystroke: Keystroke) {
        self.update_window(window, |_, window, cx| {
            window.dispatch_keystroke(keystroke, cx)
        })
        .unwrap();
    }

    /// Simulates the platform reporting new insets for a window: the regions obscured by
    /// system UI and the keyboard (Astryx patch R24).
    pub fn simulate_window_insets_change(
        &self,
        window: AnyWindowHandle,
        insets: crate::WindowInsets,
    ) {
        self.test_window(window).simulate_insets_change(insets);
    }

    /// Returns the `TestWindow` backing the given handle.
    pub(crate) fn test_window(&self, window: AnyWindowHandle) -> TestWindow {
        test_window(&self.app, window)
    }

    /// Connects a screen reader to the window, so it builds its accessibility tree from the
    /// next frame on (Astryx patch R29). False when the window has no accessibility.
    #[cfg(not(target_family = "wasm"))]
    pub fn activate_accessibility(&mut self, window: AnyWindowHandle) -> bool {
        let active = self.test_window(window).simulate_a11y_activation();
        self.run_until_parked();
        active
    }

    /// The last accessibility tree the window gave its adapter, once a screen reader is
    /// connected (Astryx patch R29).
    #[cfg(not(target_family = "wasm"))]
    pub fn accessibility_tree(&self, window: AnyWindowHandle) -> Option<accesskit::TreeUpdate> {
        self.test_window(window).last_a11y_update()
    }

    /// The platform elements the window last gave its platform, as the web shows them
    /// (Astryx patches R45 and R46).
    pub fn dom_overlays(&self, window: AnyWindowHandle) -> Vec<crate::DomOverlay> {
        self.test_window(window).dom_overlays()
    }

    /// How many times the window gave its platform elements; only a change gives them.
    pub fn dom_overlay_updates(&self, window: AnyWindowHandle) -> usize {
        self.test_window(window).dom_overlay_updates()
    }

    /// Reports what happened in a platform element, as the web does (Astryx patches R45 and
    /// R46). False when the window listens for none.
    pub fn simulate_dom_overlay_event(
        &mut self,
        window: AnyWindowHandle,
        event: crate::DomOverlayEvent,
    ) -> bool {
        let sent = self.test_window(window).simulate_dom_overlay_event(event);
        self.run_until_parked();
        sent
    }

    /// Requests an accessibility action on a node, as a screen reader does (Astryx patch
    /// R29).
    #[cfg(not(target_family = "wasm"))]
    pub fn simulate_accessibility_action(
        &mut self,
        window: AnyWindowHandle,
        request: accesskit::ActionRequest,
    ) -> bool {
        let sent = self.test_window(window).simulate_a11y_action(request);
        self.run_until_parked();
        sent
    }

    /// Returns a stream of notifications whenever the Entity is updated.
    pub fn notifications<T: 'static>(
        &mut self,
        entity: &Entity<T>,
    ) -> impl Stream<Item = ()> + use<T> {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        self.update(|cx| {
            cx.observe(entity, {
                let tx = tx.clone();
                move |_, _| {
                    let _ = tx.unbounded_send(());
                }
            })
            .detach();
            cx.observe_release(entity, move |_, _| tx.close_channel())
                .detach()
        });
        rx
    }

    /// Returns a stream of events emitted by the given Entity.
    pub fn events<Evt, T: 'static + EventEmitter<Evt>>(
        &mut self,
        entity: &Entity<T>,
    ) -> futures::channel::mpsc::UnboundedReceiver<Evt>
    where
        Evt: 'static + Clone,
    {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        entity
            .update(self, |_, cx: &mut Context<T>| {
                cx.subscribe(entity, move |_entity, _handle, event, _cx| {
                    let _ = tx.unbounded_send(event.clone());
                })
            })
            .detach();
        rx
    }

    /// Runs until the given condition becomes true. (Prefer `run_until_parked` if you
    /// don't need to jump in at a specific time).
    pub async fn condition<T: 'static>(
        &mut self,
        entity: &Entity<T>,
        mut predicate: impl FnMut(&mut T, &mut Context<T>) -> bool,
    ) {
        let timer = self.executor().timer(Duration::from_secs(3));
        let mut notifications = self.notifications(entity);

        use futures::FutureExt as _;
        use futures_concurrency::future::Race as _;

        (
            async {
                loop {
                    if entity.update(self, &mut predicate) {
                        return Ok(());
                    }

                    if notifications.next().await.is_none() {
                        bail!("entity dropped")
                    }
                }
            },
            timer.map(|_| Err(anyhow!("condition timed out"))),
        )
            .race()
            .await
            .unwrap();
    }

    /// Set a name for this App.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_name(&mut self, name: &'static str) {
        self.update(|cx| cx.name = Some(name))
    }
}

impl<T: 'static> Entity<T> {
    /// Block until the next event is emitted by the entity, then return it.
    pub fn next_event<Event>(&self, cx: &mut TestAppContext) -> impl Future<Output = Event>
    where
        Event: Send + Clone + 'static,
        T: EventEmitter<Event>,
    {
        let (tx, rx) = oneshot::channel();
        let mut tx = Some(tx);
        let subscription = self.update(cx, |_, cx| {
            cx.subscribe(self, move |_, _, event, _| {
                if let Some(tx) = tx.take() {
                    _ = tx.send(event.clone());
                }
            })
        });

        async move {
            let event = rx.await.expect("no event emitted");
            drop(subscription);
            event
        }
    }
}

impl<V: 'static> Entity<V> {
    /// Returns a future that resolves when the view is next updated.
    pub fn next_notification(
        &self,
        advance_clock_by: Duration,
        cx: &TestAppContext,
    ) -> impl Future<Output = ()> {
        use postage::prelude::{Sink as _, Stream as _};

        let (mut tx, mut rx) = postage::mpsc::channel(1);
        let subscription = cx.app.borrow_mut().observe(self, move |_, _| {
            tx.try_send(()).ok();
        });

        cx.executor().advance_clock(advance_clock_by);

        async move {
            rx.recv()
                .await
                .expect("entity dropped while test was waiting for its next notification");
            drop(subscription);
        }
    }
}

impl<V> Entity<V> {
    /// Returns a future that resolves when the condition becomes true.
    pub fn condition<Evt>(
        &self,
        cx: &TestAppContext,
        mut predicate: impl FnMut(&V, &App) -> bool,
    ) -> impl Future<Output = ()>
    where
        Evt: 'static,
        V: EventEmitter<Evt>,
    {
        use postage::prelude::{Sink as _, Stream as _};

        let (tx, mut rx) = postage::mpsc::channel(1024);

        let mut cx = cx.app.borrow_mut();
        let subscriptions = (
            cx.observe(self, {
                let mut tx = tx.clone();
                move |_, _| {
                    tx.blocking_send(()).ok();
                }
            }),
            cx.subscribe(self, {
                let mut tx = tx;
                move |_, _: &Evt, _| {
                    tx.blocking_send(()).ok();
                }
            }),
        );

        let cx = cx.this.upgrade().unwrap();
        let handle = self.downgrade();

        async move {
            loop {
                {
                    let cx = cx.borrow();
                    let cx = &*cx;
                    if predicate(
                        handle
                            .upgrade()
                            .expect("view dropped with pending condition")
                            .read(cx),
                        cx,
                    ) {
                        break;
                    }
                }

                rx.recv()
                    .await
                    .expect("view dropped with pending condition");
            }
            drop(subscriptions);
        }
    }
}

use derive_more::{Deref, DerefMut};

use super::{Context, Entity};
#[derive(Deref, DerefMut, Clone)]
/// A VisualTestContext is the test-equivalent of a `Window` and `App`. It allows you to
/// run window-specific test code. It can be dereferenced to a `TextAppContext`.
pub struct VisualTestContext {
    #[deref]
    #[deref_mut]
    /// cx is the original TestAppContext (you can more easily access this using Deref)
    pub cx: TestAppContext,
    window: AnyWindowHandle,
}

impl VisualTestContext {
    /// Connects a screen reader to this window (Astryx patch R29); see
    /// [`TestAppContext::activate_accessibility`].
    #[cfg(not(target_family = "wasm"))]
    pub fn activate_accessibility(&mut self) -> bool {
        let window = self.window;
        self.cx.activate_accessibility(window)
    }

    /// This window's last accessibility tree (Astryx patch R29).
    #[cfg(not(target_family = "wasm"))]
    pub fn accessibility_tree(&self) -> Option<accesskit::TreeUpdate> {
        self.cx.accessibility_tree(self.window)
    }

    /// This window's platform elements (Astryx patches R45 and R46).
    pub fn dom_overlays(&self) -> Vec<crate::DomOverlay> {
        self.cx.dom_overlays(self.window)
    }

    /// How many times this window gave its platform elements (Astryx patches R45 and R46).
    pub fn dom_overlay_updates(&self) -> usize {
        self.cx.dom_overlay_updates(self.window)
    }

    /// Reports what happened in one of this window's platform elements (Astryx patches R45
    /// and R46).
    pub fn simulate_dom_overlay_event(&mut self, event: crate::DomOverlayEvent) -> bool {
        let window = self.window;
        self.cx.simulate_dom_overlay_event(window, event)
    }

    /// Requests an accessibility action on a node of this window (Astryx patch R29).
    #[cfg(not(target_family = "wasm"))]
    pub fn simulate_accessibility_action(&mut self, request: accesskit::ActionRequest) -> bool {
        let window = self.window;
        self.cx.simulate_accessibility_action(window, request)
    }

    /// Provides a `Window` and `App` for the duration of the closure.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        self.cx
            .update_window(self.window, |_, window, cx| f(window, cx))
            .unwrap()
    }

    /// Creates a new VisualTestContext. You would typically shadow the passed in
    /// TestAppContext with this, as this is typically more useful.
    /// `let cx = VisualTestContext::from_window(window, cx);`
    pub fn from_window(window: AnyWindowHandle, cx: &TestAppContext) -> Self {
        Self {
            cx: cx.clone(),
            window,
        }
    }

    /// Wait until there are no more pending tasks.
    pub fn run_until_parked(&self) {
        self.cx.background_executor.run_until_parked();
    }

    /// Dispatch the action to the currently focused node.
    pub fn dispatch_action<A>(&mut self, action: A)
    where
        A: Action,
    {
        self.cx.dispatch_action(self.window, action)
    }

    /// Read the title off the window (set by `Window#set_window_title`)
    pub fn window_title(&mut self) -> Option<String> {
        self.cx.test_window(self.window).0.lock().title.clone()
    }

    /// Read the document path off the window (set by `Window#set_document_path`)
    pub fn document_path(&mut self) -> Option<std::path::PathBuf> {
        self.cx
            .test_window(self.window)
            .0
            .lock()
            .document_path
            .clone()
    }

    /// Read the last previewed file and its dismiss keystrokes off the window
    /// (set by `Window#preview_file`)
    pub fn previewed_file(
        &mut self,
    ) -> Option<(std::path::PathBuf, Vec<crate::KeybindingKeystroke>)> {
        self.cx
            .test_window(self.window)
            .0
            .lock()
            .previewed_file
            .clone()
    }

    /// Simulate a sequence of keystrokes `cx.simulate_keystrokes("cmd-p escape")`
    /// Automatically runs until parked.
    pub fn simulate_keystrokes(&mut self, keystrokes: &str) {
        self.cx.simulate_keystrokes(self.window, keystrokes)
    }

    /// Simulate typing text `cx.simulate_input("hello")`
    /// Automatically runs until parked.
    pub fn simulate_input(&mut self, input: &str) {
        self.cx.simulate_input(self.window, input)
    }

    /// Simulate a mouse move event to the given point
    pub fn simulate_mouse_move(
        &mut self,
        position: Point<Pixels>,
        button: impl Into<Option<MouseButton>>,
        modifiers: Modifiers,
    ) {
        self.simulate_event(MouseMoveEvent {
            position,
            modifiers,
            pressed_button: button.into(),
        })
    }

    /// Simulate a mouse down event to the given point
    pub fn simulate_mouse_down(
        &mut self,
        position: Point<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        self.simulate_event(MouseDownEvent {
            position,
            modifiers,
            button,
            click_count: 1,
            first_mouse: false,
        })
    }

    /// Simulate a mouse up event to the given point
    pub fn simulate_mouse_up(
        &mut self,
        position: Point<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        self.simulate_event(MouseUpEvent {
            position,
            modifiers,
            button,
            click_count: 1,
        })
    }

    /// Simulate a primary mouse click at the given point
    pub fn simulate_click(&mut self, position: Point<Pixels>, modifiers: Modifiers) {
        self.simulate_event(MouseDownEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        self.simulate_event(MouseUpEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
        });
    }

    /// Simulate a modifiers changed event
    pub fn simulate_modifiers_change(&mut self, modifiers: Modifiers) {
        self.simulate_event(ModifiersChangedEvent {
            modifiers,
            capslock: Capslock { on: false },
        })
    }

    /// Simulate a capslock changed event
    pub fn simulate_capslock_change(&mut self, on: bool) {
        self.simulate_event(ModifiersChangedEvent {
            modifiers: Modifiers::none(),
            capslock: Capslock { on },
        })
    }

    /// Simulates the user resizing the window to the new size.
    pub fn simulate_resize(&self, size: Size<Pixels>) {
        self.simulate_window_resize(self.window, size)
    }

    /// Simulates the platform reporting new insets for this window (Astryx patch R24).
    pub fn simulate_insets_change(&self, insets: crate::WindowInsets) {
        self.cx.simulate_window_insets_change(self.window, insets)
    }

    /// Simulates a change in whether the platform is presenting this window.
    pub fn simulate_visibility_change(&self, visibility: WindowVisibility) {
        self.simulate_window_visibility_change(self.window, visibility);
    }

    /// Simulates the window moving to a display with a different scale factor.
    pub fn simulate_scale_factor_change(&self, scale_factor: f32) {
        self.simulate_window_scale_factor_change(self.window, scale_factor)
    }

    /// Returns the bounds of the element with the given debug selector.
    ///
    /// Returns `None` in builds without `debug_assertions`, which don't record
    /// selectors; see [`crate::InteractiveElement::debug_selector`].
    pub fn debug_bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.update(|window, _| window.rendered_frame.debug_bounds.get(selector).copied())
    }

    /// Simulates a screen reader connecting to this window.
    pub fn simulate_accessibility_activation(&mut self) {
        self.test_window(self.window)
            .simulate_accessibility_activation();
        self.background_executor.run_until_parked();
    }

    /// Draw an element to the window. Useful for simulating events or actions
    pub fn draw<E>(
        &mut self,
        origin: Point<Pixels>,
        space: impl Into<Size<AvailableSpace>>,
        f: impl FnOnce(&mut Window, &mut App) -> E,
    ) -> (E::RequestLayoutState, E::PrepaintState)
    where
        E: Element,
    {
        self.update(|window, cx| {
            let arena_scope = ElementArenaScope::enter(&cx.element_arena);

            window.invalidator.set_phase(DrawPhase::Prepaint);
            let mut element = Drawable::new(f(window, cx));
            element.layout_as_root(space.into(), window, cx);
            window.with_absolute_element_offset(origin, |window| element.prepaint(window, cx));

            window.invalidator.set_phase(DrawPhase::Paint);
            let (request_layout_state, prepaint_state) = element.paint(window, cx);

            window.invalidator.set_phase(DrawPhase::None);
            window.refresh();

            drop(element);
            arena_scope.exit(&cx.element_arena).clear(cx);

            (request_layout_state, prepaint_state)
        })
    }

    /// Simulate an event from the platform, e.g. a ScrollEvent
    /// Make sure you've called [VisualTestContext::draw] first!
    pub fn simulate_event<E: InputEvent>(&mut self, event: E) {
        self.test_window(self.window)
            .simulate_input(event.to_platform_input());
        self.background_executor.run_until_parked();
    }

    /// Simulates the user blurring the window.
    pub fn deactivate_window(&mut self) {
        if Some(self.window) == self.test_platform.active_window() {
            self.test_platform.set_active_window(None)
        }
        self.background_executor.run_until_parked();
    }

    /// Simulates the user closing the window.
    /// Returns true if the window was closed.
    pub fn simulate_close(&mut self) -> bool {
        let handler = self
            .cx
            .update_window(self.window, |_, window, _| {
                window
                    .platform_window
                    .as_test()
                    .unwrap()
                    .0
                    .lock()
                    .should_close_handler
                    .take()
            })
            .unwrap();
        if let Some(mut handler) = handler {
            let should_close = handler();
            self.cx
                .update_window(self.window, |_, window, _| {
                    window.platform_window.on_should_close(handler);
                })
                .unwrap();
            should_close
        } else {
            false
        }
    }

    /// Get an &mut VisualTestContext (which is mostly what you need to pass to other methods).
    /// This method internally retains the VisualTestContext until the end of the test.
    pub fn into_mut(self) -> &'static mut Self {
        let ptr = Box::into_raw(Box::new(self));
        // safety: on_quit will be called after the test has finished.
        // the executor will ensure that all tasks related to the test have stopped.
        // so there is no way for cx to be accessed after on_quit is called.
        // todo: This is unsound under stacked borrows (also tree borrows probably?)
        // the mutable reference invalidates `ptr` which is later used in the closure
        let cx = unsafe { &mut *ptr };
        cx.on_quit(move || unsafe {
            drop(Box::from_raw(ptr));
        });
        cx
    }
}

impl AppContext for VisualTestContext {
    fn new<T: 'static>(&mut self, build_entity: impl FnOnce(&mut Context<T>) -> T) -> Entity<T> {
        self.window
            .update(&mut self.cx, |_, _, cx| cx.new(build_entity))
            .expect("window was unexpectedly closed")
    }

    fn reserve_entity<T: 'static>(&mut self) -> crate::Reservation<T> {
        self.cx.reserve_entity()
    }

    fn insert_entity<T: 'static>(
        &mut self,
        reservation: crate::Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Entity<T> {
        self.window
            .update(&mut self.cx, |_, _, cx| {
                cx.insert_entity(reservation, build_entity)
            })
            .expect("window was unexpectedly closed")
    }

    fn update_entity<T, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R
    where
        T: 'static,
    {
        self.cx.update_entity(handle, update)
    }

    fn as_mut<'a, T>(&'a mut self, handle: &Entity<T>) -> super::GpuiBorrow<'a, T>
    where
        T: 'static,
    {
        self.cx.as_mut(handle)
    }

    fn read_entity<T, R>(&self, handle: &Entity<T>, read: impl FnOnce(&T, &App) -> R) -> R
    where
        T: 'static,
    {
        self.cx.read_entity(handle, read)
    }

    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        self.cx.update_window(window, f)
    }

    fn with_window<R>(
        &mut self,
        entity_id: EntityId,
        f: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Option<R> {
        self.cx.with_window(entity_id, f)
    }

    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        self.cx.read_window(window, read)
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.cx.background_spawn(future)
    }

    fn read_global<G, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> R
    where
        G: Global,
    {
        self.cx.read_global(callback)
    }
}

impl VisualContext for VisualTestContext {
    type Result<T> = T;

    /// Get the underlying window handle underlying this context.
    fn window_handle(&self) -> AnyWindowHandle {
        self.window
    }

    fn new_window_entity<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Window, &mut Context<T>) -> T,
    ) -> Entity<T> {
        self.window
            .update(&mut self.cx, |_, window, cx| {
                cx.new(|cx| build_entity(window, cx))
            })
            .expect("window was unexpectedly closed")
    }

    fn update_window_entity<V: 'static, R>(
        &mut self,
        view: &Entity<V>,
        update: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R,
    ) -> R {
        let view = view.clone();
        self.cx
            .app
            .borrow_mut()
            .with_window(view.entity_id(), |window, app| {
                view.update(app, |v, cx| update(v, window, cx))
            })
            .expect("entity has no current window; use `update` instead of `update_in`")
    }

    fn replace_root_view<V>(
        &mut self,
        build_view: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> Entity<V>
    where
        V: 'static + Render,
    {
        self.window
            .update(&mut self.cx, |_, window, cx| {
                window.replace_root(cx, build_view)
            })
            .expect("window was unexpectedly closed")
    }

    fn focus<V: crate::Focusable>(&mut self, view: &Entity<V>) {
        self.window
            .update(&mut self.cx, |_, window, cx| {
                view.read(cx).focus_handle(cx).focus(window, cx)
            })
            .expect("window was unexpectedly closed")
    }
}

impl AnyWindowHandle {
    /// Creates the given view in this window.
    pub fn build_entity<V: Render + 'static>(
        &self,
        cx: &mut TestAppContext,
        build_view: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> Entity<V> {
        self.update(cx, |_, window, cx| cx.new(|cx| build_view(window, cx)))
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        PathPromptOptions, SystemNotification, SystemNotificationAction,
        SystemNotificationResponse, TestAppContext,
    };
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    #[gpui::test]
    async fn test_open_with_system_and_register_url_scheme(cx: &mut TestAppContext) {
        let path = PathBuf::from("/tmp/zed-test-platform");
        cx.update(|cx| cx.open_with_system(&path));
        assert_eq!(cx.opened_path(), Some(path));

        cx.update(|cx| cx.register_url_scheme("zed-test-platform"))
            .await
            .expect("register_url_scheme should be a no-op in tests");
    }

    #[gpui::test]
    fn test_mobile_lifecycle_subscriptions(cx: &mut TestAppContext) {
        use crate::AppLifecyclePhase;

        let phases = Rc::new(RefCell::new(Vec::new()));
        let subscription = cx.update(|cx| {
            cx.on_app_lifecycle({
                let phases = phases.clone();
                move |phase, cx| {
                    phases.borrow_mut().push(phase);
                    cx.defer(|cx| {
                        cx.set_global(LifecycleObserved);
                    });
                }
            })
        });
        struct LifecycleObserved;
        impl crate::Global for LifecycleObserved {}

        let mut callback = cx
            .test_platform
            .app_lifecycle_callback
            .borrow_mut()
            .take()
            .expect("App registers the native lifecycle callback");
        for phase in [
            AppLifecyclePhase::Foreground,
            AppLifecyclePhase::Active,
            AppLifecyclePhase::Inactive,
            AppLifecyclePhase::Background,
            AppLifecyclePhase::Disconnected,
        ] {
            callback(phase);
        }
        assert_eq!(phases.borrow().len(), 5);
        assert_eq!(
            phases.borrow().last(),
            Some(&AppLifecyclePhase::Disconnected)
        );
        cx.update(|cx| assert!(cx.has_global::<LifecycleObserved>()));
        drop(subscription);
        callback(AppLifecyclePhase::Foreground);
        assert_eq!(phases.borrow().len(), 5);
    }

    #[gpui::test]
    fn test_memory_warning_subscriptions(cx: &mut TestAppContext) {
        let warnings = Rc::new(std::cell::Cell::new(0));
        let subscription = cx.update(|cx| {
            cx.on_memory_warning({
                let warnings = warnings.clone();
                move |_| warnings.set(warnings.get() + 1)
            })
        });
        let mut callback = cx
            .test_platform
            .memory_warning_callback
            .borrow_mut()
            .take()
            .expect("App registers the native memory warning callback");
        callback();
        callback();
        assert_eq!(warnings.get(), 2);
        drop(subscription);
        callback();
        assert_eq!(warnings.get(), 2);
    }

    #[gpui::test]
    async fn test_system_notifications_require_identity_and_replace_matching_tags(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.show_system_notification(SystemNotification {
                tag: "thread-1".into(),
                title: "Task started".into(),
                body: "Running tests".into(),
                actions: Vec::new(),
            });
        });
        assert!(cx.shown_system_notifications().is_empty());
        assert!(cx.delivered_system_notifications().is_empty());

        cx.update(|cx| {
            cx.set_app_identity("com.example.tasks", "Tasks");
            cx.show_system_notification(SystemNotification {
                tag: "thread-1".into(),
                title: "Task started".into(),
                body: "Running tests".into(),
                actions: Vec::new(),
            });
            cx.show_system_notification(SystemNotification {
                tag: "thread-1".into(),
                title: "Task finished".into(),
                body: "All tests passed".into(),
                actions: vec![SystemNotificationAction {
                    id: "open".into(),
                    label: "Open".into(),
                }],
            });
        });

        assert_eq!(
            cx.app_identity(),
            Some(("com.example.tasks".into(), "Tasks".into()))
        );
        assert_eq!(cx.shown_system_notifications().len(), 2);
        assert_eq!(
            cx.delivered_system_notifications(),
            [SystemNotification {
                tag: "thread-1".into(),
                title: "Task finished".into(),
                body: "All tests passed".into(),
                actions: vec![SystemNotificationAction {
                    id: "open".into(),
                    label: "Open".into(),
                }],
            }]
        );

        cx.update(|cx| cx.dismiss_system_notification("thread-1").detach());
        assert!(cx.delivered_system_notifications().is_empty());
        assert_eq!(cx.dismissed_system_notifications(), ["thread-1"]);
    }

    #[gpui::test]
    async fn test_system_notification_body_and_action_responses(cx: &mut TestAppContext) {
        let responses = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            cx.on_system_notification_response({
                let responses = responses.clone();
                move |response, _cx| responses.borrow_mut().push(response)
            });
        });

        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: "thread-1".into(),
            action_id: None,
        });
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: "thread-1".into(),
            action_id: Some("default".into()),
        });

        assert_eq!(
            responses.borrow().as_slice(),
            &[
                SystemNotificationResponse {
                    tag: "thread-1".into(),
                    action_id: None,
                },
                SystemNotificationResponse {
                    tag: "thread-1".into(),
                    action_id: Some("default".into()),
                },
            ]
        );
    }

    #[gpui::test]
    async fn test_system_notification_response_handler_can_be_replaced(cx: &mut TestAppContext) {
        let first_responses = Rc::new(RefCell::new(Vec::new()));
        let second_responses = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            cx.on_system_notification_response({
                let first_responses = first_responses.clone();
                move |response, _cx| first_responses.borrow_mut().push(response)
            });
            cx.on_system_notification_response({
                let second_responses = second_responses.clone();
                move |response, _cx| second_responses.borrow_mut().push(response)
            });
        });

        let response = SystemNotificationResponse {
            tag: "thread-1".into(),
            action_id: None,
        };
        cx.simulate_system_notification_response(response.clone());

        assert!(first_responses.borrow().is_empty());
        assert_eq!(second_responses.borrow().as_slice(), &[response]);
    }

    #[gpui::test]
    async fn test_system_notification_response_handler_can_reenter_app(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_app_identity("com.example.tasks", "Tasks");
            cx.show_system_notification(SystemNotification {
                tag: "thread-1".into(),
                title: "Task finished".into(),
                body: "All tests passed".into(),
                actions: Vec::new(),
            });
            cx.on_system_notification_response(|response, cx| {
                cx.dismiss_system_notification(&response.tag).detach();
            });
        });

        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: "thread-1".into(),
            action_id: None,
        });

        assert!(cx.delivered_system_notifications().is_empty());
        assert_eq!(cx.dismissed_system_notifications(), ["thread-1"]);
    }

    #[gpui::test]
    async fn test_simulate_path_prompt_response(cx: &mut TestAppContext) {
        assert!(!cx.did_prompt_for_paths());

        let receiver = cx.update(|cx| {
            cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: true,
                prompt: None,
            })
        });
        assert!(cx.did_prompt_for_paths());

        let selected = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        cx.simulate_path_prompt_response({
            let selected = selected.clone();
            move |options| {
                assert!(options.multiple);
                Some(selected)
            }
        });
        assert!(!cx.did_prompt_for_paths());

        let response = receiver.await.unwrap().unwrap();
        assert_eq!(response, Some(selected));
    }

    #[gpui::test]
    async fn test_simulate_path_prompt_cancellation(cx: &mut TestAppContext) {
        let receiver = cx.update(|cx| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: None,
            })
        });

        cx.simulate_path_prompt_response(|_options| None);

        let response = receiver.await.unwrap().unwrap();
        assert_eq!(response, None);
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod accessibility_tests {
    use std::{cell::Cell, rc::Rc};

    use accesskit::{Action, ActionRequest, Node, NodeId, Role, TreeId, TreeUpdate};

    use crate::{
        AnyView, AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement,
        ParentElement as _, Render, StatefulInteractiveElement, StyleRefinement, Styled as _,
        TestAppContext, VisualTestContext, Window, deferred, div, px,
    };

    struct View;

    impl Render for View {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("save")
                .role(accesskit::Role::Button)
                .aria_label("Save")
                .aria_description("Saves the draft")
        }
    }

    struct Related;

    impl Render for Related {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            use crate::ParentElement as _;
            div()
                .child(
                    div()
                        .id("dialog")
                        .role(accesskit::Role::Dialog)
                        .aria_labelled_by(["title"])
                        .aria_described_by(["body", "nothing-by-this-name"]),
                )
                .child(
                    div()
                        .id("title")
                        .role(accesskit::Role::Heading)
                        .aria_id("title")
                        .aria_label("Settings"),
                )
                .child(
                    div()
                        .id("body")
                        .role(accesskit::Role::Paragraph)
                        .aria_id("body")
                        .aria_label("Changes save at once"),
                )
                .child(
                    div()
                        .id("status")
                        .role(accesskit::Role::Status)
                        .aria_live(accesskit::Live::Polite)
                        .aria_atomic(true)
                        .aria_label("Saved"),
                )
        }
    }

    // Astryx patch R31: naming and describing relations by name, and live regions.
    #[gpui::test]
    fn relations_by_name_and_live_regions_reach_the_tree(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Related);
        assert!(cx.activate_accessibility());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tree = cx.accessibility_tree().expect("a tree");
        // By role too: since R41 the dialog takes its name from its title.
        let id_of = |role: accesskit::Role, label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .map(|(id, _)| *id)
                .expect(label)
        };
        let (title, body) = (
            id_of(accesskit::Role::Heading, "Settings"),
            id_of(accesskit::Role::Paragraph, "Changes save at once"),
        );
        let (_, dialog) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == accesskit::Role::Dialog)
            .expect("the dialog");
        assert_eq!(dialog.labelled_by(), [title]);
        assert_eq!(dialog.described_by(), [body], "an unknown name is skipped");
        let (_, status) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == accesskit::Role::Status)
            .expect("the status");
        assert_eq!(status.live(), Some(accesskit::Live::Polite));
        assert!(status.is_live_atomic());
    }

    // Astryx patch R29: a test reads the tree a screen reader gets.
    #[gpui::test]
    fn a_test_window_reports_its_accessibility_tree(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| View);
        assert!(cx.activate_accessibility());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tree = cx.accessibility_tree().expect("a tree");
        let (_, node) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Save"))
            .expect("the button's node");
        assert_eq!(node.role(), accesskit::Role::Button);
        assert_eq!(node.description(), Some("Saves the draft"));
    }

    /// A cached view: a group described by a hint outside it, with a heading another node
    /// outside is labelled by, a focusable button, a slider with an action of its own, the
    /// active option of a combobox outside it, static text and a popup in a deferred draw.
    struct Panel {
        renders: Rc<Cell<usize>>,
        apply: FocusHandle,
        combobox: FocusHandle,
        increments: Rc<Cell<usize>>,
    }

    impl Render for Panel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let increments = self.increments.clone();
            div()
                .id("panel")
                .role(Role::Group)
                .aria_id("panel")
                .aria_described_by(["hint"])
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("title")
                        .role(Role::Heading)
                        .aria_id("panel-title")
                        .child("Filters"),
                )
                .child(
                    div()
                        .id("apply")
                        .role(Role::Button)
                        .track_focus(&self.apply)
                        .child("Apply"),
                )
                .child(
                    div()
                        .id("level")
                        .role(Role::Slider)
                        .aria_label("Level")
                        .on_a11y_action(Action::Increment, move |_, _, _| {
                            increments.set(increments.get() + 1)
                        }),
                )
                .child(
                    div()
                        .id("option")
                        .role(Role::ListBoxOption)
                        .aria_label("Small")
                        .aria_active_descendant_of(&self.combobox),
                )
                .child("Cached text")
                .child(deferred(
                    div()
                        .id("popup")
                        .role(Role::Dialog)
                        .aria_label("Popup")
                        .child("Popup text"),
                ))
        }
    }

    /// The panel, cached, after siblings that redraw: a toggle that controls it and is
    /// labelled by its heading, the hint that describes it and a combobox.
    struct Page {
        panel: Entity<Panel>,
        combobox: FocusHandle,
        hint: &'static str,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("page")
                .aria_id("page")
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("toggle")
                        .role(Role::Button)
                        .aria_controls(["panel"])
                        .aria_labelled_by(["panel-title"]),
                )
                .child(
                    div()
                        .id("combobox")
                        .role(Role::ComboBox)
                        .aria_label("Size")
                        .track_focus(&self.combobox),
                )
                .child(
                    div()
                        .id("hint")
                        .role(Role::Paragraph)
                        .aria_id("hint")
                        .child(self.hint),
                )
                .child(
                    AnyView::from(self.panel.clone())
                        .cached(StyleRefinement::default().w(px(300.)).h(px(200.))),
                )
        }
    }

    fn find(tree: &TreeUpdate, role: Role, label: Option<&str>) -> (NodeId, Node) {
        tree.nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == label)
            .map(|(id, node)| (*id, node.clone()))
            .unwrap_or_else(|| panic!("no {role:?} labelled {label:?}"))
    }

    // Astryx patch R15 addition: a cached view whose prepaint and paint a frame reuses keeps
    // its accessibility nodes, their relations, names, text nodes, focus and action
    // listeners, and its text, exactly as the frame that painted it built them.
    #[gpui::test]
    fn a_reused_view_keeps_its_accessibility_nodes(cx: &mut TestAppContext) {
        let renders = Rc::new(Cell::new(0));
        let increments = Rc::new(Cell::new(0));
        let (page, cx) = cx.add_window_view(|_, cx| {
            let combobox = cx.focus_handle();
            Page {
                panel: cx.new(|cx| Panel {
                    renders: renders.clone(),
                    apply: cx.focus_handle(),
                    combobox: combobox.clone(),
                    increments: increments.clone(),
                }),
                combobox,
                hint: "Narrow the list",
            }
        });
        assert!(cx.activate_accessibility());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let painted = cx.accessibility_tree().expect("a tree");
        let text = |cx: &mut VisualTestContext| {
            cx.update(|window, _| window.text_content_by_aria_id("page"))
        };
        let painted_text = text(cx);
        assert_eq!(
            painted_text.as_deref(),
            Some("Narrow the list\n\nFilters\nApply\nCached text"),
            "a paragraph is set apart by two line breaks"
        );

        // The siblings redraw and the panel's prepaint and paint are reused.
        let redraw = |cx: &mut VisualTestContext| {
            let before = renders.get();
            page.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            assert_eq!(renders.get(), before, "the panel was reused");
            cx.accessibility_tree().expect("a tree")
        };
        let reused = redraw(cx);
        assert_eq!(
            reused, painted,
            "the tree of the frame that painted the panel"
        );
        assert_eq!(text(cx), painted_text);

        // What the tree holds, so the comparison above means something.
        let (panel_id, panel) = find(&reused, Role::Group, None);
        assert_eq!(
            panel.description(),
            Some("Narrow the list"),
            "described by a node outside it"
        );
        let (title_id, _) = find(&reused, Role::Heading, Some("Filters"));
        let (_, toggle) = find(&reused, Role::Button, Some("Filters"));
        assert_eq!(toggle.controls(), [panel_id], "controls the cached view");
        assert_eq!(
            toggle.labelled_by(),
            [title_id],
            "labelled by a node inside it"
        );
        let (apply_id, _) = find(&reused, Role::Button, Some("Apply"));
        let (level_id, _) = find(&reused, Role::Slider, Some("Level"));
        let child_values: Vec<_> = panel
            .children()
            .iter()
            .map(|id| {
                let (_, child) = reused
                    .nodes
                    .iter()
                    .find(|(own, _)| own == id)
                    .expect("a child in the tree");
                child.value().map(str::to_string)
            })
            .collect();
        assert_eq!(
            child_values,
            [None, None, None, None, Some("Cached text".to_string())],
            "the panel's static text is its text node, after its nodes"
        );
        let (popup_id, _) = find(&reused, Role::Dialog, Some("Popup"));
        let (_, window_node) = find(&reused, Role::Window, None);
        assert_eq!(
            window_node.children().last(),
            Some(&popup_id),
            "the popup the panel deferred, at the window's level"
        );

        // Focus inside the cached view is reported on a frame that reuses it.
        let apply = page.read_with(cx, |page, cx| page.panel.read(cx).apply.clone());
        cx.update(|window, cx| window.focus(&apply, cx));
        cx.run_until_parked();
        assert_eq!(cx.accessibility_tree().expect("a tree").focus, apply_id);
        assert_eq!(redraw(cx).focus, apply_id);

        // So is an option inside it that is the active descendant of a combobox outside.
        let (option_id, _) = find(&reused, Role::ListBoxOption, Some("Small"));
        let combobox = page.read_with(cx, |page, _| page.combobox.clone());
        cx.update(|window, cx| window.focus(&combobox, cx));
        cx.run_until_parked();
        assert_eq!(cx.accessibility_tree().expect("a tree").focus, option_id);
        assert_eq!(redraw(cx).focus, option_id);

        // A screen reader's action reaches the listener the reused view registered.
        assert!(cx.simulate_accessibility_action(ActionRequest {
            action: Action::Increment,
            target_tree: TreeId::ROOT,
            target_node: level_id,
            data: None,
        }));
        assert_eq!(increments.get(), 1);
        redraw(cx);
        assert!(cx.simulate_accessibility_action(ActionRequest {
            action: Action::Increment,
            target_tree: TreeId::ROOT,
            target_node: level_id,
            data: None,
        }));
        assert_eq!(increments.get(), 2, "and again after another reused frame");

        // The hint outside changes: the relation out of the reused view reads the new text,
        // and the relations into it still resolve.
        let before = renders.get();
        page.update(cx, |page, cx| {
            page.hint = "Pick a size";
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(renders.get(), before, "the panel was reused");
        let tree = cx.accessibility_tree().expect("a tree");
        let (_, panel) = find(&tree, Role::Group, None);
        assert_eq!(panel.description(), Some("Pick a size"));
        let (_, toggle) = find(&tree, Role::Button, Some("Filters"));
        assert_eq!(toggle.controls(), [panel_id]);
        assert_eq!(toggle.labelled_by(), [title_id]);
    }
}

#[cfg(test)]
mod clipboard_write_tests {
    use crate::{ClipboardItem, ClipboardWriteError, TestAppContext};

    // Astryx patch R40: a write that reports resolves once the platform takes the item, and
    // with the platform's error when it refuses one, which leaves the clipboard as it was.
    #[gpui::test]
    async fn a_clipboard_write_reports_success_and_failure(cx: &mut TestAppContext) {
        let first = ClipboardItem::new_string("first".to_string());
        let write = cx.update(|cx| cx.write_to_clipboard_async(first.clone()));
        assert_eq!(write.await, Ok(()));
        assert_eq!(cx.read_from_clipboard(), Some(first.clone()));

        let denied = ClipboardWriteError::Denied("the document is not focused".to_string());
        cx.set_clipboard_write_error(Some(denied.clone()));
        let write =
            cx.update(|cx| cx.write_to_clipboard_async(ClipboardItem::new_string("second".into())));
        assert_eq!(write.await, Err(denied));
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("third".into())));
        assert_eq!(
            cx.read_from_clipboard(),
            Some(first),
            "a refused write changes nothing"
        );

        cx.set_clipboard_write_error(None);
        let last = ClipboardItem::new_string("last".to_string());
        let write = cx.update(|cx| cx.write_to_clipboard_async(last.clone()));
        assert_eq!(write.await, Ok(()));
        assert_eq!(cx.read_from_clipboard(), Some(last));
    }
}

#[cfg(test)]
mod tray_tests {
    use std::{cell::RefCell, rc::Rc};

    use crate::{
        AppContext as _, Empty, TestAppContext, TrayEvent, TrayIcon, TrayIconImage, TrayMenuItem,
    };

    fn icon(colour: [u8; 4]) -> TrayIcon {
        TrayIcon::new(TrayIconImage::from_rgba(2, 2, colour.repeat(4)).unwrap())
            .tooltip("LAM ASM: 2 of 2 accounts connected")
            .menu([
                TrayMenuItem::action("open", "Open LAM ASM"),
                TrayMenuItem::action("dashboard", "Open dashboard"),
                TrayMenuItem::separator(),
                TrayMenuItem::action("close", "Close the window"),
            ])
    }

    // Astryx patch R47: the app shows its icon, changes its colour and tooltip at run time, and
    // removes it; setting the icon already shown sends nothing to the platform.
    #[gpui::test]
    fn a_tray_icon_is_shown_changed_and_removed(cx: &mut TestAppContext) {
        let green = icon([0x3f, 0xb9, 0x50, 0xff]);
        cx.update(|cx| {
            assert!(cx.tray_icon_supported());
            cx.set_tray_icon(green.clone()).unwrap();
            cx.set_tray_icon(green.clone()).unwrap();
        });
        assert_eq!(cx.tray_icon(), Some(green.clone()));
        assert_eq!(
            cx.tray_icon_history().len(),
            1,
            "an unchanged icon is not sent again"
        );

        let amber = TrayIconImage::from_rgba(2, 2, [0xd2, 0x99, 0x22, 0xff].repeat(4)).unwrap();
        cx.update(|cx| {
            cx.update_tray_icon(|icon| {
                icon.image = amber.clone();
                icon.tooltip = "LAM ASM: connecting".into();
            })
            .unwrap();
            assert_eq!(cx.tray_icon().unwrap().image, amber);
        });
        let shown = cx.tray_icon().unwrap();
        assert_eq!(shown.image, amber);
        assert_eq!(shown.tooltip.as_ref(), "LAM ASM: connecting");
        assert_eq!(shown.menu, green.menu, "the menu stays as it was");

        cx.update(|cx| {
            cx.remove_tray_icon();
            cx.remove_tray_icon();
            assert!(cx.tray_icon().is_none());
            assert!(
                cx.update_tray_icon(|_| {}).is_err(),
                "there is no icon left to change"
            );
        });
        assert_eq!(cx.tray_icon(), None);
        assert_eq!(cx.tray_icon_history().len(), 3);
        assert_eq!(cx.tray_icon_history().last(), Some(&None));
    }

    // Clicks and menu choices reach the app's handler, which can change the icon from there.
    #[gpui::test]
    fn clicks_and_menu_choices_reach_the_handler(cx: &mut TestAppContext) {
        let events = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            cx.set_tray_icon(icon([0x3f, 0xb9, 0x50, 0xff])).unwrap();
            cx.on_tray_event({
                let events = events.clone();
                move |event, cx| {
                    if event == TrayEvent::MenuItem("close".into()) {
                        cx.update_tray_icon(|icon| icon.tooltip = "closed".into())
                            .unwrap();
                    }
                    events.borrow_mut().push(event);
                }
            });
        });

        cx.simulate_tray_event(TrayEvent::Click);
        cx.simulate_tray_event(TrayEvent::DoubleClick);
        cx.simulate_tray_event(TrayEvent::MenuItem("close".into()));
        assert_eq!(
            events.borrow().as_slice(),
            &[
                TrayEvent::Click,
                TrayEvent::DoubleClick,
                TrayEvent::MenuItem("close".into()),
            ]
        );
        assert_eq!(cx.tray_icon().unwrap().tooltip.as_ref(), "closed");
    }

    // With a tray icon the app stays open when its last window closes (hide to tray); without
    // one, the default quits on Windows and Linux as before.
    #[gpui::test]
    fn an_app_in_the_tray_keeps_running_without_windows(cx: &mut TestAppContext) {
        let quits_without_tray = usize::from(cfg!(not(target_os = "macos")));

        cx.update(|cx| cx.set_tray_icon(icon([0x3f, 0xb9, 0x50, 0xff])).unwrap());
        let window = cx.add_window(|_, _| Empty);
        cx.update_window(window.into(), |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
        assert_eq!(cx.quit_requests(), 0, "the app stays in the tray");

        cx.update(|cx| cx.remove_tray_icon());
        let window = cx.add_window(|_, _| Empty);
        cx.update_window(window.into(), |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.quit_requests(), quits_without_tray);
    }

    // Quitting removes the icon, so Windows keeps no dead icon in the notification area.
    #[gpui::test]
    fn quitting_removes_the_tray_icon(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_tray_icon(icon([0xf8, 0x51, 0x49, 0xff])).unwrap());
        cx.update(|cx| cx.shutdown());
        assert_eq!(cx.tray_icon(), None);
        assert_eq!(cx.tray_icon_history().last(), Some(&None));
    }

    // Where there is no tray (the browser), showing an icon fails and the app keeps none.
    #[gpui::test]
    fn without_a_tray_no_icon_is_kept(cx: &mut TestAppContext) {
        cx.set_tray_supported(false);
        cx.update(|cx| {
            assert!(!cx.tray_icon_supported());
            assert!(cx.set_tray_icon(icon([0x3f, 0xb9, 0x50, 0xff])).is_err());
            assert!(cx.tray_icon().is_none());
        });
        assert!(cx.tray_icon_history().is_empty());
    }
}

#[cfg(test)]
mod notification_tests {
    use std::{cell::RefCell, rc::Rc};

    use crate::{
        NotificationPermission, SharedString, SystemNotificationAction, SystemNotificationResponse,
        TestAppContext,
    };

    type Responses = Rc<RefCell<Vec<Option<SharedString>>>>;

    fn show(cx: &mut TestAppContext, title: &str, responses: &Responses) -> SharedString {
        let responses = responses.clone();
        let title = title.to_string();
        cx.update(move |cx| {
            cx.show_notification(
                title,
                "Check that its MetaTrader terminal is open.",
                [SystemNotificationAction {
                    id: "open".into(),
                    label: "Open LAM ASM".into(),
                }],
                move |action, _cx| responses.borrow_mut().push(action),
            )
        })
    }

    // Astryx patch R48: a notification shown with a callback hears its own click, once; later
    // responses for it, and responses to other notifications, go to the app's handler.
    #[gpui::test]
    fn a_notification_reports_its_click_to_its_own_callback(cx: &mut TestAppContext) {
        let handled = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            cx.set_app_identity("com.lamasm.desktop", "LAM ASM");
            cx.on_system_notification_response({
                let handled = handled.clone();
                move |response, _cx| handled.borrow_mut().push(response)
            });
        });
        let responses = Responses::default();
        let tag = show(cx, "Demo stopped reporting", &responses);

        let shown = cx.shown_system_notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].tag, tag);
        assert_eq!(shown[0].title.as_ref(), "Demo stopped reporting");
        assert_eq!(shown[0].actions[0].id.as_ref(), "open");

        let other = show(cx, "Live is back", &Responses::default());
        assert_ne!(tag, other, "each notification has a tag of its own");

        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: tag.clone(),
            action_id: Some("open".into()),
        });
        assert_eq!(responses.borrow().as_slice(), &[Some("open".into())]);
        assert!(handled.borrow().is_empty());

        let again = SystemNotificationResponse {
            tag,
            action_id: None,
        };
        cx.simulate_system_notification_response(again.clone());
        let unknown = SystemNotificationResponse {
            tag: "from-an-earlier-run".into(),
            action_id: None,
        };
        cx.simulate_system_notification_response(unknown.clone());
        assert_eq!(responses.borrow().len(), 1, "a callback hears one response");
        assert_eq!(handled.borrow().as_slice(), &[again, unknown]);
    }

    // Dismissing a notification drops its callback; only the last 100 callbacks are kept.
    #[gpui::test]
    fn dismissed_and_old_notifications_lose_their_callbacks(cx: &mut TestAppContext) {
        let handled = Rc::new(RefCell::new(0));
        cx.update(|cx| {
            cx.set_app_identity("com.lamasm.desktop", "LAM ASM");
            cx.on_system_notification_response({
                let handled = handled.clone();
                move |_response, _cx| *handled.borrow_mut() += 1
            });
        });
        let responses = Responses::default();
        let dismissed = show(cx, "Dismissed", &responses);
        cx.update(|cx| cx.dismiss_system_notification(&dismissed))
            .detach();
        assert_eq!(
            cx.dismissed_system_notifications(),
            std::slice::from_ref(&dismissed)
        );
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: dismissed,
            action_id: None,
        });
        assert!(responses.borrow().is_empty());
        assert_eq!(*handled.borrow(), 1);

        let first = show(cx, "First", &responses);
        let mut last = first.clone();
        for index in 0..100 {
            last = show(cx, &format!("Notification {index}"), &responses);
        }
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: first,
            action_id: None,
        });
        assert!(
            responses.borrow().is_empty(),
            "the oldest callback was dropped"
        );
        assert_eq!(*handled.borrow(), 2);
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: last,
            action_id: None,
        });
        assert_eq!(responses.borrow().as_slice(), &[None]);
    }

    // The app asks the platform for permission and hears its answer.
    #[gpui::test]
    async fn permission_is_asked_of_the_platform(cx: &mut TestAppContext) {
        let granted = cx.update(|cx| cx.request_notification_permission()).await;
        assert_eq!(granted, NotificationPermission::Granted);
        cx.set_notification_permission(NotificationPermission::Denied);
        let denied = cx.update(|cx| cx.request_notification_permission()).await;
        assert_eq!(denied, NotificationPermission::Denied);
        assert_eq!(cx.notification_permission_requests(), 2);
    }
}
