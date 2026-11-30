//! A page for checking Astryx patches R44 to R46 in a real browser (`check.mjs` drives it in
//! headless Chrome): an accessibility tree mirrored into ARIA DOM, credential fields as real
//! inputs in a form, and a DOM element hosted at an element's bounds.

use std::{borrow::Cow, cell::RefCell};

use accesskit::Live;
use gpui::{
    App, AppContext as _, Bounds, Context, CredentialField, CredentialPurpose, FocusHandle,
    InteractiveElement, IntoElement, ParentElement, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Toggled, Window, WindowBounds, WindowOptions, canvas, div,
    dom_host, prelude::FluentBuilder as _, px, rgb, size,
};
use wasm_bindgen::prelude::*;

thread_local! {
    /// The page's state as JSON, written at each render, for the check to read.
    static STATE: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The page's state as JSON: what GPUI holds, for the check to compare with the DOM.
#[wasm_bindgen]
pub fn state() -> String {
    STATE.with(|state| state.borrow().clone())
}

struct Page {
    saves: usize,
    remember: bool,
    details_open: bool,
    cover: bool,
    show_host: bool,
    show_form: bool,
    last_key: SharedString,
    email: SharedString,
    password: SharedString,
    save: FocusHandle,
    remember_focus: FocusHandle,
    email_focus: FocusHandle,
    password_focus: FocusHandle,
    host_focus: FocusHandle,
    search_focus: FocusHandle,
    scroll: ScrollHandle,
}

impl Page {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            saves: 0,
            remember: false,
            details_open: false,
            cover: false,
            show_host: true,
            show_form: true,
            last_key: SharedString::default(),
            email: "alice@example.com".into(),
            password: SharedString::default(),
            save: cx.focus_handle(),
            remember_focus: cx.focus_handle(),
            email_focus: cx.focus_handle(),
            password_focus: cx.focus_handle(),
            host_focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn field(
        &self,
        id: &'static str,
        label: &'static str,
        role: Role,
        purpose: CredentialPurpose,
        focus: FocusHandle,
        top: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let value = match purpose {
            CredentialPurpose::CurrentPassword => self.password.clone(),
            _ => self.email.clone(),
        };
        let shown: SharedString = if purpose.is_secret() {
            "\u{2022}".repeat(value.chars().count()).into()
        } else {
            value.clone()
        };
        let entity = cx.entity();
        let field_focus = focus.clone();
        let painted_value = value.clone();
        div()
            .id(id)
            .role(role)
            .aria_label(label)
            .aria_value(value)
            .aria_required(true)
            .track_focus(&focus)
            .absolute()
            .left(px(40.))
            .top(px(top))
            .w(px(240.))
            .h(px(32.))
            .border_1()
            .border_color(rgb(0x888888))
            .bg(rgb(0xffffff))
            .px(px(6.))
            .child(div().aria_hidden(true).child(shown))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let entity = entity.clone();
                        let end = painted_value.encode_utf16().count();
                        window.paint_credential_field(
                            bounds,
                            CredentialField::new(
                                purpose,
                                field_focus.clone(),
                                painted_value.clone(),
                                move |input, _, cx| {
                                    entity.update(cx, |page, cx| {
                                        match purpose {
                                            CredentialPurpose::CurrentPassword => {
                                                page.password = input.value.clone().into()
                                            }
                                            _ => page.email = input.value.clone().into(),
                                        }
                                        cx.notify();
                                    });
                                },
                            )
                            .form("sign-in")
                            .selection(end..end),
                        );
                    },
                )
                .absolute()
                .left_0()
                .top_0()
                .size_full(),
            )
    }
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = [
            ("save", &self.save),
            ("remember", &self.remember_focus),
            ("email", &self.email_focus),
            ("password", &self.password_focus),
            ("host", &self.host_focus),
            ("search", &self.search_focus),
        ]
        .into_iter()
        .find(|(_, focus)| focus.is_focused(window))
        .map(|(name, _)| name)
        .unwrap_or("");
        STATE.with(|state| {
            *state.borrow_mut() = format!(
                "{{\"saves\":{},\"remember\":{},\"detailsOpen\":{},\"cover\":{},\"showHost\":{},\"showForm\":{},\"lastKey\":{:?},\"email\":{:?},\"password\":{:?},\"focused\":{:?},\"scrollY\":{}}}",
                self.saves,
                self.remember,
                self.details_open,
                self.cover,
                self.show_host,
                self.show_form,
                self.last_key.as_ref(),
                self.email.as_ref(),
                self.password.as_ref(),
                focused,
                -f32::from(self.scroll.offset().y),
            );
        });

        let email = self.field(
            "email",
            "Email",
            Role::TextInput,
            CredentialPurpose::EmailUsername,
            self.email_focus.clone(),
            200.,
            cx,
        );
        let password = self.field(
            "password",
            "Password",
            Role::PasswordInput,
            CredentialPurpose::CurrentPassword,
            self.password_focus.clone(),
            244.,
            cx,
        );

        div()
            .id("root")
            .size_full()
            .relative()
            .bg(rgb(0xf4f4f8))
            .font_family("IBM Plex Sans")
            .text_size(px(14.))
            .on_key_down(cx.listener(|page, event: &gpui::KeyDownEvent, _, cx| {
                page.last_key = event.keystroke.key.clone().into();
                cx.notify();
            }))
            .child(
                div()
                    .id("title")
                    .role(Role::Heading)
                    .aria_level(1)
                    .absolute()
                    .left(px(40.))
                    .top(px(20.))
                    .child("Sign in"),
            )
            .child(
                div()
                    .id("save")
                    .role(Role::Button)
                    .track_focus(&self.save)
                    .absolute()
                    .left(px(40.))
                    .top(px(60.))
                    .w(px(120.))
                    .h(px(32.))
                    .bg(rgb(0x3355dd))
                    .text_color(rgb(0xffffff))
                    .child("Save")
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.saves += 1;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("remember")
                    .role(Role::CheckBox)
                    .aria_toggled(if self.remember {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .aria_required(true)
                    .aria_description("Keeps you signed in on this device")
                    .track_focus(&self.remember_focus)
                    .absolute()
                    .left(px(180.))
                    .top(px(60.))
                    .w(px(160.))
                    .h(px(32.))
                    .child("Remember me")
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.remember = !page.remember;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("disclosure")
                    .role(Role::Button)
                    .aria_expanded(self.details_open)
                    .aria_controls(["details"])
                    .absolute()
                    .left(px(360.))
                    .top(px(60.))
                    .w(px(120.))
                    .h(px(32.))
                    .child("Details")
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.details_open = !page.details_open;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("details")
                    .aria_id("details")
                    .role(Role::Region)
                    .aria_label("Details")
                    .absolute()
                    .left(px(500.))
                    .top(px(60.))
                    .w(px(200.))
                    .h(px(32.))
                    .when(self.details_open, |this| {
                        this.child("More about signing in")
                    }),
            )
            .child(
                div()
                    .id("status")
                    .role(Role::Status)
                    .aria_live(Live::Polite)
                    .aria_atomic(true)
                    .absolute()
                    .left(px(40.))
                    .top(px(110.))
                    .w(px(300.))
                    .h(px(24.))
                    .child(format!("Saved {} times", self.saves)),
            )
            .child(
                div()
                    .id("cover-toggle")
                    .role(Role::Button)
                    .absolute()
                    .left(px(40.))
                    .top(px(150.))
                    .w(px(140.))
                    .h(px(32.))
                    .child("Toggle cover")
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.cover = !page.cover;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("host-toggle")
                    .role(Role::Button)
                    .absolute()
                    .left(px(200.))
                    .top(px(150.))
                    .w(px(140.))
                    .h(px(32.))
                    .child("Toggle picker")
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.show_host = !page.show_host;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("form-toggle")
                    .role(Role::Button)
                    .absolute()
                    .left(px(360.))
                    .top(px(150.))
                    .w(px(140.))
                    .h(px(32.))
                    .child("Toggle form")
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.show_form = !page.show_form;
                        cx.notify();
                    })),
            )
            .when(self.show_form, |this| this.child(email).child(password))
            // A text field that is no credential, with a list whose option is its active
            // descendant while it has the focus.
            .child(
                div()
                    .id("search")
                    .role(Role::EditableComboBox)
                    .aria_label("Search")
                    .aria_expanded(true)
                    .aria_controls(["fruits"])
                    .track_focus(&self.search_focus)
                    .absolute()
                    .left(px(520.))
                    .top(px(200.))
                    .w(px(200.))
                    .h(px(32.))
                    .bg(rgb(0xffffff)),
            )
            .child(
                div()
                    .id("fruits")
                    .aria_id("fruits")
                    .role(Role::ListBox)
                    .aria_label("Fruits")
                    .absolute()
                    .left(px(520.))
                    .top(px(236.))
                    .w(px(200.))
                    .h(px(64.))
                    .child(
                        div()
                            .id("apple")
                            .role(Role::ListBoxOption)
                            .aria_selected(true)
                            .aria_active_descendant_of(&self.search_focus)
                            .h(px(32.))
                            .child("Apple"),
                    )
                    .child(
                        div()
                            .id("pear")
                            .role(Role::ListBoxOption)
                            .aria_selected(false)
                            .h(px(32.))
                            .child("Pear"),
                    ),
            )
            .child(
                div()
                    .id("scroller")
                    .role(Role::ScrollView)
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .absolute()
                    .left(px(40.))
                    .top(px(300.))
                    .w(px(300.))
                    .h(px(120.))
                    .bg(rgb(0xe0e0e8))
                    .child(div().h(px(40.)).child("Above the picker"))
                    .when(self.show_host, |this| {
                        this.child(
                            dom_host("picker")
                                .track_focus(&self.host_focus)
                                .aria_label("Colour")
                                .ml(px(10.))
                                .w(px(160.))
                                .h(px(40.)),
                        )
                    })
                    .child(div().h(px(300.)).child("Below the picker")),
            )
            .when(self.cover, |this| {
                this.child(
                    div()
                        .id("cover")
                        .absolute()
                        .left(px(130.))
                        .top(px(330.))
                        .w(px(200.))
                        .h(px(100.))
                        .bg(rgb(0xdd3333)),
                )
            })
    }
}

fn main() {
    gpui_platform::web_init();
    // The DOM element the picker's host shows: the browser's own colour picker.
    let document = web_sys::window()
        .and_then(|window| window.document())
        .expect("a document");
    let picker = document.create_element("input").expect("an input");
    picker.set_attribute("type", "color").ok();
    picker.set_attribute("aria-label", "Colour").ok();
    picker.set_attribute("value", "#3355dd").ok();
    picker.set_id("picker-input");
    picker
        .set_attribute(
            "style",
            "width:100%;height:100%;margin:0;padding:0;border:0",
        )
        .ok();
    gpui_web::dom_host::register("picker", &picker);

    gpui_platform::single_threaded_web().run(|cx: &mut App| {
        cx.text_system()
            .add_fonts(vec![Cow::Borrowed(include_bytes!(
                "../../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"
            ))])
            .expect("the font loads");
        let bounds = Bounds::centered(None, size(px(900.), px(600.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(Page::new),
        )
        .expect("the window opens");
        cx.activate(true);
    });
}
