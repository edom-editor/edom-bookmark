//! The bookmark sync with floccus's WebDAV file (WV-0055), against a WebDAV server of the
//! test's own on 127.0.0.1 that behaves as hacdias/webdav does for plain files: `GET` with
//! `Last-Modified`, `PUT` (201 or 204), `DELETE` (204), 404 for what is not there, basic
//! auth. Files are in memory ([`MemFs`]); secrets in [`MemSecrets`]: nothing reaches the
//! owner's Keychain or Application Support.

use edom_api::host::Host;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use edom_bookmark::prelude::*;
use edom_bookmark::{http_date, BookmarkPlace, BOOKMARK_SYNC_STATE_FILE};
use edom_core::{Editor, KeyChord, MemFs, MemSecrets, NamedKey, Secrets, Value};

const BOOKMARKS: &str = "/home/me/.edom-data/bookmarks";
const PASSWORD: &str = "s3cret-pw";

#[derive(Default)]
struct Dav {
    files: HashMap<String, (Vec<u8>, SystemTime)>,
    log: Vec<String>,
    /// `user:password` the server wants, if any.
    auth: Option<String>,
    /// How long a GET of the bookmark file waits.
    slow: Duration,
}

struct Server {
    base: String,
    dav: Arc<Mutex<Dav>>,
}

impl Server {
    fn url(&self) -> String {
        format!("{}/dav/bookmarks.xbel", self.base)
    }

    fn put(&self, path: &str, body: &str) {
        self.dav.lock().unwrap().files.insert(
            path.to_owned(),
            (body.as_bytes().to_vec(), SystemTime::now()),
        );
    }

    fn put_at(&self, path: &str, body: &str, at: SystemTime) {
        self.dav
            .lock()
            .unwrap()
            .files
            .insert(path.to_owned(), (body.as_bytes().to_vec(), at));
    }

    fn file(&self, path: &str) -> Option<String> {
        self.dav
            .lock()
            .unwrap()
            .files
            .get(path)
            .map(|(b, _)| String::from_utf8_lossy(b).into_owned())
    }

    fn xbel(&self) -> String {
        self.file("/dav/bookmarks.xbel").unwrap_or_default()
    }

    fn log(&self) -> Vec<String> {
        self.dav.lock().unwrap().log.clone()
    }
}

fn respond(mut stream: TcpStream, dav: &Mutex<Dav>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let mut length = 0usize;
    let mut authorization = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) <= 2 {
            break;
        }
        let (name, value) = header.split_once(':').unwrap_or_default();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "authorization" => authorization = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    let mut body = vec![0u8; length];
    let _ = reader.read_exact(&mut body);
    let (wanted, slow) = {
        let mut dav = dav.lock().unwrap();
        dav.log.push(format!("{method} {path}"));
        (dav.auth.clone(), dav.slow)
    };
    if method == "GET" && path.ends_with(".xbel") && !slow.is_zero() {
        std::thread::sleep(slow);
    }
    let authorized = wanted.is_none_or(|pair| {
        use base64::Engine as _;
        authorization
            == Some(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair)
            ))
    });
    let (status, headers, out): (&str, String, Vec<u8>) = if !authorized {
        (
            "401 Unauthorized",
            "WWW-Authenticate: Basic realm=\"dav\"\r\n".into(),
            vec![],
        )
    } else {
        let mut dav = dav.lock().unwrap();
        match method.as_str() {
            "GET" => match dav.files.get(&path) {
                Some((bytes, at)) => (
                    "200 OK",
                    format!(
                        "Last-Modified: {}\r\nETag: \"{}\"\r\n",
                        http_date(*at),
                        bytes.len()
                    ),
                    bytes.clone(),
                ),
                None => ("404 Not Found", String::new(), b"404 not found".to_vec()),
            },
            "PUT" => {
                let new = dav.files.insert(path, (body, SystemTime::now())).is_none();
                (
                    if new { "201 Created" } else { "204 No Content" },
                    String::new(),
                    vec![],
                )
            }
            "DELETE" => match dav.files.remove(&path) {
                Some(_) => ("204 No Content", String::new(), vec![]),
                None => ("404 Not Found", String::new(), vec![]),
            },
            _ => ("405 Method Not Allowed", String::new(), vec![]),
        }
    };
    let head = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        out.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&out);
}

fn serve() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let dav = Arc::new(Mutex::new(Dav::default()));
    let shared = dav.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let dav = shared.clone();
            std::thread::spawn(move || respond(stream, &dav));
        }
    });
    Server { base, dav }
}

fn editor() -> (Editor, Arc<MemFs>, Arc<MemSecrets>) {
    let fs = Arc::new(MemFs::new());
    fs.set_home_dir("/home/me");
    let mut ed = Editor::new();
    ed.register_package(edom_api::host::native(edom_bookmark::package()));
    ed.set_file_system(fs.clone());
    ed.api().set_bookmark_file(Some(BOOKMARKS.into())).unwrap();
    let secrets = Arc::new(MemSecrets::new());
    ed.set_secrets(secrets.clone());
    // Syncs in these tests are started by hand unless a test says otherwise.
    ed.api()
        .set_bookmark_sync_debounce(Duration::from_secs(3600));
    (ed, fs, secrets)
}

