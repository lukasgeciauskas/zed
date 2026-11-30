//! Tests of platform elements over the window (Astryx patches R45 and R46).

use crate::{
    Bounds, Context, CredentialField, CredentialInput, CredentialPurpose, DomOverlayEvent,
    DomOverlayKind, FocusHandle, InteractiveElement, IntoElement, ParentElement, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, TestAppContext, VisualTestContext, Window,
    canvas, credential_overlay_id, div, dom_host, dom_host_overlay_id, point,
    prelude::FluentBuilder as _, px, rgb, size,
};

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<crate::Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

struct SignIn {
    focus: FocusHandle,
    value: SharedString,
    inputs: Vec<CredentialInput>,
}

impl Render for SignIn {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.focus.clone();
        let value = self.value.clone();
        let entity = cx.entity();
        div().size_full().child(
            div()
                .id("password")
                .role(Role::PasswordInput)
                .aria_label("Password")
                .track_focus(&self.focus)
                .absolute()
                .left(px(20.))
                .top(px(30.))
                .w(px(200.))
                .h(px(32.))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            window.paint_credential_field(
                                bounds,
                                CredentialField::new(
                                    CredentialPurpose::CurrentPassword,
                                    focus,
                                    value,
                                    move |input, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.value = input.value.clone().into();
                                            this.inputs.push(input.clone());
                                            cx.notify();
                                        });
                                    },
                                )
                                .form("sign-in")
                                .selection(1..2),
                            );
                        },
                    )
                    .size_full(),
                ),
        )
    }
}

fn sign_in(cx: &mut TestAppContext) -> (crate::Entity<SignIn>, &mut VisualTestContext) {
    let (view, cx) = cx.add_window_view(|_, cx| SignIn {
        focus: cx.focus_handle(),
        value: "hunter2".into(),
        inputs: Vec::new(),
    });
    cx.run_until_parked();
    (view, cx)
}

// Astryx patch R45: a credential field painted this frame reaches the platform, with its
// purpose, form, text, selection and focus, and its accessibility node once there is a tree.
#[crate::test]
fn a_credential_field_reaches_the_platform(cx: &mut TestAppContext) {
    let (view, cx) = sign_in(cx);
    let focus = view.read_with(cx, |view, _| view.focus.clone());
    let overlays = cx.dom_overlays();
    assert_eq!(overlays.len(), 1);
    let overlay = &overlays[0];
    assert_eq!(overlay.id, credential_overlay_id(&focus));
    assert_eq!(overlay.bounds, rect(20., 30., 200., 32.));
    assert_eq!(overlay.clip, overlay.bounds);
    assert!(overlay.covered.is_empty());
    assert_eq!(overlay.opacity, 1.);
    assert!(!overlay.focused);
    assert_eq!(overlay.a11y_node, None, "no tree, no node");
    assert_eq!(
        overlay.kind,
        DomOverlayKind::Credential {
            purpose: CredentialPurpose::CurrentPassword,
            form: "sign-in".into(),
            value: "hunter2".into(),
            selection: 1..2,
            label: None,
            disabled: false,
        }
    );

    cx.update(|window, cx| window.focus(&focus, cx));
    cx.run_until_parked();
    assert!(
        cx.dom_overlays()[0].focused,
        "focusing the field focuses it"
    );

    assert!(cx.activate_accessibility());
    draw(cx);
    let tree = cx.accessibility_tree().expect("a tree");
    let (node, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::PasswordInput)
        .expect("the field's node");
    assert_eq!(cx.dom_overlays()[0].a11y_node, Some(node.0));
}

