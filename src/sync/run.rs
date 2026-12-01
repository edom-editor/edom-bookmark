//! One sync, on the sync's thread: read the file, merge, write what changed, keep the base.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use url::Url;

use super::crypt::{self, Opened};
use super::dav::{Dav, DavError};
use super::merge::{merge, BaseEntry, Local, LocalOp};
use super::xbel::{self, Xbel};
use edom_api::fs::FileAccess;
use edom_api::net::NetAccess;
use edom_api::secrets::Secrets;

/// The base version this build writes.
const STATE_VERSION: i64 = 1;
/// A state file larger than this is not read.
const STATE_LIMIT: u64 = 32 * 1024 * 1024;

/// What the sync is set to ([`crate::Ed::set_bookmark_sync`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConfig {
    /// The bookmark file's URL.
    pub url: Url,
    /// The file's name as floccus's setting has it ("bookmarks.xbel"), the salt of
    /// floccus's older encrypted files.
    pub file_name: String,
    pub user: Option<String>,
    /// Where new bookmarks go in the file: folder titles from the root.
    pub folder: Vec<String>,
    pub interval: std::time::Duration,
    /// The file is encrypted with a passphrase.
    pub encrypted: bool,
}

impl SyncConfig {
    /// The Keychain account of the WebDAV password.
    pub fn password_account(&self) -> String {
        format!(
            "bookmark-sync password {}@{}",
            self.user.as_deref().unwrap_or_default(),
            self.url.origin().ascii_serialization()
        )
    }

    /// The Keychain account of the passphrase.
    pub fn passphrase_account(&self) -> String {
        format!("bookmark-sync passphrase {}", self.url)
    }
}

/// The base: what both sides held after the last sync.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct State {
    /// The file's URL it is the base for.
    pub server: String,
    /// The bookmark file it is the base for, absolute (R59); `None` in a state written
    /// before the field, taken as the base of the bookmark file it is beside.
    pub file: Option<String>,
    /// SHA-256 of the file's bytes as last read or written.
    pub digest: String,
    pub entries: Vec<BaseEntry>,
}

impl State {
    pub fn to_text(&self) -> String {
        let entries: Vec<serde_json::Value> = self
            .entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "id": e.id, "name": e.name, "url": e.url, "title": e.title,
                })
            })
            .collect();
        let mut json = serde_json::json!({
            "edom-bookmark-sync": STATE_VERSION,
            "server": self.server,
            "digest": self.digest,
            "entries": entries,
        });
        if let Some(file) = &self.file {
            json["file"] = serde_json::Value::String(file.clone());
        }
        format!("{json}\n")
    }

    pub fn from_text(text: &str) -> Result<State, String> {
        let json: serde_json::Value =
            serde_json::from_str(text).map_err(|error| error.to_string())?;
        let version = json["edom-bookmark-sync"]
            .as_i64()
            .ok_or("it is not edom's sync state")?;
        if version > STATE_VERSION {
            return Err(format!("it is of a newer version ({version})"));
        }
        let str_of = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
        let entries = json["entries"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .map(|e| BaseEntry {
                        id: e["id"].as_str().map(str::to_owned),
                        name: str_of(&e["name"]),
                        url: str_of(&e["url"]),
                        title: str_of(&e["title"]),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(State {
            server: str_of(&json["server"]),
            file: json["file"].as_str().map(str::to_owned),
            digest: str_of(&json["digest"]),
            entries,
        })
    }
}

/// What a sync is given by the editor.
pub(crate) struct Job {
    pub config: SyncConfig,
    pub local: Vec<Local>,
    /// All of edom's bookmark names.
    pub names: Vec<String>,
    /// The editor's copy of the base, `None` before the first sync of this run.
    pub state: Option<State>,
    /// Where the base is kept, beside the bookmark file. The thread only reads it: the
    /// editor writes it once the outcome is applied and the bookmark file written (R58).
    pub state_file: Option<PathBuf>,
    /// The bookmark file, absolute: a base read from `state_file` must name it (R59).
    pub bookmark_file: Option<String>,
    /// The bookmark file was not there when the job was made (R60).
    pub file_missing: bool,
    /// The configuration and bookmark file it is started under (R47).
    pub generation: u64,
}

/// What a sync came to.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// Nothing changed on either side.
    Unchanged,
    Merged {
        ops: Vec<LocalOp>,
        state: State,
        /// There was no base: what is new here goes after edom's own.
        first: bool,
        notes: Vec<String>,
        summary: Option<String>,
    },
    /// Another device is syncing; try again soon.
    Locked,
    Failed(String),
}

fn sha256_hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// The base kept in `file` for `server` and `bookmarks`, if there is one and it is for
/// that server and that bookmark file (R59: two bookmark files in one directory share the
/// state file's path, never its base).
fn read_state(
    files: &FileAccess,
    file: &Path,
    server: &str,
    bookmarks: Option<&str>,
) -> Result<Option<State>, String> {
    match files.read(file, STATE_LIMIT) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8".to_owned())?;
            let state = State::from_text(&text)?;
            // spec: packages/bookmark#R59
            let ours = state.file.is_none() || state.file.as_deref() == bookmarks;
            Ok((state.server == server && ours).then_some(state))
        }
        Err(error) if error.kind == edom_api::fs::FsErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.message),
    }
}

