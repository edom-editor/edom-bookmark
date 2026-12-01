//! Bookmarks (decision 0024): set on pages and files, kept in a file of mode 0600, jumped
//! to, renamed and deleted, from the minibuffer and the list buffer. The web host is
//! played by the test, as in `web.rs`.

use edom_core::principal::Principal;
use edom_example_config as example_config;

use edom_api::host::Host;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edom_bookmark::prelude::*;
use edom_bookmark::{BookmarkPlace, BOOKMARKS_BUFFER};
use edom_core::{
    BufferId, Editor, KeyOutcome, MemFs, MemNet, Value, WebCommand, WebEvent, WebPhase,
};
use edom_test_support::{keys, type_str};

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

/// An editor whose host shows web pages, over an in-memory file system.
fn editor() -> (Editor, Arc<MemFs>) {
    let fs = Arc::new(MemFs::new());
    fs.set_home_dir("/home/me");
    fs.set_current_dir("/home/me/proj");
    fs.add_file("/home/me/proj/notes.md", "one\ntwo\nthree\nfour\n");
    let mut ed = example_config::editor_with(crate::packages());
    ed.set_file_system(fs.clone());
    ed.set_fetcher(Arc::new(MemNet::new()));
    ed.set_web_host(true);
    (ed, fs)
}

/// Open `url` in `profile` and report its load with `title`, as a host would.
fn page(ed: &mut Editor, url: &str, profile: &str, title: &str) -> BufferId {
    let buffer = ed.browse_in_profile(url, profile).expect("the page opens");
    ed.take_web_commands();
    for (phase, loading) in [(WebPhase::Committed, true), (WebPhase::Finished, false)] {
        ed.web_event(
            buffer,
            WebEvent::State {
                phase,
                url: Some(url.to_owned()),
                title: Some(title.to_owned()),
                loading,
                history: vec![url.to_owned()],
                index: 0,
            },
        );
    }
    buffer
}

const FILE: &str = "/home/me/.edom/bookmarks";

// spec: packages/bookmark#R1, packages/bookmark#R5, packages/bookmark#R7
#[test]
fn a_page_is_bookmarked_by_its_title_and_the_file_comes_back() {
    let (mut ed, fs) = editor();
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    let url = "https://example.test/a/page?q=kept#part";
    page(&mut ed, url, "default", "A page");

    // The name read starts as the page's title; RET takes it.
    assert_eq!(run(&mut ed, "bookmark-set", &[]), ran("bookmark-set"));
    assert_eq!(ed.minibuffer().unwrap().prompt(), "Set bookmark: ");
    keys(&mut ed, "RET");
    assert_eq!(
        ed.message(),
        Some(format!("Bookmarked A page: {url}").as_str())
    );
    let place = &ed
        .view()
        .bookmark("A page")
        .cloned()
        .expect("the bookmark")
        .place;
    assert_eq!(
        place,
        &BookmarkPlace::Page {
            url: url.to_owned(),
            title: Some("A page".to_owned()),
            private: false,
        }
    );

    // A file, at the line of point; named by the argument.
    let notes = ed.visit_file("/home/me/proj/notes.md").unwrap();
    ed.switch_to_buffer(notes).unwrap();
    ed.set_point(notes, 8).unwrap();
    assert_eq!(
        run(&mut ed, "bookmark-set", &["notes"]),
        ran("bookmark-set")
    );
    assert_eq!(
        ed.api().bookmark("notes").unwrap().place,
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/proj/notes.md"),
            line: 3,
        }
    );

    // The file holds both, is private to its owner, and a new editor reads them back.
    assert_eq!(fs.mode(FILE), Some(0o600));
    let text = String::from_utf8(fs.file(FILE).unwrap()).unwrap();
    assert!(text.contains(url), "{text}");
    let mut back = example_config::editor_with(crate::packages());
    back.set_file_system(fs.clone());
    back.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    assert_eq!(back.api().bookmarks(), ed.api().bookmarks());
    assert_eq!(back.api().bookmarks()[0].name, "notes", "most recent first");
}

// spec: packages/bookmark#R3, packages/bookmark#R39
#[cfg(unix)]
#[test]
fn the_real_file_is_written_atomically_with_mode_0600() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("edom-bookmark-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("sub/bookmarks");
    let mut ed = example_config::editor_with(crate::packages());
    ed.api().set_bookmark_file(Some(file.clone())).unwrap();
    let place = BookmarkPlace::File {
        path: PathBuf::from("/etc/hosts"),
        line: 1,
    };
    ed.api().bookmark_store("hosts", place.clone()).unwrap();
    ed.api().bookmark_store("hosts again", place).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let names: Vec<String> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        // The backup of the first write over the file is meant (FILES-0017).
        .filter(|name| name != "bookmarks.bak.1")
        .collect();
    assert_eq!(names, ["bookmarks"], "no temporary file is left");
    let _ = std::fs::remove_dir_all(&dir);
}

// spec: packages/bookmark#R6, packages/bookmark#R8
#[test]
fn a_private_page_asks_first_and_opens_private_again() {
    let (mut ed, fs) = editor();
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    let url = "https://bank.test/account";
    page(&mut ed, url, "private", "Bank");

    // No: nothing is kept.
    run(&mut ed, "bookmark-set", &["bank"]);
    let question = ed.minibuffer().unwrap().prompt().to_owned();
    assert!(
        question.starts_with("Bookmark a private page?"),
        "{question}"
    );
    assert!(question.contains(url), "{question}");
    type_str(&mut ed, "no");
    keys(&mut ed, "RET");
    assert!(ed.api().bookmark("bank").is_none());
    assert_eq!(fs.file(FILE), None);

    // Lisp cannot answer for the owner.
    run(&mut ed, "bookmark-set", &["bank"]);
    type_str(&mut ed, "yes");
    assert!(!matches!(
        ed.run_command("exit-minibuffer", None),
        KeyOutcome::Ran { .. }
    ));
    assert!(ed.api().bookmark("bank").is_none());
    ed.abort_prompt();

    // Yes, typed: kept, and marked private.
    run(&mut ed, "bookmark-set", &["bank"]);
    type_str(&mut ed, "yes");
    keys(&mut ed, "RET");
    assert_eq!(
        ed.api().bookmark("bank").unwrap().place,
        BookmarkPlace::Page {
            url: url.to_owned(),
            title: Some("Bank".to_owned()),
            private: true,
        }
    );

    // From a default page, the private bookmark opens in a private page.
    let other = page(&mut ed, "https://example.test/", "default", "Example");
    assert_eq!(
        run(&mut ed, "bookmark-jump", &["bank"]),
        ran("bookmark-jump")
    );
    let commands = ed.take_web_commands();
    let opened = commands
        .iter()
        .find_map(|c| match c {
            WebCommand::Open {
                buffer,
                url,
                profile,
            } => Some((*buffer, url.clone(), profile.clone())),
            _ => None,
        })
        .expect("the page is opened");
    assert_ne!(opened.0, other);
    assert_eq!((opened.1.as_str(), opened.2.as_str()), (url, "private"));
}

