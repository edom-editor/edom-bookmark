//! Bookmarks changed by hand (decision 0031): from the list a bookmark at a time (keyword,
//! place, order, deletion flags), every name and place at once as text (`C-x C-q`), and the
//! URLs of the owner's own network (http, IP addresses, ports, single labels, `.local`,
//! `.ts.net`). Each change is checked in the file a new editor reads back.

use edom_example_config as example_config;

use edom_api::host::Host;
use std::path::PathBuf;
use std::sync::Arc;

use edom_bookmark::prelude::*;
use edom_bookmark::{BookmarkPlace, BOOKMARKS_BUFFER};
use edom_core::{
    BufferId, Editor, EvilState, KeyOutcome, MemFs, MemNet, Op, TxnSource, Value, WebEvent,
    WebPhase,
};
use edom_test_support::{keys, type_str};

const FILE: &str = "/home/me/.edom/bookmarks";

fn ran(command: &str) -> KeyOutcome {
    KeyOutcome::Ran {
        command: command.to_owned(),
    }
}

fn run(ed: &mut Editor, command: &str, args: &[&str]) -> KeyOutcome {
    ed.run_command_with_args(
        command,
        None,
        args.iter().map(|a| Value::Str((*a).to_owned())).collect(),
    )
}

fn failed(outcome: &KeyOutcome) -> String {
    match outcome {
        KeyOutcome::Failed { error, .. } => error.message.clone(),
        other => panic!("expected a failure, got {other:?}"),
    }
}

/// Answer the open prompt with `text` in place of its input.
fn answer(ed: &mut Editor, text: &str) -> KeyOutcome {
    keys(ed, "C-a C-k");
    type_str(ed, text);
    keys(ed, "RET")
}

fn page(url: &str) -> BookmarkPlace {
    BookmarkPlace::Page {
        url: url.to_owned(),
        title: None,
        private: false,
    }
}

/// An editor over an in-memory file system with evil on, a bookmark file, and three
/// bookmarks: pages `a` and `b` and a file's `notes` (most recent first: notes, b, a).
fn editor() -> (Editor, Arc<MemFs>) {
    let fs = Arc::new(MemFs::new());
    fs.set_home_dir("/home/me");
    fs.set_current_dir("/home/me/proj");
    fs.add_file("/home/me/proj/notes.md", "one\ntwo\nthree\nfour\n");
    let mut ed = example_config::editor_with(crate::packages());
    ed.set_file_system(fs.clone());
    ed.set_fetcher(Arc::new(MemNet::new()));
    ed.set_web_host(true);
    ed.set_evil(true);
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    ed.api()
        .bookmark_store("a", page("https://a.test/"))
        .unwrap();
    ed.api()
        .bookmark_store("b", page("https://b.test/"))
        .unwrap();
    let notes = BookmarkPlace::File {
        path: PathBuf::from("/home/me/proj/notes.md"),
        line: 2,
    };
    ed.api().bookmark_store("notes", notes).unwrap();
    (ed, fs)
}

/// The editor a restart would make: the same file read again.
fn read_back(fs: &Arc<MemFs>) -> Editor {
    let mut back = example_config::editor_with(crate::packages());
    back.set_file_system(fs.clone());
    back.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    back
}

fn list_text(ed: &Editor) -> String {
    let list = ed.find_buffer(BOOKMARKS_BUFFER).unwrap();
    ed.buffer(list).unwrap().text()
}

/// Put point on the first line of the list that `pred` likes.
fn goto(ed: &mut Editor, pred: impl Fn(&str) -> bool) {
    let list = ed.find_buffer(BOOKMARKS_BUFFER).unwrap();
    let text = list_text(ed);
    let line = text
        .lines()
        .position(pred)
        .unwrap_or_else(|| panic!("no such line in\n{text}"));
    let at = ed.buffer(list).unwrap().line_start(line);
    ed.set_point(list, at).unwrap();
}

/// The line of a bookmark called `name` (after its flag and indentation).
fn on(name: &str) -> impl Fn(&str) -> bool + '_ {
    move |line: &str| {
        line.get(2..)
            .is_some_and(|l| l.trim_start().starts_with(&format!("{name} ")))
    }
}

