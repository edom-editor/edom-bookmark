//! Bringing bookmarks in from Zen, Firefox and Emacs (decision 0025).
//!
//! `bookmark-import-zen`, `bookmark-import-firefox` and `bookmark-import-emacs` read the
//! other program's files on a worker thread (Zen's and Firefox's through a copy and the
//! system's sqlite3, [`super::firefox`]; Emacs's by reading its data, [`super::emacs`]),
//! say what they found and ask before anything is kept. Running one again merges: a page of
//! the same URL, or a file's bookmark of the same file and name, is updated, not added
//! twice. The other program's files are only read.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use edom_protocol::{Effect, WireError};

use super::{bookmark_error, emacs, firefox, strings, Bookmark, BookmarkPlace};
use crate::prelude::*;
use crate::{bm_mut, bm_ref};
use edom_api::fs::FileAccess;
use edom_api::here;
use edom_api::job::Job;
use edom_api::Command;
use edom_api::Ed;
use edom_api::{AfterPrompt, Candidate, Prompt};

/// bookmark.el's file and eww's are read up to this length.
const EMACS_LIMIT: u64 = 16 * 1024 * 1024;

/// Why something found was not imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Skip {
    /// A URL edom does not open (`javascript:`, `place:`, `about:`): its scheme.
    Scheme(String),
    /// The same page (or file and name) a second time.
    Duplicate,
    /// A tab a Zen live folder made from a feed.
    LiveFolderItem,
    /// A pinned tab with nothing loaded.
    EmptyTab,
    /// An Emacs bookmark of a handler edom has nothing like (Info, magit): its name.
    Handler(String),
    /// A record that is not a bookmark edom can read.
    Unreadable,
}

impl Skip {
    fn describe(&self, n: usize) -> String {
        let s = if n == 1 { "" } else { "s" };
        match self {
            Skip::Scheme(scheme) if scheme.is_empty() => format!("{n} bad URL{s}"),
            Skip::Scheme(scheme) => format!("{n} {scheme}: URL{s}"),
            Skip::Duplicate => format!("{n} duplicate{s}"),
            Skip::LiveFolderItem => format!("{n} live folder item{s}"),
            Skip::EmptyTab => format!("{n} empty tab{s}"),
            Skip::Handler(handler) => format!("{n} for {handler}"),
            Skip::Unreadable => format!("{n} unreadable"),
        }
    }
}

/// What an import found.
#[derive(Debug, Clone)]
pub(crate) struct Found {
    /// Where from, as said to the owner: "Zen's default profile".
    pub(crate) source: String,
    /// In the order of the source, each page (and each file and name) once.
    pub(crate) bookmarks: Vec<Bookmark>,
    /// What was passed over, and how often, in the order first met.
    pub(crate) skipped: Vec<(Skip, usize)>,
    /// File bookmarks whose file could not be read: they go to its first line.
    pub(crate) missing_files: usize,
}

impl Found {
    pub(crate) fn new(source: String) -> Found {
        Found {
            source,
            bookmarks: Vec::new(),
            skipped: Vec::new(),
            missing_files: 0,
        }
    }

    pub(crate) fn skip(&mut self, why: Skip) {
        match self.skipped.iter_mut().find(|(skip, _)| *skip == why) {
            Some((_, n)) => *n += 1,
            None => self.skipped.push((why, 1)),
        }
    }

    /// Add `bookmark`, unless it is there already: then the first one stays.
    pub(crate) fn push(&mut self, bookmark: Bookmark) {
        if self.bookmarks.iter().any(|b| same_place(b, &bookmark)) {
            self.skip(Skip::Duplicate);
        } else {
            self.bookmarks.push(bookmark);
        }
    }
}

/// Whether `imported` is `existing` again: a page of the same URL, or a file's bookmark of
/// the same file and name.
/// What [`same_place`] compares, for looking places up.
#[derive(PartialEq, Eq, Hash)]
enum PlaceKey<'a> {
    Page(&'a str),
    File(&'a Path, &'a str),
}

fn place_key(b: &Bookmark) -> PlaceKey<'_> {
    match &b.place {
        BookmarkPlace::Page { url, .. } => PlaceKey::Page(url),
        BookmarkPlace::File { path, .. } => PlaceKey::File(path, &b.name),
    }
}

#[derive(PartialEq, Eq, Hash)]
enum OwnedPlaceKey {
    Page(String),
    File(PathBuf, String),
}

fn owned_place_key(b: &Bookmark) -> OwnedPlaceKey {
    match &b.place {
        BookmarkPlace::Page { url, .. } => OwnedPlaceKey::Page(url.clone()),
        BookmarkPlace::File { path, .. } => OwnedPlaceKey::File(path.clone(), b.name.clone()),
    }
}