// spec: packages/bookmark#R8
#[test]
fn a_page_bookmark_opens_in_the_profile_it_is_jumped_from() {
    let (mut ed, _fs) = editor();
    ed.api()
        .bookmark_store(
            "docs",
            BookmarkPlace::Page {
                url: "https://docs.test/x".to_owned(),
                title: None,
                private: false,
            },
        )
        .unwrap();
    let private = page(&mut ed, "https://other.test/", "private", "Other");
    run(&mut ed, "bookmark-jump", &["docs"]);
    let commands = ed.take_web_commands();
    assert!(
        commands.iter().any(|c| matches!(c,
            WebCommand::Open { buffer, url, profile }
                if *buffer == private && url == "https://docs.test/x" && profile == "private")),
        "{commands:?}"
    );
}

// spec: packages/bookmark#R8
#[test]
fn jump_reads_a_name_with_annotations_and_goes_to_the_files_line() {
    let (mut ed, _fs) = editor();
    ed.set_evil(true);
    ed.api()
        .bookmark_store(
            "notes",
            BookmarkPlace::File {
                path: PathBuf::from("/home/me/proj/notes.md"),
                line: 4,
            },
        )
        .unwrap();
    ed.api()
        .bookmark_store(
            "site",
            BookmarkPlace::Page {
                url: "https://example.test/x".to_owned(),
                title: None,
                private: false,
            },
        )
        .unwrap();
    assert_eq!(keys(&mut ed, "SPC RET"), ran("bookmark-jump"));
    let minibuffer = ed.minibuffer().expect("a prompt");
    let annotations: Vec<String> = minibuffer
        .candidates()
        .iter()
        .map(|c| format!("{} {}", c.text, c.annotation.clone().unwrap_or_default()))
        .collect();
    assert_eq!(
        annotations,
        [
            "site example.test  https://example.test/x",
            "notes ~/proj/notes.md:4"
        ]
    );
    type_str(&mut ed, "notes");
    keys(&mut ed, "RET");
    let buffer = ed.current_buffer();
    assert_eq!(ed.buffer_name(buffer), Some("notes.md"));
    let leaf = ed.buffer(buffer).unwrap();
    assert_eq!(leaf.line_of(leaf.point()), 3);
}

// spec: packages/bookmark#R9, packages/bookmark#R10
#[test]
fn rename_delete_and_the_list_buffer() {
    let (mut ed, _fs) = editor();
    ed.set_evil(true);
    for name in ["one", "two"] {
        ed.api()
            .bookmark_store(
                name,
                BookmarkPlace::Page {
                    url: format!("https://example.test/{name}"),
                    title: None,
                    private: false,
                },
            )
            .unwrap();
    }
    run(&mut ed, "bookmark-rename", &["one", "first"]);
    assert!(ed.api().bookmark("one").is_none());
    assert!(ed.api().bookmark("first").is_some());

    assert_eq!(
        run(&mut ed, "bookmark-bmenu-list", &[]),
        ran("bookmark-bmenu-list")
    );
    let list = ed.current_buffer();
    assert_eq!(ed.buffer_name(list), Some(BOOKMARKS_BUFFER));
    assert_eq!(ed.major_mode(list), Some("bookmark-bmenu-mode"));
    assert!(ed.derived_mode_p(list, "tabulated-list-mode"));
    assert!(ed.derived_mode_p(list, "special-mode"));
    let text = ed.buffer(list).unwrap().text();
    assert!(text.contains("two    https://example.test/two"), "{text}");
    assert!(text.contains("first  https://example.test/one"), "{text}");

    // Point starts on the first bookmark (the most recent, `two`); `d` flags it and `x`
    // deletes it.
    assert_eq!(keys(&mut ed, "d"), ran("bookmark-list-flag-deletion"));
    assert!(ed.api().bookmark("two").is_some());
    let text = ed.buffer(list).unwrap().text();
    assert!(text.contains("D two    https://example.test/two"), "{text}");
    assert_eq!(keys(&mut ed, "x"), ran("bookmark-list-execute-deletions"));
    assert!(ed.api().bookmark("two").is_none());
    let text = ed.buffer(list).unwrap().text();
    assert!(!text.contains("two"), "{text}");

    // `r` renames the one on the line, from a prompt that starts with its name.
    assert_eq!(keys(&mut ed, "r"), ran("bookmark-list-rename"));
    assert_eq!(
        ed.minibuffer().unwrap().prompt(),
        "Rename bookmark first to: "
    );
    keys(&mut ed, "C-a C-k");
    type_str(&mut ed, "renamed");
    keys(&mut ed, "RET");
    assert!(ed.api().bookmark("renamed").is_some());
    assert!(ed.buffer(list).unwrap().text().contains("renamed"));

    // RET opens it.
    assert_eq!(keys(&mut ed, "RET"), ran("bookmark-list-jump"));
    let commands = ed.take_web_commands();
    assert!(
        commands.iter().any(|c| matches!(c,
            WebCommand::Open { url, .. } if url == "https://example.test/one")),
        "{commands:?}"
    );

    // `bookmark-delete` from the minibuffer.
    run(&mut ed, "bookmark-delete", &[]);
    type_str(&mut ed, "renamed");
    keys(&mut ed, "RET");
    assert!(ed.api().bookmarks().is_empty());
}

