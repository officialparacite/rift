# rift

Review changes in the terminal. rift lists every changed file in a git repo and shows each one's diff, drawn by [delta](https://github.com/dandavison/delta), in an [fzf](https://github.com/junegunn/fzf) window. It's built like [rg-fzf](https://github.com/officialparacite/rg-fzf), and the plan for the rest (comments for the agent, jump points, search over the changes) is in [DESIGN.md](DESIGN.md).

## What it does now (DESIGN.md phases 0 and 1)

- Lists every changed file: the working tree against HEAD, with new (untracked) files, renames, deletions and binary files. Each row shows its status, path and lines added/removed.
- `Alt-S` switches to only the unstaged changes, then only the staged ones, then back to all.
- The preview is delta's diff: line numbers, side by side (`Alt-D`), wrapping (`Alt-W`), on the right or on top (`Alt-O`). `Alt-F` previews the file itself instead.
- `Ctrl-O` shows the diff full screen in delta's pager; quitting it comes back to the same place.
- `Ctrl-E` opens the file in `$EDITOR` at its first change.
- The list reloads by itself when files change (an agent editing them, a `git add`), keeping the cursor on the same file.
- With two files, rift shows their diff, inside a repo or not.
- `Enter` prints the selected files, so rift can feed other commands: `rift | xargs nvim`. `Alt-Enter` prints them as JSON.

## Requirements

git, fzf 0.74 or newer, delta, bat, jq, perl, and bash 4 or newer (on macOS, `brew install bash`; macOS's own `/bin/bash` is 3.2). curl is optional: without it the list doesn't reload by itself (`Ctrl-R` still does).

## Install

```bash
ln -s ~/Repos/rift/rift ~/.local/bin/rift   # any folder on your PATH
```

## Usage

```bash
rift                     # every change in this repo
rift src/ README.md      # only these files and folders
rift --staged            # start with the staged changes (--unstaged: the unstaged ones)
rift a.txt b.txt         # the diff of two files
rift --no-git a b        # two files, even inside a repo (--git: treat them as repo paths)
rift -- --syntax-theme=Nord   # options after -- go to delta
```

rift sets its own look for delta (boxed file names, line numbers, red and green lines). Options given after `--` win over it. Don't pass the ones rift's keys switch (`--side-by-side`, `--line-numbers`): rift's keys can't turn them off then.

## Keys

| Key | What it does |
|-----|--------------|
| `Enter` | Print the selected files (or the current one) and exit |
| `Alt-Enter` | Print the selected files as JSON and exit |
| `Tab` / `Shift-Tab` | Select the file and move down / up |
| `Ctrl-E` | Open the file in `$EDITOR` at its first change |
| `Ctrl-O` | Show the diff full screen (`q` goes back) |
| `Ctrl-R` | Reload the list |
| `Alt-S` | Next set of changes: all, unstaged, staged |
| `Alt-F` | Preview the file itself instead of its diff (and back) |
| `Alt-D` | Side by side or unified diff |
| `Alt-N` | Line numbers on or off |
| `Alt-W` | Wrap long lines on or off |
| `Alt-O` | Preview on the right or on top |
| `Ctrl-D` / `Ctrl-U` | Scroll the preview down / up |
| `Ctrl-P` | Hide or show the preview |
| `Alt-/` or `F1` | Show the keys in the preview (again: back) |
| `Esc` | Exit |

Typing fuzzy-filters the list by status and path. The box above the list shows the keys, each named by what it does next (`M-d: side_by_side` turns side by side on, then reads `M-d: unified`).

JSON from `Alt-Enter`:

```json
{
  "repo": "/Users/you/Repos/app",
  "mode": "all",
  "files": [
    { "file": "src/app.ts", "old": null, "status": "M", "added": 2, "removed": 1 }
  ]
}
```

`status` is git's letter (`M`, `A`, `D`, `R`, `C`, `T`, `U`) or `untracked`; `old` is the old path of a rename; `added`/`removed` are null for binary files.

## In Herdr

The RAM layout in `~/.config/herdr-app` has a rift level: click the GIT region of a space (or press `ctrl-b r`) and rift opens in a new tab named rift, at that space's repo. Quitting rift closes that tab and goes back to the tab you came from.

## Tests

```bash
python3 tests/test_rift.py
```

Runs the real script in a pseudo-terminal with real fzf, delta and bat, presses keys and reads fzf's state through rift's socket. Takes about two minutes and ends with `0 failure(s)`.

## How it works

Like rg-fzf: one bash script that fzf calls back for each part (`__rows`, `__preview`, `__key`, ...), with its state as small files in a private temp folder that's removed on exit. Rows carry the path, old path, status and counts in hidden fields separated by NUL + `:` (a path can't contain a NUL), so names with spaces or colons work. A background loop checks `git status` (and the changed files' sizes and times) every 1.5 seconds and, when something changed, tells fzf to reload through its socket, which lives in that private folder.

## Limitations

- File names containing a newline or a tab show up wrong.
- In staged mode, `Ctrl-E` opens the working tree copy of the file.
- `Enter` in a rift started by Herdr's RAM layout prints and exits, which closes its tab.
