//! The question before an import: what is in the file, and merge, replace or cancel.

use super::shown::{Line, Summary, listing, pieces};
use adw::prelude::*;
use gtk::pango;
use hidra_config::lang::{tr, trf};

const COMMANDS_MAX_HEIGHT: i32 = 200;
const COMMAND_WIDTH_CHARS: i32 = 40;
const SPACING: i32 = 6;

pub const CANCEL: &str = "cancel";
pub const MERGE: &str = "merge";
pub const REPLACE: &str = "replace";

/// "Import these settings?" With commands or key sequences in the file it starts on Cancel.
pub fn question(summary: &Summary) -> adw::AlertDialog {
    let risky = !summary.commands.is_empty() || summary.key_sequences;
    let body = format!(
        "{}\n\n{}",
        trf("Settings for: {devices}", &[("devices", &summary.devices)]),
        tr("Merge keeps the buttons and settings that are not in the file.")
    );
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Import these settings?"))
        .heading_use_markup(false)
        .body(body)
        .body_use_markup(false)
        .close_response(CANCEL)
        .default_response(if risky { CANCEL } else { MERGE })
        .build();
    dialog.add_responses(&[
        (CANCEL, tr("Cancel")),
        (MERGE, tr("Merge")),
        (REPLACE, tr("Replace")),
    ]);
    dialog.set_response_appearance(REPLACE, adw::ResponseAppearance::Destructive);
    if risky {
        dialog.set_extra_child(Some(&warnings(summary)));
    } else {
        dialog.set_response_appearance(MERGE, adw::ResponseAppearance::Suggested);
    }
    dialog
}

fn warning(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["heading"])
        .build()
}

/// What the file would do by itself: the commands, and a note about key sequences.
fn warnings(summary: &Summary) -> gtk::Box {
    let view = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(SPACING)
        .build();
    if !summary.commands.is_empty() {
        view.append(&warning(tr(
            "These commands will run when you press the buttons. Import them only if you trust the file:",
        )));
        view.append(&commands_list(&summary.commands));
    }
    if summary.key_sequences {
        view.append(&warning(tr(
            "This file has sequences that press keys by themselves. Import them only if you trust the file.",
        )));
    }
    view
}

/// One run of a command as selectable plain text; a cut mark stands out.
fn label(text: &str, cut: bool) -> gtk::Label {
    // A hyphen at a break would look like part of the command.
    let attributes = pango::AttrList::new();
    attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    gtk::Label::builder()
        .attributes(&attributes)
        .label(text)
        .use_markup(false)
        .selectable(true)
        // Focused, it would start with all of its text selected.
        .focusable(false)
        .wrap(true)
        .wrap_mode(pango::WrapMode::Char)
        .max_width_chars(COMMAND_WIDTH_CHARS)
        .xalign(0.0)
        .css_classes(if cut { ["heading"] } else { ["monospace"] })
        .build()
}

/// Every command, numbered, in a box that scrolls and always shows its scrollbar.
fn commands_list(commands: &[String]) -> gtk::ScrolledWindow {
    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(SPACING)
        .margin_top(SPACING)
        .margin_bottom(SPACING)
        .margin_start(SPACING)
        .margin_end(SPACING)
        .build();
    for line in listing(commands) {
        match line {
            Line::Command(text) => pieces(&text)
                .iter()
                .for_each(|p| list.append(&label(p, false))),
            Line::Cut(text) => list.append(&label(&text, true)),
        }
    }
    gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .overlay_scrolling(false)
        .max_content_height(COMMANDS_MAX_HEIGHT)
        .propagate_natural_height(true)
        .css_classes(["card"])
        .build()
}
