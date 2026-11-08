# rift — design notes and roadmap (draft)

This is my reading of `features.md` and `references.sh`, written back to you so we can check we
agree, ordered as an implementation roadmap. Each phase builds only on earlier ones and ends
with something you can use. Each item says what I think you mean, how it would work on top of
the rg-fzf design, and what I'm unsure about (**Q:**). Items tagged **[idea]** are my additions,
not in `features.md`; accept or drop them individually. The [bullet map](#features-md-bullet-map)
at the end shows where each of your bullets ended up.

## What rift is

An fzf-driven diff reviewer built the same way as rg-fzf / rg-fzf-kiro: a bash entrypoint that
writes helper scripts into a private state dir, runs fzf with `transform` bindings, and keeps mode
and toggles as state files. The list side shows *what changed* (files, or individual hunks); the
preview side shows it rendered by **delta**. On top of that rift adds the hunk/tuicr layer: line
comments meant for an AI agent, persisted so they survive edits, exported as JSON, with a skill
file that teaches the agent to read and answer them, and a local control socket so an agent can
drive the open window.

What makes it worth building next to hunk (9.7k stars, much more polished): it stays inside
your fzf/delta/ripgrep/`$EDITOR` workflow, it is search-first, and it can link changes to the
Kiro conversation through rg-fzf-kiro's index. Keep those three in mind when cutting scope.

## Roadmap at a glance

| Phase | Result when done |
|---|---|
| 0. Foundations | `rift` starts, picks the right mode, tests run |
| 1. Core viewer | Daily-driver diff viewer: file list, delta preview, all view toggles |
| 2. Navigation & search | Jump by hunk, narrow to files, regex over the changes |
| 3. Comments | Comment on changes, comments survive edits, export to the agent — **first release** |
| 4. Agent loop | Agent reads/answers comments and drives the window — via the socket + skill (track A) or ACP (track B, 4.4–4.6) |
| 5. Vibecoding | Review only new agent changes, live reload, accept/reject hunks |
| 6. Kiro integration | Conversation preview, "why did the agent write this?", ask about a hunk |
| 7. Extras | difftastic, commit/log/stash modes, blame, merge conflicts |

difftastic (7.1) is small and independent; it can be pulled forward any time after phase 1.

From phase 4 on there are two ways to connect to the agent, described in
[Agent connection: two tracks](#agent-connection-two-tracks). Phases 0–3 don't depend on either.

---

## Phase 0 — Foundations

### 0.1 Built like rg-fzf
Same skeleton: `STATE=$(mktemp -d)`, generated `search.sh` / `actions.sh`, `--bind
'x:transform:actions.sh …'`, prompt text that reflects toggles (`[S]` staged, `[W]` wrap, …),
`Tab` multi-select, `Enter` / `Alt-Enter` print plain / JSON, `Ctrl-P` toggle preview, `Ctrl-D/U`
scroll preview. NUL-separated fields in list rows so odd filenames are safe.

### 0.2 Helper program and state layout [idea]
rg-fzf is pure bash and rg-fzf-kiro already leans on perl. The comment remap (3.3), JSON export
and socket CLI (4.x) are where bash gets painful. Decide now: keep the fzf shell in bash and put
that core in one small helper (perl/python, or a Go/Rust binary). Also fix where state lives
(see question Q2) before phase 3 writes anything there.

Pick something that can later run as a long-lived background process: ACP mode (4.4) needs the
helper to hold an open JSON-RPC connection to the agent for the whole session and relay between
it and fzf. That rules out perl-as-glue and favours Go, Rust or Python.

### 0.3 Input modes, including plain diff of two files
| Situation | Mode |
|---|---|
| Inside a git repo, no file args | git diff mode (working tree changes) |
| Two file args, or not a git repo | plain diff mode (`delta a b`, or `git diff --no-index`) |
| One file arg | single-file annotate mode (3.5) |
| `--git` / `--no-git` | force a mode |

In a repo with two file args, plain mode wins unless `--git` is passed.
**Q:** Should two *directories* be supported (list = files that differ)? It falls out almost
free from `git diff --no-index`.

### 0.4 Accept delta's arguments
Anything rift doesn't recognise goes to delta. To avoid clashes with git/rift flags I'd use an
explicit separator: `rift [rift opts] [paths] -- [delta opts]`, and also read delta's own
`[delta]` section in `~/.gitconfig` so existing themes just work.

### 0.5 Test harness [idea]
Like rg-fzf-kiro: build a throwaway repo, drive rift in a pty, fake `$EDITOR`, and later a fake
agent calling the CLI. Start it now so every later phase lands with tests.

---

## Phase 1 — Core viewer

### 1.1 Keybind: list of changed files
The default list: one row per changed file, with status and size of change, e.g.
`M  src/app.ts  +12 -3`. Preview = delta of that whole file.

### 1.2 Preview is delta
The preview command is `git diff --color=always -- {file} | delta -w $FZF_PREVIEW_COLUMNS …`, as
in `references.sh`. All view toggles become delta flags assembled from state files, so a toggle is
just "flip a file, `refresh-preview`".

### 1.3 Staged changes and untracked files
Toggle between unstaged (`git diff`), staged (`git diff --cached`) and both (`git diff HEAD`).
Rows show which part a change is in.

**[idea]** Include untracked files too. `git diff` skips new files, which agents create all the
time (`git ls-files --others --exclude-standard`, shown via `git diff --no-index /dev/null file`).

### 1.4 View toggles
- diff on/off: preview shows the diff, or the plain current file (bat).
- line numbers on/off: delta `--line-numbers`.
- side-by-side vs unified: delta `--side-by-side`.
- line wrapping on/off: delta `--wrap-max-lines` (0 = off).

### 1.5 Horizontal vs vertical layout
Cycle the preview window between `right:70%` and `up:60%` with `change-preview-window`.

### 1.6 Keybind: full-screen delta, then back
`execute(git diff -- {file} | delta --paging=always …)` — delta takes the whole terminal with its
pager; quitting returns to fzf with query, cursor and selection intact, exactly like `Ctrl-E` in
rg-fzf.

### 1.7 Keybind: open in editor
`Ctrl-E` → `$EDITOR file +line` (same caveat as rg-fzf about editors with other line syntax).
In phase 1 the line is the first change in the file; from phase 2 it's the hunk or comment line.

### 1.8 Shortcut showing all keybinds
`?` swaps the preview to a help page (and the header shows a short version, as rg-fzf does).

### 1.9 Theming
Pass-through to delta (`--syntax-theme`, delta `features`), plus rift's own colors for list rows
(and later comment markers) in a config file (`~/.config/rift/config`).

---

## Phase 2 — Navigation & search

### 2.1 Keybind: list of jump points (hunks)
Switch the list to one row per hunk: `src/app.ts:42  @@ function init()`. Preview = the file's
delta scrolled to that hunk; `Ctrl-E` opens the editor at that line.

Known hard part: fzf's `+N` preview offset counts *output* lines, and delta's output (headers,
side-by-side, wrapping) doesn't line up with file line numbers. Options:
(a) render only that hunk in the preview (simple, exact, but loses surrounding hunks);
(b) render the whole file and find the hunk's row in delta's output by searching for its
`@@` header line, then pass that as the offset (keeps context, a bit more work). I'd do (b) with
(a) as fallback. Comments in the preview (3.4) reuse this position mapping.

**Q:** Is this a separate mode (like rg-fzf's Ctrl-F filename mode), or a filter you toggle on
top of the file list (e.g. hunks of only the selected files)?

### 2.2 Multi-select files to narrow the diff
`Tab` marks files; a key switches to "only the selected files", so the hunk list and search are
limited to them — the same pattern as rg-fzf's filename filter, kept when switching back.

### 2.3 Keep the regex search engine
The query box still searches with ripgrep (default engine, `Alt-P` PCRE2), but over the
*changes* rather than the whole tree. Works by generating rows `file:line:+text` from the diff and
filtering them with rg.

**Q:** Search what exactly? My guess: only added/removed lines of the diff (so `TODO` finds TODOs
the agent introduced). Alternatives: whole contents of changed files, or both via a toggle.

### 2.4 Search presets [idea]
Saved regexes for things you always check in agent code, like `TODO`, `unwrap`, `console.log`,
removed tests or disabled lints, each one key (or a small menu) away. Listed in the config file.
Cheap, because 2.3 already exists.

### 2.5 Review order [idea]
Order the file list by how much it needs your attention instead of alphabetically: big or risky
changes first, lockfiles and generated files last or collapsed, tests next to the code they test.
Rules (globs + weights) in the config file; a key toggles back to alphabetical.

### 2.6 Render cache [idea]
Cache delta output per (file blob hash, view flags) so moving through a big diff is instant.
Only add if previews feel slow by now.

---

## Phase 3 — Comments (first release)

Before starting: answer Q2 (where comments live). Q5 (comment model) is decided.

### 3.1 Comment model: one comment, many anchors
The thing that sets rift apart from hunk and tuicr: a comment isn't tied to one line. Because the
target is whatever list rows you selected, one comment can point at several lines in several
files — "these three call sites in `a.ts`, `b.ts` and `c.ts` should use the same helper", "this
config key and the code that reads it disagree". The agent gets it as one task with all the
places it touches, instead of three unrelated notes it has to connect itself.

A comment is:
- id, thread of messages (author, text, time), status (3.4)
- `anchors[]`, each with: file, side (old/new), line range, the anchored code text plus a little
  context, and the snapshot hash used to remap it (3.3)

A single-line comment is just a comment with one anchor, so there is one model for everything.
Anchors can also be a whole hunk or a whole file, and a comment with no anchors is a
review-level note ("overall: too much duplication").

All comments for a repo live in one metadata file (location: Q2). This is the "metadata file that
tracks the conversation for every line" from your list.

### 3.2 Keybind: comment for the AI agent
Rows are the targets, so line-level comments come from the list, not the preview (fzf's preview
can only be scrolled, not selected):

- **lines view**: one row per changed line, `src/app.ts:42:+ const x = …` — the same row shape as
  rg-fzf and as the regex search (2.3). The preview is the file's delta diff scrolled to that line
  with the line marked (position mapping from 2.1; delta has no highlight-line option, so rift
  adds the mark).
- **select the anchors**: `Tab` rows anywhere — different lines, different files, mixed with hunk
  or file rows. Search makes this fast: type `unwrap`, `Tab` the three hits you care about.
- **write the comment**: the comment key opens the editor; on save, rift turns the selection into
  anchors. Consecutive selected lines in the same file collapse into one range anchor.
- the editor buffer lists the selected anchors at the top (as comments that are stripped on save),
  so you can see what you're commenting on while you write.
- from a hunk row, a key drills into that hunk's lines and Esc goes back.
- from nvim (`Ctrl-E`), a keymap can call `rift comment add file:line` for lines that didn't
  change, or add the current line to an existing comment.

Typing the comment — two ways, both creating the same comment from the current selection:
- **editor (default)**: the comment key opens `$EDITOR` on a temp file (like `git commit`), with
  the selected anchors listed at the top. Multi-line, good for anything longer than a sentence.
- **quick mode**: a second key switches the query line into a comment input, the same way rg-fzf
  switches to filename mode. The prompt shows what you're commenting on
  (`Comment · 3 anchors> `), the search query is saved, and live reload is paused. `Enter` saves
  the comment, `Esc` cancels; both restore the saved query and the previous mode. Because `Enter`
  normally prints and exits, it's bound through `transform` so it checks the mode first.
- from quick mode, a key escalates to the editor with what you've typed so far, for when the
  one-liner turns out longer.

**[idea]** Add or remove anchors on an existing comment later (select rows, "attach to comment
N"), so a comment can grow as you notice more places the same problem shows up.

### 3.3 Comments that survive edits (the hunk problem)
Hunk keeps notes in memory and anchors them to the diff as it was; after a reload notes are lost
or keep stale positions (hunk issues #212, #113, #1150). Your fix: when a comment is created,
keep a copy of the file as it was; later, diff that copy against the current file and move each
comment's line to its new position.

Concretely, per anchor (a multi-file comment remaps each file independently):
- snapshot = the file content at comment time. Cheapest store: `git hash-object -w` puts it in
  git's own object store and gives a hash; no extra files. Outside git, copy into the state dir.
- on reload / file change: `diff old new`, walk the hunks to map old line → new line.
- compare the anchored text after mapping: same text → `active`, line edited → `modified`, line
  deleted → `outdated` (kept, shown as orphaned, never silently dropped or guessed).
- after a successful remap the snapshot is replaced with the current file, so the next remap is
  small.

### 3.4 Comments visible in the list and preview, with a status lifecycle [idea]
- List rows show a marker (`●2`) for lines/hunks/files that are anchors of open comments; a key
  jumps to the next open comment, and within a multi-anchor comment to its next anchor
  ("anchor 2 of 3").
- delta can't add annotations, but rift can insert the comment thread into delta's output after
  the matching line (position from 2.1), on every anchor. Without this, comments are only visible
  in the list.
- Status: `open → addressed (agent says done) → resolved (you agree)`, plus `outdated` from 3.3.
  Anchors carry their own remap state, so a comment can be partly outdated (one of three places
  was deleted); it's shown as such rather than the whole comment being dropped.

### 3.5 Single-file mode
`rift file.ts` — no diff; list = lines of the file (or rg matches in it), preview = bat. You leave
comments on lines for the agent to act on, same storage and export as review comments. Similar to
`tuicr --file f.md --line 42`.

### 3.6 Reviewed marks [idea]
From tuicr: mark a file or hunk reviewed; store the hunk's content hash so the mark clears
automatically if the agent changes that hunk again.

### 3.7 Notes exporter (JSON, plus Markdown)
`Alt-Enter` (or `rift export`) prints all open comments as JSON for Kiro. Same "rg-fzf style"
shape, with each comment's anchors grouped under it:

```json
{
  "repo": "/Users/you/Repos/app",
  "base": "HEAD",
  "comments": [
    {
      "id": 3,
      "status": "open",
      "thread": [{ "author": "you", "text": "These three should use the same retry helper." }],
      "anchors": [
        { "file": "src/a.ts", "side": "new", "lines": [40, 44], "state": "active", "code": "…", "hunk": "@@ -38,6 +38,9 @@ …" },
        { "file": "src/b.ts", "side": "new", "lines": [12, 12], "state": "active", "code": "…", "hunk": "…" },
        { "file": "src/c.ts", "side": "new", "lines": [88, 90], "state": "modified", "code": "…", "hunk": "…" }
      ]
    }
  ]
}
```

**[idea]** Also `rift export --md` and a clipboard key: tuicr's numbered "please address these"
block is a good copy-paste prompt for any agent; a multi-anchor comment lists all its places
under one number.

**Release point:** at the end of phase 3 rift works with any agent by copy-paste, without the
socket or skill.

---

## Agent connection: two tracks

From phase 4, rift talks to the agent in one of two ways. Both are kept, because they fit
different workflows.

| | Track A: skill + CLI + socket | Track B: ACP |
|---|---|---|
| Where you talk to the agent | Your normal `kiro-cli chat` in another terminal | Inside rift (editor / quick mode); rift starts the agent |
| How comments reach the agent | Export JSON (3.7), or the agent reads them via `rift comments` using the skill | rift sends them as a prompt |
| How the agent drives rift | `rift session …` → fzf socket (4.3) | rift receives agent events directly |
| Accept / reject | After the edit: stage or revert the hunk (5.3) | Before the edit: permission request with the diff (5.3) |
| Works with | Any agent that can run shell commands | Any ACP agent (Kiro, others) |

**ACP** is the Agent Client Protocol (https://agentclientprotocol.com), the open standard editors
like Zed and JetBrains use to embed agents — the LSP of coding agents. `kiro-cli acp` runs Kiro as
an ACP agent speaking JSON-RPC 2.0 over stdin/stdout. rift would be the *client* (the role an
editor normally plays). What the protocol gives rift, from Kiro's ACP docs and the ACP spec:

- `session/new`, `session/load` (resume by id), `session/prompt`, `session/cancel`.
- `session/notification` updates streaming to the client: agent message chunks and tool calls with
  status updates. Tool call content can be a **diff** (`path`, `oldText`, `newText`).
- `session/request_permission`: the agent asks the client before running a tool, with options
  `allow_once` / `allow_always` / `reject_once` / `reject_always`.
- client capabilities `fs/read_text_file` / `fs/write_text_file`: the client can offer to perform
  the agent's file reads and writes itself.

Limits and costs:
- ACP connects rift to an agent process *rift starts*. It can't attach to a `kiro-cli chat` already
  running in another terminal; `session/load` resumes that session as a second instance. So track
  B means prompting Kiro from rift.
- Something must hold the JSON-RPC connection for the whole session, which bash + fzf can't — the
  helper becomes a small background process that relays between the agent and fzf (0.2).
- Kiro is moving its ACP server from v2 to v3 (`kiro-cli acp --agent-engine v2|v3`); method names
  and extensions differ between them (see Kiro's ACP migration guide). Target v3.
- Not verified yet: whether Kiro asks permission for every write (depends on its tool-trust
  settings), and whether it routes writes through `fs/write_text_file` when rift offers it. The
  spike in 4.4 answers both.

---

## Phase 4 — Agent loop

Track A is 4.1–4.3, track B is 4.4–4.6. Track A comes first: it's smaller and works with any agent.

### 4.1 `rift` CLI for comments, with replies
What the agent calls: `rift comments --json`, `rift comment reply ID "…"`, `rift comment
addressed ID`. **[idea]** Replies let the agent answer a question instead of only changing code;
the thread shows up in the preview (3.4). The CLI is the only writer of the metadata file besides
the TUI, so it owns locking.

### 4.2 Skill file for the agent
A `SKILL.md` shipped with rift (same idea as hunk's `hunk-review`): how to find the session, read
comments, reply, mark addressed, and ask rift to reload. It tells the agent to treat a
multi-anchor comment as one change across all its anchors, and to say per anchor what it did if
it only handled some of them. Rule in the skill: the agent never edits
the metadata file directly, it goes through the CLI.

### 4.3 Local server per repository
On start rift runs fzf with `--listen=<socket>`, and writes a registry entry
(`~/.local/state/rift/sessions/<repo-hash>.json`: repo root, socket path, pid, mode).
`rift session …` looks up the repo's entry and POSTs fzf actions to it: reload, jump to a
file/line, refresh comments. Stale entries (dead pid) are ignored, as rg-fzf-kiro already does for
Kiro lock files.

Design constraints I checked in fzf 0.74:
- `--listen=PATH.sock` gives a Unix socket. Use that, not a TCP port: put it in a `0700` directory
  so only you can connect. If TCP is ever needed, bind localhost only and set `FZF_API_KEY`.
- plain `--listen` refuses actions that run commands (`reload`, `execute`, …); those need
  `--listen-unsafe`. Either accept `--listen-unsafe` on the private socket, or have the agent only
  send safe actions that fire bindings rift already defined (e.g. `trigger(...)` /
  `refresh-preview`). **To verify** which of these are allowed without `--listen-unsafe`.

**Q:** Two rift windows on the same repo — allow both (agent targets by session id, like hunk) or
one per repo?

### 4.4 ACP spike [track B]
Before building on ACP, a throwaway script: run `kiro-cli acp`, send `initialize` (advertising
`fs.readTextFile`/`fs.writeTextFile`), `session/new` in a test repo, prompt "add a comment to the
top of README.md", and log every message. It answers:
- does an edit arrive as a tool call with diff content, and before or after the file is written?
- does Kiro send `session/request_permission` for the write (with default trust settings)?
- does Kiro call `fs/write_text_file` on the client instead of writing itself?
- v2 vs v3 engine: which behaves as above?

The answers decide whether 5.3 uses ACP as its main path or stays on git staging.

### 4.5 ACP client in the helper [track B]
The helper starts `kiro-cli acp` (or another ACP agent, configurable), keeps the session, and:
- turns agent events into rift state (comment replies, a record of tool calls and their diffs)
  and tells fzf to reload or refresh the preview;
- turns rift keys into requests: send comments, ask about a hunk, cancel, answer a permission
  request;
- remembers the session id per repo, so reopening rift resumes the same conversation via
  `session/load`.

### 4.6 Send comments to the agent [track B]
A key sends open comments (all, or the selected ones) as one `session/prompt`, in the JSON shape
from 3.7 plus a short instruction. The agent's streamed reply is split back into each comment's
thread, and the comment is marked `addressed` when the agent says so. This replaces copy-paste
export and the skill file for track B.

---

## Phase 5 — Vibecoding

### 5.1 Checkpoints: "what changed since I last looked" [idea]
On a key, record the working tree as a tree object (`git add -A` into a temp index +
`git write-tree`, stored under `refs/rift/…`). Then a mode shows diff *checkpoint → now*: only
what the agent did since your last review, not the whole branch. The checkpoint also serves as an
undo point for reject (5.3).

### 5.2 Live reload
As the agent edits, rift reloads. Track A: the agent pings it through the socket (4.3) after each
edit, with a file watcher as fallback. Track B: reload when a tool call reports completion, no
watcher needed. Comments are remapped (3.3) on each reload.

### 5.3 Accept / reject agent changes
You accept or reject per hunk.

**Track B (ACP), if the spike in 4.4 confirms it — accept/reject *before* the file changes:**
when Kiro asks permission to edit, rift shows the proposed diff (`oldText` → `newText`) in the
delta preview as a pending change. Allow → the edit happens; reject → it never touches the file,
and you can add a comment saying why, which goes back to the agent. If Kiro routes writes through
`fs/write_text_file`, rift can even accept *part* of a proposed edit. This is the cleanest answer
to the "AI makes changes, I choose whether to accept" bullet.

**Track A (and fallback) — accept/reject *after* the edit, using git as the ledger:**
- accept = stage the hunk (`git apply --cached` of that hunk). Accepted work is in the index.
- reject = reverse-apply the hunk to the working tree (`git apply -R`). Confirm first; this
  discards the agent's change (recoverable from the checkpoint in 5.1).
- "pending" = still unstaged.

**Q:** For track A, is staging/reverting the model you want? (Track B makes "proposals before they
touch the tree" possible without the agent writing patch files.)

---

## Phase 6 — Kiro integration

### 6.1 Keybind: preview shows the agent conversation
Swap the preview from delta to the Kiro conversation for this repo, reusing rg-fzf-kiro: find the
session whose directory matches the repo root (preferring a live one via its lock file), and show
its readable copy from `~/.cache/rg-fzf-kiro/text/`. Toggle back to delta with the same key.

Track B: the conversation is streamed live over ACP, so the preview shows it as it happens without
reading files.

Risk for track A (and for rg-fzf-kiro itself): Kiro's docs say CLI v3 clients must not read or
write `~/.kiro/sessions/` directly and should use ACP `session/list` / `session/load` instead.
If v3 changes that layout, rg-fzf-kiro's index breaks and this item with it.

**Q:** Whole conversation, or jump to the part where the agent touched the selected file? 6.2 is
the full version of the second option.

### 6.2 "Why did the agent write this?" [idea]
rg-fzf-kiro indexes tool calls, including file paths and edited text. Match each hunk to the tool
call that produced it, and a key jumps the conversation preview to that moment, with your prompt
just before it. Nothing else does this; it's the most distinctive feature rift can have.

Track A matches heuristically (file path + edited text). Track B is exact: every change arrives as
a tool call inside a known turn, so rift records "hunk ← tool call ← prompt" as it happens.

### 6.3 Ask about this hunk [idea, stretch]
Send the hunk plus a question to the agent and show the answer in the preview without leaving
rift. Track B makes this simple: a `session/prompt` with the hunk attached, answer streamed into the
preview. Track A depends on kiro-cli having a non-interactive mode rift can call; not checked yet.

---

## Phase 7 — Extras

### 7.1 Keybind: switch the renderer to difftastic
A key flips the preview (and the full-screen view in 1.6) between delta and difftastic. delta
shows git's line diff, prettified. difftastic compares the syntax tree, so moved code,
reformatting and wrapping changes don't show up as noise, which helps a lot with agent edits that
reindent things.

How it runs:
- git mode: `GIT_EXTERNAL_DIFF=difft git diff --ext-diff -- {file}` (staged/HEAD variants
  the same way, so 1.3 still applies).
- plain mode (0.3): `difft a b`.
- flags: `--color always --width $FZF_PREVIEW_COLUMNS`, and `--display side-by-side|inline`
  from the side-by-side toggle.

What changes when difftastic is on:
- The list, hunk rows (2.1), search (2.3) and comment positions (3.x) still come from git's line
  diff. difftastic doesn't produce unified hunks, and its idea of "what changed" is different, so
  it is only a different way of drawing the diff.
- Jumping the preview to a hunk can't reuse delta's `@@` header search (difftastic prints none).
  It would match on the line-number column instead, or just open at the top of the file.
- delta-only toggles (theme, wrap, line numbers on/off) don't apply or map only partly; the prompt
  shows `[D]` so it's clear which renderer is on.
- difftastic isn't installed here yet (`brew install difftastic`); rift should say so and stay on
  delta when it's missing.

**Q:** Session-wide toggle, or remember it per file (e.g. difftastic for code, delta for
Markdown/lockfiles where structural diff adds little)?

### 7.2 Commit / range / log / stash modes [idea]
From `references.sh`: `rift show <rev>`, `rift main...HEAD`, `rift log` (list = commits → Enter
opens that commit's review, quitting returns to the log), `rift stash`. Comments on these are
anchored to a fixed revision, so 3.3's remapping isn't needed there.

### 7.3 git blame
Blame for the current line, in the preview or header.

### 7.4 Merge conflicts
List = conflict blocks, preview = ours/theirs, pick a side.

---

## Open questions

Grouped by the phase they block, so you can answer them just in time.

| # | Question | Needed by |
|---|---|---|
| Q1 | Plain diff of two directories? (0.3) | Phase 0 |
| Q2 | Where comments live: in the repo (`.rift/`, shareable, needs `.gitignore`) or in `~/.local/state/rift/<repo-hash>/` (private)? hunk uses a repo sidecar. | Phase 0 (0.2) |
| Q3 | Hunk list: separate mode or filter on top of the file list? (2.1) | Phase 2 |
| Q4 | Search target: changed lines only, whole changed files, or toggle? (2.3) | Phase 2 |
| Q5 | ~~Comment model and input~~ — decided: multi-anchor comments from selected rows (3.1/3.2); editor by default, quick one-line mode on a second key (3.2). | Phase 3 |
| Q6 | One rift session per repo, or many? (4.3) | Phase 4 |
| Q7 | Do you want track B (prompting Kiro from inside rift) at all, or keep using `kiro-cli chat` separately? (Agent connection) | Phase 4 |
| Q8 | Track A accept/reject: stage/revert, or something else? Track B's model depends on the 4.4 spike. (5.3) | Phase 5 |
| Q9 | Conversation preview: whole session or the part touching this file? (6.1) | Phase 6 |
| Q10 | difftastic: one toggle for the whole session, or remembered per file? (7.1) | Phase 7 |

## features.md bullet map

| Your bullet | Section |
|---|---|
| similar to rg-fzf | 0.1 |
| preview window shows delta | 1.2 |
| files that have changes | 1.1 |
| jump points | 2.1 |
| comment for the AI agent | 3.1, 3.2 |
| keep the regex engine | 2.3 |
| preview shows agent conversation | 6.1 |
| full-screen delta and back | 1.6 |
| fix for the hunk issue | 3.3 |
| local server per repository | 4.3 |
| open with editor | 1.7 |
| skills file | 4.2 |
| JSON notes exporter | 3.7 |
| enable/disable diff | 1.4 |
| enable/disable line numbers | 1.4 |
| side by side vs single | 1.4 |
| normal diff of 2 files / git vs normal mode | 0.3 |
| delta arguments | 0.4 |
| line wrapping | 1.4 |
| see all keybinds | 1.8 |
| theming | 1.9 |
| horizontal vs vertical layout | 1.5 |
| single file mode | 3.5 |
| include staged files | 1.3 |
| metadata file tracking convo per line | 3.1, 3.3 |
| multi-select files to narrow the diff | 2.2 |
| fzf listen: see AI changes, accept or not | 5.2, 5.3 (track B via ACP: 4.4–4.5) |
| difftastic | 7.1 |
| git blame | 7.3 |
| merge conflicts | 7.4 |

## References

- hunk — https://github.com/modem-dev/hunk, https://hunk.dev — daemon + `hunk session` CLI,
  agent skill; note issues #212 (reload wipes notes), #113 (notes lost on quit), #1150 (stale note
  status after reload).
- tuicr — https://github.com/agavra/tuicr, https://tuicr.dev — line/range/file/review comments,
  reviewed tracking, markdown export for agents, `--file` annotate mode.
- rg-fzf — `~/Repos/rg-fzf` — fzf skeleton, state files, NUL-separated rows, JSON output.
- rg-fzf-kiro — `~/Repos/rg-fzf-kiro` — Kiro session index, live-session detection, pty tests.
- delta — https://github.com/dandavison/delta
- difftastic — https://github.com/Wilfred/difftastic — structural diff, used through git's
  external diff hook.
- fzf `--listen` / `FZF_API_KEY` / `--listen-unsafe` — `man fzf` (0.74).
- Agent Client Protocol — https://agentclientprotocol.com (tool calls, permissions, file system).
- Kiro ACP — https://kiro.dev/docs/cli/acp/, https://kiro.dev/docs/acp/, v3 migration:
  https://kiro.dev/docs/cli/v3/acp-migration/
