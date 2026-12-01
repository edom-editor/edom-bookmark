//! XBEL as floccus writes and reads it (WV-0055).
//!
//! What floccus keeps of the format: `<xbel>` holds `<bookmark href="..." id="N">` and
//! `<folder id="N">` items, each with a `<title>`; folders nest. Everything else (`<desc>`,
//! `<separator>`, `<info>`, other attributes) floccus drops when it writes, and so does
//! this. The highest id handed out is kept in a comment, `<!--- highestId :N: for Floccus
//! bookmark sync browser extension -->`, which floccus reads line by line; ids are integers,
//! negative ones derived by floccus for items that came without.
//!
//! Reading is held tight, since the file comes from a server: a size limit (the caller's),
//! no DTD with an internal subset (so no entity of the file's own: no expansion attacks),
//! the DOCTYPE line floccus writes is passed over, a limit on nodes and on folder depth.

use std::fmt::Write as _;

/// A file larger than this is not read.
pub(crate) const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// More XML nodes than this and the file is not read.
const MAX_NODES: u32 = 2_000_000;
/// Folders nested deeper than this and the file is not read.
pub(crate) const MAX_DEPTH: usize = 64;

/// The first line floccus requires of an XBEL file.
pub(crate) const XML_DECLARATION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>"#;
const DOCTYPE: &str = r#"<!DOCTYPE xbel PUBLIC "+//IDN python.org//DTD XML Bookmark Exchange Language 1.0//EN//XML" "http://pyxml.sourceforge.net/topics/dtds/xbel.dtd">"#;

/// A bookmark of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mark {
    /// As written (`"12"`, `"-3401"`); `None` if it had none.
    pub id: Option<String>,
    pub url: String,
    pub title: String,
}

/// A folder of the file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Folder {
    pub id: Option<String>,
    pub title: String,
    pub children: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Item {
    Mark(Mark),
    Folder(Folder),
}

/// A whole file: the items under `<xbel>` and the highest id handed out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Xbel {
    pub root: Vec<Item>,
    pub highest_id: i64,
}

