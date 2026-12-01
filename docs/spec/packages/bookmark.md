# The bookmark package

The package `bookmark` (`packages/bookmark`) keeps names for places to come back to, as
Emacs's bookmark.el: pages by URL and files by line, with Firefox-style keywords; it
imports Zen's, Firefox's and Emacs's bookmarks, exports Netscape HTML, and syncs two ways
with floccus's XBEL file over WebDAV (decisions 0024, 0025, 0031, 0034, 0136; BM-0001,
BM-0002; WV-0034, WV-0055).

## 1. Scope

In scope: the bookmark model; the bookmark file and its format; setting, jumping, renaming,
deleting; the list buffer and its text editing; keywords and the URL prompt's candidates;
imports; export; the floccus sync (settings, secrets, WebDAV, lock, encryption, XBEL,
three-way merge, state file, thread).

Not in scope: `browse-url` and how a keyword URL is expanded (`edom_api::keyword_url`, the
core's); the Keychain itself (the core's `Secrets` service); web profiles.

## 2. Terms

- **Bookmark**: a name (unique, trimmed, non-empty), a place, and an optional keyword.
- **Place**: `Page { url, title, private }` (URL kept whole, query and fragment included;
  `private`: set on a page of the private profile), or `File { path, line }` (absolute
  path; line counted from 1).
- **Keyword**: one word, no white space; at most one bookmark has a given keyword, compared
  ASCII case-insensitively; only pages have one.
- **List order**: the file's order; a newly set bookmark goes first; imports go after, in
  their source's order, unless reordered by hand.
- **Synced bookmark**: a page bookmark, not private, with an `http:` or `https:` URL.
- **Base**: what both sides held after the last sync: per bookmark its file id, its name
  here, its URL and its title on the server.

## 3. Interface

Manifest: `bookmark`, on by default; programs `sqlite3`; paths: the bookmark file and the
sync's state beside it, and the browser profiles and Emacs files it is asked to import.

