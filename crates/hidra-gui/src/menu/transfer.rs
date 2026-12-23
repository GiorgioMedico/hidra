//! The settings file rows of the main menu: export to a file, import from one.

use adw::prelude::*;
use hidra_config::lang::{Text, txt};

const HEADING_MARGIN: i32 = 6;
const EXPORT: Text = txt("Export settings…");
const IMPORT: Text = txt("Import settings…");

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    Export,
    Import,
}

/// Two rows. `on_pick` gets the one clicked; `enabled` is false where there is no service to
/// ask.
pub fn section(enabled: bool, on_pick: impl Fn(Pick) + Clone + 'static) -> gtk::Box {
    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["card", "menu-choices"])
        .sensitive(enabled)
        .build();
    for (pick, text) in [(Pick::Export, EXPORT), (Pick::Import, IMPORT)] {
        let row = gtk::Button::builder()
            .child(&gtk::Label::builder().label(text.tr()).xalign(0.0).build())
            .css_classes(["flat"])
            .build();
        let on_pick = on_pick.clone();
        row.connect_clicked(move |_| on_pick(pick));
        list.append(&row);
    }
    let section = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(HEADING_MARGIN)
        .build();
    section.append(&list);
    section
}
