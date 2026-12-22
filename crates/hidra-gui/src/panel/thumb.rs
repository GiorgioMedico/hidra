//! The thumb wheel page: what each side does, and a link to the rest of its settings.

use super::actions::{Target, control_target, list_page};
use super::{Control, Scope, body, chrome};
use crate::action_editor::EditorCtx;
use crate::pointer::Side;
use crate::summary::action_summary;
use adw::prelude::*;
use hidra_config::lang::{Text, tr, txt};
use hidra_config::{Action, DeviceView};
use std::rc::Rc;

const UNBOUND: Text = txt("Default");
const SIDES: [(Side, Text, Text); 2] = [
    (Side::Left, txt("Left action"), txt("Thumb wheel: left")),
    (Side::Right, txt("Right action"), txt("Thumb wheel: right")),
];

fn side_summary(scope: &Scope, side: Side) -> String {
    match scope.current(Control::ThumbSide(side)) {
        Action::Default => UNBOUND.tr().into(),
        a => action_summary(&a),
    }
}

/// The action list of one side: `Default` unbinds it, no sequence (the daemon rejects
/// both a sequence and `default` inside a thumb wheel side, and `Default` is sent as
/// an unbound side).
fn side_target(scope: &Scope, view: &DeviceView, side: Side) -> Target {
    let ctx = EditorCtx {
        allow_sequence: false,
        allow_default: true,
        ..EditorCtx::of(view)
    };
    let title = SIDES.iter().find(|s| s.0 == side).map_or("", |s| s.2.tr());
    Target {
        back_to: scope.visible(),
        ..control_target(scope, title, ctx, Control::ThumbSide(side))
    }
}

pub fn push_side(scope: &Scope, view: &DeviceView, side: Side) {
    scope.push(&list_page(scope, &side_target(scope, view, side), false));
}

pub fn page(scope: &Scope, view: &DeviceView) -> adw::NavigationPage {
    let content = body();
    let group = adw::PreferencesGroup::builder()
        .title(tr("When you turn the thumb wheel"))
        .build();
    let mut summaries = Vec::new();
    for (side, title, _) in SIDES {
        let value = gtk::Label::builder().css_classes(["dim-label"]).build();
        let row = adw::ActionRow::builder()
            .title(title.tr())
            .activatable(true)
            .build();
        row.add_suffix(&value);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let (scope, id) = (scope.clone(), view.id.clone());
        row.connect_activated(move |_| {
            // The list is for the device the panel was opened for, as the daemon holds it now.
            if let Some(v) = scope.view().filter(|v| v.id == id) {
                push_side(&scope, &v, side);
            }
        });
        group.add(&row);
        summaries.push((side, value));
    }
    content.append(&group);
    content.append(&pointer_link(scope));
    let update = {
        let scope = scope.clone();
        Rc::new(move || {
            for (side, label) in &summaries {
                label.set_label(&side_summary(&scope, *side));
            }
        })
    };
    update();
    let again = Rc::downgrade(&update);
    scope.on_refresh(move || {
        again.upgrade().is_some_and(|f| {
            f();
            true
        })
    });
    let p = chrome(&scope.label, &content, Some(scope));
    p.connect_hidden(move |_| {
        let _ = &update;
    });
    p
}

/// The rest of the thumb wheel (direction, clicks per action) lives on the Pointer page.
fn pointer_link(scope: &Scope) -> adw::PreferencesGroup {
    let row = adw::ActionRow::builder()
        .title(tr("Pointer and scrolling"))
        .subtitle(tr("Direction and clicks per action"))
        .activatable(true)
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    let scope = scope.clone();
    row.connect_activated(move |_| {
        scope.close();
        scope.open_pointer();
    });
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    group
}
