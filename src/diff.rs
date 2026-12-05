//! Reading a unified diff, and finding the words that changed inside a
//! changed line.
//!
//! git writes the diff; Rift only takes it apart, so moved code, renames and
//! binary files behave exactly as they do in `git diff`.
use crate::syntax::{Class, Span};

#[derive(Debug, Clone)]
pub struct Line {
    /// ' ' unchanged, '-' removed, '+' added, '\\' git's "no newline at end
    /// of file" note.
    pub kind: char,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Hunk {
    pub header: String,
    /// What git puts after the @@: the function or section the hunk is in.
    pub section: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<Line>,
}

/// The hunks of one file's diff. Everything before the first @@ (git's file
/// headers) is dropped: the panel already knows which file it asked about.
///
/// A hunk's lines run to the next @@ or `diff --git`. When they add up to
/// the counts its @@ promised (git's own diffs always do), every one of them
/// is a line of the hunk, so a removed `-- note` (which reads `--- note`)
/// stays a line. When they don't (a patch someone wrote, or a plain diff
/// whose next file starts with `--- a/x` and `+++ b/x`), lines shaped like
/// file headers are taken for headers, as before.
pub fn parse(diff: &str) -> Vec<Hunk> {
    let lines: Vec<&str> = diff.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(mut h) = lines[i].starts_with("@@").then(|| head(lines[i])).flatten() else {
            i += 1;
            continue;
        };
        let start = i + 1;
        let mut end = start;
        while end < lines.len() && !lines[end].starts_with("@@") && !lines[end].starts_with("diff --git ") {
            end += 1;
        }
        let body = &lines[start..end];
        let (o, n) = body.iter().fold((0u32, 0u32), |(o, n), l| match l.chars().next() {
            Some('-') => (o + 1, n),
            Some('+') => (o, n + 1),
            Some(' ') => (o + 1, n + 1),
            _ => (o, n),
        });
        let exact = o == h.old_lines && n == h.new_lines;
        let mut old = h.old_start;
        let mut new = h.new_start;
        for line in body {
            // The text after a diff's last newline is nothing, not a line.
            if line.is_empty() {
                continue;
            }
            if !exact && (line.starts_with("--- ") || line.starts_with("+++ ")) {
                continue;
            }
            let mut chars = line.chars();
            let kind = chars.next().unwrap_or(' ');
            let text = chars.as_str().to_string();
            match kind {
                '-' => {
                    h.lines.push(Line { kind, old: Some(old), new: None, text });
                    old += 1;
                }
                '+' => {
                    h.lines.push(Line { kind, old: None, new: Some(new), text });
                    new += 1;
                }
                ' ' => {
                    h.lines.push(Line { kind, old: Some(old), new: Some(new), text });
                    old += 1;
                    new += 1;
                }
                '\\' => h.lines.push(Line { kind, old: None, new: None, text }),
                _ => {}
            }
        }
        hunks.push(h);
        i = end;
    }
    hunks
}

pub(crate) fn head(line: &str) -> Option<Hunk> {
    let rest = line.strip_prefix("@@")?.trim_start();
    let (ranges, section) = match rest.split_once("@@") {
        Some((a, b)) => (a.trim(), b.trim().to_string()),
        None => (rest.trim(), String::new()),
    };
    let mut parts = ranges.split_whitespace();
    let (old_start, old_lines) = span(parts.next()?.strip_prefix('-')?)?;
    let (new_start, new_lines) = span(parts.next()?.strip_prefix('+')?)?;
    Some(Hunk {
        header: line.to_string(),
        section,
        old_start,
        old_lines,
        new_start,
        new_lines,
        lines: Vec::new(),
    })
}

/// "12,3" or "12". A range of 0 lines starts *after* the line it names, which
/// is how git writes a pure insertion; the first line is then 1, as the
/// numbers Rift shows count from there.
fn span(text: &str) -> Option<(u32, u32)> {
    let (start, count) = match text.split_once(',') {
        Some((a, b)) => (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?),
        None => (text.parse::<u32>().ok()?, 1),
    };
    Some((if count == 0 { start + 1 } else { start }, count))
}

