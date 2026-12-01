//! Emacs's bookmarks, read for `bookmark-import-emacs` (decision 0025): bookmark.el's file
//! (`;;;; Emacs Bookmark Format Version 1 ;;;;`, then a list of records `("name"
//! (filename . "~/path") (position . N) (front-context-string . "...") ...)`) and eww's
//! `eww-bookmarks` (a list of plists `(:url "..." :title "...")`). Only the data syntax
//! those files use is read, by the core's strict reader of Lisp data
//! (`edom_api::elisp::read_all`): no evaluation, nothing run.

use std::path::{Path, PathBuf};

use super::import::{Found, Skip};
use super::{Bookmark, BookmarkPlace};
use edom_api::elisp::{read_all, Sexp as El};
use edom_api::fs::FileAccess;

/// A file whose line is counted is read up to this length; past it the bookmark goes to
/// its first line.
const TARGET_LIMIT: u64 = 16 * 1024 * 1024;
/// A string's text, if `datum` is one.
fn as_str(datum: &El) -> Option<&str> {
    match datum {
        El::Str(s) => Some(s),
        _ => None,
    }
}

/// The value of `key` in an alist's entries: `(key . value)` or `(key value ...)`.
fn get<'a>(entries: &'a [El], key: &str) -> Option<&'a El> {
    entries.iter().find_map(|entry| match entry {
        El::List(items, tail) if items.first().and_then(El::sym) == Some(key) => {
            tail.as_deref().or_else(|| items.get(1))
        }
        _ => None,
    })
}

/// `~` and `~/...` under `home`.
fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home.to_owned(),
        (Some(rest), Some(home)) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

/// An `http:` or `https:` URL.
fn web_url(text: &str) -> Option<String> {
    let url = url::Url::parse(text).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| text.to_owned())
}

/// The line (from 1) of Emacs position `position` (characters from 1) in `text`, moved to
/// where `front` (the text that followed it) is when it is no longer there, as
/// bookmark.el's default handler moves it.
pub(crate) fn line_of(text: &str, position: usize, front: Option<&str>) -> usize {
    let at = text
        .char_indices()
        .nth(position.saturating_sub(1))
        .map_or(text.len(), |(at, _)| at);
    let at = match front.filter(|f| !f.is_empty()) {
        Some(front) if !text[at..].starts_with(front) => text[at..]
            .find(front)
            .map(|i| at + i)
            .or_else(|| text.find(front))
            .unwrap_or(at),
        _ => at,
    };
    text[..at].matches('\n').count() + 1
}

/// The bookmarks of bookmark.el's file `text` into `found`. A file's line is counted in
/// the file, read through `files`, when it can be.
pub(crate) fn bookmark_file(
    text: &str,
    home: Option<&Path>,
    files: &FileAccess,
    found: &mut Found,
) -> Result<(), String> {
    let data = read_all(text)?;
    let records = match data.as_slice() {
        [] => return Ok(()),
        [El::List(records, None)] => records,
        _ => return Err("it is not one list of bookmarks".to_owned()),
    };
    for record in records {
        let El::List(items, None) = record else {
            found.skip(Skip::Unreadable);
            continue;
        };
        let Some((El::Str(name), entries)) = items.split_first() else {
            found.skip(Skip::Unreadable);
            continue;
        };
        let handler = get(entries, "handler").and_then(El::sym).unwrap_or("");
        let filename = get(entries, "filename").and_then(as_str);
        let url = get(entries, "location")
            .and_then(as_str)
            .and_then(web_url)
            .or_else(|| filename.and_then(web_url));
        let web_handler = ["eww", "w3m", "xwidget", "browse-url"]
            .iter()
            .any(|h| handler.contains(h));
        let place = if let Some(url) = url {
            BookmarkPlace::Page {
                url,
                title: None,
                private: false,
            }
        } else if web_handler {
            found.skip(Skip::Handler(handler.to_owned()));
            continue;
        } else if matches!(
            handler,
            "" | "bookmark-default-handler" | "dired-bookmark-jump"
        ) {
            let Some(filename) = filename else {
                found.skip(Skip::Unreadable);
                continue;
            };
            let path = expand(filename, home);
            if !path.is_absolute() {
                found.skip(Skip::Unreadable);
                continue;
            }
            let position = match get(entries, "position") {
                Some(El::Int(n)) => usize::try_from(*n).unwrap_or(1),
                _ => 1,
            };
            let front = get(entries, "front-context-string").and_then(as_str);
            let line = match files.read(&path, TARGET_LIMIT) {
                Ok(bytes) => line_of(&String::from_utf8_lossy(&bytes), position, front),
                Err(_) => {
                    found.missing_files += 1;
                    1
                }
            };
            BookmarkPlace::File { path, line }
        } else {
            found.skip(Skip::Handler(handler.to_owned()));
            continue;
        };
        found.push(Bookmark::new(name.clone(), place));
    }
    Ok(())
}

