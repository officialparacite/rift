//! Syntax colors.
//!
//! Rift doesn't pick colors: it says what each piece of a line *is* (a
//! keyword, a string, a comment) and the panel paints that in the layout's
//! own theme. So one list of names, small on purpose, has to carry every
//! language.
//!
//! Each file version is coloured whole, then the diff's lines take their
//! pieces by line number. Colouring only the lines a diff shows would get
//! strings and comments wrong, because a quote three lines above decides
//! what the line under it is.
use std::sync::OnceLock;
use syntect::parsing::{ParseState, Scope, ScopeStack, ScopeStackOp, SyntaxSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Keyword,
    Str,
    Comment,
    Function,
    Type,
    Number,
    Constant,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Keyword => "keyword",
            Class::Str => "string",
            Class::Comment => "comment",
            Class::Function => "function",
            Class::Type => "type",
            Class::Number => "number",
            Class::Constant => "constant",
        }
    }
}

/// A piece of one line: the characters from `start` up to `end`, and what
/// they are. Offsets count characters, not bytes, so the panel can slice the
/// text it was given.
pub type Span = (usize, usize, Class);

/// Extensions the bundled grammars don't know, each read as the nearest one
/// they do. TypeScript as JavaScript (what Herdr's own file preview does),
/// a Vue or Svelte file as HTML, and so on: the colors are close enough to
/// read, and a file with no grammar at all would have none.
const LIKE: &[(&str, &str)] = &[
    ("ts", "js"),
    ("tsx", "js"),
    ("mts", "js"),
    ("cts", "js"),
    ("jsx", "js"),
    ("mjs", "js"),
    ("cjs", "js"),
    ("jsonc", "json"),
    ("json5", "json"),
    ("toml", "yaml"),
    ("scss", "css"),
    ("sass", "css"),
    ("less", "css"),
    ("vue", "html"),
    ("svelte", "html"),
    ("astro", "html"),
    ("kt", "java"),
    ("kts", "java"),
    ("swift", "java"),
    ("ex", "rb"),
    ("exs", "rb"),
    ("zig", "c"),
    ("hpp", "cpp"),
    ("hh", "cpp"),
    ("mjsx", "js"),
];

/// The extension to look a path's grammar up by: its own, or the nearest one
/// the bundled grammars know.
fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(LIKE.iter().find(|(from, _)| *from == ext).map(|(_, to)| (*to).to_string()).unwrap_or(ext))
}

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(|| {
        let began = std::time::Instant::now();
        let set = SyntaxSet::load_defaults_newlines();
        crate::timing::took("syntax set loaded", began);
        set
    })
}

/// The language's name for a path ("Rust"), or None when nothing matches.
pub fn language(path: &str) -> Option<String> {
    syntax_of(path).map(|s| s.name.clone())
}

/// The grammar for a path: by its whole name (Makefile, Dockerfile), else by
/// its extension, else by the nearest extension the grammars know.
fn syntax_of(path: &str) -> Option<&'static syntect::parsing::SyntaxReference> {
    let ss = syntaxes();
    let name = path.rsplit('/').next().unwrap_or(path);
    ss.find_syntax_by_extension(name)
        .or_else(|| name.rsplit_once('.').and_then(|(_, e)| ss.find_syntax_by_extension(e)))
        .or_else(|| extension(path).and_then(|e| ss.find_syntax_by_extension(&e)))
}

/// Every line of `content`, each as the pieces that have a class. A line with
/// nothing but plain text gets an empty list. None when the language is
/// unknown or the file is too big to be worth colouring.
#[cfg(test)]
pub fn highlight(path: &str, content: &str, max_bytes: usize) -> Option<Vec<Vec<Span>>> {
    highlight_until(path, content, max_bytes, &|_| false)
}