fn same_place(existing: &Bookmark, imported: &Bookmark) -> bool {
    match (&existing.place, &imported.place) {
        (BookmarkPlace::Page { url: a, .. }, BookmarkPlace::Page { url: b, .. }) => a == b,
        (BookmarkPlace::File { path: a, .. }, BookmarkPlace::File { path: b, .. }) => {
            a == b && existing.name == imported.name
        }
        _ => false,
    }
}

/// An import's job read what it found, or why it could not: kept to be asked about.
fn imported(ed: &mut Ed, result: Result<Found, String>) {
    bm_mut(ed).imports.running = bm_ref(ed).imports.running.saturating_sub(1);
    match result {
        Ok(found) => bm_mut(ed).imports.waiting.push_back(found),
        Err(why) => ed.set_message(format!("Bookmarks not imported: {why}")),
    }
}

/// The imports being read, and those read and waiting to be asked about.
#[derive(Default)]
pub(crate) struct Imports {
    running: usize,
    waiting: VecDeque<Found>,
}

/// The browsers whose profiles are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Browser {
    Zen,
    Firefox,
}

impl Browser {
    fn name(self) -> &'static str {
        match self {
            Browser::Zen => "Zen",
            Browser::Firefox => "Firefox",
        }
    }

    /// Its profiles' directory, under the home directory.
    fn profiles(self) -> &'static str {
        match self {
            Browser::Zen => "Library/Application Support/zen/Profiles",
            Browser::Firefox => "Library/Application Support/Firefox/Profiles",
        }
    }

    /// The files of a profile in `dir` that hold bookmarks, by name.
    fn files_in(self, files: &FileAccess, dir: &Path) -> Vec<&'static str> {
        let mut names = vec![firefox::PLACES];
        if self == Browser::Zen {
            names.push(firefox::ZEN_SESSIONS);
        }
        names
            .into_iter()
            .filter(|name| files.metadata(&dir.join(name)).is_ok())
            .collect()
    }
}