impl Xbel {
    /// Every bookmark, depth first in the file's order.
    pub fn marks(&self) -> Vec<&Mark> {
        fn walk<'a>(items: &'a [Item], out: &mut Vec<&'a Mark>) {
            for item in items {
                match item {
                    Item::Mark(mark) => out.push(mark),
                    Item::Folder(folder) => walk(&folder.children, out),
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    /// The `n`th bookmark, depth first in the file's order (as [`Xbel::marks`] has them).
    pub fn nth_mark_mut(&mut self, n: usize) -> Option<&mut Mark> {
        fn walk<'a>(items: &'a mut [Item], n: &mut usize) -> Option<&'a mut Mark> {
            for item in items {
                match item {
                    Item::Mark(mark) if *n == 0 => return Some(mark),
                    Item::Mark(_) => *n -= 1,
                    Item::Folder(folder) => {
                        if let Some(found) = walk(&mut folder.children, n) {
                            return Some(found);
                        }
                    }
                }
            }
            None
        }
        walk(&mut self.root, &mut { n })
    }

    /// Remove the bookmarks at the places `at` ([`Xbel::marks`]'s order). Folders stay.
    pub fn remove_nth_marks(&mut self, at: &std::collections::HashSet<usize>) {
        fn walk(items: &mut Vec<Item>, at: &std::collections::HashSet<usize>, n: &mut usize) {
            items.retain_mut(|item| match item {
                Item::Mark(_) => {
                    *n += 1;
                    !at.contains(&(*n - 1))
                }
                Item::Folder(folder) => {
                    walk(&mut folder.children, at, n);
                    true
                }
            });
        }
        if !at.is_empty() {
            walk(&mut self.root, at, &mut 0);
        }
    }

    /// The bookmark with id `id`.
    #[cfg(test)]
    pub fn mark_mut(&mut self, id: &str) -> Option<&mut Mark> {
        fn walk<'a>(items: &'a mut [Item], id: &str) -> Option<&'a mut Mark> {
            for item in items {
                match item {
                    Item::Mark(mark) if mark.id.as_deref() == Some(id) => return Some(mark),
                    Item::Mark(_) => {}
                    Item::Folder(folder) => {
                        if let Some(found) = walk(&mut folder.children, id) {
                            return Some(found);
                        }
                    }
                }
            }
            None
        }
        walk(&mut self.root, id)
    }

    /// Remove the bookmark with id `id`, wherever it is. Folders stay. Returns whether
    /// there was one.
    #[cfg(test)]
    pub fn remove_mark(&mut self, id: &str) -> bool {
        fn walk(items: &mut Vec<Item>, id: &str) -> bool {
            if let Some(at) = items
                .iter()
                .position(|item| matches!(item, Item::Mark(m) if m.id.as_deref() == Some(id)))
            {
                items.remove(at);
                return true;
            }
            items.iter_mut().any(|item| match item {
                Item::Folder(folder) => walk(&mut folder.children, id),
                Item::Mark(_) => false,
            })
        }
        walk(&mut self.root, id)
    }

    /// The largest integer id in the file and its highest-id comment.
    fn max_id(&self) -> i64 {
        fn walk(items: &[Item], max: &mut i64) {
            for item in items {
                let (id, children) = match item {
                    Item::Mark(mark) => (&mark.id, None),
                    Item::Folder(folder) => (&folder.id, Some(&folder.children)),
                };
                if let Some(n) = id.as_deref().and_then(|id| id.parse::<i64>().ok()) {
                    *max = (*max).max(n);
                }
                if let Some(children) = children {
                    walk(children, max);
                }
            }
        }
        let mut max = self.highest_id.max(0);
        walk(&self.root, &mut max);
        max
    }

    /// How many new ids [`Xbel::next_id`] can still hand out, each above every id in the
    /// file (R53): none once the highest is `i64::MAX`.
    pub fn ids_left(&self) -> u64 {
        (i64::MAX - self.max_id()).unsigned_abs()
    }

    /// A new id, above every id in the file, as floccus hands them out. The sync checks
    /// [`Xbel::ids_left`] first.
    pub fn next_id(&mut self) -> String {
        let id = self.max_id().saturating_add(1);
        self.highest_id = id;
        id.to_string()
    }

    /// The folder at `path` (titles from the root), made if it is not there. An empty
    /// path is the root.
    pub fn folder_mut(&mut self, path: &[String]) -> &mut Vec<Item> {
        let mut missing = Vec::new();
        {
            // Find how much of the path there is, to hand out ids before borrowing.
            let mut items = &self.root;
            for (depth, title) in path.iter().enumerate() {
                match items.iter().find_map(|item| match item {
                    Item::Folder(f) if f.title == *title => Some(f),
                    _ => None,
                }) {
                    Some(folder) => items = &folder.children,
                    None => {
                        missing = path[depth..].to_vec();
                        break;
                    }
                }
            }
        }
        let ids: Vec<String> = missing.iter().map(|_| self.next_id()).collect();
        let mut ids = ids.into_iter();
        let mut items = &mut self.root;
        for title in path {
            let at = items
                .iter()
                .position(|item| matches!(item, Item::Folder(f) if f.title == *title));
            let at = match at {
                Some(at) => at,
                None => {
                    items.push(Item::Folder(Folder {
                        id: ids.next(),
                        title: title.clone(),
                        children: Vec::new(),
                    }));
                    items.len() - 1
                }
            };
            items = match &mut items[at] {
                Item::Folder(folder) => &mut folder.children,
                Item::Mark(_) => unreachable!("the position is a folder's"),
            };
        }
        items
    }
}