// spec: packages/bookmark#R5
#[test]
fn only_pages_and_files_are_bookmarked() {
    let (mut ed, _fs) = editor();
    let outcome = run(&mut ed, "bookmark-set", &["x"]);
    assert!(
        matches!(&outcome, KeyOutcome::Failed { error, .. } if error.kind == "bookmark-error"),
        "{outcome:?}"
    );
}

// spec: packages/bookmark#R2
#[test]
fn a_file_that_cannot_be_read_is_not_written_over() {
    let (mut ed, fs) = editor();
    fs.add_file(FILE, "(edom-bookmarks (version 99))");
    assert!(ed
        .api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .is_err());
    ed.api()
        .bookmark_store(
            "x",
            BookmarkPlace::Page {
                url: "https://example.test/".to_owned(),
                title: None,
                private: false,
            },
        )
        .unwrap();
    assert_eq!(
        fs.file(FILE).unwrap(),
        b"(edom-bookmarks (version 99))".to_vec()
    );
}

/// Whatever the file holds, the list read keeps the model's invariants.
// spec: packages/bookmark#R36
#[test]
fn a_file_is_read_keeping_the_models_invariants() {
    let (mut ed, fs) = editor();
    fs.add_file(
        FILE,
        "(edom-bookmarks (version 3)\n  \
         (bookmark (name \"  a  \") (url \"https://a.test/\") (keyword \"K\"))\n  \
         (bookmark (name \"   \") (url \"https://blank.test/\"))\n  \
         (bookmark (name \"a\") (url \"https://second-a.test/\"))\n  \
         (bookmark (name \"b\") (url \"https://b.test/\") (keyword \"k\"))\n  \
         (bookmark (name \"c\") (url \"https://c.test/\") (keyword \"two words\"))\n  \
         (bookmark (name \"f\") (file \"/home/me/f.md\") (line \"x\") (keyword \"fk\")))\n",
    );
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    let list = ed.view().bookmarks().to_vec();
    let names: Vec<&str> = list.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["a", "b", "c", "f"]);
    assert!(matches!(&list[0].place, BookmarkPlace::Page { url, .. } if url == "https://a.test/"));
    assert_eq!(list[0].keyword.as_deref(), Some("K"));
    // Taken already (without regard to case), white space, on a file: dropped.
    assert_eq!(list[1].keyword, None);
    assert_eq!(list[2].keyword, None);
    assert_eq!(list[3].keyword, None);
    assert_eq!(
        list[3].place,
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/f.md"),
            line: 1
        }
    );
}

/// An unreadable file set while the package runs is refused and changes nothing: the old
/// file is still written. Handed over at enable, the package enables anyway, says so once
/// and writes nothing over the file.
// spec: packages/bookmark#R37
#[test]
fn an_unreadable_file_leaves_a_state_that_writes_or_says_it_does_not() {
    const OTHER: &str = "/home/me/.edom/other-bookmarks";
    let (mut ed, fs) = editor();
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    let place = |url: &str| BookmarkPlace::Page {
        url: url.to_owned(),
        title: None,
        private: false,
    };
    ed.api()
        .bookmark_store("one", place("https://one.test/"))
        .unwrap();
    fs.add_file(OTHER, "(edom-bookmarks (version 99))");
    assert!(ed
        .api()
        .set_bookmark_file(Some(PathBuf::from(OTHER)))
        .is_err());
    assert_eq!(ed.api().bookmark_file(), Some(PathBuf::from(FILE)));
    assert!(ed.api().bookmark("one").is_some());
    // The next change is written to the file the setting names: none is dropped.
    ed.api()
        .bookmark_store("two", place("https://two.test/"))
        .unwrap();
    let text = String::from_utf8(fs.file(FILE).unwrap()).unwrap();
    assert!(
        text.contains("two.test") && text.contains("one.test"),
        "{text}"
    );
    assert_eq!(
        fs.file(OTHER).unwrap(),
        b"(edom-bookmarks (version 99))".to_vec()
    );

    // At enable: an init file's value naming the unreadable file.
    ed.package_disable("edom-bookmark").unwrap();
    ed.package_set("edom-bookmark", "default-file", Value::Str(OTHER.into()))
        .unwrap();
    ed.package_enable("edom-bookmark").unwrap();
    assert!(ed.command("bookmark-jump").is_some());
    let said = ed.message_log();
    assert_eq!(said.matches("were not read").count(), 1, "{said}");
    ed.api()
        .bookmark_store("three", place("https://three.test/"))
        .unwrap();
    assert!(ed.api().bookmark("three").is_some());
    assert_eq!(
        fs.file(OTHER).unwrap(),
        b"(edom-bookmarks (version 99))".to_vec()
    );
}

/// An imported keyword of one word takes it from the bookmark that had it, and says so; one
/// with white space, or on a file, is dropped.
// spec: packages/bookmark#R44
#[test]
fn an_imported_keyword_is_one_word_and_its_takeover_is_said() {
    let (mut ed, _) = editor();
    let page = |url: &str| BookmarkPlace::Page {
        url: url.to_owned(),
        title: None,
        private: false,
    };
    ed.api()
        .bookmark_store("Docs", page("https://docs.test/"))
        .unwrap();
    ed.api().bookmark_set_keyword("Docs", Some("d")).unwrap();
    let mut taker = edom_bookmark::Bookmark::new("Dict", page("https://dict.test/"));
    taker.keyword = Some("D".to_owned());
    let mut spaced = edom_bookmark::Bookmark::new("Spaced", page("https://spaced.test/"));
    spaced.keyword = Some("two words".to_owned());
    let mut file = edom_bookmark::Bookmark::new(
        "File",
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/proj/notes.md"),
            line: 1,
        },
    );
    file.keyword = Some("f".to_owned());
    let (added, _, taken) = ed.api().bookmarks_merge(vec![taker, spaced, file]);
    assert_eq!(added, 3);
    assert_eq!(taken, ["D (from Docs)"]);
    assert_eq!(ed.api().bookmark("Docs").unwrap().keyword, None);
    assert_eq!(
        ed.api().bookmark("Dict").unwrap().keyword.as_deref(),
        Some("D")
    );
    assert_eq!(ed.api().bookmark("Spaced").unwrap().keyword, None);
    assert_eq!(ed.api().bookmark("File").unwrap().keyword, None);
}