/// The file's body as XBEL text, opened with the passphrase if the sync is encrypted. A
/// plain file while encryption is on is taken only for a first sync, floccus's switch to
/// encryption (R50), and is then written back encrypted (the second of the pair says so);
/// with a base it may be a server's own, put in place of the encrypted one.
fn open_body(
    config: &SyncConfig,
    passphrase: Option<&str>,
    body: &[u8],
    has_base: bool,
) -> Result<(String, bool), String> {
    let text = String::from_utf8(body.to_vec()).map_err(|_| "it is not UTF-8".to_owned())?;
    match passphrase {
        Some(passphrase) => match crypt::open_file(passphrase, &text, &config.file_name) {
            Opened::Text {
                encrypted: false, ..
            } if has_base => Err("it is not encrypted, though bookmark-sync-encrypted is on \
                 (delete the last sync's state to take it as it is)"
                .to_owned()),
            Opened::Text { text, encrypted } => Ok((text, !encrypted)),
            Opened::WrongPassphrase => Err("it is encrypted and the passphrase does not open it \
                 (M-x bookmark-sync-set-passphrase)"
                .to_owned()),
            Opened::Unreadable => Err("it is neither XBEL nor encrypted".to_owned()),
        },
        None if crypt::looks_encrypted(&text) => Err(
            "it is encrypted: (setopt edom-bookmark-sync-encrypted #t) and give the passphrase \
             with M-x bookmark-sync-set-passphrase"
                .to_owned(),
        ),
        None => Ok((text, false)),
    }
}