| Setting | Kind | Default | Set by |
|---|---|---|---|
| `bookmark-default-file` | path | nil (then `bookmarks` in the session's user-data directory, else memory only) | any setter |
| `bookmark-sync-url` | string | nil (sync off; `"off"` also off) | any setter |
| `bookmark-sync-user` | string | nil | any setter |
| `bookmark-sync-file` | string | nil (`bookmarks.xbel` below a folder URL) | any setter |
| `bookmark-sync-folder` | string `"A/B"` | nil (the file's root) | any setter |
| `bookmark-sync-interval` | int, minutes > 0 | 15 | any setter |
| `bookmark-sync-encrypted` | bool | `#f` | any setter |

Commands (all `external` unless marked):

| Command | Keys |
|---|---|
| `bookmark-set` | `C-x r m` (`global`); `SPC b m` (leader) |
| `bookmark-jump` | `C-x r b` (`global`); `b` (web normal); `SPC RET` (leader) |
| `bookmark-delete` | `SPC b M` (leader) |
| `bookmark-rename` | none |
| `bookmark-bmenu-list` (`local`) | `C-x r l` (`global`) |
| `bookmark-import-zen`, `bookmark-import-firefox`, `bookmark-import-emacs` | none |
| `bookmark-export` | none |
| `bookmark-sync`, `bookmark-sync-set-password`, `bookmark-sync-set-passphrase` | none |

In the list buffer `*Bookmarks*` (major mode `bookmark-bmenu-mode`, parent
`tabulated-list-mode`, name `Bookmark Menu`), layers `bookmarks` (all states; alias
`bookmark-bmenu-mode-map`), `bookmarks/normal`, `bookmarks/emacs`, and `bookmark-edit`
while its cells are edited:

| Command | `bookmarks` | `bookmarks/normal` | `bookmarks/emacs` | `bookmark-edit` |
|---|---|---|---|---|
| `bookmark-list-jump` | `RET` | | | |
| `bookmark-list-jump-other-window` | `o` | | | |
| `bookmark-list-delete` | | | | |
| `bookmark-list-flag-deletion` (`local`) | `d` | | | |
| `bookmark-list-unflag` (`local`) | `u` | | | |
| `bookmark-list-execute-deletions` | `x` | | | |
| `bookmark-list-rename` | `r` | | | |
| `bookmark-list-set-keyword` | | `K` | `k` | |
| `bookmark-list-edit-place` | `e`, `R` | | | |
| `bookmark-list-copy-url` (`local`) | `w` | | | |
| `bookmark-list-move-up` | `M-<up>` | `C-k` | `M-p` | |
| `bookmark-list-move-down` | `M-<down>` | `C-j` | `M-n` | |
| `bookmark-list-next-line` / `-previous-line` (`local`) | | | `n` / `p` | |
| `bookmark-edit` (`local`) | `C-x C-q` | | | |
| `bookmark-edit-insert` (`local`) | | `i` | | |
| `bookmark-edit-finish` | | | | `C-c C-c`, `C-x C-q` |
| `bookmark-edit-abort` (`local`) | | | | `C-c C-k`, `C-c ESC` |

Events used: `BackgroundPoll`. Services provided: `UrlKeywords` (keyword → URL of each page
bookmark with one), `UrlCandidates` (name, URL, title of each page bookmark),
`PreviewPlace` (a file bookmark's file and line, for the `bookmarks` category).

Rust: traits `BookmarkCommands`, `BookmarkEdit`, `BookmarkImport`, `BookmarkExport`,
`BookmarkSync`; `Bookmark`, `BookmarkPlace`; `BOOKMARKS_VERSION = 3`,
`BOOKMARK_FILE_LIMIT` (4 MiB), `BOOKMARK_ERROR = "bookmark-error"`,
`BOOKMARK_SYNC_ERROR = "bookmark-sync-error"`, `BOOKMARK_SYNC_INTERVAL` (15 min),
`BOOKMARK_SYNC_DEBOUNCE` (5 s), `BOOKMARK_SYNC_STATE_FILE = "bookmark-sync-state"`,
`FLOCCUS_FILE_NAME = "bookmarks.xbel"`.

Functions of the registry (edom decision 0184), by bookmark.el's names, which any language
calls: `bookmark-all-names`, `bookmark-get-filename`, `bookmark-location` (R73 to R75).

### bookmark.el's options and hooks

The audit of step 11 of edom's package model (2026-11-30): each user option and hook of
Emacs's bookmark.el, as its manual and docstrings describe them, and what this package does
about it. **Provided** names edom's equivalent (an upstream option is an alias of it through
the manifest's feature `bookmark`, edom design §8.7); **hard-coded** says what the package
does instead, on purpose; **out** says why there is nothing.

| Option or hook | Status | What edom does, or why not |
|---|---|---|
| `bookmark-default-file` | provided | `edom-bookmark-default-file` (R1), the feature's alias |
| `bookmark-bmenu-mode-hook` | provided | the core runs a major mode's `MODE-hook` for `bookmark-bmenu-mode` as for any mode |
| `bookmark-after-jump-hook` | out | no hook runs after a jump; a jump opens a page or visits a file's line (R8) and the core's own hooks of those run |
| `bookmark-load-hook`, `bookmark-exit-hook` | out | obsolete in Emacs; the file is read when the package is enabled (R2) and written at every change (R3), so nothing waits for quitting |
| `bookmark-edit-annotation-mode-hook` | out | no annotations (below) |
| `bookmark-save-flag` | hard-coded | `t`'s behaviour, stricter: the whole list is written after every change (R3), so the file and the sync never lag the list |
| `bookmark-version-control` | hard-coded | one backup of what was there, written atomically (R3); no numbered backups |
| `bookmark-watch-bookmark-file` | hard-coded | nil: the file is read when the package is enabled and when the setting changes (R2); changes from elsewhere come through the sync (R21) |
| `bookmark-use-annotations`, `bookmark-automatically-show-annotations` | out | bookmarks have no annotation text; a candidate's annotation is its place (R8's prompt) |
| `bookmark-completion-ignore-case` | hard-coded | the core's completion decides how names match |
| `bookmark-sort-flag` | hard-coded | the list's order (section 2): newest first, then as reordered by hand (R11), never sorted |
| `bookmark-menu-length` | out | no menu bar |
| `bookmark-search-delay` | out | no incremental search of the list; the prompt filters names |
| `bookmark-set-fringe-mark`, `bookmark-fringe-mark` | out | no fringe mark on a bookmarked line |
| `bookmark-bmenu-buffer` | hard-coded | `*Bookmarks*` (`BOOKMARKS_BUFFER`) |
| `bookmark-bmenu-use-header-line` | hard-coded | a two-line header in the buffer (R10) |
| `bookmark-bmenu-file-column`, `bookmark-bmenu-toggle-filenames` | hard-coded | the place column is always shown, laid out as a tabulated list |
| `bookmark-menu-confirm-deletion` | hard-coded | nil: `x` deletes the flagged bookmarks without a further question (R10) |

Totals: 2 provided, 9 hard-coded, 7 out (rows; the functions of R73 to R75 besides).

## 4. Behaviour

### The file

- **R1.** The bookmark file MUST be `bookmark-default-file` (`~/` expanded) when set and not
  blank, else `bookmarks` in the session's user-data directory, else none (bookmarks last
  until edom quits).
- **R2.** It MUST be read when the package is enabled and when the setting changes: at most
  4 MiB, UTF-8. A missing file holds no bookmarks. A file that cannot be read, is not UTF-8,
  does not parse, or has a higher version MUST NOT be written over for the rest of the
  session, and the error says
  `The bookmarks in PATH were not read: WHY; they are kept as they are and new ones last until edom quits`.
- **R3.** After every change the whole list MUST be written, privately (mode 0600),
  atomically, keeping a backup of what was there; missing parent directories are made.
- **R4.** The file MUST be written in the grammar of section 5 (version 3); versions 1 and 2
  MUST be read (their `folder` and `tags` fields passed over) and written as version 3 at the
  next change. Unknown fields are passed over; a record without a name, or without both a
  `url` and a `file`, is left out; a `line` below 1 is read as 1.

### Setting, jumping, renaming, deleting

- **R5.** `bookmark-set` on a web page MUST keep its URL and title (name offered: the title,
  else the URL); on a file, its path and the 1-based line of point (name offered: the file
  name). On an extension's own page: `bookmark-error`
  `An extension's own page cannot be bookmarked`; elsewhere:
  `Only pages and files can be bookmarked; this buffer is neither`.
- **R6.** On a page of the private profile, `bookmark-set` MUST first ask
  `Bookmark a private page? Its address will be saved to disk: URL (yes or no) `, answerable
  only by the owner's keys; anything but `yes` says `Not bookmarked`.
- **R7.** Storing under a name MUST trim it (empty: `bad-input` `A bookmark needs a name`),
  replace a bookmark of that name (keeping its keyword when both are pages), put the new one
  first, write the file, and say `Bookmarked NAME: PLACE` or `Replaced NAME: PLACE`.
- **R8.** `bookmark-jump` MUST open a page as `browse-url` does, in the profile of the page
  jumped from, or the private profile if the bookmark is private; a file is visited at its
  line. With no bookmarks: `There are no bookmarks`. Unknown name: `No bookmark NAME`.
- **R9.** `bookmark-rename OLD NEW` replaces a bookmark already called NEW, says
  `Renamed bookmark OLD to NEW`; `bookmark-delete` says `Deleted bookmark NAME`.

### The list and its editing

- **R10.** `*Bookmarks*` MUST show one row per bookmark in list order below a 2-line header;
  `d` flags a row (`D` at its start) and moves on, `u` unflags, `x` deletes the flagged (none:
  `(No deletions requested)`); flags only stay on bookmarks that still exist.
- **R11.** `bookmark-list-move-up`/`-down` MUST move the bookmark by the count and keep the
  order in the file.
- **R12.** A place typed (`bookmark-list-edit-place`, or a cell) MUST be an `http`, `https`
  or `file` URL (other schemes: `SCHEME: URLs are not kept; ...`), kept as typed; a host
  without a scheme on the owner's own network (`.local`, `.internal`, private addresses,
  `localhost`: the core's `is_local_host`, one list for the two) is taken as `http://`.
- **R13.** A keyword set MUST be one word (`A keyword is one word, typed before the words it
  takes: K`), not another bookmark's in any case (`The keyword K is NAME's`), and only on a
  page (`Only a page's bookmark has a keyword`); an empty one removes it.
- **R14.** `bookmark-edit` MUST make the list editable as text, one line per bookmark,
  `NAME | URL` or `NAME | file:LINE`; `bookmark-edit-finish` checks every line and applies all
  or nothing (the message names the wrong line and why), then writes the file;
  `bookmark-edit-abort` drops the edits.

### Imports

- **R15.** Each import MUST read on a worker thread, say what it found and what it skipped
  (by reason: a scheme edom does not open, duplicates, live-folder items, empty tabs, an
  Emacs handler edom has nothing like, unreadable records), and keep nothing until the owner
  says yes. Importing again MUST merge: a page of the same URL, or a file bookmark of the same
  file and name, is updated, not added twice. The other program's files MUST only be read.
- **R16.** Zen and Firefox: the profile is under
  `~/Library/Application Support/zen/Profiles` or `.../Firefox/Profiles` (or given); its
  `places.sqlite` and its write-ahead log (each at most 1 GiB) are copied to a directory of
  edom's own and the copy is read by `/usr/bin/sqlite3 -init /dev/null -safe -readonly -json`
  through the choke point (output at most 256 MiB). Bookmarks come as one flat list in folder
  order, with keywords that have no POST data. Zen adds its Essentials and pinned tabs,
  workspace by workspace, from `zen-sessions.jsonlz4` (at most 64 MiB; content at most
  512 MiB).
- **R17.** `mozlz4` MUST be read as the magic `mozLz40\0`, a 4-byte little-endian size, and
  one LZ4 block that decodes to exactly that size; anything else is refused.
- **R18.** Emacs: bookmark.el's file (`~/.emacs.d/bookmarks`, else
  `~/.config/emacs/bookmarks`, or the file given) and `eww-bookmarks` beside it are read as
  data only (strings, symbols, numbers, dotted lists; nesting at most 200), at most 16 MiB;
  a file bookmark's position becomes the line of its front-context text in the file (read up
  to 16 MiB), else of the position, else line 1.

### Export

- **R19.** `bookmark-export` MUST write, privately, the Netscape bookmark HTML: the
  `<!DOCTYPE NETSCAPE-Bookmark-file-1>` header, a comment, the charset `META`, `TITLE` and
  `H1` `Bookmarks`, then `<DL><p>` with one `<DT><A HREF="URL"[ SHORTCUTURL="K"]>NAME</A>`
  per bookmark in list order, `&`, `<`, `>`, `"` escaped; a file bookmark as its `file:` URL;
  private bookmarks left out (and counted in the message). An existing file is asked about
  first (`PATH exists; replace it? (yes or no) `).

### Sync

- **R20.** The sync MUST be off while `bookmark-sync-url` is unset or `off`. A URL MUST be
  `https:` or loopback, with no query, fragment or user name; a URL ending in `/` names a
  folder holding `bookmark-sync-file` or `bookmarks.xbel`; `bookmark-sync-file` MUST NOT
  start with `/`; the interval MUST be a whole number of minutes above 0. A wrong value is
  refused and the old one kept.
- **R21.** One thread per configuration MUST sync: at start, 5 s after a change here (not a
  change the sync made), every interval, and on `bookmark-sync` (`Syncing the bookmarks...`;
  off: `bookmark-sync-error` naming the settings that turn it on). The editor's thread only
  takes a copy of the bookmarks and applies the changes that come back; network, Keychain,
  encryption, merge and state file are on the thread.