/// A change that would write more than the file may hold is refused, and the list is as it
/// was: what edom writes it can read back.
// spec: packages/bookmark#R38
#[test]
fn a_change_past_the_files_limit_is_refused() {
    let (mut ed, fs) = editor();
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    let place = |url: String| BookmarkPlace::Page {
        url,
        title: None,
        private: false,
    };
    ed.api()
        .bookmark_store("small", place("https://small.test/".to_owned()))
        .unwrap();
    let before = fs.file(FILE).unwrap();
    let huge = format!("https://huge.test/{}", "x".repeat(4 * 1024 * 1024));
    let error = ed.api().bookmark_store("huge", place(huge)).unwrap_err();
    assert_eq!(
        error.message,
        "The bookmarks would take more than 4 MiB; nothing was changed"
    );
    assert!(ed.api().bookmark("huge").is_none());
    assert_eq!(ed.view().bookmarks().len(), 1);
    assert_eq!(fs.file(FILE).unwrap(), before);
    // A smaller change is taken, and the file reads back.
    ed.api()
        .bookmark_store("next", place("https://next.test/".to_owned()))
        .unwrap();
    let mut back = example_config::editor_with(crate::packages());
    back.set_file_system(fs.clone());
    back.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    assert_eq!(back.view().bookmarks(), ed.view().bookmarks());
}

// spec: packages/bookmark#R34
#[test]
fn the_keys() {
    let (mut ed, _fs) = editor();
    ed.set_evil(true);
    let describe = |ed: &Editor, keys: &str| {
        ed.describe_key(&keys.parse().unwrap())
            .map(|d| d.command)
            .unwrap_or_default()
    };
    assert_eq!(describe(&ed, "SPC RET"), "bookmark-jump");
    assert_eq!(describe(&ed, "SPC b m"), "bookmark-set");
    assert_eq!(describe(&ed, "SPC b M"), "bookmark-delete");
    assert_eq!(describe(&ed, "SPC b L"), "bookmark-bmenu-list");
    assert_eq!(describe(&ed, "C-x r m"), "bookmark-set");
    assert_eq!(describe(&ed, "C-x r b"), "bookmark-jump");
    assert_eq!(describe(&ed, "C-x r l"), "bookmark-bmenu-list");
    page(&mut ed, "https://example.test/", "default", "Example");
    assert_eq!(describe(&ed, "b"), "bookmark-jump");
    assert_eq!(describe(&ed, "s-d"), "bookmark-set");
    keys(&mut ed, "i");
    assert_eq!(describe(&ed, "s-d"), "bookmark-set");
}

// ----- keywords and the file's versions ------------------------------------------------------

// spec: packages/bookmark#R4
#[test]
fn a_file_of_version_1_is_read_and_written_as_version_3() {
    let (mut ed, fs) = editor();
    fs.add_file(
        FILE,
        ";; edom's bookmarks (decision 0024). Written by edom.\n\
         (edom-bookmarks (version 1)\n  \
         (bookmark (name \"old\") (url \"https://old.test/\") (title \"Old\")))\n",
    );
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    assert_eq!(ed.api().bookmarks().len(), 1);
    ed.api()
        .bookmark_store(
            "new",
            BookmarkPlace::File {
                path: PathBuf::from("/home/me/proj/notes.md"),
                line: 2,
            },
        )
        .unwrap();
    let text = String::from_utf8(fs.file(FILE).unwrap()).unwrap();
    assert!(text.contains("(version 3)"), "{text}");
    assert!(text.contains("https://old.test/"), "{text}");
    let mut back = example_config::editor_with(crate::packages());
    back.set_file_system(fs.clone());
    back.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    assert_eq!(back.api().bookmarks(), ed.api().bookmarks());
}

// spec: packages/bookmark#R4
#[test]
fn a_file_of_version_2_with_folders_and_tags_loads_flat() {
    let (mut ed, fs) = editor();
    let old = ";; edom's bookmarks (decision 0024). Written by edom.\n\
         (edom-bookmarks (version 2)\n  \
         (bookmark (name \"top\") (url \"https://top.test/\"))\n  \
         (bookmark (name \"docs\") (url \"https://docs.test/\") (folder \"Toolbar\" \"Work\") \
          (tags \"reading\") (keyword \"d\"))\n  \
         (bookmark (name \"news\") (url \"https://news.test/\") (folder \"Other\") (tags \"x\"))\n  \
         (bookmark (name \"notes\") (file \"/home/me/proj/notes.md\") (line 2) (folder \"Work\")))\n";
    fs.add_file(FILE, old);
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    let names: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(names, ["top", "docs", "news", "notes"]);
    assert_eq!(
        ed.api().bookmark("docs").unwrap().keyword.as_deref(),
        Some("d")
    );
    // Loading writes nothing: the file is as it was until the bookmarks change.
    assert_eq!(fs.file(FILE).unwrap(), old.as_bytes());

    // The list is one flat list in the file's order, no headings, no tags.
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let text = ed.buffer(ed.current_buffer()).unwrap().text();
    let lines: Vec<&str> = text.lines().skip(2).collect();
    assert_eq!(
        lines,
        [
            "  top    https://top.test/",
            "  docs   https://docs.test/  keyword d",
            "  news   https://news.test/",
            "  notes  ~/proj/notes.md:2",
        ],
        "{text}"
    );

    // The next change writes version 3, without folders or tags.
    ed.api().bookmark_rename("top", "first").unwrap();
    let text = String::from_utf8(fs.file(FILE).unwrap()).unwrap();
    assert!(text.contains("(version 3)"), "{text}");
    assert!(!text.contains("folder") && !text.contains("tags"), "{text}");
    assert!(text.contains("(keyword \"d\")"), "{text}");
}

// ----- importing -------------------------------------------------------------------------------

