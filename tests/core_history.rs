//! Browsing history and the URL prompt (WV-0048): what is recorded and how, the file, the
//! commands, and the candidates `browse-url` offers as you type.
//!
//! The tests of edom's `core/tests/history.rs` that need this package's code, moved here when
//! the packages left the edom repository (decision 0182).

use edom_api::host::Host;
use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use edom_bookmark::prelude::*;
use edom_bookmark::BookmarkPlace;
use edom_core::{Editor, KeyChord, KeyOutcome, KeySeq, MemFs, MemNet, Value};

const DAY: u64 = 86_400;
const START: u64 = 1_800_000_000;

thread_local! {
    /// The editor's clock in these tests: each test runs on a thread of its own.
    static NOW: Cell<u64> = const { Cell::new(START) };
}

fn clock() -> u64 {
    NOW.with(Cell::get)
}

fn advance(seconds: u64) {
    NOW.with(|now| now.set(now.get() + seconds));
}

fn keys(ed: &mut Editor, keys: &str) -> KeyOutcome {
    let keys: KeySeq = keys.parse().expect("key syntax");
    let mut outcome = KeyOutcome::Pending;
    for chord in keys.chords() {
        outcome = ed.handle_key(*chord);
    }
    outcome
}

fn type_str(ed: &mut Editor, text: &str) {
    for c in text.chars() {
        ed.handle_key(KeyChord::char(c));
    }
}

fn run(ed: &mut Editor, command: &str, args: Vec<Value>) -> KeyOutcome {
    ed.menu_command(command, None, args)
}

/// An editor whose host shows web pages, over an in-memory file system, with its own clock.
fn editor() -> (Editor, Arc<MemFs>) {
    NOW.with(|now| now.set(START));
    let fs = Arc::new(MemFs::new());
    fs.set_home_dir("/home/me");
    fs.set_current_dir("/home/me");
    let mut ed = Editor::new();
    // The URL prompt's bookmark candidates and keywords are the bookmarks package's.
    ed.register_package(edom_api::host::native(edom_bookmark::package()));
    ed.set_file_system(fs.clone());
    ed.set_fetcher(Arc::new(MemNet::new()));
    ed.set_web_host(true);
    ed.set_clock(clock);
    // An engine an init file sets (edom's default is DuckDuckGo).
    ed.set_search_engine("https://www.startpage.com/search?q=%s")
        .unwrap();
    (ed, fs)
}

fn wait_settled(ed: &mut Editor) {
    let start = Instant::now();
    loop {
        ed.poll_background();
        if ed.url_prompt_settled() {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the URL prompt did not settle"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The candidates of the open prompt: text and annotation.
fn shown(ed: &Editor) -> Vec<(String, String)> {
    let minibuffer = ed.minibuffer().expect("a prompt");
    (0..minibuffer.matches().len())
        .filter_map(|i| minibuffer.matched(i))
        .map(|c| (c.text.clone(), c.annotation.clone().unwrap_or_default()))
        .collect()
}

fn texts(ed: &Editor) -> Vec<String> {
    shown(ed).into_iter().map(|(text, _)| text).collect()
}

/// Open browse-url's prompt from a buffer that is not a page, with nothing in it.
fn url_prompt(ed: &mut Editor) {
    let scratch = ed.create_buffer("*scratch-test*");
    ed.switch_to_buffer(scratch).unwrap();
    assert!(matches!(
        run(ed, "browse-url", Vec::new()),
        KeyOutcome::Ran { .. }
    ));
    wait_settled(ed);
}

// ----- the URL prompt -------------------------------------------------------------------------

// spec: web/browser#R89
#[test]
fn the_typed_candidate_says_what_it_is() {
    let (mut ed, fs) = editor();
    fs.add_file("/home/me/page.html", "<p>hi</p>");
    ed.api()
        .bookmark_store(
            "Docs",
            BookmarkPlace::Page {
                url: "https://docs.rs/%s".into(),
                title: None,
                private: false,
            },
        )
        .unwrap();
    ed.api().bookmark_set_keyword("Docs", Some("d")).unwrap();
    url_prompt(&mut ed);
    for (input, note) in [
        ("example.org", "go to https://example.org/"),
        ("https://a.test/x", "go to https://a.test/x"),
        ("d tokio", "bookmark keyword d: https://docs.rs/tokio"),
        ("~/page.html", "file /home/me/page.html"),
    ] {
        keys(&mut ed, "C-a C-k");
        type_str(&mut ed, input);
        wait_settled(&mut ed);
        assert_eq!(
            shown(&ed)[0],
            (input.to_owned(), note.to_owned()),
            "{input}"
        );
    }
    // A file named relative to the directory, which only the matching thread looks for.
    keys(&mut ed, "C-a C-k");
    type_str(&mut ed, "page.html");
    wait_settled(&mut ed);
    assert_eq!(shown(&ed)[0].1, "file /home/me/page.html");
}

// spec: web/browser#R90, web/browser#R92
#[test]
fn frequent_and_recent_pages_rank_first_and_bookmarks_a_little_higher() {
    let (mut ed, _) = editor();
    ed.history_record("https://once.example.test/", None);
    for _ in 0..5 {
        ed.history_record("https://often.example.test/", None);
    }
    advance(90 * DAY);
    ed.history_record("https://lately.example.test/", None);
    ed.history_record("https://lately.example.test/", None);
    ed.api()
        .bookmark_store(
            "Marked",
            BookmarkPlace::Page {
                url: "https://marked.example.test/".into(),
                title: None,
                private: false,
            },
        )
        .unwrap();
    url_prompt(&mut ed);
    type_str(&mut ed, "example");
    wait_settled(&mut ed);
    assert_eq!(
        texts(&ed),
        [
            "example",
            // Two visits now: 10 ln 3, about 11.
            "https://lately.example.test/",
            // Never visited, but a bookmark: 8.
            "https://marked.example.test/",
            // Five visits 90 days ago: 10 ln 6 / 8, about 2.2.
            "https://often.example.test/",
            "https://once.example.test/",
        ]
    );
    assert_eq!(shown(&ed)[2].1, "Marked  bookmark");
}