// ---------------------------------------------------------------- side by side

/// A hunk's LINES as Rift's side by side shows them, row by row, each row
/// (old, new) the lines' places in LINES (KIND says what each line is: ' ',
/// '-', '+' or '\\'). An unchanged line is beside itself. Inside a change
/// (a run of removed lines and the added lines right after it) the k-th
/// removed line is beside the k-th added one, and a longer run's lines past
/// the last pair are beside nothing (None). An unchanged line ends a change,
/// and so does a removed line after added ones. git's "\ No newline at end
/// of file" is a mark on the line above it, not a line between the runs: it
/// ends nothing and has no row of its own.
///
/// The word marks pair lines this way (`pairs`), and so do line picks
/// inside a change (review.rs), so a pair is the same pair everywhere.
pub fn side_by_side<T>(lines: &[T], kind: impl Fn(&T) -> char) -> Vec<(Option<usize>, Option<usize>)> {
    let mut rows = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        match kind(&lines[i]) {
            '-' | '+' => {}
            ' ' => {
                rows.push((Some(i), Some(i)));
                i += 1;
                continue;
            }
            _ => {
                i += 1;
                continue;
            }
        }
        let mut removed = Vec::new();
        while i < lines.len() && matches!(kind(&lines[i]), '-' | '\\') {
            if kind(&lines[i]) == '-' {
                removed.push(i);
            }
            i += 1;
        }
        let mut added = Vec::new();
        while i < lines.len() && matches!(kind(&lines[i]), '+' | '\\') {
            if kind(&lines[i]) == '+' {
                added.push(i);
            }
            i += 1;
        }
        for k in 0..removed.len().max(added.len()) {
            rows.push((removed.get(k).copied(), added.get(k).copied()));
        }
    }
    rows
}

// ---------------------------------------------------------------- words

/// Which removed line goes with which added line, inside one hunk: the pairs
/// side by side shows (`side_by_side`), even when git's no-newline note sits
/// between a change's removed and added lines. Pairs are what the word-level
/// marks are worked out from.
pub fn pairs(h: &Hunk) -> Vec<(usize, usize)> {
    side_by_side(&h.lines, |l| l.kind)
        .into_iter()
        .filter_map(|row| match row {
            (Some(a), Some(b)) if a != b => Some((a, b)),
            _ => None,
        })
        .collect()
}

/// Words are runs of letters, digits and underscores; everything else is one
/// character of its own, and a run of spaces is one word, so an indent
/// change shows as one mark instead of many.
fn words(text: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        let word = c.is_alphanumeric() || c == '_';
        let space = c == ' ' || c == '\t';
        let mut j = i + 1;
        if word {
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
        } else if space {
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
        }
        out.push((i, j));
        i = j;
    }
    out
}