// spec: packages/bookmark#R13
#[test]
fn a_bookmark_is_changed_from_the_list_and_the_file_keeps_it() {
    let (mut ed, fs) = editor();
    assert_eq!(
        run(&mut ed, "bookmark-bmenu-list", &[]),
        ran("bookmark-bmenu-list")
    );

    // `K` (evil's normal state): the keyword, one word, unique without case, pages only.
    goto(&mut ed, on("a"));
    assert_eq!(keys(&mut ed, "K"), ran("bookmark-list-set-keyword"));
    answer(&mut ed, "aa");
    assert_eq!(
        ed.api().bookmark("a").unwrap().keyword.as_deref(),
        Some("aa")
    );
    goto(&mut ed, on("b"));
    keys(&mut ed, "K");
    let why = failed(&answer(&mut ed, "AA"));
    assert!(why.contains("The keyword AA is a's"), "{why}");
    assert_eq!(ed.api().bookmark("b").unwrap().keyword, None);
    keys(&mut ed, "K");
    let why = failed(&answer(&mut ed, "two words"));
    assert!(why.contains("one word"), "{why}");
    goto(&mut ed, on("notes"));
    let why = failed(&keys(&mut ed, "K"));
    assert!(why.contains("Only a page's bookmark"), "{why}");
    // An empty answer clears it.
    goto(&mut ed, on("a"));
    keys(&mut ed, "K");
    answer(&mut ed, "");
    assert_eq!(ed.api().bookmark("a").unwrap().keyword, None);
    keys(&mut ed, "K");
    answer(&mut ed, "aa");

    // `e`: the URL, checked; a file's path and line.
    goto(&mut ed, on("b"));
    assert_eq!(keys(&mut ed, "e"), ran("bookmark-list-edit-place"));
    assert_eq!(
        ed.minibuffer().unwrap().prompt(),
        "b goes to (URL, or file:line): "
    );
    let why = failed(&answer(&mut ed, "javascript:alert(1)"));
    assert!(why.contains("http, https or file"), "{why}");
    keys(&mut ed, "e");
    answer(&mut ed, "https://b.test/moved?q=1");
    assert_eq!(
        ed.api().bookmark("b").unwrap().place,
        page("https://b.test/moved?q=1")
    );
    goto(&mut ed, on("notes"));
    keys(&mut ed, "e");
    assert_eq!(ed.minibuffer().unwrap().base(), "");
    answer(&mut ed, "~/proj/notes.md:4");
    assert_eq!(
        ed.api().bookmark("notes").unwrap().place,
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/proj/notes.md"),
            line: 4
        }
    );

    // `w`: the URL on the kill ring.
    goto(&mut ed, on("b"));
    assert_eq!(keys(&mut ed, "w"), ran("bookmark-list-copy-url"));
    assert_eq!(
        ed.kill_ring().last().map(String::as_str),
        Some("https://b.test/moved?q=1")
    );

    // All of it is in the file.
    let back = read_back(&fs);
    assert_eq!(back.view().bookmarks(), ed.view().bookmarks());
}

// spec: packages/bookmark#R10, packages/bookmark#R11
#[test]
fn bookmarks_are_reordered_in_the_list_and_flagged_for_deletion() {
    let (mut ed, fs) = editor();
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let names = |ed: &Editor| -> Vec<String> {
        ed.view()
            .bookmarks()
            .iter()
            .map(|b| b.name.clone())
            .collect()
    };
    assert_eq!(names(&ed), ["notes", "b", "a"]);
    goto(&mut ed, on("a"));
    assert_eq!(keys(&mut ed, "C-k"), ran("bookmark-list-move-up"));
    assert_eq!(names(&ed), ["notes", "a", "b"]);
    // Point stays with it, so the next key moves it again.
    keys(&mut ed, "C-k");
    assert_eq!(names(&ed), ["a", "notes", "b"]);
    // At the top it stays.
    keys(&mut ed, "C-k");
    assert_eq!(names(&ed), ["a", "notes", "b"]);
    assert_eq!(keys(&mut ed, "C-j"), ran("bookmark-list-move-down"));
    assert_eq!(names(&ed), ["notes", "a", "b"]);
    assert_eq!(names(&read_back(&fs)), ["notes", "a", "b"]);
    // `d` flags and goes down, `u` takes the flag off, `x` deletes the flagged.
    goto(&mut ed, on("notes"));
    assert_eq!(keys(&mut ed, "d"), ran("bookmark-list-flag-deletion"));
    keys(&mut ed, "d");
    assert_eq!(ed.api().bookmarks_flagged().len(), 2);
    assert!(list_text(&ed).contains("D notes"), "{}", list_text(&ed));
    goto(&mut ed, on("notes"));
    assert_eq!(keys(&mut ed, "u"), ran("bookmark-list-unflag"));
    assert_eq!(ed.api().bookmarks_flagged(), ["a"]);
    assert_eq!(keys(&mut ed, "x"), ran("bookmark-list-execute-deletions"));
    assert_eq!(ed.message(), Some("Deleted 1 bookmark"));
    assert_eq!(names(&ed), ["notes", "b"]);
    keys(&mut ed, "x");
    assert_eq!(ed.message(), Some("(No deletions requested)"));
    assert_eq!(names(&read_back(&fs)), ["notes", "b"]);
}