- **R22.** WebDAV MUST use plain `GET`/`PUT`/`DELETE`, no redirects, 30 s per exchange, basic
  authentication with the user and the Keychain password. floccus's lock is `FILE.lock`:
  `404` is free and the sync `PUT`s it (`text/html`,
  `<html><body>I am a lock file</body></html>`) and `DELETE`s it when done; `200` is another
  device syncing (tried again in 60 s) unless its `Last-Modified` is more than 15 minutes old,
  when it is taken over; a `PUT` of the lock answered `423` or `409` is a lock too. `401` or
  `403`: `the server refused the user name or password`.
- **R23.** An encrypted file MUST be the JSON `{"ciphertext", "salt"}` (salt: 64 random bytes,
  lower-case hex) or, from older floccus, bare base64 salted with the file name;
  ciphertext = base64(IV(16) ‖ AES-256-GCM ciphertext ‖ tag(16)), key =
  PBKDF2-HMAC-SHA-256(passphrase, salt string, 250 000 iterations, 32 bytes). Written files
  use the JSON form with a new salt and IV.
- **R24.** XBEL MUST be read with a size limit of 16 MiB, at most 2 000 000 nodes, folder depth
  at most 64, and no DTD internal subset (floccus's DOCTYPE line is passed over). Only
  `bookmark` (`href`, `id`, `title`) and `folder` (`id`, `title`) are kept; the highest id is
  kept in the comment `<!--- highestId :N: for Floccus bookmark sync browser extension -->`,
  and new ids are above every id and that number. Titles are written with markup and control
  characters escaped.
- **R25.** The merge MUST pair a bookmark here with the base by name, then URL; one of the file
  by id, then URL; then, for each: same/same keep; same here, changed there: take the
  server's; same here, gone there: delete here; changed here, same there: send it; changed
  both: the server's wins, said; changed here, gone there: keep and send again, said; gone
  here, same there: delete on the server; gone here, changed there: put back here, said; gone
  both: forget. New on one side is added to the other; new on both with the same URL is one
  bookmark under the server's title; names taken here are made unique. Additions go to
  `bookmark-sync-folder` (made if missing); folders, non-web bookmarks and anything not shown
  MUST never be changed or deleted.
- **R26.** Only synced bookmarks take part; file bookmarks, private bookmarks and keywords
  stay here; a bookmark's name here is its title there.
- **R27.** The base MUST be kept in `bookmark-sync-state` beside the bookmark file (section 5),
  at most 32 MiB read; a state of a newer version is not read.
- **R28.** `bookmark-sync-set-password` and `-set-passphrase` MUST read the secret without
  showing it and keep it in the Keychain under `bookmark-sync password USER@ORIGIN` /
  `bookmark-sync passphrase URL`, never in a file, log or `*Messages*`, then sync. Without a
  configuration: `Set the bookmark sync up first: (setopt bookmark-sync-url URL)`; the
  password without a user: `The bookmark sync has no user: ...`.
- **R29.** A failure MUST be said once, not every interval, unless `bookmark-sync` asked.
- **R30.** The sync's settings MUST be kept across disabling and enabling the package.

### Lifecycle

- **R31.** Disabled, the URL prompt has no bookmarks and no keywords; enabled again they come
  back.

### Settled cases

- **R32.** The sync's settings MUST be checked by their kinds (`Str`, `Int`, `Bool`) before
  the sync sees them: an integer for `bookmark-sync-url`, `-user`, `-file` or `-folder` is
  refused, and nil is unset (for `bookmark-sync-url`, the sync off). R20's checks come after.
- **R33.** The writer MUST put each record on one line starting with `(bookmark` and escape
  newlines in strings, so the only lines it writes that start with `;;` are comments; R4's
  dropping of `;;` lines applies to every line, so in a file edited by hand a line of a
  record that starts with `;;` is dropped too.
- **R34.** The package is `bookmark` (decision 0138), its file's setting `default-file`
  (`bookmark-default-file`, decision 0133); the evil leader keys it binds are `SPC RET`,
  `SPC b m` and `SPC b M` only.

### The file, hardened (second pass)

- **R35.** The file's head and version MUST be the file format's, never derived from the
  package's or crate's name: the writer MUST write `(edom-bookmarks (version 3)`, and the
  reader MUST accept every head a build has written (`edom-bookmarks`, `edom-bookmark`).
  Renaming the package MUST NOT change a byte the writer writes. (Regression: the rename to
  `bookmark` made one build write `edom-bookmark`, and the next refused it; 9ede0dcc.)
- **R36.** Reading MUST give a list that keeps the model's invariants whatever the file
  holds: a name is trimmed, and a record whose name is then empty is left out; of records
  with the same name the first is kept and the rest left out; a `keyword` on a file record,
  one with white space, or one another kept record already has (ASCII case-insensitive) is
  dropped; a `line` that is not an integer or is below 1 is 1.
- **R37.** A value of `bookmark-default-file` whose file is unreadable (R2) MUST leave a
  state that writes somewhere or says it does not: (a) set while the package runs, the value
  is refused (`spec/packages/api.md#R24`) and the package's state MUST be exactly as before
  the attempt (the old file's list, written at the next change); (b) handed over at enable
  (an init file's `setopt`), the package MUST still enable, the error is said once, and
  changes last until edom quits (R2). In no case may a change be dropped while the file the
  setting names now is writable.
- **R38.** A change whose written text would be larger than `BOOKMARK_FILE_LIMIT` (4 MiB)
  MUST be refused with `bookmark-error`
  `The bookmarks would take more than 4 MiB; nothing was changed` and the list left as it
  was; an import or a sync apply that would pass it is refused whole (the sync's base is not
  advanced). What edom writes it MUST be able to read back.
- **R39.** A write that fails (`Cannot make DIR: ...`, `Cannot write PATH: ...`) MUST leave the
  file as it was (old bytes or new, never part) and the change in memory; the next change
  writes the whole list again. Backups `PATH.bak.1` to `.bak.3` are kept as FILES-0017 says
  (`spec/core/files.md`).

### The list's text editing, hardened

- **R40.** `bookmark-edit-finish` MUST pair each line with the bookmark it was made from at
  `bookmark-edit` (by position in the edited text), and apply every pairing at once: names may
  be swapped or rotated among the edited lines, and no bookmark's place, keyword or flag may
  move to another. After the edit the names MUST be unique (else nothing changes:
  `Line N: two bookmarks are called NAME`).
- **R41.** A bookmark deleted or renamed by another source (the sync, a command) between
  `bookmark-edit` and `bookmark-edit-finish` MUST NOT be recreated or overwritten by its line;
  the message counts those lines (`N lines were of bookmarks changed meanwhile; they were
  left as they are`, or `1 line was of a bookmark changed meanwhile; it was left as it is`,
  after `Changed N bookmarks`). A bookmark counts as changed meanwhile when it is no longer
  exactly as it was at `bookmark-edit` (name, place, keyword). Bookmarks added meanwhile
  are kept.

### Imports, hardened

- **R42.** Each import MUST bound what it reads: the profile directory listing at 10 000
  entries; `places.sqlite` and its `-wal` at 1 GiB each; `sqlite3`'s output at 256 MiB, past
  which the import fails `/usr/bin/sqlite3 printed more than 256 MiB`, the program is killed
  and nothing is kept; `sqlite3`'s run at 120 seconds, past which it is killed and the
  import fails `/usr/bin/sqlite3 took more than 120 seconds`; Zen's sessions file at 64 MiB and its content at 512 MiB; an Emacs file at
  16 MiB, each file a position is looked up in at 16 MiB. An import that fails keeps nothing
  and says `Bookmarks not imported: WHY`.
- **R43.** The copy of a profile MUST be in a new directory made for that import (its name
  not in use, mode 0700), the files 0600, and the directory MUST be removed whether the read
  succeeded or not; the browser's own files are only read.
- **R44.** Imports MAY read in parallel; their questions MUST be asked one at a time, in the
  order the reads finished, only while no prompt is open, answerable only by the owner's
  keys. A `yes` merges into the list as it is when answered (R15), with R36's invariants: a
  name made unique (`NAME<2>`, newlines made spaces, empty as `bookmark`), an imported keyword
  that is one word taking it from any other bookmark that held it (said in the message), one
  with white space dropped.

### Sync, hardened

- **R45.** While the bookmark file is kept as it is (R2), the sync MUST NOT start a job (no
  `GET`, no `PUT`, no `DELETE`); `bookmark-sync` says `bookmark-sync-error`
  `The bookmarks in PATH were not read, so they are not synced`. A list that failed to load
  MUST never be taken for a list the owner emptied.
- **R46.** The base MUST be that of the bookmark file and the server it was made with:
  changing `bookmark-default-file` MUST drop the base in memory (the next sync reads the
  state beside the new file); changing the URL drops it too (as now).
- **R47.** An outcome MUST be applied only if the configuration that started its job is the
  one in force when it arrives and the package was not disabled since; any other is dropped
  unapplied (what its thread wrote to the state file is for its own server, R27). At most
  one job per configuration runs at a time.
- **R48.** Changes the sync brings MUST be applied to the list as it is when they arrive: an
  update or a removal only to a bookmark that still has that name and that URL (else left to
  the next sync), an addition under a name made unique; the state follows a name made unique.
  The apply is not a change to sync (R21). Applying writes the file once (R3).
- **R49.** With a base, a server answering `404` for the file MUST fail the sync
  (`the server's bookmark file is gone; nothing was changed (delete PATH-OF-STATE to start
  over)`) rather than delete here every bookmark the base holds; without a base, `404` is an
  empty file and the first sync writes it.
- **R50.** With `bookmark-sync-encrypted` on, a file that is plain XBEL MUST be accepted only
  when there is no base (floccus's switch to encryption), and is then written back
  encrypted; with a base it is refused (`it is not encrypted, though bookmark-sync-encrypted
  is on (delete the last sync's state to take it as it is)`), nothing changed. Without the passphrase an encrypted file is refused (R23), nothing changed.
- **R51.** Every exchange MUST read at most 16 MiB of body (`xbel::MAX_FILE_BYTES`); a longer
  one fails the sync, nothing changed; the lock is still deleted if it was taken. After the
  lock is taken it MUST be `DELETE`d whatever the merge or `PUT` came to.
- **R52.** A `200` for the lock with no `Last-Modified`, one that is not an IMF-fixdate, or one
  in the future, MUST count as another device's lock (tried again in 60 s), never as one left
  behind.
- **R53.** New XBEL ids MUST be unique in the file: when the highest id (in the file or its
  comment) is `i64::MAX`, or fewer ids are left above it than the sync could hand out (one
  per bookmark here, per folder of `bookmark-sync-folder` and per bookmark of the file
  without an id), the sync fails, nothing changed.
- **R54.** `bookmark-sync-file` MUST name a path below the URL's folder: a value with a scheme,
  a leading `/` or `//`, a `..` segment (`%2e` counting as `.`), `?`, `#`, `\` or a control
  character is refused (`bad-input`), and so is one the URL parser would resolve outside the
  folder or origin anyway, so the file and its lock always have the configured URL's origin
  and R20's `https:` check holds for the URL actually used.
- **R55.** The password MUST go only in the `Authorization` of exchanges with the origin it is
  kept for (`bookmark-sync password USER@ORIGIN`), never after a redirect (none is followed),
  never in a URL, and never in a message, log or the state file.
- **R56.** The settings `bookmark-default-file` and `bookmark-sync-url`, `-user`, `-file`,
  `-folder`, `-interval`, `-encrypted` MUST be the owner's to set: a value from a guarded
  package or from a remote-control client is refused `not-granted` and the old one kept (as
  `spec/packages/remote-control.md#R8`). Otherwise such code could have the package, which
  holds network and file access, send every bookmark to a server of its choosing or write
  the list to a path of its choosing.
- **R57.** A state file that cannot be read (not UTF-8, not JSON, no `edom-bookmark-sync`,
  newer version, over 32 MiB) MUST fail every sync with
  `the last sync's state in PATH was not read (WHY); nothing was changed` and MUST NOT be
  written over by the sync; deleting it starts over as a first sync.

### The base and the bookmark file, hardened (third pass)

- **R58.** The base kept on disk MUST never hold more than the bookmark file does: the state
  file MUST be written only after the outcome it records has been applied here and the
  bookmark file written (R3, R48), and the sync's thread MUST NOT write it. An outcome that
  is not applied (dropped, R47; refused, R38; the package disabled or edom quit before it
  arrived) or whose bookmark-file write failed (R39) MUST leave the state file as it was
  before the job. An older base is always safe: what the job sent is then new on both sides
  or gone on both (R25). A newer one is not: after a restart, what the server added and the
  file never got reads as "gone here, same there" and is deleted on the server, and what the
  server changed reads as "changed here" and is sent back as it was.
- **R59.** The state MUST name the bookmark file it is the base for (its absolute path, the
  field `"file"`), and a state of another bookmark file MUST NOT be read (the sync is then a
  first sync, which deletes nothing). Two bookmark files in one directory share the state
  file's path, never its base. A state without `"file"` (written before this rule) is taken
  as the base of the bookmark file it is beside.
- **R60.** With a base that holds entries, a bookmark file that is missing (which R2 reads as
  no bookmarks) MUST fail the sync, `the bookmarks in PATH are gone; nothing was changed
  (delete PATH-OF-STATE to start over)`, rather than delete on the server every bookmark the
  base holds: R49's rule for this side. A list the owner emptied is a file with no
  bookmarks, and syncs.

### The server's file, hardened (third pass)

- **R61.** The merge MUST change or delete only the very bookmark of the file it paired,
  never another that shares its id: a file may hold one id on several bookmarks (or on a
  bookmark and a folder), and a folder, a bookmark that is not a web address, or a web
  bookmark paired with nothing MUST NOT be changed or deleted because it shares an id with
  one that is (R25).
- **R62.** A bookmark of the file whose `href` holds a C0 control character, DEL or white
  space MUST NOT be shown here (it is taken as one that is not a web address: kept there,
  never changed), so that a synced URL's text here is one line and is the address the URL
  parser reads. (The parser drops tabs and newlines inside and trims spaces, so such an
  `href` passes an `http(s):` check while its text says something else.)
- **R63.** A name made from outside text (a server's title, R25; an imported name, R44) MUST
  be one line with no C0 or C1 control character, each made a space, then trimmed (empty:
  the URL, or `bookmark` for an import).

### The list, hardened (third pass)

- **R64.** `bookmark-edit` MUST NOT give a text that cannot be applied: since lines are paired
  with bookmarks by position (R40) and every line starting with `;;` is passed over, a
  bookmark whose name starts with `;;` MUST be refused at `bookmark-edit` as one with `|`
  is (`NAME starts with ;;, which marks a comment while they are edited: rename it first
  (r)`), and a line left as it was MUST NOT change its bookmark (a name shown on one line,
  R63, is not a rename).
- **R65.** A deletion flag MUST stay on the bookmark the owner flagged: when that bookmark is
  deleted, renamed or replaced by another source (the sync, a command, an import, R7, R9),
  the flag goes with it (dropped, or following the rename), and a bookmark that takes its
  name does not inherit it. `x` deletes only bookmarks the owner flagged.
- **R66.** The export's question (`PATH exists; replace it? (yes or no) `, R19) MUST be
  answerable only by the owner's keys, as R6's and R44's are.

### Hardening, third pass (2026-11-22)

Clocks, dates and the sync's thread:

- **R67.** A lock's age (R22, R52) MUST be measured on one clock: the server's `Date`
  header of the same `GET` answer less its `Last-Modified`, both the server's clock. Only
  an answer with no `Date` MAY fall back to this machine's wall time. This machine's clock
  running ahead of the server's by more than 15 minutes (a wrong clock, a machine woken
  from sleep before its clock is set) then never takes over a lock that floccus on another
  device holds now (two writers, and the later `PUT` silently drops the other's changes),
  and a clock set back never keeps a lock left behind looking fresh for good.
- **R68.** An HTTP date (R52) MUST be read with checked arithmetic and MUST be a date
  only when its day, hour, minute and second are in range and its year is 1970 to 9999;
  anything else is "not an IMF-fixdate" (R52: another device's lock). No date a server
  sends may make the sync's thread panic, and adding `LOCK_TIMEOUT` to it MUST be checked
  (`SystemTime + Duration` panics on overflow).
- **R69.** A panic in a sync (in `run`, the merge, the XBEL or the crypto) MUST be caught on
  the sync's thread and handed to the editor as that sync's failure (R29's `Bookmark sync:
  an internal error (logged)`), the thread going on to the next job; the editor MUST NOT
  stay "running" (`bookmark_sync_running`) for a job that will never answer. If the thread
  is gone, `bookmark-sync`, a change of settings, and `bookmark-sync-set-password` or
  `-set-passphrase` MUST say so (`Bookmark sync stopped: ...`) rather than drop the
  request; a secret handed to a thread that is gone MUST NOT be reported stored.
- **R70.** `bookmark-sync-interval` MUST be cut to `MAX_TIMER_SECONDS` (1,000,000,000 s)
  before it is made a `Duration` and added to the monotonic clock, as the core's waits are
  (`spec/core/files.md#R84`): the multiplication by 60 and the `Instant` addition MUST NOT
  overflow for any value the setting takes.
- **R71.** A lock that stays another device's for longer than `LOCK_TIMEOUT` plus one
  interval, judged by R67's clock, MUST be said once (`Bookmark sync: the lock file on the
  server has been held for N minutes; nothing is synced`), even when `bookmark-sync` was not
  asked: otherwise a lock no one will remove (a server whose `Last-Modified` never ages,
  R52) stops the sync for good with nothing said.

Upgrades and downgrades (fourth pass, 2026-11-22):

- **R72.** R4 passes unknown fields over and R3 writes the whole list, so an older build of
  the same file version drops on its first write any field a newer build added. A build
  that adds a field to a bookmark, or a meaning to an existing one, MUST therefore raise the
  file's version (R2 then keeps every older build from writing over it), unless losing the
  field loses nothing the owner set: `(private)` and `(keyword ...)` are of version 3, and a
  later privacy or sync field MUST come with version 4. The same holds for the sync state's
  `"edom-bookmark-sync"` number (R57) and every field it adds.

### Functions (audit, 2026-11-30)

What bookmark.el's users' code most often asks of the bookmarks, with bookmark.el's
argument and value shapes; a bookmark record is not taken, only its name (edom decision
0184; design §8.7). They change nothing (`pure`).

- **R73.** `bookmark-all-names` MUST give the bookmarks' names in list order, nil when
  there are none.
- **R74.** `bookmark-get-filename NAME` MUST give a file bookmark's absolute path, and nil
  for a page's. `bookmark-location NAME` MUST give a file bookmark's absolute path or a
  page's URL.
- **R75.** A name no bookmark has MUST fail with `bookmark-error` `Invalid bookmark NAME`;
  an argument that is not one string (or, for `bookmark-all-names`, any argument) with
  `bad-input`.

## 5. State and persistence

**The bookmark file** (`bookmarks`), UTF-8, mode 0600:

```
file      = comment "\n" "(edom-bookmarks (version 3)" { "\n  " bookmark } ")\n"
comment   = ";; edom's bookmarks (decision 0024). Written by edom."
bookmark  = "(bookmark " name ( page | file ) [ " " keyword ] ")"
name      = "(name " string ")"
page      = " (url " string ")" [ " (title " string ")" ] [ " (private)" ]
file      = " (file " string ")" " (line " integer ")"
keyword   = "(keyword " string ")"
```

`string` and `integer` are the protocol's s-expression atoms (`docs/reference/protocol.md`).
On reading, every line whose first non-blank characters are `;;` is dropped, the head may be
`edom-bookmarks` or `edom-bookmark` (written by one build), and the version must be at most 3.

**The sync state** (`bookmark-sync-state`, beside the bookmark file), one JSON line:
`{"edom-bookmark-sync": 1, "server": URL, "file": PATH, "digest": SHA-256-hex-of-the-file-bytes,
"entries": [{"id": ID|null, "name": ..., "url": ..., "title": ...}, ...]}`. `"file"` is the
bookmark file it is the base for (R59); it is written by the editor after the apply (R58).

**Export**: R19. **Keychain**: R28.

In memory: the list, whether the file is kept as it is, list rows and flags, the editing
state, imports waiting for an answer, and the sync's configuration, worker, base and last
error.

## 6. Errors

| Kind | Message | When |
|---|---|---|
| `bookmark-error` | `The bookmarks in PATH were not read: ...` | R2 |
| `bookmark-error` | `Cannot make DIR: ...`, `Cannot write PATH: ...` | R3, R19 |
| `bookmark-error` | `An extension's own page cannot be bookmarked`, `Only pages and files can be bookmarked; this buffer is neither` | R5 |
| `bookmark-error` | `No bookmark NAME`, `There are no bookmarks`, `No bookmark on this line`, `This is not the bookmark list` | R8 to R10 |
| `bookmark-error` | `Only a page's bookmark has a keyword` | R13 |
| `bookmark-error` | `The bookmarks are being edited already`, `There are no bookmarks to edit`, `The bookmarks are not being edited` | R14 |
| `bad-input` | `A bookmark needs a name`; keyword errors | R7, R13 |
| `bad-input` | `Not a URL: ...`, `The bookmark sync takes an https: URL, not URL`, the query/fragment/user error, the `sync-file` and interval errors | R20 |
| `bookmark-sync-error` | the sync's messages | R21, R28 |
| `bookmark-error` | `The bookmarks would take more than 4 MiB; nothing was changed` | R38 |
| `bad-input` | `Line N: ...`, `There are N bookmark lines and M bookmarks: ...`, `Line N: two bookmarks are called NAME` | R14, R40 |
| `bad-input` | `bookmark-sync-file` with a scheme, `//`, `..`, `?` or `#` | R54 |
| `not-granted` | `bookmark-NAME is the owner's to set ...` | R56 |
| `bookmark-sync-error` | `The bookmarks in PATH were not read, so they are not synced` | R45 |
| (message) | `Bookmark sync failed: WHY` (once per distinct WHY unless asked, R29); WHY among: `the server refused the user name or password`, `URL answered N (a redirect, ...)`, `METHOD URL answered N`, `the server's bookmark file was not read: ...; nothing was changed`, `the server's bookmark file was refused: ...; nothing was changed`, `the server's bookmark file is gone; nothing was changed ...` (R49), `the last sync's state in PATH was not read (...); nothing was changed` (R57), `no password for the WebDAV server yet: ...`, `the file is to be encrypted and there is no passphrase yet: ...` | R21 to R29, R49 to R57 |
| (message) | `Bookmarks not imported: WHY` | R15, R42 |
| (message) | `Bookmark sync failed: the bookmarks in PATH are gone; nothing was changed (delete PATH-OF-STATE to start over)` | R60 |
| `bookmark-error` | `Invalid bookmark NAME` | R75 |
| `bad-input` | `FUNCTION takes one argument, a bookmark's name`, `bookmark-all-names takes no argument` | R75 |
| `bookmark-error` | `NAME starts with ;;, which marks a comment while they are edited: rename it first (r)` | R64 |

## 7. Security

Runs as `bookmark`. Files through the broker; the bookmark file, the state and exports are
private. A private page's URL reaches disk only after the owner's typed `yes` (R6) and never
leaves in an export or a sync (R19, R26). The only program is the system's `sqlite3` by its
fixed path, read-only, safe mode, no init file, on a copy (R16). Imported Emacs files are
data, never evaluated (R18). The server's file is hostile input: bounded size, nodes and
depth, no entities (R24); the merge never deletes a folder or what it does not show (R25).
The network is `https:` (or loopback) only (R20); secrets live only in the Keychain (R28).

Attackers that reach the package, and what each cannot do:

- **The WebDAV server** (or whoever controls the file on it): its answers are bounded
  (16 MiB a body, R51; nodes, depth, no entities, R24); it cannot reach a non-web scheme into
  the list (R26, the hostile test), cannot make the sync follow it elsewhere (no redirects,
  R22, R55), cannot hold the sync forever with a lock that has no date (R52), cannot empty the
  list here by deleting the file (R49), and, with encryption on, cannot downgrade to a plain
  file it wrote once a base exists (R50). It cannot have a folder or a non-web bookmark
  changed or deleted by giving it a web bookmark's id (R61), nor bring a URL whose text is
  not the address it parses to (R62), nor a name with control characters (R63). A file too
  large to keep here (R38) is refused whole and leaves no base on disk that would delete it
  there after a restart (R58). It can still delete or change synced bookmarks by
  writing a valid file: that is what a sync is, and each such change is said (R25).
- **A guarded package or a remote-control client**: cannot point the bookmark file or the
  sync elsewhere (R56); cannot answer the private-page, import or export questions (owner's
  keys only, R6, R44); every command here is `external` but the list's local ones, so it runs
  none of them without the owner (`spec/security/principals.md`).
- **A browser profile or Emacs file the owner imports**: read as data on a copy, bounded
  (R42, R43), never run; `sqlite3` is fixed by path, `-safe -readonly -init /dev/null`.
- **The local file system**: an unreadable or newer bookmark file is never written over
  and never synced as empty (R2, R45); a corrupt state file stops the sync rather than being
  taken for a first sync (R57); a missing bookmark file beside a base is not an emptied list
  (R60); a state is only its own bookmark file's base (R59), and is never ahead of it,
  whatever crash, quit or disable comes between a job and its apply (R58).
- **The owner's own bookmarks are as trusted as the server.** A bookmark the sync brings
  is offered among the URL prompt's candidates like any other; it is the server's to name.

## 8. Performance

- **P1.** No sync work but a copy and an apply on the editor's thread (R21); measured by
  `nothing_waits_on_the_input_thread_and_a_change_syncs_soon` (the apply and snapshot times
  are kept as `last_apply`, `last_snapshot`).
- **P2.** Imports read on a worker thread (R15). Limits: R2, R16, R18, R24, R27, R38, R42,
  R51.
- **P3.** On the editor's thread an apply is linear in the bookmarks and the changes
  (`bookmark_sync_apply`), and the list is at most what 4 MiB of file holds (R38); the copy
  handed to a job is the synced bookmarks' names and URLs only. Unmeasured beyond P1's
  `measure_a_sync_of_two_thousand_bookmarks` (under `EDOM_TIMING`).
- **P4.** An import's `yes` (R44) MUST be linear on the editor's thread in the bookmarks
  found and the list (as P3's apply), and so MUST the count of those already in edom shown
  in its question; an import whose found bookmarks could not fit the file (R38) MAY be
  refused before merging. Unmeasured.

## 9. Conformance

Tests in `tests/bookmarks.rs` (B), `bookmarks_edit.rs` (E),
`bookmark_sync.rs` (S), and unit tests in `src/` (U).

| Rule | Test |
|---|---|
| R1 | B `a_page_is_bookmarked_by_its_title_and_the_file_comes_back` |
| R2 | B `a_file_that_cannot_be_read_is_not_written_over` |
| R3 | B `the_real_file_is_written_atomically_with_mode_0600` |
| R4 | U `lib.rs::bookmarks_survive_their_text`, `a_file_of_version_1_is_read`, `a_file_of_version_2_is_read_flat`; B `a_file_of_version_1_is_read_and_written_as_version_3`, `a_file_of_version_2_with_folders_and_tags_loads_flat`, `the_bookmarks_file_is_as_its_golden_says` |
| R5 | B `a_page_is_bookmarked_by_its_title_and_the_file_comes_back`, `only_pages_and_files_are_bookmarked` |
| R6 | B `a_private_page_asks_first_and_opens_private_again` |
| R7 | B `a_page_is_bookmarked_by_its_title_and_the_file_comes_back` |
| R8 | B `a_page_bookmark_opens_in_the_profile_it_is_jumped_from`, `jump_reads_a_name_with_annotations_and_goes_to_the_files_line`, `a_private_page_asks_first_and_opens_private_again` |
| R9 | B `rename_delete_and_the_list_buffer` |
| R10 | B `rename_delete_and_the_list_buffer`; E `bookmarks_are_reordered_in_the_list_and_flagged_for_deletion` |
| R11 | E `bookmarks_are_reordered_in_the_list_and_flagged_for_deletion` |
| R12 | U `edit.rs::urls_are_http_https_or_file`, `a_host_without_a_scheme_is_http_on_the_owners_network`; E `the_owners_own_network_is_bookmarked_as_typed` |
| R13 | E `a_bookmark_is_changed_from_the_list_and_the_file_keeps_it` |
| R14 | E `the_names_and_places_are_edited_as_text_and_applied_at_once` |
| R15 | B `zen_bookmarks_and_pinned_tabs_are_imported_and_merged`, `an_import_with_nothing_to_read_says_so` |
| R16 | B `zen_bookmarks_and_pinned_tabs_are_imported_and_merged`; U `firefox.rs::places_rows_become_a_flat_list_with_keywords`, `zen_pins_are_flat_in_their_workspaces_order`; the size limits unchecked |
| R17 | U `mozlz4.rs::literals_and_overlapping_matches`, `malformed_input_is_refused` |
| R18 | B `emacs_bookmarks_are_imported_at_their_lines`; U `emacs.rs::the_data_syntax`, `a_position_becomes_a_line_and_follows_its_context` |
| R19 | B `bookmarks_are_exported_as_netscape_html`; U `export.rs::one_flat_list_and_private_pages_stay_out` |
| R20 | S `only_https_is_taken`; U `sync/mod.rs::the_settings_name_the_file_as_floccus_does` |
| R21 | S `nothing_waits_on_the_input_thread_and_a_change_syncs_soon` |
| R22 | S `another_devices_lock_is_waited_for_and_an_old_one_taken_over`; U `sync/dav.rs::http_dates_read_and_write_alike` |
| R23 | S `an_encrypted_file_is_read_and_written_encrypted`; U `sync/crypt.rs::webcryptos_files_open_and_the_same_inputs_seal_alike`, `a_sealed_file_round_trips_and_wrong_or_missing_passphrases_are_told` |
| R24 | S `hostile_files_are_refused_and_change_nothing`; U `sync/xbel.rs::floccus_files_are_read_and_written_back_alike`, `new_ids_are_above_every_id_and_the_comment`, `hostile_files_are_refused`, `titles_with_markup_and_control_characters_are_written_safely` |
| R25 | S `the_first_sync_goes_both_ways_and_keeps_the_folders`, `adds_deletes_and_edits_on_either_side_carry_over`, `edited_on_both_sides_the_servers_is_kept_and_messages_says_so`, `new_bookmarks_go_to_the_folder_named_and_folders_are_never_deleted`; U `sync/merge.rs::*` (eight tests) |
| R26 | S `the_first_sync_goes_both_ways_and_keeps_the_folders` |
| R27 | U `sync/run.rs::the_state_survives_its_text` |
| R28 | S `the_password_is_asked_once_kept_as_a_secret_and_never_said` |
| R29 | unchecked |
| R30 | S `the_sync_is_kept_across_disabling_and_enabling_the_package` |
| R31 | B `disabled_the_url_prompt_has_no_bookmarks_and_enabled_they_come_back` |
| R32 | S `the_sync_settings_are_checked_by_their_kinds_first` |
| R33 | U `lib.rs::bookmarks_survive_their_text` (the writer's lines) |
| R34 | B `the_keys` (its `SPC b L` is the example config's) |
| R35 | U `lib.rs::bookmarks_survive_their_text` (writes `edom-bookmarks`, reads `edom-bookmark`) |
| R36 | B `a_file_is_read_keeping_the_models_invariants` |
| R37 | B `an_unreadable_file_leaves_a_state_that_writes_or_says_it_does_not` |
| R38 | B `a_change_past_the_files_limit_is_refused`; S `a_sync_past_the_files_limit_is_refused_whole` (an import's refusal shares `save_bookmarks`'s check, untested) |
| R39 | untested (the atomic write itself: B `the_real_file_is_written_atomically_with_mode_0600`) |
| R40 | E `names_swapped_in_the_text_keep_their_places` |
| R41 | E `bookmarks_changed_meanwhile_are_left_as_they_are` |
| R42 | U `firefox.rs::sqlite3_is_held_to_its_output_and_its_time` (`sqlite3`'s output and time); the other limits untested |
| R43 | `core/src/fs.rs::tests::a_private_directory_is_new_and_the_owners_alone` (the directory; the removal unchecked) |
| R44 | B `zen_bookmarks_and_pinned_tabs_are_imported_and_merged` (merging, names made unique), `an_imported_keyword_is_one_word_and_its_takeover_is_said`; the order of questions untested |
| R45 | S `a_bookmark_file_that_was_not_read_is_not_synced` |
| R46 | S `another_bookmark_file_is_not_merged_against_the_old_files_base` |
| R47 | S `a_replaced_configurations_outcome_is_not_applied` |
| R48 | untested |
| R49 | S `a_file_gone_from_the_server_deletes_nothing_here` |
| R50 | S `a_plain_file_in_place_of_an_encrypted_one_is_refused` |
| R51 | untested (the lock's removal after a refused file: S `hostile_files_are_refused_and_change_nothing`) |
| R52 | untested |
| R53 | U `sync/xbel.rs::no_ids_are_left_above_the_largest` (the sync's check on it untested) |
| R54 | U `sync/mod.rs::the_settings_name_the_file_as_floccus_does`, `sync/mod.rs::the_sync_file_stays_below_the_urls_folder` |
| R55 | untested |
| R56 | `tests/bookmarks.rs::the_bookmark_settings_are_the_owners_alone` |
| R57 | untested |
| R58 | S `a_refused_sync_leaves_the_old_base_for_the_next_start` (a failed write of the bookmark file and a quit during a sync untested) |
| R59 | S `another_bookmark_file_in_the_same_directory_has_no_base` |
| R60 | S `a_missing_bookmark_file_deletes_nothing_on_the_server` |
| R61 | U `sync/merge.rs::a_change_or_deletion_acts_only_on_the_bookmark_paired` |
| R62 | U `sync/merge.rs::an_href_with_controls_or_spaces_is_not_a_web_address` |
| R63 | U `sync/merge.rs::a_servers_title_is_one_clean_line` (an import's names untested) |
| R64 | E `bookmark_edit_gives_only_a_text_it_can_apply` |
| R65 | E `a_flag_stays_with_the_bookmark_flagged` (the sync's replacement untested) |
| R66 | untested |
| R67 | untested |
| R68 | `src/sync/dav.rs::tests::a_hostile_date_is_no_date_and_never_a_panic` |
| R69 | untested (the catch is on the thread; no test injects a panic into `run`) |
| R70 | untested |
| R71 | untested |
| R72 | untested (a rule for later builds; nothing in this build to test) |
| R73 | B `bookmark_functions_give_names_files_and_locations` |
| R74 | B `bookmark_functions_give_names_files_and_locations` |
| R75 | B `bookmark_functions_give_names_files_and_locations` |
| P1 | S `nothing_waits_on_the_input_thread_and_a_change_syncs_soon` |
| P4 | untested |

Keys: B `the_keys`; E `the_list_keys_without_evil`,
`the_list_keys_in_evil_normal_state_leave_j_and_k_alone`.

Unchecked: R16's size limits, R29, R39, R43, R48, R51, R52, R55 to R57, R66, P2 to P4
(14 rules), and R38's, R42's, R44's, R53's, R58's, R63's and R65's parts named above.

### Tests to tag

None: every test cited above has its `// spec: packages/bookmark#Rn` comment (2026-11-21).

## 10. Divergences

Resolved on 2026-11-22 (branch `data-and-packages`): D17 (R58, S
`a_refused_sync_leaves_the_old_base_for_the_next_start`: the thread no longer writes the
state; the editor writes it after the outcome is applied and the bookmark file written,
and a failed write keeps the old base); D18 (R59, S
`another_bookmark_file_in_the_same_directory_has_no_base`: the state's `"file"`); D19 (R60,
S `a_missing_bookmark_file_deletes_nothing_on_the_server`); D20 (R61, U
`sync/merge.rs::a_change_or_deletion_acts_only_on_the_bookmark_paired`: changes and
deletions by the bookmark's place in the file, applied after the merge); D21 (R62, U
`sync/merge.rs::an_href_with_controls_or_spaces_is_not_a_web_address`); D22 (R63, U
`sync/merge.rs::a_servers_title_is_one_clean_line`; imports through the same
`clean_name`); D23 (R64, E `bookmark_edit_gives_only_a_text_it_can_apply`); D24 (R65, E
`a_flag_stays_with_the_bookmark_flagged`: a flag is the bookmark as flagged); D25 (R66,
`.owner_only()`, untested); D26 (P4: the import's merge and count by index, untested).
The text of each is kept below.

Found in the third pass (2026-11-21); resolved as said above. Paths are below
`packages/bookmark/`.

- **D17 (R58, R38, R47, R39; serious: the sync deletes on the server).** The sync's thread
  writes the state file as soon as its `PUT` is done (`src/sync/run.rs:324` to `:331`),
  before the outcome reaches the editor; the guards against an outcome not applied are in
  memory only (`forget_base`, `src/sync/mod.rs:115`, set at `:678` and `:774`) and a failed
  write of the bookmark file still advances the base (`src/sync/mod.rs:904` to `:910`).
  The package's state, with its inbox, is dropped on disable (`src/lib.rs:1141`,
  `disable: None`; `core/src/package/mod.rs:1452`) and at quit, while a running job goes on
  to write the state (`src/sync/mod.rs:495`: the thread ends only when idle). So: a sync
  refused as too large (the R38 test's own case), a job dropped by a change of the user,
  folder or interval (same URL), a package disabled or edom quit during a sync, or a write
  that failed, followed by a restart, reads a base holding what the bookmark file never got
  (`src/sync/run.rs:252`, `read_state_file` true again in a new `Sync`): the server's
  additions are then deleted on the server and its edits sent back. Fix: the thread hands
  the state back with the outcome and the editor writes it after `save_bookmarks`
  succeeds.
- **D18 (R59, reopens D5).** The state has no bookmark file in it (`src/sync/run.rs:56` to
  `:62`, `:168` to `:178`, checked against the server only) and its path is the bookmark
  file's directory's (`src/sync/mod.rs:591` to `:597`). Changing `bookmark-default-file` to
  another file in the same directory drops the base in memory (`src/lib.rs:425`) and then
  reads the old file's base from disk: the new list, empty, deletes every synced bookmark on
  the server. D5's test moves to another directory
  (`tests/bookmark_sync.rs:957`, `/home/me/.edom-data` to `/home/me/elsewhere`), so it
  does not see this.
- **D19 (R60).** No sync checks that the bookmark file exists: a missing file is an empty
  list (`src/lib.rs:408`), and with the state beside it (a file deleted or moved by hand, a
  partial restore) every bookmark the base holds is deleted on the server at the next
  sync (`src/sync/merge.rs:256` to `:260`).
- **D20 (R61).** The merge pairs the file's bookmarks by the first web bookmark with an id
  (`src/sync/merge.rs:180` to `:185`) but changes and deletes by id alone, finding the first
  bookmark of any scheme with it in their own walks (`src/sync/xbel.rs:74` depth first,
  `:94` the current level before its folders): with
  `<folder><bookmark href="https://a.test/" id="5"/></folder><bookmark href="javascript:x" id="5"/>`
  a deletion here removes the `javascript:` bookmark and keeps the web one, and with the
  order reversed a change here rewrites the `javascript:` bookmark's `href`
  (`src/sync/merge.rs:405` to `:410`).
- **D21 (R62).** `is_web` parses the `href` (`src/sync/merge.rs:78`) but the text kept is
  the raw one (`src/sync/merge.rs:141` to `:149`, then `LocalOp::Add`): an `href` with
  `&#10;` is synced in with a newline in it, and in `bookmark-edit`'s text the part after
  the newline is a line of its own (`src/edit.rs:420`); when it starts with `;;` it is
  passed over (`src/edit.rs:507`) and the finish silently cuts the URL there.
- **D22 (R63).** A server's title becomes a name with only `
` and `
` made spaces
  (`src/sync/merge.rs:83` to `:90`, `src/lib.rs:926`), an import's too
  (`src/import.rs:361`): tabs and C1 controls (which XML 1.0 can carry) reach the list,
  `*Messages*` (the sync's notes) and the prompts.
- **D23 (R64).** `bookmark-edit` refuses only a name with `|` (`src/edit.rs:401`); a name
  starting with `;;` (a server's title can be one) makes its line a comment
  (`src/edit.rs:507`), so every finish fails `There are N-1 bookmark lines and N bookmarks`
  (`src/edit.rs:510`). A name with a line break (the file may hold one, R36) is shown on one
  line (`src/edit.rs:400`) and the finish renames it though its line was not touched.
- **D24 (R65).** Flags are kept by name (`src/lib.rs:487`): a sync apply that removes the
  flagged `A` and adds another `A` in one go (`src/sync/mod.rs:866` to `:889`), or
  `bookmark-rename B A`, which replaces `A` (`src/lib.rs:651`), leaves the flag on a
  bookmark the owner never flagged, and `x` deletes it.
- **D25 (R66).** The export's question has no `.owner_only()` (`src/export.rs:106` to
  `:114`), though section 7 says it is the owner's.
- **D26 (P4).** An import's `yes` looks each found bookmark up in the whole list
  (`same_place`, `src/import.rs:338`) and each new name by a scan (`src/import.rs:368`),
  and the question's count does the same (`src/import.rs:308` to `:313`), on the editor's
  thread: quadratic, before R38's refusal, for a profile of up to 256 MiB of `sqlite3`
  output.

Reopened in the third pass: D3 (R38) for the sync, D5 (R46) and D6 (R47): each holds within
a session, and D17 and D18 say what a restart or a second file in the directory undoes.

Found in the second pass (2026-11-21); the rules stand, the code is to follow.

- **D11** Resolved (leftovers): every setting of the package is `owner_only`
  (`SettingSpec::owner_only`, checked with the settings naming programs in
  `check_program_setting`): a guarded package's or remote control's value is refused
  `not-granted`; `tests/bookmarks.rs::the_bookmark_settings_are_the_owners_alone`.
- **D15** Resolved (leftovers, the owner's decision): the broker's
  `FileAccess::create_private_dir` makes one new directory 0700 with `mkdir`'s mode,
  failing on a name in use, and the profile copy uses it with no separate look;
  `core/src/fs.rs::tests::a_private_directory_is_new_and_the_owners_alone`.

Resolved on 2026-11-21 (branch `package-fixes`): D1 (R36, B
`a_file_is_read_keeping_the_models_invariants`); D2 (R37, B
`an_unreadable_file_leaves_a_state_that_writes_or_says_it_does_not`: a value refused while
running changes nothing, one handed over at enable keeps the file and enables); D3 (R38, B
`a_change_past_the_files_limit_is_refused`, S `a_sync_past_the_files_limit_is_refused_whole`);
D4 (R45, S `a_bookmark_file_that_was_not_read_is_not_synced`); D5 (R46, S
`another_bookmark_file_is_not_merged_against_the_old_files_base`); D6 (R47, S
`a_replaced_configurations_outcome_is_not_applied`: outcomes carry their thread and
generation; one dropped after its thread wrote the base beside the file makes the next sync a
first sync, which deletes nothing); D7 (R49, S `a_file_gone_from_the_server_deletes_nothing_here`);
D8 (R50, S `a_plain_file_in_place_of_an_encrypted_one_is_refused`); D9 (R53, U
`sync/xbel.rs::no_ids_are_left_above_the_largest`); D10 (R54, U
`sync/mod.rs::the_sync_file_stays_below_the_urls_folder`); D12 (R40, E
`names_swapped_in_the_text_keep_their_places`); D13 (R41, E
`bookmarks_changed_meanwhile_are_left_as_they_are`); D14 (R42, U
`firefox.rs::sqlite3_is_held_to_its_output_and_its_time`, with a 120 s bound); D16 (R44, B
`an_imported_keyword_is_one_word_and_its_takeover_is_said`; the white-space keyword is dropped
in the merge, which every import goes through, not in `firefox.rs`).

Found in the fourth look (third pass, 2026-11-22), by reading the code; the rules stand,
the code is to follow. Paths are below `packages/bookmark/`.

- **D27 (R68; a crash of the sync).** Resolved (fourth round): `parse_http_date` takes a date only with its year 1970 to 9999 and its day, hour, minute and second in range, computes it with checked arithmetic, and `lock` adds `LOCK_TIMEOUT` with `checked_add`. As found: `parse_http_date` (`src/sync/dav.rs:197-237`)
  parses any integer year, day, hour, minute and second and multiplies them unchecked
  (`:229-234`); `Duration::from_secs` of up to `i64::MAX` seconds is accepted (`:236`), and
  `lock` then adds `LOCK_TIMEOUT` to it (`:151`), which panics. A server (or anyone on the
  path of an `http:` URL) answering the lock's `GET` with
  `Last-Modified: Sun, 04 Dec 292277026596 15:30:00 GMT` ends the sync's thread (D28).
- **D28 (R69).** Resolved (fourth round): in part: each job runs under `catch_unwind`; a panic is that sync's `Failed("an internal error (logged)")` outcome, which clears `running`, and the thread goes on. Left: requests to a thread that is gone are still dropped unsaid. As found: The sync's thread runs each job with no `catch_unwind`
  (`src/sync/mod.rs:190-206`, `run::run`); a panic ends it, `sync.running` set at `:722`
  is never cleared (only an outcome clears it, `:658`), and every later request to the
  thread is dropped unsaid (`let _ = worker.send(...)`, `:553`, `:576`, `:623`): the sync
  stops for the session with nothing said, and a password set afterwards is neither stored
  nor said not stored.
- **D29 (R70).** Resolved (fourth round): the interval is `minutes.saturating_mul(60)` cut to 1,000,000,000 s before it is a `Duration`. As found: `bookmark-sync-interval` becomes `Duration::from_secs(minutes * 60)`
  (`src/sync/mod.rs:352`) with `minutes: u64` unchecked: a value past about 3·10^17
  overflows (a panic on the editor's thread in a debug build), and one past about 1.5·10^17
  makes `Instant::now() + interval` (`:205`, `:210`) panic on the sync's thread (D28).
  The setting is the owner's (R56), so only a typo reaches it.
- **D30 (R67, R71).** The lock's age compares the server's `Last-Modified` with this
  machine's `SystemTime::now()` (`src/sync/dav.rs:148-152`, `src/sync/run.rs:332`): with
  this clock 15 minutes or more ahead of the server's, a lock floccus holds now is taken
  over and both write the file, the later `PUT` (unconditional, `dav.rs:130-137`) dropping
  the other's changes. A `Locked` outcome is said only when `bookmark-sync` asked
  (`src/sync/mod.rs:746-751`), so a lock that never ages stops the sync unsaid.

### Ninth pass (2026-11-24)

- **D31 (R56, R6, R44; test does not cross the boundary).** R56's test
  (`tests/bookmarks.rs::the_bookmark_settings_are_the_owners_alone`) sets
  the principal inside the core (`with_principal`) and calls `package_set`; a guarded
  package reaches the settings through the Lisp host (`setopt`, `run-command
  package-set`), and remote control through its socket, neither of which is exercised.
  R6's and R44's tests show that `exit-minibuffer` run without a key does not answer the
  private-page and import questions (`:200`, `:1049`), in the core; keys fed by a
  remote-control client, a keyboard macro or system text are not tried here (the core's
  `refuse_unless_owner` is tested for remote control's keys in
  `core/tests/principals.rs`, not for these questions). Found by reading.
