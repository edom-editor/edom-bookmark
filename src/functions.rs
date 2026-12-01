//! The functions of bookmark.el that its users' code calls, exported to the registry by
//! their bookmark.el names (edom decision 0184, docs/spec/packages/bookmark.md R73 to
//! R75): what the package already keeps of each bookmark, read by Rust (`Ed::call`), the
//! control Lisp and Elisp alike. A bookmark is named by its name, bookmark.el's
//! BOOKMARK-NAME-OR-RECORD given as a string.

use edom_api::{here, Ed, Effect, Function, Value, WireError, BAD_INPUT};

use crate::{bookmark_error, Bookmark, BookmarkCommands, BookmarkPlace};

/// The one argument of a function that takes a bookmark: its name, a string.
fn named<'e>(ed: &'e Ed, function: &str, args: &[Value]) -> Result<&'e Bookmark, WireError> {
    let name = match args {
        [Value::Str(name)] => name,
        _ => {
            return Err(WireError::new(
                BAD_INPUT,
                format!("{function} takes one argument, a bookmark's name"),
            ))
        }
    };
    ed.bookmark(name)
        .ok_or_else(|| bookmark_error(format!("Invalid bookmark {name}")))
}

fn path_text(path: &std::path::Path) -> Value {
    Value::Str(path.to_string_lossy().into_owned())
}

pub(crate) fn define(ed: &mut Ed) -> Result<(), WireError> {
    ed.define_function(
        Function::new(
            "bookmark-all-names",
            "The names of every bookmark, in the list's order.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            if !args.is_empty() {
                return Err(WireError::new(
                    BAD_INPUT,
                    "bookmark-all-names takes no argument",
                ));
            }
            Ok(Value::List(
                ed.bookmarks()
                    .iter()
                    .map(|b| Value::Str(b.name.clone()))
                    .collect(),
            ))
        }),
    )?;
    ed.define_function(
        Function::new(
            "bookmark-get-filename",
            "The file the bookmark named BOOKMARK goes to, as an absolute name; nil for a \
             page's bookmark.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            Ok(match &named(ed, "bookmark-get-filename", args)?.place {
                BookmarkPlace::File { path, .. } => path_text(path),
                BookmarkPlace::Page { .. } => Value::nil(),
            })
        }),
    )?;
    ed.define_function(
        Function::new(
            "bookmark-location",
            "Where the bookmark named BOOKMARK goes: its file's absolute name, or its page's \
             URL.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            Ok(match &named(ed, "bookmark-location", args)?.place {
                BookmarkPlace::File { path, .. } => path_text(path),
                BookmarkPlace::Page { url, .. } => Value::Str(url.clone()),
            })
        }),
    )?;
    Ok(())
}