/// Replace line `line` of `buffer` with `text`, as one edit of the owner's.
fn set_line(ed: &mut Editor, buffer: BufferId, line: usize, text: &str) {
    let leaf = ed.buffer(buffer).unwrap();
    let (start, end) = (leaf.line_start(line), leaf.line_end(line));
    let ops = [
        Op::Delete {
            start: start as u64,
            end: end as u64,
        },
        Op::Insert {
            pos: start as u64,
            text: text.to_owned(),
        },
    ];
    ed.apply_ops(buffer, &ops, TxnSource::User, None).unwrap();
}

// spec: packages/bookmark#R14
#[test]
fn the_names_and_places_are_edited_as_text_and_applied_at_once() {
    let (mut ed, fs) = editor();
    ed.api().bookmark_set_keyword("a", Some("aa")).unwrap();
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let list = ed.current_buffer();
    goto(&mut ed, on("b"));
    // `i` in normal state: the list becomes text, in insert state, point on b's line.
    assert_eq!(keys(&mut ed, "i"), ran("bookmark-edit-insert"));
    assert!(ed.api().bookmarks_editing());
    assert_eq!(ed.evil_state_of(list), Some(EvilState::Insert));
    let text = list_text(&ed);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with(";; Editing the bookmarks"), "{text}");
    assert_eq!(
        &lines[2..],
        [
            "notes | ~/proj/notes.md:2",
            "b     | https://b.test/",
            "a     | https://a.test/",
        ],
        "{text}"
    );
    let leaf = ed.buffer(list).unwrap();
    assert_eq!(leaf.line_of(leaf.point()), 3);

    // Typing goes into the text, and undo takes it back.
    type_str(&mut ed, "x");
    assert!(list_text(&ed).contains("\nxb     |"), "{}", list_text(&ed));
    keys(&mut ed, "ESC u");
    assert!(list_text(&ed).contains("\nb     |"), "{}", list_text(&ed));

    // A wrong line: nothing changes, and the edits stay.
    set_line(&mut ed, list, 3, "b | ftp://b.test/");
    let why = failed(&keys(&mut ed, "C-c C-c"));
    assert!(why.starts_with("Line 4: ftp: URLs are not kept"), "{why}");
    assert!(ed.api().bookmarks_editing());
    assert_eq!(
        ed.api().bookmark("b").unwrap().place,
        page("https://b.test/")
    );
    set_line(&mut ed, list, 3, "a | https://b.test/");
    let why = failed(&keys(&mut ed, "C-c C-c"));
    assert!(why.contains("two bookmarks are called a"), "{why}");
    set_line(&mut ed, list, 3, "b https://b.test/");
    let why = failed(&keys(&mut ed, "C-c C-c"));
    assert!(
        why.contains("its name and its place, separated by |"),
        "{why}"
    );
    set_line(&mut ed, list, 3, "b | ~other/notes.md");
    let why = failed(&keys(&mut ed, "C-c C-c"));
    assert!(
        why.contains("neither an http, https or file URL nor an absolute path"),
        "{why}"
    );
    set_line(&mut ed, list, 2, "");
    let why = failed(&keys(&mut ed, "C-c C-c"));
    assert!(
        why.contains("There are 2 bookmark lines and 3 bookmarks"),
        "{why}"
    );

    // Every line at once; a page sent to a file loses its keyword, the rest keep theirs.
    set_line(&mut ed, list, 2, "my notes | ~/proj/notes.md:3");
    set_line(&mut ed, list, 3, "bee | https://b.test/new?q=1|2");
    set_line(&mut ed, list, 4, "a | /home/me/a.md");
    assert_eq!(keys(&mut ed, "C-c C-c"), ran("bookmark-edit-finish"));
    assert_eq!(ed.message(), Some("Changed 3 bookmarks"));
    assert!(!ed.api().bookmarks_editing());
    assert_eq!(ed.evil_state_of(list), Some(EvilState::Normal));
    assert!(ed.buffer(list).unwrap().is_read_only());
    assert_eq!(
        ed.api().bookmark("bee").unwrap().place,
        page("https://b.test/new?q=1|2")
    );
    assert_eq!(
        ed.api().bookmark("my notes").unwrap().place,
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/proj/notes.md"),
            line: 3
        }
    );
    let a = ed.view().bookmark("a").cloned().unwrap();
    assert_eq!(a.keyword, None);
    assert_eq!(
        a.place,
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/a.md"),
            line: 1
        }
    );
    // The list is back, and undo does not reach into the edits applied.
    assert!(list_text(&ed).contains("  bee "), "{}", list_text(&ed));
    ed.undo();
    assert!(list_text(&ed).contains("  bee "));
    let back = read_back(&fs);
    assert_eq!(back.view().bookmarks(), ed.view().bookmarks());

    // `C-x C-q` and `C-c C-k`: started and cancelled, nothing changed.
    assert_eq!(keys(&mut ed, "C-x C-q"), ran("bookmark-edit"));
    assert_eq!(ed.evil_state_of(list), Some(EvilState::Normal));
    set_line(&mut ed, list, 2, "gone | https://gone.test/");
    assert_eq!(keys(&mut ed, "C-c C-k"), ran("bookmark-edit-abort"));
    assert!(ed.api().bookmark("gone").is_none());
    assert!(!list_text(&ed).contains("gone"));
}

