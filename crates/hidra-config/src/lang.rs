//! The language of the texts on screen. The source texts are English and live in the code
//! (and in `devices/*/device.toml`); every other language is one catalogue in `lang/`.
//!
//! A text reaches the screen as a literal in `tr("…")` or `trf("…", …)`, or as a `Text`
//! made with `txt("…")`. `tests/catalogues.rs` reads those literals from the sources, so
//! none of the three may be given anything else.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Display;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Deserialize;

use crate::store::{config_path, write_atomic};

/// Code and catalogue of every translation, in the order of the menu. A new language is a file
/// and a line here.
const CATALOGUES: [(&str, &str); 4] = [
    ("de", include_str!("../lang/de.toml")),
    ("es", include_str!("../lang/es.toml")),
    ("fr", include_str!("../lang/fr.toml")),
    ("it", include_str!("../lang/it.toml")),
];
const FILE_NAME: &str = "language";
/// The place of English, the language of the source texts, in `LANGUAGES`.
const ENGLISH: usize = 0;

static LANGUAGES: LazyLock<Vec<Language>> = LazyLock::new(|| {
    let english = Language {
        code: "en",
        catalogue: Catalogue {
            name: "English".into(),
            text: HashMap::new(),
        },
    };
    let translated = CATALOGUES.iter().map(|&(code, toml)| Language {
        code,
        catalogue: toml::from_str(toml).expect("the embedded catalogues are tested"),
    });
    std::iter::once(english).chain(translated).collect()
});
static CURRENT: AtomicUsize = AtomicUsize::new(ENGLISH);

thread_local! {
    /// See `with_language`.
    static OVERRIDE: Cell<Option<usize>> = const { Cell::new(None) };
}

struct Language {
    code: &'static str,
    catalogue: Catalogue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalogue {
    /// The language's own name.
    name: String,
    /// English source to translation.
    text: HashMap<String, String>,
}

/// What the user chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The language of the session.
    System,
    /// One of `languages()`.
    Code(&'static str),
}

/// A source text kept in a constant. It can only be read translated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text(&'static str);

/// Marks a literal kept in a constant as a source text.
pub const fn txt(source: &'static str) -> Text {
    Text(source)
}

impl Text {
    pub fn tr(self) -> &'static str {
        translate(self.0)
    }

    pub fn trf(self, values: &[(&str, &dyn Display)]) -> String {
        fill(self.tr(), values)
    }
}

/// `source` in the current language, or as it is if that has no translation for it.
pub fn tr(source: &'static str) -> &'static str {
    translate(source)
}

/// `tr`, with each `{name}` replaced by its value.
pub fn trf(source: &'static str, values: &[(&str, &dyn Display)]) -> String {
    fill(translate(source), values)
}

/// `tr` for a label read from a device file.
pub fn tr_device(label: &str) -> &str {
    translate(label)
}

fn translate(source: &str) -> &str {
    let current = OVERRIDE
        .get()
        .unwrap_or_else(|| CURRENT.load(Ordering::Relaxed));
    let text = &LANGUAGES[current].catalogue.text;
    text.get(source).map_or(source, String::as_str)
}

fn fill(template: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let value = after.split_once('}').and_then(|(name, tail)| {
            let (_, value) = values.iter().find(|(n, _)| *n == name)?;
            Some((value, tail))
        });
        match value {
            Some((value, tail)) => {
                out.push_str(&value.to_string());
                rest = tail;
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out + rest
}

/// Code and own name of every language, English first.
pub fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    LANGUAGES
        .iter()
        .map(|l| (l.code, l.catalogue.name.as_str()))
}

fn position(code: &str) -> Option<usize> {
    LANGUAGES.iter().position(|l| l.code == code)
}

/// From now on the texts are in the language of `choice`, for the whole process.
pub fn set_current(choice: Choice) {
    set_current_in(choice, |k| std::env::var(k).ok());
}

/// `set_current` for a session whose variables are `env`, not those of this process.
pub fn set_current_in(choice: Choice, env: impl Fn(&str) -> Option<String>) {
    let chosen = match choice {
        Choice::System => system_language(env),
        Choice::Code(code) => position(code).unwrap_or(ENGLISH),
    };
    CURRENT.store(chosen, Ordering::Relaxed);
}

/// Runs `f` with this thread's texts in language `code`, so tests do not share the
/// process's one.
pub fn with_language<R>(code: &str, f: impl FnOnce() -> R) -> R {
    let language = position(code).expect("a language of `languages()`");
    let before = OVERRIDE.replace(Some(language));
    let result = f();
    OVERRIDE.set(before);
    result
}

/// The language of the session, by gettext's rules. English if there is no catalogue for it.
fn system_language(env: impl Fn(&str) -> Option<String>) -> usize {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(set);
    // "it_IT.UTF-8" is "it".
    let language = |name: &str| name.split(['_', '.', '@']).next().unwrap_or("").to_string();
    let Some(locale) = locale.filter(|l| !["C", "POSIX"].contains(&language(l).as_str())) else {
        return ENGLISH;
    };
    set("LANGUAGE")
        .unwrap_or(locale)
        .split(':')
        .find_map(|name| position(&language(name)))
        .unwrap_or(ENGLISH)
}

/// The saved choice. The file is the app's: a missing or odd one is no choice.
pub fn load_choice() -> Choice {
    load_from(&choice_path())
}

pub fn save_choice(choice: Choice) -> io::Result<()> {
    save_to(&choice_path(), choice)
}

fn choice_path() -> PathBuf {
    config_path().with_file_name(FILE_NAME)
}

fn load_from(path: &Path) -> Choice {
    let saved = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                eprintln!("{}: cannot read {}: {e}", program(), path.display());
            }
            return Choice::System;
        }
    };
    let known = languages().find(|(code, _)| *code == saved.trim());
    known.map_or(Choice::System, |(code, _)| Choice::Code(code))
}