/// The pages of eww's `eww-bookmarks` file `text` into `found`.
pub(crate) fn eww_bookmarks(text: &str, found: &mut Found) -> Result<(), String> {
    let data = read_all(text)?;
    let entries = match data.as_slice() {
        [] => return Ok(()),
        [El::List(entries, None)] => entries,
        _ => return Err("it is not one list of bookmarks".to_owned()),
    };
    for entry in entries {
        let El::List(plist, None) = entry else {
            found.skip(Skip::Unreadable);
            continue;
        };
        let value = |key: &str| {
            plist
                .chunks(2)
                .find(|pair| pair[0].sym() == Some(key))
                .and_then(|pair| pair.get(1))
                .and_then(as_str)
        };
        let Some(url) = value(":url").and_then(web_url) else {
            found.skip(Skip::Unreadable);
            continue;
        };
        let title = value(":title").filter(|t| !t.trim().is_empty());
        found.push(Bookmark::new(
            title.unwrap_or(&url).to_owned(),
            BookmarkPlace::Page {
                url: url.clone(),
                title: title.map(str::to_owned),
                private: false,
            },
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/bookmark#R18
    #[test]
    fn the_data_syntax() {
        let data = read_all(
            ";;;; Emacs Bookmark Format Version 1;;;;\n\
             ((\"a \\\"b\\\"\\n\" (position . 12) (x 1 2 3) (h . sym) (f . 1.5) (c . ?a))\n \
             #(\"prop\" 0 4 (face bold)) [1 2] 'q (s\\ y))",
        )
        .unwrap();
        let El::List(items, None) = &data[0] else {
            panic!("{data:?}")
        };
        let El::List(record, None) = &items[0] else {
            panic!("{items:?}")
        };
        assert_eq!(record[0], El::Str("a \"b\"\n".to_owned()));
        assert_eq!(get(&record[1..], "position"), Some(&El::Int(12)));
        assert_eq!(get(&record[1..], "x"), Some(&El::Int(1)));
        assert_eq!(get(&record[1..], "h"), Some(&El::Sym("sym".to_owned())));
        assert_eq!(get(&record[1..], "f"), Some(&El::Sym("1.5".to_owned())));
        assert_eq!(get(&record[1..], "c"), Some(&El::Char('a')));
        assert_eq!(items[1], El::Str("prop".to_owned()));
        assert_eq!(items[2], El::Vector(vec![El::Int(1), El::Int(2)]));
        assert_eq!(items[4], El::List(vec![El::Sym("s y".to_owned())], None));
        assert!(read_all("(a b").is_err());
        assert!(read_all("(a . b c)").is_err());
        assert!(read_all(&"(".repeat(1000)).is_err());
    }

    // spec: packages/bookmark#R18
    #[test]
    fn a_position_becomes_a_line_and_follows_its_context() {
        let text = "one\ntwo\nthree\n";
        assert_eq!(line_of(text, 1, None), 1);
        assert_eq!(line_of(text, 5, Some("two")), 2);
        // The text moved down a line: the context finds it.
        assert_eq!(line_of("new\none\ntwo\nthree\n", 5, Some("two")), 3);
        assert_eq!(line_of(text, 999, None), 4);
    }
}
