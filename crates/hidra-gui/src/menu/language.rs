//! The language rows of the main menu: the session's language, then every language Hidra has,
//! in its own words. Choosing one rebuilds the window, so the rows never change by themselves.

use adw::prelude::*;
use hidra_config::lang::{Choice, languages, load_choice, tr};

const HEADING_MARGIN: i32 = 6;
const ROW_SPACING: i32 = 12;

/// `on_choose` gets a language other than the saved one.
pub fn section(on_choose: impl Fn(Choice) + Clone + 'static) -> gtk::Box {
    let heading = gtk::Label::builder()
        .label(tr("Language"))
        .xalign(0.0)
        .margin_top(HEADING_MARGIN)
        .css_classes(["heading"])
        .build();
    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["card", "menu-choices"])
        .accessible_role(gtk::AccessibleRole::RadioGroup)
        .build();
    list.update_property(&[gtk::accessible::Property::Label(tr("Language"))]);
    let saved = load_choice();
    let system = (Choice::System, tr("System language"));
    let own = languages().map(|(code, name)| (Choice::Code(code), name));
    for (choice, name) in std::iter::once(system).chain(own) {
        let row = choice_row(name, choice == saved);
        if choice != saved {
            let on_choose = on_choose.clone();
            row.connect_clicked(move |_| on_choose(choice));
        }
        list.append(&row);
    }
    let section = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(HEADING_MARGIN)
        .build();
    section.append(&heading);
    section.append(&list);
    section
}

/// A button that a screen reader sees as a radio button.
fn choice_row(name: &str, chosen: bool) -> gtk::Button {
    let content = gtk::Box::builder().spacing(ROW_SPACING).build();
    content.append(
        &gtk::Label::builder()
            .label(name)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    content.append(
        &gtk::Image::builder()
            .icon_name("object-select-symbolic")
            .visible(chosen)
            .build(),
    );
    let row = gtk::Button::builder()
        .child(&content)
        .css_classes(["flat"])
        .accessible_role(gtk::AccessibleRole::Radio)
        .build();
    row.update_property(&[gtk::accessible::Property::Label(name)]);
    let checked = if chosen {
        gtk::AccessibleTristate::True
    } else {
        gtk::AccessibleTristate::False
    };
    row.update_state(&[gtk::accessible::State::Checked(checked)]);
    row
}
