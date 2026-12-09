# Rift's messages

What leaves the panel and what comes back is JSON with a version on it, so
neither side has to guess. `rift check` is the judge: if it reads a message,
Rift will.

**Nothing depends on an agent knowing this.** An agent learns the shape from
the message it was handed, and a plain diff you paste is taken as yours. The
format is for the panel, for `rift propose`, and for a tool that wants to hand
Rift a change on purpose.

Every message starts with `"rift": 1`, the version (a message from a newer
Rift is refused by name, not misread), and carries either `places` (some
lines of a file) or a `diff` (a change). That is how Rift tells them apart:
there is no other field saying which.

## Places: some lines of a file

What a drag out of Rift carries: one place for each run of lines picked. The
empty slots are where an answer goes, so an agent can see what to fill in
without being told.

```json
{ "rift": 1,
  "places": [
    { "file": "src/parse.rs",
      "lines": [10, 12],
      "code": "    let x = 1;\n    let y = 2;\n    done(x, y)",
      "reviewed": false,
      "replace_with": null,
      "note": null,
      "detail": [
        { "kind": "removed", "old": 10, "new": null, "text": "    let x = 0;", "reviewed": true },
        { "kind": "added",   "old": null, "new": 10, "text": "    let x = 1;", "reviewed": true },
        { "kind": "same",    "old": 11, "new": 11, "text": "    let y = 2;", "reviewed": null },
        { "kind": "same",    "old": 12, "new": 12, "text": "    done(x, y)", "reviewed": null }
      ] }
  ] }
```