// Astryx patch R45: what the real field changes on its own (autofill) reaches the field's
// listener, and its focus focuses the field.
#[crate::test]
fn autofill_and_focus_reach_the_field(cx: &mut TestAppContext) {
    let (view, cx) = sign_in(cx);
    let focus = view.read_with(cx, |view, _| view.focus.clone());
    let id = credential_overlay_id(&focus);
    let input = CredentialInput {
        value: "correct horse".into(),
        selection: 13..13,
    };
    assert!(cx.simulate_dom_overlay_event(DomOverlayEvent::Input {
        id,
        input: input.clone(),
    }));
    view.read_with(cx, |view, _| {
        assert_eq!(view.value.as_ref(), "correct horse");
        assert_eq!(view.inputs, [input]);
    });
    let DomOverlayKind::Credential { value, .. } = &cx.dom_overlays()[0].kind else {
        panic!("a credential field");
    };
    assert_eq!(value.as_ref(), "correct horse", "the new text goes back");

    assert!(!cx.update(|window, _| focus.is_focused(window)));
    assert!(cx.simulate_dom_overlay_event(DomOverlayEvent::Focus(id)));
    assert!(cx.update(|window, _| focus.is_focused(window)));
    assert!(cx.dom_overlays()[0].focused);

    // An event for an element no longer painted is ignored.
    assert!(cx.simulate_dom_overlay_event(DomOverlayEvent::Input {
        id: dom_host_overlay_id("gone"),
        input: CredentialInput {
            value: "x".into(),
            selection: 0..0,
        },
    }));
    view.read_with(cx, |view, _| assert_eq!(view.inputs.len(), 1));
}

// Astryx patches R45 and R46: the platform is given its elements only when they change.
#[crate::test]
fn overlays_are_given_only_when_they_change(cx: &mut TestAppContext) {
    let (view, cx) = sign_in(cx);
    let updates = cx.dom_overlay_updates();
    assert!(updates > 0);
    draw(cx);
    draw(cx);
    assert_eq!(cx.dom_overlay_updates(), updates);
    view.update(cx, |view, cx| {
        view.value = "changed".into();
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(cx.dom_overlay_updates(), updates + 1);
}

struct Host {
    show: bool,
    cover: bool,
    focus: FocusHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .child(
                div()
                    .id("scroller")
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .w(px(300.))
                    .h(px(100.))
                    .overflow_hidden()
                    .when(self.show, |this| {
                        this.child(
                            dom_host("turnstile")
                                .track_focus(&self.focus)
                                .absolute()
                                .left(px(10.))
                                .top(px(60.))
                                .w(px(100.))
                                .h(px(65.))
                                .bg(rgb(0xeeeeee)),
                        )
                    }),
            )
            .when(self.cover, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(60.))
                        .top(px(70.))
                        .w(px(100.))
                        .h(px(100.))
                        .bg(rgb(0xff0000)),
                )
            })
            // Transparent: it covers nothing.
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .w(px(500.))
                    .h(px(500.)),
            )
    }
}

// Astryx patch R46: a DOM host reaches the platform at its bounds, clipped by its
// ancestors, with what is painted over it after it; it leaves when it isn't painted, and its
// focus and accessibility node go with it.
#[crate::test]
fn a_dom_host_is_clipped_and_covered(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| Host {
        show: true,
        cover: false,
        focus: cx.focus_handle(),
    });
    cx.run_until_parked();
    let overlays = cx.dom_overlays();
    assert_eq!(overlays.len(), 1);
    assert_eq!(overlays[0].id, dom_host_overlay_id("turnstile"));
    assert_eq!(
        overlays[0].kind,
        DomOverlayKind::Host {
            name: "turnstile".into()
        }
    );
    assert_eq!(overlays[0].bounds, rect(10., 60., 100., 65.));
    assert_eq!(
        overlays[0].clip,
        rect(10., 60., 100., 40.),
        "the scroller clips it"
    );
    assert!(
        overlays[0].covered.is_empty(),
        "its own background and a transparent box don't cover it"
    );

    view.update(cx, |view, cx| {
        view.cover = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(cx.dom_overlays()[0].covered, [rect(60., 70., 50., 30.)]);

    let focus = view.read_with(cx, |view, _| view.focus.clone());
    assert!(
        cx.simulate_dom_overlay_event(DomOverlayEvent::Focus(dom_host_overlay_id("turnstile")))
    );
    assert!(cx.update(|window, _| focus.is_focused(window)));
    assert!(cx.dom_overlays()[0].focused);

    assert!(cx.activate_accessibility());
    draw(cx);
    let tree = cx.accessibility_tree().expect("a tree");
    let (node, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::GenericContainer)
        .expect("the host's node");
    assert_eq!(cx.dom_overlays()[0].a11y_node, Some(node.0));

    view.update(cx, |view, cx| {
        view.show = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.dom_overlays().is_empty());
}