fn page(ed: &mut Editor, name: &str, url: &str) {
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

/// The sync's settings, as `(setopt bookmarks/sync-... ...)` sets them: the URL, user,
/// file, folder, minutes and "encrypted", the empty and missing ones unset. The URL is set
/// last, so that the sync starts once, with all of them.
fn set_sync(ed: &mut Editor, args: &[&str]) -> Result<(), edom_core::WireError> {
    ed.package_set("edom-bookmark", "sync-url", Value::nil())?;
    let keys = ["sync-user", "sync-file", "sync-folder", "sync-interval"];
    for (i, key) in keys.into_iter().enumerate() {
        let value = match args.get(i + 1) {
            Some(text) if !text.is_empty() => Value::Str((*text).to_owned()),
            _ => Value::nil(),
        };
        ed.package_set("edom-bookmark", key, value)?;
    }
    let encrypted = args.get(5) == Some(&"encrypted");
    ed.package_set("edom-bookmark", "sync-encrypted", Value::Bool(encrypted))?;
    let url = match args.first() {
        Some(url) if !url.is_empty() => Value::Str((*url).to_owned()),
        _ => Value::nil(),
    };
    ed.package_set("edom-bookmark", "sync-url", url)
}

fn configure(ed: &mut Editor, args: &[&str]) {
    set_sync(ed, args).unwrap();
    assert!(ed.api().bookmark_sync().is_some(), "{}", ed.message_log());
}

/// Poll until no sync is running and one has been, or fail after a while.
fn settle(ed: &mut Editor) {
    let start = Instant::now();
    let mut seen = false;
    loop {
        ed.poll_background();
        seen |= ed.api().bookmark_sync_running();
        if seen && !ed.api().bookmark_sync_running() {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "no sync finished: {}",
            ed.message_log()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn sync_now(ed: &mut Editor) {
    ed.run_command_with_args("bookmark-sync", None, vec![]);
    settle(ed);
}

fn urls(ed: &Editor) -> Vec<String> {
    let mut urls: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .filter_map(|b| match &b.place {
            BookmarkPlace::Page { url, .. } => Some(url.clone()),
            BookmarkPlace::File { .. } => None,
        })
        .collect();
    urls.sort();
    urls
}

fn names(ed: &Editor) -> Vec<String> {
    let mut names: Vec<String> = ed
        .view()
        .bookmarks()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    names.sort();
    names
}

const FLOCCUS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xbel PUBLIC "+//IDN python.org//DTD XML Bookmark Exchange Language 1.0//EN//XML" "http://pyxml.sourceforge.net/topics/dtds/xbel.dtd">
<xbel version="1.0">
<!--- highestId :6: for Floccus bookmark sync browser extension -->
<bookmark href="https://phone.test/" id="1">
  <title>From the phone</title>
</bookmark>
<folder id="2">
  <title>Reading</title>
  <bookmark href="https://article.test/a" id="3">
    <title>An article</title>
  </bookmark>
  <bookmark href="javascript:alert(document.title)" id="4">
    <title>A bookmarklet</title>
  </bookmark>
  <folder id="5">
    <title>Empty</title>
  </folder>
</folder>
</xbel>"#;

// spec: packages/bookmark#R25, packages/bookmark#R26
#[test]
fn the_first_sync_goes_both_ways_and_keeps_the_folders() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, fs, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    ed.api()
        .bookmark_store(
            "notes",
            BookmarkPlace::File {
                path: "/home/me/notes.md".into(),
                line: 3,
            },
        )
        .unwrap();
    // A private page's bookmark stays here.
    ed.api()
        .bookmark_store(
            "Secret",
            BookmarkPlace::Page {
                url: "https://private.test/".to_owned(),
                title: None,
                private: true,
            },
        )
        .unwrap();
    configure(&mut ed, &[&server.url()]);
    // The first sync starts by itself.
    settle(&mut ed);
    assert_eq!(
        urls(&ed),
        [
            "https://article.test/a",
            "https://mine.test/",
            "https://phone.test/",
            "https://private.test/"
        ]
    );
    assert!(names(&ed).contains(&"From the phone".to_owned()));
    let xbel = server.xbel();
    assert!(xbel.contains("https://mine.test/"), "{xbel}");
    assert!(!xbel.contains("notes.md"), "{xbel}");
    assert!(!xbel.contains("private.test"), "{xbel}");
    // Folders, the bookmarklet and the empty folder are where they were.
    assert!(xbel.contains("<title>Reading</title>"), "{xbel}");
    assert!(xbel.contains("<title>Empty</title>"), "{xbel}");
    assert!(xbel.contains("javascript:alert(document.title)"), "{xbel}");
    assert!(xbel.contains("<!--- highestId :"), "{xbel}");
    assert!(xbel.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    // The lock was taken and given back.
    let log = server.log();
    assert!(
        log.contains(&"PUT /dav/bookmarks.xbel.lock".to_owned()),
        "{log:?}"
    );
    assert!(
        log.contains(&"DELETE /dav/bookmarks.xbel.lock".to_owned()),
        "{log:?}"
    );
    assert!(server.file("/dav/bookmarks.xbel.lock").is_none());
    // The base is beside the bookmark file, the owner's only.
    let state = Path::new(BOOKMARKS).with_file_name(BOOKMARK_SYNC_STATE_FILE);
    assert_eq!(fs.mode(&state), Some(0o600));
    assert!(
        ed.message_log().contains("not a web address"),
        "{}",
        ed.message_log()
    );

    // Nothing changed: one GET, no lock, nothing written.
    let before = server.log().len();
    sync_now(&mut ed);
    assert_eq!(
        server.log()[before..],
        ["GET /dav/bookmarks.xbel".to_owned()]
    );
    assert!(ed.message().unwrap_or_default().contains("in sync"));
}

// spec: packages/bookmark#R25
#[test]
fn adds_deletes_and_edits_on_either_side_carry_over() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, _, _) = editor();
    page(&mut ed, "Kept", "https://kept.test/");
    page(&mut ed, "Gone here", "https://gone-here.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);

    // Here: a new one, one deleted, one renamed.
    page(&mut ed, "New here", "https://new-here.test/");
    ed.api().bookmark_delete("Gone here").unwrap();
    ed.api()
        .bookmark_rename("Kept", "Kept and renamed")
        .unwrap();
    // There: the phone's retitled, the article deleted, one added.
    let xbel = server
        .xbel()
        .replace("<title>From the phone</title>", "<title>Retitled on the phone</title>")
        .replace(
            "<bookmark href=\"https://article.test/a\" id=\"3\">\n    <title>An article</title>\n  </bookmark>\n",
            "",
        )
        .replace(
            "</xbel>",
            "<bookmark href=\"https://new-there.test/\" id=\"40\"><title>New there</title></bookmark>\n</xbel>",
        );
    assert!(!xbel.contains("article.test"), "{xbel}");
    server.put("/dav/bookmarks.xbel", &xbel);
    sync_now(&mut ed);

    assert_eq!(
        names(&ed),
        [
            "Kept and renamed",
            "New here",
            "New there",
            "Retitled on the phone"
        ]
    );
    let xbel = server.xbel();
    assert!(xbel.contains("<title>Kept and renamed</title>"), "{xbel}");
    assert!(xbel.contains("https://new-here.test/"), "{xbel}");
    assert!(!xbel.contains("gone-here.test"), "{xbel}");
    assert!(!xbel.contains("article.test"), "{xbel}");
    // New ids are above the highest.
    assert!(xbel.contains("id=\"41\""), "{xbel}");
    assert!(xbel.contains("<title>Reading</title>"), "{xbel}");
}

// spec: packages/bookmark#R25
#[test]
fn edited_on_both_sides_the_servers_is_kept_and_messages_says_so() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, _, _) = editor();
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    ed.api()
        .bookmark_rename("From the phone", "Renamed here")
        .unwrap();
    server.put(
        "/dav/bookmarks.xbel",
        &server
            .xbel()
            .replace("https://phone.test/", "https://phone.test/moved"),
    );
    sync_now(&mut ed);
    let b = ed
        .view()
        .bookmark("From the phone")
        .cloned()
        .expect("the server's name");
    assert!(
        matches!(&b.place, BookmarkPlace::Page { url, .. } if url == "https://phone.test/moved")
    );
    assert!(ed.api().bookmark("Renamed here").is_none());
    let log = ed.message_log();
    assert!(log.contains("changed here and on the server"), "{log}");
    assert!(log.contains("Renamed here"), "{log}");
}

// spec: packages/bookmark#R25
#[test]
fn new_bookmarks_go_to_the_folder_named_and_folders_are_never_deleted() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, _, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url(), "", "", "edom", "15"]);
    settle(&mut ed);
    let xbel = server.xbel();
    let folder = xbel
        .find("<title>edom</title>")
        .expect("the folder is made");
    assert!(xbel[folder..].contains("https://mine.test/"), "{xbel}");
    // Deleting everything here deletes bookmarks there, never a folder.
    for name in names(&ed) {
        ed.api().bookmark_delete(&name).unwrap();
    }
    sync_now(&mut ed);
    let xbel = server.xbel();
    for title in ["Reading", "Empty", "edom"] {
        assert!(xbel.contains(&format!("<title>{title}</title>")), "{xbel}");
    }
    assert!(!xbel.contains("https://"), "{xbel}");
    assert!(xbel.contains("javascript:"), "{xbel}");
}

