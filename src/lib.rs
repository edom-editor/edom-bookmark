//! Bookmarks: names for places to come back to, as Emacs's bookmark.el (decision 0024), the
//! `bookmark` package (BM-0001; named so by decision 0138, its file's head is still
//! `edom-bookmarks`). It was `core/src/bookmarks/`.
//!
//! A bookmark is a name and a place: a page, by its URL and the title it had, or a file,
//! by its path and a line. `bookmark-set` names the place of the current buffer;
//! `bookmark-jump` goes to one; `bookmark-delete`, `bookmark-rename` and the list buffer
//! (`*Bookmarks*`, `bookmark-bmenu-list`) keep them. They are kept in one file ([`Ed::set_bookmark_file`]),
//! mode 0600, written whole and atomically after every change; without one they last until
//! edom quits.
//!
//! A private page leaves nothing on disk unless the owner says otherwise (WV-0034): setting
//! a bookmark on one asks first, and the bookmark records that it was private, so that
//! jumping to it opens it in the private profile again. Any other page bookmark opens in
//! the profile of the page it is jumped from. The URL is kept whole, query included: the
//! owner chose to keep it, and it is shown when the bookmark is set.
//!
//! A page's bookmark can have a keyword, as Firefox's: the bookmarks imported from Zen,
//! Firefox and Emacs keep theirs ([`import`], decision 0025). The bookmarks are one flat
//! list, in the order the file keeps (decision 0034): no folders, no tags.

mod edit;
mod emacs;
mod export;
mod firefox;
mod functions;
mod import;
mod mozlz4;
pub mod sync;

use std::path::{Path, PathBuf};

use edom_protocol::{BufferId, Effect, Sexp, Value, WireError};

use edom_api::evil::{EvilState, EVIL_LEADER_LAYER};
use edom_api::here;
use edom_api::package::{
    event, service, MajorMode, Manifest, NativePackage, SettingKind, SettingSpec,
    TABULATED_LIST_MODE,
};
use edom_api::section::Line;
use edom_api::tabulated::{Cell, Column, Entry, PrintPoint, TabulatedList};
use edom_api::Command;
use edom_api::Invocation;
use edom_api::NODE_PRECEDENCE;
use edom_api::{keyword_url, Ed, GLOBAL_LAYER};
use edom_api::{AfterPrompt, Candidate, Category, Prompt, BAD_INPUT};

use edom_protocol::sexp::{field, fields, number, string, tagged};

pub use edit::BookmarkEdit;
pub use export::BookmarkExport;
pub use import::BookmarkImport;
pub use sync::{
    http_date, BookmarkSync, SyncConfig as BookmarkSyncConfig, BOOKMARK_SYNC_DEBOUNCE,
    BOOKMARK_SYNC_ERROR, BOOKMARK_SYNC_INTERVAL, BOOKMARK_SYNC_STATE_FILE, FLOCCUS_FILE_NAME,
};

/// Every extension trait of the package, for its callers and tests.
pub mod prelude {
    pub use crate::{BookmarkCommands, BookmarkEdit, BookmarkExport, BookmarkImport, BookmarkSync};
}

/// The package's name.
pub const PACKAGE: &str = "edom-bookmark";

/// The buffer that lists the bookmarks.
pub const BOOKMARKS_BUFFER: &str = "*Bookmarks*";

/// The major mode of [`BOOKMARKS_BUFFER`], as Emacs's.
pub const BOOKMARK_BMENU_MODE: &str = "bookmark-bmenu-mode";
/// The keys of [`BOOKMARKS_BUFFER`], in any state.
pub const BOOKMARKS_LAYER: &str = "bookmarks";
/// Its keys in evil's normal state.
pub const BOOKMARKS_NORMAL_LAYER: &str = "bookmarks/normal";
/// Its keys when evil is off.
pub const BOOKMARKS_EMACS_LAYER: &str = "bookmarks/emacs";
/// The keys of [`BOOKMARKS_BUFFER`] while its names and places are edited as text
/// (`C-x C-q`).
/// The command that lists the bookmarks, bookmark.el's.
pub const LIST_COMMAND: &str = "bookmark-bmenu-list";

pub const BOOKMARKS_EDIT_LAYER: &str = "bookmark-edit";
/// Error kind: no such bookmark, nothing to bookmark here, the file cannot be read.
pub const BOOKMARK_ERROR: &str = "bookmark-error";
/// The version of the bookmark file this build writes. A file with a higher one is not
/// read, and not written over. Version 2 added folders, tags and keywords; version 3
/// dropped folders and tags (decision 0034). A file of version 1 or 2 is read, its
/// folders and tags passed over, and written as version 3 when the bookmarks next change.
pub const BOOKMARKS_VERSION: i64 = 3;
/// A bookmark file larger than this is not read, and a change that would write one is
/// refused (R38).
pub const BOOKMARK_FILE_LIMIT: u64 = 4 * 1024 * 1024;

/// The refusal of a change past [`BOOKMARK_FILE_LIMIT`].
pub(crate) const TOO_LARGE: &str = "The bookmarks would take more than 4 MiB; nothing was changed";

/// Lines of [`BOOKMARKS_BUFFER`] above the first bookmark.
const LIST_HEADER: usize = 2;

/// Where a bookmark goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookmarkPlace {
    /// A page by its URL, kept whole, and the title it had. `private` says it was set on a
    /// page of the private profile, and opens there again.
    Page {
        url: String,
        title: Option<String>,
        private: bool,
    },
    /// A file by its absolute path, and a line counted from 1.
    File { path: PathBuf, line: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub name: String,
    pub place: BookmarkPlace,
    /// A page's keyword, as Firefox's: typed at `browse-url`, with words after it, it opens
    /// the page with the words in place of `%s` in its URL. At most one bookmark has a
    /// given keyword; keywords are matched without regard to case.
    pub keyword: Option<String>,
}

impl Bookmark {
    /// A bookmark of `place` under `name`, with no keyword.
    pub fn new(name: impl Into<String>, place: BookmarkPlace) -> Bookmark {
        Bookmark {
            name: name.into(),
            place,
            keyword: None,
        }
    }
}