| Field | What it is |
|---|---|
| `file` | the path inside the folder being reviewed (from the repository's top, as git writes it, when the folder is in one); never absolute, never with `..` in it |
| `lines` | `[first, last]`, counting from 1, both included |
| `code` | those lines, as they were when the message was made |
| `reviewed` | whether you've reviewed those lines' change (it's staged in git): `true` when every changed line in them is; Rift writes it, and reading a message back ignores it |
| `replace_with` | the code to put there instead, or `null` to ask nothing |
| `note` | a line about those lines, or `null` |
| `detail` | each line one by one, as the diff showed them (below), or left out |

`detail`, when a place carries it, lists every line of the place in the
diff's order, the removed ones too: `kind` is `added`, `removed` or `same`,
`old` the line's number on the side compared from (the last commit for
`diff`, the commit's first parent for `show`, the index for `todo`), `new`
its number in the side compared to (the file; the index for `staged`),
`text` the line, and `reviewed` as a line of `rift diff` has it. A removed
line has `new: null`, an added one `old: null`. The lines that aren't
removed are exactly the place's `lines`, in order, by their `new` numbers:
`rift check` refuses a detail that doesn't fit, and says what doesn't.

A place's **text** is what it was made from: the detail's lines that aren't
removed, joined with newlines, when there is a detail; else `code`.

Answering means saying what to put there instead, one of two ways (and
`note`, if there's something to say):

- `replace_with` filled in: that is the answer, as before.
- `code` edited in place, in a message with a `detail`: when `code` differs
  from the place's text, the edited code is the answer. (Without a detail
  nothing says what the lines were, so an edited `code` is only the code.)

Then the message is a change:

- If the file still has the place's text where `lines` says, the change goes
  there.
- If that text moved, Rift finds it by its lines and changes it where it is now.
- If it changed under you, the change is **refused**, not put somewhere
  wrong. The message has to be made again from the file as it is.
- If it is now in the file more than once, it is refused too, and asks
  for a few more lines around it.

An empty `replace_with` ("") takes those lines out, and so does `code` edited
down to "" in a message with a detail. The code is written the way the file
writes its lines: with `\r\n` in a file that has them, and with no newline
after the file's last line when it had none.

The three ways, on the place above (lines 10-12, whose text is the three
lines the detail keeps):

```json
{ "replace_with": "    let x = 1;\n    let y = 2;\n    done(y, x)" }
{ "code": "    let x = 1;\n    let y = 2;\n    done(y, x)", "replace_with": null, "detail": [ … ] }
{ "code": "    let x = 1;\n    let y = 2;\n    done(x, y)", "replace_with": null, "note": "swap them?" }
```

The first two make the same change; the third points at the lines with a
note and changes nothing.

Several places can be answered in one message, in one file or in many; they
are one change, all of it or none. Two answered places that share a line are
refused (there is no telling which answer wins): send those lines as one
place.

A place with `replace_with` still `null` changes nothing: it points at those
lines, and its `note` (if any) says something about them. That is how an
agent leaves a review: the same message back, with notes filled in. Pasted
into Rift, a message that only points opens its places, each where its code
is now, with its note beside it. A message can mix the two: the answered
places are the change, and the others' notes come with it.

## A diff somebody made

What a drag of a changed file out of Rift carries, what `rift propose`
writes, and what a tool hands Rift directly.

```json
{ "rift": 1,
  "from": "Kiro",
  "root": "/Users/x/api",
  "note": "fix the parser",
  "base": "9f1c0ab…",
  "diff": "--- a/src/parse.rs\n+++ b/src/parse.rs\n@@ -10,3 +10,3 @@\n-…\n+…\n" }
```

| Field | What it is |
|---|---|
| `from` | who the change is from, in words a person reads |
| `root` | the folder it is against |
| `note` | what it is for, or `null` |
| `base` | the commit it was made against, or `null` |
| `diff` | a unified diff, as git writes one; it may touch several files |

`from` is the one thing a message carries that a bare diff can't, which is why
`rift propose` asks for it.

## Making and using them

```sh
rift check   --message m.json                  # is this a message, and what does it say?
rift patch   --root DIR --message m.json       # what it would change, nothing changed yet
rift apply   --root DIR --message m.json       # make the change (all of it or none)
rift apply   --root DIR --patch undo.diff --reverse    # put it back
rift propose --root DIR --patch d.diff --from Kiro --note "why"
rift show    --root DIR --path FILE --lines 10-12   # a file as it is now, drawn like a diff
rift places  --root DIR --text reply.txt           # the file:line places some text names
```

`--root` can be any folder. Inside a repository, paths are read from its top
(git and `rift scan` write them that way); in a folder that isn't one, from
the folder itself, and a change lands there too: `git apply` works outside a
repository, like `patch`.

`rift patch` answers with the change taken apart the same way `rift diff`
takes one apart, so the panel can show it before anybody says yes, plus
`lands`: whether git would accept it, and `why` when it wouldn't. It also
hands back what the message said about itself (`from`, `note`, `base`, and
`notes`, one entry per place that carries a remark), so the panel can show
who a change is from and what it is for above the diff. A bare patch has
none of those, and says so with nulls. For a message with places it also lists
`places`: each one's `lines` as the message has them, `at` (where its code is
now, or `null`), and `state`: `here`, `moved` (found by its text), `changed`
(not there any more), `twice` (no telling which), or `missing` (no such
file). A message that only points answers with no `files` and its places.

`rift apply` is `git apply` underneath, so a run is all or nothing. It keeps
the patch it applied under `$TMPDIR/rift-undo/` and names the file in `undo`:
applied backwards (`--reverse`), that patch puts everything back exactly, and
applied forwards again it redoes the change (a file's `\r\n` and a missing
last newline survive both ways). They live in /tmp on purpose, so a restart
is allowed to forget them.

`--only PATH` leaves the other files of a patch out, and `--only PATH@2`
leaves everything but that file's second change out (the changes of a file are
numbered from 1, in the order `rift patch` lists them). Repeat it to keep
several. A name that isn't in the patch is refused, so a typo can't quietly
apply nothing. `--check` changes nothing and only says whether it would land.

## When Rift says no

Every refusal carries a code (`bad_message`, `apply_failed`, `not_a_repo`,
`no_such_file`, `no_commit`, `no_folder`, `bad_args`, `conflict`, `changed`,
`no_git`, `old_git`), a
sentence and usually a line of help. In a
terminal it is drawn the way rustc and nushell draw theirs, with the place in
the message underlined; anywhere else it comes back as JSON:

