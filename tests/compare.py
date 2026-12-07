#!/usr/bin/env python3
"""Two rift binaries over the same repositories: every answer byte for byte.

    python3 tests/compare.py --old PATH --new PATH [--keep] [--old-git GIT]

Makes repositories with every kind of change the end-to-end tests make (new,
deleted, renamed, binary, CRLF, no last newline, conflicts, staged and partly
staged files, odd names, a folder inside a repository, several roots, a plain
folder, a repository with no commit, a detached head, a linked worktree,
`diff.relative` set, merges) and runs both binaries over the same commands. Read
commands run on the same repository; a mutating command runs on two fresh
identical copies, one per binary, and the copies' files, index and status are
compared after. Zero differences are allowed, except the fields a newer
protocol adds, each listed in ALLOWED and reported when it was used (and only
when the old answer hasn't them). A newer field that says something git can
say itself is checked against git too: each file's `index` against git's own
status of the repository, in every scan and diff read as it is (INDEX), and
each commit's `parents` against git's own rev-list.

A merge commit is read against its first parent by the new rift; 76b731d
took git's combined diff, which has no hunks rift reads and names only the
files that differ from every parent. In a read of a merge (scan, diff and
grep with --source show) the files, the hunks and the finds may differ, and
only after the new answer's are checked against git's own diff of the
merge's first parent and the merge (git diff, not git show): then they are
taken back to the old answer's, so anything else that differs still shows.
Each such read is listed (MERGE) with what each rift said.

A change whose old last line has no newline has git's "\\ No newline at end
of file" note between its removed and added lines. The new rift pairs those
lines across the note, as side by side shows them, and marks their changed
words; b090310 let the note end the removed lines, so it paired and marked
nothing there. In a diff's or a patch's answer, on exactly those lines (where
the old one marked nothing), the parts may differ; each such pair is listed
(MARKS) with the words the new one marks.

Line picks inside a change (stage, unstage and discard with --lines, every
set of a change's lines on small files) are compared the same way, and each
result is also worked out here from git's own diff and the design: inside a
change the k-th removed line pairs with the k-th added one, as side by side
shows them, and the pairs are walked in order. The new rift must give what the
design says, every time. The old one walked a change in diff order (every
removed line before every added one), so its files or index may differ from
the new one's only when the picks split a change (some of its lines, not
all); each such case is listed (SPLIT) with what each gave.

With --old-git the old binary runs that git (first on its PATH, with a HOME
of its own), so one build given as both --old and --new shows what an older
git changes in rift's answers: nothing, apart from the words git apply uses
when it refuses a patch, which are that git's own (allowed and listed as
APPLY). The repositories are made by this git either way.
"""
import argparse
import concurrent.futures
import hashlib
import itertools
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile

ENV = {
    **os.environ,
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_CONFIG_SYSTEM": "/dev/null",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@test",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@test",
    "GIT_AUTHOR_DATE": "2026-01-02T03:04:05Z",
    "GIT_COMMITTER_DATE": "2026-01-02T03:04:05Z",
    "GIT_TERMINAL_PROMPT": "0",
}

# What a newer rift may answer that the old one didn't: each is taken out of
# the new answer (or mapped back to the old one) before comparing, and counted.
ALLOWED = {
    "commit.parent": "scan --source show: the commit's parent (contract 2)",
    "no_commit": "a bad --rev answers no_commit, with its own words (contract 2)",
    "grep.no_commit": "grep --source show with a bad --rev answers no_commit instead of git's usage line (contract 2, applied to grep)",
    "undo.redo": "rift undo answers redo (contract 4)",
    "help": "the --help text and a bad --source's help name the new source and flag (contracts 3 and 6)",
    "split": "line picks that split a change put lines where the design pairs them, not in diff order (each checked against the design: SPLIT above)",
    "marks": "a change whose removed lines end with git's no-newline note: its pairs' changed words are marked (each listed: MARKS above)",
    "index": "scan and diff: each file's index object (git status's hI; null for an untracked file, a conflict and a commit's files), checked against git's own status where the repository is read as it is (INDEX)",
    "commit.parents": "scan --source show: how many parents the commit has (checked against git's own rev-list)",
    "merge": "a merge read against its first parent: its files, hunks and grep finds, each checked against git's own diff of the first parent and the merge (MERGE above)",
    "apply-words": "with --old-git: git apply's own words for a patch it refuses, as each git says them (APPLY above)",
}
allowed_used = {k: 0 for k in ALLOWED}
# The index ids checked against git's own status (read commands only).
index_checked = {"files": 0, "ids": set(), "null": 0}
differences = []
compared = 0


def git(cwd, *args, check=True, binary=False):
    r = subprocess.run(["git", *args], cwd=cwd, env=ENV, capture_output=True, text=not binary)
    if check and r.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} in {cwd}: {r.stderr}")
    return r.stdout


def write(path, data, mode=None):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data.encode("utf-8") if isinstance(data, str) else data)
    if mode is not None:
        os.chmod(path, mode)


# With --old-git: the old binary's own copy, and the folder of the git it runs.
OLD_SIDE = {"bin": None, "git": None, "home": None}


def run(bin_path, args, env=ENV):
    if OLD_SIDE["git"] and bin_path == OLD_SIDE["bin"]:
        # An older git reads neither GIT_CONFIG_GLOBAL nor GIT_CONFIG_SYSTEM
        # (2.32): a HOME of its own, and no system config.
        home = OLD_SIDE["home"]
        env = {**env, "PATH": OLD_SIDE["git"] + os.pathsep + env.get("PATH", ""), "HOME": home,
               "XDG_CONFIG_HOME": os.path.join(home, ".config"), "GIT_CONFIG_NOSYSTEM": "1"}
    r = subprocess.run([bin_path, *args], env=env, capture_output=True)
    return r.returncode, r.stdout


# ---------------------------------------------------------------- repositories


def make_api(tmp):
    """Every kind of change at once."""
    r = os.path.join(tmp, "api")
    os.makedirs(r)
    git(r, "init", "-q", "-b", "main", ".")
    write(f"{r}/src/main.rs", 'fn main() {\n    let x = 1;\n    println!("{}", x);\n}\n')
    write(f"{r}/src/lib.rs", "".join(f"pub fn f{i}() -> u32 {{ {i} }}\n" for i in range(1, 41)))
    write(f"{r}/notes.md", "# notes\n\nold text\n")
    write(f"{r}/gone.txt", "bye\n")
    write(f"{r}/moved.txt", "same text\nsecond line\nthird\n")
    write(f"{r}/edited-moved.txt", "".join(f"l{i}\n" for i in range(1, 21)))
    write(f"{r}/keep.txt", "unchanged\n")
    write(f"{r}/staged-then.txt", "a\nb\nc\n")
    write(f"{r}/partly.txt", "".join(f"{i}\n" for i in range(1, 11)))
    write(f"{r}/crlf.txt", "one\r\ntwo\r\nthree\r\n")
    write(f"{r}/noeol.txt", "x\ny")
    # A last line with no newline changed: git's note sits between the
    # change's removed and added lines (lastline, lastlines, neither), or
    # comes after the added ones only (eol-gone).
    write(f"{r}/lastline.txt", "a\nlet x = 1;")
    write(f"{r}/lastlines.rs", "fn f() {}\nlet a = 3;\nlet b = 4;")
    write(f"{r}/neither.txt", "a\nlet x = 1;")
    write(f"{r}/eol-gone.txt", "a\nlet x = 1;\n")
    write(f"{r}/q.sql", "-- old\nselect 1;\n-- gone\n")
    write(f"{r}/app.ts", "const x: number = 1;\nexport default x;\n")
    write(f"{r}/logo.png", bytes.fromhex("89504e470d0a1a0a") + b"\x00\x01binary\x00")
    write(f"{r}/uncached.txt", "still here\n")
    write(f"{r}/script.sh", "#!/bin/sh\necho hi\n", 0o755)
    os.symlink("keep.txt", f"{r}/link")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "first")
    # Changes.
    write(f"{r}/src/main.rs", 'fn main() {\n    let x = 2;\n    // added\n    println!("{}", x);\n}\n')
    lib = [f"pub fn f{i}() -> u32 {{ {i} }}\n" for i in range(1, 41)]
    lib[1] = "pub fn f2() -> u32 { 22 } // two\n"
    lib[30] = "/* a comment\nthat opens */ pub fn f31() -> u32 { 31 }\n"
    write(f"{r}/src/lib.rs", "".join(lib))
    write(f"{r}/notes.md", "# notes\n\nnew text\n")
    os.remove(f"{r}/gone.txt")
    os.rename(f"{r}/moved.txt", f"{r}/renamed.txt")
    git(r, "add", "renamed.txt", "moved.txt")
    os.rename(f"{r}/edited-moved.txt", f"{r}/edited-renamed.txt")
    git(r, "add", "edited-moved.txt", "edited-renamed.txt")
    write(f"{r}/edited-renamed.txt", "".join(f"l{i}\n" for i in range(1, 21) if i != 5) + "l21\n")
    write(f"{r}/fresh.txt", "one\ntwo\nthree\n")
    write(f"{r}/new/deep.txt", "deep\n")
    write(f"{r}/empty.txt", "")
    with open(f"{r}/logo.png", "ab") as f:
        f.write(b"\x00more")
    write(f"{r}/staged-then.txt", "a\nB\nc\n")
    git(r, "add", "staged-then.txt")
    write(f"{r}/staged-then.txt", "a\nB\nc\nd\n")
    write(f"{r}/partly.txt", "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\neleven\n")
    write(f"{tmp}/stage.diff", "--- a/partly.txt\n+++ b/partly.txt\n@@ -2 +2 @@\n-2\n+TWO\n")
    git(r, "apply", "--cached", "--unidiff-zero", f"{tmp}/stage.diff")
    write(f"{r}/crlf.txt", "one\r\nTWO\r\nthree\r\nfour\r\n")
    write(f"{r}/noeol.txt", "x\ny\nz")
    write(f"{r}/lastline.txt", "a\nlet x = 2;\n")
    write(f"{r}/lastlines.rs", "fn f() {}\nlet a = 30;\nlet b = 40;\nlet c = 50;\n")
    write(f"{r}/neither.txt", "a\nlet x = 2;")
    write(f"{r}/eol-gone.txt", "a\nlet x = 2;")
    write(f"{r}/q.sql", "-- new\nselect 1;\n++ x\n")
    write(f"{r}/app.ts", "const x: number = 2; // changed\nexport default x;\nconsole.log(x);\n")
    write(f"{r}/with space.md", "a\n")
    write(f"{r}/it's.txt", "b\n")
    write(f"{r}/\u00e9t\u00e9.txt", "c\n")
    write(f"{r}/tab\there.txt", "t\n")
    write(f"{r}/long.txt", "x" * 2500 + "\n")
    write(f"{r}/ita.txt", "i\nj\n")
    git(r, "add", "-N", "ita.txt")
    git(r, "rm", "-q", "--cached", "uncached.txt")
    os.remove(f"{r}/link")
    os.symlink("notes.md", f"{r}/link")
    write(f"{r}/script.sh", "#!/bin/sh\necho hi\necho there\n", 0o755)
    return r