/// The bookmarks and where they are kept.
#[derive(Default)]
pub(crate) struct Bookmarks {
    /// In the file's order: most recently set first, imported ones after in the order of
    /// their source, unless reordered by hand.
    list: Vec<Bookmark>,
    /// The file (the setting `default-file`) could not be read or is of a newer version: it
    /// is not written over.
    keep_file: bool,
    /// The list as last read or accepted for writing: what a change that would make the
    /// file too large goes back to (R38).
    saved: Vec<Bookmark>,
    /// A bookmark file was read (or tried) since the package was enabled: a value of
    /// `default-file` handed over after this is one set while the package runs (R37).
    loaded: bool,
    /// For each line of [`BOOKMARKS_BUFFER`] below its header, what it shows.
    listed: Vec<Row>,
    /// The bookmarks flagged for deletion in the list (`d`), deleted by `x`: each as it was
    /// flagged, so that a flag goes with its bookmark and never passes to another that
    /// takes its name (R65).
    flagged: Vec<Bookmark>,
    /// The last write of the bookmark file failed: the list holds what the file does not,
    /// and the sync's base on disk waits for it (R39, R58).
    file_behind: bool,
    /// The list's names and places being edited as text (`C-x C-q`).
    editing: Option<edit::Editing>,
    /// Imports being read or waiting for a yes.
    pub(crate) imports: import::Imports,
    /// The sync with floccus's file (WV-0055).
    pub(crate) sync: sync::Sync,
}

fn bookmark_error(message: impl Into<String>) -> WireError {
    WireError::new(BOOKMARK_ERROR, message)
}

/// What a line of [`BOOKMARKS_BUFFER`] below its header shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Row {
    Bookmark(String),
    Blank,
}

/// The bookmarks as the file keeps them.
pub(crate) fn bookmarks_text(list: &[Bookmark]) -> String {
    let mut out = String::from(";; edom's bookmarks (decision 0024). Written by edom.\n");
    out.push_str(&format!("(edom-bookmarks (version {BOOKMARKS_VERSION})"));
    for bookmark in list {
        let mut items = vec![tagged("name", [Sexp::str(bookmark.name.as_str())])];
        match &bookmark.place {
            BookmarkPlace::Page {
                url,
                title,
                private,
            } => {
                items.push(tagged("url", [Sexp::str(url.as_str())]));
                if let Some(title) = title {
                    items.push(tagged("title", [Sexp::str(title.as_str())]));
                }
                if *private {
                    items.push(tagged("private", []));
                }
            }
            BookmarkPlace::File { path, line } => {
                items.push(tagged("file", [Sexp::str(path.to_string_lossy().as_ref())]));
                items.push(tagged("line", [edom_protocol::sexp::int(*line)]));
            }
        }
        if let Some(keyword) = &bookmark.keyword {
            items.push(tagged("keyword", [Sexp::str(keyword.as_str())]));
        }
        out.push_str("\n  ");
        out.push_str(&tagged("bookmark", items).to_string());
    }
    out.push_str(")\n");
    out
}

/// Read the bookmarks of a file's text. Fields this build does not know are passed over,
/// among them the `folder` and `tags` of a version 2 file; a bookmark without a name or a
/// place is left out.
pub(crate) fn bookmarks_from_text(text: &str) -> Result<Vec<Bookmark>, String> {
    // The comment line: the protocol's reader has no comments.
    let body: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with(";;"))
        .collect::<Vec<_>>()
        .join("\n");
    let sexp = Sexp::parse(&body).map_err(|e| e.to_string())?;
    let items = match sexp.as_list() {
        // The file format is `edom-bookmarks` (decision 0024); the package's rename to
        // `bookmark` (0136) is not the file's, though a build wrote `edom-bookmark` for a day.
        Some([head, rest @ ..])
            if matches!(head.as_sym(), Some("edom-bookmarks" | "edom-bookmark")) =>
        {
            rest
        }
        _ => return Err("it does not start with (edom-bookmarks".to_owned()),
    };
    let version = field(items, "version")
        .and_then(|rest| rest.first())
        .and_then(Sexp::as_int)
        .ok_or("it has no version")?;
    if version > BOOKMARKS_VERSION {
        return Err(format!(
            "written by a newer version (format {version}, this build reads {BOOKMARKS_VERSION})"
        ));
    }
    let mut list: Vec<Bookmark> = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut keywords = std::collections::HashSet::new();
    for items in fields(items, "bookmark") {
        // The model's invariants, whatever the file holds (R36): a trimmed name, not
        // empty, the first of a name kept; a keyword only on a page, one word, unique
        // without regard to ASCII case.
        let Some(name) = string(items, "name").map(str::trim) else {
            continue;
        };
        if name.is_empty() || names.contains(name) {
            continue;
        }
        let place = if let Some(url) = string(items, "url") {
            BookmarkPlace::Page {
                url: url.to_owned(),
                title: string(items, "title").map(str::to_owned),
                private: field(items, "private").is_some(),
            }
        } else {
            let Some(file) = string(items, "file") else {
                continue;
            };
            BookmarkPlace::File {
                path: PathBuf::from(file),
                line: number(items, "line").max(1),
            }
        };
        let keyword = string(items, "keyword")
            .filter(|_| matches!(place, BookmarkPlace::Page { .. }))
            .filter(|k| !k.is_empty() && !k.contains(char::is_whitespace))
            .filter(|k| !keywords.contains(&k.to_ascii_lowercase()))
            .map(str::to_owned);
        if let Some(keyword) = &keyword {
            keywords.insert(keyword.to_ascii_lowercase());
        }
        names.insert(name.to_owned());
        list.push(Bookmark {
            name: name.to_owned(),
            place,
            keyword,
        });
    }
    Ok(list)
}

pub trait BookmarkCommands {
    /// Keep the bookmarks in `file` from now on, and read the ones it holds; `None` keeps
    /// them in memory only (the default). A missing file holds none. A file that cannot
    /// be read or understood is left alone, not written over, and said.
    /// The package's setting `default-file`.
    fn set_bookmark_file(&mut self, file: Option<PathBuf>) -> Result<(), WireError>;

    /// The setting `default-file` changed: read the bookmarks of the file it names now.
    fn bookmark_file_changed(&mut self) -> Result<(), WireError>;

    /// The file the bookmarks are kept in: the setting `default-file`, `bookmark-default-file`, `~/` expanded.
    fn bookmark_file(&self) -> Option<PathBuf>;

    /// The bookmarks, most recently set first.
    fn bookmarks(&self) -> &[Bookmark];

    /// The bookmark called `name`.
    fn bookmark(&self, name: &str) -> Option<&Bookmark>;

    fn save_bookmarks(&mut self) -> Result<(), WireError>;

    /// What a bookmark set in `buffer` would keep, and the name it is offered under.
    fn bookmark_place_of(&self, buffer: BufferId) -> Result<(BookmarkPlace, String), WireError>;

