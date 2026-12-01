//! Changing bookmarks by hand (decision 0031): from the list buffer one at a time (place,
//! keyword, order, deletion flags as bookmark-bmenu's `d`/`u`/`x`), and every name and
//! place of the list at once as text, as wdired edits a directory (`C-x C-q`, `C-c C-c`,
//! `C-c C-k`). The list is one flat list (decision 0034).
//!
//! Everything ends in the one bookmark file, written whole after each change
//! ([`Ed::save_bookmarks`]).

use edom_protocol::{BufferId, Effect, WireError};

use super::{bookmark_error, strings, Bookmark, BookmarkPlace, Row};
use super::{BOOKMARKS_BUFFER, BOOKMARKS_EDIT_LAYER, BOOKMARKS_EMACS_LAYER};
use super::{BOOKMARKS_LAYER, BOOKMARKS_NORMAL_LAYER};
use crate::prelude::*;
use crate::{bm_mut, bm_ref, bookmark_row_at_point, bookmarks_point_to};
use edom_api::edit_as_text::EditSession;
use edom_api::here;
use edom_api::Command;
use edom_api::Ed;
use edom_api::{AfterPrompt, Prompt, BAD_INPUT};

/// The list buffer while its cells are edited as text: which bookmark each of its lines
/// was, as it was when the editing started, in order. A line is paired with its bookmark
/// by position, never by the name typed on it (R40).
#[derive(Debug, Clone)]
pub(crate) struct Editing {
    pub(crate) buffer: BufferId,
    originals: Vec<Bookmark>,
}

/// The cells of a line being edited are separated by this.
const CELL: char = '|';

/// The scheme of `text` if it starts like a URL (`https:`), not like a path.
fn url_scheme(text: &str) -> Option<&str> {
    let (scheme, _) = text.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic()
        && scheme.len() > 1
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(scheme)
}

/// A URL a bookmark may keep: http, https or file, and well formed.
pub(crate) fn check_url(url: &str) -> Result<(), String> {
    let scheme = url_scheme(url).ok_or_else(|| format!("{url} is not a URL"))?;
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "file"
    ) {
        return Err(format!(
            "{scheme}: URLs are not kept; a bookmark's URL is http, https or file"
        ));
    }
    url::Url::parse(url).map_err(|e| format!("{url} is not a URL: {e}"))?;
    Ok(())
}

/// Whether `host` is a name of the owner's own network, served over plain http as often
/// as not: the core's [`edom_api::net::is_local_host`] (a single label such as `nas`,
/// `localhost`, `.local`, `.lan`, `.home.arpa`, `.internal`, Tailscale's `.ts.net`, a
/// private or loopback address, ...).
fn local_host(host: &str) -> bool {
    url::Url::parse(&format!("http://{host}/"))
        .ok()
        .and_then(|url| url.host().map(|host| edom_api::net::is_local_host(&host)))
        .unwrap_or(false)
}

/// The URL a place typed without a scheme stands for, when it reads as a host with an
/// optional port and path (`nas.local:8080/admin`, `192.168.1.10`): `http://` before a
/// host of the owner's own network ([`local_host`]), `https://` before any other.
fn schemeless_url(cell: &str) -> Option<String> {
    if cell.contains(char::is_whitespace) || cell.starts_with('/') || cell.starts_with('~') {
        return None;
    }
    let host_port = cell.split(['/', '?', '#']).next()?;
    let host = match host_port.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => host,
        Some(_) => return None,
        None => host_port,
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'))
    {
        return None;
    }
    let scheme = if local_host(host) { "http" } else { "https" };
    let url = format!("{scheme}://{cell}");
    url::Url::parse(&url).ok().map(|url| url.to_string())
}

/// What a bookmark's place is written as in a cell: a URL, or a file's path and line.
fn place_cell(ed: &Ed, place: &BookmarkPlace) -> String {
    match place {
        BookmarkPlace::Page { url, .. } => url.clone(),
        BookmarkPlace::File { path, line } => format!("{}:{line}", ed.abbreviate_path(path)),
    }
}

pub trait BookmarkEdit {
    fn bookmark_index(&self, name: &str) -> Result<usize, WireError>;

    /// Change the bookmark called `name` with `change`, then write the file.
    fn bookmark_change(
        &mut self,
        name: &str,
        change: impl FnOnce(&mut Bookmark),
    ) -> Result<(), WireError>;