#[test]
fn the_list_keys_without_evil() {
    let (mut ed, _fs) = editor();
    ed.set_evil(false);
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let describe = |ed: &Editor, keys: &str| {
        ed.describe_key(&keys.parse().unwrap())
            .map(|d| d.command)
            .unwrap_or_default()
    };
    for (key, command) in [
        ("RET", "bookmark-list-jump"),
        ("o", "bookmark-list-jump-other-window"),
        ("d", "bookmark-list-flag-deletion"),
        ("u", "bookmark-list-unflag"),
        ("x", "bookmark-list-execute-deletions"),
        ("r", "bookmark-list-rename"),
        ("k", "bookmark-list-set-keyword"),
        ("e", "bookmark-list-edit-place"),
        ("R", "bookmark-list-edit-place"),
        ("w", "bookmark-list-copy-url"),
        ("M-p", "bookmark-list-move-up"),
        ("M-n", "bookmark-list-move-down"),
        ("M-<up>", "bookmark-list-move-up"),
        ("M-<down>", "bookmark-list-move-down"),
        ("n", "bookmark-list-next-line"),
        ("p", "bookmark-list-previous-line"),
        ("C-x C-q", "bookmark-edit"),
    ] {
        assert_eq!(describe(&ed, key), command, "{key}");
    }
    // `o` opens it in another window.
    goto(&mut ed, on("notes"));
    let before = ed.windows().len();
    keys(&mut ed, "o");
    assert_eq!(ed.windows().len(), before + 1);
    assert_eq!(ed.buffer_name(ed.current_buffer()), Some("notes.md"));
}

#[test]
fn the_list_keys_in_evil_normal_state_leave_j_and_k_alone() {
    let (mut ed, _fs) = editor();
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let describe = |ed: &Editor, keys: &str| {
        ed.describe_key(&keys.parse().unwrap())
            .map(|d| d.command)
            .unwrap_or_default()
    };
    assert_eq!(describe(&ed, "K"), "bookmark-list-set-keyword");
    assert_eq!(describe(&ed, "C-k"), "bookmark-list-move-up");
    assert_eq!(describe(&ed, "C-j"), "bookmark-list-move-down");
    assert_eq!(describe(&ed, "i"), "bookmark-edit-insert");
    assert_eq!(describe(&ed, "j"), "evil-next-line");
    assert_eq!(describe(&ed, "k"), "evil-previous-line");
    assert_eq!(describe(&ed, "M-j"), "evil-window-down");
}