def make_initial(tmp):
    r = os.path.join(tmp, "initial")
    os.makedirs(r)
    git(r, "init", "-q", "-b", "main", ".")
    write(f"{r}/a.txt", "one\ntwo\n")
    write(f"{r}/staged.txt", "s\nt\n")
    git(r, "add", "staged.txt")
    write(f"{r}/staged.txt", "s\nt\nu\n")
    return r


def make_conflict(tmp):
    c = os.path.join(tmp, "conflict")
    os.makedirs(c)
    git(c, "init", "-q", "-b", "main", ".")
    write(f"{c}/x.txt", "base\n")
    write(f"{c}/my file.txt", "base\n")
    write(f"{c}/fine.txt", "fine\n")
    git(c, "add", "-A")
    git(c, "commit", "-qm", "base")
    git(c, "checkout", "-qb", "side")
    write(f"{c}/x.txt", "side\n")
    write(f"{c}/my file.txt", "side\n")
    git(c, "commit", "-qam", "side")
    git(c, "checkout", "-q", "main")
    write(f"{c}/x.txt", "main\n")
    write(f"{c}/my file.txt", "main\n")
    git(c, "commit", "-qam", "main")
    subprocess.run(["git", "merge", "side"], cwd=c, env=ENV, capture_output=True)
    write(f"{c}/fine.txt", "fine\nchanged\n")
    return c


def make_history(tmp):
    """Several commits (a rename and a binary among them), a subfolder, a
    detached head's worktree, and diff.relative set."""
    r = os.path.join(tmp, "history")
    os.makedirs(r)
    git(r, "init", "-q", "-b", "main", ".")
    write(f"{r}/a.txt", "".join(f"{i}\n" for i in range(1, 11)))
    write(f"{r}/sub/deep/b.js", "const b = 1;\nexport { b };\n")
    write(f"{r}/img.bin", b"\x00\x01\x02")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "one")
    write(f"{r}/a.txt", "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n")
    git(r, "mv", "sub/deep/b.js", "sub/deep/c.js")
    write(f"{r}/sub/deep/c.js", "const b = 1;\nexport { b };\n// moved\n")
    write(f"{r}/img.bin", b"\x00\x01\x02\x03")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "two: a rename, a binary, an edit")
    write(f"{r}/sub/deep/c.js", "const b = 2;\nexport { b };\n// moved\n")
    write(f"{r}/sub/new.js", "new\n")
    git(r, "add", "sub/new.js")
    git(r, "config", "diff.relative", "true")
    git(r, "config", "status.relativePaths", "true")
    # A linked worktree of it, detached.
    wt = os.path.join(tmp, "history-wt")
    git(r, "worktree", "add", "-q", "--detach", wt, "HEAD~1")
    write(f"{wt}/a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\nfrom the worktree\n")
    return r, wt


def make_plain(tmp):
    p = os.path.join(tmp, "plain")
    write(f"{p}/a.txt", "one\ntwo\nthree\n")
    write(f"{p}/src/app.ts", "const x = 1;\n")
    return p


def make_grep_big(tmp):
    r = os.path.join(tmp, "big")
    os.makedirs(r)
    git(r, "init", "-q", "-b", "main", ".")
    write(f"{r}/base.txt", "hit 0\n")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "one")
    write(f"{r}/many.txt", "".join(f"hit {i}\n" for i in range(1001)))
    write(f"{r}/base.txt", "hit 0\nhit again\n")
    return r


def make_merges(tmp):
    """Merges: a clean one, one with conflicts resolved by hand (with lines
    neither side had), an octopus, one that keeps only its first parent's
    side (-s ours), and one whose second parent brings a rename, a deletion,
    a binary file and a CRLF file; uncommitted changes on top. Returns the
    repository and the revs to read, each a merge or not."""
    r = os.path.join(tmp, "merges")
    os.makedirs(r)
    git(r, "init", "-q", "-b", "main", ".")
    nums = lambda first, last: "".join(f"{i}\n" for i in range(first, last + 1))
    write(f"{r}/a.txt", nums(1, 30))
    write(f"{r}/b.rs", "fn b() -> u32 {\n    1\n}\n")
    write(f"{r}/c.txt", "base\n")
    write(f"{r}/moved.txt", nums(1, 8))
    write(f"{r}/gone.txt", "going\n")
    write(f"{r}/crlf.txt", "one\r\ntwo\r\n")
    write(f"{r}/img.bin", b"\x00\x01\x02")
    write(f"{r}/keep.txt", "keep\n")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "base")
    git(r, "checkout", "-qb", "clean")
    write(f"{r}/b.rs", "fn b() -> u32 {\n    2 // from clean\n}\n")
    write(f"{r}/new-clean.txt", "new from clean\n")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "clean")
    git(r, "checkout", "-qb", "side", "main")
    write(f"{r}/a.txt", nums(1, 30).replace("\n3\n", "\nTHREE\n").replace("\n20\n", "\ntwenty\n"))
    write(f"{r}/c.txt", "side\nside two\n")
    write(f"{r}/side.txt", "new on the side\nhit\n")
    git(r, "mv", "moved.txt", "renamed.txt")
    git(r, "rm", "-q", "gone.txt")
    write(f"{r}/crlf.txt", "one\r\nTWO\r\nthree\r\n")
    write(f"{r}/img.bin", b"\x00\x01\x02\x03")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "side")
    for b in ("x", "y"):
        git(r, "checkout", "-qb", b, "main")
        write(f"{r}/{b}.txt", f"{b}\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", b)
    git(r, "checkout", "-q", "main")
    write(f"{r}/a.txt", nums(1, 30).replace("\n27\n", "\ntwenty-seven\n"))
    write(f"{r}/c.txt", "main\n")
    git(r, "commit", "-qam", "main")
    git(r, "merge", "-q", "--no-ff", "clean", "-m", "merge clean")
    subprocess.run(["git", "merge", "side", "-m", "merge side"], cwd=r, env=ENV, capture_output=True)
    write(f"{r}/c.txt", "main\nside two\nresolved by hand\n")
    write(f"{r}/keep.txt", "keep\nchanged while resolving\n")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "merge side, resolved")
    git(r, "merge", "-q", "--no-ff", "x", "y", "-m", "octopus")
    git(r, "checkout", "-qb", "z", "main~3")
    write(f"{r}/z.txt", "z\n")
    git(r, "add", "-A")
    git(r, "commit", "-qm", "z")
    git(r, "checkout", "-q", "main")
    git(r, "merge", "-q", "-s", "ours", "z", "-m", "ours")
    write(f"{r}/a.txt", nums(1, 30).replace("\n3\n", "\nTHREE\n").replace("\n20\n", "\ntwenty\n").replace("\n27\n", "\nlater\n"))
    write(f"{r}/fresh.txt", "fresh\n")
    revs = ["HEAD", "HEAD~1", "HEAD~2", "HEAD~3", "HEAD~4", "HEAD~5", "HEAD~6", "HEAD~2^2", "HEAD~1^3", "HEAD^2", "side", "z"]
    return r, revs


# ---------------------------------------------------------------- comparing


def normalize(out, bin_root=None):
    text = out
    if bin_root:
        text = text.replace(bin_root.encode(), b"<REPO>")
    text = re.sub(rb"/rift-undo(-\d+)?/[A-Za-z0-9._-]+", b"/rift-undo/<FILE>", text)
    return text


def word_pairs(kinds, across_note):
    """The (removed, added) line pairs rift marks changed words on, in a
    hunk whose lines are of these KINDS: each change's k-th removed line
    with its k-th added one. ACROSS_NOTE: git's no-newline note is a mark on
    its line and ends nothing (side by side, the new rift); without it, the
    note ends a change's removed lines, so they pair with nothing (b090310)."""
    out, i = [], 0
    while i < len(kinds):
        if kinds[i] != "-":
            i += 1
            continue
        removed, added = [], []
        while i < len(kinds) and (kinds[i] == "-" or (across_note and kinds[i] == "\\")):
            if kinds[i] == "-":
                removed.append(i)
            i += 1
        while i < len(kinds) and (kinds[i] == "+" or (across_note and kinds[i] == "\\")):
            if kinds[i] == "+":
                added.append(i)
            i += 1
        out += list(zip(removed, added))
    return out


def allow_marks(o, n, note):
    """In a diff's or a patch's answer: the pairs only the new rift pairs
    (git's no-newline note between a change's removed and added lines). On
    those lines alone, where the old rift marked no word, the new answer's
    parts are taken back to the old's, so anything else that differs still
    shows; each pair taken back is listed (MARKS). Returns how many lines."""
    def hunk_lists(j):
        if not isinstance(j, dict):
            return []
        if j.get("kind") == "diff":
            return [("", j.get("hunks") or [])]
        if j.get("kind") == "patch":
            return [(f.get("path", ""), f.get("hunks") or []) for f in j.get("files") or [] if isinstance(f, dict)]
        return []

    olds, news = hunk_lists(o), hunk_lists(n)
    taken = 0
    if len(olds) != len(news):
        return 0
    for (_, oh_list), (path, nh_list) in zip(olds, news):
        if len(oh_list) != len(nh_list):
            continue
        for oh, nh in zip(oh_list, nh_list):
            ol, nl = oh.get("lines") or [], nh.get("lines") or []
            kinds = [l.get("kind") for l in nl]
            if len(ol) != len(nl) or kinds != [l.get("kind") for l in ol]:
                continue
            for a, b in sorted(set(word_pairs(kinds, True)) - set(word_pairs(kinds, False))):
                if any(p.get("word") for i in (a, b) for p in ol[i].get("parts") or []):
                    continue
                if all(nl[i].get("parts") == ol[i].get("parts") for i in (a, b)):
                    continue
                marks = lambda l: [p.get("text") for p in l.get("parts") or [] if p.get("word")]
                print(f"MARKS {note}{' ' + path if path else ''}: -{nl[a].get('old')} {marks(nl[a])} | +{nl[b].get('new')} {marks(nl[b])}")
                for i in (a, b):
                    if nl[i].get("parts") != ol[i].get("parts"):
                        nl[i]["parts"] = ol[i]["parts"]
                        taken += 1
    return taken