    /// Why `keyword` cannot be the keyword of the bookmark `name` (a page's): it is more
    /// than one word, or another bookmark has it (keywords are matched without case).
    fn bookmark_keyword_error(
        &self,
        name: &str,
        keyword: &str,
        others: &[Bookmark],
    ) -> Option<String>;

    /// Set or clear (`None` or empty) the keyword of the page bookmark called `name`.
    fn bookmark_set_keyword(&mut self, name: &str, keyword: Option<&str>) -> Result<(), WireError>;

    /// What `cell` names as a bookmark's place, for a bookmark whose place was `old`: an
    /// http, https or file URL is a page, kept as typed (keeping the title and profile of
    /// `old` if it was one); a file's path, absolute or from `~`, with `:line` (1 if
    /// none), is a file; a host with an optional port and path and no scheme is a page
    /// ([`schemeless_url`]).
    fn bookmark_parse_place(
        &self,
        cell: &str,
        old: &BookmarkPlace,
    ) -> Result<BookmarkPlace, String>;

    /// Send the bookmark called `name` to the place `cell` says ([`Ed::bookmark_parse_place`]).
    fn bookmark_set_place(&mut self, name: &str, cell: &str) -> Result<(), WireError>;

    /// Move the bookmark called `name` `by` places up the list (down when positive),
    /// stopping at either end. The order is the file's.
    fn bookmark_reorder(&mut self, name: &str, by: i64) -> Result<(), WireError>;

    /// Flag the bookmark called `name` for deletion by `x` in the list, or take the flag off.
    fn bookmark_flag(&mut self, name: &str, on: bool) -> Result<(), WireError>;

    /// The bookmarks flagged for deletion.
    fn bookmarks_flagged(&self) -> Vec<String>;

    /// Delete the bookmarks flagged for deletion; how many.
    fn bookmarks_delete_flagged(&mut self) -> Result<usize, WireError>;

    /// Move point to the next bookmark's line in the list, if there is one below.
    fn bookmarks_next_bookmark(&mut self, buffer: BufferId);

    /// Move point `by` lines in the list.
    fn bookmarks_list_forward(&mut self, buffer: BufferId, by: i64);

    /// Whether the list's cells are being edited as text.
    fn bookmarks_editing(&self) -> bool;

    /// The text the names and places are edited in: two comment lines, then a line per
    /// bookmark in the list's order, `name | place`.
    fn bookmarks_edit_text(&self, names: &[String]) -> Result<String, WireError>;

    /// Forget the undo history of `buffer`: its text was replaced by the editor.
    fn bookmarks_forget_undo(&mut self, buffer: BufferId);

    /// Make the list's names and places editable as text (wdired's `C-x C-q`): the list is
    /// shown as a line per bookmark, `name | place`, and is an ordinary
    /// buffer, undo included, until [`Ed::bookmarks_edit_finish`] applies the changes
    /// or [`Ed::bookmarks_edit_abort`] drops them. `insert` starts in evil's insert
    /// state.
    fn bookmarks_edit_start(&mut self, buffer: BufferId, insert: bool) -> Result<(), WireError>;

    /// Back from editing to the list.
    fn bookmarks_edit_end(&mut self, buffer: BufferId) -> Result<(), WireError>;

    /// Drop the edits of the list's cells and show the list again (wdired's `C-c C-k`).
    fn bookmarks_edit_abort(&mut self, buffer: BufferId) -> Result<(), WireError>;

    /// Apply the edits of the list's cells (wdired's `C-c C-c`). Every line is checked
    /// first and nothing changes if one is wrong: the error says the line, and the edits
    /// stay. Names must be there and differ, URLs be http, https or file, files absolute.
    /// A page sent to a file loses its keyword.
    fn bookmarks_edit_finish(&mut self, buffer: BufferId) -> Result<usize, WireError>;
}