/// floccus's own encrypted file, made by WebCrypto (see crypt.rs): passphrase
/// "pass phrase ü", one bookmark to https://example.org/ titled "Ex ämple".
const ENCRYPTED: &str = r#"{"ciphertext":"AQgPFh0kKzI5QEdOVVxjavIeEK2raVSdLf1sRuiN77KzeS+trbIt8qVym7+4ADTRXqdNppwEObnRIZoRapK9kIjpYKjy8ziXM272ln9iWy+2EQUE7sbVp0jjmWTr82meeWnwqb0c9bLZZ6XDRBNCrQI9ptUVk7J6tlF17KLrtR6kCeQzdVLbeMcgQLwljC+00ax3pk8BNK5O/ILLdepMKb6sYcDkNzGL0CUG7zQiDSIMwEyMqxxYkw==","salt":"05121f2c394653606d7a8794a1aebbc8d5e2effc091623303d4a5764717e8b98a5b2bfccd9e6f3000d1a2734414e5b6875828f9ca9b6c3d0ddeaf704111e2b38"}"#;

// spec: packages/bookmark#R23
#[test]
fn an_encrypted_file_is_read_and_written_encrypted() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", ENCRYPTED);
    // Without the passphrase it is said, and nothing is changed.
    let (mut ed, _, secrets) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(
        ed.message_log().contains("it is encrypted"),
        "{}",
        ed.message_log()
    );
    assert_eq!(server.xbel(), ENCRYPTED);

    configure(&mut ed, &[&server.url(), "", "", "", "", "encrypted"]);
    settle(&mut ed);
    assert!(
        ed.message_log().contains("no passphrase"),
        "{}",
        ed.message_log()
    );
    let account = ed.api().bookmark_sync().unwrap().passphrase_account();
    secrets.write(&account, "pass phrase \u{fc}").unwrap();
    sync_now(&mut ed);
    assert!(
        ed.api().bookmark("Ex \u{e4}mple").is_some(),
        "{}",
        ed.message_log()
    );
    let body = server.xbel();
    let json: serde_json::Value = serde_json::from_str(&body).expect(&body);
    assert_eq!(json["salt"].as_str().unwrap().len(), 128);
    assert!(!body.contains("mine.test"));

    // Another edom with the passphrase reads what this one wrote.
    let (mut other, _, other_secrets) = editor();
    configure(&mut other, &[&server.url(), "", "", "", "", "encrypted"]);
    other_secrets.write(&account, "pass phrase \u{fc}").unwrap();
    // Its first sync ran without the passphrase; this one has it.
    settle(&mut other);
    sync_now(&mut other);
    assert_eq!(urls(&other), ["https://example.org/", "https://mine.test/"]);
}