/// `highlight`, stopping once DONE says so, asked with the number of lines
/// coloured so far: a diff only ever asks for lines up to its last hunk,
/// and a line's colours depend on the lines above it alone, so the rest of
/// a long file needn't be read. The lines left out have no entry.
pub fn highlight_until(path: &str, content: &str, max_bytes: usize, done: &dyn Fn(usize) -> bool) -> Option<Vec<Vec<Span>>> {
    if content.len() > max_bytes {
        return None;
    }
    let ss = syntaxes();
    let syntax = syntax_of(path)?;
    let began = std::time::Instant::now();
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut known = Known::default();
    let mut out = Vec::new();
    for line in content.split_inclusive('\n') {
        if done(out.len()) {
            break;
        }
        let ops = match state.parse_line(line, ss) {
            Ok(ops) => ops,
            // A line the grammar chokes on: that line has no colors, and the
            // rest of the file still gets them.
            Err(_) => {
                out.push(Vec::new());
                continue;
            }
        };
        out.push(spans_of(line, &ops, &mut stack, &mut known));
    }
    crate::timing::took(&format!("highlighted {path} ({} lines)", out.len()), began);
    Some(out)
}

/// What each scope seen so far means to us, so a scope's name is built and
/// read once per file, not once per piece of every line.
type Known = std::collections::HashMap<Scope, Option<Class>>;

/// The scope stack walked across one line, turned into our few classes.
/// `ops` are byte offsets into the line; the spans are character offsets.
fn spans_of(line: &str, ops: &[(usize, ScopeStackOp)], stack: &mut ScopeStack, known: &mut Known) -> Vec<Span> {
    // Where each byte offset lands in characters, and the characters without
    // the line's own newline (the diff's text has none).
    let mut chars_at = Vec::with_capacity(line.len() + 1);
    let mut n = 0usize;
    for (i, _) in line.char_indices() {
        while chars_at.len() <= i {
            chars_at.push(n);
        }
        n += 1;
    }
    while chars_at.len() <= line.len() {
        chars_at.push(n);
    }
    let visible = line.trim_end_matches(['\n', '\r']).chars().count();
    let mut out: Vec<Span> = Vec::new();
    let mut last = 0usize;
    let push = |from: usize, to: usize, class: Option<Class>, out: &mut Vec<Span>| {
        let (a, b) = (chars_at[from].min(visible), chars_at[to].min(visible));
        if a >= b {
            return;
        }
        if let Some(c) = class {
            // One run of the same class instead of many touching ones.
            if let Some(prev) = out.last_mut() {
                if prev.2 == c && prev.1 == a {
                    prev.1 = b;
                    return;
                }
            }
            out.push((a, b, c));
        }
    };
    for (i, op) in ops {
        let i = (*i).min(line.len());
        if i > last {
            push(last, i, class_of(stack, known), &mut out);
        }
        let _ = stack.apply(op);
        last = i;
    }
    if last < line.len() {
        push(last, line.len(), class_of(stack, known), &mut out);
    }
    out
}

/// The innermost scope that means something to us.
fn class_of(stack: &ScopeStack, known: &mut Known) -> Option<Class> {
    for scope in stack.as_slice().iter().rev() {
        if let Some(c) = *known.entry(*scope).or_insert_with(|| class_from(scope)) {
            return Some(c);
        }
    }
    None
}

