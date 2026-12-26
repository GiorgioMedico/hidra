//! The question before an import: what is in the file, and merge, replace or cancel.

use super::shown::{Line, Summary, listing, pieces};
use adw::prelude::*;
use gtk::pango;
use hidra_config::lang::{tr, trf};

const LIST_MAX_HEIGHT: i32 = 200;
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
        tr(
            "Merge keeps the buttons, settings and application profiles that are not in the file. Replace removes them."
        )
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
    if risky || !summary.left_out.is_empty() {
        dialog.set_extra_child(Some(&details(summary)));
    }
    if !risky {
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

/// What the file would do by itself (the commands, and a note about key sequences), and what
/// of it is not brought over.
fn details(summary: &Summary) -> gtk::Box {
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
    if !summary.left_out.is_empty() {
        view.append(&warning(tr("Not brought over:")));
        view.append(&left_out_list(&summary.left_out));
    }
    view
}

/// A line each, as plain text.
fn left_out_list(lines: &[String]) -> gtk::ScrolledWindow {
    let list = column();
    for line in lines {
        let item = gtk::Label::builder()
            .label(line)
            .use_markup(false)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .max_width_chars(COMMAND_WIDTH_CHARS)
            .xalign(0.0)
            .build();
        list.append(&item);
    }
    scrolling(&list)
}

fn column() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(SPACING)
        .margin_top(SPACING)
        .margin_bottom(SPACING)
        .margin_start(SPACING)
        .margin_end(SPACING)
        .build()
}

/// A box that scrolls and always shows its scrollbar.
fn scrolling(list: &gtk::Box) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .child(list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .overlay_scrolling(false)
        .max_content_height(LIST_MAX_HEIGHT)
        .propagate_natural_height(true)
        .css_classes(["card"])
        .build()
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

/// Every command, numbered.
fn commands_list(commands: &[String]) -> gtk::ScrolledWindow {
    let list = column();
    for line in listing(commands) {
        match line {
            Line::Command(text) => pieces(&text)
                .iter()
                .for_each(|p| list.append(&label(p, false))),
            Line::Cut(text) => list.append(&label(&text, true)),
        }
    }
    scrolling(&list)
}