// spec: packages/bookmark#R22
#[test]
fn another_devices_lock_is_waited_for_and_an_old_one_taken_over() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    server.put(
        "/dav/bookmarks.xbel.lock",
        "<html><body>I am a lock file</body></html>",
    );
    let (mut ed, _, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    sync_now(&mut ed);
    assert!(
        ed.message().unwrap_or_default().contains("Another device"),
        "{}",
        ed.message_log()
    );
    assert_eq!(server.xbel(), FLOCCUS);
    assert!(server.file("/dav/bookmarks.xbel.lock").is_some());
    assert!(ed.api().bookmark("From the phone").is_none());

    // A lock older than 15 minutes was left behind.
    server.put_at(
        "/dav/bookmarks.xbel.lock",
        "<html><body>I am a lock file</body></html>",
        SystemTime::now() - Duration::from_secs(16 * 60),
    );
    sync_now(&mut ed);
    assert!(
        ed.api().bookmark("From the phone").is_some(),
        "{}",
        ed.message_log()
    );
    assert!(server.xbel().contains("https://mine.test/"));
    assert!(server.file("/dav/bookmarks.xbel.lock").is_none());
}

// spec: packages/bookmark#R24, packages/bookmark#R51
#[test]
fn hostile_files_are_refused_and_change_nothing() {
    let server = serve();
    let laughs = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xbel [<!ENTITY a "aaaaaaaaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;">]>
<xbel version="1.0"><bookmark href="https://x.test/" id="1"><title>&b;</title></bookmark></xbel>"#;
    server.put("/dav/bookmarks.xbel", laughs);
    let (mut ed, _, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(ed.message_log().contains("refused"), "{}", ed.message_log());
    assert_eq!(server.xbel(), laughs);
    assert_eq!(urls(&ed), ["https://mine.test/"]);
    assert!(server.file("/dav/bookmarks.xbel.lock").is_none());

    // Addresses that are not the web's are not shown.
    server.put(
        "/dav/bookmarks.xbel",
        r#"<?xml version="1.0" encoding="UTF-8"?><xbel version="1.0">
<bookmark href="javascript:alert(1)" id="1"><title>js</title></bookmark>
<bookmark href="file:///etc/passwd" id="2"><title>file</title></bookmark>
<bookmark href="data:text/html,hi" id="3"><title>data</title></bookmark>
<bookmark href="https://fine.test/" id="4"><title>fine</title></bookmark></xbel>"#,
    );
    sync_now(&mut ed);
    assert_eq!(urls(&ed), ["https://fine.test/", "https://mine.test/"]);
    for kept in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
    ] {
        assert!(server.xbel().contains(kept), "{}", server.xbel());
    }
}

// spec: packages/bookmark#R20
#[test]
fn only_https_is_taken() {
    let (mut ed, _, _) = editor();
    let error = set_sync(&mut ed, &["http://dav.example/bookmarks.xbel"]).unwrap_err();
    assert!(error.message.contains("https:"), "{error:?}");
    assert!(ed.api().bookmark_sync().is_none());
    // Refused, the setting keeps its old value.
    assert_eq!(
        ed.package_setting("edom-bookmark", "sync-url"),
        Some(Value::nil())
    );
    assert!(set_sync(&mut ed, &["ftp://dav.example/b.xbel"]).is_err());
    assert!(ed.api().bookmark_sync().is_none());
    configure(&mut ed, &["https://dav.example:8892/bookmarks.xbel", "me"]);
    set_sync(&mut ed, &["off"]).unwrap();
    assert!(ed.api().bookmark_sync().is_none());
}

