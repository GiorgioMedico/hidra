//! The settings file rows of the main menu: export to a file, import from one, and from
//! logiops' where it is on this computer.

use adw::prelude::*;
use hidra_config::lang::{Text, txt};
use std::ffi::OsString;
use std::path::PathBuf;

const HEADING_MARGIN: i32 = 6;
const EXPORT: Text = txt("Export settings…");
const IMPORT: Text = txt("Import settings…");
const LOGIOPS: Text = txt("Import from logiops");
const LOGID_CFG: &str = "/etc/logid.cfg";
/// Another file in place of logiops', so tests and screenshots do not read the real one.
const LOGID_CFG_ENV: &str = "HIDRA_LOGID_CFG";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    Export,
    Import,
    Logiops,
}

/// Where logiops reads its settings.
pub fn logid_path() -> PathBuf {
    path_or_default(std::env::var_os(LOGID_CFG_ENV))
}

fn path_or_default(set: Option<OsString>) -> PathBuf {
    set.map_or_else(|| LOGID_CFG.into(), PathBuf::from)
}

/// The rows. `on_pick` gets the one clicked; `enabled` is false where there is no service to
/// ask. The one of logiops is there when its file is, looked at each time the menu opens.
pub fn section(enabled: bool, on_pick: impl Fn(Pick) + Clone + 'static) -> gtk::Box {
    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["card", "menu-choices"])
        .sensitive(enabled)
        .build();
    let add = |pick, text: Text| {
        let row = gtk::Button::builder()
            .child(&gtk::Label::builder().label(text.tr()).xalign(0.0).build())
            .css_classes(["flat"])
            .build();
        let on_pick = on_pick.clone();
        row.connect_clicked(move |_| on_pick(pick));
        list.append(&row);
        row
    };
    add(Pick::Export, EXPORT);
    add(Pick::Import, IMPORT);
    let logiops = add(Pick::Logiops, LOGIOPS);
    let section = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(HEADING_MARGIN)
        .build();
    section.append(&list);
    section.connect_map(move |_| logiops.set_visible(logid_path().is_file()));
    section
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logiops_settings_are_where_logiops_has_them_unless_said() {
        assert_eq!(path_or_default(None), PathBuf::from("/etc/logid.cfg"));
        let other = path_or_default(Some("/tmp/x.cfg".into()));
        assert_eq!(other, PathBuf::from("/tmp/x.cfg"));
    }
}
