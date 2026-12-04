#!/usr/bin/env python3
"""Two rift binaries over the same repositories: every answer byte for byte.

    python3 tests/compare.py --old PATH --new PATH [--keep]

Makes repositories with every kind of change the end-to-end tests make (new,
deleted, renamed, binary, CRLF, no last newline, conflicts, staged and partly
staged files, odd names, a folder inside a repository, several roots, a plain
folder, a repository with no commit, a detached head, a linked worktree,
`diff.relative` set) and runs both binaries over the same commands. Read
commands run on the same repository; a mutating command runs on two fresh
identical copies, one per binary, and the copies' files, index and status are
compared after. Zero differences are allowed, except the fields a newer
protocol adds, each listed in ALLOWED and reported when it was used.
"""
import argparse
import hashlib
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
}
allowed_used = {k: 0 for k in ALLOWED}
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


def run(bin_path, args):
    r = subprocess.run([bin_path, *args], env=ENV, capture_output=True)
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


# ---------------------------------------------------------------- comparing


def normalize(out, bin_root=None):
    text = out
    if bin_root:
        text = text.replace(bin_root.encode(), b"<REPO>")
    text = re.sub(rb"/rift-undo(-\d+)?/[A-Za-z0-9._-]+", b"/rift-undo/<FILE>", text)
    return text


def strip_allowed(old_out, new_out, note):
    """The new answer with the allowed newer fields taken out (or mapped back),
    as bytes again. Returns (old, new) ready to compare."""
    try:
        o = json.loads(old_out)
        n = json.loads(new_out)
    except (json.JSONDecodeError, UnicodeDecodeError):
        return old_out, new_out
    changed = False

    def fix_error(e):
        nonlocal changed
        if isinstance(e, dict) and e.get("code") == "no_commit":
            m = re.search(r"--rev (\S+)", note)
            rev = m.group(1) if m else "HEAD"
            e["code"] = "no_such_file"
            e["message"] = f"no such commit: {rev}"
            e["help"] = "a commit, a branch or a tag; HEAD is the last commit"
            allowed_used["no_commit"] += 1
            changed = True

    if isinstance(n, dict) and isinstance(o, dict) and note.startswith("grep") and o.get("code") == "git_failed" and n.get("code") == "no_commit":
        allowed_used["grep.no_commit"] += 1
        return old_out, old_out
    if isinstance(n, dict):
        for root in n.get("roots", []) or []:
            if isinstance(root, dict):
                c = root.get("commit")
                if isinstance(c, dict) and "parent" in c:
                    del c["parent"]
                    allowed_used["commit.parent"] += 1
                    changed = True
                fix_error(root.get("error"))
        if n.get("kind") == "error":
            fix_error(n)
        if n.get("kind") == "undone" and "redo" in n:
            del n["redo"]
            allowed_used["undo.redo"] += 1
            changed = True
        if n.get("kind") == "error" and str(n.get("message", "")).startswith("no such source:") and n.get("help") != o.get("help"):
            n["help"] = o.get("help")
            allowed_used["help"] += 1
            changed = True
    if not changed:
        return old_out, new_out
    dumps = lambda v: json.dumps(v, sort_keys=True, ensure_ascii=False).encode()
    return dumps(o), dumps(n)


def same(what, old_out, new_out, old_rc, new_rc, bin_roots=(None, None)):
    global compared
    compared += 1
    o = normalize(old_out, bin_roots[0])
    n = normalize(new_out, bin_roots[1])
    if what.startswith("help:") and old_rc == new_rc == 0 and o != n:
        # The usage text names what's new; both still end with the JSON.
        allowed_used["help"] += 1
        n = o
    o, n = strip_allowed(o, n, what)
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


def read_cmds(old, new, what, args):
    orc, oout = run(old, args)
    nrc, nout = run(new, args)
    same(f"{what}: rift {' '.join(args)}", oout, nout, orc, nrc)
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


# ---------------------------------------------------------------- the runs


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--old", required=True)
    ap.add_argument("--new", required=True)
    ap.add_argument("--keep", action="store_true")
    a = ap.parse_args()
    old, new = os.path.abspath(a.old), os.path.abspath(a.new)
    tmp = tempfile.mkdtemp(prefix="rift-compare.")
    try:
        api = make_api(tmp)
        initial = make_initial(tmp)
        conflict = make_conflict(tmp)
        history, wt = make_history(tmp)
        plain = make_plain(tmp)
        big = make_grep_big(tmp)
        link = os.path.join(tmp, "via-link")
        os.symlink(api, link)
        sub = os.path.join(history, "sub", "deep")
        nope = os.path.join(tmp, "nope")

        sources = [[], ["--source", "todo"], ["--source", "show"], ["--source", "show", "--rev", "HEAD~1"],
                   ["--source", "show", "--rev", "HEAD~9"], ["--source", "show", "--rev", "nosuchrev"]]
        repos = {"api": api, "initial": initial, "conflict": conflict, "history": history, "worktree": wt,
                 "plain": plain, "sub": sub, "link": link + "/", "big": big}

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
                     "src/app.ts:1 in plain\nnotes.md:1-3: again\n"))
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
                  "empty.txt", "script.sh", "tab\there.txt", "q.sql", "logo.png"]:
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
    finally:
        if a.keep:
            print(f"kept {tmp}")
        else:
            shutil.rmtree(tmp, ignore_errors=True)
    print(f"\n{compared} comparisons, {len(differences)} differences")
    for k, n in allowed_used.items():
        if n:
            print(f"  allowed {n}x: {ALLOWED[k]}")
    if differences:
        print("differences:")
        for d in differences:
            print(f"  {d[0]} (exit {d[1]} vs {d[2]})")
        sys.exit(1)


if __name__ == "__main__":
    main()
