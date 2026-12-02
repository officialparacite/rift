//! Rift's own messages.
//!
//! What goes out of the panel and comes back is JSON with a version on it, so
//! neither side has to guess. Nothing depends on an agent knowing this
//! format: it learns it from the message it was given, and a plain diff you
//! paste is taken as yours. The format is for the panel, for `rift propose`,
//! and for anything that wants to hand Rift a change on purpose.
//!
//! Two kinds:
//!
//! `code` — some lines of a file, and room for an answer:
//! ```json
//! { "rift": 1, "kind": "code",
//!   "places": [ { "file": "src/parse.rs", "lines": [10, 12], "code": "…",
//!                 "replace_with": null, "note": null } ] }
//! ```
//!
//! `change` — a change somebody made, as a unified diff:
//! ```json
//! { "rift": 1, "kind": "change", "from": "Kiro", "space": "api",
//!   "root": "/Users/x/api", "note": "fix the parser", "base": "HEAD",
//!   "diff": "…", "diff_path": null }
//! ```
use crate::err::{Code, Error, Result};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct Place {
    pub file: String,
    pub first: u32,
    pub last: u32,
    pub code: String,
    /// What to put there instead, when the message carries an answer.
    pub replace_with: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Code { places: Vec<Place> },
    Change { from: Option<String>, root: Option<String>, note: Option<String>, base: Option<String>, diff: String },
}

/// Reads a message, saying exactly what is wrong with it and where. `name` is
/// what the text came from, for the error's own report.
pub fn read(name: &str, text: &str) -> Result<Message> {
    let bad = |message: String, help: &str| {
        Error::new(Code::BadMessage, message).help(help.to_string()).span(name, text, 0, text.chars().count().min(200))
    };
    let value: Value = serde_json::from_str(text).map_err(|e| {
        let at = offset_of(text, e.line(), e.column());
        Error::new(Code::BadMessage, format!("this isn't JSON: {e}"))
            .help("a rift message is one JSON object")
            .span(name, text, at, 1)
    })?;
    let obj = value.as_object().ok_or_else(|| bad("a rift message is a JSON object".into(), "it starts with {"))?;
    match obj.get("rift").and_then(Value::as_u64) {
        Some(1) => {}
        Some(other) => {
            return Err(bad(
                format!("this message says it is rift {other}; this rift reads 1"),
                "a newer Rift wrote it: update this one",
            ))
        }
        None => {
            return Err(bad(
                "no \"rift\" in this message".into(),
                "every rift message starts with \"rift\": 1 and a \"kind\"",
            ))
        }
    }
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("no \"kind\" in this message".into(), "\"code\" (some lines of a file) or \"change\" (a diff)"))?;
    match kind {
        "code" => {
            let list = obj
                .get("places")
                .and_then(Value::as_array)
                .ok_or_else(|| bad("a code message needs \"places\"".into(), "a list, each with a file, its lines and the code"))?;
            if list.is_empty() {
                return Err(bad("\"places\" is empty".into(), "one place at least: a file and its lines"));
            }
            let mut places = Vec::new();
            for (i, item) in list.iter().enumerate() {
                places.push(place(i, item, &bad)?);
            }
            Ok(Message::Code { places })
        }
        "change" => {
            let diff = obj.get("diff").and_then(Value::as_str).unwrap_or("").to_string();
            if diff.trim().is_empty() {
                return Err(bad(
                    "a change message needs \"diff\"".into(),
                    "a unified diff, as git writes one; \"diff_path\" names a file holding it",
                ));
            }
            Ok(Message::Change {
                from: obj.get("from").and_then(Value::as_str).map(str::to_string),
                root: obj.get("root").and_then(Value::as_str).map(str::to_string),
                note: obj.get("note").and_then(Value::as_str).map(str::to_string),
                base: obj.get("base").and_then(Value::as_str).map(str::to_string),
                diff,
            })
        }
        other => Err(bad(
            format!("no such kind: {other}"),
            "\"code\" (some lines of a file) or \"change\" (a diff)",
        )),
    }
}

fn place(i: usize, item: &Value, bad: &impl Fn(String, &str) -> Error) -> Result<Place> {
    let obj = item
        .as_object()
        .ok_or_else(|| bad(format!("place {} isn't an object", i + 1), "each place is { file, lines, code }"))?;
    let file = obj
        .get("file")
        .and_then(Value::as_str)
        .ok_or_else(|| bad(format!("place {} has no \"file\"", i + 1), "the path inside the folder being reviewed"))?
        .to_string();
    if file.is_empty() || file.starts_with('/') || file.split('/').any(|p| p == "..") {
        return Err(bad(
            format!("that path leads outside the folder: {file}"),
            "a path inside it, with no .. in it",
        ));
    }
    let lines = obj
        .get("lines")
        .and_then(Value::as_array)
        .ok_or_else(|| bad(format!("place {} has no \"lines\"", i + 1), "[first, last], counting from 1"))?;
    let (first, last) = match lines.as_slice() {
        [a, b] => (
            a.as_u64().ok_or_else(|| bad("a line number isn't a number".into(), "[first, last], counting from 1"))?,
            b.as_u64().ok_or_else(|| bad("a line number isn't a number".into(), "[first, last], counting from 1"))?,
        ),
        _ => return Err(bad(format!("place {}: \"lines\" is [first, last]", i + 1), "two numbers, counting from 1")),
    };
    if first == 0 || last < first {
        return Err(bad(
            format!("those lines don't make sense: {first} to {last}"),
            "the first line is 1, and the last is not before the first",
        ));
    }
    Ok(Place {
        file,
        first: first as u32,
        last: last as u32,
        code: obj.get("code").and_then(Value::as_str).unwrap_or("").to_string(),
        replace_with: obj.get("replace_with").and_then(Value::as_str).map(str::to_string),
        note: obj.get("note").and_then(Value::as_str).map(str::to_string),
    })
}

