//! Two-way sync of the bookmarks with floccus over WebDAV (WV-0055).
//!
//! floccus (floccus.org) keeps one XBEL file on a WebDAV server, which its browser
//! extensions and its phone app sync with; this makes edom one more of them. Its
//! interface:
//!
//! - the package's settings `sync-url`, `sync-user`, `sync-file`, `sync-folder`,
//!   `sync-interval` and `sync-encrypted` (`(setopt edom-bookmark-sync-url ...)`) turn it on or
//!   off, through [`Ed::set_bookmark_sync`];
//! - `Ed::set_secrets` (the core's) says where the password and passphrase are kept;
//! - the bookmarks module tells it of a local change ([`Ed::bookmark_sync_changed`]),
//!   and it hands back changes to the bookmarks as [`merge::LocalOp`]s;
//! - `bookmark-sync`, `bookmark-sync-set-password`, `bookmark-sync-set-passphrase`.
//!
//! **Threads.** One thread per configuration does the waiting and the syncing: at start, a
//! few seconds after a local change, every interval, and on `bookmark-sync`. When a sync
//! is due it asks the editor for the bookmarks (a copy, on the editor's thread); the
//! network, the Keychain, the encryption, the merge and the state file are all on the
//! thread. What comes back is a list of changes applied on the editor's thread, which
//! writes the bookmark file as every change does.
//!
//! **What is synced.** edom's page bookmarks with `http(s):` URLs that were not set on a
//! private page; the file's bookmarks with `http(s):` URLs, shown flat. A bookmark's name
//! here is its title there. File bookmarks, private ones, keywords, and the file's folders
//! and other bookmarks stay where they are.

mod crypt;
mod dav;
mod merge;
mod run;
mod xbel;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edom_protocol::{Effect, Value, WireError};

pub use dav::http_date;
pub use run::SyncConfig;

use super::{Bookmark, BookmarkPlace};
use crate::prelude::*;
use crate::{bm_mut, bm_ref};
use edom_api::job::Poster;
use edom_api::secrets::Secrets;
use edom_api::Command;
use edom_api::Ed;
use edom_api::{AfterPrompt, Prompt, BAD_INPUT};
use merge::{Local, LocalOp};
use run::{Job, Outcome, State};

/// How often the bookmarks are synced unless the init file says.
pub const BOOKMARK_SYNC_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// How long after a change here the bookmarks are synced.
pub const BOOKMARK_SYNC_DEBOUNCE: Duration = Duration::from_secs(5);
/// How soon a sync that found another device's lock tries again.
const RETRY_LOCKED: Duration = Duration::from_secs(60);
/// The file that keeps the last sync's state, beside the bookmark file.
pub const BOOKMARK_SYNC_STATE_FILE: &str = "bookmark-sync-state";
/// The file name floccus uses unless told another.
pub const FLOCCUS_FILE_NAME: &str = "bookmarks.xbel";
/// Error kind of the sync's commands.
pub const BOOKMARK_SYNC_ERROR: &str = "bookmark-sync-error";

enum ToWorker {
    Changed,
    Now,
    Job(Box<Job>),
    /// The sync that was due is not run (the bookmark file was not read, R45): wait for
    /// the next.
    Skip,
    Store {
        account: String,
        secret: String,
        what: &'static str,
    },
}

