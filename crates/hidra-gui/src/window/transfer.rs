//! The settings file: export to a file the user picks, and import from one after asking what
//! to do with it. The file is someone else's text: names and commands in it are only ever shown
//! as plain text, and it is read within a size limit.

use super::Ui;
use super::edits::Job;
use super::shared::Shared;
use crate::menu::Pick;
use crate::messages::{NOT_SETTINGS, import_refusal};
use crate::panel::Notice;
use adw::prelude::*;
use adw::{gio, glib};
use gtk::pango;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{Config, IMPORT_MAX_BYTES, parse_import};
use std::rc::Rc;

const FILE_NAME: &str = "hidra-settings.toml";
const FILE_PATTERN: &str = "*.toml";
const READ_CHUNK: usize = 64 * 1024;
/// A device name in the dialog is cut here: the file may hold any text.
const NAME_MAX_CHARS: usize = 60;
/// Past this many devices the list ends in an ellipsis, so the buttons stay in view.
const NAMES_MAX: usize = 8;
const COMMANDS_MAX_HEIGHT: i32 = 200;
const COMMAND_WIDTH_CHARS: i32 = 40;
/// One label shows at most this much: a taller one is drawn blank, which would hide the
/// rest of a long command.
const COMMAND_PIECE_CHARS: usize = 1000;
const SPACING: i32 = 6;

const EXPORTED: Text = txt("Settings exported");
const NOT_WRITTEN: Text = txt("The file could not be written.");
const NOT_READ: Text = txt("The file could not be read.");
const IMPORTED: Text = txt("Settings imported");

const CANCEL: &str = "cancel";
const MERGE: &str = "merge";
const REPLACE: &str = "replace";

/// One import, as a job of the line of edits.
pub struct Import {
    pub text: String,
    pub replace: bool,
    /// Take the settings first and offer to go back to them. False for the going back itself.
    pub undoable: bool,
}

/// What the dialog tells about a file.
#[derive(Debug, PartialEq)]
struct Summary {
    devices: String,
    commands: Vec<String>,
}

fn summarize(file: &Config) -> Summary {
    let mut names: Vec<String> = file
        .devices
        .iter()
        .take(NAMES_MAX + 1)
        .map(|(id, d)| {
            shown(if d.name.trim().is_empty() {
                id
            } else {
                &d.name
            })
        })
        .collect();
    if names.len() > NAMES_MAX {
        names.truncate(NAMES_MAX);
        names.push("…".to_string());
    }
    Summary {
        devices: names.join(", "),
        commands: file.commands().into_iter().map(visible).collect(),
    }
}