/// Run one sync.
pub(crate) fn run(
    job: Job,
    net: &NetAccess,
    files: &FileAccess,
    secrets: &Arc<dyn Secrets>,
) -> Outcome {
    let config = &job.config;
    let password = match &config.user {
        Some(_) => match secrets.read(&config.password_account()) {
            Ok(Some(password)) => Some(password),
            Ok(None) => {
                return Outcome::Failed(
                    "no password for the WebDAV server yet: M-x bookmark-sync-set-password"
                        .to_owned(),
                )
            }
            Err(why) => return Outcome::Failed(format!("the password was not read: {why}")),
        },
        None => None,
    };
    let passphrase = if config.encrypted {
        match secrets.read(&config.passphrase_account()) {
            Ok(Some(passphrase)) => Some(passphrase),
            Ok(None) => {
                return Outcome::Failed(
                    "the file is to be encrypted and there is no passphrase yet: \
                     M-x bookmark-sync-set-passphrase"
                        .to_owned(),
                )
            }
            Err(why) => return Outcome::Failed(format!("the passphrase was not read: {why}")),
        }
    } else {
        None
    };
    let server = config.url.to_string();
    let base = match (job.state, &job.state_file) {
        (Some(state), _) if state.server == server => Some(state),
        (_, Some(file)) => match read_state(files, file, &server, job.bookmark_file.as_deref()) {
            Ok(state) => state,
            Err(why) => {
                return Outcome::Failed(format!(
                    "the last sync's state in {} was not read ({why}); nothing was changed",
                    file.display()
                ))
            }
        },
        _ => None,
    };
    // A missing bookmark file is no bookmarks (R2), not every synced one deleted here: with
    // a base that holds entries the sync stops.
    // spec: packages/bookmark#R60
    if job.file_missing && base.as_ref().is_some_and(|b| !b.entries.is_empty()) {
        return Outcome::Failed(format!(
            "the bookmarks in {} are gone; nothing was changed (delete {} to start over)",
            job.bookmark_file.as_deref().unwrap_or_default(),
            job.state_file.as_deref().map_or_else(
                || "the sync's state".to_owned(),
                |f| f.display().to_string()
            )
        ));
    }
    let dav = Dav::new(
        net,
        &config.url,
        config.user.as_deref(),
        password.as_deref(),
    );
    let failed = |error: DavError| match error {
        DavError::Locked => Outcome::Locked,
        other => Outcome::Failed(other.to_string()),
    };

    // Without the lock first: most syncs find nothing to do.
    let body = match dav.get_file() {
        Ok(body) => body,
        Err(error) => return failed(error),
    };
    if body.is_none() && base.is_some() {
        return Outcome::Failed(gone(job.state_file.as_deref()));
    }
    if let Some(base) = &base {
        let digest = body.as_deref().map(sha256_hex).unwrap_or_default();
        let mut here: Vec<(&str, &str)> = job
            .local
            .iter()
            .map(|l| (l.name.as_str(), l.url.as_str()))
            .collect();
        let mut then: Vec<(&str, &str)> = base
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.url.as_str()))
            .collect();
        here.sort_unstable();
        then.sort_unstable();
        if digest == base.digest && here == then {
            return Outcome::Unchanged;
        }
    }

    if let Err(error) = dav.lock(SystemTime::now()) {
        return failed(error);
    }
    let outcome = locked_sync(
        &job.local,
        &job.names,
        base,
        config,
        passphrase.as_deref(),
        &dav,
        job.state_file.as_deref(),
        job.bookmark_file.clone(),
    );
    let unlocked = dav.unlock();
    let (state, mut merged) = match outcome {
        Ok(done) => done,
        Err(error) => return failed(error),
    };
    if let Err(error) = unlocked {
        merged.notes.push(format!(
            "The lock file on the server was not removed ({error}); floccus takes it over \
             after 15 minutes"
        ));
    }
    // Not written here: the editor writes the state once the outcome is applied and the
    // bookmark file written (R58).
    // spec: packages/bookmark#R58
    Outcome::Merged {
        ops: merged.ops,
        state,
        first: merged.first,
        notes: merged.notes,
        summary: merged.summary,
    }
}

struct Done {
    ops: Vec<LocalOp>,
    first: bool,
    notes: Vec<String>,
    summary: Option<String>,
}

/// Why a sync with a base fails when the server answers `404` for the file (R49): the
/// file may be lost, or `bookmark-sync-file` mistyped, and taking it for an empty file
/// would delete here every bookmark the base holds.
fn gone(state_file: Option<&Path>) -> String {
    let state = state_file.map_or_else(
        || "the sync's state".to_owned(),
        |file| file.display().to_string(),
    );
    format!(
        "the server's bookmark file is gone; nothing was changed (delete {state} to start over)"
    )
}

