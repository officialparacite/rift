//! Rift's own messages.
//!
//! What goes out of the panel and comes back is JSON with a version on it, so
//! neither side has to guess. Nothing depends on an agent knowing this
//! format: it learns it from the message it was given, and a plain diff you
//! paste is taken as yours. The format is for the panel, for `rift propose`,
//! and for anything that wants to hand Rift a change on purpose.
//!
//! What it carries says which it is:
//!
//! places: some lines of a file, and room for an answer:
//! ```json
//! { "rift": 1,
//!   "places": [ { "file": "src/parse.rs", "lines": [10, 12], "code": "…",
//!                 "reviewed": false, "replace_with": null, "note": null,
//!                 "detail": [ { "kind": "same", "old": 10, "new": 10, "text": "…", "reviewed": null }, … ] } ] }
//! ```
//! `detail`, when a place carries it, is each of its lines one by one as the
//! diff showed them (removed ones too); then the place's text is the kept
//! lines' text, and `code` edited in place is an answer as `replace_with` is.
//!
//! a diff: a change somebody made, as a unified diff:
//! ```json
//! { "rift": 1, "from": "Kiro", "root": "/Users/x/api", "base": "HEAD",
//!   "note": "fix the parser", "diff": "…" }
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
    /// Each line one by one, as the diff showed them, when the message has
    /// them.
    pub detail: Option<Vec<Detail>>,
}

/// One line of a place as the diff showed it: added, removed or the same,
/// with its number on each side (a removed line has none in the file, an
/// added one none on the side compared from).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub kind: String,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
    pub reviewed: Option<bool>,
}

impl Place {
    /// The lines the place was made from, as they were then: the detail's
    /// lines that aren't removed, else `code`.
    pub fn original(&self) -> String {
        match &self.detail {
            Some(detail) => detail.iter().filter(|d| d.kind != "removed").map(|d| d.text.as_str()).collect::<Vec<_>>().join("\n"),
            None => self.code.clone(),
        }
    }

    /// What to put in the place of those lines: `replace_with` when it is
    /// there; else `code`, when the message has a detail and the code was
    /// edited in place (it differs from the detail's lines); else nothing,
    /// and the place only points.
    pub fn answer(&self) -> Option<&str> {
        if let Some(r) = &self.replace_with {
            return Some(r);
        }
        if self.detail.is_some() && self.code != self.original() {
            return Some(&self.code);
        }
        None
    }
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
                "every rift message starts with \"rift\": 1, then its \"places\" or its \"diff\"",
            ))
        }
    }
    let both = "\"places\" (some lines of a file) or \"diff\" (a change), not both";
    match (obj.get("places"), obj.get("diff")) {
        (Some(_), Some(_)) => Err(bad("this message has both \"places\" and a \"diff\"".into(), both)),
        (Some(list), None) => {
            let list = list
                .as_array()
                .ok_or_else(|| bad("\"places\" is a list".into(), "a list, each with a file, its lines and the code"))?;
            if list.is_empty() {
                return Err(bad("\"places\" is empty".into(), "one place at least: a file and its lines"));
            }
            let mut places = Vec::new();
            for (i, item) in list.iter().enumerate() {
                places.push(place(i, item, &bad)?);
            }
            Ok(Message::Code { places })
        }
        (None, Some(diff)) => {
            let diff = diff.as_str().unwrap_or("").to_string();
            if diff.trim().is_empty() {
                return Err(bad("this message's \"diff\" is empty".into(), "a unified diff, as git writes one"));
            }
            Ok(Message::Change {
                from: obj.get("from").and_then(Value::as_str).map(str::to_string),
                root: obj.get("root").and_then(Value::as_str).map(str::to_string),
                note: obj.get("note").and_then(Value::as_str).map(str::to_string),
                base: obj.get("base").and_then(Value::as_str).map(str::to_string),
                diff,
            })
        }
        (None, None) => Err(bad("this message has no \"places\" and no \"diff\"".into(), both)),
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
    let detail = match obj.get("detail") {
        None | Some(Value::Null) => None,
        Some(list) => Some(detail_of(i, list, first as u32, last as u32, bad)?),
    };
    // With a detail, a message that left `code` out hasn't edited it.
    let code = match (obj.get("code").and_then(Value::as_str), &detail) {
        (Some(c), _) => c.to_string(),
        (None, Some(d)) => d.iter().filter(|d| d.kind != "removed").map(|d| d.text.as_str()).collect::<Vec<_>>().join("\n"),
        (None, None) => String::new(),
    };
    Ok(Place {
        file,
        first: first as u32,
        last: last as u32,
        code,
        replace_with: obj.get("replace_with").and_then(Value::as_str).map(str::to_string),
        note: obj.get("note").and_then(Value::as_str).map(str::to_string),
        detail,
    })
}