// spec: packages/bookmark#R28
#[test]
fn the_password_is_asked_once_kept_as_a_secret_and_never_said() {
    let server = serve();
    server.dav.lock().unwrap().auth = Some(format!("me:{PASSWORD}"));
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, _, secrets) = editor();
    configure(&mut ed, &[&server.url(), "me"]);
    settle(&mut ed);
    assert!(
        ed.message_log().contains("bookmark-sync-set-password"),
        "{}",
        ed.message_log()
    );
    ed.run_command_with_args("bookmark-sync-set-password", None, vec![]);
    assert!(ed.minibuffer().is_some());
    let input = ed.minibuffer().unwrap().buffer();
    for c in PASSWORD.chars() {
        ed.handle_key(KeyChord::char(c));
    }
    assert!(ed.buffer(input).unwrap().is_concealed());
    ed.handle_key(KeyChord::named(NamedKey::Return));
    assert!(ed.minibuffer().is_none());
    // Keeping it starts a sync.
    settle(&mut ed);
    assert_eq!(secrets.accounts().len(), 1);
    assert!(
        ed.api().bookmark("From the phone").is_some(),
        "{}",
        ed.message_log()
    );
    // Not in *Messages*, the input or the transaction log.
    assert!(!ed.message_log().contains(PASSWORD));
    assert!(!ed.buffer(input).unwrap().text().contains(PASSWORD));
    assert!(!ed.buffer(input).unwrap().is_concealed());
    let logged = format!("{:?}", ed.log());
    assert!(
        !logged.contains(PASSWORD) && !logged.contains("s3cret"),
        "{logged}"
    );
    // A wrong one is told as such.
    secrets
        .write(
            &ed.api().bookmark_sync().unwrap().password_account(),
            "wrong",
        )
        .unwrap();
    sync_now(&mut ed);
    assert!(
        ed.message_log()
            .contains("refused the user name or password"),
        "{}",
        ed.message_log()
    );
}

