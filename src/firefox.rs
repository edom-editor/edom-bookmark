//! Firefox's and Zen's bookmarks, read for `bookmark-import-firefox` and
//! `bookmark-import-zen` (decision 0025).
//!
//! The bookmarks are in the profile's `places.sqlite`, which the browser keeps locked while
//! it runs: it is copied, with its write-ahead log, to a directory of edom's own, and the
//! copy is read by the system's `sqlite3` (a fixed path, no shell, no init file, in safe
//! and read-only mode) through the process choke point. Zen keeps its pinned tabs and
//! workspaces in `zen-sessions.jsonlz4` ([`super::mozlz4`]). Nothing of the browser's is
//! written.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value as Json;

use super::import::{Found, Skip};
use super::mozlz4;
use super::{Bookmark, BookmarkPlace};
use edom_api::fs::FileAccess;
use edom_api::process::{Principal, ProcessCommand, Run, RunOutput};
use edom_api::ProcessAccess;

/// The system's sqlite3, by its fixed path: not one found on `PATH`.
pub(crate) const SQLITE: &str = "/usr/bin/sqlite3";
/// A `places.sqlite` (or its log) longer than this is not copied.
const PLACES_LIMIT: u64 = 1024 * 1024 * 1024;
/// What sqlite3 prints is read up to this length; past it the import fails (R42).
const OUTPUT_LIMIT: u64 = 256 * 1024 * 1024;
/// sqlite3 is killed if it has not finished by then (R42).
const SQLITE_DEADLINE: Duration = Duration::from_secs(120);
/// `zen-sessions.jsonlz4` is read up to this length, and its content up to the next.
const SESSIONS_LIMIT: u64 = 64 * 1024 * 1024;
const SESSIONS_CONTENT_LIMIT: usize = 512 * 1024 * 1024;

/// Every bookmark with its folder's row, its place's URL and title, and its keyword (one
/// without POST data: edom cannot send a form).
const QUERY: &str = "SELECT b.id AS id, b.type AS type, b.parent AS parent, \
     b.position AS position, b.title AS title, b.guid AS guid, p.url AS url, \
     p.title AS page_title, (SELECT k.keyword FROM moz_keywords k WHERE k.place_id = b.fk \
     AND (k.post_data IS NULL OR k.post_data = '') LIMIT 1) AS keyword \
     FROM moz_bookmarks b LEFT JOIN moz_places p ON p.id = b.fk \
     ORDER BY b.parent, b.position, b.id";

/// The roots under Firefox's root, in the order their bookmarks are listed.
const ROOTS: [&str; 4] = [
    "toolbar_____",
    "menu________",
    "unfiled_____",
    "mobile______",
];
/// The root whose folders are tags: its bookmarks are not bookmarks of their own.
const TAGS_ROOT: &str = "tags________";
const ROOT: &str = "root________";

/// The files of a profile this reads.
pub(crate) const PLACES: &str = "places.sqlite";
pub(crate) const ZEN_SESSIONS: &str = "zen-sessions.jsonlz4";