/// The characters that differ between two lines, as ranges in each. None when
/// the lines have too little in common to pair up (then the whole line reads
/// as changed, which is the truth) or when they are too long to compare
/// word by word.
pub fn changed_words(a: &str, b: &str) -> Option<(Vec<(usize, usize)>, Vec<(usize, usize)>)> {
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (aw, bw) = (words(a), words(b));
    if aw.is_empty() || bw.is_empty() || aw.len() * bw.len() > 250_000 {
        return None;
    }
    let piece = |c: &Vec<char>, r: (usize, usize)| c[r.0..r.1].iter().collect::<String>();
    let at: Vec<String> = aw.iter().map(|&r| piece(&ac, r)).collect();
    let bt: Vec<String> = bw.iter().map(|&r| piece(&bc, r)).collect();
    // The longest run of words both lines share, in order.
    let (n, m) = (at.len(), bt.len());
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    let w = m + 1;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * w + j] = if at[i] == bt[j] {
                table[(i + 1) * w + j + 1] + 1
            } else {
                table[(i + 1) * w + j].max(table[i * w + j + 1])
            };
        }
    }
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut shared_words = 0usize;
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if at[i] == bt[j] {
            if !at[i].trim().is_empty() {
                shared_words += 1;
            }
            i += 1;
            j += 1;
        } else if table[(i + 1) * w + j] >= table[i * w + j + 1] {
            left.push(aw[i]);
            i += 1;
        } else {
            right.push(bw[j]);
            j += 1;
        }
    }
    while i < n {
        left.push(aw[i]);
        i += 1;
    }
    while j < m {
        right.push(bw[j]);
        j += 1;
    }
    // Two lines that share almost nothing aren't a changed line, they're a
    // different line: marking words in them would be noise. Spaces don't
    // count as something shared, or every pair of lines would look related.
    let meaningful = at
        .iter()
        .filter(|t| !t.trim().is_empty())
        .count()
        .max(bt.iter().filter(|t| !t.trim().is_empty()).count());
    if meaningful > 0 && (shared_words as f64) / (meaningful as f64) < 0.25 {
        return None;
    }
    Some((join(left), join(right)))
}

/// Ranges that touch become one.
fn join(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(last) if last.1 >= r.0 => last.1 = last.1.max(r.1),
            _ => out.push(r),
        }
    }
    out
}

// ---------------------------------------------------------------- parts

/// One piece of a line as the panel draws it: the text, what it is, and
/// whether it is part of what changed on that line.
#[derive(Debug, Clone)]
pub struct Part {
    pub text: String,
    pub class: Option<&'static str>,
    pub word: bool,
}

