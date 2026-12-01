//! `bookmark-export`: the bookmarks as a Netscape bookmark file, the HTML that browsers
//! import and export (decision 0025): one flat list (decision 0034), keywords as the
//! `SHORTCUTURL` attribute Firefox writes. A file's bookmark is its `file:`
//! URL. Bookmarks set on private pages are left out.

use std::path::{Path, PathBuf};

use edom_protocol::{Effect, WireError};

use super::{bookmark_error, strings, Bookmark, BookmarkPlace};
use crate::bm_ref;
use edom_api::here;
use edom_api::Command;
use edom_api::Ed;
use edom_api::{AfterPrompt, Candidate, Prompt};

use edom_api::text::escape_html as escape;

/// The URL a bookmark is exported as, if it is exported.
fn exported_url(bookmark: &Bookmark) -> Option<String> {
    match &bookmark.place {
        BookmarkPlace::Page { private: true, .. } => None,
        BookmarkPlace::Page { url, .. } => Some(url.clone()),
        BookmarkPlace::File { path, .. } => {
            url::Url::from_file_path(path).ok().map(|u| u.to_string())
        }
    }
}

/// `bookmarks` in Netscape's format: one flat list, in their order.
pub(crate) fn netscape_html(bookmarks: &[Bookmark]) -> String {
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- Written by edom's bookmark-export. -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    for bookmark in bookmarks {
        let Some(url) = exported_url(bookmark) else {
            continue;
        };
        let mut attrs = format!("HREF=\"{}\"", escape(&url));
        if let Some(keyword) = &bookmark.keyword {
            attrs.push_str(&format!(" SHORTCUTURL=\"{}\"", escape(keyword)));
        }
        out.push_str(&format!(
            "    <DT><A {attrs}>{}</A>\n",
            escape(&bookmark.name)
        ));
    }
    out.push_str("</DL><p>\n");
    out
}

pub trait BookmarkExport {
    /// Write the bookmarks to `path` in Netscape's format, mode 0600.
    fn bookmarks_export_to(&mut self, path: &Path) -> Result<(), WireError>;

    /// Export to the file `typed` names, asking first if there is one.
    fn bookmarks_export(&mut self, typed: &str) -> Result<(), WireError>;
}

impl BookmarkExport for Ed<'_> {
    fn bookmarks_export_to(&mut self, path: &Path) -> Result<(), WireError> {
        let text = netscape_html(&bm_ref(self).list);
        self.files()
            .write_private(path, text.as_bytes())
            .map_err(|error| bookmark_error(format!("Cannot write {}: {error}", path.display())))?;
        let left_out = bm_ref(self)
            .list
            .iter()
            .filter(|b| exported_url(b).is_none())
            .count();
        let written = bm_ref(self).list.len() - left_out;
        let mut said = format!(
            "Exported {written} bookmark{} to {}",
            if written == 1 { "" } else { "s" },
            self.abbreviate_path(path)
        );
        if left_out > 0 {
            said.push_str(&format!(" ({left_out} of private pages left out)"));
        }
        self.set_message(said);
        Ok(())
    }

    fn bookmarks_export(&mut self, typed: &str) -> Result<(), WireError> {
        // The bookmarks file is this machine's: in a remote buffer, from the home.
        let dir = self
            .local_default_directory(self.current_buffer())
            .or_else(|| self.files().home_dir())
            .unwrap_or_else(|| PathBuf::from("/"));
        let path = self.expand_path(typed, &dir);
        if self.files().metadata(&path).is_err() {
            return self.bookmarks_export_to(&path);
        }
        let question = format!(
            "{} exists; replace it? (yes or no) ",
            self.abbreviate_path(&path)
        );
        let prompt = Prompt::call(question, move |ed, answer| {
            if answer == "yes" {
                ed.bookmarks_export_to(&path)?;
            } else {
                ed.set_message("Bookmarks not exported");
            }
            Ok(AfterPrompt::Done)
        })
        .candidates(vec![Candidate::new("no"), Candidate::new("yes")])
        .require_match(true)
        // spec: packages/bookmark#R66
        .owner_only();
        self.prompt(prompt)
    }
}

pub(crate) fn install(ed: &mut Ed) {
    ed.define_command(
        Command::new(
            "bookmark-export",
            Effect::External,
            "Write the bookmarks to a file read in the minibuffer, as the HTML bookmark file \
             browsers import (Netscape's format): one flat list, keywords as Firefox writes \
             them, a file's bookmark as its file: URL. Bookmarks of private pages \
             are left out. An existing file is replaced after a yes. Given a file name as an \
             argument, does not read one.",
            here!(),
        )
        .run(|ed, inv| match strings(inv)?.first() {
            Some(path) => {
                let path = (*path).to_owned();
                ed.bookmarks_export(&path)
            }
            None => ed.prompt_for_path("Export bookmarks to: ", inv.buffer, "bookmark-export"),
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // spec: packages/bookmark#R19
    #[test]
    fn one_flat_list_and_private_pages_stay_out() {
        let page = |name: &str, url: &str, private: bool| {
            Bookmark::new(
                name,
                BookmarkPlace::Page {
                    url: url.to_owned(),
                    title: None,
                    private,
                },
            )
        };
        let mut search = page("S & co", "https://s.test/?q=%s&x=1", false);
        search.keyword = Some("s".to_owned());
        let list = vec![
            page("Top", "https://top.test/", false),
            search,
            page("Bank", "https://bank.test/", true),
            Bookmark::new(
                "notes",
                BookmarkPlace::File {
                    path: PathBuf::from("/tmp/notes.md"),
                    line: 3,
                },
            ),
        ];
        let html = netscape_html(&list);
        let body: Vec<&str> = html.lines().skip(5).map(str::trim).collect();
        assert_eq!(
            body,
            [
                "<DL><p>",
                "<DT><A HREF=\"https://top.test/\">Top</A>",
                "<DT><A HREF=\"https://s.test/?q=%s&amp;x=1\" SHORTCUTURL=\"s\">S &amp; co</A>",
                "<DT><A HREF=\"file:///tmp/notes.md\">notes</A>",
                "</DL><p>",
            ]
        );
    }
}