/// A place's `detail`, read and checked: its lines that aren't removed are
/// exactly the place's lines FIRST..LAST, in order, by their `new` numbers.
fn detail_of(i: usize, list: &Value, first: u32, last: u32, bad: &impl Fn(String, &str) -> Error) -> Result<Vec<Detail>> {
    let n = i + 1;
    let list = list
        .as_array()
        .ok_or_else(|| bad(format!("place {n}'s \"detail\" is a list"), "one entry per line: { kind, old, new, text, reviewed }"))?;
    let mut out = Vec::new();
    for (k, item) in list.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| bad(format!("place {n}'s detail, line {}: not an object", k + 1), "each line is { kind, old, new, text, reviewed }"))?;
        let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
        if !["added", "removed", "same"].contains(&kind.as_str()) {
            return Err(bad(
                format!("place {n}'s detail, line {}: \"kind\" is {kind:?}", k + 1),
                "\"added\", \"removed\" or \"same\"",
            ));
        }
        let number = |key: &str| -> Result<Option<u32>> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_u64()
                    .map(|x| Some(x as u32))
                    .ok_or_else(|| bad(format!("place {n}'s detail, line {}: \"{key}\" isn't a number", k + 1), "a line number, counting from 1, or null")),
            }
        };
        let text = obj
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| bad(format!("place {n}'s detail, line {}: no \"text\"", k + 1), "the line's text, without its newline"))?
            .to_string();
        out.push(Detail { kind, old: number("old")?, new: number("new")?, text, reviewed: obj.get("reviewed").and_then(Value::as_bool) });
    }
    // The kept lines are the place's lines, each by its number in the file.
    let kept: Vec<Option<u32>> = out.iter().filter(|d| d.kind != "removed").map(|d| d.new).collect();
    let want: Vec<Option<u32>> = (first..=last).map(Some).collect();
    if kept != want {
        let got = kept.iter().map(|k| k.map(|x| x.to_string()).unwrap_or_else(|| "null".into())).collect::<Vec<_>>().join(", ");
        return Err(bad(
            format!("place {n}'s detail doesn't fit its lines"),
            &format!("its lines are {first}-{last}, so the detail's lines that aren't removed should be {} with those \"new\" numbers in order; they are [{got}]",
                if first == last { "that one line".to_string() } else { format!("those {} lines", last - first + 1) }),
        ));
    }
    Ok(out)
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