fn class_from(scope: &Scope) -> Option<Class> {
    let name = scope.build_string();
    let n = name.as_str();
    if n.starts_with("comment") {
        Some(Class::Comment)
    } else if n.starts_with("string") || n.starts_with("constant.character.escape") {
        Some(Class::Str)
    } else if n.starts_with("constant.numeric") {
        Some(Class::Number)
    } else if n.starts_with("constant") || n.starts_with("variable.other.constant") {
        Some(Class::Constant)
    } else if n.starts_with("keyword") || n.starts_with("storage") {
        Some(Class::Keyword)
    } else if n.starts_with("entity.name.function")
        || n.starts_with("support.function")
        || n.starts_with("meta.function-call")
        || n.starts_with("variable.function")
    {
        Some(Class::Function)
    } else if n.starts_with("entity.name.type")
        || n.starts_with("entity.name.class")
        || n.starts_with("entity.name.struct")
        || n.starts_with("entity.name.enum")
        || n.starts_with("entity.name.trait")
        || n.starts_with("entity.name.namespace")
        || n.starts_with("entity.name.tag")
        || n.starts_with("entity.other.inherited-class")
        || n.starts_with("support.type")
        || n.starts_with("support.class")
        || n.starts_with("markup.heading")
    {
        Some(Class::Type)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(path: &str, content: &str) -> Vec<Vec<(usize, usize, &'static str)>> {
        highlight(path, content, 1 << 20)
            .unwrap()
            .into_iter()
            .map(|line| line.into_iter().map(|(a, b, c)| (a, b, c.as_str())).collect())
            .collect()
    }

    #[test]
    fn knows_the_language_from_the_name() {
        assert_eq!(language("src/main.rs").as_deref(), Some("Rust"));
        assert_eq!(language("a/b/app.js").as_deref(), Some("JavaScript"));
        assert_eq!(language("Makefile").as_deref(), Some("Makefile"));
        assert_eq!(language("notes.zzz"), None);
    }

    #[test]
    fn a_language_with_no_grammar_reads_as_the_nearest_one() {
        // The bundled grammars stop at JavaScript, and most of today's code
        // is in languages that came after them.
        for (path, want) in [
            ("src/app.ts", "JavaScript"),
            ("src/App.tsx", "JavaScript"),
            ("a.svelte", "HTML"),
            ("a.vue", "HTML"),
            ("Cargo.toml", "YAML"),
            ("a.scss", "CSS"),
            ("Main.kt", "Java"),
            ("a.swift", "Java"),
            ("a.jsonc", "JSON"),
        ] {
            assert_eq!(language(path).as_deref(), Some(want), "{path}");
        }
        // And it really colours them, not just names them.
        let got = classes("src/app.ts", "const x: number = 1;\n");
        assert!(got[0].iter().any(|&(_, _, c)| c == "keyword"), "{:?}", got[0]);
    }

    #[test]
    fn says_what_each_piece_of_a_line_is() {
        let got = classes("a.rs", "fn main() {\n    let x = 1; // why\n}\n");
        assert_eq!(got[0][0], (0, 2, "keyword"), "fn is a keyword");
        assert_eq!(got[0][1], (3, 7, "function"), "main() is a call");
        // "    let x = 1; // why"
        assert!(got[1].contains(&(4, 7, "keyword")), "let: {:?}", got[1]);
        assert!(got[1].contains(&(12, 13, "number")), "1: {:?}", got[1]);
        assert!(got[1].contains(&(15, 21, "comment")), "// why: {:?}", got[1]);
    }

    #[test]
    fn a_line_inside_a_comment_that_opened_above_is_a_comment() {
        // This is why whole files are coloured and not the diff's own lines.
        let got = classes("a.rs", "/* open\nstill a comment\n*/\nfn x() {}\n");
        assert_eq!(got[1], vec![(0, 15, "comment")]);
        assert_eq!(got[3][0], (0, 2, "keyword"));
    }

    #[test]
    fn offsets_count_characters_so_a_line_with_an_emoji_still_lines_up() {
        let got = classes("a.rs", "let s = \"héllo 🙂\";\n");
        let string = got[0].iter().find(|&&(_, _, c)| c == "string").copied();
        assert_eq!(string, Some((8, 17, "string")), "{:?}", got[0]);
    }

    #[test]
    fn an_unknown_language_or_a_huge_file_has_no_colours() {
        assert!(highlight("notes.zzz", "anything", 1 << 20).is_none());
        assert!(highlight("a.rs", "fn x() {}", 4).is_none());
    }

    #[test]
    fn colouring_stops_where_it_is_told_and_the_lines_above_read_the_same() {
        let text = "/* open\nstill a comment\n*/\nfn x() {}\nlet y = 1;\n";
        let whole = highlight("a.rs", text, 1 << 20).unwrap();
        let part = highlight_until("a.rs", text, 1 << 20, &|n| n >= 4).unwrap();
        assert_eq!(part.len(), 4);
        assert_eq!(part[..], whole[..4], "the same colours, line for line");
        assert!(highlight_until("a.rs", text, 1 << 20, &|_| true).unwrap().is_empty(), "nothing asked for, nothing read");
        assert_eq!(highlight_until("a.rs", text, 1 << 20, &|n| n >= 99).unwrap().len(), 5, "a limit past the end is the whole file");
    }
}