/// Read a file's text. A file that is not XBEL, declares entities, nests too deep or is too
/// large is refused with why.
pub(crate) fn parse(text: &str) -> Result<Xbel, String> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("it is larger than {MAX_FILE_BYTES} bytes"));
    }
    let body = without_doctype(text)?;
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..roxmltree::ParsingOptions::default()
    };
    let doc = roxmltree::Document::parse_with_options(&body, options)
        .map_err(|error| format!("it is not well-formed XML ({error})"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "xbel" {
        return Err(format!(
            "it is not XBEL (its root is <{}>)",
            root.tag_name().name()
        ));
    }
    let items = read_items(root, 0)?;
    Ok(Xbel {
        root: items,
        highest_id: highest_id(text).unwrap_or(0),
    })
}

/// `text` without its DOCTYPE declaration, which may name an external DTD (as floccus's
/// does: it is never fetched) but may not have an internal subset.
fn without_doctype(text: &str) -> Result<String, String> {
    if text.contains("<!ENTITY") {
        return Err("it declares entities".to_owned());
    }
    let Some(start) = text.find("<!DOCTYPE") else {
        return Ok(text.to_owned());
    };
    let end = text[start..]
        .find('>')
        .map(|n| start + n)
        .ok_or("its DOCTYPE is not closed")?;
    if text[start..end].contains('[') {
        return Err("its DOCTYPE has an internal subset".to_owned());
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    out.push_str(&text[end + 1..]);
    Ok(out)
}

/// The highest id of floccus's comment, read as floccus reads it: the first line with
/// `<!--- highestId :`, the number between its first and last colon.
fn highest_id(text: &str) -> Option<i64> {
    let line = text
        .lines()
        .find(|line| line.contains("<!--- highestId :"))?;
    let start = line.find(':')? + 1;
    let end = line.rfind(':')?;
    line.get(start..end)?.trim().parse().ok()
}

fn title_of(node: roxmltree::Node<'_, '_>) -> String {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name() == "title")
        .map(|t| {
            t.descendants()
                .filter(roxmltree::Node::is_text)
                .filter_map(|n| n.text())
                .collect::<String>()
        })
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn read_items(node: roxmltree::Node<'_, '_>, depth: usize) -> Result<Vec<Item>, String> {
    if depth > MAX_DEPTH {
        return Err(format!("its folders nest deeper than {MAX_DEPTH}"));
    }
    let mut items = Vec::new();
    for child in node.children().filter(roxmltree::Node::is_element) {
        let id = child.attribute("id").map(str::to_owned);
        match child.tag_name().name() {
            "bookmark" => items.push(Item::Mark(Mark {
                id,
                url: child.attribute("href").unwrap_or_default().to_owned(),
                title: title_of(child),
            })),
            "folder" => items.push(Item::Folder(Folder {
                id,
                title: title_of(child),
                children: read_items(child, depth + 1)?,
            })),
            _ => {}
        }
    }
    Ok(items)
}

// `text` for XML: the five special characters as entities, characters XML 1.0 cannot hold
// left out.
use edom_api::text::escape_xml as escape;

fn write_items(items: &[Item], depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    for item in items {
        match item {
            Item::Mark(mark) => {
                let _ = write!(out, "{pad}<bookmark href=\"{}\"", escape(&mark.url));
                if let Some(id) = &mark.id {
                    let _ = write!(out, " id=\"{}\"", escape(id));
                }
                let _ = write!(
                    out,
                    ">\n{pad}  <title>{}</title>\n{pad}</bookmark>\n",
                    escape(&mark.title)
                );
            }
            Item::Folder(folder) => {
                out.push_str(&pad);
                out.push_str("<folder");
                if let Some(id) = &folder.id {
                    let _ = write!(out, " id=\"{}\"", escape(id));
                }
                let _ = writeln!(out, ">\n{pad}  <title>{}</title>", escape(&folder.title));
                write_items(&folder.children, depth + 1, out);
                let _ = writeln!(out, "{pad}</folder>");
            }
        }
    }
}

/// The file's text, as floccus writes it.
pub(crate) fn write(xbel: &Xbel) -> String {
    let mut out = String::new();
    out.push_str(XML_DECLARATION);
    out.push('\n');
    out.push_str(DOCTYPE);
    out.push_str("\n<xbel version=\"1.0\">\n");
    let _ = writeln!(
        out,
        "<!--- highestId :{}: for Floccus bookmark sync browser extension -->",
        xbel.max_id()
    );
    write_items(&xbel.root, 0, &mut out);
    out.push_str("</xbel>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file as floccus 5 writes it.
    const FLOCCUS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xbel PUBLIC "+//IDN python.org//DTD XML Bookmark Exchange Language 1.0//EN//XML" "http://pyxml.sourceforge.net/topics/dtds/xbel.dtd">
<xbel version="1.0">
<!--- highestId :7: for Floccus bookmark sync browser extension -->
<bookmark href="https://example.org/?a=1&amp;b=2" id="1">
  <title>Example &amp; co</title>
</bookmark>
<folder id="2">
  <title>Work</title>
  <bookmark href="https://work.test/" id="3">
    <title>Work site</title>
  </bookmark>
  <folder id="4">
    <title>Deep</title>
    <bookmark href="javascript:alert(1)" id="5">
      <title>A bookmarklet</title>
    </bookmark>
  </folder>
</folder>
</xbel>"#;

    // spec: packages/bookmark#R24
    #[test]
    fn floccus_files_are_read_and_written_back_alike() {
        let xbel = parse(FLOCCUS).unwrap();
        assert_eq!(xbel.highest_id, 7);
        let marks = xbel.marks();
        assert_eq!(marks.len(), 3);
        assert_eq!(marks[0].url, "https://example.org/?a=1&b=2");
        assert_eq!(marks[0].title, "Example & co");
        assert_eq!(marks[1].id.as_deref(), Some("3"));
        let again = parse(&write(&xbel)).unwrap();
        assert_eq!(again, xbel);
        assert!(write(&xbel).starts_with(XML_DECLARATION));
    }

    /// At the highest id there is none left to hand out, and the sync is refused rather
    /// than hand out the same id twice.
    // spec: packages/bookmark#R53
    #[test]
    fn no_ids_are_left_above_the_largest() {
        let mut xbel = parse(FLOCCUS).unwrap();
        assert_eq!(xbel.ids_left(), (i64::MAX - 7).unsigned_abs());
        xbel.highest_id = i64::MAX - 1;
        assert_eq!(xbel.ids_left(), 1);
        assert_eq!(xbel.next_id(), i64::MAX.to_string());
        assert_eq!(xbel.ids_left(), 0);
        let text = format!(
            "{XML_DECLARATION}<xbel version=\"1.0\"><bookmark href=\"https://a.test/\" id=\"{}\"><title>a</title></bookmark></xbel>",
            i64::MAX
        );
        assert_eq!(parse(&text).unwrap().ids_left(), 0);
    }

    // spec: packages/bookmark#R24
    #[test]
    fn new_ids_are_above_every_id_and_the_comment() {
        let mut xbel = parse(FLOCCUS).unwrap();
        assert_eq!(xbel.next_id(), "8");
        // A comment below the ids in the file (another program wrote it): above the ids.
        xbel.highest_id = 2;
        assert_eq!(xbel.next_id(), "6");
        let text = write(&xbel);
        assert!(text.contains("<!--- highestId :6: for Floccus"), "{text}");
    }

    #[test]
    fn a_folder_is_found_or_made_and_others_stay() {
        let mut xbel = parse(FLOCCUS).unwrap();
        let path = vec!["Work".to_owned(), "edom".to_owned()];
        xbel.folder_mut(&path).push(Item::Mark(Mark {
            id: Some("99".to_owned()),
            url: "https://new.test/".to_owned(),
            title: "New".to_owned(),
        }));
        let text = write(&xbel);
        let again = parse(&text).unwrap();
        let Item::Folder(work) = &again.root[1] else {
            panic!("{text}")
        };
        assert_eq!(work.children.len(), 3, "{text}");
        let Item::Folder(made) = &work.children[2] else {
            panic!("{text}")
        };
        assert_eq!(made.title, "edom");
        assert_eq!(made.id.as_deref(), Some("8"));
    }

    // spec: packages/bookmark#R24
    #[test]
    fn hostile_files_are_refused() {
        let laughs = r#"<?xml version="1.0"?>
<!DOCTYPE xbel [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;">]>
<xbel><bookmark href="https://x.test/"><title>&b;</title></bookmark></xbel>"#;
        assert!(parse(laughs).unwrap_err().contains("entities"));
        let subset = r#"<?xml version="1.0"?><!DOCTYPE xbel [ ]><xbel/>"#;
        assert!(parse(subset).unwrap_err().contains("internal subset"));
        let external = r#"<?xml version="1.0"?><xbel><title>&ext;</title></xbel>"#;
        assert!(parse(external).is_err());
        let mut deep = String::from("<xbel>");
        for _ in 0..=MAX_DEPTH + 1 {
            deep.push_str("<folder><title>f</title>");
        }
        for _ in 0..=MAX_DEPTH + 1 {
            deep.push_str("</folder>");
        }
        deep.push_str("</xbel>");
        assert!(parse(&deep).unwrap_err().contains("deeper"));
        assert!(parse("<html><body/></html>")
            .unwrap_err()
            .contains("not XBEL"));
        assert!(parse("<xbel>").is_err());
        let huge = "x".repeat(MAX_FILE_BYTES as usize + 1);
        assert!(parse(&huge).unwrap_err().contains("larger"));
    }

    // spec: packages/bookmark#R24
    #[test]
    fn titles_with_markup_and_control_characters_are_written_safely() {
        let xbel = Xbel {
            root: vec![Item::Mark(Mark {
                id: Some("1".to_owned()),
                url: "https://x.test/\"><script>".to_owned(),
                title: "a</title><b>\u{1}'q'".to_owned(),
            })],
            highest_id: 1,
        };
        let again = parse(&write(&xbel)).unwrap();
        let marks = again.marks();
        assert_eq!(marks[0].url, "https://x.test/\"><script>");
        assert_eq!(marks[0].title, "a</title><b>'q'");
    }
}
