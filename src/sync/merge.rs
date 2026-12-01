//! The three-way merge of edom's bookmarks with the server's file (WV-0055).
//!
//! The base is what both sides held after the last sync: for each bookmark, its id in the
//! file, its name in edom and its URL and title on the server. A bookmark of edom is paired
//! with the base by name, then by URL (a rename); one of the file by id, then by URL (a
//! file another program wrote without ids). Then, for each:
//!
//! | here \ server | same | changed | gone |
//! |---|---|---|---|
//! | same | keep | take the server's | delete here |
//! | changed | send it | the server's wins, said | keep, send it again, said |
//! | gone | delete on the server | put back here, said | forget |
//!
//! What is new on one side is added to the other; a bookmark new on both with the same URL
//! is one bookmark, under the server's title. edom adds to one folder of the file, changes
//! bookmarks where they are, deletes only bookmarks, and never touches a folder, a bookmark
//! that is not a web address, or anything it does not show.
//!
//! The merge is a function of its inputs; it runs on the sync's thread.

use std::collections::{HashMap, HashSet};

use super::xbel::{Item, Mark, Xbel};

/// A bookmark of edom that is synced: a page's, not private, `http(s):`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Local {
    pub name: String,
    pub url: String,
}

/// One bookmark as both sides held it after the last sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BaseEntry {
    pub id: Option<String>,
    /// Its name in edom (the title, made unique there).
    pub name: String,
    pub url: String,
    /// Its title in the file.
    pub title: String,
}

/// A change to edom's bookmarks, made on the editor's thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalOp {
    Add {
        name: String,
        url: String,
        title: String,
    },
    /// Delete the bookmark `name` if it still goes to `url`.
    Remove { name: String, url: String },
    /// Change the bookmark `name` that goes to `url`.
    Update {
        name: String,
        url: String,
        new_name: String,
        new_url: String,
        title: String,
    },
}

/// What a merge came to.
#[derive(Debug, Default)]
pub(crate) struct Merged {
    pub ops: Vec<LocalOp>,
    /// The file was changed and is to be written.
    pub remote_changed: bool,
    pub base: Vec<BaseEntry>,
    /// What *Messages* is told: conflicts and what was put back.
    pub notes: Vec<String>,
    /// Counts for the summary.
    pub sent: usize,
    pub deleted_there: usize,
}