// spec: packages/bookmark#R12
#[test]
fn the_owners_own_network_is_bookmarked_as_typed() {
    let (mut ed, fs) = editor();
    run(&mut ed, "bookmark-bmenu-list", &[]);
    // `e` with a scheme keeps it; without one, a host of the local network or the tailnet
    // gets http://, any other https://.
    for (typed, kept) in [
        (
            "http://192.168.1.10:8080/admin",
            "http://192.168.1.10:8080/admin",
        ),
        ("http://nas.local/", "http://nas.local/"),
        ("http://homeassistant:8123/", "http://homeassistant:8123/"),
        (
            "http://media.tail1234.ts.net:8096/",
            "http://media.tail1234.ts.net:8096/",
        ),
        (
            "http://[fd7a:115c:a1e0::1]:3000/",
            "http://[fd7a:115c:a1e0::1]:3000/",
        ),
        ("nas.local:5000", "http://nas.local:5000/"),
        ("10.0.0.2/grafana", "http://10.0.0.2/grafana"),
        ("git.example.ts.net", "http://git.example.ts.net/"),
        (
            "news.ycombinator.com/news",
            "https://news.ycombinator.com/news",
        ),
        (
            "https://git.sr.ht/~owner/edom",
            "https://git.sr.ht/~owner/edom",
        ),
    ] {
        goto(&mut ed, on("b"));
        run(&mut ed, "bookmark-list-edit-place", &[typed]);
        assert_eq!(ed.api().bookmark("b").unwrap().place, page(kept), "{typed}");
        // bookmark-jump opens it as kept, not upgraded.
        ed.take_web_commands();
        run(&mut ed, "bookmark-jump", &["b"]);
        let commands = ed.take_web_commands();
        assert!(
            commands.iter().any(|c| matches!(c,
                edom_core::WebCommand::Open { url, .. } if url == kept)),
            "{typed}: {commands:?}"
        );
        run(&mut ed, "bookmark-bmenu-list", &[]);
    }
    // Set on a page of the tailnet, over http: as it is.
    let url = "http://photos.tail1234.ts.net:2342/library";
    let buffer = ed.browse_in_profile(url, "default").unwrap();
    ed.take_web_commands();
    ed.web_event(
        buffer,
        WebEvent::State {
            phase: WebPhase::Finished,
            url: Some(url.to_owned()),
            title: Some("Photos".to_owned()),
            loading: false,
            history: vec![url.to_owned()],
            index: 0,
        },
    );
    run(&mut ed, "bookmark-set", &["Photos"]);
    assert_eq!(
        ed.api().bookmark("Photos").unwrap().place,
        BookmarkPlace::Page {
            url: url.to_owned(),
            title: Some("Photos".to_owned()),
            private: false,
        }
    );
    // And in the text of C-x C-q.
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let list = ed.current_buffer();
    keys(&mut ed, "C-x C-q");
    goto(&mut ed, |line| line.starts_with("a "));
    let line = ed
        .buffer(list)
        .unwrap()
        .line_of(ed.buffer(list).unwrap().point());
    set_line(&mut ed, list, line, "router | http://192.168.0.1");
    keys(&mut ed, "C-c C-c");
    assert_eq!(
        ed.api().bookmark("router").unwrap().place,
        page("http://192.168.0.1")
    );
    let back = read_back(&fs);
    assert_eq!(back.view().bookmarks(), ed.view().bookmarks());
}

/// Swapping two names in the text keeps each bookmark's place and keyword with the line it
/// was made from: nothing is lost and nothing appears twice.
// spec: packages/bookmark#R40
#[test]
fn names_swapped_in_the_text_keep_their_places() {
    let (mut ed, fs) = editor();
    ed.api().bookmark_set_keyword("a", Some("aa")).unwrap();
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let list = ed.current_buffer();
    assert_eq!(keys(&mut ed, "C-x C-q"), ran("bookmark-edit"));
    // Lines: notes (2), b (3), a (4). The names of b and a change places.
    set_line(&mut ed, list, 3, "a | https://b.test/");
    set_line(&mut ed, list, 4, "b | https://a.test/");
    assert_eq!(keys(&mut ed, "C-c C-c"), ran("bookmark-edit-finish"));
    assert_eq!(ed.message(), Some("Changed 2 bookmarks"));
    assert_eq!(ed.view().bookmarks().len(), 3);
    let a = ed.view().bookmark("a").cloned().unwrap();
    let b = ed.view().bookmark("b").cloned().unwrap();
    assert_eq!(a.place, page("https://b.test/"));
    assert_eq!(a.keyword, None);
    // The keyword stays with the bookmark of a.test, now called b.
    assert_eq!(b.place, page("https://a.test/"));
    assert_eq!(b.keyword.as_deref(), Some("aa"));
    // Rotated among the lines too.
    assert_eq!(keys(&mut ed, "C-x C-q"), ran("bookmark-edit"));
    set_line(&mut ed, list, 2, "a | ~/proj/notes.md:2");
    set_line(&mut ed, list, 3, "notes | https://b.test/");
    assert_eq!(keys(&mut ed, "C-c C-c"), ran("bookmark-edit-finish"));
    assert_eq!(
        ed.view().bookmark("notes").unwrap().place,
        page("https://b.test/")
    );
    assert!(matches!(
        ed.view().bookmark("a").unwrap().place,
        BookmarkPlace::File { .. }
    ));
    let back = read_back(&fs);
    assert_eq!(back.view().bookmarks(), ed.view().bookmarks());
}