/// A line cut into pieces at every border its colors and its changed words
/// put there, so the panel only has to draw them in order.
pub fn parts(text: &str, spans: &[Span], words: &[(usize, usize)]) -> Vec<Part> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut cuts: Vec<usize> = vec![0, chars.len()];
    for &(a, b, _) in spans {
        cuts.push(a.min(chars.len()));
        cuts.push(b.min(chars.len()));
    }
    for &(a, b) in words {
        cuts.push(a.min(chars.len()));
        cuts.push(b.min(chars.len()));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let class_at = |i: usize| spans.iter().find(|&&(a, b, _)| i >= a && i < b).map(|&(_, _, c): &Span| c);
    let word_at = |i: usize| words.iter().any(|&(a, b)| i >= a && i < b);
    let mut out: Vec<Part> = Vec::new();
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        let class: Option<Class> = class_at(a);
        let word = word_at(a);
        let name = class.map(Class::as_str);
        // Pieces that look the same join up again, so a line is a handful of
        // parts rather than one per character.
        if let Some(last) = out.last_mut() {
            if last.class == name && last.word == word {
                last.text.extend(chars[a..b].iter());
                continue;
            }
        }
        out.push(Part { text: chars[a..b].iter().collect(), class: name, word });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // A real diff, line by line (a \ at the end of a Rust string eats the
    // next line's indent, and a diff's leading spaces are its meaning).
    const SAMPLE: &str = concat!(
        "diff --git a/a.rs b/a.rs\n",
        "index 111..222 100644\n",
        "--- a/a.rs\n",
        "+++ b/a.rs\n",
        "@@ -1,4 +1,5 @@ fn main\n",
        " fn main() {\n",
        "-    let x = 1;\n",
        "+    let x = 2;\n",
        "+    // added\n",
        "     println!();\n",
        " }\n",
    );

    #[test]
    fn reads_a_hunk_and_numbers_its_lines() {
        let hunks = parse(SAMPLE);
        assert_eq!(hunks.len(), 1);
        let h = &hunks[0];
        assert_eq!((h.old_start, h.old_lines, h.new_start, h.new_lines), (1, 4, 1, 5));
        assert_eq!(h.section, "fn main");
        let got: Vec<(char, Option<u32>, Option<u32>, &str)> =
            h.lines.iter().map(|l| (l.kind, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (' ', Some(1), Some(1), "fn main() {"),
                ('-', Some(2), None, "    let x = 1;"),
                ('+', None, Some(2), "    let x = 2;"),
                ('+', None, Some(3), "    // added"),
                (' ', Some(3), Some(4), "    println!();"),
                (' ', Some(4), Some(5), "}"),
            ]
        );
    }

    #[test]
    fn the_text_after_the_last_newline_is_not_a_line() {
        let hunks = parse("@@ -1,1 +1,1 @@\n-a\n+b\n");
        assert_eq!(hunks[0].lines.len(), 2);
    }

    #[test]
    fn keeps_gits_no_newline_note_and_reads_several_files() {
        let hunks = parse("@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file\ndiff --git a/b b/b\n@@ -1 +1 @@\n-c\n+d\n");
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].lines.iter().filter(|l| l.kind == '\\').count(), 1);
        assert_eq!(hunks[1].lines[0].text, "c");
    }

    #[test]
    fn a_removed_line_that_reads_like_a_header_stays_a_line() {
        // In a .sql file "-- note" is removed and "++ x" added: git writes
        // them "--- note" and "+++ x", and its counts say they belong.
        let h = &parse("@@ -1,2 +1,3 @@\n--- note\n+-- new\n+++ x\n same\n")[0];
        let seen: Vec<(char, Option<u32>, Option<u32>, &str)> =
            h.lines.iter().map(|l| (l.kind, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(seen, vec![('-', Some(1), None, "-- note"), ('+', None, Some(1), "-- new"),
            ('+', None, Some(2), "++ x"), (' ', Some(2), Some(3), "same")]);
        // A plain diff of two files: the second file's headers sit between
        // the hunks, and the counts don't take them in.
        let two = parse("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d\n");
        assert_eq!(two.len(), 2);
        assert_eq!(two[0].lines.len(), 2);
        assert_eq!(two[1].lines[0].text, "c");
    }

    #[test]
    fn a_range_of_no_lines_starts_after_the_line_it_names() {
        assert_eq!(span("12,3"), Some((12, 3)));
        assert_eq!(span("12"), Some((12, 1)));
        assert_eq!(span("0,0"), Some((1, 0)));
        assert_eq!(span("nope"), None);
    }

    #[test]
    fn pairs_removed_lines_with_the_added_ones_after_them() {
        let h = &parse("@@ -1,3 +1,3 @@\n a\n-b\n-c\n+B\n+C\n d\n")[0];
        assert_eq!(pairs(h), vec![(1, 3), (2, 4)]);
        // More added than removed: only the ones that have a partner.
        let h2 = &parse("@@ -1,1 +1,3 @@\n-b\n+B\n+x\n+y\n")[0];
        assert_eq!(pairs(h2), vec![(0, 1)]);
    }

    #[test]
    fn pairs_across_gits_no_newline_note() {
        // The old last line had no newline: git's note sits between the
        // removed run and the added one, and the pairs go on across it.
        let h = &parse("@@ -3,2 +3,3 @@\n-3\n-4\n\\ No newline at end of file\n+30\n+40\n+50\n")[0];
        assert_eq!(h.lines[2].kind, '\\');
        assert_eq!(pairs(h), vec![(0, 3), (1, 4)]);
        assert_eq!(
            side_by_side(&h.lines, |l| l.kind),
            vec![(Some(0), Some(3)), (Some(1), Some(4)), (None, Some(5))],
            "50 is beside nothing, and the note has no row"
        );
        // The new last line has none: the note comes after the added run.
        let after = &parse("@@ -1,2 +1,2 @@\n-a\n-b\n+A\n+B\n\\ No newline at end of file\n")[0];
        assert_eq!(pairs(after), vec![(0, 2), (1, 3)]);
        // Neither has one: a note after each run.
        let both = &parse("@@ -1 +1 @@\n-x = 1\n\\ No newline at end of file\n+x = 2\n\\ No newline at end of file\n")[0];
        assert_eq!(pairs(both), vec![(0, 2)]);
        // With context: the unchanged line ends the change, the note doesn't.
        let ctx = &parse("@@ -1,3 +1,3 @@\n a\n-b\n-c\n\\ No newline at end of file\n+B\n+C\n\\ No newline at end of file\n")[0];
        assert_eq!(pairs(ctx), vec![(1, 4), (2, 5)]);
        assert_eq!(side_by_side(&ctx.lines, |l| l.kind)[0], (Some(0), Some(0)), "an unchanged line is beside itself");
        // A note after an unchanged last line is no row either.
        let last = &parse("@@ -1,2 +1,2 @@\n-a\n+A\n b\n\\ No newline at end of file\n")[0];
        assert_eq!(side_by_side(&last.lines, |l| l.kind), vec![(Some(0), Some(1)), (Some(2), Some(2))]);
    }

    #[test]
    fn an_unchanged_line_or_a_removed_line_after_added_ones_ends_a_change() {
        let rows = |kinds: &str| side_by_side(&kinds.chars().collect::<Vec<_>>(), |c| *c);
        assert_eq!(rows("- +"), vec![(Some(0), None), (Some(1), Some(1)), (None, Some(2))]);
        assert_eq!(rows("-+-+"), vec![(Some(0), Some(1)), (Some(2), Some(3))]);
        assert_eq!(rows("+-"), vec![(None, Some(0)), (Some(1), None)]);
        assert_eq!(rows("---+"), vec![(Some(0), Some(3)), (Some(1), None), (Some(2), None)]);
        assert_eq!(rows(""), vec![]);
        // The note ends nothing, wherever it is: in the middle of a run of
        // added lines too (nothing git writes, but a patch somebody made can).
        assert_eq!(rows("--+\\+"), vec![(Some(0), Some(2)), (Some(1), Some(4))]);
        assert_eq!(rows("-\\-+"), vec![(Some(0), Some(3)), (Some(2), None)]);
    }

    #[test]
    fn marks_the_words_that_changed() {
        let (left, right) = changed_words("    let x = 1;", "    let x = 2;").unwrap();
        assert_eq!(left, vec![(12, 13)]);
        assert_eq!(right, vec![(12, 13)]);
        // Two lines with nothing in common aren't a changed line.
        assert_eq!(changed_words("let x = 1;", "fn other(a, b) {}"), None);
        // An indent change is one mark, not one per space.
        let (_, added) = changed_words("let x = 1;", "    let x = 1;").unwrap();
        assert_eq!(added, vec![(0, 4)]);
    }

    #[test]
    fn a_line_is_cut_into_parts_at_every_border() {
        let spans: Vec<Span> = vec![(0, 3, Class::Keyword), (8, 9, Class::Number)];
        let words = vec![(8, 9)];
        let parts = parts("let x = 1;", &spans, &words);
        let got: Vec<(&str, Option<&str>, bool)> =
            parts.iter().map(|p| (p.text.as_str(), p.class, p.word)).collect();
        assert_eq!(
            got,
            vec![("let", Some("keyword"), false), (" x = ", None, false), ("1", Some("number"), true), (";", None, false)]
        );
    }

    #[test]
    fn parts_of_a_plain_line_are_one_piece() {
        let one = parts("plain text", &[], &[]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].text, "plain text");
        assert!(one[0].class.is_none());
        assert_eq!(parts(" ", &[], &[]).len(), 1);
        assert!(parts("", &[], &[]).is_empty());
    }

    #[test]
    fn parts_count_characters_not_bytes() {
        // The spans and words a diff carries are character offsets, so a line
        // with an emoji or an accent still cuts where it should.
        let spans: Vec<Span> = vec![(0, 2, Class::Str)];
        let parts = parts("héllo", &spans, &[(4, 5)]);
        let got: Vec<(&str, Option<&str>, bool)> =
            parts.iter().map(|p| (p.text.as_str(), p.class, p.word)).collect();
        assert_eq!(got, vec![("hé", Some("string"), false), ("ll", None, false), ("o", None, true)]);
    }
}