/// Whether `url` is a web address edom shows and syncs: `http(s):`, with no control
/// character or white space in its text, which the URL parser would drop or trim while
/// the text kept here says something else (R62).
// spec: packages/bookmark#R62
pub(crate) fn is_web(url: &str) -> bool {
    !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// The name a bookmark of the file gets in edom: its title on one line, or its URL.
pub(crate) fn display(title: &str, url: &str) -> String {
    let title = super::super::clean_name(title);
    if title.is_empty() {
        url.to_owned()
    } else {
        title
    }
}

/// Names in use in edom, to make new ones unique as imports do (`name<2>`).
struct Names(HashSet<String>);

impl Names {
    fn take(&mut self, wanted: &str) -> String {
        let name = edom_api::text::unique_name(wanted, |n| self.0.contains(n));
        self.0.insert(name.clone());
        name
    }

    /// Rename `old` to a unique form of `wanted` (`old` itself if that is what it is).
    fn rename(&mut self, old: &str, wanted: &str) -> String {
        if old == wanted {
            return old.to_owned();
        }
        self.0.remove(old);
        self.take(wanted)
    }
}

/// A bookmark of the file as the merge sees it.
#[derive(Clone)]
struct Remote {
    /// Its place among the file's bookmarks, depth first ([`Xbel::marks`]): what a change
    /// or a deletion acts on, never another bookmark with its id (R61).
    at: usize,
    id: String,
    url: String,
    title: String,
}

/// Merge `local` (edom's synced bookmarks, in its order) and `remote` (the file, changed in
/// place) against `base` (`None` on the first sync). `names` are all of edom's bookmark
/// names, synced or not; `folder` is where new bookmarks go in the file.
pub(crate) fn merge(
    base: Option<&[BaseEntry]>,
    local: &[Local],
    names: &[String],
    remote: &mut Xbel,
    folder: &[String],
) -> Merged {
    let mut out = Merged::default();
    let mut names = Names(names.iter().cloned().collect());
    give_ids(remote);
    // What is sent, deleted and added in the file waits until the end, so that the places
    // stay those of the file as read (R61).
    let mut changes = Edits::default();
    let remotes: Vec<Remote> = remote
        .marks()
        .into_iter()
        .enumerate()
        .filter(|(_, m)| is_web(&m.url))
        .filter_map(|(at, m)| {
            Some(Remote {
                at,
                id: m.id.clone()?,
                url: m.url.clone(),
                title: m.title.clone(),
            })
        })
        .collect();
    let base = base.unwrap_or_default();

    // Pair the base with edom's bookmarks: by name, then by URL.
    let mut local_used = vec![false; local.len()];
    let by_name: HashMap<&str, usize> = local
        .iter()
        .enumerate()
        .map(|(i, l)| (l.name.as_str(), i))
        .collect();
    let mut here: Vec<Option<usize>> = base
        .iter()
        .map(|e| {
            let i = *by_name.get(e.name.as_str())?;
            (!local_used[i]).then(|| {
                local_used[i] = true;
                i
            })
        })
        .collect();
    for (e, slot) in base.iter().zip(here.iter_mut()) {
        if slot.is_none() {
            if let Some(i) = (0..local.len()).find(|&i| !local_used[i] && local[i].url == e.url) {
                local_used[i] = true;
                *slot = Some(i);
            }
        }
    }

    // Pair the base with the file's bookmarks: by id, then by URL.
    let mut remote_used = vec![false; remotes.len()];
    let by_id: HashMap<&str, usize> = remotes
        .iter()
        .enumerate()
        .rev()
        .map(|(i, r)| (r.id.as_str(), i))
        .collect();
    let mut there: Vec<Option<usize>> = base
        .iter()
        .map(|e| {
            let i = *by_id.get(e.id.as_deref()?)?;
            (!remote_used[i]).then(|| {
                remote_used[i] = true;
                i
            })
        })
        .collect();
    for (e, slot) in base.iter().zip(there.iter_mut()) {
        if slot.is_none() {
            if let Some(i) =
                (0..remotes.len()).find(|&i| !remote_used[i] && remotes[i].url == e.url)
            {
                remote_used[i] = true;
                *slot = Some(i);
            }
        }
    }

    for ((e, here), there) in base.iter().zip(here).zip(there) {
        let l = here.map(|i| &local[i]);
        let r = there.map(|i| &remotes[i]);
        let l_changed = l.is_some_and(|l| l.name != e.name || l.url != e.url);
        let r_changed = r.is_some_and(|r| r.title != e.title || r.url != e.url);
        match (l, r) {
            (Some(_), Some(r)) if !l_changed && !r_changed => out.base.push(BaseEntry {
                id: Some(r.id.clone()),
                ..e.clone()
            }),
            (Some(l), Some(r)) if !r_changed => {
                changes.send.push((r.at, l.name.clone(), l.url.clone()));
                out.sent += 1;
                out.remote_changed = true;
                out.base.push(BaseEntry {
                    id: Some(r.id.clone()),
                    name: l.name.clone(),
                    url: l.url.clone(),
                    title: l.name.clone(),
                });
            }
            (Some(l), Some(r)) => {
                let new_name = if r.title == e.title && !l_changed {
                    l.name.clone()
                } else {
                    names.rename(&l.name, &display(&r.title, &r.url))
                };
                if l_changed && (l.url != r.url || l.name != new_name) {
                    out.notes.push(format!(
                        "\u{201c}{}\u{201d} was changed here and on the server; the server's \
                         is kept: \u{201c}{new_name}\u{201d} {} (here it was {})",
                        l.name, r.url, l.url
                    ));
                }
                if l.name != new_name || l.url != r.url {
                    out.ops.push(LocalOp::Update {
                        name: l.name.clone(),
                        url: l.url.clone(),
                        new_name: new_name.clone(),
                        new_url: r.url.clone(),
                        title: r.title.clone(),
                    });
                }
                out.base.push(BaseEntry {
                    id: Some(r.id.clone()),
                    name: new_name,
                    url: r.url.clone(),
                    title: r.title.clone(),
                });
            }
            (None, Some(r)) if !r_changed => {
                changes.delete.insert(r.at);
                out.deleted_there += 1;
                out.remote_changed = true;
            }
            (None, Some(r)) => {
                let name = names.take(&display(&r.title, &r.url));
                out.notes.push(format!(
                    "\u{201c}{}\u{201d} was deleted here but changed on the server; it is \
                     back here as \u{201c}{name}\u{201d} {}",
                    e.name, r.url
                ));
                out.ops.push(LocalOp::Add {
                    name: name.clone(),
                    url: r.url.clone(),
                    title: r.title.clone(),
                });
                out.base.push(BaseEntry {
                    id: Some(r.id.clone()),
                    name,
                    url: r.url.clone(),
                    title: r.title.clone(),
                });
            }
            (Some(l), None) if !l_changed => {
                out.ops.push(LocalOp::Remove {
                    name: l.name.clone(),
                    url: l.url.clone(),
                });
            }
            (Some(l), None) => {
                out.notes.push(format!(
                    "\u{201c}{}\u{201d} was deleted on the server but changed here; it is kept \
                     and sent again",
                    l.name
                ));
                let id = changes.add(remote, &l.name, &l.url);
                out.sent += 1;
                out.remote_changed = true;
                out.base.push(BaseEntry {
                    id: Some(id),
                    name: l.name.clone(),
                    url: l.url.clone(),
                    title: l.name.clone(),
                });
            }
            (None, None) => {}
        }
    }

    // New on both sides with the same URL: one bookmark, under the server's title.
    let mut remote_by_url: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, r) in remotes.iter().enumerate().rev() {
        if !remote_used[i] {
            remote_by_url.entry(r.url.as_str()).or_default().push(i);
        }
    }
    let mut new_here = Vec::new();
    for (i, l) in local.iter().enumerate() {
        if local_used[i] {
            continue;
        }
        let Some(j) = remote_by_url.get_mut(l.url.as_str()).and_then(Vec::pop) else {
            new_here.push(i);
            continue;
        };
        remote_used[j] = true;
        let r = &remotes[j];
        let name = names.rename(&l.name, &display(&r.title, &r.url));
        if name != l.name {
            out.ops.push(LocalOp::Update {
                name: l.name.clone(),
                url: l.url.clone(),
                new_name: name.clone(),
                new_url: r.url.clone(),
                title: r.title.clone(),
            });
        }
        out.base.push(BaseEntry {
            id: Some(r.id.clone()),
            name,
            url: r.url.clone(),
            title: r.title.clone(),
        });
    }
    // New on the server.
    for (j, r) in remotes.iter().enumerate() {
        if remote_used[j] {
            continue;
        }
        let name = names.take(&display(&r.title, &r.url));
        out.ops.push(LocalOp::Add {
            name: name.clone(),
            url: r.url.clone(),
            title: r.title.clone(),
        });
        out.base.push(BaseEntry {
            id: Some(r.id.clone()),
            name,
            url: r.url.clone(),
            title: r.title.clone(),
        });
    }
    // New here.
    for i in new_here {
        let l = &local[i];
        let id = changes.add(remote, &l.name, &l.url);
        out.sent += 1;
        out.remote_changed = true;
        out.base.push(BaseEntry {
            id: Some(id),
            name: l.name.clone(),
            url: l.url.clone(),
            title: l.name.clone(),
        });
    }
    changes.apply(remote, folder);
    out
}