    /// Keep `place` under `name`, in place of a bookmark of that name if there is one,
    /// whose keyword it keeps if both are pages.
    fn bookmark_store(&mut self, name: &str, place: BookmarkPlace) -> Result<(), WireError>;

    /// Set a bookmark on what `buffer` shows: under `name`, or a name read in the
    /// minibuffer (the page's title or the file's name to start with). On a private page
    /// the owner is asked first, by a question only a key can answer.
    fn bookmark_set(&mut self, buffer: BufferId, name: Option<String>) -> Result<(), WireError>;

    fn bookmark_name_then_store(
        &mut self,
        place: BookmarkPlace,
        default: String,
        name: Option<String>,
    ) -> Result<(), WireError>;

    /// Forget the bookmark called `name`.
    fn bookmark_delete(&mut self, name: &str) -> Result<(), WireError>;

    /// Call bookmark `old` `new`. A bookmark already called `new` is replaced.
    fn bookmark_rename(&mut self, old: &str, new: &str) -> Result<(), WireError>;

    /// Go to the bookmark called `name`: a page opens as `browse-url` opens one, in the
    /// profile of the page jumped from (private if the bookmark was set on a private
    /// page); a file is visited at the bookmark's line.
    fn bookmark_jump(&mut self, name: &str) -> Result<(), WireError>;

    /// The bookmarks as candidates, each annotated with where it goes.
    fn bookmark_candidates(&self) -> Vec<Candidate>;

    /// Where `bookmark` goes, shortly: a page's host and URL, a file's path and line; then
    /// its keyword.
    fn bookmark_annotation(&self, bookmark: &Bookmark) -> String;

    /// The URL that `input` typed at `browse-url` names through a bookmark's keyword: its
    /// first word is the keyword, and the words after it go in place of `%s` in the URL
    /// (encoded as a query's words are) or of `%S` (as typed), as Firefox does. A URL with
    /// neither opens as it is.
    fn bookmark_keyword_url(&self, input: &str) -> Option<String>;

    /// The keywords of the page bookmarks and their URLs, in the bookmarks' order.
    fn bookmark_keywords(&self) -> Vec<(String, String)>;

    /// Read a bookmark's name in the minibuffer and run `command` with it.
    fn bookmark_read(&mut self, question: &str, command: &str) -> Result<(), WireError>;

    /// Where the bookmark a preview selects goes, as a file and a line, if it is a file's:
    /// a page is not loaded to be previewed.
    fn bookmark_preview_place(&self, name: &str) -> Option<(PathBuf, usize)>;

    /// Where a bookmark goes, as the list shows it: a page's URL, a file's path and line.
    fn bookmark_place_text(&self, bookmark: &Bookmark) -> String;

    /// Show the bookmarks in [`BOOKMARKS_BUFFER`].
    fn bookmarks_list(&mut self) -> Result<BufferId, WireError>;

    /// Turn the list's keys on in `buffer` (and its editing keys off), or the other way.
    fn bookmarks_list_layers(&mut self, buffer: BufferId, on: bool) -> Result<(), WireError>;

    fn bookmarks_fill(&mut self, buffer: BufferId);

    /// Bring [`BOOKMARKS_BUFFER`] in line with the bookmarks, if it is there.
    fn bookmarks_refresh_list(&mut self);
}