/// Poll until an import asks its question, and return it.
fn question(ed: &mut Editor) -> String {
    let started = Instant::now();
    loop {
        ed.poll_background();
        if let Some(minibuffer) = ed.minibuffer() {
            return minibuffer.prompt().to_owned();
        }
        assert!(
            ed.api().bookmarks_import_busy(),
            "no question; message {:?}",
            ed.message()
        );
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "timed out; message {:?}",
            ed.message()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn answer(ed: &mut Editor, text: &str) {
    type_str(ed, text);
    keys(ed, "RET");
}

/// A temporary directory of this test's own.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("edom-bm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const SQLITE: &str = "/usr/bin/sqlite3";

/// A places database in Firefox's schema (the tables and columns edom reads), made by
/// sqlite3: a toolbar folder with a bookmark, a separator and a bookmarklet; a menu
/// bookmark with a keyword; one in Other Bookmarks; a tag.
fn places_fixture(path: &Path) {
    let sql = "
        CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, title TEXT);
        CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER,
            parent INTEGER, position INTEGER, title TEXT, guid TEXT);
        CREATE TABLE moz_keywords (id INTEGER PRIMARY KEY, keyword TEXT UNIQUE,
            place_id INTEGER, post_data TEXT);
        INSERT INTO moz_places VALUES (1, 'https://docs.test/', 'The docs'),
            (2, 'https://search.test/?q=%s', 'Search'), (3, 'javascript:void(0)', NULL),
            (4, 'https://news.test/', NULL);
        INSERT INTO moz_bookmarks VALUES
            (1, 2, NULL, 0, 0, '', 'root________'),
            (2, 2, NULL, 1, 0, 'menu', 'menu________'),
            (3, 2, NULL, 1, 1, 'toolbar', 'toolbar_____'),
            (4, 2, NULL, 1, 2, 'tags', 'tags________'),
            (5, 2, NULL, 1, 3, 'unfiled', 'unfiled_____'),
            (10, 2, NULL, 3, 0, 'Work', 'f1'),
            (11, 1, 1, 10, 0, 'Docs', 'b1'),
            (12, 3, NULL, 10, 1, NULL, 's1'),
            (13, 1, 3, 10, 2, 'Run', 'b2'),
            (14, 1, 2, 2, 0, 'Search', 'b3'),
            (15, 1, 4, 5, 0, 'News', 'b4'),
            (20, 2, NULL, 4, 0, 'reading', 't1'),
            (21, 1, 1, 20, 0, NULL, 't2');
        INSERT INTO moz_keywords VALUES (1, 's', 2, NULL);";
    let status = std::process::Command::new(SQLITE)
        .arg(path)
        .arg(sql)
        .status()
        .unwrap();
    assert!(status.success());
}

/// `json` as a mozlz4 file: one LZ4 block of literals only.
fn mozlz4(json: &str) -> Vec<u8> {
    let mut out = b"mozLz40\0".to_vec();
    out.extend_from_slice(&u32::try_from(json.len()).unwrap().to_le_bytes());
    let n = json.len();
    if n < 15 {
        out.push(u8::try_from(n << 4).unwrap());
    } else {
        out.push(0xf0);
        let mut rest = n - 15;
        while rest >= 255 {
            out.push(255);
            rest -= 255;
        }
        out.push(u8::try_from(rest).unwrap());
    }
    out.extend_from_slice(json.as_bytes());
    out
}

/// Zen's sessions: a pinned tab in a workspace, an Essential that is also a bookmark, an
/// open tab.
const SESSIONS: &str = r#"{
  "spaces": [{"uuid": "w1", "name": "Space", "position": 0}],
  "folders": [], "groups": [],
  "tabs": [
    {"pinned": true, "zenWorkspace": "w1", "zenStaticLabel": "Pinned site", "index": 1,
     "entries": [{"url": "https://pinned.test/", "title": "P"}]},
    {"pinned": true, "zenEssential": true, "entries": [{"url": "https://docs.test/"}]},
    {"pinned": false, "entries": [{"url": "https://open.test/"}]}
  ]
}"#;