/// The file's changes a merge makes, by the places of its bookmarks as read.
#[derive(Default)]
struct Edits {
    /// A bookmark's place, its new title and URL.
    send: Vec<(usize, String, String)>,
    delete: HashSet<usize>,
    /// New bookmarks for the folder: id, title, URL.
    add: Vec<(String, String, String)>,
}

impl Edits {
    fn add(&mut self, remote: &mut Xbel, name: &str, url: &str) -> String {
        let id = remote.next_id();
        self.add.push((id.clone(), name.to_owned(), url.to_owned()));
        id
    }

    // spec: packages/bookmark#R61
    fn apply(self, remote: &mut Xbel, folder: &[String]) {
        for (at, name, url) in self.send {
            if let Some(mark) = remote.nth_mark_mut(at) {
                mark.title = name;
                mark.url = url;
            }
        }
        remote.remove_nth_marks(&self.delete);
        if !self.add.is_empty() {
            let items = remote.folder_mut(folder);
            for (id, title, url) in self.add {
                items.push(Item::Mark(Mark {
                    id: Some(id),
                    url,
                    title,
                }));
            }
        }
    }
}

/// Give the web bookmarks of the file that have no id one, as floccus would. Not a change
/// of its own: the ids are written only with one.
fn give_ids(remote: &mut Xbel) {
    fn missing(items: &[Item]) -> usize {
        items
            .iter()
            .map(|item| match item {
                Item::Mark(m) => usize::from(m.id.is_none() && is_web(&m.url)),
                Item::Folder(f) => missing(&f.children),
            })
            .sum()
    }
    fn fill(items: &mut [Item], ids: &mut std::vec::IntoIter<String>) {
        for item in items {
            match item {
                Item::Mark(m) if m.id.is_none() && is_web(&m.url) => m.id = ids.next(),
                Item::Mark(_) => {}
                Item::Folder(f) => fill(&mut f.children, ids),
            }
        }
    }
    let n = missing(&remote.root);
    if n == 0 {
        return;
    }
    let ids: Vec<String> = (0..n).map(|_| remote.next_id()).collect();
    fill(&mut remote.root, &mut ids.into_iter());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::xbel::{parse, Folder};

    fn local(pairs: &[(&str, &str)]) -> Vec<Local> {
        pairs
            .iter()
            .map(|(name, url)| Local {
                name: (*name).to_owned(),
                url: (*url).to_owned(),
            })
            .collect()
    }

    fn file(marks: &[(&str, &str, &str)]) -> Xbel {
        Xbel {
            root: marks
                .iter()
                .map(|(id, title, url)| {
                    Item::Mark(Mark {
                        id: Some((*id).to_owned()),
                        url: (*url).to_owned(),
                        title: (*title).to_owned(),
                    })
                })
                .collect(),
            highest_id: 0,
        }
    }

    fn names(l: &[Local]) -> Vec<String> {
        l.iter().map(|l| l.name.clone()).collect()
    }

    /// Sync both ways once, from nothing, and return the base.
    fn synced(l: &[Local], remote: &mut Xbel) -> Vec<BaseEntry> {
        merge(None, l, &names(l), remote, &[]).base
    }

    // spec: packages/bookmark#R25
    #[test]
    fn the_first_sync_adds_both_ways_and_pairs_the_same_url() {
        let l = local(&[
            ("Mine", "https://mine.test/"),
            ("Both", "https://both.test/"),
        ]);
        let mut remote = file(&[
            ("1", "Theirs", "https://theirs.test/"),
            ("2", "Both on the server", "https://both.test/"),
        ]);
        let merged = merge(None, &l, &names(&l), &mut remote, &[]);
        assert!(merged.remote_changed);
        assert_eq!(
            merged.ops,
            vec![
                LocalOp::Update {
                    name: "Both".into(),
                    url: "https://both.test/".into(),
                    new_name: "Both on the server".into(),
                    new_url: "https://both.test/".into(),
                    title: "Both on the server".into(),
                },
                LocalOp::Add {
                    name: "Theirs".into(),
                    url: "https://theirs.test/".into(),
                    title: "Theirs".into(),
                },
            ]
        );
        let urls: Vec<&str> = remote.marks().iter().map(|m| m.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://theirs.test/",
                "https://both.test/",
                "https://mine.test/"
            ]
        );
        assert_eq!(merged.base.len(), 3);
    }

    // spec: packages/bookmark#R25
    #[test]
    fn unchanged_sides_change_nothing() {
        let l = local(&[("A", "https://a.test/")]);
        let mut remote = file(&[("1", "A", "https://a.test/")]);
        let base = synced(&l, &mut remote);
        let merged = merge(Some(&base), &l, &names(&l), &mut remote, &[]);
        assert!(!merged.remote_changed);
        assert!(merged.ops.is_empty() && merged.notes.is_empty());
        assert_eq!(merged.base, base);
    }

    // spec: packages/bookmark#R25
    #[test]
    fn edits_and_deletes_on_one_side_carry_over() {
        let l = local(&[
            ("A", "https://a.test/"),
            ("B", "https://b.test/"),
            ("C", "https://c.test/"),
            ("D", "https://d.test/"),
        ]);
        let mut remote = file(&[
            ("1", "A", "https://a.test/"),
            ("2", "B", "https://b.test/"),
            ("3", "C", "https://c.test/"),
            ("4", "D", "https://d.test/"),
        ]);
        let base = synced(&l, &mut remote);
        // Here: A renamed, B deleted. There: C retitled, D deleted.
        let l = local(&[
            ("A2", "https://a.test/"),
            ("C", "https://c.test/"),
            ("D", "https://d.test/"),
        ]);
        remote.mark_mut("3").unwrap().title = "C on the server".into();
        remote.remove_mark("4");
        let merged = merge(Some(&base), &l, &names(&l), &mut remote, &[]);
        assert!(merged.remote_changed);
        assert!(merged.notes.is_empty(), "{:?}", merged.notes);
        let titles: Vec<&str> = remote.marks().iter().map(|m| m.title.as_str()).collect();
        assert_eq!(titles, ["A2", "C on the server"]);
        assert_eq!(
            merged.ops,
            vec![
                LocalOp::Update {
                    name: "C".into(),
                    url: "https://c.test/".into(),
                    new_name: "C on the server".into(),
                    new_url: "https://c.test/".into(),
                    title: "C on the server".into(),
                },
                LocalOp::Remove {
                    name: "D".into(),
                    url: "https://d.test/".into()
                },
            ]
        );
    }

    // spec: packages/bookmark#R25
    #[test]
    fn edited_on_both_sides_the_server_wins_and_it_is_said() {
        let l = local(&[("A", "https://a.test/")]);
        let mut remote = file(&[("1", "A", "https://a.test/")]);
        let base = synced(&l, &mut remote);
        let l = local(&[("A", "https://a.test/here")]);
        remote.mark_mut("1").unwrap().url = "https://a.test/there".into();
        let merged = merge(Some(&base), &l, &names(&l), &mut remote, &[]);
        assert!(!merged.remote_changed);
        assert_eq!(merged.notes.len(), 1);
        assert!(
            merged.notes[0].contains("https://a.test/here"),
            "{:?}",
            merged.notes
        );
        assert_eq!(
            merged.ops,
            vec![LocalOp::Update {
                name: "A".into(),
                url: "https://a.test/here".into(),
                new_name: "A".into(),
                new_url: "https://a.test/there".into(),
                title: "A".into(),
            }]
        );
    }

    // spec: packages/bookmark#R25
    #[test]
    fn an_edit_beats_a_delete_on_the_other_side() {
        let l = local(&[("A", "https://a.test/"), ("B", "https://b.test/")]);
        let mut remote = file(&[("1", "A", "https://a.test/"), ("2", "B", "https://b.test/")]);
        let base = synced(&l, &mut remote);
        // A: deleted here, edited there. B: edited here, deleted there.
        let l = local(&[("B", "https://b.test/new")]);
        remote.mark_mut("1").unwrap().title = "A2".into();
        remote.remove_mark("2");
        let merged = merge(Some(&base), &l, &names(&l), &mut remote, &[]);
        assert_eq!(merged.notes.len(), 2, "{:?}", merged.notes);
        assert!(matches!(&merged.ops[..], [LocalOp::Add { name, .. }] if name == "A2"));
        let urls: Vec<&str> = remote.marks().iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["https://a.test/", "https://b.test/new"]);
    }

    // spec: packages/bookmark#R25
    #[test]
    fn folders_and_other_bookmarks_stay_and_new_ones_go_to_the_folder() {
        let mut remote = parse(
            r#"<xbel><folder id="1"><title>Work</title>
               <bookmark href="https://w.test/" id="2"><title>W</title></bookmark>
               <bookmark href="javascript:void(0)" id="3"><title>JS</title></bookmark>
               </folder></xbel>"#,
        )
        .unwrap();
        let l = local(&[("New", "https://new.test/")]);
        let folder = vec!["edom".to_owned()];
        let merged = merge(None, &l, &names(&l), &mut remote, &folder);
        // The bookmarklet is not shown; W is.
        assert_eq!(merged.ops.len(), 1);
        let base = merged.base;
        // W deleted here: only W goes; the folder stays.
        let l = local(&[("New", "https://new.test/")]);
        merge(Some(&base), &l, &names(&l), &mut remote, &folder);
        let Item::Folder(Folder { children, .. }) = &remote.root[0] else {
            panic!()
        };
        assert_eq!(children.len(), 1);
        assert!(matches!(&children[0], Item::Mark(m) if m.url.starts_with("javascript:")));
        let Item::Folder(edom) = &remote.root[1] else {
            panic!()
        };
        assert_eq!(edom.title, "edom");
        assert_eq!(edom.children.len(), 1);
    }

    // spec: packages/bookmark#R25
    #[test]
    fn names_taken_here_are_made_unique() {
        let l = local(&[("Docs", "https://mine.test/")]);
        let mut remote = file(&[("1", "Docs", "https://theirs.test/")]);
        let mut all = names(&l);
        all.push("notes".to_owned());
        let merged = merge(None, &l, &all, &mut remote, &[]);
        assert!(matches!(&merged.ops[..], [LocalOp::Add { name, .. }] if name == "Docs<2>"));
        // The next sync sees no rename.
        let l = local(&[
            ("Docs", "https://mine.test/"),
            ("Docs<2>", "https://theirs.test/"),
        ]);
        let again = merge(Some(&merged.base), &l, &names(&l), &mut remote, &[]);
        assert!(!again.remote_changed && again.ops.is_empty());
    }

    // spec: packages/bookmark#R25
    #[test]
    fn a_file_rewritten_without_ids_pairs_by_url() {
        let l = local(&[("A", "https://a.test/")]);
        let mut remote = file(&[("1", "A", "https://a.test/")]);
        let base = synced(&l, &mut remote);
        let mut stripped =
            parse(r#"<xbel><bookmark href="https://a.test/"><title>A</title></bookmark></xbel>"#)
                .unwrap();
        let merged = merge(Some(&base), &l, &names(&l), &mut stripped, &[]);
        assert!(merged.ops.is_empty() && !merged.remote_changed);
    }

    // spec: packages/bookmark#R61
    #[test]
    fn a_change_or_deletion_acts_only_on_the_bookmark_paired() {
        let deep_first = r#"<?xml version="1.0" encoding="UTF-8"?><xbel version="1.0"><folder id="9"><title>F</title><bookmark href="https://a.test/" id="5"><title>A</title></bookmark></folder><bookmark href="javascript:x" id="5"><title>J</title></bookmark></xbel>"#;
        let base = synced(&[], &mut parse(deep_first).unwrap());
        // Deleted here: the web bookmark goes, the bookmarklet with its id stays.
        let mut remote = parse(deep_first).unwrap();
        merge(Some(&base), &[], &[], &mut remote, &[]);
        let urls: Vec<&str> = remote.marks().iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["javascript:x"]);

        let shallow_first = r#"<?xml version="1.0" encoding="UTF-8"?><xbel version="1.0"><bookmark href="javascript:x" id="5"><title>J</title></bookmark><folder id="9"><title>F</title><bookmark href="https://a.test/" id="5"><title>A</title></bookmark></folder></xbel>"#;
        let base = synced(&[], &mut parse(shallow_first).unwrap());
        // Renamed here: the web bookmark's title changes, the bookmarklet is left alone.
        let l = local(&[("A2", "https://a.test/")]);
        let mut remote = parse(shallow_first).unwrap();
        merge(Some(&base), &l, &names(&l), &mut remote, &[]);
        let marks: Vec<(&str, &str)> = remote
            .marks()
            .iter()
            .map(|m| (m.title.as_str(), m.url.as_str()))
            .collect();
        assert_eq!(marks, [("J", "javascript:x"), ("A2", "https://a.test/")]);
    }

    // spec: packages/bookmark#R62
    #[test]
    fn an_href_with_controls_or_spaces_is_not_a_web_address() {
        assert!(is_web("https://a.test/x"));
        for bad in [
            "https://a.test/\n;;x",
            "https://a.test/\tx",
            " https://a.test/",
            "https://a.test/\u{7f}",
            "https://a.test/\u{85}",
        ] {
            assert!(!is_web(bad), "{bad:?}");
        }
    }

    // spec: packages/bookmark#R63
    #[test]
    fn a_servers_title_is_one_clean_line() {
        assert_eq!(display(" A\tB\u{85}C\u{2028}D\r\n", "u"), "A B C D");
        assert_eq!(display("\u{1b}\u{7}", "https://u.test/"), "https://u.test/");
    }
}
