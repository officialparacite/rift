# rift

Rift shows what changed in your code, next to the agent you're changing it
with. You point at lines, send them to the agent's chat, and take its answer
back as a change you keep or throw away.

It has two halves:

- **this program**, which reads repositories and writes JSON;
- **the panel**, which lives in the side column of the RAM layout for
  [Herdr](https://herdr.dev) (`mods/ram/rift.js` in
  [herdr-ram](https://github.com/officialparacite/herdr-ram)) and does the
  drawing, the keys and the mouse.

Everything hard happens here, so it can be tested without a window, and the
panel stays a panel.

## Using it

```
rift scan --root DIR [--root DIR...]     what changed, per folder
rift diff --root DIR --path FILE         one file's diff, coloured
rift seen --root DIR [--path FILE...]    you reviewed these: since you last looked starts here
rift why --root DIR --path FILE --line T which prompt made Kiro write that line
rift grep --root DIR --find todo         a saved search over the lines the changes add
rift show --root DIR --path FILE         a file as it is now (--lines A-B: around those)
rift places --root DIR --text FILE       the file:line places some text names
rift version
```

| Option | What it does |
|---|---|
| `--source worktree` | everything since the last commit, staged or not (the default) |
| `--source seen` | since you last looked: what changed after you marked it reviewed (`rift seen`) |
| `--source commit --rev REV` | one commit's own change |
| `--context N` | lines of unchanged code around each change (3) |
| `--no-syntax` | skip the colours |
| `--no-words` | skip the marks on the words that changed |
| `--json` | JSON even in a terminal |

A folder that isn't a git repository is not a mistake: it comes back with no
repository and no files, because changes get into such a folder through Rift
itself (`rift apply` works there too, with `git apply` acting as `patch`).

## What it answers

`scan` gives one entry per folder, in the order given: the folder as given
(`given`) and its real path (`root`), the repository (name, branch, what's
to push and pull), then every changed file with its letter (`A` added, `M`
changed, `D` deleted, `R` renamed, `U` conflict) and how many lines it adds
and removes.

`diff` gives one file's hunks. Each line says whether it is context, removed
or added, its number in the old and the new file, its text, and that text cut
into **parts**:

```json
{ "kind": "+", "old": null, "new": 2, "text": "    let x = 2;",
  "parts": [ { "text": "    ", "class": null, "word": false },
             { "text": "let", "class": "keyword", "word": false },
             { "text": " x = ", "class": null, "word": false },
             { "text": "2", "class": "number", "word": true } ] }
```

`class` is what the piece *is* (`keyword`, `string`, `comment`, `function`,
`type`, `number`, `constant`), never a colour: the panel paints it in the
layout's own theme. `word` marks the pieces that differ from the line this
one replaces, so only what really changed is lit.

Colours come from each version of the file as a whole, not from the diff's own
lines, because a quote or a comment that opened higher up decides what the
lines under it are.

## Since you last looked

`rift seen` records the files as they are now as reviewed: all of a
repository, or each `--path`. `--source seen` then shows only what changed
after that, so an agent's second round of edits doesn't hide in its first.
Each review is a round: `rift seen --list` lists them (the last first), and
`--source seen --back N` compares with the one N rounds before the last (a
repository with fewer rounds, with its first; `scan` says how far back each
went as `back`).
The record is one git tree in a ref of the worktree's own
(`refs/worktree/rift/seen`): it moves only when you say so, `git log --all`
doesn't list it, `git gc` keeps it, and the index and the files are never
touched. `--set TREE` puts an earlier record back (what `rift seen` answered
as `before`), `--clear` forgets it. New files over 8 MB aren't compared (git
would keep a copy of each); since the last commit still lists them.

## Why did the agent write this?

`rift why --root DIR --path FILE --line TEXT` finds the edit that wrote that
line in Kiro's session logs (`~/.kiro/sessions`, or `--sessions DIR`): the
newest `str_replace`, `fs_write` or `fs_append` on that file whose new text
has the line, the prompt it was answering, and what Kiro said after. The
logs' format isn't documented and may change, so anything that can't be read
is skipped, and finding nothing is `found: false`, not an error. Only the
logs are read.

## Saved searches

`rift grep --find NAME` looks through the lines the changes add (in the view
`--source` names) for what agents tend to leave behind, and answers with
places: `todo` (TODO, FIXME, XXX), `print` (debug prints), `panic` (unwrap,
expect, panics), `skip` (skipped tests, or tests run alone) and `lint` (lints
turned off). They are plain strings, not patterns, so what matches is exactly
what's listed. `--line TEXT` looks for any text instead.

## Messages, and making changes

What leaves the panel and comes back is a small JSON message, written up in
[docs/protocol.md](docs/protocol.md). Nothing depends on an agent knowing it:
an agent learns the shape from the message it was handed, and a plain diff you
paste is taken as yours.

```
rift check   --message m.json              is this a message, and what does it say?
rift patch   --root DIR --message m.json   what it would change, nothing changed yet
rift apply   --root DIR --message m.json   make the change (all of it or none)
rift apply   --root DIR --patch u.diff --reverse    put it back
rift propose --root DIR --patch d.diff --from Kiro  a diff as a message
```

Changes are made with `git apply`, so a run is all or nothing, code that moved
is still found, and code that changed under you is refused instead of mangled.
`--only PATH` keeps one file of a change and `--only PATH@2` one single
change inside it. The patch that was applied is kept in `$TMPDIR/rift-undo/`:
run backwards, it is the undo.

## When it can't

Every refusal carries a short code (`no_folder`, `not_a_repo`, `no_such_file`,
`bad_args`, `git_failed`, `no_git`), a sentence, and often a line of help. In a
terminal it is drawn the way rustc and nushell draw theirs; anywhere else it
comes back as JSON, so the panel can show it without reading prose.

## Tests

```
cargo test             the parsing, the words, the colours, the messages (no git, no files)
python3 tests/e2e.py   the real binary on real repositories in a temp folder
```

The end-to-end tests make repositories with git, change files, run `rift` and
check the answers against what git says: every kind of change, a repository
with no commit, a detached head, names with spaces, quotes and accents, CRLF
files, a file with no newline at the end, a 400-file change, messages read and
applied (and put back), code that moved or changed under you, and every way it
can refuse.

## Before this

The first rift was a bash script around [fzf](https://github.com/junegunn/fzf)
and [delta](https://github.com/dandavison/delta). It is in this repository's
history, up to `docs: Describe RAM's rift level`, and the thinking behind it is
in `DESIGN.md` and `features.md`.

## License

MIT.