/// A message for a diff somebody made.
pub fn change(from: &str, root: &str, note: Option<&str>, base: Option<&str>, diff: &str) -> Value {
    serde_json::json!({
        "rift": 1,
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
        let m = code(r#"{"rift":1,"places":[{"file":"src/a.rs","lines":[10,12],"code":"x","reviewed":true,"replace_with":"y","note":"why"}]}"#).unwrap();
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
        let m = code(r#"{"rift":1,"from":"Kiro","root":"/p","diff":"@@ -1 +1 @@\n-a\n+b\n"}"#).unwrap();
        let Message::Change { from, diff, .. } = m else { panic!("not a change") };
        assert_eq!(from.as_deref(), Some("Kiro"));
        assert!(diff.starts_with("@@"));
    }

    #[test]
    fn says_what_is_wrong_and_where() {
        let cases = [
            ("not json at all", "isn't JSON"),
            ("[]", "is a JSON object"),
            (r#"{"places":[]}"#, "no \"rift\""),
            (r#"{"rift":2,"places":[]}"#, "rift 2"),
            (r#"{"rift":1}"#, "no \"places\" and no \"diff\""),
            (r#"{"rift":1,"from":"x"}"#, "no \"places\" and no \"diff\""),
            (r#"{"rift":1,"places":[],"diff":"x"}"#, "both"),
            (r#"{"rift":1,"places":{}}"#, "is a list"),
            (r#"{"rift":1,"places":[]}"#, "is empty"),
            (r#"{"rift":1,"places":[{}]}"#, "no \"file\""),
            (r#"{"rift":1,"places":[{"file":"a"}]}"#, "no \"lines\""),
            (r#"{"rift":1,"places":[{"file":"a","lines":[0,1]}]}"#, "don't make sense"),
            (r#"{"rift":1,"places":[{"file":"a","lines":[5,2]}]}"#, "don't make sense"),
            (r#"{"rift":1,"places":[{"file":"a","lines":[1]}]}"#, "[first, last]"),
            (r#"{"rift":1,"from":"x","diff":" "}"#, "is empty"),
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
            let text = format!(r#"{{"rift":1,"places":[{{"file":"{path}","lines":[1,1]}}]}}"#);
            let e = code(&text).expect_err(path);
            assert!(
                e.message.contains("outside the folder") || e.message.contains("no \"file\""),
                "{path}: {}",
                e.message
            );
        }
    }

    fn detailed(code: &str, replace_with: &str, detail: &str) -> Result<Message> {
        let rw = if replace_with == "null" { "null".to_string() } else { format!("{replace_with:?}") };
        code_msg(&format!(
            r#"{{"rift":1,"places":[{{"file":"a.rs","lines":[10,11],"code":{code:?},"replace_with":{rw},"note":null,"detail":{detail}}}]}}"#
        ))
    }
    fn code_msg(text: &str) -> Result<Message> {
        read("pasted", text)
    }
    const TWO: &str = r#"[{"kind":"removed","old":10,"new":null,"text":"old a","reviewed":true},
        {"kind":"added","old":null,"new":10,"text":"a","reviewed":true},
        {"kind":"same","old":11,"new":11,"text":"b","reviewed":null}]"#;

    #[test]
    fn a_detail_lists_each_line_and_the_kept_ones_are_the_places_text() {
        let Message::Code { places } = detailed("a\nb", "null", TWO).unwrap() else { panic!("not code") };
        let p = &places[0];
        assert_eq!(p.detail.as_ref().unwrap().len(), 3);
        assert_eq!(p.detail.as_ref().unwrap()[0], Detail { kind: "removed".into(), old: Some(10), new: None, text: "old a".into(), reviewed: Some(true) });
        assert_eq!(p.original(), "a\nb", "the removed line isn't in the file");
        assert_eq!(p.answer(), None, "the code as it was: the place only points");
    }

    #[test]
    fn an_edited_code_is_the_answer_when_there_is_a_detail() {
        let Message::Code { places } = detailed("A\nb", "null", TWO).unwrap() else { panic!("not code") };
        assert_eq!(places[0].answer(), Some("A\nb"));
        assert_eq!(places[0].original(), "a\nb");
        // replace_with still wins.
        let Message::Code { places } = detailed("A\nb", "Z", TWO).unwrap() else { panic!("not code") };
        assert_eq!(places[0].answer(), Some("Z"));
        // An empty edited code takes the lines out.
        let Message::Code { places } = detailed("", "null", TWO).unwrap() else { panic!("not code") };
        assert_eq!(places[0].answer(), Some(""));
        // Without a detail, an edited code is only the code: nothing says what it was.
        let Message::Code { places } = code_msg(r#"{"rift":1,"places":[{"file":"a.rs","lines":[1,1],"code":"edited","replace_with":null}]}"#).unwrap() else { panic!() };
        assert_eq!(places[0].answer(), None);
        // A detail with no code at all: not an edit.
        let Message::Code { places } = code_msg(&format!(r#"{{"rift":1,"places":[{{"file":"a.rs","lines":[10,11],"detail":{TWO}}}]}}"#)).unwrap() else { panic!() };
        assert_eq!(places[0].answer(), None);
        assert_eq!(places[0].code, "a\nb");
    }

    #[test]
    fn a_detail_that_doesnt_fit_its_lines_is_refused_with_what_doesnt_fit() {
        let off = r#"[{"kind":"added","old":null,"new":10,"text":"a","reviewed":true},{"kind":"same","old":12,"new":12,"text":"b","reviewed":null}]"#;
        let e = detailed("a\nb", "null", off).unwrap_err();
        assert_eq!(e.code, Code::BadMessage);
        assert!(e.message.contains("doesn't fit its lines"), "{}", e.message);
        assert!(e.help.as_deref().unwrap_or("").contains("[10, 12]"), "{:?}", e.help);
        let short = r#"[{"kind":"same","old":10,"new":10,"text":"a","reviewed":null}]"#;
        assert!(detailed("a", "null", short).unwrap_err().help.unwrap().contains("those 2 lines"));
        for (bad_detail, want) in [
            (r#"{}"#, "is a list"),
            (r#"[1]"#, "not an object"),
            (r#"[{"kind":"gone","text":"x","new":10}]"#, "\"kind\" is \"gone\""),
            (r#"[{"kind":"same","new":"ten","text":"x"}]"#, "isn't a number"),
            (r#"[{"kind":"same","new":10}]"#, "no \"text\""),
        ] {
            let e = detailed("a\nb", "null", bad_detail).unwrap_err();
            assert!(e.message.contains(want), "{bad_detail}: {}", e.message);
        }
        // null is no detail at all.
        assert!(detailed("a\nb", "null", "null").is_ok());
    }

    #[test]
    fn a_broken_place_is_underlined_where_it_went_wrong() {
        let e = code("{\"rift\":1,\n\"places\":\n[}").expect_err("bad json");
        assert!(e.span.is_some() && e.src.is_some());
    }
}