def strip_allowed(old_out, new_out, note, args=None):
    """The new answer with the allowed newer fields taken out (or mapped back),
    as bytes again, only where the old answer hasn't them: an old rift that
    has them already must answer exactly the same. Returns (old, new) ready
    to compare, and whether the new answer's exit code is to be the old one's
    (a merge's file the old rift didn't list: it refused, the new one
    answers). ARGS, for a read: the command, so a read of a merge can be
    checked against git (allow_merge)."""
    try:
        o = json.loads(old_out)
        n = json.loads(new_out)
    except (json.JSONDecodeError, UnicodeDecodeError):
        return old_out, new_out, False
    changed = False
    old_exit = False
    if old_out != new_out:
        taken = allow_marks(o, n, note)
        if taken:
            allowed_used["marks"] += taken
            changed = True
        merged = allow_merge(o, n, args)
        if merged:
            n, said = merged
            old_exit = n == o
            allowed_used["merge"] += 1
            print(f"MERGE {note}: {said}")
            changed = True

    def fix_error(e, was):
        nonlocal changed
        if isinstance(e, dict) and e.get("code") == "no_commit" and not (isinstance(was, dict) and was.get("code") == "no_commit"):
            m = re.search(r"--rev (\S+)", note)
            rev = m.group(1) if m else "HEAD"
            e["code"] = "no_such_file"
            e["message"] = f"no such commit: {rev}"
            e["help"] = "a commit, a branch or a tag; HEAD is the last commit"
            allowed_used["no_commit"] += 1
            changed = True

    def apply_words(e, was):
        """With --old-git, a refused patch's message is that git's own words."""
        nonlocal changed
        if (OLD_SIDE["git"] and isinstance(e, dict) and isinstance(was, dict) and e.get("code") == was.get("code") == "apply_failed"
                and e.get("help") == was.get("help") and e.get("message") != was.get("message")):
            print(f"APPLY {note}: older {was.get('message')!r} | this {e.get('message')!r}")
            e["message"] = was.get("message")
            allowed_used["apply-words"] += 1
            changed = True

    if isinstance(n, dict) and isinstance(o, dict):
        apply_words(n, o)
        apply_words(n.get("why"), o.get("why"))
    if isinstance(n, dict) and isinstance(o, dict) and note.startswith("grep") and o.get("code") == "git_failed" and n.get("code") == "no_commit":
        allowed_used["grep.no_commit"] += 1
        return old_out, old_out, False
    if isinstance(n, dict):
        was = o if isinstance(o, dict) else {}
        old_roots = was.get("roots") if isinstance(was.get("roots"), list) else []
        for i, root in enumerate(n.get("roots", []) or []):
            if isinstance(root, dict):
                then = old_roots[i] if i < len(old_roots) and isinstance(old_roots[i], dict) else {}
                c, then_c = root.get("commit"), then.get("commit")
                if isinstance(c, dict) and "parent" in c and not (isinstance(then_c, dict) and "parent" in then_c):
                    del c["parent"]
                    allowed_used["commit.parent"] += 1
                    changed = True
                if take_parents(c, then_c, root.get("root")):
                    changed = True
                fix_error(root.get("error"), then.get("error"))
                then_files = then.get("files") if isinstance(then.get("files"), list) else []
                for k, f in enumerate(root.get("files") or []):
                    t = then_files[k] if k < len(then_files) and isinstance(then_files[k], dict) else {}
                    if take_index(f, t):
                        changed = True
        if n.get("kind") == "diff" and take_index(n.get("file"), was.get("file") if isinstance(was.get("file"), dict) else {}):
            changed = True
        if n.get("kind") == "error":
            fix_error(n, was)
        if n.get("kind") == "undone" and "redo" in n and "redo" not in was:
            del n["redo"]
            allowed_used["undo.redo"] += 1
            changed = True
        if n.get("kind") == "error" and str(n.get("message", "")).startswith("no such source:") and n.get("help") != was.get("help"):
            n["help"] = was.get("help")
            allowed_used["help"] += 1
            changed = True
    if not changed:
        return old_out, new_out, False
    dumps = lambda v: json.dumps(v, sort_keys=True, ensure_ascii=False).encode()
    return dumps(o), dumps(n), old_exit


def same(what, old_out, new_out, old_rc, new_rc, bin_roots=(None, None), args=None):
    global compared
    compared += 1
    o = normalize(old_out, bin_roots[0])
    n = normalize(new_out, bin_roots[1])
    if what.startswith("help:") and old_rc == new_rc == 0 and o != n:
        # The usage text names what's new; both still end with the JSON.
        allowed_used["help"] += 1
        n = o
    o, n, old_exit = strip_allowed(o, n, what, args)
    if old_exit and o == n:
        new_rc = old_rc
    if o != n or old_rc != new_rc:
        differences.append((what, old_rc, new_rc, o, n))
        print(f"DIFF  {what}")
        show_diff(o, n)
    return o == n


def show_diff(o, n):
    try:
        oj, nj = json.loads(o), json.loads(n)
        oj, nj = json.dumps(oj, indent=1, sort_keys=True).split("\n"), json.dumps(nj, indent=1, sort_keys=True).split("\n")
    except (json.JSONDecodeError, UnicodeDecodeError):
        oj, nj = o.split(b"\n"), n.split(b"\n")
    import difflib
    for line in list(difflib.unified_diff([str(x) for x in oj], [str(x) for x in nj], "old", "new", lineterm="", n=1))[:40]:
        print(f"      {line}")


# ---------------------------------------------------------------- merges

# How rift reads one file's diff (scan.rs file_diff_args), but as git diff of
# a merge's first parent and the merge: what a merge is shown as.
SHOW_FLAGS = ["--inter-hunk-context=0", "-M", "--no-ext-diff", "--no-textconv", "--no-color", "--src-prefix=a/", "--dst-prefix=b/"]


def opt(args, name, default=None):
    return args[args.index(name) + 1] if name in args and args.index(name) + 1 < len(args) else default


def merge_of(args):
    """For a read of one commit (--source show, one --root) that is a merge:
    (the repository's top, the merge's id, its first parent's id, how many
    parents it has); else None."""
    if not args or args[0] not in ("scan", "diff", "grep") or opt(args, "--source") != "show":
        return None
    roots = [args[i + 1] for i, a in enumerate(args[:-1]) if a == "--root"]
    if len(roots) != 1:
        return None
    ids = git(roots[0], "rev-list", "--parents", "-n", "1", opt(args, "--rev", "HEAD"), check=False).split()
    if len(ids) < 3:
        return None
    top = git(roots[0], "rev-parse", "--show-toplevel").strip()
    return top, ids[0], ids[1], len(ids) - 1


def first_parent_files(top, rev, parent):
    """A commit's files against PARENT as rift lists a commit's files, from
    git's own diff of the two (git diff, not git show)."""
    stats = {}
    fields = git(top, "diff", "-M", "--numstat", "-z", parent, rev).split("\0")
    i = 0
    while i < len(fields):
        f = fields[i]
        i += 1
        if not f:
            continue
        add, dele, path = f.split("\t", 2)
        if not path:
            path = fields[i + 1]
            i += 2
        stats[path] = (0 if add == "-" else int(add), 0 if dele == "-" else int(dele), add == "-")
    files = []
    fields = git(top, "diff", "-M", "--name-status", "-z", parent, rev).split("\0")
    i = 0
    while i < len(fields):
        code = fields[i]
        i += 1
        if not code:
            continue
        if code[0] in "RC":
            old, path = fields[i], fields[i + 1]
            i += 2
        else:
            old, path = None, fields[i]
            i += 1
        add, dele, binary = stats.get(path, (0, 0, False))
        files.append({"path": path, "old_path": old, "status": {"C": "A", "T": "M"}.get(code[0], code[0]), "add": add, "del": dele,
                      "binary": binary, "untracked": False, "conflict": False, "staged": False, "todo": False,
                      "changed": None, "reviewed": None, "index": None})
    return sorted(files, key=lambda f: f["path"])


def first_parent_patch(top, rev, parent, path, old, context):
    paths = [f":(literal){path}"] + ([f":(literal){old}"] if old else [])
    return git(top, "diff", f"-U{context}", *SHOW_FLAGS, parent, rev, "--", *paths, binary=True).decode("utf-8", "replace")


def patch_by_file(diff):
    """A whole diff's hunks by file (the new path, or the old one for a file
    it deletes), each line (kind, old number, new number, text)."""
    out, path, old_path = {}, None, None
    lines = diff.split(b"\n")
    i = 0
    while i < len(lines):
        line = lines[i]
        i += 1
        if line.startswith(b"diff --git "):
            path = old_path = None
        elif line.startswith(b"--- "):
            old_path = None if line[4:] == b"/dev/null" else line[6:].decode()
        elif line.startswith(b"+++ "):
            path = old_path if line[4:] == b"/dev/null" else line[6:].decode()
        elif line.startswith(b"@@") and path:
            m = re.match(rb"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", line)
            ro, rn = int(m[2]) if m[2] is not None else 1, int(m[4]) if m[4] is not None else 1
            o, n = int(m[1]) + (ro == 0), int(m[3]) + (rn == 0)
            while (ro or rn) and i < len(lines):
                kind, text = lines[i][:1], lines[i][1:].removesuffix(b"\r").decode("utf-8", "replace")
                i += 1
                if kind == b"-":
                    out.setdefault(path, []).append(("-", o, None, text))
                    o, ro = o + 1, ro - 1
                elif kind == b"+":
                    out.setdefault(path, []).append(("+", None, n, text))
                    n, rn = n + 1, rn - 1
                elif kind == b" ":
                    out.setdefault(path, []).append((" ", o, n, text))
                    o, n, ro, rn = o + 1, n + 1, ro - 1, rn - 1
    return out


def first_parent_grep(top, rev, parent, args):
    """What rift grep must find in a merge: the lines its first-parent diff
    adds (with --all every line it shows, each with its side) that have the
    text, smart case, by path and line."""
    text = opt(args, "--find", "")
    every = "--all" in args
    context = f"-U{opt(args, '--context', '3')}" if every else "-U0"
    diff = git(top, "diff", "--no-color", "--no-ext-diff", "--no-textconv", context, "--inter-hunk-context=0",
               "--src-prefix=a/", "--dst-prefix=b/", "-M", parent, rev, binary=True)
    exact = any(c.isupper() for c in text)
    has = (lambda line: text in line) if exact else (lambda line: text.lower() in line.lower())
    found = []
    for path, lines in patch_by_file(diff).items():
        for kind, o, n, line in lines:
            if (every or kind == "+") and has(line):
                found.append((path, o if kind == "-" else n, kind, line))
    rank = {"-": 0, "+": 1, " ": 2}
    found.sort(key=lambda x: (x[0], x[1], rank[x[2]], x[3]))
    places = []
    root = os.path.realpath(opt(args, "--root"))
    for path, n, kind, line in found[:1000]:
        p = {"root": root, "top": os.path.realpath(top), "file": path, "lines": [n, n], "note": line.strip()[:200]}
        if every:
            p["side"] = kind
        places.append(p)
    return places, len(found) > 1000