enum FromWorker {
    Due,
    Done(Box<Finished>),
    Stored(Result<&'static str, String>),
}

/// A job's outcome, with what it was started under (R47).
struct Finished {
    /// The thread that ran it.
    worker: u64,
    /// The configuration and bookmark file it was started under.
    generation: u64,
    outcome: Outcome,
}

/// The sync's state in the editor.
pub(crate) struct Sync {
    config: Option<SyncConfig>,
    worker: Option<Sender<ToWorker>>,
    /// A job is with the thread.
    running: bool,
    /// Counts the configurations and bookmark files the sync has had: a job's outcome is
    /// applied only if it was started under the one in force (R46, R47).
    generation: u64,
    /// The thread of the configuration in force, by the generation it was started in.
    worker_id: u64,
    /// The base as the last sync left it.
    state: Option<State>,
    /// Changes the sync makes are not changes to sync.
    applying: bool,
    /// The last failure said, so that it is not said every interval.
    last_error: Option<String>,
    /// `bookmark-sync` asked: say how it went, whatever it was.
    asked: bool,
    debounce: Duration,
    /// How long the last apply on the editor's thread took (measurements).
    pub(crate) last_apply: Option<Duration>,
    pub(crate) last_snapshot: Option<Duration>,
}

impl Default for Sync {
    fn default() -> Sync {
        Sync {
            config: None,
            worker: None,
            running: false,
            generation: 0,
            worker_id: 0,
            state: None,
            applying: false,
            last_error: None,
            asked: false,
            debounce: BOOKMARK_SYNC_DEBOUNCE,
            last_apply: None,
            last_snapshot: None,
        }
    }
}

fn sync_error(message: impl Into<String>) -> WireError {
    WireError::new(BOOKMARK_SYNC_ERROR, message)
}

/// The thread of one configuration.
#[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
fn worker(
    id: u64,
    jobs: std::sync::mpsc::Receiver<ToWorker>,
    poster: &Poster,
    net: edom_api::net::NetAccess,
    files: edom_api::fs::FileAccess,
    secrets: Arc<dyn Secrets>,
    interval: Duration,
    debounce: Duration,
) {
    let post = |message: FromWorker| poster.post(move |ed| sync_arrived(ed, message));
    // Due at start.
    let mut next_regular = Instant::now();
    let mut next_change: Option<Instant> = None;
    let mut awaiting = false;
    loop {
        let now = Instant::now();
        let due = next_change.map_or(next_regular, |change| change.min(next_regular));
        if !awaiting && due <= now {
            post(FromWorker::Due);
            awaiting = true;
            continue;
        }
        let wait = if awaiting {
            Duration::from_secs(3600)
        } else {
            due - now
        };
        match jobs.recv_timeout(wait) {
            Ok(ToWorker::Changed) => next_change = Some(Instant::now() + debounce),
            Ok(ToWorker::Now) => next_regular = Instant::now(),
            Ok(ToWorker::Job(job)) => {
                let generation = job.generation;
                // A panic in the sync is that sync's failure; the thread goes on and the
                // editor hears an outcome (spec/packages/bookmark.md#R69).
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run::run(*job, &net, &files, &secrets)
                }))
                .unwrap_or_else(|_| Outcome::Failed("an internal error (logged)".to_owned()));
                let again = if matches!(outcome, Outcome::Locked) {
                    RETRY_LOCKED.min(interval)
                } else {
                    interval
                };
                post(FromWorker::Done(Box::new(Finished {
                    worker: id,
                    generation,
                    outcome,
                })));
                awaiting = false;
                next_change = None;
                next_regular = Instant::now() + again;
            }
            Ok(ToWorker::Skip) => {
                awaiting = false;
                next_change = None;
                next_regular = Instant::now() + interval;
            }
            Ok(ToWorker::Store {
                account,
                secret,
                what,
            }) => {
                let stored = secrets.write(&account, &secret).map(|()| what);
                drop(secret);
                let ok = stored.is_ok();
                post(FromWorker::Stored(stored));
                if ok {
                    next_regular = Instant::now();
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// What the sync's thread brought, on the editor's thread.
fn sync_arrived(ed: &mut Ed, message: FromWorker) {
    match message {
        FromWorker::Due => ed.bookmark_sync_start(),
        FromWorker::Done(finished) => {
            let Finished {
                worker,
                generation,
                outcome,
            } = *finished;
            let sync = &bm_ref(ed).sync;
            let ours = worker == sync.worker_id;
            let current = ours && generation == sync.generation;
            if ours {
                bm_mut(ed).sync.running = false;
            }
            // One not current is dropped unapplied (R47); its thread wrote nothing, so the
            // base on disk is the one before it (R58).
            if current {
                bookmark_sync_done(ed, outcome);
            }
        }
        FromWorker::Stored(Ok(what)) => ed.set_message(format!(
            "The bookmark sync's {what} is kept; syncing the bookmarks..."
        )),
        FromWorker::Stored(Err(why)) => {
            ed.set_message(format!("The bookmark sync's secret was not kept: {why}"));
        }
    }
}

/// Whether `bookmark` is one the sync carries: a page's, `http(s):`, not private.
fn synced(bookmark: &Bookmark) -> Option<&str> {
    match &bookmark.place {
        BookmarkPlace::Page {
            url,
            private: false,
            ..
        } if merge::is_web(url) => Some(url),
        _ => None,
    }
}

/// The configuration the package's settings give: `sync-url` (unset or `off`: none), then
/// `sync-user`, `sync-file`, `sync-folder`, `sync-interval` and `sync-encrypted`.
fn config_of_settings(ed: &Ed) -> Result<Option<SyncConfig>, WireError> {
    let text = |key: &str| {
        ed.setting::<String>(&format!("{}-{key}", crate::PACKAGE))
            .map_or_else(Value::nil, Value::Str)
    };
    let interval = ed
        .setting::<i64>("edom-bookmark-sync-interval")
        .map_or_else(Value::nil, Value::Int);
    let encrypted = match ed.setting::<bool>("edom-bookmark-sync-encrypted") {
        Some(true) => Value::Str("encrypted".to_owned()),
        _ => Value::nil(),
    };
    config_of(&[
        text("sync-url"),
        text("sync-user"),
        text("sync-file"),
        text("sync-folder"),
        interval,
        encrypted,
    ])
}

/// The configuration that the URL (or `off`), user, file, folder, interval in minutes and
/// `encrypted` give, any of them empty.
fn config_of(args: &[Value]) -> Result<Option<SyncConfig>, WireError> {
    let text = |i: usize| -> Result<Option<String>, WireError> {
        match args.get(i) {
            None | Some(Value::Bool(false)) => Ok(None),
            Some(Value::List(list)) if list.is_empty() => Ok(None),
            Some(Value::Str(s)) if s.trim().is_empty() => Ok(None),
            Some(Value::Str(s)) => Ok(Some(s.trim().to_owned())),
            Some(Value::Int(n)) => Ok(Some(n.to_string())),
            Some(other) => Err(WireError::new(
                BAD_INPUT,
                format!("The bookmark sync's settings are strings, not {other:?}"),
            )),
        }
    };
    let Some(url) = text(0)? else {
        return Ok(None);
    };
    if url == "off" {
        return Ok(None);
    }
    let file = text(2)?;
    let mut url = url::Url::parse(&url)
        .map_err(|error| WireError::new(BAD_INPUT, format!("Not a URL: {url} ({error})")))?;
    if !edom_api::net::secure_or_loopback(&url) {
        return Err(WireError::new(
            BAD_INPUT,
            format!("The bookmark sync takes an https: URL, not {url}"),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() || !url.username().is_empty() {
        return Err(WireError::new(
            BAD_INPUT,
            "The bookmark sync's URL may not have a query, a fragment or a user name in it \
             (give the user with bookmark-sync-user)",
        ));
    }
    let file_name = match file {
        Some(file) => {
            check_sync_file(&file)?;
            if !url.path().ends_with('/') {
                let path = format!("{}/", url.path());
                url.set_path(&path);
            }
            let folder = url.clone();
            url = url
                .join(&file)
                .map_err(|error| WireError::new(BAD_INPUT, format!("{file}: {error}")))?;
            // Whatever the URL parser makes of it, the file is below the folder (R54).
            if url.origin() != folder.origin()
                || !url.path().starts_with(folder.path())
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(WireError::new(
                    BAD_INPUT,
                    format!("bookmark-sync-file {file} is not a path below {folder}"),
                ));
            }
            file
        }
        None if url.path().ends_with('/') => {
            url = url.join(FLOCCUS_FILE_NAME).expect("a plain name joins");
            FLOCCUS_FILE_NAME.to_owned()
        }
        None => url
            .path_segments()
            .and_then(Iterator::last)
            .map(|name| {
                url::form_urlencoded::parse(format!("x={name}").as_bytes())
                    .next()
                    .map_or_else(|| name.to_owned(), |(_, v)| v.into_owned())
            })
            .unwrap_or_else(|| FLOCCUS_FILE_NAME.to_owned()),
    };
    let interval = match text(4)? {
        None => BOOKMARK_SYNC_INTERVAL,
        Some(minutes) => {
            let minutes: u64 = minutes.parse().ok().filter(|m| *m > 0).ok_or_else(|| {
                WireError::new(
                    BAD_INPUT,
                    format!("bookmark-sync-interval is minutes, more than 0, not {minutes}"),
                )
            })?;
            // Cut to what the clock holds (1,000,000,000 s, the core's MAX_TIMER_SECONDS),
            // as the core's waits are (R70).
            Duration::from_secs(minutes.saturating_mul(60).min(1_000_000_000))
        }
    };
    let folder = text(3)?
        .map(|folder| {
            folder
                .split('/')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let encrypted = matches!(
        text(5)?.as_deref(),
        Some("encrypted" | "yes" | "t" | "true")
    );
    Ok(Some(SyncConfig {
        url,
        file_name,
        user: text(1)?,
        folder,
        interval,
        encrypted,
    }))
}

/// `bookmark-sync-file` names a path below the URL's folder (R54): no scheme, no leading
/// `/` (nor `//`, another host), no `..` segment (nor one spelt with `%2e`), no `?`, `#`
/// or `\`, so that the file and its lock keep the configured URL's origin and folder.
fn check_sync_file(file: &str) -> Result<(), WireError> {
    let refuse = |why: &str| -> Result<(), WireError> {
        Err(WireError::new(
            BAD_INPUT,
            format!("bookmark-sync-file is a path below the URL, so {why}: {file}"),
        ))
    };
    if file.starts_with('/') {
        return refuse("it may not start with /");
    }
    if file.contains(['?', '#', '\\']) {
        return refuse("it may not have ?, # or \\ in it");
    }
    if file.chars().any(char::is_control) {
        return refuse("it may not have control characters in it");
    }
    let first = file.split('/').next().unwrap_or_default();
    if first.contains(':') {
        return refuse("it may not have a scheme");
    }
    let dot_dot = |segment: &str| {
        let segment = segment.to_ascii_lowercase().replace("%2e", ".");
        segment == ".."
    };
    if file.split('/').any(dot_dot) {
        return refuse("it may not have a .. in it");
    }
    Ok(())
}

pub trait BookmarkSync {
    /// Sync the bookmarks with floccus's file as `config` says, from now on; `None` stops.
    /// The first sync starts at once, on the sync's thread.
    fn set_bookmark_sync(&mut self, config: Option<SyncConfig>);

    /// A setting of the sync changed: start it again as they say now, or stop it. A
    /// configuration they make that cannot be (`http:`, a file starting with /) is refused.
    fn bookmark_sync_settings_changed(&mut self) -> Result<(), WireError>;

    /// What the bookmark sync is set to.
    fn bookmark_sync(&self) -> Option<&SyncConfig>;

    /// Whether a sync is running on its thread.
    fn bookmark_sync_running(&self) -> bool;

    /// How long after a change here a sync starts ([`BOOKMARK_SYNC_DEBOUNCE`]); for
    /// tests. Takes effect at the next [`Ed::set_bookmark_sync`].
    fn set_bookmark_sync_debounce(&mut self, debounce: Duration);

    /// How long the last sync's copy of the bookmarks and its apply took on the editor's
    /// thread (measurements).
    fn bookmark_sync_editor_costs(&self) -> (Option<Duration>, Option<Duration>);

    /// The bookmarks changed here: sync a little later.
    fn bookmark_sync_changed(&mut self);

    /// The bookmark file changed (`default-file`): its base is another's, so it is
    /// dropped, the next sync reading the one beside the new file, and what a job started
    /// for the old file brings is not applied (R46, R47).
    fn bookmark_sync_file_changed(&mut self);

    /// Sync now (`bookmark-sync`).
    fn bookmark_sync_now(&mut self) -> Result<(), WireError>;

    fn bookmark_sync_state_file(&self) -> Option<PathBuf>;

    /// Ask for a secret and give it to the sync's thread to keep.
    fn bookmark_sync_ask_secret(&mut self, passphrase: bool) -> Result<(), WireError>;

    fn bookmark_sync_start(&mut self);

    fn bookmark_sync_failed(&mut self, why: String);
}

impl BookmarkSync for Ed<'_> {
    fn set_bookmark_sync(&mut self, config: Option<SyncConfig>) {
        // Where the password and the passphrase are kept: the editor's secrets (the
        // Keychain in the app, in memory by default and in tests).
        let secrets = self.secrets();
        // What the thread brings runs as the package's, until it is disabled (R30 of
        // spec/packages/model.md).
        let (poster, _) = self.job_poster();
        let net = self.net().clone();
        let files = self.files().clone();
        let sync = &mut bm_mut(self).sync;
        // Dropping the sender ends the old thread once it is idle.
        sync.worker = None;
        sync.running = false;
        sync.last_error = None;
        // What the old configuration's thread still brings is dropped (R47).
        sync.generation += 1;
        sync.worker_id = sync.generation;
        let id = sync.worker_id;
        if sync.state.as_ref().map(|s| s.server.as_str()) != config.as_ref().map(|c| c.url.as_str())
        {
            sync.state = None;
        }
        sync.config = config.clone();
        let Some(config) = config else {
            return;
        };
        let (send, jobs) = channel();
        let debounce = sync.debounce;
        let interval = config.interval;
        let started = std::thread::Builder::new()
            .name("edom-bookmark-sync".to_owned())
            .spawn(move || {
                worker(id, jobs, &poster, net, files, secrets, interval, debounce);
            });
        match started {
            Ok(_) => bm_mut(self).sync.worker = Some(send),
            Err(error) => self.set_message(format!("Bookmark sync not started: {error}")),
        }
    }

    fn bookmark_sync_settings_changed(&mut self) -> Result<(), WireError> {
        let config = config_of_settings(self)?;
        if config.as_ref() != self.bookmark_sync() {
            self.set_bookmark_sync(config);
        }
        Ok(())
    }

    fn bookmark_sync(&self) -> Option<&SyncConfig> {
        bm_ref(self).sync.config.as_ref()
    }

    fn bookmark_sync_running(&self) -> bool {
        bm_ref(self).sync.running
    }

    fn set_bookmark_sync_debounce(&mut self, debounce: Duration) {
        bm_mut(self).sync.debounce = debounce;
    }

    fn bookmark_sync_editor_costs(&self) -> (Option<Duration>, Option<Duration>) {
        (
            bm_ref(self).sync.last_snapshot,
            bm_ref(self).sync.last_apply,
        )
    }

    fn bookmark_sync_changed(&mut self) {
        let sync = &bm_ref(self).sync;
        if sync.applying {
            return;
        }
        if let Some(worker) = &sync.worker {
            let _ = worker.send(ToWorker::Changed);
        }
    }

    fn bookmark_sync_file_changed(&mut self) {
        let sync = &mut bm_mut(self).sync;
        sync.state = None;
        sync.generation += 1;
    }

    fn bookmark_sync_now(&mut self) -> Result<(), WireError> {
        if bm_ref(self).sync.worker.is_none() {
            return Err(sync_error(
                "The bookmark sync is off: (setopt edom-bookmark-sync-url URL) and (setopt \
                 bookmark-sync-user USER) in the init file turn it on",
            ));
        }
        if let Some(why) = bookmark_sync_unread_file(self) {
            return Err(sync_error(why));
        }
        let Some(worker) = &bm_ref(self).sync.worker else {
            return Ok(());
        };
        let _ = worker.send(ToWorker::Now);
        bm_mut(self).sync.asked = true;
        self.set_message("Syncing the bookmarks...");
        Ok(())
    }

    fn bookmark_sync_state_file(&self) -> Option<PathBuf> {
        Some(
            self.bookmark_file()?
                .parent()?
                .join(BOOKMARK_SYNC_STATE_FILE),
        )
    }

    fn bookmark_sync_ask_secret(&mut self, passphrase: bool) -> Result<(), WireError> {
        let Some(config) = bm_ref(self).sync.config.clone() else {
            return Err(sync_error(
                "Set the bookmark sync up first: (setopt edom-bookmark-sync-url URL)",
            ));
        };
        let (account, question, what) = if passphrase {
            (
                config.passphrase_account(),
                format!("floccus passphrase for {}: ", config.url),
                "passphrase",
            )
        } else {
            let Some(user) = &config.user else {
                return Err(sync_error(
                    "The bookmark sync has no user: (setopt edom-bookmark-sync-user USER)",
                ));
            };
            (
                config.password_account(),
                format!(
                    "WebDAV password for {user} at {}: ",
                    config.url.host_str().unwrap_or_default()
                ),
                "password",
            )
        };
        let prompt = Prompt::call(question, move |ed, answer| {
            if answer.is_empty() {
                ed.set_message(format!("No {what} given; nothing kept"));
                return Ok(AfterPrompt::Done);
            }
            if let Some(worker) = &bm_ref(ed).sync.worker {
                let _ = worker.send(ToWorker::Store {
                    account: account.clone(),
                    secret: answer.to_owned(),
                    what,
                });
            }
            Ok(AfterPrompt::Done)
        })
        .secret();
        self.prompt(prompt)
    }

    fn bookmark_sync_start(&mut self) {
        let started = Instant::now();
        let Some(config) = bm_ref(self).sync.config.clone() else {
            return;
        };
        // A list that failed to load is never taken for one the owner emptied (R45).
        if let Some(why) = bookmark_sync_unread_file(self) {
            if let Some(worker) = &bm_ref(self).sync.worker {
                let _ = worker.send(ToWorker::Skip);
            }
            self.bookmark_sync_failed(why);
            return;
        }
        let local: Vec<Local> = bm_ref(self)
            .list
            .iter()
            .filter_map(|b| {
                Some(Local {
                    name: b.name.clone(),
                    url: synced(b)?.to_owned(),
                })
            })
            .collect();
        let names = bm_ref(self).list.iter().map(|b| b.name.clone()).collect();
        let bookmark_file = self.bookmark_file();
        // spec: packages/bookmark#R60
        let file_missing = bookmark_file.as_deref().is_some_and(|file| {
            matches!(
                self.files().metadata(file),
                Err(error) if error.kind == edom_api::fs::FsErrorKind::NotFound
            )
        });
        let job = Job {
            config,
            local,
            names,
            state: bm_ref(self).sync.state.clone(),
            state_file: self.bookmark_sync_state_file(),
            bookmark_file: bookmark_file.map(|f| f.to_string_lossy().into_owned()),
            file_missing,
            generation: bm_ref(self).sync.generation,
        };
        if let Some(worker) = &bm_ref(self).sync.worker {
            if worker.send(ToWorker::Job(Box::new(job))).is_ok() {
                bm_mut(self).sync.running = true;
            }
        }
        bm_mut(self).sync.last_snapshot = Some(started.elapsed());
    }

    fn bookmark_sync_failed(&mut self, why: String) {
        let asked = std::mem::take(&mut bm_mut(self).sync.asked);
        if asked || bm_ref(self).sync.last_error.as_ref() != Some(&why) {
            self.set_message(format!("Bookmark sync failed: {why}"));
        }
        bm_mut(self).sync.last_error = Some(why);
    }
}

/// `wanted`, or `wanted<2>` and so on if `taken` has it.
fn unique(taken: &HashMap<String, usize>, wanted: &str) -> String {
    edom_api::text::unique_name(wanted, |n| taken.contains_key(n))
}

/// The base entry for `name` and `url` is now called `got`.
fn follow(state: &mut State, name: &str, url: &str, got: &str) {
    if let Some(entry) = state
        .entries
        .iter_mut()
        .find(|e| e.name == name && e.url == url)
    {
        got.clone_into(&mut entry.name);
    }
}

pub(crate) fn install(ed: &mut Ed) {
    ed.define_command(
        Command::new(
            "bookmark-sync",
            Effect::External,
            "Sync the bookmarks with floccus's file now, on the sync's thread, and say how it \
             went. They are also synced at start, a few seconds after a change here and every \
             interval (bookmark-sync-interval).",
            edom_api::here!(),
        )
        .run(|ed, _| ed.bookmark_sync_now()),
    );
    ed.define_command(
        Command::new(
            "bookmark-sync-set-password",
            Effect::External,
            "Read the WebDAV server's password for the bookmark sync, without showing it, and \
             keep it in the Keychain (never in a file, a log or *Messages*); then sync.",
            edom_api::here!(),
        )
        .run(|ed, _| ed.bookmark_sync_ask_secret(false)),
    );
    ed.define_command(
        Command::new(
            "bookmark-sync-set-passphrase",
            Effect::External,
            "Read floccus's passphrase for the encrypted bookmark file, without showing it, and \
             keep it in the Keychain; then sync. The same passphrase as in floccus's account \
             settings.",
            edom_api::here!(),
        )
        .run(|ed, _| ed.bookmark_sync_ask_secret(true)),
    );
}

pub(crate) fn bookmark_sync_done(ed: &mut Ed, outcome: Outcome) {
    match outcome {
        Outcome::Unchanged => {
            bm_mut(ed).sync.last_error = None;
            if std::mem::take(&mut bm_mut(ed).sync.asked) {
                ed.set_message("The bookmarks are in sync");
            }
        }
        Outcome::Locked => {
            if std::mem::take(&mut bm_mut(ed).sync.asked) {
                ed.set_message("Another device is syncing the bookmarks; trying again in a minute");
            }
        }
        Outcome::Failed(why) => ed.bookmark_sync_failed(why),
        Outcome::Merged {
            ops,
            mut state,
            first,
            notes,
            summary,
        } => {
            bm_mut(ed).sync.last_error = None;
            let started = Instant::now();
            if let Err(error) = bookmark_sync_apply(ed, &ops, first, &mut state) {
                // Refused whole (R38): the base is not advanced, here or on disk.
                bm_mut(ed).sync.asked = false;
                ed.set_message(format!("Bookmark sync: {}", error.message));
                return;
            }
            // The base on disk only once the bookmark file holds what it records: a
            // file not written (R39) keeps the base before this job, which is always
            // safe (R58).
            // spec: packages/bookmark#R58
            if !bm_ref(ed).file_behind {
                if let Some(file) = ed.bookmark_sync_state_file() {
                    if let Err(error) = ed
                        .files()
                        .write_private_here(&file, state.to_text().as_bytes())
                    {
                        ed.set_message(format!(
                            "Bookmark sync: the sync's state was not written to {}: {error}",
                            file.display()
                        ));
                    }
                }
            }
            bm_mut(ed).sync.state = Some(state);
            bm_mut(ed).sync.last_apply = Some(started.elapsed());
            for note in notes {
                ed.set_message(format!("Bookmark sync: {note}"));
            }
            let asked = std::mem::take(&mut bm_mut(ed).sync.asked);
            match summary {
                Some(summary) => ed.set_message(summary),
                None if asked => ed.set_message("The bookmarks are in sync"),
                None => {}
            }
        }
    }
}

/// Why the sync may not run: the bookmark file was not read and is kept as it is
/// (R45).
pub(crate) fn bookmark_sync_unread_file(ed: &Ed) -> Option<String> {
    if !bm_ref(ed).keep_file {
        return None;
    }
    let file = ed.bookmark_file().unwrap_or_default();
    Some(format!(
        "The bookmarks in {} were not read, so they are not synced",
        file.display()
    ))
}

/// Apply a sync's changes to the bookmarks as they are now (they may have changed
/// while it ran: a change that no longer fits is left to the next sync); `state`
/// follows a name that was taken meanwhile. Fails with the refusal of a change that
/// would make the file too large (R38), the list then as it was.
pub(crate) fn bookmark_sync_apply(
    ed: &mut Ed,
    ops: &[LocalOp],
    first: bool,
    state: &mut State,
) -> Result<(), WireError> {
    if ops.is_empty() {
        return Ok(());
    }
    let list = &mut bm_mut(ed).list;
    // Linear in the bookmarks and the changes: names by index, one pass to remove, one
    // splice to add.
    let mut at_name: HashMap<String, usize> = list
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.clone(), i))
        .collect();
    let mut removed = HashSet::new();
    let mut added = Vec::new();
    for op in ops {
        match op {
            LocalOp::Update {
                name,
                url,
                new_name,
                new_url,
                title,
            } => {
                let Some(&at) = at_name.get(name) else {
                    continue;
                };
                if synced(&list[at]) != Some(url.as_str()) {
                    continue;
                }
                at_name.remove(name);
                let got = unique(&at_name, new_name);
                if got != *new_name {
                    follow(state, new_name, new_url, &got);
                }
                at_name.insert(got.clone(), at);
                let bookmark = &mut list[at];
                bookmark.name = got;
                if let BookmarkPlace::Page {
                    url, title: kept, ..
                } = &mut bookmark.place
                {
                    new_url.clone_into(url);
                    *kept = (!title.is_empty()).then(|| title.clone());
                }
            }
            LocalOp::Remove { name, url } => {
                if let Some(&at) = at_name.get(name) {
                    if synced(&list[at]) == Some(url.as_str()) {
                        at_name.remove(name);
                        removed.insert(at);
                    }
                }
            }
            LocalOp::Add { name, url, title } => {
                let got = unique(&at_name, name);
                if got != *name {
                    follow(state, name, url, &got);
                }
                // Not an index of the list: only taken, for names added after it.
                at_name.insert(got.clone(), usize::MAX);
                added.push(Bookmark::new(
                    got,
                    BookmarkPlace::Page {
                        url: url.clone(),
                        title: (!title.is_empty()).then(|| title.clone()),
                        private: false,
                    },
                ));
            }
        }
    }
    if !removed.is_empty() {
        let mut i = 0;
        list.retain(|_| {
            i += 1;
            !removed.contains(&(i - 1))
        });
    }
    let at = if first { list.len() } else { 0 };
    list.splice(at..at, added);
    bm_mut(ed).sync.applying = true;
    let saved = ed.save_bookmarks();
    bm_mut(ed).sync.applying = false;
    match saved {
        Err(error) if error.message == crate::TOO_LARGE => Err(error),
        Err(error) => {
            // Not written, but kept in memory (R39): the next change writes it, and
            // the base on disk waits for it (R58).
            ed.set_message(error.message);
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<Value> {
        list.iter().map(|s| Value::Str((*s).to_owned())).collect()
    }

    // spec: packages/bookmark#R20, packages/bookmark#R54
    #[test]
    fn the_settings_name_the_file_as_floccus_does() {
        let config = config_of(&args(&["https://dav.test:8892/bookmarks.xbel", "me"]))
            .unwrap()
            .unwrap();
        assert_eq!(config.url.as_str(), "https://dav.test:8892/bookmarks.xbel");
        assert_eq!(config.file_name, "bookmarks.xbel");
        assert_eq!(config.user.as_deref(), Some("me"));
        assert_eq!(config.interval, BOOKMARK_SYNC_INTERVAL);
        let folder = config_of(&args(&[
            "https://dav.test/dav/",
            "",
            "",
            "edom/new",
            "5",
            "encrypted",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(folder.url.as_str(), "https://dav.test/dav/bookmarks.xbel");
        assert_eq!(folder.folder, ["edom", "new"]);
        assert_eq!(folder.interval, Duration::from_secs(300));
        assert!(folder.encrypted);
        let file = config_of(&args(&["https://dav.test/dav", "", "sub/mine.xbel"]))
            .unwrap()
            .unwrap();
        assert_eq!(file.url.as_str(), "https://dav.test/dav/sub/mine.xbel");
        assert_eq!(file.file_name, "sub/mine.xbel");
        assert_eq!(config_of(&args(&["off"])).unwrap(), None);
        assert!(config_of(&args(&["http://dav.test/b.xbel"])).is_err());
        assert!(config_of(&args(&["https://me:pw@dav.test/b.xbel"])).is_err());
        assert!(config_of(&args(&["http://127.0.0.1:8000/b.xbel"]))
            .unwrap()
            .is_some());
        assert!(config_of(&args(&["https://dav.test/b.xbel", "", "", "", "0"])).is_err());
    }

    /// `bookmark-sync-file` cannot take the sync to another host, scheme or folder.
    // spec: packages/bookmark#R54
    #[test]
    fn the_sync_file_stays_below_the_urls_folder() {
        for file in [
            "http://other.test/x.xbel",
            "https://other.test/x.xbel",
            "//other.test/x.xbel",
            "/abs.xbel",
            "../up.xbel",
            "sub/../../up.xbel",
            "%2e%2e/up.xbel",
            ".%2E/up.xbel",
            "a.xbel?x=1",
            "a.xbel#f",
            "a\\..\\b.xbel",
            "mailto:me",
        ] {
            let got = config_of(&args(&["https://dav.test/dav/", "", file]));
            assert!(got.is_err(), "{file}: {got:?}");
        }
        let fine = config_of(&args(&["https://dav.test/dav/", "", "sub/./mine.xbel"]))
            .unwrap()
            .unwrap();
        assert_eq!(fine.url.as_str(), "https://dav.test/dav/sub/mine.xbel");
        let fine = config_of(&args(&["https://dav.test/dav/", "", "a..b.xbel"]))
            .unwrap()
            .unwrap();
        assert_eq!(fine.url.as_str(), "https://dav.test/dav/a..b.xbel");
    }
}