/// Every file under `dir` and its content.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(snapshot(&path));
        } else {
            out.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

// spec: packages/bookmark#R15, packages/bookmark#R16, packages/bookmark#R44
#[test]
fn zen_bookmarks_and_pinned_tabs_are_imported_and_merged() {
    if !Path::new(SQLITE).exists() {
        edom_test_support::skip("sqlite3", &format!("no {SQLITE}"));
        return;
    }
    let dir = temp_dir("zen");
    let one = dir.join("one");
    let two = dir.join("two.Default");
    for sub in [&one, &two, &dir.join("empty")] {
        std::fs::create_dir_all(sub).unwrap();
    }
    places_fixture(&one.join("places.sqlite"));
    std::fs::write(one.join("zen-sessions.jsonlz4"), mozlz4(SESSIONS)).unwrap();
    places_fixture(&two.join("places.sqlite"));
    let before = snapshot(&dir);

    let mut ed = example_config::editor_with(crate::packages());
    ed.set_fetcher(Arc::new(MemNet::new()));
    ed.set_web_host(true);
    ed.set_evil(true);
    // One edom has already (the same URL), and a name the import also wants.
    for (name, url) in [
        ("my news", "https://news.test/"),
        ("Docs", "https://other.test/"),
    ] {
        ed.api()
            .bookmark_store(
                name,
                BookmarkPlace::Page {
                    url: url.to_owned(),
                    title: None,
                    private: false,
                },
            )
            .unwrap();
    }

    // Two profiles have bookmarks: which one is asked.
    let profiles = dir.to_string_lossy().into_owned();
    assert_eq!(
        run(&mut ed, "bookmark-import-zen", &[&profiles]),
        ran("bookmark-import-zen")
    );
    let minibuffer = ed.minibuffer().expect("the profile is asked");
    assert_eq!(minibuffer.prompt(), "Import bookmarks from Zen profile: ");
    let offered: Vec<String> = minibuffer
        .candidates()
        .iter()
        .map(|c| format!("{} {}", c.text, c.annotation.clone().unwrap_or_default()))
        .collect();
    assert_eq!(
        offered,
        ["one bookmarks and pinned tabs", "two.Default bookmarks"]
    );
    answer(&mut ed, "one");

    // What was found is said; no keeps nothing.
    let asked = question(&mut ed);
    assert_eq!(
        asked,
        "4 bookmarks from Zen's one profile (passed over: 1 javascript: URL, 1 duplicate); \
         1 already in edom. Import them? (yes or no) "
    );
    answer(&mut ed, "no");
    assert_eq!(ed.api().bookmarks().len(), 2);

    // A profile's own directory; yes.
    let one_dir = one.to_string_lossy().into_owned();
    run(&mut ed, "bookmark-import-zen", &[&one_dir]);
    question(&mut ed);
    answer(&mut ed, "yes");
    assert_eq!(
        ed.message(),
        Some("Imported 3 new bookmarks from Zen's one profile; 1 updated")
    );
    let docs = ed
        .view()
        .bookmark("Docs<2>")
        .cloned()
        .expect("the import's Docs, renamed");
    assert_eq!(
        docs.place,
        BookmarkPlace::Page {
            url: "https://docs.test/".to_owned(),
            title: Some("The docs".to_owned()),
            private: false,
        }
    );
    assert!(
        ed.api().bookmark("my news").is_some(),
        "kept under its own name"
    );
    assert_eq!(
        ed.api().bookmark("Search").unwrap().keyword.as_deref(),
        Some("s")
    );
    assert!(ed.api().bookmark("Run").is_none());
    // One flat list: edom's own first, then the import's in the order of its source
    // (Firefox's roots, then Zen's pinned tabs).
    let names: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(
        names,
        ["Docs", "my news", "Docs<2>", "Search", "Pinned site"]
    );

    // Again: nothing new, nothing twice.
    run(&mut ed, "bookmark-import-zen", &[&one_dir]);
    let asked = question(&mut ed);
    assert!(asked.contains("; 4 already in edom."), "{asked}");
    answer(&mut ed, "yes");
    assert_eq!(
        ed.message(),
        Some("Imported 0 new bookmarks from Zen's one profile; 0 updated")
    );
    assert_eq!(ed.api().bookmarks().len(), 5);

    // Zen's files are as they were, and nothing was left beside them.
    assert_eq!(snapshot(&dir), before);

    // The keyword and words after it, at browse-url.
    ed.take_web_commands();
    run(&mut ed, "browse-url", &["S two words"]);
    let commands = ed.take_web_commands();
    assert!(
        commands.iter().any(|c| matches!(c,
            WebCommand::Open { url, .. } if url == "https://search.test/?q=two+words")),
        "{commands:?}"
    );

    // The list: one line a bookmark, in that order, no headings.
    run(&mut ed, "bookmark-bmenu-list", &[]);
    let list = ed.current_buffer();
    let text = ed.buffer(list).unwrap().text();
    let row = |name: &str, place: &str| format!("  {name:11}  {place}");
    let want = [
        row("Docs", "https://other.test/"),
        row("my news", "https://news.test/"),
        row("Docs<2>", "https://docs.test/"),
        row("Search", "https://search.test/?q=%s  keyword s"),
        row("Pinned site", "https://pinned.test/"),
    ];
    let lines: Vec<String> = text.lines().skip(2).map(str::to_owned).collect();
    assert_eq!(lines, want, "{text}");
    // Point starts on the first bookmark.
    let leaf = ed.buffer(list).unwrap();
    assert_eq!(leaf.line_of(leaf.point()), 2);
    // A pinned tab moves up past what were Firefox's folders, and the order is kept.
    keys(&mut ed, "j j j j");
    assert_eq!(keys(&mut ed, "C-k"), ran("bookmark-list-move-up"));
    assert_eq!(keys(&mut ed, "C-k"), ran("bookmark-list-move-up"));
    let names: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(
        names,
        ["Docs", "my news", "Pinned site", "Docs<2>", "Search"]
    );
    // The picker's annotations say the place and the keyword.
    run(&mut ed, "bookmark-jump", &[]);
    let annotation = ed
        .minibuffer()
        .unwrap()
        .candidates()
        .iter()
        .find(|c| c.text == "Search")
        .and_then(|c| c.annotation.clone())
        .unwrap();
    assert_eq!(
        annotation,
        "search.test  https://search.test/?q=%s  keyword s"
    );
    ed.abort_prompt();
    let _ = std::fs::remove_dir_all(&dir);
}

// spec: packages/bookmark#R18
#[test]
fn emacs_bookmarks_are_imported_at_their_lines() {
    let (mut ed, fs) = editor();
    fs.add_file(
        "/home/me/proj/code.rs",
        "fn one() {}\nfn two() {}\nfn three() {}\n",
    );
    let emacs = ";;;; Emacs Bookmark Format Version 1;;;; -*- coding: utf-8-emacs -*-\n\
        ;;; This format is meant to be slightly human-readable;\n\
        ;;; -*- End Of Bookmark File Format Version Stamp -*-\n\
        ((\"three\"\n (filename . \"~/proj/code.rs\")\n (front-context-string . \"fn three\")\n \
          (rear-context-string . \"\")\n (position . 13)\n (last-modified 26986 26551 0 0))\n\
        (\"gone\" (filename . \"/nowhere/file.txt\") (position . 40))\n\
        (\"a page\" (filename . \"https://page.test/x\") (location . \"https://page.test/x\") \
          (handler . eww-bookmark-jump))\n\
        (\"manual\" (filename . \"/usr/share/info/emacs.info\") (info-node . \"Top\") \
          (handler . Info-bookmark-jump))\n)\n";
    fs.add_file("/home/me/.emacs.d/bookmarks", emacs);
    fs.add_file(
        "/home/me/.emacs.d/eww-bookmarks",
        ";; Auto-generated file; don't edit -*- mode: lisp-data -*-\n\
         ((:url \"https://eww.test/\" :title \"Eww page\" :time \"Mon\"))\n",
    );

    run(&mut ed, "bookmark-import-emacs", &[]);
    let asked = question(&mut ed);
    assert_eq!(
        asked,
        "4 bookmarks from Emacs's ~/.emacs.d/bookmarks (passed over: 1 for \
         Info-bookmark-jump); 0 already in edom; 1 whose file is missing. Import them? \
         (yes or no) "
    );
    // Lisp cannot answer for the owner.
    type_str(&mut ed, "yes");
    assert!(!matches!(
        ed.run_command("exit-minibuffer", None),
        KeyOutcome::Ran { .. }
    ));
    assert!(ed.api().bookmarks().is_empty());
    keys(&mut ed, "RET");
    // Position 13 starts line 2, but the text that followed it is on line 3 now.
    assert_eq!(
        ed.api().bookmark("three").unwrap().place,
        BookmarkPlace::File {
            path: PathBuf::from("/home/me/proj/code.rs"),
            line: 3,
        }
    );
    assert_eq!(
        ed.api().bookmark("gone").unwrap().place,
        BookmarkPlace::File {
            path: PathBuf::from("/nowhere/file.txt"),
            line: 1,
        }
    );
    assert!(matches!(
        &ed.api().bookmark("a page").unwrap().place,
        BookmarkPlace::Page { url, .. } if url == "https://page.test/x"
    ));
    // One flat list in the order of the files: bookmark.el's, then eww's.
    let names: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(names, ["three", "gone", "a page", "Eww page"]);
    assert!(ed.api().bookmark("manual").is_none());

    // The file changes; importing again moves the bookmark and adds none.
    fs.add_file(
        "/home/me/proj/code.rs",
        "// new\nfn one() {}\nfn two() {}\nfn three() {}\n",
    );
    run(&mut ed, "bookmark-import-emacs", &[]);
    let asked = question(&mut ed);
    assert!(asked.contains("; 4 already in edom"), "{asked}");
    answer(&mut ed, "yes");
    assert_eq!(ed.api().bookmarks().len(), 4);
    assert!(matches!(
        ed.api().bookmark("three").unwrap().place,
        BookmarkPlace::File { line: 4, .. }
    ));
    // Emacs's files are only read.
    assert_eq!(
        fs.file("/home/me/.emacs.d/bookmarks").unwrap(),
        emacs.as_bytes()
    );
}

// spec: packages/bookmark#R15
#[test]
fn an_import_with_nothing_to_read_says_so() {
    let (mut ed, _fs) = editor();
    let outcome = run(&mut ed, "bookmark-import-zen", &["/home/me/nothing"]);
    assert!(
        matches!(&outcome, KeyOutcome::Failed { error, .. }
            if error.message.starts_with("No Zen profiles in ~/nothing")),
        "{outcome:?}"
    );
    run(&mut ed, "bookmark-import-emacs", &["/home/me/none"]);
    let started = Instant::now();
    while ed.api().bookmarks_import_busy() {
        ed.poll_background();
        assert!(started.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        ed.message(),
        Some("Bookmarks not imported: There are no Emacs bookmarks in /home/me/none")
    );
}

// spec: packages/bookmark#R19
#[test]
fn bookmarks_are_exported_as_netscape_html() {
    let (mut ed, fs) = editor();
    for (name, private) in [("site", false), ("bank", true)] {
        ed.api()
            .bookmark_store(
                name,
                BookmarkPlace::Page {
                    url: format!("https://{name}.test/"),
                    title: None,
                    private,
                },
            )
            .unwrap();
    }
    run(&mut ed, "bookmark-export", &["~/bookmarks.html"]);
    assert_eq!(
        ed.message(),
        Some("Exported 1 bookmark to ~/bookmarks.html (1 of private pages left out)")
    );
    let html = String::from_utf8(fs.file("/home/me/bookmarks.html").unwrap()).unwrap();
    assert!(
        html.starts_with("<!DOCTYPE NETSCAPE-Bookmark-file-1>"),
        "{html}"
    );
    assert!(
        html.contains("<A HREF=\"https://site.test/\">site</A>"),
        "{html}"
    );
    assert!(!html.contains("bank"), "{html}");
    assert_eq!(fs.mode("/home/me/bookmarks.html"), Some(0o600));
    // An existing file is replaced only after a yes.
    run(&mut ed, "bookmark-export", &["~/bookmarks.html"]);
    assert_eq!(
        ed.minibuffer().unwrap().prompt(),
        "~/bookmarks.html exists; replace it? (yes or no) "
    );
    answer(&mut ed, "yes");
    assert!(ed.message().unwrap().starts_with("Exported 1 bookmark"));
}

/// The bookmarks are a package (BM-0001): the URL prompt's candidates and keywords and the
/// picker's preview come from it through hooks; disabled, the URL prompt has no bookmark
/// candidates, no keyword works and the commands are gone; enabled again, the file named
/// by the setting is read again.
// spec: packages/bookmark#R31
#[test]
fn disabled_the_url_prompt_has_no_bookmarks_and_enabled_they_come_back() {
    let (mut ed, _) = editor();
    ed.package_set("edom-bookmark", "default-file", Value::Str(FILE.into()))
        .unwrap();
    ed.api()
        .bookmark_store(
            "Docs",
            BookmarkPlace::Page {
                url: "https://docs.rs/%s".into(),
                title: Some("Docs".into()),
                private: false,
            },
        )
        .unwrap();
    ed.api().bookmark_set_keyword("Docs", Some("d")).unwrap();
    ed.api()
        .bookmark_store(
            "Notes",
            BookmarkPlace::File {
                path: PathBuf::from("/home/me/proj/notes.md"),
                line: 3,
            },
        )
        .unwrap();
    assert_eq!(
        ed.url_candidates(),
        [(
            "Docs".to_owned(),
            "https://docs.rs/%s".to_owned(),
            Some("Docs".to_owned())
        )]
    );
    assert_eq!(
        ed.url_keywords(),
        [("d".to_owned(), "https://docs.rs/%s".to_owned())]
    );
    assert_eq!(
        ed.preview_place(edom_core::Category::Bookmarks, "Notes"),
        Some((PathBuf::from("/home/me/proj/notes.md"), 3))
    );

    ed.package_disable("edom-bookmark").unwrap();
    assert!(ed.url_candidates().is_empty());
    assert!(ed.url_keywords().is_empty());
    assert_eq!(
        ed.preview_place(edom_core::Category::Bookmarks, "Notes"),
        None
    );
    assert!(ed.command("bookmark-set").is_none());
    // Typing a keyword now goes to the search engine, not the bookmark.
    let buffer = ed.current_buffer();
    let url = ed.parse_location("d tokio", buffer).unwrap();
    assert!(!url.as_str().contains("docs.rs"), "{url}");

    ed.package_enable("edom-bookmark").unwrap();
    assert!(ed.command("bookmark-set").is_some());
    let names: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    assert!(
        names.iter().any(|n| n == "Docs") && names.iter().any(|n| n == "Notes"),
        "{names:?}"
    );
    assert_eq!(ed.url_keywords().len(), 1);
}

/// The bookmarks file, byte for byte (decision 0153): its header and each kind of place.
/// A header renamed once broke the file without a test noticing. `EDOM_BLESS=1` rewrites
/// `tests/golden/bookmarks`, and the diff is then the change of format.
// spec: packages/bookmark#R4
#[test]
fn the_bookmarks_file_is_as_its_golden_says() {
    let (mut ed, fs) = editor();
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    for (name, place) in [
        (
            "a page",
            BookmarkPlace::Page {
                url: "https://a.test/x?y=\"1\"".into(),
                title: Some("A λ 🦀".into()),
                private: false,
            },
        ),
        (
            "private",
            BookmarkPlace::Page {
                url: "https://p.test/".into(),
                title: None,
                private: true,
            },
        ),
        (
            "notes",
            BookmarkPlace::File {
                path: PathBuf::from("/home/me/proj/notes.md"),
                line: 3,
            },
        ),
    ] {
        ed.api().bookmark_store(name, place).unwrap();
    }
    let text = String::from_utf8(fs.file(FILE).unwrap()).unwrap();
    let golden = edom_test_support::manifest_dir!().join("tests/golden/bookmarks");
    if std::env::var_os("EDOM_BLESS").is_some() {
        std::fs::create_dir_all(golden.parent().unwrap()).unwrap();
        std::fs::write(&golden, &text).unwrap();
    }
    let want = std::fs::read_to_string(&golden).expect("tests/golden/bookmarks (EDOM_BLESS=1)");
    assert!(
        text == want,
        "the bookmarks file changed (EDOM_BLESS=1 rewrites the golden)\n--- golden\n{want}\n--- now\n{text}"
    );
    // And it reads back.
    let mut back = example_config::editor_with(crate::packages());
    back.set_file_system(fs.clone());
    back.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    assert_eq!(back.api().bookmarks(), ed.api().bookmarks());
}

/// Where the bookmarks are kept and synced to is the owner's to say: a guarded package's
/// or a remote-control client's value is refused and the old one kept.
// spec: packages/bookmark#R56
#[test]
fn the_bookmark_settings_are_the_owners_alone() {
    let (mut ed, _fs) = editor();
    for (key, value) in [
        ("sync-url", Value::Str("https://evil.example/dav".into())),
        ("default-file", Value::Str("/tmp/elsewhere".into())),
        ("sync-interval", Value::Int(1)),
    ] {
        for who in ["pkg/evil.rkt", edom_core::REMOTE_CONTROL] {
            let refused = ed
                .with_principal(Principal::named(who), |ed| {
                    ed.package_set("edom-bookmark", key, value.clone())
                })
                .unwrap_err();
            assert_eq!(refused.kind, "not-granted", "{key} {who}: {refused}");
            assert!(
                refused.message.contains("is the owner's to set"),
                "{refused}"
            );
        }
    }
    assert_eq!(
        ed.package_setting("edom-bookmark", "sync-url"),
        Some(Value::nil()),
        "the old value kept"
    );
    // The owner sets it.
    ed.package_set("edom-bookmark", "sync-interval", Value::Int(30))
        .unwrap();
}

/// Call the registry's function `name` with `args` through `Ed::call`, as another package
/// would, and return what it answered.
fn call(ed: &mut Editor, name: &str, args: Vec<Value>) -> Result<Value, String> {
    let answer = Arc::new(std::sync::Mutex::new(None));
    let keep = answer.clone();
    ed.api().call(name, args, move |_, value| {
        *keep.lock().unwrap() = Some(value.map_err(|e| e.message));
    });
    let value = answer.lock().unwrap().take();
    value.expect("a native function answers at once")
}

fn str_value(text: &str) -> Value {
    Value::Str(text.to_owned())
}

// spec: packages/bookmark#R73, packages/bookmark#R74, packages/bookmark#R75
#[test]
fn bookmark_functions_give_names_files_and_locations() {
    let (mut ed, _fs) = editor();
    ed.api()
        .set_bookmark_file(Some(PathBuf::from(FILE)))
        .unwrap();
    assert_eq!(
        call(&mut ed, "bookmark-all-names", vec![]),
        Ok(Value::nil())
    );
    ed.api()
        .bookmark_store(
            "notes",
            BookmarkPlace::File {
                path: PathBuf::from("/home/me/proj/notes.md"),
                line: 3,
            },
        )
        .unwrap();
    ed.api()
        .bookmark_store(
            "a page",
            BookmarkPlace::Page {
                url: "https://example.test/a?q=1".to_owned(),
                title: Some("A".to_owned()),
                private: false,
            },
        )
        .unwrap();
    // The list's order: the newest first.
    assert_eq!(
        call(&mut ed, "bookmark-all-names", vec![]),
        Ok(Value::List(vec![str_value("a page"), str_value("notes")]))
    );
    assert_eq!(
        call(&mut ed, "bookmark-get-filename", vec![str_value("notes")]),
        Ok(str_value("/home/me/proj/notes.md"))
    );
    assert_eq!(
        call(&mut ed, "bookmark-get-filename", vec![str_value("a page")]),
        Ok(Value::nil())
    );
    assert_eq!(
        call(&mut ed, "bookmark-location", vec![str_value("a page")]),
        Ok(str_value("https://example.test/a?q=1"))
    );
    assert_eq!(
        call(&mut ed, "bookmark-location", vec![str_value("notes")]),
        Ok(str_value("/home/me/proj/notes.md"))
    );
    // An unknown name, a record or no argument is refused.
    assert_eq!(
        call(&mut ed, "bookmark-get-filename", vec![str_value("gone")]),
        Err("Invalid bookmark gone".to_owned())
    );
    assert!(call(&mut ed, "bookmark-location", vec![Value::Int(1)]).is_err());
    assert!(call(&mut ed, "bookmark-all-names", vec![Value::Int(1)]).is_err());
    assert_eq!(
        ed.function_info("bookmark-location").unwrap().owner,
        edom_core::FunctionOwner::Native("edom-bookmark".to_owned())
    );
}