// spec: packages/bookmark#P1, packages/bookmark#R21
#[test]
fn nothing_waits_on_the_input_thread_and_a_change_syncs_soon() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    server.dav.lock().unwrap().slow = Duration::from_millis(600);
    let (mut ed, _, _) = editor();
    ed.api()
        .set_bookmark_sync_debounce(Duration::from_millis(100));
    configure(&mut ed, &[&server.url()]);
    // While the server takes its time, keys and polls return at once.
    let start = Instant::now();
    while !ed.api().bookmark_sync_running() {
        ed.poll_background();
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut longest = Duration::ZERO;
    for _ in 0..20 {
        let t = Instant::now();
        ed.handle_key(KeyChord::char('x'));
        ed.poll_background();
        longest = longest.max(t.elapsed());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ed.api().bookmark_sync_running());
    edom_test_support::timing_assert!(longest < Duration::from_millis(100), "{longest:?}");
    settle(&mut ed);
    assert!(ed.api().bookmark("From the phone").is_some());
    // A change here is synced a moment later, without asking.
    server.dav.lock().unwrap().slow = Duration::ZERO;
    page(&mut ed, "Later", "https://later.test/");
    let start = Instant::now();
    while !server.xbel().contains("later.test") {
        ed.poll_background();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{}",
            ed.message_log()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The cost of a sync of 2,000 bookmarks on each side (recorded in docs/design/measurements.md):
/// `cargo test --release -p edom-bookmark --test all -- --ignored --nocapture bookmark_sync::`.
#[test]
#[ignore = "a measurement"]
fn measure_a_sync_of_two_thousand_bookmarks() {
    for encrypted in [false, true] {
        let server = serve();
        let mut xbel = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xbel version=\"1.0\">\n<folder id=\"1\"><title>F</title>\n",
        );
        for i in 0..2000 {
            xbel.push_str(&format!(
                "<bookmark href=\"https://there{i}.test/page\" id=\"{}\"><title>There {i}</title></bookmark>\n",
                i + 2
            ));
        }
        xbel.push_str("</folder></xbel>");
        let (mut ed, _, secrets) = editor();
        for i in 0..2000 {
            page(
                &mut ed,
                &format!("Here {i}"),
                &format!("https://here{i}.test/page"),
            );
        }
        let mut args = vec![
            server.url(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ];
        if encrypted {
            args.push("encrypted".to_owned());
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        // The server's file first, encrypted by a first edom if asked.
        if encrypted {
            let (mut seed, _, seed_secrets) = editor();
            page(&mut seed, "Seed", "https://seed.test/");
            configure(&mut seed, &argv);
            let account = seed.api().bookmark_sync().unwrap().passphrase_account();
            seed_secrets.write(&account, "pass").unwrap();
            secrets.write(&account, "pass").unwrap();
            server.put("/dav/bookmarks.xbel", &xbel);
            settle(&mut seed);
            sync_now(&mut seed);
        } else {
            server.put("/dav/bookmarks.xbel", &xbel);
        }
        let start = Instant::now();
        configure(&mut ed, &argv);
        settle(&mut ed);
        let first = start.elapsed();
        assert!(ed.api().bookmarks().len() >= 4000, "{}", ed.message_log());
        let (snapshot, apply) = ed.api().bookmark_sync_editor_costs();
        let start = Instant::now();
        sync_now(&mut ed);
        let unchanged = start.elapsed();
        page(&mut ed, "One more", "https://one-more.test/");
        let start = Instant::now();
        sync_now(&mut ed);
        let one = start.elapsed();
        let (snapshot1, apply1) = ed.api().bookmark_sync_editor_costs();
        println!(
            "encrypted {encrypted}: first sync (2000 + 2000) {first:?} (editor thread: copy \
             {snapshot:?}, apply {apply:?}); unchanged {unchanged:?}; one added {one:?} \
             (editor thread: copy {snapshot1:?}, apply {apply1:?}); file {} bytes",
            server.xbel().len()
        );
    }
}

/// The sync's configuration is the package's settings, so disabling the bookmarks package
/// and enabling it again keeps it, with no `reload-init` (BM-0002).
// spec: packages/bookmark#R30
#[test]
fn the_sync_is_kept_across_disabling_and_enabling_the_package() {
    let (mut ed, _, _) = editor();
    configure(
        &mut ed,
        &[
            "https://dav.example/dav/",
            "me",
            "",
            "edom/new",
            "5",
            "encrypted",
        ],
    );
    let before = ed.api().bookmark_sync().cloned().unwrap();
    assert_eq!(before.user.as_deref(), Some("me"));
    assert_eq!(before.folder, ["edom", "new"]);
    assert_eq!(before.interval, Duration::from_secs(300));
    assert!(before.encrypted);
    assert_eq!(
        ed.setting::<String>("edom-bookmark-sync-url").as_deref(),
        Some("https://dav.example/dav/")
    );
    assert_eq!(ed.setting::<i64>("edom-bookmark-sync-interval"), Some(5));
    assert_eq!(
        ed.setting::<bool>("edom-bookmark-sync-encrypted"),
        Some(true)
    );
    ed.package_disable("edom-bookmark").unwrap();
    assert!(ed.command("bookmark-sync").is_none());
    ed.package_enable("edom-bookmark").unwrap();
    assert_eq!(ed.api().bookmark_sync(), Some(&before));

    // Turned off, it stays off.
    ed.package_set("edom-bookmark", "sync-url", Value::nil())
        .unwrap();
    assert!(ed.api().bookmark_sync().is_none());
    ed.package_disable("edom-bookmark").unwrap();
    ed.package_enable("edom-bookmark").unwrap();
    assert!(ed.api().bookmark_sync().is_none());

    // A refused value changes nothing that was kept.
    configure(&mut ed, &["https://dav.example:8892/bookmarks.xbel"]);
    let running = ed.api().bookmark_sync().cloned();
    for (key, value) in [
        ("sync-url", Value::Str("http://dav.example/b".into())),
        ("sync-file", Value::Str("/abs.xbel".into())),
        ("sync-interval", Value::Int(0)),
        ("sync-interval", Value::Str("often".into())),
        ("sync-encrypted", Value::Str("maybe".into())),
    ] {
        assert!(
            ed.package_set("edom-bookmark", key, value).is_err(),
            "{key}"
        );
    }
    assert_eq!(ed.api().bookmark_sync().cloned(), running);
    assert_eq!(
        ed.setting::<String>("edom-bookmark-sync-url").as_deref(),
        Some("https://dav.example:8892/bookmarks.xbel")
    );
    assert_eq!(ed.setting::<i64>("edom-bookmark-sync-interval"), Some(15));
    assert!(ed.command("set-bookmark-sync").is_none());
}

/// The sync's settings are checked by their kinds before the sync sees them: an integer is
/// not a string setting's, and nil turns the sync off.
// spec: packages/bookmark#R32
#[test]
fn the_sync_settings_are_checked_by_their_kinds_first() {
    let (mut ed, _, _) = editor();
    configure(&mut ed, &["https://dav.example:8892/bookmarks.xbel"]);
    let running = ed.api().bookmark_sync().cloned();
    assert!(running.is_some());
    for key in ["sync-url", "sync-user", "sync-file", "sync-folder"] {
        assert!(
            ed.package_set("edom-bookmark", key, Value::Int(3)).is_err(),
            "{key}"
        );
    }
    assert_eq!(ed.api().bookmark_sync().cloned(), running);
    ed.package_set("edom-bookmark", "sync-url", Value::nil())
        .unwrap();
    assert!(ed.api().bookmark_sync().is_none());
}

/// Poll until `done` says so, or fail after a while.
fn wait_for(ed: &mut Editor, what: &str, mut done: impl FnMut(&mut Editor) -> bool) {
    let start = Instant::now();
    while !done(ed) {
        ed.poll_background();
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{what}: {}",
            ed.message_log()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A bookmark file that was not read is never synced as an empty list: no exchange with
/// the server at all, and `bookmark-sync` says why.
// spec: packages/bookmark#R45
#[test]
fn a_bookmark_file_that_was_not_read_is_not_synced() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, fs, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(server.xbel().contains("mine.test"));
    // The file becomes unreadable (written by a newer edom), and the package is enabled
    // again, as at the next start.
    fs.add_file(BOOKMARKS, "(edom-bookmarks (version 99))");
    ed.package_disable("edom-bookmark").unwrap();
    let before = server.log().len();
    ed.package_enable("edom-bookmark").unwrap();
    assert!(ed.api().bookmarks().is_empty());
    wait_for(&mut ed, "the sync says it does not run", |ed| {
        ed.message_log()
            .contains("not read, so they are not synced")
    });
    let outcome = ed.run_command_with_args("bookmark-sync", None, vec![]);
    let message = match outcome {
        edom_core::KeyOutcome::Failed { error, .. } => error.message,
        other => panic!("expected a failure, got {other:?}"),
    };
    assert_eq!(
        message,
        format!("The bookmarks in {BOOKMARKS} were not read, so they are not synced")
    );
    for _ in 0..20 {
        ed.poll_background();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.log().len(), before, "{:?}", server.log());
    let xbel = server.xbel();
    assert!(
        xbel.contains("mine.test") && xbel.contains("phone.test"),
        "{xbel}"
    );
    assert_eq!(
        fs.file(BOOKMARKS).unwrap(),
        b"(edom-bookmarks (version 99))".to_vec()
    );
}

/// Another bookmark file has another base: the one beside it, not the old file's.
// spec: packages/bookmark#R46
#[test]
fn another_bookmark_file_is_not_merged_against_the_old_files_base() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, _, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(ed.api().bookmark("From the phone").is_some());
    // A new, empty file elsewhere: with the old base it would read as every synced
    // bookmark deleted here.
    ed.api()
        .set_bookmark_file(Some("/home/me/elsewhere/bookmarks".into()))
        .unwrap();
    assert!(ed.api().bookmarks().is_empty());
    sync_now(&mut ed);
    let xbel = server.xbel();
    assert!(
        xbel.contains("mine.test") && xbel.contains("phone.test"),
        "{xbel}"
    );
    assert!(
        ed.api().bookmark("From the phone").is_some(),
        "{}",
        ed.message_log()
    );
    assert!(ed.api().bookmark("Mine").is_some());
}

/// What a job of a configuration replaced meanwhile brings is dropped unapplied.
// spec: packages/bookmark#R47
#[test]
fn a_replaced_configurations_outcome_is_not_applied() {
    let old = serve();
    old.put("/dav/bookmarks.xbel", FLOCCUS);
    old.dav.lock().unwrap().slow = Duration::from_millis(600);
    let new = serve();
    new.put(
        "/dav/bookmarks.xbel",
        r#"<?xml version="1.0" encoding="UTF-8"?><xbel version="1.0">
<bookmark href="https://two.test/" id="1"><title>Two</title></bookmark></xbel>"#,
    );
    let (mut ed, _, _) = editor();
    configure(&mut ed, &[&old.url()]);
    wait_for(&mut ed, "the first sync starts", |ed| {
        ed.api().bookmark_sync_running()
    });
    configure(&mut ed, &[&new.url()]);
    settle(&mut ed);
    assert!(ed.api().bookmark("Two").is_some(), "{}", ed.message_log());
    // The old job ends, its lock given back, and what it brought arrives.
    wait_for(&mut ed, "the old job ends", |_| {
        old.log()
            .contains(&"DELETE /dav/bookmarks.xbel.lock".to_owned())
    });
    for _ in 0..40 {
        ed.poll_background();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(ed.api().bookmark("From the phone").is_none());
    assert_eq!(urls(&ed), ["https://two.test/"]);
}

/// With a base, a `404` for the file fails the sync: it is not an empty file whose
/// bookmarks were all deleted.
// spec: packages/bookmark#R49
#[test]
fn a_file_gone_from_the_server_deletes_nothing_here() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, _, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    let before = urls(&ed);
    assert_eq!(before.len(), 3, "{before:?}");
    server
        .dav
        .lock()
        .unwrap()
        .files
        .remove("/dav/bookmarks.xbel");
    sync_now(&mut ed);
    assert_eq!(urls(&ed), before);
    let log = ed.message_log();
    assert!(
        log.contains("the server's bookmark file is gone; nothing was changed (delete "),
        "{log}"
    );
    assert!(log.contains(BOOKMARK_SYNC_STATE_FILE), "{log}");
    assert!(server.file("/dav/bookmarks.xbel").is_none());
    assert!(server.file("/dav/bookmarks.xbel.lock").is_none());

    // Without a base, a 404 is an empty file and the first sync writes it.
    let fresh = serve();
    let (mut other, _, _) = editor();
    page(&mut other, "Mine", "https://mine.test/");
    configure(&mut other, &[&fresh.url()]);
    settle(&mut other);
    assert!(
        fresh.xbel().contains("mine.test"),
        "{}",
        other.message_log()
    );
}

/// With encryption on and a base, a plain file on the server is refused, nothing changed;
/// without a base it is floccus's switch to encryption and is taken.
// spec: packages/bookmark#R50
#[test]
fn a_plain_file_in_place_of_an_encrypted_one_is_refused() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", ENCRYPTED);
    let (mut ed, _, secrets) = editor();
    let args = [
        server.url(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        "encrypted".to_owned(),
    ];
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    configure(&mut ed, &args);
    let account = ed.api().bookmark_sync().unwrap().passphrase_account();
    secrets.write(&account, "pass phrase \u{fc}").unwrap();
    settle(&mut ed);
    sync_now(&mut ed);
    assert!(
        ed.api().bookmark("Ex \u{e4}mple").is_some(),
        "{}",
        ed.message_log()
    );
    // The server puts a plain file of its own in place of the encrypted one.
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    sync_now(&mut ed);
    assert!(
        ed.message_log().contains("it is not encrypted"),
        "{}",
        ed.message_log()
    );
    assert!(ed.api().bookmark("Ex \u{e4}mple").is_some());
    assert!(ed.api().bookmark("From the phone").is_none());
    assert_eq!(server.xbel(), FLOCCUS);
    assert!(server.file("/dav/bookmarks.xbel.lock").is_none());

    // No base: the plain file is taken and written back encrypted.
    let plain = serve();
    plain.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut other, _, other_secrets) = editor();
    let args = [
        plain.url(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        "encrypted".to_owned(),
    ];
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    configure(&mut other, &args);
    let account = other.api().bookmark_sync().unwrap().passphrase_account();
    other_secrets.write(&account, "pass").unwrap();
    settle(&mut other);
    page(&mut other, "Mine", "https://mine.test/");
    sync_now(&mut other);
    assert!(
        other.api().bookmark("From the phone").is_some(),
        "{}",
        other.message_log()
    );
    assert!(
        plain.xbel().starts_with("{\"ciphertext\":"),
        "{}",
        plain.xbel()
    );
}

/// A sync that would bring more than the bookmark file may hold is refused whole: nothing
/// is applied here, the base does not move, and the next sync deletes nothing there.
// spec: packages/bookmark#R38
#[test]
fn a_sync_past_the_files_limit_is_refused_whole() {
    let server = serve();
    let huge = format!("https://huge.test/{}", "x".repeat(5 * 1024 * 1024));
    server.put(
        "/dav/bookmarks.xbel",
        &format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><xbel version=\"1.0\">\n\
             <bookmark href=\"{huge}\" id=\"1\"><title>Huge</title></bookmark>\n\
             <bookmark href=\"https://small.test/\" id=\"2\"><title>Small</title></bookmark></xbel>"
        ),
    );
    let (mut ed, fs, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(
        ed.message_log().contains("more than 4 MiB"),
        "{}",
        ed.message_log()
    );
    assert_eq!(urls(&ed), ["https://mine.test/"]);
    let text = String::from_utf8(fs.file(BOOKMARKS).unwrap()).unwrap();
    assert!(
        !text.contains("huge.test") && !text.contains("small.test"),
        "{text}"
    );
    sync_now(&mut ed);
    let xbel = server.xbel();
    assert!(xbel.contains("huge.test") && xbel.contains("small.test"));
    assert_eq!(xbel.matches("mine.test").count(), 1, "{xbel}");
    assert_eq!(urls(&ed), ["https://mine.test/"]);
}

/// A new start on the files and secrets `fs` and `secrets` hold, as after quitting edom.
fn editor_on(fs: Arc<MemFs>, secrets: Arc<MemSecrets>) -> Editor {
    let mut ed = Editor::new();
    ed.register_package(edom_api::host::native(edom_bookmark::package()));
    ed.set_file_system(fs);
    ed.api().set_bookmark_file(Some(BOOKMARKS.into())).unwrap();
    ed.set_secrets(secrets);
    ed.api()
        .set_bookmark_sync_debounce(Duration::from_secs(3600));
    ed
}

/// A sync refused here (R38), then a new start: the base on disk is the one from before
/// the job, so what the server holds and the file never got is not deleted there.
// spec: packages/bookmark#R58
#[test]
fn a_refused_sync_leaves_the_old_base_for_the_next_start() {
    let server = serve();
    let huge = format!("https://huge.test/{}", "x".repeat(5 * 1024 * 1024));
    server.put(
        "/dav/bookmarks.xbel",
        &format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><xbel version=\"1.0\">\n\
             <bookmark href=\"{huge}\" id=\"1\"><title>Huge</title></bookmark>\n\
             <bookmark href=\"https://small.test/\" id=\"2\"><title>Small</title></bookmark></xbel>"
        ),
    );
    let (mut ed, fs, secrets) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(
        ed.message_log().contains("more than 4 MiB"),
        "{}",
        ed.message_log()
    );
    assert!(fs
        .file(format!("/home/me/.edom-data/{BOOKMARK_SYNC_STATE_FILE}"))
        .is_none());
    drop(ed);
    let mut ed = editor_on(fs, secrets);
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    let xbel = server.xbel();
    assert!(
        xbel.contains("huge.test") && xbel.contains("small.test"),
        "{}",
        ed.message_log()
    );
    assert_eq!(urls(&ed), ["https://mine.test/"]);
}

/// Another bookmark file in the same directory shares the state file's path, not its base:
/// its first sync deletes nothing on the server.
// spec: packages/bookmark#R59
#[test]
fn another_bookmark_file_in_the_same_directory_has_no_base() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, _, _) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(ed.api().bookmark("From the phone").is_some());
    ed.api()
        .set_bookmark_file(Some("/home/me/.edom-data/other-bookmarks".into()))
        .unwrap();
    assert!(ed.api().bookmarks().is_empty());
    sync_now(&mut ed);
    let xbel = server.xbel();
    assert!(
        xbel.contains("mine.test") && xbel.contains("phone.test") && xbel.contains("article.test"),
        "{xbel}"
    );
    assert!(
        ed.api().bookmark("From the phone").is_some(),
        "{}",
        ed.message_log()
    );
}

/// A bookmark file gone while the base beside it holds entries fails the sync: it is not a
/// list whose every bookmark was deleted.
// spec: packages/bookmark#R60
#[test]
fn a_missing_bookmark_file_deletes_nothing_on_the_server() {
    let server = serve();
    server.put("/dav/bookmarks.xbel", FLOCCUS);
    let (mut ed, fs, secrets) = editor();
    page(&mut ed, "Mine", "https://mine.test/");
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    assert!(server.xbel().contains("mine.test"));
    drop(ed);
    assert!(fs.remove(BOOKMARKS));
    let mut ed = editor_on(fs, secrets);
    configure(&mut ed, &[&server.url()]);
    settle(&mut ed);
    let xbel = server.xbel();
    assert!(
        xbel.contains("mine.test") && xbel.contains("phone.test") && xbel.contains("article.test"),
        "{xbel}"
    );
    let log = ed.message_log();
    assert!(
        log.contains(&format!(
            "the bookmarks in {BOOKMARKS} are gone; nothing was changed (delete "
        )),
        "{log}"
    );
    assert!(ed.api().bookmarks().is_empty());
}
