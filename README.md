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
rift stage --root DIR --path FILE        reviewed: stage it (--lines +N,-N for some lines,
                                         --unstage to take the review back)
rift discard --root DIR --path FILE      throw away what isn't reviewed (--lines too)
rift undo --root DIR --undo FILE         put back what a stage or a discard did (answers with a redo)
rift grep --root DIR --find TEXT         the lines the changes add that have TEXT (--all: every line shown)
rift show --root DIR --path FILE         a file as it is now (--lines A-B: around those)
rift places --root DIR --text FILE       the file:line places some text names
rift version
```

| Option | What it does |
|---|---|
| `--source diff` | everything not committed yet, staged or not (the default) |
| `--source todo` | what's left to review: what isn't staged |
| `--source staged` | what's reviewed: the last commit against the index |
| `--source show --rev REV` | one commit's own change (a merge's against its first parent) |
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
changed, `D` deleted, `R` renamed, `U` conflict), how many lines it adds
and removes, and how much of it is reviewed (below).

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
one replaces, so only what really changed is lit. Inside a change the lines
pair up as side by side shows them (the first removed line with the first
added one, and so on), even when git's "\ No newline at end of file" note
sits between them.

Colours come from each version of the file as a whole, not from the diff's own
lines, because a quote or a comment that opened higher up decides what the
lines under it are.

## Reviewed is staged

What you've reviewed is what's staged in git's index. `rift stage` stages a
file, or some of its lines (`--lines +12,-10:11`: added line 12, removed lines
10 and 11), and `--unstage` takes the review back; lazygit, `git add -p` or
anything else that stages counts too, so nothing of Rift's own is kept.
`--source todo` shows what's left to review (`git diff`), `--source staged`
what's reviewed (`git diff --cached`; `m` there takes a review back);
`--source diff` shows everything not committed (`git diff HEAD`), and there
every changed line says whether it's `reviewed`, every file how many of its
`changed` lines are.

`rift discard` throws away what isn't reviewed yet: a file's unstaged changes
(a file nobody added goes), or some of its lines. Staged lines are never
touched. A line thrown away comes back with the line ending of the file's
lines around it, so a CR LF file that git converts (`core.autocrlf`, an
`eol` attribute) keeps its CR LF, while a file git doesn't convert gets the
index's own bytes back, a mix of endings included. Both answer with an
`undo` file; `rift undo` puts back exactly what was there, once, and refuses
when the file or its index entry changed since; it answers with a `redo`,
the same kind of file, so the undo itself can be undone.

## Searching what the changes add

`rift grep --find TEXT` looks through the lines the changes add (in the view
`--source` names, new files included) and answers with places, each with its
line as the note. Smart case, as ripgrep's: a capital letter in TEXT makes it
match case.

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
`no_commit`, `bad_args`, `git_failed`, `no_git`, `old_git`, `conflict`,
`changed`), a sentence, and often a line of help. In a
terminal it is drawn the way rustc and nushell draw theirs; anywhere else it
comes back as JSON, so the panel can show it without reading prose.

## Your git

rift needs git 2.17 or newer: Ubuntu 18.04's, 20.04's (2.25) and Debian 11's
(2.30) gits all do, and rift answers on each exactly as on the newest. Where
an older git lacks an option rift uses, rift gets the same answer without it
(`rev-parse --path-format`, 2.31; a file added with `git add -N` read as not
in the index yet, 2.19; and a few more, each listed in
[docs/protocol.md](docs/protocol.md#which-git)). An older git is refused
with `old_git`, saying both versions ("rift needs git 2.17 or newer; this
machine has git 2.11.4"), before anything is written. Only a git older than
2.31 is asked its version (`git --version`, once a run): a newer one shows
it knows `rev-parse --path-format` in its first answer, so on the gits most
machines have the check costs no git run at all.

rift runs your own git, so your hooks, filters, line endings and worktrees
count as they always do. A few settings would change what git writes where
rift reads it, and on rift's own calls those are set back to git's defaults:
`diff.interHunkContext` (nearby changes stay hunks of their own),
`diff.renames` and `status.renames`, `diff.ignoreSubmodules` (an `ignore` in
`.gitmodules` still counts) and `diff.submodule`, `diff.suppressBlankEmpty`,
`core.quotePath`, `log.showSignature`, `log.showRoot`,
`i18n.logOutputEncoding`, and for `rift apply` `apply.whitespace` and
`apply.ignoreWhitespace`, so a change lands exactly as `rift patch` showed it.
git's messages come in English, and `GIT_DIFF_OPTS`, `GIT_LITERAL_PATHSPECS`
and `GIT_ICASE_PATHSPECS` are left out of its environment. So are the
variables that choose a repository, a work tree, an index or objects
(`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` and the
rest `git rev-parse --local-env-vars` lists, which a git hook has set for its
own repository): rift always works on the folder it was given. The config
given with `git -c` stays, as git keeps it for a command it runs in another
repository. Left as you set them: the diff algorithm, which files are
binary, rename limits and the length of a short id.

## Speed

Every git command an answer needs that doesn't depend on another's runs at
the same time (one `rev-parse` and one `status` say where the repository is
and what changed, and the diffs start alongside them), nothing is asked of
git twice in one run, and a file is coloured while git answers, only as far
as the diff reaches. On macOS the git behind Apple's `/usr/bin/git` stub is
run directly, since the stub costs about 15 ms a call. `RIFT_TIME=1` writes
each step's time to stderr. On a small repository a scan or a diff takes
about 30 ms.

## Tests

```
cargo test             the parsing, the words, the colours, the messages, and patches made and applied in a temp folder
python3 tests/e2e.py   the real binary on real repositories in a temp folder
python3 tests/bench.py --bin old=PATH --bin new=PATH    how long each read command takes, per repository
python3 tests/compare.py --old PATH --new PATH          two builds over the same repositories, every answer byte for byte
tests/oldgit.sh        builds older gits (2.11 to 2.45) for e2e.py: RIFT_OLD_GITS=... python3 tests/e2e.py
python3 tests/compare.py --old B --new B --old-git GIT  one build B on an older git and on this one
```

The end-to-end tests make repositories with git, change files, run `rift` and
check the answers against what git says: every kind of change, a repository
with no commit, a detached head, names with spaces, quotes and accents, CRLF
files, a file with no newline at the end, a 400-file change, staging and
throwing away some lines or whole files (and undoing it), CR LF files git
converts, merges (a clean one, one with a conflict resolved, an octopus),
messages read and applied (and put back), several places in one message, a
plain diff of two files and one whose counts were written by hand, code that
moved or changed under you, every way it can refuse, a repository whose
config (and git's environment) sets every git setting rift pins, answering
exactly as one with none, the variables a git hook has, pointing at
another repository, and older gits: each one rift supports (RIFT_OLD_GITS,
or a stand-in that answers as they do) gives every answer and change this
git gives, on repositories it made itself, one too old is refused before
anything is written, and only a git older than 2.31 is asked its version.

## Before this

The first rift was a bash script around [fzf](https://github.com/junegunn/fzf)
and [delta](https://github.com/dandavison/delta). It is in this repository's
history, up to `docs: Describe RAM's rift level`, and the thinking behind it is
in `DESIGN.md` and `features.md`.

## License

MIT.