/// The part of a sync that holds the lock: read again, merge, write.
#[allow(clippy::too_many_arguments)]
fn locked_sync(
    local: &[Local],
    names: &[String],
    base: Option<State>,
    config: &SyncConfig,
    passphrase: Option<&str>,
    dav: &Dav<'_>,
    state_file: Option<&Path>,
    bookmark_file: Option<String>,
) -> Result<(State, Done), DavError> {
    let body = dav.get_file()?;
    // A plain file taken while encryption is on is written back encrypted (R50).
    let mut reseal = false;
    let mut remote = match &body {
        Some(body) => {
            let (text, plain) =
                open_body(config, passphrase, body, base.is_some()).map_err(|why| {
                    DavError::Other(format!(
                        "the server's bookmark file was not read: {why}; nothing was changed"
                    ))
                })?;
            reseal = plain;
            xbel::parse(&text).map_err(|why| {
                DavError::Other(format!(
                    "the server's bookmark file was refused: {why}; nothing was changed"
                ))
            })?
        }
        None if base.is_some() => return Err(DavError::Other(gone(state_file))),
        None => Xbel::default(),
    };
    // New ids must be unique in the file (R53): at most one per bookmark sent, per folder
    // made and per bookmark of the file without one.
    let unnumbered = remote.marks().iter().filter(|m| m.id.is_none()).count();
    let wanted = (local.len() + config.folder.len() + unnumbered) as u64;
    if remote.ids_left() == 0 || remote.ids_left() < wanted {
        return Err(DavError::Other(
            "the server's bookmark file was refused: its ids are used up (the highest is \
             too large for new ones); nothing was changed"
                .to_owned(),
        ));
    }
    let skipped = remote
        .marks()
        .iter()
        .filter(|m| !super::merge::is_web(&m.url))
        .count();
    let first = base.is_none();
    let merged = merge(
        base.as_ref().map(|b| b.entries.as_slice()),
        local,
        names,
        &mut remote,
        &config.folder,
    );
    let digest = if merged.remote_changed || reseal {
        let text = xbel::write(&remote);
        let (bytes, content_type) = match passphrase {
            Some(passphrase) => (
                crypt::seal_file(passphrase, &text).map_err(DavError::Other)?,
                "application/json",
            ),
            None => (text, "application/xml"),
        };
        let bytes = bytes.into_bytes();
        let digest = sha256_hex(&bytes);
        dav.put_file(bytes, content_type)?;
        digest
    } else {
        body.as_deref().map(sha256_hex).unwrap_or_default()
    };
    let added_here = merged
        .ops
        .iter()
        .filter(|op| matches!(op, LocalOp::Add { .. }))
        .count();
    let removed_here = merged
        .ops
        .iter()
        .filter(|op| matches!(op, LocalOp::Remove { .. }))
        .count();
    let changed_here = merged.ops.len() - added_here - removed_here;
    let mut said = Vec::new();
    for (n, what) in [
        (added_here, "added here"),
        (changed_here, "changed here"),
        (removed_here, "deleted here"),
        (merged.sent, "sent to the server"),
        (merged.deleted_there, "deleted on the server"),
    ] {
        if n > 0 {
            said.push(format!("{n} {what}"));
        }
    }
    let mut notes = merged.notes;
    if first && skipped > 0 {
        notes.push(format!(
            "{skipped} bookmark{} on the server {} not a web address (javascript:, place:, ...): \
             kept there, not shown here",
            plural(skipped),
            if skipped == 1 { "is" } else { "are" }
        ));
    }
    let summary = (!said.is_empty()).then(|| format!("Bookmarks synced: {}", said.join(", ")));
    Ok((
        State {
            server: config.url.to_string(),
            file: bookmark_file,
            digest,
            entries: merged.base,
        },
        Done {
            ops: merged.ops,
            first,
            notes,
            summary,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/bookmark#R27
    #[test]
    fn the_state_survives_its_text() {
        let state = State {
            server: "https://dav.test/bookmarks.xbel".to_owned(),
            file: Some("/home/me/bookmarks".to_owned()),
            digest: "ab".to_owned(),
            entries: vec![BaseEntry {
                id: Some("3".to_owned()),
                name: "A \"q\"".to_owned(),
                url: "https://a.test/".to_owned(),
                title: "A".to_owned(),
            }],
        };
        assert_eq!(State::from_text(&state.to_text()).unwrap(), state);
        assert!(State::from_text("{\"edom-bookmark-sync\": 9}").is_err());
        assert!(State::from_text("[]").is_err());
    }
}