/// A bookmark renamed or deleted by another source while the text is edited is not
/// recreated or overwritten by its line, and the message counts those lines.
// spec: packages/bookmark#R41
#[test]
fn bookmarks_changed_meanwhile_are_left_as_they_are() {
    let (mut ed, _) = editor();
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let list = ed.current_buffer();
    assert_eq!(keys(&mut ed, "C-x C-q"), ran("bookmark-edit"));
    set_line(&mut ed, list, 2, "my notes | ~/proj/notes.md:4");
    set_line(&mut ed, list, 3, "bee | https://b.test/");
    set_line(&mut ed, list, 4, "ay | https://a.test/");
    // Meanwhile: notes renamed, b deleted, a new one added.
    ed.api().bookmark_rename("notes", "kept").unwrap();
    ed.api().bookmark_delete("b").unwrap();
    ed.api()
        .bookmark_store("new", page("https://new.test/"))
        .unwrap();
    assert_eq!(keys(&mut ed, "C-c C-c"), ran("bookmark-edit-finish"));
    assert_eq!(
        ed.message(),
        Some(
            "Changed 1 bookmark; 2 lines were of bookmarks changed meanwhile; they were left \
             as they are"
        )
    );
    let mut names: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, ["ay", "kept", "new"]);
    assert_eq!(
        ed.view().bookmark("kept").unwrap().place,
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/proj/notes.md"),
            line: 2
        }
    );
}

/// A name `bookmark-edit` could not give back is refused, and a line left as it was does
/// not rename its bookmark.
// spec: packages/bookmark#R64
#[test]
fn bookmark_edit_gives_only_a_text_it_can_apply() {
    let (mut ed, _) = editor();
    ed.api()
        .bookmark_store(";; c", page("https://c.test/"))
        .unwrap();
    let error = ed
        .api()
        .bookmarks_edit_text(&[";; c".to_owned()])
        .unwrap_err();
    assert_eq!(
        error.message,
        ";; c starts with ;;, which marks a comment while they are edited: rename it first (r)"
    );
    ed.api().bookmark_delete(";; c").unwrap();
    ed.api()
        .bookmark_store("two\nlines", page("https://t.test/"))
        .unwrap();
    run(&mut ed, "bookmark-bmenu-list", &[]);
    assert_eq!(keys(&mut ed, "C-x C-q"), ran("bookmark-edit"));
    assert_eq!(keys(&mut ed, "C-c C-c"), ran("bookmark-edit-finish"));
    assert!(
        ed.view().bookmark("two\nlines").is_some(),
        "{}",
        ed.message_log()
    );
    assert_eq!(ed.message(), Some("No bookmarks changed"));
}

/// A deletion flag stays on the bookmark flagged: it follows a rename, and a bookmark that
/// takes the flagged one's name does not get it.
// spec: packages/bookmark#R65
#[test]
fn a_flag_stays_with_the_bookmark_flagged() {
    let (mut ed, _) = editor();
    ed.api().bookmark_flag("a", true).unwrap();
    // `b` renamed to `a` replaces it: the flag is not passed on.
    ed.api().bookmark_rename("b", "a").unwrap();
    assert!(ed.api().bookmarks_flagged().is_empty());
    ed.api().bookmark_flag("notes", true).unwrap();
    ed.api().bookmark_rename("notes", "kept").unwrap();
    assert_eq!(ed.api().bookmarks_flagged(), ["kept"]);
    // Replaced by another of its name from another source: the flag goes with it.
    ed.api().bookmark_flag("a", true).unwrap();
    ed.api()
        .bookmark_store("a", page("https://other.test/"))
        .unwrap();
    assert_eq!(ed.api().bookmarks_flagged(), ["kept"]);
    ed.api().bookmarks_delete_flagged().unwrap();
    assert!(ed.view().bookmark("a").is_some());
    assert!(ed.view().bookmark("kept").is_none());
}
