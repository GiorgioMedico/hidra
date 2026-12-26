//! The settings file: export to a file the user picks, and import from one, or from logiops',
//! after asking what to do with it. The file is someone else's text: names and commands in it
//! are only ever shown as plain text, and it is read within a size limit.

use super::Ui;
use super::edits::Job;
use super::shared::Shared;
use crate::menu::{Pick, logid_path};
use crate::messages::{NOT_SETTINGS, import_refusal};
use crate::panel::Notice;
use adw::prelude::*;
use adw::{gio, glib};
use hidra_config::lang::{Text, tr, txt};
use hidra_config::{IMPORT_MAX_BYTES, parse_import};
use std::collections::BTreeMap;
use std::rc::Rc;

mod dialog;
mod logid;
mod shown;

use dialog::{MERGE, REPLACE, question};
use logid::{NOT_LOGID, converted};
use shown::{Summary, summarize};

const FILE_NAME: &str = "hidra-settings.toml";
const FILE_PATTERN: &str = "*.toml";
const LOGID_EXTENSION: &str = "cfg";
const LOGID_PATTERN: &str = "*.cfg";
const READ_CHUNK: usize = 64 * 1024;
/// What the import's one filter takes: a settings file of Hidra or of logiops.
const IMPORT_PATTERNS: [&str; 2] = [FILE_PATTERN, LOGID_PATTERN];

const EXPORTED: Text = txt("Settings exported");
const NOT_WRITTEN: Text = txt("The file could not be written.");
const NOT_READ: Text = txt("The file could not be read.");
const NO_SETTINGS: Text = txt("There are no settings to export yet.");
const IMPORTED: Text = txt("Settings imported");

/// One import, as a job of the line of edits.
pub struct Import {
    pub text: String,
    pub replace: bool,
}

/// What a file would send to the service.
#[derive(Debug, PartialEq)]
struct Texts {
    merge: String,
    /// `None`: the same.
    replace: Option<String>,
}

/// Everything `stream` holds, or `None` if that is more than `max` bytes: the size a file
/// reports may be wrong, or absent.
async fn read_bounded(
    stream: &gio::InputStream,
    max: usize,
) -> Result<Option<Vec<u8>>, glib::Error> {
    let mut data = Vec::new();
    loop {
        let want = (max + 1 - data.len()).min(READ_CHUNK);
        let chunk = stream
            .read_bytes_future(want, glib::Priority::DEFAULT)
            .await?;
        if chunk.is_empty() {
            return Ok(Some(data));
        }
        data.extend_from_slice(&chunk);
        if data.len() > max {
            return Ok(None);
        }
    }
}

impl Shared {
    /// The import's turn in the line of edits.
    pub(super) async fn run_import(self: &Rc<Self>, import: Import) {
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        let done = client.import(&import.text, import.replace).await;
        self.imported(done, true).await;
    }

    /// The undo's turn in the line of edits.
    pub(super) async fn run_undo(self: &Rc<Self>) {
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        let done = client.undo_import().await;
        self.imported(done, false).await;
    }

    /// After the service answered an import or an undo. Whatever the answer, the devices
    /// are read again: it may have saved the settings and failed after.
    async fn imported(self: &Rc<Self>, done: Result<(), String>, offer_undo: bool) {
        if let Err(e) = &done {
            self.toast(e);
        }
        self.reload_devices().await;
        if done.is_ok()
            && offer_undo
            && let Some(ui) = self.current()
        {
            ui.notify(Notice {
                text: IMPORTED.tr().to_string(),
                undo: Some(self.undo_import()),
            });
        }
    }

    /// The devices as the service has them now, in `devices` for the next job of the line,
    /// and on screen. Without an answer there are no devices to work on: a job would
    /// compute its change from values the import replaced.
    async fn reload_devices(self: &Rc<Self>) {
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        match client.devices().await {
            Ok(list) => match self.current() {
                Some(ui) => ui.set_devices(list),
                None => {
                    self.devices.replace(list);
                }
            },
            Err(_) => {
                self.devices.take();
                if let Some(ui) = self.current() {
                    ui.refresh().await; // says so, and tries again
                }
            }
        }
    }

    fn undo_import(self: &Rc<Self>) -> Rc<dyn Fn()> {
        let shared = self.clone();
        Rc::new(move || {
            if let Some(ui) = shared.current() {
                ui.settle_pending();
            }
            shared.push(Job::UndoImport);
        })
    }