/// A directory of edom's own for the copy: new, under the system's temporary directory
/// (the user's own on macOS).
fn private_dir(files: &FileAccess) -> Result<PathBuf, String> {
    use std::sync::atomic::AtomicU64;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!(
        "edom-bookmark-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // Made 0700 and new, in one step: a name in use fails (R43).
    files
        .create_private_dir(&dir)
        .map_err(|e| format!("Cannot make {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Copy `from` to `to`, mode 0600.
fn copy_private(files: &FileAccess, from: &Path, to: &Path) -> Result<(), String> {
    let bytes = files
        .read(from, PLACES_LIMIT)
        .map_err(|e| format!("Cannot read {}: {e}", from.display()))?;
    files
        .write_private(to, &bytes)
        .map_err(|e| format!("Cannot copy {}: {e}", from.display()))
}

/// The bookmarks of the profile `places` is the `places.sqlite` of, into `found`.
pub(crate) fn read_places(
    files: &FileAccess,
    processes: &ProcessAccess,
    places: &Path,
    found: &mut Found,
) -> Result<(), String> {
    let dir = private_dir(files)?;
    let copy = dir.join(PLACES);
    let read = (|| {
        copy_private(files, places, &copy)?;
        // The log holds what the browser wrote since its last checkpoint. The shared
        // memory index is not copied: sqlite3 builds it again from the log.
        let mut wal = places.as_os_str().to_owned();
        wal.push("-wal");
        let wal = PathBuf::from(wal);
        if files.metadata(&wal).is_ok() {
            copy_private(files, &wal, &dir.join(format!("{PLACES}-wal")))?;
        }
        run_query(processes, &dir, &copy)
    })();
    let removed = files.remove_tree(&dir);
    let rows = read?;
    removed.map_err(|e| format!("Cannot remove the copy in {}: {e}", dir.display()))?;
    places_bookmarks(&rows, found);
    Ok(())
}

/// What `command` (`sqlite3`) prints, at most `limit` bytes, within `deadline` (R42), and
/// how it ended. Past either bound the program is killed and nothing is kept: a child
/// blocked on a full pipe, or one that hangs, never holds the import's thread.
fn run_sqlite(
    processes: &ProcessAccess,
    command: &ProcessCommand,
    limit: u64,
    deadline: Duration,
) -> Result<RunOutput, String> {
    let run = Run::new(command.clone())
        .limit(usize::try_from(limit).unwrap_or(usize::MAX))
        .deadline(deadline);
    let out = processes
        .run_bounded(&run, &Principal::Core(crate::PACKAGE).into())
        .map_err(|e| format!("Cannot run {SQLITE}: {}", e.message))?;
    sqlite_outcome(out, limit, deadline)
}

/// A bounded run of `sqlite3` as the import says it: past its time or its output, an error.
fn sqlite_outcome(out: RunOutput, limit: u64, deadline: Duration) -> Result<RunOutput, String> {
    if out.timed_out {
        return Err(format!(
            "{SQLITE} took more than {} seconds",
            deadline.as_secs()
        ));
    }
    if out.truncated {
        return Err(format!(
            "{SQLITE} printed more than {} MiB",
            limit / (1024 * 1024)
        ));
    }
    if let Some(e) = &out.read_error {
        return Err(format!("Cannot read what {SQLITE} printed: {e}"));
    }
    Ok(out)
}

fn run_query(processes: &ProcessAccess, dir: &Path, db: &Path) -> Result<Vec<Json>, String> {
    let command = ProcessCommand::new(SQLITE)
        .args(["-init", "/dev/null", "-safe", "-readonly", "-json"])
        .arg(db.to_string_lossy().into_owned())
        .arg(QUERY)
        .dir(dir);
    let exit = run_sqlite(processes, &command, OUTPUT_LIMIT, SQLITE_DEADLINE)?;
    if exit.code != Some(0) {
        return Err(format!(
            "{SQLITE} could not read the bookmarks: {}",
            exit.stderr.trim()
        ));
    }
    let out = &exit.stdout;
    if out.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    serde_json::from_slice(out).map_err(|e| format!("{SQLITE} printed what is not JSON: {e}"))
}

struct Row<'a> {
    id: i64,
    kind: i64,
    title: Option<&'a str>,
    guid: Option<&'a str>,
    url: Option<&'a str>,
    page_title: Option<&'a str>,
    keyword: Option<&'a str>,
}

fn row(json: &Json) -> Option<(i64, Row<'_>)> {
    let text = |key: &str| json.get(key).and_then(Json::as_str);
    Some((
        json.get("parent")?.as_i64()?,
        Row {
            id: json.get("id")?.as_i64()?,
            kind: json.get("type")?.as_i64()?,
            title: text("title").filter(|t| !t.trim().is_empty()),
            guid: text("guid"),
            url: text("url"),
            page_title: text("page_title").filter(|t| !t.trim().is_empty()),
            keyword: text("keyword").filter(|k| !k.is_empty()),
        },
    ))
}

/// Why a URL is not imported, if it is not: edom opens `http:`, `https:` and `file:`.
pub(crate) fn unopenable(url: &str) -> Option<Skip> {
    let scheme = url::Url::parse(url)
        .map(|u| u.scheme().to_owned())
        .unwrap_or_default();
    (!matches!(scheme.as_str(), "http" | "https" | "file")).then_some(Skip::Scheme(scheme))
}

/// The bookmarks of the rows of [`QUERY`] (ordered by parent and position) into `found`,
/// one flat list (decision 0034): each root's tree in turn, a folder's bookmarks where the
/// folder is. The tags root and separators are passed over.
fn places_bookmarks(rows: &[Json], found: &mut Found) {
    let mut children: HashMap<i64, Vec<Row<'_>>> = HashMap::new();
    let mut root = None;
    for (parent, row) in rows.iter().filter_map(row) {
        if row.guid == Some(ROOT) {
            root = Some(row.id);
        }
        children.entry(parent).or_default().push(row);
    }
    let Some(root) = root else {
        return;
    };
    let tops = children.get(&root).map(Vec::as_slice).unwrap_or_default();
    let mut order: Vec<&Row<'_>> = Vec::new();
    for guid in ROOTS {
        if let Some(top) = tops.iter().find(|r| r.guid == Some(guid)) {
            order.push(top);
        }
    }
    // Roots of another kind (a newer browser's), after those.
    for top in tops {
        let known = top.guid == Some(TAGS_ROOT) || ROOTS.iter().any(|g| top.guid == Some(*g));
        if !known && top.kind == 2 {
            order.push(top);
        }
    }
    let mut seen = HashSet::new();
    for top in order {
        walk(&children, top.id, &mut seen, found);
    }
}

fn walk(
    children: &HashMap<i64, Vec<Row<'_>>>,
    folder: i64,
    seen: &mut HashSet<i64>,
    found: &mut Found,
) {
    // A folder is walked once: the rows cannot lead round in a circle.
    if !seen.insert(folder) {
        return;
    }
    for child in children.get(&folder).into_iter().flatten() {
        match child.kind {
            1 => {
                let Some(url) = child.url else { continue };
                if let Some(skip) = unopenable(url) {
                    found.skip(skip);
                    continue;
                }
                let name = child.title.or(child.page_title).unwrap_or(url);
                let mut bookmark = Bookmark::new(
                    name,
                    BookmarkPlace::Page {
                        url: url.to_owned(),
                        title: child.page_title.or(child.title).map(str::to_owned),
                        private: false,
                    },
                );
                bookmark.keyword = child.keyword.map(str::to_lowercase);
                found.push(bookmark);
            }
            2 => walk(children, child.id, seen, found),
            // 3: a separator.
            _ => {}
        }
    }
}

/// Zen's pinned tabs and Essentials in `zen-sessions.jsonlz4`, into `found`, one flat
/// list (decision 0034): the Essentials first, then the pinned tabs workspace by workspace
/// in Zen's order (those of a workspace not known last). Zen's folders are not kept. A
/// pinned tab goes to the page it was pinned on, not to where it was last.
pub(crate) fn read_zen_sessions(
    files: &FileAccess,
    path: &Path,
    found: &mut Found,
) -> Result<(), String> {
    let bytes = files
        .read(path, SESSIONS_LIMIT)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let content = mozlz4::decode(&bytes, SESSIONS_CONTENT_LIMIT)
        .map_err(|why| format!("Cannot read {}: {why}", path.display()))?;
    let json: Json = serde_json::from_slice(&content)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    zen_pinned(&json, found);
    Ok(())
}

pub(crate) fn zen_pinned(json: &Json, found: &mut Found) {
    let list = |key: &str| json.get(key).and_then(Json::as_array).map(Vec::as_slice);
    let text = |v: &Json, key: &str| v.get(key).and_then(Json::as_str).map(str::to_owned);
    // The workspaces' places in Zen's row, by id.
    let mut spaces: HashMap<String, i64> = HashMap::new();
    for space in list("spaces").unwrap_or_default() {
        if let Some(uuid) = text(space, "uuid") {
            let position = space.get("position").and_then(Json::as_i64).unwrap_or(0);
            spaces.insert(uuid, position);
        }
    }
    let mut pinned = Vec::new();
    for tab in list("tabs").unwrap_or_default() {
        let flag = |key: &str| tab.get(key).and_then(Json::as_bool).unwrap_or(false);
        if !flag("pinned") && !flag("zenEssential") {
            continue;
        }
        if flag("zenIsEmpty") {
            found.skip(Skip::EmptyTab);
            continue;
        }
        if tab.get("zenLiveFolderItemId").is_some_and(|v| !v.is_null()) {
            found.skip(Skip::LiveFolderItem);
            continue;
        }
        let initial = tab
            .get("_zenPinnedInitialState")
            .and_then(|s| s.get("entry"));
        let entries = tab
            .get("entries")
            .and_then(Json::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let index = tab
            .get("index")
            .and_then(Json::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .unwrap_or(entries.len());
        let current = entries.get(index.saturating_sub(1)).or(entries.last());
        let url = initial
            .and_then(|e| text(e, "url"))
            .filter(|u| !u.is_empty())
            .or_else(|| current.and_then(|e| text(e, "url")));
        let Some(url) = url else {
            found.skip(Skip::Unreadable);
            continue;
        };
        if let Some(skip) = unopenable(&url) {
            found.skip(skip);
            continue;
        }
        let title = initial
            .and_then(|e| text(e, "title"))
            .or_else(|| current.and_then(|e| text(e, "title")))
            .filter(|t| !t.trim().is_empty());
        let label = text(tab, "zenStaticLabel").filter(|t| !t.trim().is_empty());
        let name = label
            .or_else(|| title.clone())
            .unwrap_or_else(|| url.clone());
        let position = if flag("zenEssential") {
            i64::MIN
        } else {
            text(tab, "zenWorkspace")
                .and_then(|w| spaces.get(&w).copied())
                .unwrap_or(i64::MAX)
        };
        let bookmark = Bookmark::new(
            name,
            BookmarkPlace::Page {
                url,
                title,
                private: false,
            },
        );
        pinned.push((position, bookmark));
    }
    // Essentials first, then the workspaces in Zen's order, each in the order of its tabs.
    pinned.sort_by_key(|(position, _)| *position);
    for (_, bookmark) in pinned {
        found.push(bookmark);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use edom_api::process::{read_bounded, Child, Exit, ProcessHandle};
    use serde_json::json;
    use std::sync::{Arc, Condvar, Mutex};

    /// A child that runs until it is killed.
    #[derive(Default)]
    struct Held {
        killed: Mutex<bool>,
        ended: Condvar,
    }

    impl ProcessHandle for Held {
        fn kill(&self) {
            *self.killed.lock().unwrap() = true;
            self.ended.notify_all();
        }

        fn wait(&self) -> Exit {
            let mut killed = self.killed.lock().unwrap();
            while !*killed {
                killed = self.ended.wait(killed).unwrap();
            }
            Exit::default()
        }
    }

    /// Output that blocks, as a child's that prints nothing more, until it is killed.
    struct Silent(Arc<Held>);

    impl std::io::Read for Silent {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.0.wait();
            Ok(0)
        }
    }

    /// `output` as sqlite3's, held to `limit` bytes and `deadline` as the import holds it.
    fn bounded(
        output: Box<dyn std::io::Read + Send>,
        held: &Arc<Held>,
        limit: u64,
        deadline: Duration,
    ) -> Result<RunOutput, String> {
        let child = Child {
            output,
            handle: held.clone(),
        };
        let run = Run::new(ProcessCommand::new(SQLITE))
            .limit(limit as usize)
            .deadline(deadline);
        sqlite_outcome(read_bounded(child, &run, None), limit, deadline)
    }

    /// sqlite3 printing without end, or not at all, is killed and nothing is kept.
    // spec: packages/bookmark#R42
    #[test]
    fn sqlite3_is_held_to_its_output_and_its_time() {
        let held = Arc::new(Held::default());
        let why = bounded(
            Box::new(std::io::repeat(b'x')),
            &held,
            4096,
            Duration::from_secs(60),
        )
        .unwrap_err();
        assert!(why.contains("printed more than"), "{why}");
        assert!(*held.killed.lock().unwrap());

        let held = Arc::new(Held::default());
        let start = std::time::Instant::now();
        let why = bounded(
            Box::new(Silent(held.clone())),
            &held,
            4096,
            Duration::from_millis(50),
        )
        .unwrap_err();
        assert!(why.contains("took more than"), "{why}");
        assert!(start.elapsed() < Duration::from_secs(10));

        // Within both bounds, what it printed is kept.
        let held = Arc::new(Held::default());
        held.kill();
        let out = bounded(
            Box::new(std::io::Cursor::new(b"[]".to_vec())),
            &held,
            4096,
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(out.stdout, b"[]");
    }

    // spec: packages/bookmark#R16
    #[test]
    fn places_rows_become_a_flat_list_with_keywords() {
        let rows = json!([
            {"id": 1, "type": 2, "parent": 0, "position": 0, "guid": "root________"},
            {"id": 2, "type": 2, "parent": 1, "position": 0, "guid": "menu________", "title": "menu"},
            {"id": 3, "type": 2, "parent": 1, "position": 1, "guid": "toolbar_____", "title": "toolbar"},
            {"id": 4, "type": 2, "parent": 1, "position": 2, "guid": "tags________", "title": "tags"},
            {"id": 10, "type": 2, "parent": 3, "position": 0, "guid": "f1", "title": "Work"},
            {"id": 11, "type": 1, "parent": 10, "position": 0, "guid": "b1", "title": "Docs", "url": "https://docs.test/", "page_title": "The docs"},
            {"id": 12, "type": 3, "parent": 10, "position": 1, "guid": "s1"},
            {"id": 13, "type": 1, "parent": 10, "position": 2, "guid": "b2", "title": "Run", "url": "javascript:void(0)"},
            {"id": 14, "type": 1, "parent": 2, "position": 0, "guid": "b3", "title": "", "url": "https://search.test/?q=%s", "page_title": null, "keyword": "S"},
            {"id": 20, "type": 2, "parent": 4, "position": 0, "guid": "t1", "title": "reading"},
            {"id": 21, "type": 1, "parent": 20, "position": 0, "guid": "t2", "url": "https://docs.test/"},
        ]);
        let mut found = Found::new("test".to_owned());
        places_bookmarks(rows.as_array().unwrap(), &mut found);
        let b = &found.bookmarks;
        // The tagged copy of Docs under the tags root is not a bookmark of its own.
        assert_eq!(b.len(), 2, "{b:?}");
        assert_eq!(b[0].name, "Docs");
        assert_eq!(
            b[0].place,
            BookmarkPlace::Page {
                url: "https://docs.test/".to_owned(),
                title: Some("The docs".to_owned()),
                private: false
            }
        );
        assert_eq!(b[1].name, "https://search.test/?q=%s");
        assert_eq!(b[1].keyword.as_deref(), Some("s"));
        assert_eq!(found.skipped, [(Skip::Scheme("javascript".to_owned()), 1)]);
    }

    // spec: packages/bookmark#R16
    #[test]
    fn zen_pins_are_flat_in_their_workspaces_order() {
        let sessions = json!({
            "spaces": [
                {"uuid": "w2", "name": "Second", "position": 1},
                {"uuid": "w1", "name": "First", "position": 0},
            ],
            "folders": [{"id": "g1", "name": "Folder", "parentId": null}],
            "groups": [{"id": "g1", "name": "Folder"}],
            "tabs": [
                {"pinned": true, "zenWorkspace": "w2", "index": 2,
                 "entries": [{"url": "https://a.test/", "title": "A"}, {"url": "https://a.test/later", "title": "Later"}],
                 "_zenPinnedInitialState": {"entry": {"url": "https://a.test/", "title": "A"}}},
                {"pinned": true, "zenWorkspace": "w1", "zenStaticLabel": "Mine", "groupId": "g1",
                 "entries": [{"url": "https://b.test/", "title": "B"}]},
                {"pinned": false, "zenWorkspace": "w1", "entries": [{"url": "https://open.test/"}]},
                {"pinned": true, "zenEssential": true, "entries": [{"url": "https://e.test/", "title": "E"}]},
                {"pinned": true, "zenIsEmpty": true, "entries": [{"url": "about:blank"}]},
                {"pinned": true, "zenLiveFolderItemId": "x", "entries": [{"url": "https://feed.test/"}]},
                {"pinned": true, "zenWorkspace": "gone", "entries": [{"url": "about:config"}]},
            ]
        });
        let mut found = Found::new("test".to_owned());
        zen_pinned(&sessions, &mut found);
        let got: Vec<(String, String)> = found
            .bookmarks
            .iter()
            .map(|b| {
                let BookmarkPlace::Page { url, .. } = &b.place else {
                    panic!()
                };
                (b.name.clone(), url.clone())
            })
            .collect();
        let want = [
            ("E", "https://e.test/"),
            ("Mine", "https://b.test/"),
            ("A", "https://a.test/"),
        ];
        let want: Vec<(String, String)> = want
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect();
        assert_eq!(got, want);
        assert_eq!(
            found.skipped,
            [
                (Skip::EmptyTab, 1),
                (Skip::LiveFolderItem, 1),
                (Skip::Scheme("about".to_owned()), 1)
            ]
        );
    }
}