impl BookmarkEdit for Ed<'_> {
    fn bookmark_index(&self, name: &str) -> Result<usize, WireError> {
        bm_ref(self)
            .list
            .iter()
            .position(|b| b.name == name)
            .ok_or_else(|| bookmark_error(format!("No bookmark {name}")))
    }

    fn bookmark_change(
        &mut self,
        name: &str,
        change: impl FnOnce(&mut Bookmark),
    ) -> Result<(), WireError> {
        let at = self.bookmark_index(name)?;
        let before = bm_ref(self).list[at].clone();
        change(&mut bm_mut(self).list[at]);
        // The owner's own change keeps its flag (R65).
        let after = bm_ref(self).list[at].clone();
        for flagged in &mut bm_mut(self).flagged {
            if *flagged == before {
                flagged.clone_from(&after);
            }
        }
        self.save_bookmarks()
    }

    fn bookmark_keyword_error(
        &self,
        name: &str,
        keyword: &str,
        others: &[Bookmark],
    ) -> Option<String> {
        if keyword.chars().any(char::is_whitespace) {
            return Some(format!(
                "A keyword is one word, typed before the words it takes: {keyword}"
            ));
        }
        others
            .iter()
            .find(|b| {
                b.name != name
                    && b.keyword
                        .as_deref()
                        .is_some_and(|k| k.eq_ignore_ascii_case(keyword))
            })
            .map(|b| format!("The keyword {keyword} is {}'s", b.name))
    }

    fn bookmark_set_keyword(&mut self, name: &str, keyword: Option<&str>) -> Result<(), WireError> {
        let keyword = keyword.map(str::trim).filter(|k| !k.is_empty());
        let at = self.bookmark_index(name)?;
        if let Some(keyword) = keyword {
            if !matches!(bm_ref(self).list[at].place, BookmarkPlace::Page { .. }) {
                return Err(bookmark_error("Only a page's bookmark has a keyword"));
            }
            if let Some(why) = self.bookmark_keyword_error(name, keyword, &bm_ref(self).list) {
                return Err(WireError::new(BAD_INPUT, why));
            }
        }
        let keyword = keyword.map(str::to_owned);
        let said = match &keyword {
            Some(k) => format!("Keyword of {name}: {k}"),
            None => format!("{name} has no keyword"),
        };
        self.bookmark_change(name, |b| b.keyword = keyword)?;
        self.set_message(said);
        Ok(())
    }

    fn bookmark_parse_place(
        &self,
        cell: &str,
        old: &BookmarkPlace,
    ) -> Result<BookmarkPlace, String> {
        let cell = cell.trim();
        if cell.is_empty() {
            return Err("A bookmark needs a place: a URL, or a file and a line".to_owned());
        }
        let url = match schemeless_url(cell) {
            Some(url) if !cell.contains("://") => Some(url),
            _ if url_scheme(cell).is_some() && !cell.starts_with('/') && !cell.starts_with('~') => {
                check_url(cell)?;
                Some(cell.to_owned())
            }
            _ => None,
        };
        if let Some(url) = url {
            let (title, private) = match old {
                BookmarkPlace::Page { title, private, .. } => (title.clone(), *private),
                BookmarkPlace::File { .. } => (None, false),
            };
            return Ok(BookmarkPlace::Page {
                url,
                title,
                private,
            });
        }
        let (path, line) = match cell.rsplit_once(':') {
            Some((path, line)) if !line.is_empty() && line.chars().all(|c| c.is_ascii_digit()) => {
                (path, line.parse::<usize>().unwrap_or(1).max(1))
            }
            _ => (cell, 1),
        };
        if !(path.starts_with('/') || path == "~" || path.starts_with("~/")) {
            return Err(format!(
                "{cell} is neither an http, https or file URL nor an absolute path"
            ));
        }
        let path = self.expand_path(path, std::path::Path::new("/"));
        Ok(BookmarkPlace::File { path, line })
    }

    fn bookmark_set_place(&mut self, name: &str, cell: &str) -> Result<(), WireError> {
        let at = self.bookmark_index(name)?;
        let place = self
            .bookmark_parse_place(cell, &bm_ref(self).list[at].place)
            .map_err(|why| WireError::new(BAD_INPUT, why))?;
        let shown = place_cell(self, &place);
        self.bookmark_change(name, |b| {
            if !matches!(place, BookmarkPlace::Page { .. }) {
                b.keyword = None;
            }
            b.place = place;
        })?;
        self.set_message(format!("{name} goes to {shown}"));
        Ok(())
    }

    fn bookmark_reorder(&mut self, name: &str, by: i64) -> Result<(), WireError> {
        let at = self.bookmark_index(name)?;
        let last = bm_ref(self).list.len() - 1;
        let steps = usize::try_from(by.unsigned_abs()).unwrap_or(usize::MAX);
        let to = if by < 0 {
            at.saturating_sub(steps)
        } else {
            at.saturating_add(steps).min(last)
        };
        let bookmark = bm_mut(self).list.remove(at);
        bm_mut(self).list.insert(to, bookmark);
        self.save_bookmarks()?;
        bookmarks_point_to(self, &Row::Bookmark(name.to_owned()));
        Ok(())
    }

    fn bookmark_flag(&mut self, name: &str, on: bool) -> Result<(), WireError> {
        let at = self.bookmark_index(name)?;
        bm_mut(self).flagged.retain(|f| f.name != name);
        if on {
            let bookmark = bm_ref(self).list[at].clone();
            bm_mut(self).flagged.push(bookmark);
        }
        self.bookmarks_refresh_list();
        Ok(())
    }

    fn bookmarks_flagged(&self) -> Vec<String> {
        bm_ref(self)
            .flagged
            .iter()
            .map(|b| b.name.clone())
            .collect()
    }

    fn bookmarks_delete_flagged(&mut self) -> Result<usize, WireError> {
        let flagged = std::mem::take(&mut bm_mut(self).flagged);
        if flagged.is_empty() {
            self.set_message("(No deletions requested)");
            return Ok(0);
        }
        let before = bm_ref(self).list.len();
        // spec: packages/bookmark#R65
        bm_mut(self).list.retain(|b| !flagged.contains(b));
        let n = before - bm_ref(self).list.len();
        self.save_bookmarks()?;
        self.set_message(format!(
            "Deleted {n} bookmark{}",
            if n == 1 { "" } else { "s" }
        ));
        Ok(n)
    }

    fn bookmarks_next_bookmark(&mut self, buffer: BufferId) {
        let Some(leaf) = self.buffer(buffer) else {
            return;
        };
        let line = leaf.line_of(leaf.point());
        let next = bm_ref(self)
            .listed
            .iter()
            .enumerate()
            .skip((line + 1).saturating_sub(super::LIST_HEADER))
            .find(|(_, row)| matches!(row, Row::Bookmark(_)))
            .map(|(i, _)| super::LIST_HEADER + i);
        if let Some(at) = next.and_then(|next| Some(self.buffer(buffer)?.line_start(next))) {
            self.set_drawn_point(buffer, at);
        }
    }

    fn bookmarks_list_forward(&mut self, buffer: BufferId, by: i64) {
        if let Some(leaf) = self.buffer(buffer) {
            let line = leaf.line_of(leaf.point()) as i64 + by;
            let last = leaf.len_lines().saturating_sub(1) as i64;
            let at = leaf.line_start(line.clamp(0, last) as usize);
            self.set_drawn_point(buffer, at);
        }
    }

    // ----- editing the cells as text -------------------------------------------------------

    fn bookmarks_editing(&self) -> bool {
        bm_ref(self).editing.is_some()
    }

    fn bookmarks_edit_text(&self, names: &[String]) -> Result<String, WireError> {
        let mut rows: Vec<(String, String)> = Vec::new();
        for name in names {
            let b = self
                .bookmark(name)
                .ok_or_else(|| bookmark_error(format!("No bookmark {name}")))?;
            let name = super::one_line(&b.name);
            if name.contains(CELL) {
                return Err(bookmark_error(format!(
                    "{name} has a {CELL}, which separates a name from its place while they \
                     are edited: rename it first (r)"
                )));
            }
            // Its line would be a comment, passed over at the finish (R64).
            // spec: packages/bookmark#R64
            if name.trim_start().starts_with(";;") {
                return Err(bookmark_error(format!(
                    "{name} starts with ;;, which marks a comment while they are edited: \
                     rename it first (r)"
                )));
            }
            rows.push((name, place_cell(self, &b.place)));
        }
        let width = rows
            .iter()
            .map(|(name, _)| name.chars().count())
            .max()
            .unwrap_or(0)
            .min(60);
        let mut text = String::from(
            ";; Editing the bookmarks: C-c C-c applies the changes, C-c C-k cancels them.\n\
             ;; A line a bookmark: name | URL or file:line\n",
        );
        for (name, place) in &rows {
            text.push_str(&format!("{name:width$} | {place}\n"));
        }
        Ok(text)
    }

    fn bookmarks_forget_undo(&mut self, buffer: BufferId) {
        self.forget_buffer_undo(buffer);
    }

    fn bookmarks_edit_start(&mut self, buffer: BufferId, insert: bool) -> Result<(), WireError> {
        if self.buffer_name(buffer) != Some(BOOKMARKS_BUFFER) {
            return Err(bookmark_error("This is not the bookmark list"));
        }
        if self.bookmarks_editing() {
            return Err(bookmark_error("The bookmarks are being edited already"));
        }
        let row = bookmark_row_at_point(self, buffer)?;
        let names: Vec<String> = bm_ref(self)
            .listed
            .iter()
            .filter_map(|row| match row {
                Row::Bookmark(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        if names.is_empty() {
            return Err(bookmark_error("There are no bookmarks to edit"));
        }
        let text = self.bookmarks_edit_text(&names)?;
        let line = match &row {
            Row::Bookmark(name) => names.iter().position(|n| n == name).unwrap_or(0),
            _ => 0,
        };
        let originals = names
            .iter()
            .filter_map(|name| self.bookmark(name).cloned())
            .collect();
        bm_mut(self).editing = Some(Editing { buffer, originals });
        self.draw_buffer(buffer, |leaf| {
            leaf.replace_all(&text);
            let at = leaf.line_start((2 + line).min(leaf.len_lines().saturating_sub(1)));
            leaf.set_point(at);
        });
        // wdired's session (spec/packages/model.md#R59): the list's keys give way to the
        // editing ones, undo starts afresh.
        self.edit_as_text(
            buffer,
            EditSession {
                view_layers: [
                    BOOKMARKS_LAYER,
                    BOOKMARKS_NORMAL_LAYER,
                    BOOKMARKS_EMACS_LAYER,
                ]
                .map(str::to_owned)
                .to_vec(),
                edit_layers: vec![BOOKMARKS_EDIT_LAYER.to_owned()],
                insert,
                message: Some(
                    "Editing the bookmarks: C-c C-c applies the changes, C-c C-k cancels"
                        .to_owned(),
                ),
            },
        )
    }

    fn bookmarks_edit_end(&mut self, buffer: BufferId) -> Result<(), WireError> {
        bm_mut(self).editing = None;
        if self.editing_as_text(buffer) {
            self.edit_as_text_end(buffer)?;
        }
        self.bookmarks_fill(buffer);
        Ok(())
    }

    fn bookmarks_edit_abort(&mut self, buffer: BufferId) -> Result<(), WireError> {
        if !self.bookmarks_editing() {
            return Err(bookmark_error("The bookmarks are not being edited"));
        }
        self.bookmarks_edit_end(buffer)?;
        self.set_message("Edits of the bookmarks cancelled");
        Ok(())
    }

    fn bookmarks_edit_finish(&mut self, buffer: BufferId) -> Result<usize, WireError> {
        let Some(editing) = bm_ref(self).editing.clone() else {
            return Err(bookmark_error("The bookmarks are not being edited"));
        };
        let text = self.buf(buffer)?.text();
        let lines: Vec<(usize, &str)> = text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty() && !line.trim_start().starts_with(";;"))
            .collect();
        if lines.len() != editing.originals.len() {
            return Err(WireError::new(
                BAD_INPUT,
                format!(
                    "There are {} bookmark lines and {} bookmarks: a line is a bookmark, and \
                     lines are not added or removed here (C-c C-k cancels)",
                    lines.len(),
                    editing.originals.len()
                ),
            ));
        }
        // Each line is paired with the bookmark it was made from, by position (R40): the
        // bookmark that is still as it was. One deleted, renamed or changed by another
        // source meanwhile is left as it is (R41).
        let mut changed: Vec<(usize, usize, Bookmark)> = Vec::new();
        let mut meanwhile = 0usize;
        for ((number, line), old) in lines.iter().zip(&editing.originals) {
            let bad =
                |why: String| WireError::new(BAD_INPUT, format!("Line {}: {why}", number + 1));
            let Some((name, place)) = line.split_once(CELL) else {
                return Err(bad(format!(
                    "a bookmark's line is its name and its place, separated by {CELL}"
                )));
            };
            let name = name.trim();
            if name.is_empty() {
                return Err(bad("a bookmark needs a name".to_owned()));
            }
            let mut new = old.clone();
            // A name as it was shown (on one line, R63) is not a rename (R64).
            // spec: packages/bookmark#R64
            if name != super::one_line(&old.name).trim() {
                new.name = name.to_owned();
            }
            new.place = self.bookmark_parse_place(place, &old.place).map_err(bad)?;
            if !matches!(new.place, BookmarkPlace::Page { .. }) {
                new.keyword = None;
            }
            match bm_ref(self).list.iter().position(|b| b == old) {
                Some(at) => changed.push((*number, at, new)),
                None => meanwhile += 1,
            }
        }
        // The bookmarks as they would be, every pairing at once, to check the names
        // against each other: names may be swapped or rotated among the lines.
        let mut after = bm_ref(self).list.clone();
        for (_, at, new) in &changed {
            after[*at] = new.clone();
        }
        for (i, b) in after.iter().enumerate() {
            if after[..i].iter().any(|other| other.name == b.name) {
                let line = changed
                    .iter()
                    .find(|(_, _, n)| n.name == b.name)
                    .map_or(String::new(), |(n, _, _)| format!("Line {}: ", n + 1));
                return Err(WireError::new(
                    BAD_INPUT,
                    format!("{line}two bookmarks are called {}", b.name),
                ));
            }
        }
        let n = changed
            .iter()
            .filter(|(_, at, new)| bm_ref(self).list[*at] != *new)
            .count();
        // Flags follow a changed bookmark, all at once (R65).
        let renamed: std::collections::HashMap<String, Bookmark> = changed
            .iter()
            .map(|(_, at, new)| (bm_ref(self).list[*at].name.clone(), new.clone()))
            .collect();
        let flags = bm_ref(self).flagged.clone();
        let list = bm_ref(self).list.clone();
        for f in &mut bm_mut(self).flagged {
            if let Some(new) = renamed.get(f.name.as_str()) {
                if list.iter().any(|b| b == f) {
                    f.clone_from(new);
                }
            }
        }
        bm_mut(self).list = after;
        // Still editing while it is written: a change refused as too large leaves the
        // text as it is to be fixed or cancelled (R38); one written, or kept in memory
        // after a failed write (R39), ends the editing.
        let saved = self.save_bookmarks();
        if let Err(error) = &saved {
            if error.message == crate::TOO_LARGE {
                bm_mut(self).flagged = flags;
                return Err(error.clone());
            }
        }
        bm_mut(self).editing = None;
        self.bookmarks_edit_end(buffer)?;
        saved?;
        let mut message = match n {
            0 => "No bookmarks changed".to_owned(),
            1 => "Changed 1 bookmark".to_owned(),
            n => format!("Changed {n} bookmarks"),
        };
        match meanwhile {
            0 => {}
            1 => message
                .push_str("; 1 line was of a bookmark changed meanwhile; it was left as it is"),
            m => message.push_str(&format!(
                "; {m} lines were of bookmarks changed meanwhile; they were left as they are"
            )),
        }
        self.set_message(message);
        Ok(n)
    }
}

/// What the line of point in the list shows.
fn target(ed: &Ed, inv: &edom_api::Invocation) -> Result<Row, WireError> {
    bookmark_row_at_point(ed, inv.buffer)
}

fn named_bookmark(row: Row) -> Result<String, WireError> {
    match row {
        Row::Bookmark(name) => Ok(name),
        _ => Err(bookmark_error("No bookmark on this line")),
    }
}

/// Read `question` with `initial` input, then run `then` with the answer.
fn read_then(
    ed: &mut Ed,
    question: String,
    initial: String,
    then: impl Fn(&mut Ed, &str) -> Result<(), WireError> + Send + Sync + 'static,
) -> Result<(), WireError> {
    let prompt = Prompt::call(question, move |ed, answer| {
        then(ed, answer)?;
        Ok(AfterPrompt::Done)
    })
    .initial_input(initial);
    ed.prompt(prompt)
}

pub(crate) fn install(ed: &mut Ed) {
    use Effect::{External, Local};
    const A: &str = BOOKMARKS_LAYER;
    const N: &str = BOOKMARKS_NORMAL_LAYER;
    const E: &str = BOOKMARKS_EMACS_LAYER;
    const X: &str = BOOKMARKS_EDIT_LAYER;

    ed.define_command(
        Command::new(
            "bookmark-list-jump",
            External,
            "Go to the bookmark on this line of the bookmark list.",
            here!(),
        )
        .keys(&[(A, "RET")])
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            ed.bookmark_jump(&name)
        }),
    );
    ed.define_command(Command::new("bookmark-list-jump-other-window", External, "Go to the bookmark on this line of the bookmark list in another window (bookmark-bmenu's \
         o): the one used least recently, or a new one.", here!()).keys(&[(A, "o")]).run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            let (window, _) = ed.other_window_for_display()?;
            ed.select_window(window)?;
            ed.bookmark_jump(&name)
        }));
    ed.define_command(
        Command::new(
            "bookmark-list-delete",
            External,
            "Forget the bookmark on this line of the bookmark list now, without flagging it.",
            here!(),
        )
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            ed.bookmark_delete(&name)
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-list-flag-deletion",
            Local,
            "Flag the bookmark on this line for deletion (D at the start of its line) and go to \
             the next bookmark; x deletes the flagged ones (bookmark-bmenu's d).",
            here!(),
        )
        .keys(&[(A, "d")])
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            ed.bookmark_flag(&name, true)?;
            ed.bookmarks_next_bookmark(inv.buffer);
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-list-unflag",
            Local,
            "Take the deletion flag off the bookmark on this line and go to the next line \
             (bookmark-bmenu's u).",
            here!(),
        )
        .keys(&[(A, "u")])
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            ed.bookmark_flag(&name, false)?;
            ed.bookmarks_next_bookmark(inv.buffer);
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-list-execute-deletions",
            External,
            "Delete the bookmarks flagged for deletion with d (bookmark-bmenu's x). Cannot be \
             undone.",
            here!(),
        )
        .keys(&[(A, "x")])
        .run(|ed, inv| {
            target(ed, inv)?;
            ed.bookmarks_delete_flagged().map(|_| ())
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-list-rename",
            External,
            "Rename the bookmark on this line of the bookmark list.",
            here!(),
        )
        .keys(&[(A, "r")])
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            super::bookmark_read_new_name(ed, &name)
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-list-set-keyword",
            External,
            "Set the keyword of the page bookmark on this line, read in the minibuffer: typed at \
             browse-url with words after it, it opens the page with the words in place of %s. \
             An empty answer clears it. Keywords are one word and differ, without regard to case.",
            here!(),
        )
        .keys(&[(E, "k"), (N, "K")])
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            if let Some(keyword) = strings(inv)?.first() {
                return ed.bookmark_set_keyword(&name, Some(keyword));
            }
            if !matches!(
                ed.bookmark(&name).map(|b| &b.place),
                Some(BookmarkPlace::Page { .. })
            ) {
                return Err(bookmark_error("Only a page's bookmark has a keyword"));
            }
            let initial = ed
                .bookmark(&name)
                .and_then(|b| b.keyword.clone())
                .unwrap_or_default();
            read_then(
                ed,
                format!("Keyword of {name} (empty for none): "),
                initial,
                move |ed, answer| ed.bookmark_set_keyword(&name, Some(answer)),
            )
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-list-edit-place",
            External,
            "Change where the bookmark on this line goes, read in the minibuffer: an http, https \
             or file URL, kept as typed; a host without a scheme (nas.local:8080, \
             192.168.1.10/admin) gets http:// if it is of the local network or the tailnet, \
             https:// otherwise; or a file's absolute path with :line (bookmark-bmenu's \
             relocate, R). Given it as an argument, does not read it.",
            here!(),
        )
        .keys(&[(A, "e"), (A, "R")])
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            if let Some(cell) = strings(inv)?.first() {
                return ed.bookmark_set_place(&name, cell);
            }
            let initial = ed
                .bookmark(&name)
                .map(|b| place_cell(ed, &b.place))
                .unwrap_or_default();
            read_then(
                ed,
                format!("{name} goes to (URL, or file:line): "),
                initial,
                move |ed, answer| ed.bookmark_set_place(&name, answer),
            )
        }),
    );
    ed.define_command(
        Command::new(
            "bookmark-list-copy-url",
            Local,
            "Put the URL of the bookmark on this line on the kill ring (and so the clipboard), \
             or a file's path.",
            here!(),
        )
        .keys(&[(A, "w")])
        .run(|ed, inv| {
            let name = named_bookmark(target(ed, inv)?)?;
            let text = match &ed.bookmark(&name).expect("listed").place {
                BookmarkPlace::Page { url, .. } => url.clone(),
                BookmarkPlace::File { path, .. } => path.to_string_lossy().into_owned(),
            };
            ed.set_message(format!("Copied {text}"));
            ed.kill_new(text);
            Ok(())
        }),
    );
    for (command, by, keys) in [
        (
            "bookmark-list-move-up",
            -1,
            [(N, "C-k"), (A, "M-<up>"), (E, "M-p")],
        ),
        (
            "bookmark-list-move-down",
            1,
            [(N, "C-j"), (A, "M-<down>"), (E, "M-n")],
        ),
    ] {
        ed.define_command(
            Command::new(
                command,
                External,
                if by < 0 {
                    "Move the bookmark on this line up the list (with a count, that many places). \
                     The order is kept in the file."
                } else {
                    "Move the bookmark on this line down the list (with a count, that many \
                     places). The order is kept in the file."
                },
                here!(),
            )
            .keys(&keys)
            .run(move |ed, inv| {
                let name = named_bookmark(target(ed, inv)?)?;
                ed.bookmark_reorder(&name, by * inv.prefix_arg.unwrap_or(1))
            }),
        );
    }
    for (command, by) in [
        ("bookmark-list-next-line", 1),
        ("bookmark-list-previous-line", -1),
    ] {
        ed.define_command(
            Command::new(
                command,
                Local,
                if by > 0 {
                    "Go to the next line of the bookmark list."
                } else {
                    "Go to the previous line of the bookmark list."
                },
                here!(),
            )
            .keys(&[(E, if by > 0 { "n" } else { "p" })])
            .run(move |ed, inv| {
                ed.bookmarks_list_forward(inv.buffer, by * inv.prefix_arg.unwrap_or(1));
                Ok(())
            }),
        );
    }
    ed.define_command(
        Command::new(
            "bookmark-edit",
            Local,
            "Edit the bookmark list's names and places as text, as wdired edits a directory: a \
             line per bookmark, name | URL or file:line. C-c C-c applies the \
             changes after checking every line, C-c C-k cancels them; undo works meanwhile. In \
             evil's normal state i starts it in insert state.",
            here!(),
        )
        .keys(&[(A, "C-x C-q")])
        .run(|ed, inv| ed.bookmarks_edit_start(inv.buffer, false)),
    );
    ed.define_command(
        Command::new(
            "bookmark-edit-insert",
            Local,
            "Edit the bookmark list's names and places as text (bookmark-edit), in evil's \
             insert state.",
            here!(),
        )
        .keys(&[(N, "i")])
        .run(|ed, inv| ed.bookmarks_edit_start(inv.buffer, true)),
    );
    ed.define_command(
        Command::new(
            "bookmark-edit-finish",
            External,
            "Apply the edits of the bookmark list's cells (wdired-finish-edit): nothing changes \
             if a line is wrong, and the message says which and why. The bookmarks are written \
             to their file.",
            here!(),
        )
        .keys(&[(X, "C-c C-c"), (X, "C-x C-q")])
        .run(|ed, inv| ed.bookmarks_edit_finish(inv.buffer).map(|_| ())),
    );
    ed.define_command(
        Command::new(
            "bookmark-edit-abort",
            Local,
            "Drop the edits of the bookmark list's cells and show the list again \
             (wdired-abort-changes).",
            here!(),
        )
        .keys(&[(X, "C-c C-k"), (X, "C-c ESC")])
        .run(|ed, inv| ed.bookmarks_edit_abort(inv.buffer)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/bookmark#R12
    #[test]
    fn urls_are_http_https_or_file() {
        assert!(check_url("https://example.test/x?q=1").is_ok());
        assert!(check_url("file:///tmp/x.html").is_ok());
        assert!(check_url("javascript:alert(1)").is_err());
        assert!(check_url("ftp://example.test/").is_err());
        assert!(check_url("notaurl").is_err());
    }

    // spec: packages/bookmark#R12
    #[test]
    fn a_host_without_a_scheme_is_http_on_the_owners_network() {
        let url = |cell: &str| schemeless_url(cell);
        let is = |cell: &str, want: &str| assert_eq!(url(cell).as_deref(), Some(want), "{cell}");
        is("nas.local:8080/admin", "http://nas.local:8080/admin");
        is("192.168.1.10", "http://192.168.1.10/");
        is("homeassistant:8123", "http://homeassistant:8123/");
        is("box.tail1234.ts.net", "http://box.tail1234.ts.net/");
        is("news.ycombinator.com", "https://news.ycombinator.com/");
        // The core's list of the owner's own network's hosts (`is_local_host`), so that
        // the two do not drift apart.
        is("printer.internal", "http://printer.internal/");
        is("10.0.0.2:80", "http://10.0.0.2/");
        assert_eq!(url("/home/me/x.md:3"), None);

        assert_eq!(url("two words"), None);
        assert_eq!(url("javascript:alert(1)"), None);
    }
}