    async fn export_file(self: &Rc<Self>, parent: Option<&gtk::Window>) {
        if self.devices.borrow().is_empty() {
            return self.toast(NO_SETTINGS.tr());
        }
        let filter = (tr("Hidra settings"), [FILE_PATTERN].as_slice());
        let dialog = file_dialog(tr("Export settings"), Some(FILE_NAME), filter);
        let file = match dialog.save_future(parent).await {
            Ok(file) => file,
            Err(e) => return self.dialog_failed(&e, NOT_WRITTEN),
        };
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        let text = match client.export().await {
            Ok(text) => text,
            Err(e) => return self.toast(&e),
        };
        let flags = gio::FileCreateFlags::REPLACE_DESTINATION;
        match file
            .replace_contents_future(text.into_bytes(), None, false, flags)
            .await
        {
            Ok(_) => self.toast(EXPORTED.tr()),
            Err((_, e)) => {
                eprintln!("hidra: cannot write the settings file: {e}");
                self.toast(NOT_WRITTEN.tr());
            }
        }
    }

    async fn import_file(self: &Rc<Self>, parent: Option<&gtk::Window>) {
        let filter = (tr("Settings files"), IMPORT_PATTERNS.as_slice());
        let dialog = file_dialog(tr("Import settings"), None, filter);
        let file = match dialog.open_future(parent).await {
            Ok(file) => file,
            Err(e) => return self.dialog_failed(&e, NOT_READ),
        };
        let name = file.basename().unwrap_or_default();
        let logid = name
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(LOGID_EXTENSION));
        self.import_from(&file, logid).await;
    }

    /// Reads `file`, a `logid.cfg` or a Hidra settings file, asks what to do with it and
    /// queues the import.
    async fn import_from(self: &Rc<Self>, file: &gio::File, logid: bool) {
        let refused = if logid { NOT_LOGID } else { NOT_SETTINGS };
        let loaded = match read_text(file, refused).await {
            Ok(text) if logid => converted(&text, &self.devices.borrow()),
            Ok(text) => hidra_settings(text, &self.known_devices()),
            Err(why) => Err(why),
        };
        let (texts, summary) = match loaded {
            Ok(loaded) => loaded,
            Err(why) => return self.toast(why.tr()),
        };
        let Some(ui) = self.current() else { return };
        let answer = question(&summary).choose_future(Some(&ui.toasts)).await;
        let replace = match answer.as_str() {
            MERGE => false,
            REPLACE => true,
            _ => return,
        };
        // A slider moved just before is sent first, not on top of the import.
        if let Some(ui) = self.current() {
            ui.settle_pending();
        }
        let other = texts.replace.filter(|_| replace);
        let text = other.unwrap_or(texts.merge);
        self.push(Job::Import(Import { text, replace }));
    }

    /// Id and name of the devices here.
    fn known_devices(&self) -> BTreeMap<String, String> {
        let devices = self.devices.borrow();
        devices
            .iter()
            .map(|d| (d.id.clone(), d.name.clone()))
            .collect()
    }

    /// The file dialog ended without a file: nothing to say if the user closed it.
    fn dialog_failed(&self, e: &glib::Error, text: Text) {
        let closed =
            e.matches(gtk::DialogError::Dismissed) || e.matches(gio::IOErrorEnum::Cancelled);
        if !closed {
            eprintln!("hidra: file dialog: {e}");
            self.toast(text.tr());
        }
    }
}

impl Ui {
    /// A row of the settings file section of the menu was clicked.
    pub(super) fn settings_file(self: &Rc<Self>, pick: Pick) {
        let parent = self.toasts.root().and_downcast::<gtk::Window>();
        let shared = self.shared.clone();
        glib::spawn_future_local(async move {
            match pick {
                Pick::Export => shared.export_file(parent.as_ref()).await,
                Pick::Import => shared.import_file(parent.as_ref()).await,
                Pick::Logiops => {
                    let file = gio::File::for_path(logid_path());
                    shared.import_from(&file, true).await;
                }
            }
        });
    }

    /// Sends what the pages still have waiting, so it goes ahead of what is queued next:
    /// the debounced values of the pointer page, and of a panel that is open (closed).
    pub(super) fn settle_pending(&self) {
        self.panel.close(true);
        self.pointer.flush();
    }
}

/// A dialog with one filter: its name and the patterns of the files it shows.
fn file_dialog(
    title: &str,
    name: Option<&str>,
    (filter_name, patterns): (&str, &[&str]),
) -> gtk::FileDialog {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(filter_name));
    for pattern in patterns {
        filter.add_pattern(pattern);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .modal(true)
        .filters(&filters)
        .default_filter(&filter)
        .build();
    if let Some(name) = name {
        dialog.set_initial_name(Some(name));
    }
    dialog
}