def allow_merge(o, n, args):
    """A read of a merge (merge_of): the new rift reads it against its first
    parent, the old one took git's combined diff (no hunks, and only the
    files that differ from every parent). The new answer must be git's own
    diff of the first parent and the merge: then what it says about the
    merge's files, hunks and finds is taken back to the old answer's, so
    anything else that differs still shows. Returns (new answer, a line
    saying what was allowed) or None."""
    m = merge_of(args)
    if m is None or not isinstance(n, dict):
        return None
    top, rev, parent, count = m
    if n.get("kind") == "scan":
        roots, was = n.get("roots") or [], (o.get("roots") or []) if isinstance(o, dict) else []
        if len(roots) != 1 or len(was) != 1 or not isinstance(roots[0], dict) or not isinstance(was[0], dict):
            return None
        want = first_parent_files(top, rev, parent)
        if roots[0].get("files") != want:
            return None
        if roots[0].get("add") != sum(f["add"] for f in want) or roots[0].get("del") != sum(f["del"] for f in want):
            return None
        if all(roots[0].get(k) == was[0].get(k) for k in ("files", "add", "del")):
            return None
        said = f"{count} parents, files {[f['path'] for f in was[0].get('files') or []]} (old) | {[f['path'] for f in want]} (new)"
        for k in ("files", "add", "del"):
            roots[0][k] = was[0].get(k)
        return n, said
    if n.get("kind") == "diff":
        f = n.get("file") or {}
        want_file = next((x for x in first_parent_files(top, rev, parent) if x["path"] == opt(args, "--path")), None)
        if f != want_file:
            return None
        patch = first_parent_patch(top, rev, parent, f["path"], f.get("old_path"), opt(args, "--context", "3"))
        lines = [(l["kind"], l["old"], l["new"], l["text"]) for h in n.get("hunks") or [] for l in h["lines"] if l["kind"] != "\\"]
        if n.get("patch") != patch or lines != patch_by_file(patch.encode()).get(f["path"], []):
            return None
        heads = [l.removesuffix("\r") for l in patch.split("\n") if l.startswith("@@")]
        if [h["header"] for h in n.get("hunks") or []] != heads or (heads and n.get("binary")):
            return None
        said = f"{count} parents, {f['path']}: {len(heads)} hunks, +{f['add']} -{f['del']} (new); old: " + (
            f"{len((o or {}).get('hunks') or [])} hunks" if isinstance(o, dict) and o.get("kind") == "diff" else (o or {}).get("message", "?"))
        if isinstance(o, dict) and o.get("kind") == "error":
            return json.loads(json.dumps(o)), said
        keys = ("file", "patch", "hunks", "binary", "truncated")
        if isinstance(o, dict) and all(n.get(k) == o.get(k) for k in keys):
            return None
        for k in keys:
            n[k] = (o or {}).get(k)
        return n, said
    if n.get("kind") == "places":
        places, more = first_parent_grep(top, rev, parent, args)
        if n.get("places") != places or n.get("more") != more:
            return None
        if isinstance(o, dict) and (o.get("places"), o.get("more")) == (places, more):
            return None
        said = f"{count} parents, grep {opt(args, '--find')!r}{' --all' if '--all' in args else ''}: {len((o or {}).get('places') or [])} (old) | {len(places)} (new)"
        n["places"], n["more"] = (o or {}).get("places"), (o or {}).get("more")
        return n, said
    return None


def take_parents(c, then, root):
    """The commit's `parents` taken out of the new answer when the old one
    hasn't it, if it is what git says: how many parents the commit has."""
    if not isinstance(c, dict) or "parents" not in c or (isinstance(then, dict) and "parents" in then):
        return False
    ids = git(root, "rev-list", "--parents", "-n", "1", c.get("id") or "HEAD", check=False).split() if root else []
    if not ids or ids[0] != c.get("id") or c["parents"] != len(ids) - 1:
        return False
    del c["parents"]
    allowed_used["commit.parents"] += 1
    return True


def take_index(f, then):
    """A file's `index` taken out of the new answer when the old one hasn't
    it, if it has the form git's ids have (null for an untracked file and a
    conflict): what it says is checked against git itself by read_cmds."""
    if not isinstance(f, dict) or "index" not in f or (isinstance(then, dict) and "index" in then):
        return False
    v = f["index"]
    if v is not None and not (isinstance(v, str) and re.fullmatch(r"[0-9a-f]{40}([0-9a-f]{24})?", v)):
        return False
    if (f.get("untracked") or f.get("conflict")) and v is not None:
        return False
    del f["index"]
    allowed_used["index"] += 1
    return True


def status_ids(root):
    """Each changed path's index object as git's own status gives it (its hI,
    read here, not by rift), as (path, id) pairs: None for an untracked file
    and a conflict. None when ROOT isn't in a repository."""
    top = git(root, "rev-parse", "--show-toplevel", check=False).strip()
    if not top:
        return None
    fields = git(top, "status", "--porcelain=v2", "-z", "-uall", check=False).split("\0")
    pairs, i = [], 0
    while i < len(fields):
        f = fields[i]
        i += 1
        if f.startswith("1 "):
            p = f.split(" ", 8)
            pairs.append((p[8], p[7]))
        elif f.startswith("2 "):
            p = f.split(" ", 9)
            pairs.append((p[9], p[7]))
            i += 1
        elif f.startswith("u "):
            pairs.append((f.split(" ", 10)[10], None))
        elif f.startswith("? "):
            pairs.append((f[2:], None))
    return pairs


def check_index(what, args, out):
    """The new rift's `index` for every file a read lists (scan) or reads
    (diff), against git's own status of the same repository right after: a
    commit's own files have none."""
    try:
        j = json.loads(out)
    except (json.JSONDecodeError, UnicodeDecodeError):
        return
    if not isinstance(j, dict):
        return
    show = "--source" in args and args[args.index("--source") + 1] == "show"
    files = []
    if j.get("kind") == "scan":
        for root in j.get("roots") or []:
            if isinstance(root, dict) and root.get("repo"):
                files += [(root.get("given") or root["root"], f) for f in root.get("files") or []]
    elif j.get("kind") == "diff" and isinstance(j.get("file"), dict):
        files = [(args[args.index("--root") + 1], j["file"])]
    asked = {}
    global compared
    for root, f in files:
        compared += 1
        index_checked["files"] += 1
        if show:
            ok = "index" in f and f["index"] is None
        else:
            if root not in asked:
                asked[root] = status_ids(root) or []
            ok = (f.get("path"), f.get("index", "<missing>")) in asked[root]
        if f.get("index") is None:
            index_checked["null"] += 1
        else:
            index_checked["ids"].add(f["index"])
        if not ok:
            differences.append((f"{what}: {f.get('path')}'s index", 0, 0, b"", json.dumps(f).encode()))
            print(f"DIFF  {what}: {f.get('path')}'s index is {f.get('index', '<missing>')!r}, git's status says {[p for p in asked.get(root, []) if p[0] == f.get('path')]!r}")


def read_cmds(old, new, what, args):
    orc, oout = run(old, args)
    nrc, nout = run(new, args)
    same(f"{what}: rift {' '.join(args)}", oout, nout, orc, nrc, args=args)
    if args[0] in ("scan", "diff") and nrc == 0:
        check_index(f"{what}: rift {' '.join(args)}", args, nout)
    return oout


def tree_state(r):
    """Every file's bytes and mode, the index, and the status."""
    state = {}
    for base, dirs, files in os.walk(r):
        dirs[:] = [d for d in dirs if d != ".git"]
        for f in files:
            p = os.path.join(base, f)
            rel = os.path.relpath(p, r)
            st = os.lstat(p)
            if stat.S_ISLNK(st.st_mode):
                state[rel] = ("link", os.readlink(p))
            else:
                state[rel] = ("file", oct(st.st_mode & 0o777), hashlib.sha1(open(p, "rb").read()).hexdigest())
    if os.path.isdir(os.path.join(r, ".git")) or os.path.isfile(os.path.join(r, ".git")):
        state["<index>"] = git(r, "ls-files", "-s", "-z", check=False)
        state["<status>"] = git(r, "status", "--porcelain=v2", "-z", "-uall", check=False)
        state["<cached>"] = git(r, "diff", "--cached", "--no-color", check=False)
    return state


def mutating(old, new, src_repo, what, steps, tmp):
    """STEPS: a list of rift arg lists (with "<REPO>" for the copy's path);
    each binary runs them in order on its own fresh copy."""
    outs = {}
    states = {}
    roots = {}
    for name, b in (("old", old), ("new", new)):
        copy = os.path.join(tmp, "copies", name, os.path.basename(src_repo))
        if os.path.exists(os.path.dirname(copy)):
            shutil.rmtree(os.path.dirname(copy))
        os.makedirs(os.path.dirname(copy))
        shutil.copytree(src_repo, copy, symlinks=True)
        copy = os.path.realpath(copy)
        roots[name] = copy
        results = []
        undo = None
        for step in steps:
            args = [a.replace("<REPO>", copy) for a in step]
            if "<UNDO>" in args:
                if undo is None:
                    results.append((-9, b"no undo to use"))
                    continue
                args = [undo if a == "<UNDO>" else a for a in args]
            rc, out = run(b, args)
            try:
                j = json.loads(out)
                # (A redo isn't picked up: the old rift has none to compare.)
                if isinstance(j, dict) and isinstance(j.get("undo"), str):
                    undo = j["undo"]
            except (json.JSONDecodeError, UnicodeDecodeError):
                pass
            results.append((rc, out))
        outs[name] = results
        states[name] = tree_state(copy)
    for i, step in enumerate(steps):
        (orc, oout), (nrc, nout) = outs["old"][i], outs["new"][i]
        same(f"{what} step {i + 1}: rift {' '.join(step)}", oout, nout, orc, nrc, (roots["old"], roots["new"]))
    global compared
    compared += 1
    if states["old"] != states["new"]:
        differences.append((f"{what}: the files or the index differ after", 0, 0, b"", b""))
        print(f"DIFF  {what}: the files or the index differ after")
        for k in sorted(set(states["old"]) | set(states["new"])):
            if states["old"].get(k) != states["new"].get(k):
                print(f"      {k}: old={states['old'].get(k)!r} new={states['new'].get(k)!r}"[:400])


# ---------------------------------------------------------------- line picks inside a change

# The diff options rift reads with (review.rs DIFF): no context, so each hunk
# is one change, and nearby changes in hunks of their own whatever a
# repository's diff.interHunkContext says.
U0 = ["--no-color", "--no-ext-diff", "--no-textconv", "-U0", "--inter-hunk-context=0", "--src-prefix=a/", "--dst-prefix=b/"]


