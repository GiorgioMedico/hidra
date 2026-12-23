//! The line of edits to the daemon. Each edit is a function of the device as the daemon
//! holds it when the edit's turn comes: the next one starts after the previous call was
//! answered and the device read again, so two quick choices both survive and the last
//! one wins. A settings import takes its turn in the same line: edits made before it are
//! sent first, and edits made after it are worked out from the imported values.

use super::Ui;
use super::profiles::AppsJob;
use super::shared::Shared;
use super::transfer::Import;
use crate::panel::{Edit, Notice, Request};
use crate::queue::drain;
use adw::glib;
use hidra_config::lang::{Text, txt};
use serde_json::Value;
use std::rc::Rc;

const UNDO_LABEL: Text = txt("Undo");

pub enum Job {
    Edit {
        id: String,
        edit: Edit,
    },
    Import(Import),
    /// Adds, removes or brings back an application profile.
    Apps(AppsJob),
    /// Puts back what the last import changed.
    UndoImport,
}

/// An edit that sends `overlay` as it is, to the default profile.
pub fn settings(overlay: Value) -> Edit {
    Box::new(move |_| Some(Request::Set(overlay, None)))
}

impl Shared {
    /// Puts an edit of device `id` at the end of the line.
    pub fn enqueue(self: &Rc<Self>, id: &str, edit: Edit) {
        let id = id.to_string();
        self.push(Job::Edit { id, edit });
    }

    /// Puts a job at the end of the line.
    pub(super) fn push(self: &Rc<Self>, job: Job) {
        let first = self.edits.borrow_mut().push(job);
        if let Some(job) = first {
            let line = self.clone();
            glib::spawn_future_local(async move { line.drain(job).await });
        }
    }

    async fn drain(self: &Rc<Self>, first: Job) {
        drain(&self.edits, first, |job| self.run(job)).await;
        // The pages held back while edits were on their way catch up with the daemon.
        if let Some(ui) = self.current() {
            ui.panel.refresh();
        }
    }

    async fn run(self: &Rc<Self>, job: Job) {
        match job {
            Job::Edit { id, edit } => self.run_edit(&id, edit).await,
            Job::Import(import) => self.run_import(import).await,
            Job::Apps(job) => self.run_apps(job).await,
            Job::UndoImport => self.run_undo().await,
        }
    }

    async fn run_edit(self: &Rc<Self>, id: &str, edit: Edit) {
        let view = self.device(id);
        let Some(request) = view.and_then(|v| edit(&v)) else {
            return;
        };
        let Some(client) = self.client.get() else {
            return;
        };
        let sent = match &request {
            Request::Set(overlay, _) => client.set(id, overlay).await,
            Request::SetApp(app, overlay, _) => client.set_app(id, app, overlay).await,
            Request::ResetApp(app, fields) => client.reset_app(id, app, fields).await,
            Request::Threshold(v) => client.set_gesture_threshold(id, *v).await,
        };
        let Some(ui) = self.current() else { return };
        match sent {
            Ok(()) => ui.reread(id).await,
            Err(e) => return ui.set_failed(&e).await,
        }
        if let (Request::Set(_, Some(notice)) | Request::SetApp(_, _, Some(notice)), Some(ui)) =
            (request, self.current())
        {
            ui.notify(notice);
        }
        self.offer_login();
    }
}

impl Ui {
    /// The device as the daemon holds it after a change.
    pub(super) async fn reread(self: &Rc<Self>, id: &str) {
        let Some(client) = self.shared.client.get() else {
            return;
        };
        match client.device(id).await {
            Ok(device) => self.upsert(device),
            Err(_) => self.refresh().await,
        }
    }

    /// A toast for a change that went through, with an undo button if it has one.
    pub(super) fn notify(&self, notice: Notice) {
        let toast = adw::Toast::builder()
            .title(notice.text.as_str())
            .use_markup(false)
            .build();
        if let Some(undo) = notice.undo {
            toast.set_button_label(Some(UNDO_LABEL.tr()));
            toast.connect_button_clicked(move |_| undo());
        }
        if let Some(old) = self.last_notice.replace(Some(toast.clone())) {
            old.dismiss();
        }
        self.toasts.add_toast(toast);
    }
}