/// The text of the file, or what to tell the user: `refused` for a file that cannot be of
/// the kind asked for. Nothing is loaded from a file that says it is over the limit, and no
/// more than the limit from one that does not.
async fn read_text(file: &gio::File, refused: Text) -> Result<String, Text> {
    let unreadable = |e: glib::Error| {
        eprintln!("hidra: cannot read the settings file: {e}");
        NOT_READ
    };
    let attributes = gio::FILE_ATTRIBUTE_STANDARD_SIZE;
    let info = file
        .query_info_future(
            attributes,
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await
        .map_err(unreadable)?;
    if usize::try_from(info.size()).is_ok_and(|n| n > IMPORT_MAX_BYTES) {
        return Err(refused);
    }
    let stream = file
        .read_future(glib::Priority::DEFAULT)
        .await
        .map_err(unreadable)?;
    let bytes = read_bounded(stream.upcast_ref(), IMPORT_MAX_BYTES)
        .await
        .map_err(unreadable)?;
    String::from_utf8(bytes.ok_or(refused)?).map_err(|_| refused)
}

/// A Hidra settings file and what is in it.
fn hidra_settings(
    text: String,
    known: &BTreeMap<String, String>,
) -> Result<(Texts, Summary), Text> {
    let config = parse_import(&text).map_err(|e| {
        eprintln!("hidra: not a settings file: {e:?}");
        import_refusal(&e)
    })?;
    let texts = Texts {
        merge: text,
        replace: None,
    };
    Ok((texts, summarize(&config, known)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::{Queue, drain};
    use std::cell::RefCell;

    fn in_context<R>(test: impl FnOnce() -> R) -> R {
        glib::MainContext::new()
            .with_thread_default(test)
            .expect("context is free")
    }

    fn memory(bytes: &'static [u8]) -> gio::InputStream {
        gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(bytes)).upcast()
    }

    #[test]
    fn the_one_import_filter_takes_both_kinds_of_file() {
        assert_eq!(IMPORT_PATTERNS, ["*.toml", "*.cfg"].as_slice());
    }

    #[test]
    fn reading_stops_at_the_limit() {
        in_context(|| {
            let ctx = glib::MainContext::ref_thread_default();
            let read = |bytes, max| ctx.block_on(read_bounded(&memory(bytes), max)).unwrap();
            assert_eq!(read(b"", 4), Some(vec![]));
            assert_eq!(read(b"abcd", 4), Some(b"abcd".to_vec()));
            assert_eq!(read(b"abcde", 4), None);
            let big = vec![b'x'; READ_CHUNK * 2 + 1].leak();
            assert_eq!(read(big, READ_CHUNK * 2).map(|d| d.len()), None);
            assert_eq!(read(big, READ_CHUNK * 3).map(|d| d.len()), Some(big.len()));
        });
    }

    fn edit(id: &str) -> Job {
        Job::Edit {
            id: id.to_string(),
            edit: Box::new(|_| None),
        }
    }

    fn import() -> Job {
        Job::Import(Import {
            text: String::new(),
            replace: false,
        })
    }

    /// Runs the line the way the window does and says what ran, in order.
    fn run_line(jobs: Vec<Job>) -> Vec<String> {
        in_context(|| {
            let line = RefCell::new(Queue::default());
            let mut first = None;
            for job in jobs {
                first = first.or(line.borrow_mut().push(job));
            }
            let ran = Rc::new(RefCell::new(Vec::new()));
            let log = ran.clone();
            let run = move |job: Job| {
                let log = log.clone();
                async move {
                    let what = match job {
                        Job::Edit { id, .. } => format!("edit {id}"),
                        Job::Import(_) => "import".to_string(),
                        Job::UndoImport => "undo".to_string(),
                        Job::Apps(_) => "apps".to_string(),
                    };
                    log.borrow_mut().push(what);
                }
            };
            let ctx = glib::MainContext::ref_thread_default();
            ctx.block_on(drain(&line, first.unwrap(), run));
            ran.take()
        })
    }

    #[test]
    fn an_import_and_an_undo_take_their_turn_among_the_edits() {
        let log = run_line(vec![
            edit("a"),
            import(),
            edit("b"),
            Job::UndoImport,
            edit("c"),
        ]);
        assert_eq!(log, ["edit a", "import", "edit b", "undo", "edit c"]);
    }

    #[test]
    fn removing_a_profile_goes_after_the_edits_made_for_it() {
        let remove = Job::Apps(super::super::profiles::AppsJob::Remove {
            id: "a".into(),
            app: "x.desktop".into(),
        });
        let log = run_line(vec![edit("a"), edit("a"), remove, edit("a")]);
        assert_eq!(log, ["edit a", "edit a", "apps", "edit a"]);
    }
}