/// The name this program's log lines start with: the app, the daemon and the top bar icon all
/// read the choice.
fn program() -> String {
    let path = std::env::args_os().next().map(PathBuf::from);
    let name = path.as_deref().and_then(Path::file_name);
    name.map_or_else(|| "hidra".into(), |n| n.to_string_lossy().into_owned())
}

fn save_to(path: &Path, choice: Choice) -> io::Result<()> {
    let code = match choice {
        Choice::System => "",
        Choice::Code(code) => code,
    };
    write_atomic(path, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(vars: &[(&str, &str)]) -> &'static str {
        let env = |k: &str| {
            let var = vars.iter().find(|(n, _)| *n == k);
            var.map(|(_, v)| (*v).to_string())
        };
        LANGUAGES[system_language(env)].code
    }

    #[test]
    fn system_language_from_the_locale() {
        assert_eq!(system(&[("LANG", "it_IT.UTF-8")]), "it");
        assert_eq!(system(&[("LANG", "it")]), "it");
        assert_eq!(system(&[("LANG", "it_CH@euro")]), "it");
        assert_eq!(system(&[("LANG", "en_US.UTF-8")]), "en");
        for none in ["", "C", "POSIX", "C.UTF-8", "xx_YY.UTF-8", "ita", "_", "."] {
            assert_eq!(system(&[("LANG", none)]), "en", "{none:?}");
        }
        assert_eq!(system(&[]), "en");
    }

    #[test]
    fn the_first_set_locale_variable_wins() {
        let (it, en) = ("it_IT.UTF-8", "en_US.UTF-8");
        assert_eq!(system(&[("LC_ALL", it), ("LC_MESSAGES", en)]), "it");
        assert_eq!(system(&[("LC_MESSAGES", it), ("LANG", en)]), "it");
        assert_eq!(system(&[("LC_ALL", en), ("LANG", it)]), "en");
        assert_eq!(system(&[("LC_ALL", "C"), ("LANG", it)]), "en");
        // Empty is not set.
        assert_eq!(system(&[("LC_ALL", ""), ("LANG", it)]), "it");
    }

    #[test]
    fn language_is_a_list_in_order_of_preference() {
        let with = |list: &str, lang: &str| system(&[("LANGUAGE", list), ("LANG", lang)]);
        assert_eq!(with("pt:it", "pt_BR.UTF-8"), "it");
        assert_eq!(with("pt:it_IT:en", "en_US.UTF-8"), "it");
        assert_eq!(with("en_GB:it", "it_IT.UTF-8"), "en");
        assert_eq!(with(":", "it_IT.UTF-8"), "en", "a list with nothing known");
        assert_eq!(with("pt:pl", "it_IT.UTF-8"), "en", "replaces the locale");
        assert_eq!(with("", "it_IT.UTF-8"), "it", "empty is not set");
        // gettext ignores the list in the C locale.
        assert_eq!(with("it", "C"), "en");
        assert_eq!(with("it", "C.UTF-8"), "en");
        assert_eq!(system(&[("LANGUAGE", "it")]), "en");
    }

    #[test]
    fn values_are_filled_in_once() {
        let fill = |t: &str, v: &[(&str, &dyn Display)]| super::fill(t, v);
        assert_eq!(fill("{a} of {b}", &[("b", &2), ("a", &"x")]), "x of 2");
        assert_eq!(fill("{a}{a}", &[("a", &1)]), "11");
        assert_eq!(fill("{a} {b}", &[("a", &"{b}"), ("b", &"{a}")]), "{b} {a}");
        assert_eq!(fill("no values", &[("a", &1)]), "no values");
    }

    #[test]
    fn a_placeholder_without_a_value_stays() {
        assert_eq!(fill("{a} and {b}", &[("a", &1)]), "1 and {b}");
        assert_eq!(fill("open { here", &[("a", &1)]), "open { here");
        assert_eq!(fill("à {", &[]), "à {");
    }

    #[test]
    fn texts_follow_the_language_and_fall_back_to_the_source() {
        const LOADING: Text = txt("Loading…");
        assert_eq!((tr("Loading…"), LOADING.tr()), ("Loading…", "Loading…"));
        with_language("it", || {
            assert_eq!(tr("Loading…"), "Caricamento…");
            assert_eq!(LOADING.tr(), "Caricamento…");
            assert_eq!(tr_device("Loading…"), "Caricamento…");
            assert_eq!(tr("not in any catalogue"), "not in any catalogue");
            assert_eq!(trf("not {x}", &[("x", &1)]), "not 1");
            with_language("en", || assert_eq!(tr("Loading…"), "Loading…"));
            assert_eq!(tr("Loading…"), "Caricamento…", "back to the outer one");
        });
        assert_eq!(tr("Loading…"), "Loading…");
    }

    #[test]
    fn languages_have_their_own_names() {
        let all: Vec<_> = languages().collect();
        let menu = [
            ("en", "English"),
            ("de", "Deutsch"),
            ("es", "Español"),
            ("fr", "Français"),
            ("it", "Italiano"),
        ];
        assert_eq!(all, menu);
    }

    #[test]
    fn the_choice_survives_a_round_trip() {
        let root = std::env::temp_dir().join(format!("hidra-lang-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // The directory is not there yet.
        let path = root.join("hidra").join(FILE_NAME);
        assert_eq!(load_from(&path), Choice::System);
        for choice in [Choice::Code("it"), Choice::Code("en"), Choice::System] {
            save_to(&path, choice).unwrap();
            assert_eq!(load_from(&path), choice);
        }
        save_to(&path, Choice::Code("it")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"it");
        let left: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file");
        for (odd, want) in [
            (&b"xx"[..], Choice::System),
            (b"", Choice::System),
            (b"\xff\xfe", Choice::System),
            (b"it\n", Choice::Code("it")),
        ] {
            fs::write(&path, odd).unwrap();
            assert_eq!(load_from(&path), want, "{odd:?}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn log_lines_name_the_program() {
        let name = program();
        assert!(name.starts_with("hidra_config-"), "{name}: the test's own");
    }

    #[test]
    fn a_choice_that_cannot_be_saved_is_an_error() {
        let file = std::env::temp_dir().join(format!("hidra-lang-file-{}", std::process::id()));
        fs::write(&file, "").unwrap();
        assert!(save_to(&file.join(FILE_NAME), Choice::System).is_err());
        fs::remove_file(&file).unwrap();
    }

    #[test]
    fn the_file_is_beside_the_configuration() {
        assert_eq!(choice_path().parent(), config_path().parent());
        assert_eq!(choice_path().file_name().unwrap(), "language");
    }
}