def u0_hunks(diff):
    """One file's -U0 diff, as git wrote it: its hunks, each with its starts,
    its counts and its lines, every line {kind, old, new, text, last} (last:
    git's "\\ No newline at end of file" follows it)."""
    hunks = []
    lines = diff.split(b"\n")
    i = 0
    while i < len(lines):
        m = re.match(rb"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", lines[i])
        i += 1
        if not m:
            continue
        ro = int(m[2]) if m[2] is not None else 1
        rn = int(m[4]) if m[4] is not None else 1
        # A range of no lines starts after the line it names.
        o, n = int(m[1]) + (ro == 0), int(m[3]) + (rn == 0)
        h = {"old_start": o, "old_lines": ro, "new_start": n, "new_lines": rn, "lines": []}
        while (ro or rn) and i < len(lines):
            line, kind = lines[i], lines[i][:1]
            i += 1
            if kind == b"\\" and h["lines"]:
                h["lines"][-1]["last"] = True
            elif kind == b"-":
                h["lines"].append({"kind": "-", "old": o, "new": None, "text": line[1:], "last": False})
                o, ro = o + 1, ro - 1
            elif kind == b"+":
                h["lines"].append({"kind": "+", "old": None, "new": n, "text": line[1:], "last": False})
                n, rn = n + 1, rn - 1
            elif kind == b" ":
                h["lines"].append({"kind": " ", "old": o, "new": n, "text": line[1:], "last": False})
                o, n, ro, rn = o + 1, n + 1, ro - 1, rn - 1
            else:
                break
        if i < len(lines) and lines[i][:1] == b"\\" and h["lines"]:
            h["lines"][-1]["last"] = True
            i += 1
        hunks.append(h)
    return hunks


def side_by_side(lines):
    """A hunk's lines as Rift's side by side pairs them (rift.js sideBySide()):
    each run of removed lines beside the added lines right after it, the k-th
    with the k-th, a longer run's last lines beside nothing (None), and an
    unchanged line beside itself. git's no-newline note is a mark on its line
    here, not a line between the runs."""
    out, i = [], 0
    while i < len(lines):
        if lines[i]["kind"] == " ":
            out.append((lines[i], lines[i]))
            i += 1
            continue
        removed, added = [], []
        while i < len(lines) and lines[i]["kind"] == "-":
            removed.append(lines[i])
            i += 1
        while i < len(lines) and lines[i]["kind"] == "+":
            added.append(lines[i])
            i += 1
        for k in range(max(len(removed), len(added))):
            out.append((removed[k] if k < len(removed) else None, added[k] if k < len(added) else None))
    return out


def changes_of(hunks):
    """Every change in HUNKS, as (its hunk, its lines): a run of removed lines
    and the added ones right after them."""
    out = []
    for h in hunks:
        lines, i = h["lines"], 0
        while i < len(lines):
            if lines[i]["kind"] == " ":
                i += 1
                continue
            start = i
            while i < len(lines) and lines[i]["kind"] == "-":
                i += 1
            while i < len(lines) and lines[i]["kind"] == "+":
                i += 1
            out.append((h, lines[start:i]))
    return out


def design(base, hunks, chosen, forward):
    """What the design leaves when the lines whose ids are in CHOSEN are
    picked: forward, BASE is the old side and the picked changes are made
    (staging); else BASE is the new side and they're taken back out
    (unstaging, throwing away). Pair by pair, BASE's own line comes first,
    kept unless it's picked, then the other side's line, put in if it's
    picked. Every line keeps its bytes; the last one ends with a newline only
    when the line it is had one."""
    ends = base.endswith(b"\n")
    have = (base[:-1] if ends else base).split(b"\n") if base else []
    start, count = ("old_start", "old_lines") if forward else ("new_start", "new_lines")
    out, at = [], 1
    for h in hunks:
        while at < h[start] and at <= len(have):
            out.append((have[at - 1], at < len(have) or ends))
            at += 1
        for r, a in side_by_side(h["lines"]):
            if r is a:
                out.append((r["text"], not r["last"]))
                continue
            mine, theirs = (r, a) if forward else (a, r)
            if mine is not None and id(mine) not in chosen:
                out.append((mine["text"], not mine["last"]))
            if theirs is not None and id(theirs) in chosen:
                out.append((theirs["text"], not theirs["last"]))
        at = h[start] + h[count]
    while at <= len(have):
        out.append((have[at - 1], at < len(have) or ends))
        at += 1
    return b"".join(text + (b"\n" if i + 1 < len(out) or nl else b"") for i, (text, nl) in enumerate(out))


def spans_have(hunks, n, side):
    """Whether HUNKS remove (side "old") or add (side "new") line N."""
    return any(h[f"{side}_lines"] > 0 and h[f"{side}_start"] <= n < h[f"{side}_start"] + h[f"{side}_lines"] for h in hunks)


def old_to_new(hunks, n):
    by = sum(h["new_lines"] - h["old_lines"] for h in hunks if n >= h["old_start"] + h["old_lines"])
    return max(1, n + by)


def new_to_old(hunks, n):
    by = sum(h["new_lines"] - h["old_lines"] for h in hunks if n >= h["new_start"] + h["new_lines"])
    return max(1, n - by)


def picked_lines(cmd, source, picks, a, b):
    """The diff CMD works on (B, the index against the file, for stage and
    discard; A, the last commit against the index, for unstage) and the ids
    of its lines PICKS name, numbered as protocol.md says --lines numbers them
    for SOURCE. A line already the way it's asked for is left out."""
    olds, news = set(), set()
    if cmd == "unstage":
        for sign, n in picks:
            if sign == "-":
                olds.add(n)
            elif source == "staged":
                news.add(n)
            elif not spans_have(b, n, "new"):
                news.add(new_to_old(b, n))
        target = a
    else:
        for sign, n in picks:
            if sign == "+":
                news.add(n)
            elif source == "todo":
                olds.add(n)
            elif not spans_have(a, n, "old"):
                olds.add(old_to_new(a, n))
        target = b
    ids = {id(l) for h in target for l in h["lines"]
           if (l["kind"] == "-" and l["old"] in olds) or (l["kind"] == "+" and l["new"] in news)}
    return target, ids


def nums(spec):
    """A file's bytes from "1-39 400 41": each word a line, A-B the lines A to
    B, each one's text its number."""
    out = []
    for w in spec.split():
        a, _, b = w.partition("-")
        out += [str(i) for i in range(int(a), int(b) + 1)] if b else [w]
    return "".join(f"{x}\n" for x in out).encode()


# Each: a name, f.txt at the last commit, in the index (None: as committed;
# then a copy with all of it staged is made too, for unstaging), on disk, and
# the repository's own git config.
PICK_REPOS = [
    # The bug as found: 40-42 became 400, 410, 420 (40|400, 41|410, 42|420).
    ("pairs", nums("1-45"), None, nums("1-39 400 410 420 43-45"), {}),
    # Three removed, two added: 12 beside nothing.
    ("three-two", nums("1-20"), None, nums("1-9 100 110 13-20"), {}),
    # Two removed, three added: 120 beside nothing.
    ("two-three", nums("1-20"), None, nums("1-9 100 110 120 12-20"), {}),
    # Several lines beside nothing, each way.
    ("four-one", nums("1-20"), None, nums("1-9 100 14-20"), {}),
    ("one-three", nums("1-20"), None, nums("1-9 100 110 120 11-20"), {}),
    # Two changes: picks that take one whole and none of the other split nothing.
    ("two-changes", nums("1-20"), None, nums("1-3 40 5-9 100 110 12-20"), {}),
    # Nearby changes with diff.interHunkContext set in the repository: git's
    # own -U0 diff writes them as one hunk with the unchanged lines between
    # them (b090310 reads that), rift asks for hunks of their own: 3 went,
    # 6-7 became 60, 9 became 90.
    ("one-hunk", nums("1-12"), None, nums("1 2 4 5 60 8 90 10-12"), {"diff.interHunkContext": "3"}),
    # The last line had no newline (git's note sits between the runs).
    ("open-end", b"1\n2\n3\n4", None, b"1\n2\n30\n40\n50\n", {}),
    # The new last line has none.
    ("open-end-new", b"1\n2\n3\n4\n", None, b"1\n2\n30\n40", {}),
    ("crlf", b"a\r\nb\r\nc\r\nd\r\n", None, b"a\r\nB\r\nC\r\nd\r\n", {}),
    # A mix of endings git doesn't convert, changed next to each kind, and
    # lines taken out at the top, in the middle and at the end: every line
    # put back is the index's own bytes, on both rifts.
    ("mixed", b"a\r\nb\nc\r\nd\ne\r\nf\n", None, b"a\r\nB\r\nc\r\nD\ne\r\nF\r\n", {}),
    ("mixed-gone", b"a\r\nb\nc\r\nd\ne\r\n", None, b"a\r\nc\r\ne\r\n", {}),
    ("crlf-gone", b"a\r\nb\r\nc\r\nd\r\ne\r\n", None, b"b\r\nc\r\nE\r\n", {}),
    # 10's change staged, 11 and 12's not: the diffs stage and unstage work on
    # aren't the one the panel shows.
    ("partly-staged", nums("1-20"), nums("1-9 100 11-20"), nums("1-9 100 110 120 13-20"), {}),
]


def pick_repo(tmp, name, head, index, now, config):
    r = os.path.join(tmp, "picks", name)
    os.makedirs(r)
    git(r, "init", "-q", "-b", "main", ".")
    for key, value in config.items():
        git(r, "config", key, value)
    write(f"{r}/f.txt", head)
    git(r, "add", "-A")
    git(r, "commit", "-qm", "first")
    if index is not None:
        write(f"{r}/f.txt", index)
        git(r, "add", "f.txt")
    write(f"{r}/f.txt", now)
    return os.path.realpath(r)


def real_git():
    """The git the picks read their copies with, many at once: on macOS the
    one behind Apple's /usr/bin/git stub, which looks its folder up on every
    call (slow, and far slower many at a time), as rift itself does."""
    if sys.platform == "darwin":
        r = subprocess.run(["xcrun", "--find", "git"], capture_output=True, text=True)
        if r.returncode == 0 and os.path.exists(r.stdout.strip()):
            return r.stdout.strip()
    return shutil.which("git") or "git"


PICK_GIT = real_git()


def pick_state(r):
    """f.txt on disk (its bytes and mode) and its index entry (mode, blob id)."""
    with open(f"{r}/f.txt", "rb") as fh:
        data = fh.read()
    entry = subprocess.run([PICK_GIT, "ls-files", "-s", "-z", "--", "f.txt"], cwd=r, env=ENV, capture_output=True).stdout
    return (data, oct(os.lstat(f"{r}/f.txt").st_mode & 0o777), entry)


def blob_id(data):
    """The id git gives a blob of these bytes."""
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def index_bytes(r):
    return subprocess.run([PICK_GIT, "cat-file", "blob", ":f.txt"], cwd=r, env=ENV, capture_output=True).stdout