/// Where line and column (as serde counts them, from 1) fall in the text, in
/// characters, so miette can underline the spot.
fn offset_of(text: &str, line: usize, column: usize) -> usize {
    let mut at = 0usize;
    for (i, l) in text.split('\n').enumerate() {
        if i + 1 == line {
            return at + column.saturating_sub(1).min(l.chars().count());
        }
        at += l.chars().count() + 1;
    }
    text.chars().count().saturating_sub(1)
}

/// A `change` message for a diff somebody made.
pub fn change(from: &str, root: &str, note: Option<&str>, base: Option<&str>, diff: &str) -> Value {
    serde_json::json!({
        "rift": 1,
        "kind": "change",
        "from": from,
        "root": root,
        "note": note,
        "base": base,
        "diff": diff,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(text: &str) -> Result<Message> {
        read("pasted", text)
    }

    #[test]
    fn reads_a_code_message() {
        let m = code(r#"{"rift":1,"kind":"code","places":[{"file":"src/a.rs","lines":[10,12],"code":"x","replace_with":"y","note":"why"}]}"#).unwrap();
        let Message::Code { places } = m else { panic!("not code") };
        assert_eq!(places.len(), 1);
        assert_eq!((places[0].first, places[0].last), (10, 12));
        assert_eq!(places[0].file, "src/a.rs");
        assert_eq!(places[0].code, "x");
        assert_eq!(places[0].replace_with.as_deref(), Some("y"));
        assert_eq!(places[0].note.as_deref(), Some("why"));
    }

    #[test]
    fn reads_a_change_message() {
        let m = code(r#"{"rift":1,"kind":"change","from":"Kiro","root":"/p","diff":"@@ -1 +1 @@\n-a\n+b\n"}"#).unwrap();
        let Message::Change { from, diff, .. } = m else { panic!("not a change") };
        assert_eq!(from.as_deref(), Some("Kiro"));
        assert!(diff.starts_with("@@"));
    }

    #[test]
    fn says_what_is_wrong_and_where() {
        let cases = [
            ("not json at all", "isn't JSON"),
            ("[]", "is a JSON object"),
            (r#"{"kind":"code"}"#, "no \"rift\""),
            (r#"{"rift":2,"kind":"code"}"#, "rift 2"),
            (r#"{"rift":1}"#, "no \"kind\""),
            (r#"{"rift":1,"kind":"sideways"}"#, "no such kind"),
            (r#"{"rift":1,"kind":"code"}"#, "needs \"places\""),
            (r#"{"rift":1,"kind":"code","places":[]}"#, "is empty"),
            (r#"{"rift":1,"kind":"code","places":[{}]}"#, "no \"file\""),
            (r#"{"rift":1,"kind":"code","places":[{"file":"a"}]}"#, "no \"lines\""),
            (r#"{"rift":1,"kind":"code","places":[{"file":"a","lines":[0,1]}]}"#, "don't make sense"),
            (r#"{"rift":1,"kind":"code","places":[{"file":"a","lines":[5,2]}]}"#, "don't make sense"),
            (r#"{"rift":1,"kind":"code","places":[{"file":"a","lines":[1]}]}"#, "[first, last]"),
            (r#"{"rift":1,"kind":"change","from":"x"}"#, "needs \"diff\""),
        ];
        for (text, want) in cases {
            let e = code(text).expect_err(text);
            assert_eq!(e.code, Code::BadMessage, "{text}");
            assert!(e.message.contains(want), "{text}: {}", e.message);
            assert!(e.help.is_some(), "{text}: no help");
        }
    }

    #[test]
    fn a_path_may_not_lead_out_of_the_folder() {
        for path in ["/etc/passwd", "../outside.rs", "a/../../b.rs", ""] {
            let text = format!(r#"{{"rift":1,"kind":"code","places":[{{"file":"{path}","lines":[1,1]}}]}}"#);
            let e = code(&text).expect_err(path);
            assert!(
                e.message.contains("outside the folder") || e.message.contains("no \"file\""),
                "{path}: {}",
                e.message
            );
        }
    }

    #[test]
    fn a_broken_place_is_underlined_where_it_went_wrong() {
        let e = code("{\"rift\":1,\n\"kind\":\"code\",\n\"places\":[}").expect_err("bad json");
        assert!(e.span.is_some() && e.src.is_some());
    }
}