impl BookmarkCommands for Ed<'_> {
    // ----- the file ------------------------------------------------------------------------

    fn set_bookmark_file(&mut self, file: Option<PathBuf>) -> Result<(), WireError> {
        let value = match file {
            Some(file) => Value::Str(file.to_string_lossy().into_owned()),
            None => Value::nil(),
        };
        self.set_setting(&format!("{PACKAGE}-default-file"), value)
    }

    fn bookmark_file_changed(&mut self) -> Result<(), WireError> {
        let file = self.bookmark_file();
        // Handed over at enable (an init file's value), or set while the package runs.
        let at_enable = !std::mem::replace(&mut bm_mut(self).loaded, true);
        let read = match &file {
            None => Ok(Vec::new()),
            Some(file) => match self.files().read(file, BOOKMARK_FILE_LIMIT) {
                Ok(bytes) => String::from_utf8(bytes)
                    .map_err(|_| "it is not UTF-8".to_owned())
                    .and_then(|text| bookmarks_from_text(&text)),
                Err(error) if error.kind == edom_api::fs::FsErrorKind::NotFound => Ok(Vec::new()),
                Err(error) => Err(error.message),
            },
        };
        match read {
            Ok(list) => {
                let bookmarks = bm_mut(self);
                bookmarks.keep_file = false;
                bookmarks.file_behind = false;
                bookmarks.saved.clone_from(&list);
                bookmarks.list = list;
                // The base is the old file's: the next sync reads the one beside this
                // file (R46).
                self.bookmark_sync_file_changed();
                self.bookmarks_refresh_list();
                Ok(())
            }
            Err(why) => {
                let error = bookmark_error(format!(
                    "The bookmarks in {} were not read: {why}; they are kept as they are and \
                     new ones last until edom quits",
                    file.as_deref().unwrap_or(Path::new("")).display()
                ));
                if !at_enable {
                    // Refused: the value goes back, and the package's state is as it was,
                    // writing to the old file (R37a).
                    return Err(error);
                }
                // Handed over at enable: the package still enables; the file is not
                // written over, and new bookmarks last until edom quits (R37b, R2).
                let bookmarks = bm_mut(self);
                bookmarks.keep_file = true;
                bookmarks.list.clear();
                bookmarks.saved.clear();
                self.bookmark_sync_file_changed();
                self.set_message(error.message);
                Ok(())
            }
        }
    }

    fn bookmark_file(&self) -> Option<PathBuf> {
        match self
            .setting::<String>("edom-bookmark-default-file")
            .filter(|f| !f.trim().is_empty())
        {
            Some(file) => Some(self.expand_path(&file, Path::new("/"))),
            // The session's own place (decision 0151): the app's Application Support.
            None => self.user_data_dir().map(|dir| dir.join("bookmarks")),
        }
    }

    fn bookmarks(&self) -> &[Bookmark] {
        &bm_ref(self).list
    }

    fn bookmark(&self, name: &str) -> Option<&Bookmark> {
        bm_ref(self).list.iter().find(|b| b.name == name)
    }

    fn save_bookmarks(&mut self) -> Result<(), WireError> {
        // What edom writes it must be able to read back (R38): a change past the limit is
        // taken back whole, kept nowhere and synced nowhere.
        let text = bookmarks_text(&bm_ref(self).list);
        if text.len() as u64 > BOOKMARK_FILE_LIMIT {
            let bookmarks = bm_mut(self);
            bookmarks.list.clone_from(&bookmarks.saved);
            self.bookmarks_refresh_list();
            return Err(bookmark_error(TOO_LARGE));
        }
        let bookmarks = bm_mut(self);
        bookmarks.saved.clone_from(&bookmarks.list);
        // Every change is one for the sync to carry (unless the sync made it).
        self.bookmark_sync_changed();
        // Flags only on the very bookmarks flagged: one deleted, or replaced or changed by
        // another source, loses its flag (R65).
        // spec: packages/bookmark#R65
        let bookmarks = bm_mut(self);
        let list = &bookmarks.list;
        bookmarks.flagged.retain(|flagged| list.contains(flagged));
        self.bookmarks_refresh_list();
        let Some(file) = self.bookmark_file() else {
            return Ok(());
        };
        if bm_ref(self).keep_file {
            return Ok(());
        }
        bm_mut(self).file_behind = true;
        if let Some(dir) = file.parent() {
            if self.files().metadata(dir).is_err() {
                self.files().create_dir_all(dir).map_err(|error| {
                    bookmark_error(format!("Cannot make {}: {error}", dir.display()))
                })?;
            }
        }
        // With backups of what was there (FILES-0017).
        self.files()
            .write_private_kept(&file, text.as_bytes())
            .map_err(|error| bookmark_error(format!("Cannot write {}: {error}", file.display())))?;
        bm_mut(self).file_behind = false;
        Ok(())
    }

    // ----- changing ------------------------------------------------------------------------

    fn bookmark_place_of(&self, buffer: BufferId) -> Result<(BookmarkPlace, String), WireError> {
        if let Some(page) = self.page(buffer) {
            if self.web_extension_page(buffer).is_some() {
                return Err(bookmark_error(
                    "An extension's own page cannot be bookmarked",
                ));
            }
            let url = page.url().to_owned();
            let title = page.title().map(str::to_owned);
            let private =
                self.is_web_page(buffer) && self.web_profile(buffer) == edom_api::PRIVATE_PROFILE;
            let name = title.clone().unwrap_or_else(|| url.clone());
            return Ok((
                BookmarkPlace::Page {
                    url,
                    title,
                    private,
                },
                name,
            ));
        }
        if let Some(path) = self.buffer_file(buffer) {
            let leaf = self.buf(buffer)?;
            let line = leaf.line_of(leaf.point()) + 1;
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            return Ok((
                BookmarkPlace::File {
                    path: path.to_owned(),
                    line,
                },
                name,
            ));
        }
        Err(bookmark_error(
            "Only pages and files can be bookmarked; this buffer is neither",
        ))
    }

    fn bookmark_store(&mut self, name: &str, place: BookmarkPlace) -> Result<(), WireError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(WireError::new(BAD_INPUT, "A bookmark needs a name"));
        }
        let mut bookmark = Bookmark::new(name, place);
        let replaced = self.bookmark(name).cloned();
        if let Some(old) = &replaced {
            if matches!(bookmark.place, BookmarkPlace::Page { .. }) {
                bookmark.keyword = old.keyword.clone();
            }
        }
        let replaced = replaced.is_some();
        bm_mut(self).list.retain(|b| b.name != name);
        let shown = match &bookmark.place {
            BookmarkPlace::Page { url, .. } => url.clone(),
            BookmarkPlace::File { path, line } => {
                format!("{}:{line}", self.abbreviate_path(path))
            }
        };
        bm_mut(self).list.insert(0, bookmark);
        self.save_bookmarks()?;
        let verb = if replaced { "Replaced" } else { "Bookmarked" };
        self.set_message(format!("{verb} {name}: {shown}"));
        Ok(())
    }

    fn bookmark_set(&mut self, buffer: BufferId, name: Option<String>) -> Result<(), WireError> {
        let (place, default) = self.bookmark_place_of(buffer)?;
        let private = matches!(place, BookmarkPlace::Page { private: true, .. });
        if !private {
            return self.bookmark_name_then_store(place, default, name);
        }
        let url = match &place {
            BookmarkPlace::Page { url, .. } => url.clone(),
            BookmarkPlace::File { .. } => String::new(),
        };
        let prompt = Prompt::call(
            format!(
                "Bookmark a private page? Its address will be saved to disk: {url} (yes or no) "
            ),
            move |ed, answer| {
                if answer != "yes" {
                    ed.set_message("Not bookmarked");
                    return Ok(AfterPrompt::Done);
                }
                ed.bookmark_name_then_store(place.clone(), default.clone(), name.clone())?;
                Ok(AfterPrompt::Done)
            },
        )
        .candidates(vec![Candidate::new("no"), Candidate::new("yes")])
        .require_match(true)
        .owner_only();
        self.prompt(prompt)
    }

    fn bookmark_name_then_store(
        &mut self,
        place: BookmarkPlace,
        default: String,
        name: Option<String>,
    ) -> Result<(), WireError> {
        if let Some(name) = name {
            return self.bookmark_store(&name, place);
        }
        let prompt = Prompt::call("Set bookmark: ", move |ed, answer| {
            ed.bookmark_store(answer, place.clone())?;
            Ok(AfterPrompt::Done)
        })
        .candidates(self.bookmark_candidates())
        .category(Category::Bookmarks)
        .initial_input(default);
        self.prompt(prompt)
    }

    fn bookmark_delete(&mut self, name: &str) -> Result<(), WireError> {
        if self.bookmark(name).is_none() {
            return Err(bookmark_error(format!("No bookmark {name}")));
        }
        bm_mut(self).list.retain(|b| b.name != name);
        self.save_bookmarks()?;
        self.set_message(format!("Deleted bookmark {name}"));
        Ok(())
    }

    fn bookmark_rename(&mut self, old: &str, new: &str) -> Result<(), WireError> {
        let new = new.trim();
        if new.is_empty() {
            return Err(WireError::new(BAD_INPUT, "A bookmark needs a name"));
        }
        let at = bm_ref(self)
            .list
            .iter()
            .position(|b| b.name == old)
            .ok_or_else(|| bookmark_error(format!("No bookmark {old}")))?;
        if old == new {
            return Ok(());
        }
        let mut renamed = bm_mut(self).list.remove(at);
        // The flag follows the rename; the one replaced takes its own away (R65).
        for flagged in &mut bm_mut(self).flagged {
            if *flagged == renamed {
                new.clone_into(&mut flagged.name);
            }
        }
        renamed.name = new.to_owned();
        bm_mut(self).list.retain(|b| b.name != new);
        let at = at.min(bm_ref(self).list.len());
        bm_mut(self).list.insert(at, renamed);
        self.save_bookmarks()?;
        self.set_message(format!("Renamed bookmark {old} to {new}"));
        Ok(())
    }

    // ----- going there ---------------------------------------------------------------------

    fn bookmark_jump(&mut self, name: &str) -> Result<(), WireError> {
        let bookmark = self
            .bookmark(name)
            .cloned()
            .ok_or_else(|| bookmark_error(format!("No bookmark {name}")))?;
        match bookmark.place {
            BookmarkPlace::Page { url, private, .. } => {
                let from = self.main_buffer();
                let profile = if private {
                    edom_api::PRIVATE_PROFILE.to_owned()
                } else if self.is_web_page(from) {
                    self.web_profile(from).to_owned()
                } else {
                    edom_api::DEFAULT_PROFILE.to_owned()
                };
                self.browse_in_profile(&url, &profile).map(|_| ())
            }
            BookmarkPlace::File { path, line } => {
                let buffer = self.visit_file(&path)?;
                self.switch_to_buffer(buffer)?;
                if let Some(leaf) = self.buffer(buffer) {
                    let last = leaf.len_lines().saturating_sub(1);
                    let pos = leaf.line_start(line.saturating_sub(1).min(last));
                    self.set_point(buffer, pos)?;
                }
                Ok(())
            }
        }
    }

    // ----- reading one ---------------------------------------------------------------------

    fn bookmark_candidates(&self) -> Vec<Candidate> {
        bm_ref(self)
            .list
            .iter()
            .map(|b| Candidate::annotated(b.name.clone(), self.bookmark_annotation(b)))
            .collect()
    }

    fn bookmark_annotation(&self, bookmark: &Bookmark) -> String {
        let mut out = match &bookmark.place {
            BookmarkPlace::Page { url, private, .. } => {
                let host = url::Url::parse(url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_default();
                let private = if *private { "  private" } else { "" };
                format!("{host}  {url}{private}")
            }
            BookmarkPlace::File { path, line } => {
                format!("{}:{line}", self.abbreviate_path(path))
            }
        };
        out.push_str(&keyword_mark(bookmark));
        out
    }

    fn bookmark_keyword_url(&self, input: &str) -> Option<String> {
        keyword_url(&self.bookmark_keywords(), input).map(|(_, url)| url)
    }

    fn bookmark_keywords(&self) -> Vec<(String, String)> {
        bm_ref(self)
            .list
            .iter()
            .filter_map(|b| match (&b.place, &b.keyword) {
                (BookmarkPlace::Page { url, .. }, Some(keyword)) => {
                    Some((keyword.clone(), url.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn bookmark_read(&mut self, question: &str, command: &str) -> Result<(), WireError> {
        if bm_ref(self).list.is_empty() {
            return Err(bookmark_error("There are no bookmarks"));
        }
        let command = command.to_owned();
        let prompt = Prompt::call(question, move |_, answer| {
            Ok(AfterPrompt::Run {
                command: command.clone(),
                prefix_arg: None,
                args: vec![Value::Str(answer.to_owned())],
            })
        })
        .candidates(self.bookmark_candidates())
        .require_match(true)
        .sorted_by_use("bookmarks")
        .category(Category::Bookmarks)
        .preview(true);
        self.prompt(prompt)
    }

    fn bookmark_preview_place(&self, name: &str) -> Option<(PathBuf, usize)> {
        match &self.bookmark(name)?.place {
            BookmarkPlace::File { path, line } => Some((path.clone(), *line)),
            BookmarkPlace::Page { .. } => None,
        }
    }

    // ----- the list ------------------------------------------------------------------------

    fn bookmark_place_text(&self, bookmark: &Bookmark) -> String {
        match &bookmark.place {
            BookmarkPlace::Page { url, private, .. } => {
                format!("{url}{}", if *private { "  (private)" } else { "" })
            }
            BookmarkPlace::File { path, line } => {
                format!("{}:{line}", self.abbreviate_path(path))
            }
        }
    }

    fn bookmarks_list(&mut self) -> Result<BufferId, WireError> {
        let buffer = match self.find_buffer(BOOKMARKS_BUFFER) {
            Some(buffer) => buffer,
            None => {
                let buffer =
                    self.create_text_node(self.current_workspace(), BOOKMARKS_BUFFER, "")?;
                self.set_buffer_read_only(buffer, true)?;
                let _ = self.set_major_mode(buffer, BOOKMARK_BMENU_MODE);
                self.bookmarks_list_layers(buffer, true)?;
                buffer
            }
        };
        let editing = bm_ref(self)
            .editing
            .as_ref()
            .is_some_and(|e| e.buffer == buffer);
        if !editing {
            self.bookmarks_fill(buffer);
            let first = LIST_HEADER
                + bm_ref(self)
                    .listed
                    .iter()
                    .position(|row| matches!(row, Row::Bookmark(_)))
                    .unwrap_or(0);
            if let Some(leaf) = self.buffer(buffer) {
                let at = leaf.line_start(first.min(leaf.len_lines().saturating_sub(1)));
                self.set_drawn_point(buffer, at);
            }
        }
        self.switch_to_buffer(buffer)?;
        if self.evil_enabled() && !editing {
            self.evil_set_state_of(buffer, EvilState::Normal);
        }
        Ok(buffer)
    }

    fn bookmarks_list_layers(&mut self, buffer: BufferId, on: bool) -> Result<(), WireError> {
        for layer in [
            BOOKMARKS_LAYER,
            BOOKMARKS_NORMAL_LAYER,
            BOOKMARKS_EMACS_LAYER,
        ] {
            self.set_layer_enabled_in(layer, buffer, on)?;
        }
        self.set_layer_enabled_in(BOOKMARKS_EDIT_LAYER, buffer, !on)
    }

    fn bookmarks_fill(&mut self, buffer: BufferId) {
        if bm_ref(self)
            .editing
            .as_ref()
            .is_some_and(|e| e.buffer == buffer)
        {
            // The owner's edits are not written over; `C-c C-c` applies them to the
            // bookmarks as they are then.
            return;
        }
        bm_mut(self).editing = None;
        let (list, rows) = bookmarks_list_text(self);
        let listed = rows.len();
        bm_mut(self).listed = rows;
        let Some(leaf) = self.buffer(buffer) else {
            return;
        };
        // Not past the last row: after deletions, on the one that is now last.
        let line = leaf
            .line_of(leaf.point())
            .min(LIST_HEADER + listed.saturating_sub(1));
        let _ = self.tabulated_list_print(buffer, list, PrintPoint::At(line, 0));
    }

    fn bookmarks_refresh_list(&mut self) {
        if let Some(buffer) = self.find_buffer(BOOKMARKS_BUFFER) {
            self.bookmarks_fill(buffer);
        }
    }
}

pub(crate) use edom_api::text::one_line;

/// A name made from outside text (a server's title, an imported name): one line, every C0
/// and C1 control character and line or paragraph separator a space, then trimmed.
// spec: packages/bookmark#R63
pub(crate) fn clean_name(text: &str) -> String {
    one_line(text).trim().to_owned()
}

/// A bookmark's keyword as the list and the annotations show it: `  keyword k`.
fn keyword_mark(bookmark: &Bookmark) -> String {
    match &bookmark.keyword {
        Some(keyword) => format!("  keyword {keyword}"),
        None => String::new(),
    }
}

/// The string arguments a command was given.
fn strings(inv: &Invocation) -> Result<Vec<&str>, WireError> {
    inv.args
        .iter()
        .map(|arg| match arg {
            Value::Str(text) => Ok(text.as_str()),
            other => Err(WireError::new(
                BAD_INPUT,
                format!("{} takes strings, not {other:?}", inv.command),
            )),
        })
        .collect()
}

pub(crate) fn install(ed: &mut Ed) {
    use Effect::{External, Local};
    for layer in [
        BOOKMARKS_LAYER,
        BOOKMARKS_NORMAL_LAYER,
        BOOKMARKS_EMACS_LAYER,
        BOOKMARKS_EDIT_LAYER,
    ] {
        ed.define_layer(layer, NODE_PRECEDENCE);
    }
    // Emacs's name of the bookmark list's keymap (decision 0125).
    ed.alias_layer("bookmark-bmenu-mode-map", BOOKMARKS_LAYER);
    ed.define_command(
        Command::new(
            "bookmark-set",
            External,
            "Bookmark what this buffer shows (bookmark.el's bookmark-set): a page by its URL, \
             kept whole, and its title; a file by its path and the line of point. The name is \
             read in the minibuffer, the page's title or the file's name to start with; a \
             bookmark of the same name is replaced. On a page of the private profile it asks \
             first, since the address is then saved to disk, and the bookmark opens in the \
             private profile again. Given a name as an argument, does not read one. External: \
             the bookmarks are written to their file.",
            here!(),
        )
        .keys(&[(GLOBAL_LAYER, "C-x r m")])
        .run(|ed, inv| {
            let name = strings(inv)?.first().map(|name| (*name).to_owned());
            ed.bookmark_set(inv.buffer, name)
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-jump",
            External,
            "Read a bookmark's name in the minibuffer and go to it (bookmark.el's \
             bookmark-jump). A page opens as browse-url opens one, in the profile of the page \
             jumped from, or in the private profile if it was bookmarked there; a file is \
             visited at its line, and is previewed while the bookmark is selected. Given a name \
             as an argument, does not read one.",
            here!(),
        )
        .keys(&[(GLOBAL_LAYER, "C-x r b"), (edom_api::WEB_NORMAL_LAYER, "b")])
        .run(|ed, inv| match strings(inv)?.first() {
            Some(name) => ed.bookmark_jump(name),
            None => ed.bookmark_read("Jump to bookmark: ", "bookmark-jump"),
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-delete",
            External,
            "Read a bookmark's name in the minibuffer and forget the bookmark. Given a name as \
             an argument, does not read one; in the bookmark list, d flags the one on the line \
             and x deletes the flagged ones.",
            here!(),
        )
        .run(|ed, inv| match strings(inv)?.first() {
            Some(name) => ed.bookmark_delete(name),
            None => ed.bookmark_read("Delete bookmark: ", "bookmark-delete"),
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-rename",
            External,
            "Read a bookmark's name and a new name for it in the minibuffer, and rename it. \
             Given the old and the new name as arguments, does not read them.",
            here!(),
        )
        .run(|ed, inv| match strings(inv)?.as_slice() {
            [old, new, ..] => ed.bookmark_rename(old, new),
            [old] => bookmark_read_new_name(ed, old),
            [] => ed.bookmark_read("Rename bookmark: ", "bookmark-rename"),
        }),
    );
    ed.define_command(
        Command::new(
            LIST_COMMAND,
            Local,
            "List the bookmarks in the buffer *Bookmarks* (bookmark.el's bookmark-bmenu-list), \
             one flat list in the order they are kept, most recently set first unless \
             reordered. RET goes to the one on the line, o in another window; d flags it for \
             deletion, u unflags, x deletes the flagged; r renames, e changes the URL or the \
             file and line, k (K in evil's normal state) sets the keyword, w copies the URL; \
             C-k and C-j (M-<up>, M-<down>) move it up and down the list; C-x C-q (i in normal \
             state) edits the names and places as text.",
            here!(),
        )
        .keys(&[(GLOBAL_LAYER, "C-x r l")])
        .run(|ed, _| ed.bookmarks_list().map(|_| ())),
    );
    edit::install(ed);
    import::install(ed);
    export::install(ed);
    sync::install(ed);
}

/// Read a new name for bookmark `old` and rename it.
fn bookmark_read_new_name(ed: &mut Ed, old: &str) -> Result<(), WireError> {
    if ed.bookmark(old).is_none() {
        return Err(bookmark_error(format!("No bookmark {old}")));
    }
    let old = old.to_owned();
    let initial = old.clone();
    let prompt = Prompt::call(format!("Rename bookmark {old} to: "), move |_, answer| {
        Ok(AfterPrompt::Run {
            command: "bookmark-rename".to_owned(),
            prefix_arg: None,
            args: vec![Value::Str(old.clone()), Value::Str(answer.to_owned())],
        })
    })
    .initial_input(initial);
    ed.prompt(prompt)
}

/// The `bookmark` package (bookmark.el's name).
pub fn package() -> NativePackage {
    NativePackage {
        manifest: || {
            let mut m = Manifest::new(
                PACKAGE,
                env!("CARGO_PKG_VERSION"),
                "Bookmarks of pages and files (bookmark.el): list, import, export, floccus sync",
            );
            // The bookmark file and the sync's state, and the browsers' and Emacs's files it
            // imports and exports, wherever the owner points it.
            m = m.power(edom_api::package::Power::file(
                "/",
                edom_api::package::Access::Write,
            ));
            // The WebDAV server the owner names for floccus's sync (WV-0055).
            m = m.power(edom_api::package::Power::net_setting(
                "edom-bookmark-sync-url",
            ));
            m = m.power(edom_api::package::Power::service("url-keywords"));
            m = m.power(edom_api::package::Power::service("url-candidates"));
            m = m.power(edom_api::package::Power::service("preview-place"));
            // Named edom-bookmark since decision 0182; the old name works for one version.
            m.formerly = Some("bookmark");
            m.provides = vec![edom_api::package::Feature::new("bookmark")
                .settings(&[("bookmark-default-file", "edom-bookmark-default-file")])
                // bookmark.el's functions it defines (edom decision 0197).
                .functions(&[
                    "bookmark-all-names",
                    "bookmark-get-filename",
                    "bookmark-location",
                ])];
            // Zen's and Firefox's places.sqlite are read with sqlite3 (decision 0025).
            m = m.power(edom_api::package::Power::process("sqlite3"));
            m.settings = vec![
                SettingSpec::new(
                    "default-file",
                    SettingKind::Path,
                    Value::nil(),
                    "Where the bookmarks are kept: written whole after every change, mode \
                     0600. Unset, `bookmarks` in the session's directory (the app's \
                     ~/Library/Application Support/edom), or, in a session that keeps \
                     nothing, until edom quits.",
                ),
                // After `default-file`: enabling hands the settings back in this order, and
                // the first sync wants the bookmarks read. The sync's settings are kept while
                // the package is disabled (BM-0002); its secrets are in the Keychain.
                SettingSpec::new(
                    "sync-url",
                    SettingKind::Str,
                    Value::nil(),
                    "Sync the bookmarks with floccus's file at this WebDAV URL (https:; \
                     WV-0055). A URL ending in / names a folder holding bookmarks.xbel (or \
                     sync-file). Unset, the sync is off. The password and passphrase are \
                     asked by bookmark-sync-set-password and bookmark-sync-set-passphrase \
                     and kept in the Keychain.",
                ),
                SettingSpec::new(
                    "sync-user",
                    SettingKind::Str,
                    Value::nil(),
                    "The WebDAV server's user name for the bookmark sync.",
                ),
                SettingSpec::new(
                    "sync-file",
                    SettingKind::Str,
                    Value::nil(),
                    "The bookmark file's path below a folder sync-url (bookmarks.xbel).",
                ),
                SettingSpec::new(
                    "sync-folder",
                    SettingKind::Str,
                    Value::nil(),
                    "The folder of floccus's file that bookmarks added here go in, as \
                     \"A/B\" (made if it is not there); unset, its root.",
                ),
                SettingSpec::new(
                    "sync-interval",
                    SettingKind::Int,
                    Value::Int(sync::BOOKMARK_SYNC_INTERVAL.as_secs() as i64 / 60),
                    "The minutes between bookmark syncs.",
                ),
                SettingSpec::new(
                    "sync-encrypted",
                    SettingKind::Bool,
                    Value::Bool(false),
                    "floccus's file is encrypted with a passphrase.",
                ),
            ];
            // Where the bookmarks are kept and synced to: the owner's alone to say (R56).
            m.settings = m
                .settings
                .into_iter()
                .map(SettingSpec::owner_only)
                .collect();
            m
        },
        enable,
        disable: None,
        on_set: Some(on_set),
    }
}

/// A setting changed: `file` reads the bookmarks of the file now named; the sync's start
/// it again as they say (a configuration they make that is wrong refuses the value).
fn on_set(ed: &mut Ed, key: &str) -> Result<(), WireError> {
    match key {
        "default-file" => ed.bookmark_file_changed(),
        _ if key.starts_with("sync-") => ed.bookmark_sync_settings_changed(),
        _ => Ok(()),
    }
}

/// Make the state, define the layers, commands and keys, and the hooks through which the
/// core asks about bookmarks.
fn enable(ed: &mut Ed) -> Result<(), WireError> {
    ed.set_package_state(Bookmarks::default());
    install(ed);
    // The session's file, read now; a file the setting names is read when it is handed
    // over (on_set), after this.
    if ed
        .setting::<String>("edom-bookmark-default-file")
        .is_none_or(|f| f.trim().is_empty())
    {
        if let Err(error) = ed.bookmark_file_changed() {
            ed.set_message(error.message);
        }
    }
    ed.define_major_mode(
        MajorMode::new(
            BOOKMARK_BMENU_MODE,
            "The mode of *Bookmarks*, the list of bookmarks, a row each.",
            here!(),
        )
        .parent(TABULATED_LIST_MODE)
        .mode_name("Bookmark Menu"),
    )?;
    // The questions of imports read, once nothing else is asked; what the imports and the
    // bookmark sync (WV-0055) bring comes as their jobs' (spec/packages/model.md#R28).
    ed.add_hook::<event::BackgroundPoll>(|ed| ed.bookmarks_poll())?;
    bind_leader(ed);
    // `browse-url` and the URL prompt: a keyword's URL, and the bookmarked pages.
    ed.provide::<service::UrlKeywords>(|ed| ed.bookmark_keywords())?;
    ed.provide::<service::UrlCandidates>(|ed| {
        ed.bookmarks()
            .iter()
            .filter_map(|bookmark| match &bookmark.place {
                BookmarkPlace::Page { url, title, .. } => {
                    Some((bookmark.name.clone(), url.clone(), title.clone()))
                }
                BookmarkPlace::File { .. } => None,
            })
            .collect()
    })?;
    // A file's bookmark is previewed at its line; a page's is not loaded for it.
    ed.provide::<service::PreviewPlace>(|ed, category, name| match category {
        Category::Bookmarks => ed.bookmark_preview_place(name),
        _ => None,
    })?;
    functions::define(ed)
}

/// The owner's doom keys: `SPC RET` jumps, `SPC b m` sets and `SPC b M` deletes, as Doom
/// binds them; `SPC b L` (the list) is the owner's init's, not the package's. Called when
/// evil defines its layers.
pub(crate) fn bind_leader(ed: &mut Ed) {
    ed.keys(
        EVIL_LEADER_LAYER,
        &[
            ("SPC RET", "bookmark-jump"),
            ("SPC b m", "bookmark-set"),
            ("SPC b M", "bookmark-delete"),
        ],
    )
    .expect("leader bindings are valid");
}

/// The list of [`BOOKMARKS_BUFFER`] (a tabulated list) and, for each line below its
/// header, what it shows: a row per bookmark in the list's order (most recent first
/// unless reordered), each tagged `D` when flagged for deletion, its name padded to the
/// longest (at most 40, a longer one not cut) and its place.
pub(crate) fn bookmarks_list_text(ed: &Ed) -> (TabulatedList, Vec<Row>) {
    let keyword = if ed.evil_enabled() { "K" } else { "k" };
    let help = format!(
        "Bookmarks: RET open, o other window, d flag, x delete flagged, r rename, \
         e place, {keyword} keyword, w copy URL, C-x C-q edit"
    );
    let width = bm_ref(ed)
        .list
        .iter()
        .map(|b| b.name.chars().count())
        .max()
        .unwrap_or(0)
        .min(40);
    let mut lines = Vec::with_capacity(bm_ref(ed).list.len());
    let mut entries = Vec::with_capacity(lines.capacity());
    for bookmark in &bm_ref(ed).list {
        let mut place = ed.bookmark_place_text(bookmark);
        place.push_str(&keyword_mark(bookmark));
        let mut entry = Entry::new(
            bookmark.name.clone(),
            vec![Cell::from(bookmark.name.as_str()), Cell::from(place)],
        );
        entry.tag = bm_ref(ed)
            .flagged
            .contains(bookmark)
            .then(|| "D".to_owned());
        entries.push(entry);
        lines.push(Row::Bookmark(bookmark.name.clone()));
    }
    let list = TabulatedList {
        format: vec![
            Column::new("Name", width).pad_right(2).no_truncate(),
            Column::new("Place", 0),
        ],
        entries,
        padding: 2,
        preamble: vec![Line::of(help, None), Line::new()],
        placeholder: Some((
            Line::of("No bookmarks yet: bookmark-set (SPC b m) makes one.", None),
            false,
        )),
        ..TabulatedList::default()
    };
    (list, lines)
}

/// What the line of point in [`BOOKMARKS_BUFFER`] shows.
pub(crate) fn bookmark_row_at_point(ed: &Ed, buffer: BufferId) -> Result<Row, WireError> {
    if ed.buffer_name(buffer) != Some(BOOKMARKS_BUFFER) {
        return Err(bookmark_error("This is not the bookmark list"));
    }
    if bm_ref(ed).editing.is_some() {
        return Err(bookmark_error(
            "The list is being edited: C-c C-c applies the edits, C-c C-k cancels them",
        ));
    }
    ed.buf(buffer)?;
    Ok(ed
        .tabulated_list_get_id(buffer)
        .map_or(Row::Blank, Row::Bookmark))
}

/// Put point on the line of `row` in [`BOOKMARKS_BUFFER`], if it is listed.
pub(crate) fn bookmarks_point_to(ed: &mut Ed, row: &Row) {
    let Some(buffer) = ed.find_buffer(BOOKMARKS_BUFFER) else {
        return;
    };
    let Some(i) = bm_ref(ed).listed.iter().position(|r| r == row) else {
        return;
    };
    if let Some(leaf) = ed.buffer(buffer) {
        let at = leaf.line_start((LIST_HEADER + i).min(leaf.len_lines().saturating_sub(1)));
        ed.set_drawn_point(buffer, at);
    }
}

pub(crate) fn bm_ref<'e>(ed: &'e Ed<'_>) -> &'e Bookmarks {
    static NONE: std::sync::OnceLock<Bookmarks> = std::sync::OnceLock::new();
    ed.package_state::<Bookmarks>()
        .unwrap_or_else(|| NONE.get_or_init(Bookmarks::default))
}

pub(crate) fn bm_mut<'e>(ed: &'e mut Ed<'_>) -> &'e mut Bookmarks {
    ed.package_state_or_default::<Bookmarks>()
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/bookmark#R4, packages/bookmark#R33, packages/bookmark#R35
    #[test]
    fn bookmarks_survive_their_text() {
        let mut page = Bookmark::new(
            "a \"page\"",
            BookmarkPlace::Page {
                url: "https://example.test/x?q=1#f".to_owned(),
                title: Some("Title".to_owned()),
                private: true,
            },
        );
        page.keyword = Some("k".to_owned());
        let list = vec![
            page,
            Bookmark::new(
                "notes",
                BookmarkPlace::File {
                    path: PathBuf::from("/tmp/notes.md"),
                    line: 12,
                },
            ),
        ];
        let text = bookmarks_text(&list);
        assert!(text.contains("(version 3)"), "{text}");
        assert_eq!(bookmarks_from_text(&text).unwrap(), list);
        assert!(bookmarks_from_text("(edom-bookmarks (version 99))").is_err());
        // The file keeps its own name across the package's rename, and reads the one a
        // build wrote for a day.
        assert!(text.contains("(edom-bookmarks (version"), "{text}");
        let renamed = text.replace("(edom-bookmarks", "(edom-bookmark");
        assert_eq!(bookmarks_from_text(&renamed).unwrap(), list);
        assert!(bookmarks_from_text("(something)").is_err());
    }

    // spec: packages/bookmark#R4
    #[test]
    fn a_file_of_version_1_is_read() {
        let old = ";; edom's bookmarks (decision 0024). Written by edom.\n\
                   (edom-bookmarks (version 1)\n  \
                   (bookmark (name \"site\") (url \"https://example.test/\") (title \"T\"))\n  \
                   (bookmark (name \"notes\") (file \"/tmp/notes.md\") (line 3)))\n";
        let list = bookmarks_from_text(old).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].keyword, None);
        assert_eq!(
            list[1].place,
            BookmarkPlace::File {
                path: PathBuf::from("/tmp/notes.md"),
                line: 3
            }
        );
    }

    // spec: packages/bookmark#R4
    #[test]
    fn a_file_of_version_2_is_read_flat() {
        let old = ";; edom's bookmarks (decision 0024). Written by edom.\n\
                   (edom-bookmarks (version 2)\n  \
                   (bookmark (name \"a\") (url \"https://a.test/\") (folder \"Work\" \"Deep\") \
                    (tags \"x\" \"y\") (keyword \"k\"))\n  \
                   (bookmark (name \"b\") (url \"https://b.test/\"))\n  \
                   (bookmark (name \"c\") (file \"/tmp/c.md\") (line 2) (folder \"Work\")))\n";
        let list = bookmarks_from_text(old).unwrap();
        let names: Vec<&str> = list.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
        assert_eq!(list[0].keyword.as_deref(), Some("k"));
        let text = bookmarks_text(&list);
        assert!(text.contains("(version 3)"), "{text}");
        assert!(!text.contains("folder") && !text.contains("tags"), "{text}");
    }
}