/// What a profile's files hold, shortly.
fn profile_annotation(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| match *name {
            firefox::PLACES => "bookmarks",
            _ => "pinned tabs",
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

pub trait BookmarkImport {
    /// A path the owner typed, or the default under the home directory.
    fn import_path(&self, typed: Option<&str>, default: &str) -> Result<PathBuf, WireError>;

    /// Import Emacs's bookmarks from bookmark.el's `file` (`~/.emacs.d/bookmarks`, or
    /// `~/.config/emacs/bookmarks`, when `None`), and eww's from `eww-bookmarks` beside it.
    fn bookmarks_import_emacs(&mut self, file: Option<&str>) -> Result<(), WireError>;

    /// Whether an import is being read, or waits for its question to be asked.
    fn bookmarks_import_busy(&self) -> bool;

    /// Take what the imports read, and ask about the next once the minibuffer is free.
    /// From [`Ed::poll_background`].
    fn bookmarks_poll(&mut self) -> bool;

    /// How many of `found` edom has already.
    fn bookmarks_known(&self, found: &[Bookmark]) -> usize;

    /// Merge `found` into the bookmarks: one edom has (the same URL, or the same file and
    /// name) takes the import's title, line and keyword, and keeps its name and place in
    /// the list; a new one goes at the end, under a name of its own (`name<2>` when
    /// taken). An imported keyword with white space is dropped; one word, it is taken from
    /// any other bookmark that held it (R44). Returns how many were added, how many
    /// changed, and the keywords taken from other bookmarks.
    fn bookmarks_merge(&mut self, found: Vec<Bookmark>) -> (usize, usize, Vec<String>);
}

impl BookmarkImport for Ed<'_> {
    fn import_path(&self, typed: Option<&str>, default: &str) -> Result<PathBuf, WireError> {
        match typed {
            Some(typed) => {
                let dir = self
                    .local_default_directory(self.current_buffer())
                    .or_else(|| self.files().home_dir())
                    .unwrap_or_else(|| PathBuf::from("/"));
                Ok(self.expand_path(typed, &dir))
            }
            None => self
                .files()
                .home_dir()
                .map(|home| home.join(default))
                .ok_or_else(|| bookmark_error("There is no home directory")),
        }
    }

    fn bookmarks_import_emacs(&mut self, file: Option<&str>) -> Result<(), WireError> {
        let given = file.is_some();
        let mut file = self.import_path(file, ".emacs.d/bookmarks")?;
        let exists = |ed: &Ed, path: &Path| ed.files().metadata(path).is_ok();
        if !given && !exists(self, &file) && !exists(self, &file.with_file_name("eww-bookmarks")) {
            if let Some(home) = self.files().home_dir() {
                let other = home.join(".config/emacs/bookmarks");
                if exists(self, &other) {
                    file = other;
                }
            }
        }
        let source = format!("Emacs's {}", self.abbreviate_path(&file));
        let home = self.files().home_dir();
        bookmarks_import_run(self, source.clone(), move |files| {
            let mut found = Found::new(source.clone());
            let eww = file.with_file_name("eww-bookmarks");
            let mut read_any = false;
            for (path, eww_format) in [(&file, false), (&eww, true)] {
                let bytes = match files.read(path, EMACS_LIMIT) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind == edom_api::fs::FsErrorKind::NotFound => continue,
                    Err(error) => return Err(format!("Cannot read {}: {error}", path.display())),
                };
                read_any = true;
                let text = String::from_utf8_lossy(&bytes);
                let read = if eww_format {
                    emacs::eww_bookmarks(&text, &mut found)
                } else {
                    emacs::bookmark_file(&text, home.as_deref(), files, &mut found)
                };
                read.map_err(|why| format!("Cannot read {}: {why}", path.display()))?;
            }
            if !read_any {
                return Err(format!(
                    "There are no Emacs bookmarks in {}",
                    file.display()
                ));
            }
            Ok(found)
        });
        Ok(())
    }

    fn bookmarks_import_busy(&self) -> bool {
        bm_ref(self).imports.running > 0 || !bm_ref(self).imports.waiting.is_empty()
    }

    fn bookmarks_poll(&mut self) -> bool {
        let mut changed = false;
        if self.minibuffer().is_none() {
            if let Some(found) = bm_mut(self).imports.waiting.pop_front() {
                bookmarks_import_ask(self, found);
                changed = true;
            }
        }
        changed
    }

    // spec: packages/bookmark#P4
    fn bookmarks_known(&self, found: &[Bookmark]) -> usize {
        let places: HashSet<PlaceKey<'_>> = bm_ref(self).list.iter().map(place_key).collect();
        found
            .iter()
            .filter(|f| places.contains(&place_key(f)))
            .count()
    }

    // spec: packages/bookmark#P4, packages/bookmark#R63
    fn bookmarks_merge(&mut self, found: Vec<Bookmark>) -> (usize, usize, Vec<String>) {
        let (mut added, mut updated) = (0, 0);
        let mut taken = Vec::new();
        // Linear in the bookmarks found and the list (P4): the list's places, names and
        // keywords by index, kept up to date as bookmarks are added.
        let list = &bm_ref(self).list;
        let mut at_place: HashMap<OwnedPlaceKey, usize> = HashMap::new();
        let mut names: HashSet<String> = HashSet::new();
        let mut keywords: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, b) in list.iter().enumerate() {
            at_place.entry(owned_place_key(b)).or_insert(i);
            names.insert(b.name.clone());
            if let Some(k) = &b.keyword {
                keywords.entry(k.to_ascii_lowercase()).or_default().push(i);
            }
        }
        for mut new in found {
            // R36's invariants: a keyword is one word, and only a page's.
            if new.keyword.as_ref().is_some_and(|k| {
                k.is_empty()
                    || k.contains(char::is_whitespace)
                    || !matches!(new.place, BookmarkPlace::Page { .. })
            }) {
                new.keyword = None;
            }
            let key = owned_place_key(&new);
            if let Some(keyword) = &new.keyword {
                let holders = keywords
                    .remove(&keyword.to_ascii_lowercase())
                    .unwrap_or_default();
                let mut kept = Vec::new();
                for i in holders {
                    let b = &mut bm_mut(self).list[i];
                    if !b
                        .keyword
                        .as_ref()
                        .is_some_and(|k| k.eq_ignore_ascii_case(keyword))
                    {
                        continue;
                    }
                    if same_place(b, &new) {
                        kept.push(i);
                    } else {
                        b.keyword = None;
                        taken.push(format!("{keyword} (from {})", b.name));
                    }
                }
                if !kept.is_empty() {
                    keywords.insert(keyword.to_ascii_lowercase(), kept);
                }
            }
            match at_place.get(&key).copied() {
                Some(i) => {
                    let old = &mut bm_mut(self).list[i];
                    let before = old.clone();
                    match (&mut old.place, new.place) {
                        (
                            BookmarkPlace::Page { title, .. },
                            BookmarkPlace::Page { title: t, .. },
                        ) if t.is_some() => *title = t,
                        (BookmarkPlace::File { line, .. }, BookmarkPlace::File { line: l, .. }) => {
                            *line = l;
                        }
                        _ => {}
                    }
                    if let Some(keyword) = new.keyword {
                        keywords
                            .entry(keyword.to_ascii_lowercase())
                            .or_default()
                            .push(i);
                        old.keyword = Some(keyword);
                    }
                    if *old != before {
                        updated += 1;
                    }
                }
                None => {
                    let base = crate::clean_name(&new.name);
                    let base = if base.is_empty() {
                        "bookmark".to_owned()
                    } else {
                        base
                    };
                    let name = edom_api::text::unique_name(&base, |n| names.contains(n));
                    names.insert(name.clone());
                    new.name = name;
                    let i = bm_ref(self).list.len();
                    // A file bookmark's place is its path and name: keyed by its new name.
                    at_place.entry(owned_place_key(&new)).or_insert(i);
                    if let Some(keyword) = &new.keyword {
                        keywords
                            .entry(keyword.to_ascii_lowercase())
                            .or_default()
                            .push(i);
                    }
                    bm_mut(self).list.push(new);
                    added += 1;
                }
            }
        }
        (added, updated, taken)
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// The one path argument a command was given, if any.
fn path_arg(inv: &edom_api::Invocation) -> Result<Option<String>, WireError> {
    Ok(strings(inv)?.first().map(|s| (*s).to_owned()))
}

pub(crate) fn install(ed: &mut Ed) {
    ed.define_command(
        Command::new(
            "bookmark-import-zen",
            Effect::External,
            "Import Zen's bookmarks, as one flat list: those of its places database (with their \
             keywords), then its Essentials and its pinned tabs, workspace by workspace. Folders \
             and tags are not kept. Reads the profile with \
             bookmarks in ~/Library/Application Support/zen/Profiles, asking which when several \
             have some; given a directory as an argument, reads the profiles in it, or the \
             profile it is. Zen's files are copied and the copy read, by /usr/bin/sqlite3; \
             nothing of Zen's is written. Says what it found and asks before keeping any; run \
             again, it updates the bookmarks it imported before instead of adding them twice.",
            here!(),
        )
        .run(|ed, inv| bookmarks_import_browser(ed, Browser::Zen, path_arg(inv)?.as_deref())),
    );
    ed.define_command(
        Command::new(
            "bookmark-import-firefox",
            Effect::External,
            "Import Firefox's bookmarks as one flat list in the order of its folders, with their \
             keywords, as bookmark-import-zen does Zen's: from the profile with bookmarks in \
             ~/Library/Application Support/Firefox/Profiles, or in the directory given.",
            here!(),
        )
        .run(|ed, inv| bookmarks_import_browser(ed, Browser::Firefox, path_arg(inv)?.as_deref())),
    );
    ed.define_command(
        Command::new(
            "bookmark-import-emacs",
            Effect::External,
            "Import Emacs's bookmarks from bookmark.el's file (~/.emacs.d/bookmarks, or the \
             file given): a file's bookmark at the line of its position (found by the text that \
             followed it, if the file changed), an eww or w3m bookmark as a page; and eww's \
             bookmarks from eww-bookmarks beside it. Says what it found and asks \
             before keeping any; run again, it updates instead of adding twice. Emacs's files \
             are only read.",
            here!(),
        )
        .run(|ed, inv| ed.bookmarks_import_emacs(path_arg(inv)?.as_deref())),
    );
}

/// Import the bookmarks of a profile of `browser` in `dir` (its profiles' directory
/// when `None`; or a profile's own directory): the one profile with bookmarks, or one
/// read in the minibuffer when several have them.
pub(crate) fn bookmarks_import_browser(
    ed: &mut Ed,
    browser: Browser,
    dir: Option<&str>,
) -> Result<(), WireError> {
    let dir = ed.import_path(dir, browser.profiles())?;
    let mut profiles: Vec<(String, PathBuf, Vec<&'static str>)> = Vec::new();
    let leaf = |path: &Path| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    };
    let here = browser.files_in(&ed.files(), &dir);
    if !here.is_empty() {
        profiles.push((leaf(&dir), dir.clone(), here));
    } else {
        let entries = ed.files().list(&dir, 10_000).map_err(|error| {
            bookmark_error(format!(
                "No {} profiles in {}: {error}",
                browser.name(),
                ed.abbreviate_path(&dir)
            ))
        })?;
        for entry in entries.into_iter().filter(|e| e.is_dir) {
            let path = dir.join(&entry.name);
            let found = browser.files_in(&ed.files(), &path);
            if !found.is_empty() {
                profiles.push((entry.name, path, found));
            }
        }
        profiles.sort_by(|a, b| a.0.cmp(&b.0));
    }
    match profiles.len() {
        0 => Err(bookmark_error(format!(
            "No {} profile in {} has bookmarks",
            browser.name(),
            ed.abbreviate_path(&dir)
        ))),
        1 => {
            let (name, path, _) = profiles.remove(0);
            bookmarks_import_profile(ed, browser, name, path);
            Ok(())
        }
        _ => {
            let candidates = profiles
                .iter()
                .map(|(name, _, files)| Candidate::annotated(name, profile_annotation(files)))
                .collect();
            let question = format!("Import bookmarks from {} profile: ", browser.name());
            let prompt = Prompt::call(question, move |ed, answer| {
                if let Some((name, path, _)) = profiles.iter().find(|p| p.0 == answer) {
                    bookmarks_import_profile(ed, browser, name.clone(), path.clone());
                }
                Ok(AfterPrompt::Done)
            })
            .candidates(candidates)
            .require_match(true);
            ed.prompt(prompt)
        }
    }
}

/// Read the profile `name` of `browser` in `dir` on a worker thread.
pub(crate) fn bookmarks_import_profile(ed: &mut Ed, browser: Browser, name: String, dir: PathBuf) {
    let source = format!("{}'s {name} profile", browser.name());
    let processes = ed.processes().clone();
    bookmarks_import_run(ed, source.clone(), move |files| {
        let mut found = Found::new(source);
        let places = dir.join(firefox::PLACES);
        if files.metadata(&places).is_ok() {
            firefox::read_places(files, &processes, &places, &mut found)?;
        }
        let sessions = dir.join(firefox::ZEN_SESSIONS);
        if browser == Browser::Zen && files.metadata(&sessions).is_ok() {
            firefox::read_zen_sessions(files, &sessions, &mut found)?;
        }
        Ok(found)
    });
}

/// Run `read` on a worker thread; what it found is asked about when it is done.
pub(crate) fn bookmarks_import_run(
    ed: &mut Ed,
    source: String,
    read: impl FnOnce(&FileAccess) -> Result<Found, String> + Send + 'static,
) {
    let files = ed.files().clone();
    bm_mut(ed).imports.running += 1;
    let spawned = ed.spawn_job(Job::new("bookmark"), move |_| read(&files), imported);
    match spawned {
        Ok(_) => ed.set_message(format!("Reading the bookmarks of {source}...")),
        Err(error) => {
            let why = format!("Cannot start a thread: {}", error.message);
            ed.run_soon(move |ed| imported(ed, Err(why)));
        }
    }
}

/// Say what `found` holds and ask, by a question only a key answers, whether to keep it.
pub(crate) fn bookmarks_import_ask(ed: &mut Ed, found: Found) {
    let n = found.bookmarks.len();
    let mut said = format!("{n} bookmark{} from {}", plural(n), found.source);
    if !found.skipped.is_empty() {
        let skipped: Vec<String> = found.skipped.iter().map(|(s, n)| s.describe(*n)).collect();
        said.push_str(&format!(" (passed over: {})", skipped.join(", ")));
    }
    if n == 0 {
        ed.set_message(format!("No bookmarks to import: {said}"));
        return;
    }
    let known = ed.bookmarks_known(&found.bookmarks);
    said.push_str(&format!("; {known} already in edom"));
    if found.missing_files > 0 {
        let m = found.missing_files;
        said.push_str(&format!("; {m} whose file is missing"));
    }
    let prompt = Prompt::call(
        format!("{said}. Import them? (yes or no) "),
        move |ed, answer| {
            if answer != "yes" {
                ed.set_message("No bookmarks imported");
                return Ok(AfterPrompt::Done);
            }
            let (added, updated, taken) = ed.bookmarks_merge(found.bookmarks.clone());
            ed.save_bookmarks()?;
            let mut said = format!(
                "Imported {added} new bookmark{} from {}; {updated} updated",
                plural(added),
                found.source
            );
            if !taken.is_empty() {
                said.push_str(&format!(
                    "; keyword{} taken from other bookmarks: {}",
                    plural(taken.len()),
                    taken.join(", ")
                ));
            }
            ed.set_message(said);
            Ok(AfterPrompt::Done)
        },
    )
    .candidates(vec![Candidate::new("no"), Candidate::new("yes")])
    .require_match(true)
    .owner_only();
    if let Err(error) = ed.prompt(prompt) {
        ed.set_message(error.message);
    }
}
