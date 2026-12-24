mod action_editor;
mod app_picker;
mod apps_bar;
mod battery;
mod buttons;
mod client;
mod debounce;
mod down;
mod easy_switch;
mod gestures;
mod home;
mod keys;
mod layout;
mod login_files;
mod menu;
mod messages;
mod nav;
#[cfg(test)]
mod p2p;
mod pair_dialog;
mod panel;
mod picture;
mod pointer;
mod profile;
mod queue;
mod receiver_dialog;
mod rows;
mod service;
mod shell;
mod slider;
mod summary;
mod timing;
mod unmanaged;
mod window;

use adw::glib;
use adw::prelude::*;

const APP_ID: &str = "io.github.giorgiomedico.Hidra";

fn main() -> glib::ExitCode {
    timing::start();
    // Before any GTK call: `--version` must work without a display.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("hidra {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| {
        timing::mark("GTK ready");
        window::load_css();
    });
    app.connect_activate(window::present);
    app.run()
}