def region(a, b):
    """Where texts A and B differ, with a line around it, as words (a line
    that ends with no newline says so)."""
    la, lb = a.split(b"\n"), b.split(b"\n")
    p = 0
    while p < min(len(la), len(lb)) and la[p] == lb[p]:
        p += 1
    s = 0
    while s < min(len(la), len(lb)) - p and la[-1 - s] == lb[-1 - s]:
        s += 1

    def words(ls):
        hi = min(len(ls), len(ls) - s + 1)
        part = [l.decode("utf-8", "replace").replace("\r", "\\r") for l in ls[max(0, p - 1):hi]]
        if hi == len(ls):
            # The last piece is what follows the last newline: nothing, or a
            # line with no newline.
            tail = part.pop() if part else ""
            if tail:
                part.append(tail + " (no newline)")
        return " ".join(part)

    return words(la), words(lb)


def spec_of(picks):
    return ",".join(f"{sign}{n}" for sign, n in picks)


def change_name(lines):
    """A change's lines as --lines writes them: "-40:42,+40:42" (the diff
    the command works on numbers them)."""
    out = []
    for sign, key in (("-", "old"), ("+", "new")):
        ns = [l[key] for l in lines if l["kind"] == sign]
        if ns:
            out.append(f"{sign}{ns[0]}" if len(ns) == 1 else f"{sign}{ns[0]}:{ns[-1]}")
    return ",".join(out)


def pick_cases(tmp):
    """Every case: a repository, the command, the source, the picks (every
    set of the changed lines the source shows), what the design leaves, and
    which changes the picks split."""
    cases = []
    for name, head, index, now, config in PICK_REPOS:
        plain = pick_repo(tmp, name, head, index, now, config)
        cmds = [("discard", "diff", plain), ("stage", "diff", plain)]
        if index is None:
            cmds.append(("unstage", "diff", pick_repo(tmp, f"{name}-added", head, now, now, config)))
        else:
            cmds += [("unstage", "diff", plain), ("unstage", "staged", plain), ("discard", "todo", plain), ("stage", "todo", plain)]
        for cmd, source, r in cmds:
            a = u0_hunks(git(r, "diff", "--cached", "-M", "HEAD", *U0, "--", "f.txt", binary=True))
            b = u0_hunks(git(r, "diff", *U0, "--", "f.txt", binary=True))
            c = u0_hunks(git(r, "diff", "-M", "HEAD", *U0, "--", "f.txt", binary=True))
            view = {"diff": c, "todo": b, "staged": a}[source]
            state = pick_state(r)
            disk, index_now = state[0], index_bytes(r)
            changed = [l for h in view for l in h["lines"] if l["kind"] in "+-"]
            for k in range(1, len(changed) + 1):
                for subset in itertools.combinations(changed, k):
                    picks = [(l["kind"], l["old"] if l["kind"] == "-" else l["new"]) for l in subset]
                    target, ids = picked_lines(cmd, source, picks, a, b)
                    if cmd == "discard":
                        expect = (design(disk, target, ids, False), index_now)
                    else:
                        expect = (disk, design(index_now, target, ids, cmd == "stage"))
                    split = [ch for _, ch in changes_of(target) if 0 < sum(id(l) in ids for l in ch) < len(ch)]
                    why = "; ".join(f"{sum(id(l) in ids for l in ch)} of the {len(ch)} lines of the change {change_name(ch)}"
                                    for ch in split)
                    args = ["stage" if cmd == "unstage" else cmd, "--root", "<REPO>", "--path", "f.txt", "--lines", spec_of(picks)]
                    if cmd == "unstage":
                        args.append("--unstage")
                    if source != "diff":
                        args += ["--source", source]
                    cases.append({"name": os.path.basename(r), "cmd": cmd, "source": source, "repo": r, "args": args,
                                  "state": state, "expect": expect, "why": why})
    return cases


def run_pick(old, new, case, tmp, k, env):
    """CASE on fresh copies, one per binary: what it answered and left, then
    what its undo answered and left. The index's bytes come along when the
    two differ, or the new one isn't the design's."""
    out = {}
    for name, b in (("old", old), ("new", new)):
        copy = os.path.join(tmp, "pick-copies", f"{k}-{name}")
        shutil.copytree(case["repo"], copy, symlinks=True)
        copy = os.path.realpath(copy)
        rc, answer = run(b, [copy if a == "<REPO>" else a for a in case["args"]], env)
        out[name] = {"copy": copy, "rc": rc, "answer": answer, "after": pick_state(copy)}
    o, n = out["old"], out["new"]
    n["design"] = n["after"][0] == case["expect"][0] and n["after"][2] == entry_for(case["state"][2], case["expect"][1])
    for side in out.values():
        if o["after"] != n["after"] or not n["design"]:
            side["index"] = index_bytes(side["copy"])
        try:
            undo = json.loads(side["answer"]).get("undo")
        except (json.JSONDecodeError, UnicodeDecodeError, AttributeError):
            undo = None
        side["urc"], side["uanswer"], side["back"] = None, None, side["after"]
        if isinstance(undo, str):
            side["urc"], side["uanswer"] = run(old if side is o else new, ["undo", "--root", side["copy"], "--undo", undo], env)
            side["back"] = pick_state(side["copy"])
        shutil.rmtree(side["copy"], ignore_errors=True)
    return out


def entry_for(entry, data):
    """ENTRY (git ls-files -s -z) with its blob the one these bytes make."""
    head, tab, rest = entry.partition(b"\t")
    mode, _, stage = head.split(b" ")
    return mode + b" " + blob_id(data).encode() + b" " + stage + tab + rest


def picks_section(old, new, tmp):
    """Every case of pick_cases() on both binaries: the answers and the undos
    byte for byte, and each undo putting everything back; the new rift's file
    and index exactly the design's; and the two binaries' files and index the
    same, unless the picks split a change (listed as SPLIT, with what each
    left)."""
    global compared
    cases = pick_cases(tmp)
    env = {**ENV, "TMPDIR": os.path.join(tmp, "rift-tmp")}
    os.makedirs(env["TMPDIR"])
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 2)) as pool:
        results = list(pool.map(lambda kc: run_pick(old, new, kc[1], tmp, kc[0], env), enumerate(cases)))
    tally = {}
    for case, res in zip(cases, results):
        o, n = res["old"], res["new"]
        what = f"picks {case['name']}: rift {' '.join(case['args'])}"
        row = tally.setdefault((case["name"], case["cmd"], case["source"]), [0, 0, 0])
        row[0] += 1
        same(what, o["answer"], n["answer"], o["rc"], n["rc"], (o["copy"], n["copy"]))
        if o["uanswer"] is not None or n["uanswer"] is not None:
            same(f"{what}, then its undo", o["uanswer"] or b"", n["uanswer"] or b"", o["urc"], n["urc"], (o["copy"], n["copy"]))
        for side, got in (("old", o), ("new", n)):
            compared += 1
            if got["back"] != case["state"]:
                differences.append((f"{what}: the {side} rift's undo didn't put it all back", 0, 0, b"", b""))
                print(f"DIFF  {what}: the {side} rift's undo didn't put it all back")
        # What the file or the index holds after, as words.
        which = "the file" if case["cmd"] == "discard" else "the index"
        held = lambda side: side["after"][0] if case["cmd"] == "discard" else side.get("index", b"")
        compared += 1
        if not n["design"]:
            differences.append((f"{what}: the new rift isn't what the design says", 0, 0, b"", b""))
            want = case["expect"][0] if case["cmd"] == "discard" else case["expect"][1]
            print(f"DIFF  {what}: the new rift isn't what the design says ({which})")
            print("      design: {}\n      new:    {}".format(*region(want, held(n))))
        compared += 1
        if o["after"] == n["after"]:
            row[1] += 1
        elif case["why"]:
            row[2] += 1
            allowed_used["split"] += 1
            was, now = region(held(o), held(n))
            print(f"SPLIT {case['name']}: {' '.join(case['args'][:1] + case['args'][5:])} picks {case['why']}: "
                  f"{which} {was} (old) | {now} (new, the design's)")
        else:
            differences.append((f"{what}: the files or the index differ, and the picks split no change", 0, 0, b"", b""))
            print(f"DIFF  {what}: the files or the index differ, and the picks split no change")
    print(f"\nline picks inside a change: {len(cases)} cases, the new rift's file and index the design's in each; "
          "by repository and command, how many the old rift left the same, and how many otherwise because the picks split a change")
    for (name, cmd, source), (cases_n, alike, split) in tally.items():
        print(f"  {name:<20} {cmd:<8} --source {source:<7} {cases_n:4} cases, {alike:4} the same, {split:4} split a change")