```json
{ "rift": 1, "kind": "error", "code": "bad_message",
  "message": "this message has no \"places\" and no \"diff\"",
  "help": "\"places\" (some lines of a file) or \"diff\" (a change), not both", "at": null }
```

(Rift's own answers, like this one, say what they are with `kind`: only the
messages that travel between you, an agent and Rift go without it.)

`no_folder` is a folder that isn't there, or isn't a folder: the `--root`
given, or one git was to run in that has gone since (the repository's top,
moved or deleted while Rift read it), named in the message ("no such
folder: /x/api"). `no_git` is only ever git itself that can't be found. A
folder's name may end in a space (or a tab): Rift reads each line git
writes about where the repository is whole, up to its newline, so such a
repository reads as any other. A worktree whose repository was deleted (its
`.git` file names a git folder that isn't there) is a folder in no
repository, as any other is, whatever git's words for it ("gitfile does not
point to a valid repository" from git 2.56 on, "not a git repository"
before): no refusal.

`old_git` is the whole run's refusal: the git Rift runs is older than 2.17,
the oldest it works with (below, "Which git"), so every command that reads
a repository, or would have git write, answers it, `rift scan` once for all
its folders rather than on each. Its message says both versions, its help
which git that is:

```json
{ "rift": 1, "kind": "error", "code": "old_git",
  "message": "rift needs git 2.17 or newer; this machine has git 2.11.4",
  "help": "/usr/bin/git is git 2.11.4: install git 2.17 or newer, or put a newer git ahead of it on PATH",
  "at": null }
```

Nothing is changed before it. Rift learns enough of git's version from its
first answer, where the folder's repository is: a git that knows `rev-parse
--path-format` (2.31 and newer) is new enough and is never asked, so it
costs nothing; any other is asked `git --version`, once per run, before
Rift uses anything it said about a repository or lets it write. A folder
that isn't in a repository has nothing of git's to use (`rift show` and
`rift places` read its files themselves), so there the refusal comes only
where git would write (`rift apply`), or where git fails before it can say
there's no repository (before 2.15 it doesn't know `--no-optional-locks`).
What runs no git (`rift check`, `rift version`, `--help`) still answers.

## Which git

Rift works with git 2.17 and newer (Ubuntu 18.04's 2.17.1, Ubuntu 20.04's
2.25.1, Debian 11's 2.30.2 and every git since), and answers the same on
all of them, byte for byte: where an older git would answer one of Rift's
reads otherwise, Rift asks it the way that gets the newest git's answer.

| Before | that git | so Rift |
|---|---|---|
| 2.31 | doesn't know `rev-parse --path-format=absolute`, and prints it back as a line | also asks for the repository's common dir as git writes it (from where git ran), and makes that absolute itself as git does: links followed, every other part spelled as git spells it |
| 2.25 | prints nothing for `rev-parse --show-toplevel` where there is no work tree (a `.git` folder, a bare repository) | says what 2.25 and newer say: "this operation must be run in a work tree" |
| 2.19 | puts a file added with `git add -N` in the index as an empty one: staged, and changed from empty since | asks the diffs that compare the index for `--ita-invisible-in-index` (not in the index yet, and new against it), which 2.19 and newer do by themselves; never a diff from the last commit to the files, where those gits would leave the file out |
| 2.36 | reads `core.fsmonitor` (from 2.16) as the path of a hook program, so `false` there names a program, which it runs on every read | turns it off with an empty value, which every git reads as none |
| 2.40 | counts `GIT_INTERNAL_SUPER_PREFIX` among a repository's own variables, and refuses most commands with it set | leaves it out of git's environment, as it does the others |
| 2.45 | writes a commit's time in UTC with `+00:00` | writes `Z`, as 2.45 and newer do |

Two things stay in each git's own words: why it refuses a patch (the message
of `rift apply`'s `apply_failed` and of `rift patch`'s `why`: before 2.35
"unrecognized input" for text with no patch in it), and why a folder with no
work tree (a `.git` folder, a bare repository) is refused: "this operation
must be run in a work tree", or from 2.38, where Rift tells git not to look
for a bare repository it wasn't pointed at (`safe.bareRepository`), "cannot
use bare repository" (2.38 to 2.43 say that of a `.git` folder too). Before
2.38 git still finds such a bare repository inside a folder, and Rift
refuses it the same way.

Below 2.17 Rift refuses (`old_git`). `--no-optional-locks` (2.15) keeps
every read from rewriting the index, and nothing an older git knows does
the same; and 2.15, and 2.16 before 2.16.3, write a file moved in the work
tree and added with `git add -N` into the status wrongly (only its old
name, as a rename), which no other read puts right.

## Reviewed is staged

What you've reviewed is what's staged in git's index, so lazygit, `git add
-p` or anything else that stages counts too, and nothing of Rift's own is
kept. Four views:

| `--source` | What it compares | Like |
|---|---|---|
| `diff` (the default) | everything not committed yet: the last commit against the files | `git diff HEAD` |
| `todo` | what's left to review: the index against the files | `git diff` |
| `staged` | what's reviewed: the last commit against the index | `git diff --cached` |
| `show --rev REV` | one commit's own change: against its first parent (for a merge, what it brought into its branch) | `git show --first-parent REV` |

`rift scan` gives each changed file `staged` (some of it is reviewed),
`todo` (some isn't), and, outside a commit, `changed` and `reviewed`: the
lines changed since the last commit and how many of those are staged (in
`staged`, both count the lines changed between the last commit and the
index: all of them are reviewed). `rift diff --source diff` gives each
changed line `reviewed`; in `staged` every changed line is `true`, in `todo`
`false`, in a commit `null`.

Each file also says `index`: the object the index holds for it, as `git
status --porcelain=v2` gives it (its `hI`; git's all-zeros id for a file
staged as deleted), or `null` for an untracked file (the index has no entry
for it), a file in a merge conflict (the index holds its stages instead of
one entry) and a commit's own files. It moves exactly when what's staged of
the file does, so a panel that keeps each file's diff can tell from a scan
alone which ones to read again after something else staged (lazygit, `git
add -p`): two scans whose files say the same `index` (and the same counts)
have the same staged content, even when git rewrote its index file in
between (a `git status` refreshing it does, every few seconds in lazygit).
`rift diff` says it in its `file` too.

For `show`, the root's `commit` says `id`, `short`, `subject`, `author`,
`when`, `parent` (its first parent's id, `null` for a repository's first
commit, so a panel knows when it has reached the end) and `parents` (how
many parents it has: 0 for a repository's first commit, 1 for most, 2 or
more for a merge). A merge is read against its first parent, as review
tools show one: its files and hunks are what changed between its first
parent and it (what the merge brought into the branch, and anything changed
while resolving it), and `rift grep` reads it the same way. (git's own
default for a merge is a combined diff, `diff --cc` with `@@@` hunks, which
leaves out the files only one side changed.) A `--rev` that names
no commit is `no_commit`: `HEAD~N` further back than the repository goes
says "no commit that far back" with how many commits it has in its help
("it has 2 commits", counted back along first parents); any other bad rev
says "no such commit: REV".

```sh
rift stage   --root DIR --path FILE [--path FILE...]   # reviewed: stage them whole
rift stage   --root DIR --path FILE --lines +12,-10:11  # some lines: +N added, -N removed
rift stage   --root DIR --path FILE --lines +12 --unstage   # take the review back
rift discard --root DIR --path FILE [--lines ...]      # throw away what isn't reviewed
rift undo    --root DIR --undo FILE                    # put back what one of those did
```

`--lines` numbers lines as the source shows them: an added line by the
file's own number, a removed one by the last commit's (`--source todo`: by
the index's; `--source staged`: an added line by the index's number, a
removed one by the last commit's). Lines already staged are left as they
are, so staging a line twice changes nothing; every line of a file picked
stages (or unstages, or throws away) the whole file. `rift discard` only
ever touches what isn't staged: reviewed lines stay, and from `--source
staged` it is refused outright ("a staged change is reviewed: Rift never
throws it away"); so is `rift stage` there without `--unstage`, since
everything it shows is reviewed already. A file in a merge conflict is
refused (`conflict`): that's git's to settle.

Lines thrown away come back as the file writes its lines. When git converts
a file's line ends (`core.autocrlf`, a `text` or `eol` attribute), its lines
end in CR LF on the disk and in LF in git's diff and index; a line put back
then gets a CR LF when the nearest line of the file that stays (above it, or
below it at the top) has a CR git adds: that line on the disk is git's own
text of it with a CR before its newline. Otherwise a line comes back byte
for byte as the index has it, so a file that mixes its endings on purpose
keeps its mix, and a CR LF file git doesn't convert gets its lines back with
their CR from the index.

Inside a change the lines pair up as side by side shows them: the first
removed line beside the first added one, the second beside the second, and
a longer run's last lines beside nothing. A pair picked whole changes in its
own place: with lines 40 to 42 changed, `--lines -41,+41` stages, unstages
or throws away line 41's change alone, and the lines around it stay as they
are. A half picked alone goes right after the half that stays: an added line
staged on its own goes in under the line it replaces, a removed line brought
back on its own comes back under the line that replaced it, and a line beside
nothing keeps its place after the pairs.

Each answers with `undo`, a file in Rift's own folder; `rift undo` puts back
exactly what was there, once, and refuses (`changed`) when the file or its
index entry moved on since. It answers with `redo`: a snapshot, in the same
format, of what the undo replaced, so `rift undo --undo <redo>` does the
thing again (and answers with its own `redo`, so the two can go back and
forth), with the same refusal when something moved on in between.

`rift grep --root DIR --find TEXT` lists the lines the changes add (in what
the source compares, new files too) that have TEXT, as places: smart case,
so a capital letter in TEXT makes it match case. With `--all` every line the
diffs show matches, added, removed and the unchanged ones git prints around
them (`--context` lines each side, 3 as `rift diff` shows them); each place
then says which `side` it is on (`"+"`, `"-"` or `" "`), and a removed line's
`lines` are its old side's numbers, the others' the file's.

## Places in plain text

An agent's reply often names places the way compilers do. `rift places`
reads them out of any text, so pasting a reply into Rift's list of files
opens what it talks about, with nothing for the agent to learn:

| Written as | Means |
|---|---|
| `src/app.ts:12` | line 12 |
| `src/app.ts:12-20`, `12–20`, `12..20` | lines 12 to 20 |
| `src/app.ts:12:5` | line 12 (the column is dropped) |
| `src/app.ts(12,5)`, `src/app.ts(12)` | line 12, as some compilers write it |
| `at f (src/x.js:12:5)` | line 12, out of a stack trace |
| `File "src/app.py", line 12, in f` | line 12, out of a Python traceback |
| `src/app.ts#L12-L20` | lines 12 to 20, as a link writes it |

A place is kept only when that file is in one of the `--root` folders (a
whole path inside one is fine); a name may have a colon in it
(`odd:name.ts:12`) or spaces (`my file.ts:12`: the words before a name are
tried as part of it, up to three; a Python frame's name is what its quotes
hold). The rest of its line is its note, so `- src/app.ts:12 — off by one`
is line 12 with the note "off by one", and a Python frame's note is "in f":
the marks and brackets around the place are left out, but a bracket the
note itself opens and closes stays, so
`at Object.<anonymous> (src/x.js:12:5)` has the note "at Object.<anonymous>"
and `File "app.py", line 3, in <module>` has "in <module>". Times
(`10:30`), addresses (`localhost:8080`), links (`https://…`), Windows paths
(`C:\x\y.ts:12`) and words before a colon aren't places. The same place
named twice is one; a line past the file's end is kept as written, and
`rift show` says so when it is opened.