/// Characters that move or hide text on screen: controls and the bidirectional marks.
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A command as it is, except that what would hide or reorder part of it is spelled out.
fn visible(command: &str) -> String {
    let mut out = String::new();
    for c in command.chars() {
        if is_invisible(c) && c != '\n' && c != '\t' {
            out.push_str(&format!("\\u{{{:04X}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// `text` in runs of at most `COMMAND_PIECE_CHARS` characters, all of it.
fn pieces(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    chars
        .chunks(COMMAND_PIECE_CHARS)
        .map(|run| run.iter().collect())
        .collect()
}

/// A name from a file on one line, cut if it is long.
fn shown(name: &str) -> String {
    let line = name.chars().map(|c| if is_invisible(c) { ' ' } else { c });
    let mut out: String = line.take(NAME_MAX_CHARS + 1).collect();
    if out.chars().count() > NAME_MAX_CHARS {
        out = out.chars().take(NAME_MAX_CHARS).collect::<String>() + "…";
    }
    out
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

/// An import's turn, in order: the settings before it (if it can be undone), then the import.
/// If the first step fails nothing is imported.
async fn import_turn(
    undoable: bool,
    export: impl AsyncFnOnce() -> Result<String, String>,
    import: impl AsyncFnOnce() -> Result<(), String>,
) -> Result<Option<String>, String> {
    let before = if undoable {
        Some(export().await?)
    } else {
        None
    };
    import().await?;
    Ok(before)
}

impl Shared {
    /// The import's turn in the line of edits. Whatever the outcome, the devices are read
    /// again: the daemon may have saved the settings and failed after.
    pub(super) async fn run_import(self: &Rc<Self>, import: Import) {
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        let turn = import_turn(
            import.undoable,
            async || client.export().await,
            async || client.import(&import.text, import.replace).await,
        )
        .await;
        let Some(ui) = self.current() else { return };
        let before = match turn {
            Ok(before) => before,
            Err(e) => return ui.set_failed(&e).await,
        };
        ui.refresh().await;
        if let (Some(before), Some(ui)) = (before, self.current()) {
            let undo = self.undo_import(before);
            ui.notify(Notice {
                text: IMPORTED.tr().to_string(),
                undo: Some(undo),
            });
        }
    }

    fn undo_import(self: &Rc<Self>, before: String) -> Rc<dyn Fn()> {
        let shared = self.clone();
        Rc::new(move || {
            if let Some(ui) = shared.current() {
                ui.settle_pending();
            }
            shared.push(Job::Import(Import {
                text: before.clone(),
                replace: true,
                undoable: false,
            }));
        })
    }

    async fn export_file(self: &Rc<Self>, parent: Option<&gtk::Window>) {
        let dialog = file_dialog(tr("Export settings"), Some(FILE_NAME));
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
        let dialog = file_dialog(tr("Import settings"), None);
        let file = match dialog.open_future(parent).await {
            Ok(file) => file,
            Err(e) => return self.dialog_failed(&e, NOT_READ),
        };
        let (text, summary) = match load(&file).await {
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
        self.push(Job::Import(Import {
            text,
            replace,
            undoable: true,
        }));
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
            }
        });
    }

    /// Sends what the pages still have waiting, so it goes ahead of what is queued next:
    /// the debounced values of the pointer page, and of a panel that is open (closed).
    fn settle_pending(&self) {
        self.panel.close(true);
        self.pointer.flush();
    }
}

fn file_dialog(title: &str, name: Option<&str>) -> gtk::FileDialog {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(tr("Hidra settings")));
    filter.add_pattern(FILE_PATTERN);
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

/// The text of the file and what is in it, or what to tell the user. Nothing is loaded from a
/// file that says it is over the limit, and no more than the limit from one that does not.
async fn load(file: &gio::File) -> Result<(String, Summary), Text> {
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
        return Err(NOT_SETTINGS);
    }
    let stream = file
        .read_future(glib::Priority::DEFAULT)
        .await
        .map_err(unreadable)?;
    let bytes = read_bounded(stream.upcast_ref(), IMPORT_MAX_BYTES)
        .await
        .map_err(unreadable)?;
    let text = String::from_utf8(bytes.ok_or(NOT_SETTINGS)?).map_err(|_| NOT_SETTINGS)?;
    let config = parse_import(&text).map_err(|e| {
        eprintln!("hidra: not a settings file: {e:?}");
        import_refusal(&e)
    })?;
    Ok((text, summarize(&config)))
}

/// "Import these settings?" With commands in the file it starts on Cancel.
fn question(summary: &Summary) -> adw::AlertDialog {
    let risky = !summary.commands.is_empty();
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
        dialog.set_extra_child(Some(&commands_view(&summary.commands)));
    } else {
        dialog.set_response_appearance(MERGE, adw::ResponseAppearance::Suggested);
    }
    dialog
}

/// One run of a command as selectable plain text.
fn command_label(text: &str) -> gtk::Label {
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
        .css_classes(["monospace"])
        .build()
}

/// The warning and every command as selectable plain text, in a box that scrolls.
fn commands_view(commands: &[String]) -> gtk::Box {
    let warning = gtk::Label::builder()
        .label(tr(
            "These commands will run when you press the buttons. Import them only if you trust the file:",
        ))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(SPACING)
        .margin_top(SPACING)
        .margin_bottom(SPACING)
        .margin_start(SPACING)
        .margin_end(SPACING)
        .build();
    for piece in commands.iter().flat_map(|c| pieces(c)) {
        list.append(&command_label(&piece));
    }
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(COMMANDS_MAX_HEIGHT)
        .propagate_natural_height(true)
        .css_classes(["card"])
        .build();
    let view = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(SPACING)
        .build();
    view.append(&warning);
    view.append(&scroll);
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::{Queue, drain};
    use std::cell::RefCell;

    fn file(toml: &str) -> Config {
        parse_import(toml).unwrap()
    }

    #[test]
    fn the_summary_names_the_devices_and_lists_the_commands() {
        let cfg = file(
            r#"
version = 1
[devices.A]
name = "MX Master 3S"
[devices.A.default]
[devices.A.default.buttons.0x00C3]
type = "command"
command = "notify-send hi"
[devices.B]
name = "  "
[devices.B.default]
"#,
        );
        let s = summarize(&cfg);
        assert_eq!(s.devices, "MX Master 3S, B");
        assert_eq!(s.commands, ["notify-send hi"]);
    }

    #[test]
    fn many_devices_end_in_an_ellipsis() {
        let one = |i: usize| format!("[devices.D{i}]\nname = \"M{i}\"\n[devices.D{i}.default]\n");
        let many = |n: usize| {
            file(&format!(
                "version = 1\n{}",
                (0..n).map(one).collect::<String>()
            ))
        };
        assert_eq!(
            summarize(&many(NAMES_MAX)).devices.matches(',').count(),
            NAMES_MAX - 1
        );
        let s = summarize(&many(NAMES_MAX + 1));
        assert!(s.devices.ends_with(", …"));
        assert_eq!(s.devices.matches(", ").count(), NAMES_MAX);
    }

    #[test]
    fn a_command_shows_what_would_hide_part_of_it() {
        assert_eq!(visible("echo <b>x</b>\n\tls"), "echo <b>x</b>\n\tls");
        assert_eq!(visible("ls \u{202e}txt.exe"), "ls \\u{202E}txt.exe");
        assert_eq!(visible("a\u{7}b"), "a\\u{0007}b");
    }

    #[test]
    fn a_long_command_is_shown_whole_in_pieces() {
        let long = "é".repeat(COMMAND_PIECE_CHARS * 2 + 5);
        let shown = pieces(&long);
        assert_eq!(shown.len(), 3);
        assert!(
            shown
                .iter()
                .all(|p| p.chars().count() <= COMMAND_PIECE_CHARS)
        );
        assert_eq!(shown.concat(), long);
        assert_eq!(pieces("ls"), ["ls"]);
        assert_eq!(pieces(""), [""]);
    }

    #[test]
    fn a_name_is_one_short_plain_line() {
        assert_eq!(shown("a\nb\u{202e}c"), "a b c");
        let long = "x".repeat(NAME_MAX_CHARS + 5);
        let cut = shown(&long);
        assert_eq!(cut.chars().count(), NAME_MAX_CHARS + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(
            shown(&"y".repeat(NAME_MAX_CHARS)),
            "y".repeat(NAME_MAX_CHARS)
        );
        assert_eq!(shown("<b>MX</b> & co"), "<b>MX</b> & co");
    }

    fn in_context<R>(test: impl FnOnce() -> R) -> R {
        glib::MainContext::new()
            .with_thread_default(test)
            .expect("context is free")
    }

    fn memory(bytes: &'static [u8]) -> gio::InputStream {
        gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(bytes)).upcast()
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

    type Log = Rc<RefCell<Vec<String>>>;

    fn note(log: &Log, what: &str) {
        log.borrow_mut().push(what.to_string());
    }

    fn edit(id: &str) -> Job {
        Job::Edit {
            id: id.to_string(),
            edit: Box::new(|_| None),
        }
    }

    fn import_job() -> Job {
        Job::Import(Import {
            text: String::new(),
            replace: false,
            undoable: true,
        })
    }

    /// Runs the line the way the window does, logging each step. `export_fails` makes the
    /// settings taken before the import fail.
    fn run_line(jobs: Vec<Job>, export_fails: bool) -> Vec<String> {
        in_context(|| {
            let log = Log::default();
            let line = RefCell::new(Queue::default());
            let mut first = None;
            for job in jobs {
                first = first.or(line.borrow_mut().push(job));
            }
            let logger = log.clone();
            let run = move |job: Job| {
                let log = logger.clone();
                async move {
                    match job {
                        Job::Edit { id, .. } => note(&log, &format!("edit {id}")),
                        Job::Import(i) => {
                            let turn = import_turn(
                                i.undoable,
                                async || {
                                    note(&log, "export");
                                    if export_fails {
                                        Err("no".into())
                                    } else {
                                        Ok("old".into())
                                    }
                                },
                                async || {
                                    note(&log, "import");
                                    Ok(())
                                },
                            )
                            .await;
                            note(&log, &format!("{turn:?}"));
                        }
                    }
                }
            };
            let ctx = glib::MainContext::ref_thread_default();
            ctx.block_on(drain(&line, first.unwrap(), run));
            log.take()
        })
    }

    #[test]
    fn an_import_takes_its_turn_after_the_edits_before_it_and_before_those_after_it() {
        let log = run_line(vec![edit("a"), import_job(), edit("b")], false);
        assert_eq!(
            log,
            ["edit a", "export", "import", "Ok(Some(\"old\"))", "edit b"]
        );
    }

    #[test]
    fn nothing_is_imported_if_the_settings_before_it_cannot_be_taken() {
        let log = run_line(vec![import_job(), edit("b")], true);
        assert_eq!(log, ["export", "Err(\"no\")", "edit b"]);
    }

    #[test]
    fn going_back_takes_no_settings_first() {
        let undo = Job::Import(Import {
            text: String::new(),
            replace: true,
            undoable: false,
        });
        assert_eq!(run_line(vec![undo], false), ["import", "Ok(None)"]);
    }
}