# ---------------------------------------------------------------- the runs


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--old", required=True)
    ap.add_argument("--new", required=True)
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--old-git", help="a git program for the old binary to run, first on its PATH (with --old and --new the same build: what that git changes)")
    a = ap.parse_args()
    old, new = os.path.abspath(a.old), os.path.abspath(a.new)
    tmp = tempfile.mkdtemp(prefix="rift-compare.")
    if a.old_git:
        # The old side by a path of its own, so the same build can be both.
        os.makedirs(os.path.join(tmp, "old-side", "home"))
        shutil.copy2(old, os.path.join(tmp, "old-side", "rift"))
        old = os.path.join(tmp, "old-side", "rift")
        OLD_SIDE.update(bin=old, git=os.path.dirname(os.path.abspath(a.old_git)), home=os.path.join(tmp, "old-side", "home"))
        print(f"the old binary runs {subprocess.run([a.old_git, '--version'], capture_output=True, text=True).stdout.strip()}")
    try:
        api = make_api(tmp)
        initial = make_initial(tmp)
        conflict = make_conflict(tmp)
        history, wt = make_history(tmp)
        plain = make_plain(tmp)
        big = make_grep_big(tmp)
        merges, merge_revs = make_merges(tmp)
        link = os.path.join(tmp, "via-link")
        os.symlink(api, link)
        sub = os.path.join(history, "sub", "deep")
        nope = os.path.join(tmp, "nope")

        sources = [[], ["--source", "todo"], ["--source", "show"], ["--source", "show", "--rev", "HEAD~1"],
                   ["--source", "show", "--rev", "HEAD~9"], ["--source", "show", "--rev", "nosuchrev"]]
        repos = {"api": api, "initial": initial, "conflict": conflict, "history": history, "worktree": wt,
                 "plain": plain, "sub": sub, "link": link + "/", "big": big, "merges": merges}

        # scan: every repo, every source, and all at once.
        for name, r in repos.items():
            for src in sources:
                read_cmds(old, new, name, ["scan", "--root", r, *src])
        for src in sources:
            read_cmds(old, new, "many roots", ["scan", "--root", api, "--root", plain, "--root", nope, "--root", sub, "--root", wt, *src])
        read_cmds(old, new, "no root", ["scan"])
        read_cmds(old, new, "a file as root", ["scan", "--root", f"{api}/keep.txt"])

        # diff: every file every source lists, with the switches.
        for name, r in repos.items():
            for src in sources[:4]:
                out = run(new, ["scan", "--root", r, *src])[1]
                try:
                    files = [f["path"] for f in json.loads(out)["roots"][0]["files"]]
                except (json.JSONDecodeError, KeyError, IndexError, TypeError):
                    files = []
                for p in files + ["keep.txt", "nope.txt"]:
                    read_cmds(old, new, name, ["diff", "--root", r, "--path", p, *src])
                for p in files[:3]:
                    read_cmds(old, new, name, ["diff", "--root", r, "--path", p, "--no-syntax", *src])
                    read_cmds(old, new, name, ["diff", "--root", r, "--path", p, "--context", "0", "--no-words", *src])
                    read_cmds(old, new, name, ["diff", "--root", r, "--path", p, "--context", "9", *src])
        read_cmds(old, new, "diff without a path", ["diff", "--root", api])
        read_cmds(old, new, "diff in a plain folder", ["diff", "--root", plain, "--path", "a.txt"])
        read_cmds(old, new, "diff bad source", ["diff", "--root", api, "--path", "notes.md", "--source", "sideways"])

        # Merges, and the commits around them: each commit's scan, the diff of
        # every file its first parent and it differ in (and of the files the
        # old rift listed), and grep.
        for rev in merge_revs:
            src = ["--source", "show", "--rev", rev]
            read_cmds(old, new, "merges", ["scan", "--root", merges, *src])
            listed = set()
            for b in (old, new):
                try:
                    listed |= {f["path"] for f in json.loads(run(b, ["scan", "--root", merges, *src])[1])["roots"][0]["files"]}
                except (json.JSONDecodeError, KeyError, IndexError, TypeError):
                    pass
            for p in sorted(listed) + ["keep.txt", "nope.txt"]:
                read_cmds(old, new, "merges", ["diff", "--root", merges, "--path", p, *src])
                read_cmds(old, new, "merges", ["diff", "--root", merges, "--path", p, "--no-syntax", "--context", "0", *src])
                read_cmds(old, new, "merges", ["diff", "--root", merges, "--path", p, "--context", "9", "--no-words", *src])
            for word in ["e", "THREE", "hit", "x"]:
                read_cmds(old, new, "grep merges", ["grep", "--root", merges, "--find", word, *src])
                read_cmds(old, new, "grep merges", ["grep", "--root", merges, "--find", word, "--all", *src])
            read_cmds(old, new, "grep merges", ["grep", "--root", merges, "--find", "t", "--all", "--context", "1", *src])

        # show: every file, some ranges.
        for name, r in {"api": api, "plain": plain, "sub": sub, "history": history}.items():
            for p in ["src/main.rs", "src/lib.rs", "notes.md", "crlf.txt", "noeol.txt", "logo.png", "empty.txt", "a.txt",
                      "src/app.ts", "sub/deep/c.js", "link", "src", "nope.txt", "../x", "tab\there.txt", "long.txt"]:
                read_cmds(old, new, name, ["show", "--root", r, "--path", p])
                read_cmds(old, new, name, ["show", "--root", r, "--path", p, "--lines", "2-3", "--context", "1"])
            read_cmds(old, new, name, ["show", "--root", r, "--path", "src/lib.rs", "--lines", "99"])
            read_cmds(old, new, name, ["show", "--root", r, "--path", "src/lib.rs", "--lines", "5", "--no-syntax"])

        # places.
        text = os.path.join(tmp, "reply.txt")
        write(text, ("- `src/main.rs:2` \u2014 off by one\n- notes.md:1-3: these\n- missing.rs:4 none\n"
                     "see [x](src/lib.rs#L5-L9) and app.ts:1:3 at 10:30, https://x.dev/a.rs:12\n"
                     f"{api}/notes.md:2 whole path\nsub/deep/c.js:2 in history\na.txt:1 both\n"
                     "src/app.ts:1 in plain\nnotes.md:1-3: again\n"
                     # Notes whose end is junk, brackets that open or close
                     # nothing among it, a place in brackets, and lines almost
                     # like a Python traceback's frames: each answers as it did.
                     "    at f (src/lib.rs:11:5)\n(see) src/lib.rs:12\n(src/lib.rs:13 is wrong)\nsrc/lib.rs:14 x)\n"
                     "src/lib.rs:15 a > b >\nsrc/lib.rs:16 ends (\n<src/lib.rs:17>\n[src/lib.rs:18] ()\nsrc/lib.rs:19 x (-) \u2014\n"
                     '  File "notes.md" line 2, in f\n  file "notes.md", line 2\n  Files "notes.md", line 2\n'
                     '  File  "notes.md", line 2\n  File "notes.md", line 2x\n  File "notes.md", line 0\n'
                     "  File notes.md:4, in f\n"))
        read_cmds(old, new, "places", ["places", "--root", api, "--text", text])
        read_cmds(old, new, "places", ["places", "--root", api, "--root", plain, "--root", history, "--text", text])
        read_cmds(old, new, "places", ["places", "--root", sub, "--root", plain, "--text", text])
        read_cmds(old, new, "places", ["places", "--root", nope, "--root", api, "--text", text])
        read_cmds(old, new, "places", ["places", "--text", text])
        read_cmds(old, new, "places", ["places", "--root", api])

        # grep.
        for name, r in repos.items():
            for src in sources:
                for word in ["a", "TWO", "x", "e", "hit"]:
                    read_cmds(old, new, f"grep {name}", ["grep", "--root", r, "--find", word, *src])
        read_cmds(old, new, "grep many", ["grep", "--root", api, "--root", big, "--root", plain, "--find", "hit"])
        read_cmds(old, new, "grep many", ["grep", "--root", big, "--root", nope, "--find", "hit"])
        read_cmds(old, new, "grep many", ["grep", "--root", nope, "--root", big, "--find", "hit"])
        read_cmds(old, new, "grep", ["grep", "--root", api])
        read_cmds(old, new, "grep", ["grep", "--root", api, "--find", ""])

        # check, patch, apply --check, propose.
        msgs = {
            "code": {"rift": 1, "places": [{"file": "notes.md", "lines": [3, 3], "code": "new text", "replace_with": "NEW\ntext", "note": "shout"}]},
            "two": {"rift": 1, "places": [{"file": "src/lib.rs", "lines": [1, 1], "code": "pub fn f1() -> u32 { 1 }", "replace_with": "X"},
                                          {"file": "src/lib.rs", "lines": [10, 10], "code": "pub fn f10() -> u32 { 10 }", "replace_with": ""},
                                          {"file": "notes.md", "lines": [1, 1], "code": "# notes", "replace_with": "# NOTES"}]},
            "moved": {"rift": 1, "places": [{"file": "src/lib.rs", "lines": [1, 1], "code": "pub fn f10() -> u32 { 10 }", "replace_with": "X"}]},
            "changed": {"rift": 1, "places": [{"file": "notes.md", "lines": [3, 3], "code": "old text", "replace_with": "X"}]},
            "twice": {"rift": 1, "places": [{"file": "partly.txt", "lines": [1, 1], "code": "3", "replace_with": "X"}]},
            "pointer": {"rift": 1, "places": [{"file": "notes.md", "lines": [1, 1], "code": "# notes", "replace_with": None, "note": "fine"},
                                              {"file": "nope.txt", "lines": [1, 1], "code": "x", "replace_with": None, "note": "gone"}]},
            "share": {"rift": 1, "places": [{"file": "src/lib.rs", "lines": [1, 2], "code": "", "replace_with": "A"},
                                            {"file": "src/lib.rs", "lines": [2, 3], "code": "", "replace_with": "B"}]},
            "past": {"rift": 1, "places": [{"file": "notes.md", "lines": [99, 99], "code": "", "replace_with": "X"}]},
            "crlf": {"rift": 1, "places": [{"file": "crlf.txt", "lines": [2, 2], "code": "TWO", "replace_with": "deux\nzwei"}]},
            "noeol": {"rift": 1, "places": [{"file": "noeol.txt", "lines": [3, 3], "code": "z", "replace_with": "Z\nZZ"}]},
            "lastline": {"rift": 1, "places": [{"file": "neither.txt", "lines": [2, 2], "code": "let x = 2;", "replace_with": "let x = 3;"}]},
            "odd": {"rift": 1, "places": [{"file": "tab\there.txt", "lines": [1, 1], "code": "t", "replace_with": "T"}]},
            "out": {"rift": 1, "places": [{"file": "../etc/hosts", "lines": [1, 1], "code": "x", "replace_with": "y"}]},
            "diff": {"rift": 1, "from": "Kiro", "root": api, "note": "why", "base": None,
                     "diff": "--- a/notes.md\n+++ b/notes.md\n@@ -1,1 +1,1 @@\n-# notes\n+# NOTES\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-fn main() {\n+fn main() { // x\n"},
            "hand": {"rift": 1, "from": "Kiro", "diff": "--- a/notes.md\n+++ b/notes.md\n@@ -1,9 +1,9 @@\n-# notes\n+# NOTES\n \n"},
            "bad1": "not json", "bad2": '{"places":[]}', "bad3": '{"rift":1}', "bad4": '{"rift":1,"places":[],"diff":"x"}',
            "bad5": '{"rift":2,"places":[]}', "bad6": '{"rift":1,"places":[{"file":"a","lines":[5,2]}]}',
            "bad7": '{"rift":1,"from":"x","diff":" "}', "bad8": "{\"rift\":1,\n\"places\":\n[}",
        }
        paths = {}
        for name, m in msgs.items():
            p = os.path.join(tmp, f"{name}.json")
            write(p, m if isinstance(m, str) else json.dumps(m))
            paths[name] = p
        for name, p in paths.items():
            read_cmds(old, new, f"check {name}", ["check", "--message", p])
            for r in (api, sub, plain):
                read_cmds(old, new, f"patch {name}", ["patch", "--root", r, "--message", p])
                read_cmds(old, new, f"apply --check {name}", ["apply", "--root", r, "--message", p, "--check"])
            read_cmds(old, new, f"propose {name}", ["propose", "--root", api, "--message", p, "--from", "Kiro", "--note", "n"])
        read_cmds(old, new, "check missing", ["check", "--message", os.path.join(tmp, "none.json")])
        read_cmds(old, new, "check no message", ["check"])
        # Patches: each changed file's own diff, forwards and backwards, and odd ones.
        for p in ["src/main.rs", "notes.md", "fresh.txt", "gone.txt", "renamed.txt", "edited-renamed.txt", "crlf.txt", "noeol.txt",
                  "empty.txt", "script.sh", "tab\there.txt", "q.sql", "logo.png", "lastline.txt", "lastlines.rs", "neither.txt"]:
            out = run(new, ["diff", "--root", api, "--path", p, "--no-syntax"])[1]
            try:
                patch = json.loads(out)["patch"]
            except (json.JSONDecodeError, KeyError, TypeError):
                continue
            pf = os.path.join(tmp, "file.diff")
            write(pf, patch)
            read_cmds(old, new, f"patch of {p}", ["patch", "--root", api, "--patch", pf])
            read_cmds(old, new, f"apply --check --reverse of {p}", ["apply", "--root", api, "--patch", pf, "--reverse", "--check"])
            read_cmds(old, new, f"apply --check of {p}", ["apply", "--root", api, "--patch", pf, "--check"])
            read_cmds(old, new, f"apply --check --only of {p}", ["apply", "--root", api, "--patch", pf, "--only", p, "--check"])
            read_cmds(old, new, f"apply --check --only @2 of {p}", ["apply", "--root", api, "--patch", pf, "--only", f"{p}@2", "--check"])
            read_cmds(old, new, f"propose of {p}", ["propose", "--root", api, "--patch", pf, "--from", "me"])
        for text_, nm in [("\n", "empty"), ("garbage\n", "garbage"),
                          ("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d\n", "plain two"),
                          ("@@ -1 +1 @@\n-a\n-b\n+c\n\nThat's all.\n", "bare hunk")]:
            pf = os.path.join(tmp, "odd.diff")
            write(pf, text_)
            read_cmds(old, new, f"patch {nm}", ["patch", "--root", api, "--patch", pf])
            read_cmds(old, new, f"apply --check {nm}", ["apply", "--root", api, "--patch", pf, "--check"])
            read_cmds(old, new, f"propose {nm}", ["propose", "--root", api, "--patch", pf, "--from", "me"])
        read_cmds(old, new, "patch no root", ["patch", "--message", paths["code"]])
        read_cmds(old, new, "patch nothing", ["patch", "--root", api])
        read_cmds(old, new, "apply missing", ["apply", "--root", api, "--message", "/nope.json"])
        read_cmds(old, new, "propose no from", ["propose", "--root", api, "--patch", pf])
        read_cmds(old, new, "version", ["version"])
        read_cmds(old, new, "help", ["--help"])
        read_cmds(old, new, "no command", ["nope"])
        read_cmds(old, new, "bad option", ["scan", "--nope"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api, "--path", "../x"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api, "--path", "keep.txt"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api, "--path", "notes.md", "--lines", "x"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api, "--path", "notes.md", "--source", "show"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api, "--path", "logo.png", "--lines", "+1"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api, "--path", "notes.md", "--path", "fresh.txt", "--lines", "+1"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", plain, "--path", "a.txt"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", conflict, "--path", "x.txt"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", conflict, "--path", "my file.txt", "--lines", "+1"])
        read_cmds(old, new, "stage refusals", ["stage", "--root", api, "--path", "notes.md", "--lines", "+2", "--unstage", "--source", "todo"])
        read_cmds(old, new, "discard refusals", ["discard", "--root", conflict, "--path", "x.txt"])
        read_cmds(old, new, "discard refusals", ["discard", "--root", api, "--path", "notes.md", "--source", "show"])
        read_cmds(old, new, "undo refusals", ["undo", "--root", api])
        read_cmds(old, new, "undo refusals", ["undo", "--root", api, "--undo", "/nope.json"])
        read_cmds(old, new, "undo refusals", ["undo", "--root", plain, "--undo", "/nope.json"])

        # Mutating commands, each on fresh copies.
        M = [
            ("stage whole", api, [["stage", "--root", "<REPO>", "--path", "notes.md", "--path", "fresh.txt", "--path", "gone.txt", "--path", "renamed.txt", "--path", "logo.png", "--path", "tab\there.txt", "--path", "link", "--path", "script.sh"],
                                 ["scan", "--root", "<REPO>"], ["undo", "--root", "<REPO>", "--undo", "<UNDO>"], ["scan", "--root", "<REPO>"],
                                 ["undo", "--root", "<REPO>", "--undo", "<UNDO>"]]),
            ("stage lines", api, [["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "-6,+6"], ["diff", "--root", "<REPO>", "--path", "partly.txt", "--no-syntax"],
                                 ["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "+11,-9", "--source", "todo"],
                                 ["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "-2,+2"],
                                 ["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "-9", "--unstage"], ["scan", "--root", "<REPO>"],
                                 ["undo", "--root", "<REPO>", "--undo", "<UNDO>"], ["scan", "--root", "<REPO>"]]),
            ("stage every line", api, [["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "-6:9,+6,+9,+11"], ["scan", "--root", "<REPO>", "--source", "todo"],
                                      ["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "-2,-6,-9,+2,+6,+9,+11", "--unstage"], ["scan", "--root", "<REPO>"]]),
            ("stage new lines", api, [["stage", "--root", "<REPO>", "--path", "fresh.txt", "--lines", "+2"], ["stage", "--root", "<REPO>", "--path", "ita.txt", "--lines", "+2"],
                                     ["stage", "--root", "<REPO>", "--path", "crlf.txt", "--lines", "+4"], ["stage", "--root", "<REPO>", "--path", "noeol.txt", "--lines", "+3"],
                                     ["stage", "--root", "<REPO>", "--path", "edited-renamed.txt", "--lines", "+20"], ["scan", "--root", "<REPO>"],
                                     ["undo", "--root", "<REPO>", "--undo", "<UNDO>"], ["scan", "--root", "<REPO>"]]),
            ("unstage", api, [["stage", "--root", "<REPO>", "--path", "staged-then.txt", "--path", "renamed.txt", "--path", "edited-renamed.txt", "--unstage"], ["scan", "--root", "<REPO>"],
                             ["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "+2", "--unstage"], ["scan", "--root", "<REPO>"],
                             ["undo", "--root", "<REPO>", "--undo", "<UNDO>"], ["scan", "--root", "<REPO>"]]),
            ("unstage from todo", api, [["stage", "--root", "<REPO>", "--path", "edited-renamed.txt", "--unstage", "--source", "todo"], ["scan", "--root", "<REPO>"]]),
            ("discard whole", api, [["discard", "--root", "<REPO>", "--path", "notes.md", "--path", "fresh.txt", "--path", "empty.txt", "--path", "ita.txt", "--path", "script.sh", "--path", "staged-then.txt"],
                                   ["scan", "--root", "<REPO>"], ["undo", "--root", "<REPO>", "--undo", "<UNDO>"], ["scan", "--root", "<REPO>"]]),
            ("discard lines", api, [["discard", "--root", "<REPO>", "--path", "partly.txt", "--lines", "-2,+2,-6,+6"], ["discard", "--root", "<REPO>", "--path", "crlf.txt", "--lines", "+4"],
                                   ["discard", "--root", "<REPO>", "--path", "noeol.txt", "--lines", "+3"], ["discard", "--root", "<REPO>", "--path", "fresh.txt", "--lines", "+1:3"],
                                   ["scan", "--root", "<REPO>"], ["undo", "--root", "<REPO>", "--undo", "<UNDO>"], ["scan", "--root", "<REPO>"]]),
            ("discard todo lines", api, [["discard", "--root", "<REPO>", "--path", "partly.txt", "--lines", "-9,+9", "--source", "todo"], ["scan", "--root", "<REPO>"]]),
            ("discard deleted from disk", api, [["discard", "--root", "<REPO>", "--path", "gone.txt"], ["scan", "--root", "<REPO>"]]),
            ("undo over newer", api, [["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "+6"], ["stage", "--root", "<REPO>", "--path", "partly.txt", "--lines", "+9"],
                                     ["scan", "--root", "<REPO>"]]),
            ("initial stage", initial, [["stage", "--root", "<REPO>", "--path", "a.txt"], ["stage", "--root", "<REPO>", "--path", "a.txt", "--lines", "+2", "--unstage"],
                                       ["scan", "--root", "<REPO>"], ["stage", "--root", "<REPO>", "--path", "staged.txt", "--unstage"], ["scan", "--root", "<REPO>"],
                                       ["undo", "--root", "<REPO>", "--undo", "<UNDO>"], ["scan", "--root", "<REPO>"]]),
            ("initial discard", initial, [["discard", "--root", "<REPO>", "--path", "a.txt"], ["discard", "--root", "<REPO>", "--path", "staged.txt", "--lines", "+3"], ["scan", "--root", "<REPO>"]]),
            ("sub stage", history, [["stage", "--root", "<REPO>/sub/deep", "--path", "sub/deep/c.js", "--lines", "+1"], ["scan", "--root", "<REPO>/sub/deep"],
                                   ["stage", "--root", "<REPO>/sub/deep", "--path", "sub/new.js", "--unstage"], ["scan", "--root", "<REPO>/sub/deep"]]),
            ("apply", api, [["apply", "--root", "<REPO>", "--message", paths["two"]], ["scan", "--root", "<REPO>"], ["apply", "--root", "<REPO>", "--patch", "<UNDO>", "--reverse"],
                           ["scan", "--root", "<REPO>"], ["apply", "--root", "<REPO>", "--message", paths["crlf"]], ["apply", "--root", "<REPO>", "--message", paths["noeol"]],
                           ["apply", "--root", "<REPO>", "--message", paths["odd"]], ["apply", "--root", "<REPO>", "--message", paths["changed"]],
                           ["apply", "--root", "<REPO>", "--message", paths["diff"], "--only", "notes.md"], ["scan", "--root", "<REPO>"]]),
            ("apply plain", plain, [["apply", "--root", "<REPO>", "--message", paths["code"]], ["apply", "--root", "<REPO>", "--patch", "<UNDO>", "--reverse"]]),
            ("apply sub", history, [["apply", "--root", "<REPO>/sub/deep", "--message", paths["pointer"]], ["patch", "--root", "<REPO>/sub/deep", "--message", paths["pointer"]]]),
            ("conflict", conflict, [["stage", "--root", "<REPO>", "--path", "fine.txt"], ["discard", "--root", "<REPO>", "--path", "fine.txt"], ["scan", "--root", "<REPO>"]]),
        ]
        for what, r, steps in M:
            mutating(old, new, r, what, steps, tmp)

        # Line picks inside a change, every set of a change's lines.
        picks_section(old, new, tmp)
    finally:
        if a.keep:
            print(f"kept {tmp}")
        else:
            shutil.rmtree(tmp, ignore_errors=True)
    print(f"\n{compared} comparisons, {len(differences)} differences")
    for k, n in allowed_used.items():
        if n:
            print(f"  allowed {n}x: {ALLOWED[k]}")
    if index_checked["files"]:
        print(f"  INDEX: {index_checked['files']} files' index checked against git's own status "
              f"({len(index_checked['ids'])} different ids, {index_checked['null']} null)")
    if differences:
        print("differences:")
        for d in differences:
            print(f"  {d[0]} (exit {d[1]} vs {d[2]})")
        sys.exit(1)


if __name__ == "__main__":
    main()
