#!/usr/bin/env python3
"""End to end: the real rift binary on real repositories in a temp folder.

Nothing is stubbed. It makes repositories with git, changes files, runs rift
and checks the JSON against what git itself says. It writes only inside its
own temp folder and removes it at the end.

    cargo build && python3 tests/e2e.py
    RIFT_BIN=target/release/rift python3 tests/e2e.py
"""
import concurrent.futures
import json
import os
import pty
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
BIN = os.environ.get("RIFT_BIN") or os.path.join(ROOT, "target", "debug", "rift")
if not os.path.exists(BIN):
    sys.exit(f"no rift binary at {BIN}: run cargo build first")
BIN = os.path.abspath(BIN)
# git must not read the person's own config, or their aliases, hooks and
# templates could change what the tests see.
ENV = {
    **os.environ,
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_CONFIG_SYSTEM": "/dev/null",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@test",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@test",
    "GIT_TERMINAL_PROMPT": "0",
}

checks = 0
failed = []


def ok(what, fn):
    global checks
    checks += 1
    try:
        fn()
        print(f"ok {checks} - {what}")
    except Exception as e:
        failed.append(what)
        print(f"NOT OK {checks} - {what}")
        print(f"    {type(e).__name__}: {e}")


def git(cwd, *args):
    r = subprocess.run(["git", *args], cwd=cwd, env=ENV, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)}: {r.stderr.strip()}")
    return r.stdout


def rift(*args, code=0):
    r = subprocess.run([BIN, *args], env=ENV, capture_output=True, text=True)
    assert r.returncode == code, f"rift {' '.join(args)} exited {r.returncode}, wanted {code}\n{r.stdout}\n{r.stderr}"
    try:
        return json.loads(r.stdout)
    except json.JSONDecodeError:
        raise AssertionError(f"rift {' '.join(args)} didn't print JSON:\n{r.stdout[:400]}\n{r.stderr[:400]}")


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def one_root(*args):
    out = rift("scan", *args)
    assert out["rift"] == 1 and out["kind"] == "scan", out
    assert len(out["roots"]) == 1, out
    return out["roots"][0]


def by_path(root):
    return {f["path"]: f for f in root["files"]}


def lines_of(d):
    return [(l["kind"], l["old"], l["new"], l["text"]) for h in d["hunks"] for l in h["lines"]]


TMP = tempfile.mkdtemp(prefix="rift-e2e.")
try:
    # ---------------------------------------------------------------- a repo with every kind of change
    repo = os.path.join(TMP, "api")
    os.makedirs(repo)
    git(repo, "init", "-q", "-b", "main", ".")
    write(f"{repo}/src/main.rs", 'fn main() {\n    let x = 1;\n    println!("{}", x);\n}\n')
    write(f"{repo}/notes.md", "# notes\n\nold text\n")
    write(f"{repo}/gone.txt", "bye\n")
    write(f"{repo}/moved.txt", "same text\nsecond line\n")
    write(f"{repo}/keep.txt", "unchanged\n")
    with open(f"{repo}/logo.png", "wb") as f:
        f.write(bytes.fromhex("89504e470d0a1a0a") + b"\x00\x01binary\x00")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "first")
    first = git(repo, "rev-parse", "HEAD").strip()

    write(f"{repo}/src/main.rs", 'fn main() {\n    let x = 2;\n    // added\n    println!("{}", x);\n}\n')
    write(f"{repo}/notes.md", "# notes\n\nnew text\n")
    os.remove(f"{repo}/gone.txt")
    os.rename(f"{repo}/moved.txt", f"{repo}/renamed.txt")
    git(repo, "add", "renamed.txt", "moved.txt")
    write(f"{repo}/fresh.txt", "one\ntwo\nthree\n")
    write(f"{repo}/new/deep.txt", "deep\n")
    with open(f"{repo}/logo.png", "ab") as f:
        f.write(b"\x00more")

    def check_scan():
        root = one_root("--root", repo)
        assert root["ok"] and root["error"] is None, root
        assert root["repo"]["name"] == "api" and root["repo"]["branch"] == "main", root["repo"]
        assert root["repo"]["initial"] is False and root["repo"]["upstream"] is False
        assert root["repo"]["head"] == first, root["repo"]
        assert root["source"] == {"kind": "diff", "rev": None}, root["source"]
        files = by_path(root)
        assert files["src/main.rs"]["status"] == "M", files["src/main.rs"]
        assert (files["src/main.rs"]["add"], files["src/main.rs"]["del"]) == (2, 1), files["src/main.rs"]
        assert files["gone.txt"]["status"] == "D" and files["gone.txt"]["del"] == 1
        assert files["renamed.txt"]["status"] == "R", files["renamed.txt"]
        assert files["renamed.txt"]["old_path"] == "moved.txt", files["renamed.txt"]
        assert files["fresh.txt"]["untracked"] and files["fresh.txt"]["add"] == 3, files["fresh.txt"]
        assert files["new/deep.txt"]["untracked"], "a new folder is listed by its files, not as a folder"
        assert "new/" not in files, sorted(files)
        assert files["logo.png"]["binary"], files["logo.png"]
        assert files["logo.png"]["changed"] is None and files["logo.png"]["reviewed"] is None, "a binary file has no lines to count"
        assert "keep.txt" not in files, "an unchanged file isn't a change"
        assert root["add"] == sum(f["add"] for f in root["files"])

    ok("scan: every kind of change, with the lines added and removed", check_scan)

    def check_sorted():
        root = one_root("--root", repo)
        paths = [f["path"] for f in root["files"]]
        assert paths == sorted(paths), paths

    ok("scan: the files come in one order, whatever git's was", check_sorted)

    # ---------------------------------------------------------------- the diff of one file
    def check_diff():
        d = rift("diff", "--root", repo, "--path", "src/main.rs")
        assert d["kind"] == "diff" and d["error"] is None
        assert d["language"] == "Rust", d["language"]
        assert d["file"]["status"] == "M" and d["truncated"] is False
        assert len(d["hunks"]) == 1, d["hunks"]
        h = d["hunks"][0]
        assert (h["old_start"], h["old_lines"], h["new_start"], h["new_lines"]) == (1, 4, 1, 5), h["header"]
        assert lines_of(d) == [
            (" ", 1, 1, "fn main() {"),
            ("-", 2, None, "    let x = 1;"),
            ("+", None, 2, "    let x = 2;"),
            ("+", None, 3, "    // added"),
            (" ", 3, 4, '    println!("{}", x);'),
            (" ", 4, 5, "}"),
        ], lines_of(d)

    ok("diff: the hunk's lines, each numbered in its own version of the file", check_diff)

    def check_parts():
        d = rift("diff", "--root", repo, "--path", "src/main.rs")
        lines = [l for h in d["hunks"] for l in h["lines"]]
        # Every line's parts put its text back together exactly.
        for l in lines:
            assert "".join(p["text"] for p in l["parts"]) == l["text"], l
        keyword = [p for l in lines for p in l["parts"] if p["class"] == "keyword"]
        assert any(p["text"] == "let" for p in keyword), keyword
        comment = [p for l in lines for p in l["parts"] if p["class"] == "comment"]
        assert any("// added" in p["text"] for p in comment), comment
        # The number that changed is the only word marked, on both lines.
        removed = next(l for l in lines if l["kind"] == "-")
        added = next(l for l in lines if l["kind"] == "+" and l["new"] == 2)
        assert [p["text"] for p in removed["parts"] if p["word"]] == ["1"], removed["parts"]
        assert [p["text"] for p in added["parts"] if p["word"]] == ["2"], added["parts"]
        assert not any(p["word"] for l in lines if l["kind"] == " " for p in l["parts"])

    ok("diff: colours by what the code is, and marks only the words that changed", check_parts)

    def check_words_at_the_end():
        # A last line with no newline: git's "\ No newline at end of file"
        # note comes right after it, between a change's removed lines and its
        # added ones, and the lines still pair (as side by side shows them)
        # and get their words marked.
        r = os.path.join(TMP, "words-end")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        files = {
            # The old last line had no newline: the note sits between the runs.
            "between.txt": (b"a\nlet x = 1;", b"a\nlet x = 2;\n"),
            # Two removed (the last with no newline), three added: 3|30, 4|40, 50 beside nothing.
            "runs.txt": (b"x\nlet a = 3;\nlet b = 4;", b"x\nlet a = 30;\nlet b = 40;\nlet c = 50;\n"),
            # Neither version ends with one: a note after each run.
            "neither.txt": (b"a\nlet x = 1;", b"a\nlet x = 2;"),
            # Only the new one lacks it: the note comes after the added run.
            "after.txt": (b"a\nlet x = 1;\n", b"a\nlet x = 2;"),
            # An unchanged line between a removed line and an added one: no
            # change of its own pairs them, so neither has marks.
            "apart.txt": (b"let x = 1;\nkeep\n", b"keep\nlet x = 2;\n"),
        }
        for name, (head, _) in files.items():
            with open(f"{r}/{name}", "wb") as fh:
                fh.write(head)
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        for name, (_, now) in files.items():
            with open(f"{r}/{name}", "wb") as fh:
                fh.write(now)

        def marked(d, hunks=None):
            out = []
            for h in hunks if hunks is not None else d["hunks"]:
                for l in h["lines"]:
                    assert "".join(p["text"] for p in l["parts"]) == l["text"], l
                    if l["kind"] in "+-":
                        out.append((l["kind"], l["old"] if l["kind"] == "-" else l["new"], [p["text"] for p in l["parts"] if p["word"]]))
            return out

        want = {
            "between.txt": [("-", 2, ["1"]), ("+", 2, ["2"])],
            "runs.txt": [("-", 2, ["3"]), ("-", 3, ["4"]), ("+", 2, ["30"]), ("+", 3, ["40"]), ("+", 4, [])],
            "neither.txt": [("-", 2, ["1"]), ("+", 2, ["2"])],
            "after.txt": [("-", 2, ["1"]), ("+", 2, ["2"])],
            "apart.txt": [("-", 1, []), ("+", 2, [])],
        }
        for name, marks in want.items():
            d = rift("diff", "--root", r, "--path", name, "--no-syntax")
            assert name == "apart.txt" or any(l["kind"] == "\\" for h in d["hunks"] for l in h["lines"]), f"{name}: git's note is there"
            assert marked(d) == marks, f"{name}: {marked(d)}"
            # With its colours on too, and in what's left to review.
            assert marked(rift("diff", "--root", r, "--path", name)) == marks, name
            assert marked(rift("diff", "--root", r, "--path", name, "--source", "todo", "--no-syntax")) == marks, name
            # No words asked for, none marked.
            assert all(m == [] for _, _, m in marked(rift("diff", "--root", r, "--path", name, "--no-words"))), name
        # Staged, and then a commit's own change.
        git(r, "add", "-A")
        assert marked(rift("diff", "--root", r, "--path", "between.txt", "--source", "staged", "--no-syntax")) == want["between.txt"]
        git(r, "commit", "-qm", "second")
        for name, marks in want.items():
            assert marked(rift("diff", "--root", r, "--path", name, "--source", "show", "--rev", "HEAD", "--no-syntax")) == marks, name
        # A change a message makes to a last line with no newline is marked
        # the same way in the patch it shows.
        msg = os.path.join(TMP, "words-end.json")
        write(msg, json.dumps({"rift": 1, "places": [{"file": "neither.txt", "lines": [2, 2], "code": "let x = 2;", "replace_with": "let x = 3;"}]}))
        p = rift("patch", "--root", r, "--message", msg, "--no-syntax")
        assert "\\ No newline at end of file\n+let x = 3;" in p["patch"], p["patch"]
        assert marked(None, p["files"][0]["hunks"]) == [("-", 2, ["2"]), ("+", 2, ["3"])], marked(None, p["files"][0]["hunks"])

    ok("diff: a last line with no newline changed still pairs, and its changed words are marked (git's note between the runs or after them), in a patch too", check_words_at_the_end)

    def check_switches():
        plain = rift("diff", "--root", repo, "--path", "src/main.rs", "--no-syntax", "--no-words")
        for h in plain["hunks"]:
            for l in h["lines"]:
                assert all(p["class"] is None and not p["word"] for p in l["parts"]), l
                assert "".join(p["text"] for p in l["parts"]) == l["text"]
        wide = rift("diff", "--root", repo, "--path", "src/main.rs", "--context", "0")
        assert len(lines_of(wide)) == 3, lines_of(wide)
        assert all(l[0] != " " for l in lines_of(wide)), "no context asked for, none given"

    ok("diff: --no-syntax, --no-words and --context change only what they say", check_switches)

    def check_new_and_deleted():
        fresh = rift("diff", "--root", repo, "--path", "fresh.txt")
        assert lines_of(fresh) == [("+", None, 1, "one"), ("+", None, 2, "two"), ("+", None, 3, "three")], lines_of(fresh)
        assert [l["reviewed"] for h in fresh["hunks"] for l in h["lines"]] == [False] * 3, "nobody added it yet: none of it is reviewed"
        gone = rift("diff", "--root", repo, "--path", "gone.txt")
        assert lines_of(gone) == [("-", 1, None, "bye")], lines_of(gone)
        moved = rift("diff", "--root", repo, "--path", "renamed.txt")
        assert moved["file"]["old_path"] == "moved.txt", moved["file"]
        assert lines_of(moved) == [], "a rename with no edit has nothing to show"

    ok("diff: a file nobody committed yet, a deleted one, a renamed one", check_new_and_deleted)

    def check_binary():
        d = rift("diff", "--root", repo, "--path", "logo.png")
        assert d["binary"] or d["hunks"] == [], d
        assert d["file"]["binary"], d["file"]

    ok("diff: a binary file says so instead of printing it", check_binary)

    # ---------------------------------------------------------------- one commit
    def check_commit():
        root = one_root("--root", repo, "--source", "show", "--rev", "HEAD")
        assert root["source"] == {"kind": "show", "rev": "HEAD"}, root["source"]
        assert root["commit"]["subject"] == "first" and root["commit"]["id"] == first
        assert root["commit"]["author"] == "Test" and root["commit"]["when"]
        files = by_path(root)
        assert files["src/main.rs"]["status"] == "A", files["src/main.rs"]
        assert files["src/main.rs"]["add"] == 4 and files["src/main.rs"]["del"] == 0
        assert "fresh.txt" not in files, "the commit's own change, not the working tree's"
        d = rift("diff", "--root", repo, "--path", "src/main.rs", "--source", "show", "--rev", first)
        assert [l[0] for l in lines_of(d)] == ["+"] * 4, lines_of(d)
        assert lines_of(d)[1] == ("+", None, 2, "    let x = 1;"), "the file as that commit made it"

    ok("a commit: what it changed, and the diff of one file in it (the first commit too)", check_commit)

    def check_show_end():
        # Where the commits end: each commit names its parent (the first has
        # none), and a --rev further back than the repository goes says so,
        # with how many commits there are; any other bad --rev is no commit.
        two = os.path.join(TMP, "two-commits")
        os.makedirs(two)
        git(two, "init", "-q", "-b", "main", ".")
        write(f"{two}/a.txt", "a\n")
        git(two, "add", "-A")
        git(two, "commit", "-qm", "one")
        root_id = git(two, "rev-parse", "HEAD").strip()
        write(f"{two}/a.txt", "a\nb\n")
        git(two, "commit", "-qam", "two")
        head = one_root("--root", two, "--source", "show")
        assert head["commit"]["parent"] == root_id and head["commit"]["parents"] == 1, head["commit"]
        older = one_root("--root", two, "--source", "show", "--rev", "HEAD~1")
        assert older["commit"]["id"] == root_id and older["commit"]["parent"] is None, older["commit"]
        assert older["commit"]["parents"] == 0, older["commit"]
        for rev in ["HEAD~2", "HEAD~9", "main~2"]:
            bad = one_root("--root", two, "--source", "show", "--rev", rev)
            assert bad["ok"] is False and bad["error"]["code"] == "no_commit", (rev, bad)
            assert bad["error"]["message"] == "no commit that far back", (rev, bad["error"])
            assert bad["error"]["help"] == "it has 2 commits", (rev, bad["error"])
        bad = one_root("--root", two, "--source", "show", "--rev", "nosuchrev")
        assert bad["error"]["code"] == "no_commit" and bad["error"]["message"] == "no such commit: nosuchrev", bad["error"]
        e = rift("diff", "--root", two, "--path", "a.txt", "--source", "show", "--rev", "HEAD~5", code=1)
        assert e["code"] == "no_commit" and e["message"] == "no commit that far back", e
        e = rift("grep", "--root", two, "--find", "a", "--source", "show", "--rev", "HEAD~5", code=1)
        assert e["code"] == "no_commit", e
        one = one_root("--root", repo, "--source", "show", "--rev", "HEAD~1")
        assert one["error"]["code"] == "no_commit" and one["error"]["help"] == "it has 1 commit", one["error"]

    ok("show: each commit names its parent and says how many it has, and a --rev past the first commit says so with the count", check_show_end)

    # ---------------------------------------------------------------- merges
    # A merge is read against its first parent, as review tools show one: the
    # files it changed there, each with its hunks (git's own default for a
    # merge is a combined diff, `diff --cc` with `@@@` hunks, which leaves out
    # the files only one side changed), and its commit says how many parents
    # it has. Every answer is checked against git's own diff of the merge's
    # first parent and the merge.
    FLAGS = ["-M", "--no-ext-diff", "--no-textconv", "--no-color", "--src-prefix=a/", "--dst-prefix=b/", "--inter-hunk-context=0"]

    def merge_repo():
        m = os.path.join(TMP, "merges")
        os.makedirs(m)
        git(m, "init", "-q", "-b", "main", ".")
        nums = lambda first, last: "".join(f"{i}\n" for i in range(first, last + 1))
        write(f"{m}/a.txt", nums(1, 20))
        write(f"{m}/b.txt", "b\n")
        write(f"{m}/c.txt", "base\n")
        write(f"{m}/moved.txt", nums(1, 8))
        write(f"{m}/keep.txt", "keep\n")
        git(m, "add", "-A")
        git(m, "commit", "-qm", "base")
        # Branches: "clean" changes what nobody else does, "side" what main
        # changes too, "x" and "y" a file each (an octopus merge of both).
        git(m, "checkout", "-qb", "clean")
        write(f"{m}/b.txt", "b\nfrom clean\n")
        write(f"{m}/new-clean.txt", "new from clean\n")
        git(m, "add", "-A")
        git(m, "commit", "-qm", "clean: b and a new file")
        git(m, "checkout", "-q", "-b", "side", "main")
        write(f"{m}/a.txt", nums(1, 20).replace("\n3\n", "\nTHREE\n"))
        write(f"{m}/c.txt", "side\n")
        write(f"{m}/side.txt", "new on the side\nsecond line\n")
        git(m, "mv", "moved.txt", "renamed.txt")
        git(m, "add", "-A")
        git(m, "commit", "-qm", "side: a, c, a new file and a rename")
        for b, f in (("x", "x.txt"), ("y", "y.txt")):
            git(m, "checkout", "-q", "-b", b, "main")
            write(f"{m}/{f}", f"{b}\n")
            git(m, "add", "-A")
            git(m, "commit", "-qm", f"{b}: a file")
        git(m, "checkout", "-q", "main")
        write(f"{m}/a.txt", nums(1, 20).replace("\n17\n", "\nSEVENTEEN\n"))
        write(f"{m}/c.txt", "main\n")
        git(m, "commit", "-qam", "main: a and c")
        # A clean merge, then one with a conflict, resolved by hand (with a
        # line neither side had), then an octopus and one that keeps only
        # main's side (-s ours: nothing changed against its first parent).
        git(m, "merge", "-q", "--no-ff", "clean", "-m", "merge clean")
        r = subprocess.run(["git", "merge", "side", "-m", "merge side"], cwd=m, env=ENV, capture_output=True, text=True)
        assert r.returncode != 0 and "CONFLICT" in r.stdout, r.stdout + r.stderr
        write(f"{m}/c.txt", "main\nand side, resolved\n")
        write(f"{m}/keep.txt", "keep\nchanged while resolving\n")
        git(m, "add", "-A")
        git(m, "commit", "-qm", "merge side, resolved")
        git(m, "merge", "-q", "--no-ff", "x", "y", "-m", "octopus")
        git(m, "checkout", "-q", "-b", "z", "main~3")
        write(f"{m}/z.txt", "z\n")
        git(m, "add", "-A")
        git(m, "commit", "-qm", "z: a file")
        git(m, "checkout", "-q", "main")
        git(m, "merge", "-q", "-s", "ours", "z", "-m", "ours: keep main's side")
        return m

    def first_parent_files(m, rev):
        """(path, status, old path, add, del) for each file of REV against its
        first parent, as git's own diff of the two gives them."""
        names = git(m, "diff", "--name-status", "-z", "-M", f"{rev}^1", rev).split("\0")
        stats = {}
        for field in git(m, "diff", "--numstat", "-M", f"{rev}^1", rev).splitlines():
            add, dele, path = field.split("\t")
            stats[path.split(" => ")[-1].strip("{}") if " => " in path else path] = (int(add), int(dele))
        out, i = [], 0
        while i < len(names) and names[i]:
            code = names[i]
            if code[0] in "RC":
                old, path = names[i + 1], names[i + 2]
                i += 3
            else:
                old, path = None, names[i + 1]
                i += 2
            add, dele = stats.get(path, (None, None))
            out.append((path, code[0], old, add, dele))
        return sorted(out)

    def check_merges():
        m = merge_repo()
        ids = lambda rev: git(m, "rev-list", "--parents", "-n", "1", rev).split()
        # Each merge (and a commit that isn't one): what it changed against
        # its first parent, as git's own diff of the two has it.
        seen = {}
        for rev, parents in (("HEAD", 2), ("HEAD~1", 3), ("HEAD~2", 2), ("HEAD~3", 2), ("HEAD~4", 1), ("HEAD~5", 0), ("HEAD~2^2", 1), ("HEAD~1^3", 1)):
            root = one_root("--root", m, "--source", "show", "--rev", rev)
            assert root["ok"] and root["error"] is None, (rev, root)
            c = root["commit"]
            own = ids(rev)
            assert c["id"] == own[0] and c["parents"] == parents == len(own) - 1, (rev, c, own)
            assert c["parent"] == (own[1] if parents else None), (rev, c)
            files = sorted((f["path"], f["status"], f["old_path"], f["add"], f["del"]) for f in root["files"])
            if parents:
                assert files == [(p, "A" if s == "C" else s, o, a, d) for p, s, o, a, d in first_parent_files(m, rev)], (rev, files, first_parent_files(m, rev))
            seen[rev] = files
            # Each file's diff is git's diff of the first parent and the merge.
            for f in root["files"]:
                d = rift("diff", "--root", m, "--path", f["path"], "--source", "show", "--rev", rev, "--no-syntax")
                if parents:
                    paths = [f["path"]] + ([f["old_path"]] if f["old_path"] else [])
                    want = git(m, "diff", "-U3", *FLAGS, f"{rev}^1", rev, "--", *paths)
                    assert d["patch"] == want, (rev, f["path"], d["patch"], want)
                assert d["hunks"] or f["status"] == "R", (rev, f["path"], d)
                kinds = [l[0] for l in lines_of(d)]
                assert kinds.count("+") == f["add"] and kinds.count("-") == f["del"], (rev, f, kinds)
        # The clean merge: what it brought from its branch, and nothing else.
        assert seen["HEAD~3"] == [("b.txt", "M", None, 1, 0), ("new-clean.txt", "A", None, 1, 0)], seen["HEAD~3"]
        # The conflict, resolved: c.txt against main's side, the file only
        # the side changed, the rename, and the line added while resolving.
        assert seen["HEAD~2"] == [("a.txt", "M", None, 1, 1), ("c.txt", "M", None, 1, 0), ("keep.txt", "M", None, 1, 0),
                                  ("renamed.txt", "R", "moved.txt", 0, 0), ("side.txt", "A", None, 2, 0)], seen["HEAD~2"]
        d = rift("diff", "--root", m, "--path", "c.txt", "--source", "show", "--rev", "HEAD~2")
        assert lines_of(d) == [(" ", 1, 1, "main"), ("+", None, 2, "and side, resolved")], lines_of(d)
        d = rift("diff", "--root", m, "--path", "a.txt", "--source", "show", "--rev", "HEAD~2", "--context", "0")
        assert lines_of(d) == [("-", 3, None, "3"), ("+", None, 3, "THREE")], lines_of(d)
        d = rift("diff", "--root", m, "--path", "side.txt", "--source", "show", "--rev", "HEAD~2")
        assert lines_of(d) == [("+", None, 1, "new on the side"), ("+", None, 2, "second line")], lines_of(d)
        # Coloured too: each version git has (the first parent's and the merge's).
        d = rift("diff", "--root", m, "--path", "a.txt", "--source", "show", "--rev", "HEAD~2")
        assert d["error"] is None and len(d["hunks"]) == 1, d
        # The octopus: three parents, its two branches' files; -s ours: two
        # parents and nothing changed against the first.
        assert seen["HEAD~1"] == [("x.txt", "A", None, 1, 0), ("y.txt", "A", None, 1, 0)], seen["HEAD~1"]
        assert seen["HEAD"] == [], seen["HEAD"]
        # A file the merge didn't change against its first parent.
        e = rift("diff", "--root", m, "--path", "keep.txt", "--source", "show", "--rev", "HEAD~3", code=1)
        assert e["code"] == "no_such_file", e
        # grep reads a merge the same way: the lines it adds against its first
        # parent, and with --all the ones it takes out and those around them.
        g = rift("grep", "--root", m, "--find", "e", "--source", "show", "--rev", "HEAD~2")
        assert [(p["file"], p["lines"][0], p["note"]) for p in g["places"]] == [
            ("a.txt", 3, "THREE"), ("c.txt", 2, "and side, resolved"), ("keep.txt", 2, "changed while resolving"),
            ("side.txt", 1, "new on the side"), ("side.txt", 2, "second line")], g["places"]
        g = rift("grep", "--root", m, "--find", "3", "--all", "--source", "show", "--rev", "HEAD~2")
        assert ("a.txt", 3, "-") in [(p["file"], p["lines"][0], p["side"]) for p in g["places"]], g["places"]
        # Stepping back (HEAD~N, as the panel steps) goes along first parents,
        # through the merges, and ends where they do.
        steps = []
        while True:
            root = one_root("--root", m, "--source", "show", "--rev", f"HEAD~{len(steps)}")
            if not root["ok"]:
                break
            steps.append(root["commit"]["parents"])
        assert steps == [2, 3, 2, 2, 1, 0], steps
        assert root["error"]["code"] == "no_commit" and root["error"]["help"] == "it has 6 commits", root["error"]
        # A file in the merge's own folder below the top, and a merge read
        # from a subfolder: paths from the top, as always.
        sub = os.path.join(m, "sub")
        os.makedirs(sub)
        assert sorted(f["path"] for f in one_root("--root", sub, "--source", "show", "--rev", "HEAD~2")["files"]) == [x[0] for x in seen["HEAD~2"]]

    ok("show: a merge is its change against its first parent (a clean one, one with a conflict resolved, an octopus, -s ours): its files, hunks and grep, each as git's own diff of the two, and its commit says how many parents it has", check_merges)

    # ---------------------------------------------------------------- odd files
    def check_odd():
        write(f"{repo}/with space.md", "a\n")
        write(f"{repo}/it's.txt", "b\n")
        write(f"{repo}/\u00e9t\u00e9.txt", "c\n")
        write(f"{repo}/long.txt", "x" * 5000 + "\n")
        with open(f"{repo}/nonewline.txt", "w") as f:
            f.write("no newline here")
        with open(f"{repo}/crlf.txt", "w", newline="") as f:
            f.write("one\r\ntwo\r\n")
        root = one_root("--root", repo)
        files = by_path(root)
        for name in ["with space.md", "it's.txt", "long.txt", "nonewline.txt", "crlf.txt"]:
            assert name in files, (name, sorted(files))
        assert files["nonewline.txt"]["add"] == 1, "a last line with no newline is still a line"
        # git quotes a path with characters outside ASCII unless told not to;
        # whichever it does, rift can ask for that file's diff again.
        accented = [p for p in files if "t" in p and p.endswith(".txt") and p not in ("it's.txt", "long.txt", "nonewline.txt", "crlf.txt", "fresh.txt")]
        assert accented, sorted(files)
        spaced = rift("diff", "--root", repo, "--path", "with space.md")
        assert lines_of(spaced) == [("+", None, 1, "a")], lines_of(spaced)
        quoted = rift("diff", "--root", repo, "--path", "it's.txt")
        assert lines_of(quoted) == [("+", None, 1, "b")], lines_of(quoted)
        long_one = rift("diff", "--root", repo, "--path", "long.txt")
        line = [l for h in long_one["hunks"] for l in h["lines"]][0]
        assert line["cut"] and len(line["text"]) < 5000, len(line["text"])
        assert line["text"].endswith("\u2026"), line["text"][-10:]
        none = rift("diff", "--root", repo, "--path", "nonewline.txt")
        kinds = [l["kind"] for h in none["hunks"] for l in h["lines"]]
        assert "\\" in kinds, kinds
        crlf = rift("diff", "--root", repo, "--path", "crlf.txt")
        assert [l[3] for l in lines_of(crlf)] == ["one", "two"], lines_of(crlf)

    ok("names with spaces, quotes and accents; a very long line; no newline at the end; CRLF", check_odd)

    def check_tab_name():
        # A new file whose name has a tab in it: its patch names it the way
        # git would (in quotes), so the patch reads as one file and goes back.
        odd = os.path.join(TMP, "tabname")
        os.makedirs(odd)
        git(odd, "init", "-q", "-b", "main")
        write(f"{odd}/keep.txt", "k\n")
        git(odd, "add", "-A")
        git(odd, "commit", "-q", "-m", "one")
        name = "tab\there.txt"
        write(f"{odd}/{name}", "one\ntwo\n")
        files = by_path(one_root("--root", odd))
        assert name in files and files[name]["untracked"], sorted(files)
        d = rift("diff", "--root", odd, "--path", name)
        assert '"b/tab\\there.txt"' in d["patch"], d["patch"]
        path = os.path.join(TMP, "tabname.diff")
        write(path, d["patch"])
        out = rift("patch", "--root", odd, "--patch", path)
        assert [f["path"] for f in out["files"]] == [name], out["files"]
        back = rift("apply", "--root", odd, "--patch", path, "--reverse", "--check")
        assert back["checked"] is True and back["files"] == [name], back

    ok("a new file with a tab in its name: its patch quotes it, reads as one file, and goes back", check_tab_name)

    def check_header_shaped_lines():
        # In SQL a comment starts "-- ": removed, git writes it "--- old",
        # and an added "++ x" reads "+++ x"; both stay lines of the diff.
        sql = os.path.join(TMP, "sql")
        os.makedirs(sql)
        git(sql, "init", "-q", "-b", "main")
        write(f"{sql}/q.sql", "-- old\nselect 1;\n-- gone\n")
        git(sql, "add", "-A")
        git(sql, "commit", "-q", "-m", "one")
        write(f"{sql}/q.sql", "-- new\nselect 1;\n++ x\n")
        got = lines_of(rift("diff", "--root", sql, "--path", "q.sql"))
        assert got == [("-", 1, None, "-- old"), ("+", None, 1, "-- new"), (" ", 2, 2, "select 1;"),
                       ("-", 3, None, "-- gone"), ("+", None, 3, "++ x")], got
        # Taking that change back out finds it whole.
        d = rift("diff", "--root", sql, "--path", "q.sql")
        with open(os.path.join(TMP, "sql.diff"), "w") as fh:
            fh.write(d["patch"])
        assert [f["path"] for f in rift("patch", "--root", sql, "--patch", os.path.join(TMP, "sql.diff"))["files"]] == ["q.sql"]
        rift("apply", "--root", sql, "--patch", os.path.join(TMP, "sql.diff"), "--reverse")
        assert open(f"{sql}/q.sql").read() == "-- old\nselect 1;\n-- gone\n"

    ok("diff: removed and added lines that read like file headers stay lines", check_header_shaped_lines)

    def check_odd_tops():
        # A repository whose top folder's name ends in a space (or two, a tab,
        # a no-break space, a CR) reads exactly as one whose name doesn't:
        # git's lines are read up to their newline, nothing trimmed off them
        # (trimmed, the top was a folder that isn't there).
        dated = {**ENV, "GIT_AUTHOR_DATE": "2026-01-02T03:04:05Z", "GIT_COMMITTER_DATE": "2026-01-02T03:04:05Z"}
        tops = os.path.join(TMP, "tops")
        text = os.path.join(TMP, "tops-places.txt")
        write(text, "a.txt:2 the second\nsub/b.txt:1 and the other\n")

        def make(name, store=None):
            r = os.path.join(tops, name)
            os.makedirs(os.path.join(r, "sub"))
            subprocess.run(["git", "init", "-q", "-b", "main", *([f"--separate-git-dir={store}"] if store else []), "."], cwd=r, env=ENV, check=True)
            write(f"{r}/a.txt", "one\ntwo\nthree\n")
            write(f"{r}/sub/b.txt", "b\n")
            git(r, "add", "-A")
            subprocess.run(["git", "commit", "-qm", "one"], cwd=r, env=dated, check=True)
            write(f"{r}/a.txt", "one\nTWO\nthree\n")
            write(f"{r}/c.txt", "new\n")
            return r

        def answers(r):
            return [rift(*args) for args in (
                ["scan", "--root", r], ["scan", "--root", f"{r}/sub"], ["scan", "--root", r, "--source", "todo"],
                ["scan", "--root", r, "--source", "staged"], ["scan", "--root", r, "--source", "show", "--rev", "HEAD"],
                ["diff", "--root", r, "--path", "a.txt"], ["diff", "--root", f"{r}/sub", "--path", "c.txt"],
                ["diff", "--root", r, "--path", "sub/b.txt", "--source", "show", "--rev", "HEAD"],
                ["show", "--root", r, "--path", "a.txt", "--lines", "2"], ["show", "--root", f"{r}/sub", "--path", "sub/b.txt"],
                ["grep", "--root", r, "--find", "TWO"], ["places", "--root", r, "--text", text],
                ["places", "--root", f"{r}/sub", "--text", text])]

        plain = make("x")
        want = answers(plain)
        assert want[0]["roots"][0]["repo"]["name"] == "x" and [f["path"] for f in want[0]["roots"][0]["files"]] == ["a.txt", "c.txt"], want[0]
        for end in [" ", "  ", "\t", "\u00a0", "\r"]:
            r = make("x" + end)
            real, real_plain = os.path.realpath(r), os.path.realpath(plain)

            def as_plain(v):
                if isinstance(v, dict):
                    return {k: as_plain(x) for k, x in v.items()}
                if isinstance(v, list):
                    return [as_plain(x) for x in v]
                if isinstance(v, str):
                    return "x" if v == "x" + end else v.replace(real, real_plain).replace(r, plain)
                return v

            got = answers(r)
            assert got[0]["roots"][0]["repo"]["top"] == real, (repr(end), got[0])
            for g, w in zip(got, want):
                assert as_plain(g) == w, (repr(end), g, w)
            # Staged and taken back there, as git sees it, and thrown away and
            # put back; the repository beside it whose name is the trimmed one
            # ("x") is never touched (trimmed, rift staged and threw away there).
            beside = (open(f"{plain}/a.txt").read(), git(plain, "status", "--porcelain"))
            staged = rift("stage", "--root", r, "--path", "a.txt")
            assert git(r, "diff", "--cached", "--name-only") == "a.txt\n", repr(end)
            rift("undo", "--root", r, "--undo", staged["undo"])
            assert git(r, "diff", "--cached", "--name-only") == "", repr(end)
            thrown = rift("discard", "--root", r, "--path", "a.txt")
            assert open(f"{r}/a.txt").read() == "one\ntwo\nthree\n", repr(end)
            rift("undo", "--root", r, "--undo", thrown["undo"])
            assert open(f"{r}/a.txt").read() == "one\nTWO\nthree\n", repr(end)
            assert (open(f"{plain}/a.txt").read(), git(plain, "status", "--porcelain")) == beside, repr(end)
        # A whole path through such a folder is a place too.
        write(text, f"{tops}/x /sub/b.txt:1 by its whole path\n")
        got = [(p["top"], p["file"], p["note"]) for p in rift("places", "--root", f"{tops}/x ", "--text", text)["places"]]
        assert got == [(os.path.realpath(f"{tops}/x "), "sub/b.txt", "by its whole path")], got
        # A git dir elsewhere whose name ends in a space names the repository
        # with it.
        sep = make("sep", store=os.path.join(tops, "store "))
        assert one_root("--root", sep)["repo"]["name"] == "store ", one_root("--root", sep)["repo"]

    ok("a repository whose top folder's name ends in a space (or a tab, a no-break space, a CR) reads as any other: every view, its places, staging, throwing away and undo, and the repository beside it with the trimmed name is never touched", check_odd_tops)

    # ---------------------------------------------------------------- folders that aren't repos
    def check_plain_folder():
        plain = os.path.join(TMP, "plain")
        os.makedirs(plain)
        write(f"{plain}/a.txt", "a\n")
        root = one_root("--root", plain)
        assert root["ok"] and root["repo"] is None and root["files"] == [], root
        assert root["error"] is None, "not being a repository isn't a fault"
        out = rift("diff", "--root", plain, "--path", "a.txt", code=1)
        assert out["kind"] == "error" and out["code"] == "not_a_repo", out

    ok("a folder that isn't a repository: no repo, no files, no error", check_plain_folder)

    def check_gone_worktree():
        # A linked worktree whose repository was deleted: its .git file names
        # a git folder that isn't there any more. git 2.56 and newer say
        # "gitfile does not point to a valid repository", older gits "not a
        # git repository: <that folder>": either way a folder in no
        # repository, as a plain one is, whatever the git.
        main = os.path.join(TMP, "gone-main")
        os.makedirs(main)
        git(main, "init", "-q", "-b", "main", ".")
        write(f"{main}/a.txt", "one\n")
        git(main, "add", "-A")
        git(main, "commit", "-qm", "one")
        wt = os.path.join(TMP, "gone-wt")
        git(main, "worktree", "add", "-q", "--detach", wt)
        write(f"{wt}/a.txt", "ONE\n")
        shutil.rmtree(main)
        root = one_root("--root", wt)
        assert root["ok"] and root["repo"] is None and root["files"] == [] and root["error"] is None, root
        out = rift("diff", "--root", wt, "--path", "a.txt", code=1)
        assert out["kind"] == "error" and out["code"] == "not_a_repo", out

    ok("a worktree whose repository was deleted: a folder in no repository, whatever git's words (no repo, no files, no error)", check_gone_worktree)

    def check_many_roots():
        plain = os.path.join(TMP, "plain")
        out = rift("scan", "--root", repo, "--root", plain, "--root", os.path.join(TMP, "nope"))
        assert len(out["roots"]) == 3, out
        assert out["roots"][0]["repo"]["name"] == "api"
        assert out["roots"][1]["repo"] is None
        bad = out["roots"][2]
        assert bad["ok"] is False and bad["error"]["code"] == "no_folder", bad
        assert bad["root"].endswith("nope"), bad
        # Each answer names the --root it is for, spelled as given: the real
        # path can differ (here a link on the way, or a trailing slash).
        odd = os.path.join(TMP, "via-link")
        os.symlink(repo, odd)
        again = rift("scan", "--root", odd + "/", "--root", plain)["roots"]
        assert [x["given"] for x in again] == [odd + "/", plain], again
        assert again[0]["root"] == os.path.realpath(repo) and again[0]["repo"]["name"] == "api", again[0]["root"]
        assert [x["given"] for x in out["roots"]] == [repo, plain, os.path.join(TMP, "nope")]

    ok("several folders at once: one that can't be read doesn't stop the others", check_many_roots)

    # ---------------------------------------------------------------- a repo with no commit
    def check_initial():
        fresh = os.path.join(TMP, "brand-new")
        os.makedirs(fresh)
        git(fresh, "init", "-q", "-b", "main", ".")
        write(f"{fresh}/a.txt", "one\ntwo\n")
        write(f"{fresh}/staged.txt", "s\n")
        git(fresh, "add", "staged.txt")
        root = one_root("--root", fresh)
        assert root["repo"]["initial"] is True and root["repo"]["head"] is None, root["repo"]
        files = by_path(root)
        assert files["staged.txt"]["status"] == "A" and files["staged.txt"]["add"] == 1, files
        assert files["a.txt"]["untracked"] and files["a.txt"]["add"] == 2, files
        d = rift("diff", "--root", fresh, "--path", "staged.txt")
        assert lines_of(d) == [("+", None, 1, "s")], lines_of(d)
        d2 = rift("diff", "--root", fresh, "--path", "a.txt")
        assert [l[3] for l in lines_of(d2)] == ["one", "two"], lines_of(d2)

    ok("a repository with no commit yet: everything in it is new", check_initial)

    def check_detached():
        where = os.path.join(TMP, "api")
        git(where, "stash", "-q", "-u")
        git(where, "checkout", "-q", "--detach", first)
        root = one_root("--root", where)
        assert root["repo"]["detached"] is True and root["repo"]["branch"] is None, root["repo"]
        git(where, "checkout", "-q", "main")
        git(where, "stash", "pop", "-q")

    ok("a detached head has no branch and still reads", check_detached)

    # ---------------------------------------------------------------- what it says when it can't
    def check_errors():
        for args, code in [
            (("nope",), "bad_args"),
            (("scan", "--nope"), "bad_args"),
            (("scan",), "bad_args"),
            (("diff", "--root", repo), "bad_args"),
            (("scan", "--root", repo, "--source", "sideways"), "bad_args"),
            (("scan", "--root", repo, "--context"), "bad_args"),
            (("scan", "--root", repo, "--context", "ten"), "bad_args"),
            (("diff", "--root", repo, "--path", "keep.txt"), "no_such_file"),
            (("diff", "--root", repo, "--path", "src/main.rs", "--source", "show", "--rev", "nosuchrev"), "no_commit"),
            (("scan", "--root", f"{repo}/keep.txt"), None),
        ]:
            out = rift(*args, code=1) if code else rift(*args)
            if code:
                assert out["kind"] == "error" and out["code"] == code, (args, out)
                assert out["message"] and not out["message"].endswith("."), out
            else:
                assert out["roots"][0]["error"]["code"] == "no_folder", out

    ok("every refusal comes back with a code the panel can act on", check_errors)

    def check_gone_folder():
        # A folder that isn't there when git is to run in it (gone since rift
        # found it, or a top git named that isn't there, as the stand-in git
        # here names one) is no_folder, said of that folder, and nothing is
        # written; only a git that can't be found is no_git.
        r = os.path.join(TMP, "gone-top")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/a.txt", "one\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "one")
        write(f"{r}/a.txt", "ONE\n")
        bin_dir = os.path.join(TMP, "gone-git")
        os.makedirs(bin_dir)
        with open(os.path.join(bin_dir, "git"), "w") as fh:
            fh.write(f"#!{sys.executable}\n" + (
                "import os, subprocess, sys\n"
                "r = subprocess.run([os.environ['RIFT_TEST_REAL_GIT'], *sys.argv[1:]], capture_output=True)\n"
                "out = r.stdout\n"
                "if r.returncode == 0 and 'rev-parse' in sys.argv and '--show-toplevel' in sys.argv:\n"
                "    top, nl, rest = out.partition(b'\\n')\n"
                "    out = top + b'-gone' + nl + rest\n"
                "sys.stdout.buffer.write(out)\n"
                "sys.stderr.buffer.write(r.stderr)\n"
                "sys.exit(r.returncode)\n"))
        os.chmod(os.path.join(bin_dir, "git"), 0o755)
        env = {**ENV, "PATH": bin_dir + os.pathsep + ENV["PATH"], "RIFT_TEST_REAL_GIT": shutil.which("git", path=ENV.get("PATH"))}
        patch = os.path.join(TMP, "gone.diff")
        write(patch, "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-ONE\n+one\n")
        gone = os.path.realpath(r) + "-gone"

        def run(*args):
            res = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
            return res.returncode, json.loads(res.stdout)

        code, out = run("scan", "--root", r)
        err = out["roots"][0]["error"]
        assert (code, err["code"], err["message"], err["help"]) == (0, "no_folder", f"no such folder: {gone}", None), out
        for args in (["diff", "--root", r, "--path", "a.txt"], ["stage", "--root", r, "--path", "a.txt"],
                     ["discard", "--root", r, "--path", "a.txt"], ["grep", "--root", r, "--find", "ONE"],
                     ["apply", "--root", r, "--patch", patch], ["apply", "--root", r, "--patch", patch, "--check"]):
            code, out = run(*args)
            assert (code, out["code"], out["message"]) == (1, "no_folder", f"no such folder: {gone}"), (args, out)
        assert git(r, "status", "--porcelain") == " M a.txt\n" and open(f"{r}/a.txt").read() == "ONE\n", "nothing written"
        # No git to run: no_git, as ever.
        lost = {**ENV, "PATH": os.path.join(TMP, "no-such-bin")}
        for args in (["scan", "--root", r], ["diff", "--root", r, "--path", "a.txt"]):
            res = subprocess.run([BIN, *args], env=lost, capture_output=True, text=True)
            out = json.loads(res.stdout)
            out = out["roots"][0]["error"] if out["kind"] == "scan" else out
            assert (out["code"], out["message"]) == ("no_git", "git isn't installed, or isn't on PATH"), (args, out)

    ok("a folder that isn't there when git is to run in it is no_folder, said of that folder, and nothing is written; only a git that can't be found is no_git", check_gone_folder)

    def check_terminal_errors():
        # In a terminal the same failure is drawn the way rustc and nushell
        # draw theirs, on stderr, and nothing goes to stdout.
        main, side = pty.openpty()
        # A whole command that can't run (a folder that isn't there); a single
        # folder's trouble inside a scan travels in the JSON instead.
        p = subprocess.Popen(
            [BIN, "diff", "--root", os.path.join(TMP, "nope"), "--path", "a.txt"],
            stdout=side, stderr=side, env=ENV,
        )
        os.close(side)
        out = b""
        while True:
            try:
                chunk = os.read(main, 4096)
            except OSError:
                break
            if not chunk:
                break
            out += chunk
        os.close(main)
        assert p.wait() == 1, p.returncode
        text = out.decode("utf-8", "replace")
        assert "rift::no_folder" in text, text[:300]
        assert "no such folder" in text, text[:300]
        assert "{" not in text, f"no JSON for a person: {text[:200]}"

    ok("in a terminal the error is drawn for a person, not as JSON", check_terminal_errors)

    def check_help_and_version():
        v = rift("version")
        assert v["kind"] == "version" and v["version"].count(".") == 2, v
        assert rift("--version")["kind"] == "version"
        r = subprocess.run([BIN, "--help"], env=ENV, capture_output=True, text=True)
        assert r.returncode == 0 and "rift scan" in r.stdout, r.stdout[:200]

    ok("version and help", check_help_and_version)

    # ---------------------------------------------------------------- a big change
    def check_big():
        big = os.path.join(TMP, "big")
        os.makedirs(big)
        git(big, "init", "-q", "-b", "main", ".")
        for i in range(400):
            write(f"{big}/f{i:03}.txt", f"line one of {i}\nline two\nline three\n")
        git(big, "add", "-A")
        git(big, "commit", "-qm", "first")
        for i in range(400):
            write(f"{big}/f{i:03}.txt", f"line one of {i}\nline two changed\nline three\nline four\n")
        started = time.monotonic()
        root = one_root("--root", big)
        took = time.monotonic() - started
        assert len(root["files"]) == 400, len(root["files"])
        assert root["add"] == 800 and root["del"] == 400, (root["add"], root["del"])
        assert took < 10, f"a 400-file change took {took:.1f}s"
        # A diff of thousands of lines is cut, and says so.
        write(f"{big}/huge.txt", "".join(f"line {i}\n" for i in range(9000)))
        d = rift("diff", "--root", big, "--path", "huge.txt")
        assert d["truncated"] is True, d["truncated"]
        assert sum(len(h["lines"]) for h in d["hunks"]) <= 4000, sum(len(h["lines"]) for h in d["hunks"])

    ok("400 changed files read at once, and a diff too long to send is cut", check_big)

finally:
    shutil.rmtree(TMP, ignore_errors=True)


# ---- Part two: messages, patches and applying them ---------------------------------
# (The first part's folder is gone by now; this makes its own.)
TMP2 = tempfile.mkdtemp(prefix="rift-e2e2.")
try:
    repo = os.path.join(TMP2, "api")
    os.makedirs(repo)
    git(repo, "init", "-q", "-b", "main", ".")
    write(f"{repo}/a.txt", "one\ntwo\nthree\n")
    write(f"{repo}/src/app.ts", "const x = 1;\nexport default x;\n")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "first")

    def msg(obj, name="msg.json"):
        path = os.path.join(TMP2, name)
        write(path, json.dumps(obj))
        return path

    code_msg = {"rift": 1, "places": [
        {"file": "a.txt", "lines": [2, 2], "code": "two", "replace_with": "TWO\nand a half", "note": "why not"}]}

    def check_check():
        out = rift("check", "--message", msg(code_msg))
        assert out["kind"] == "check" and out["message"] == "code", out
        assert out["places"][0]["answered"] is True
        assert out["places"][0]["lines"] == [2, 2]
        # And the same message without an answer is still a good message.
        bare = {"rift": 1, "places": [{"file": "a.txt", "lines": [1, 1], "code": "one",
                                                       "replace_with": None, "note": None}]}
        assert rift("check", "--message", msg(bare, "bare.json"))["places"][0]["answered"] is False
        # What isn't one says why, with a code the panel can act on.
        for text, want in [("nope", "isn't JSON"), ('{"places":[]}', 'no "rift"'),
                           ('{"rift":1,"kind":"code"}', 'no "places" and no "diff"'),
                           ('{"rift":1,"places":[],"diff":"x"}', "both"),
                           ('{"rift":1,"places":[{"file":"/etc/passwd","lines":[1,1]}]}', "outside the folder")]:
            write(os.path.join(TMP2, "bad.json"), text)
            out = rift("check", "--message", os.path.join(TMP2, "bad.json"), code=1)
            assert out["code"] == "bad_message" and want in out["message"], (text, out)
            assert out["help"], out

    ok("check: a message read back, and what isn't one says why", check_check)

    def check_patch():
        out = rift("patch", "--root", repo, "--message", msg(code_msg))
        assert out["kind"] == "patch" and out["lands"] is True and out["why"] is None, out
        assert [f["path"] for f in out["files"]] == ["a.txt"], out["files"]
        assert (out["files"][0]["add"], out["files"][0]["del"]) == (2, 1), out["files"][0]
        kinds = [l["kind"] for h in out["files"][0]["hunks"] for l in h["lines"]]
        assert kinds == ["-", "+", "+"], kinds
        assert out["patch"].startswith("diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -2,1 +2,2 @@\n"), out["patch"]
        # Nothing changed yet.
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n"

    ok("patch: what a message would change, taken apart, with nothing changed yet", check_patch)

    def check_apply():
        out = rift("apply", "--root", repo, "--message", msg(code_msg))
        assert out["kind"] == "applied" and out["files"] == ["a.txt"], out
        assert open(f"{repo}/a.txt").read() == "one\nTWO\nand a half\nthree\n"
        undo = out["undo"]
        assert os.path.exists(undo), undo
        # The patch applied backwards is the undo, exactly.
        back = rift("apply", "--root", repo, "--patch", undo, "--reverse")
        assert back["reverse"] is True
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n", "undone"
        # --check changes nothing and says whether it would land.
        c = rift("apply", "--root", repo, "--message", msg(code_msg), "--check")
        assert c["checked"] is True and c["undo"] is None
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n"

    ok("apply: the change made, and the same patch backwards puts it back", check_apply)

    def check_moved_and_changed():
        # The same message after two lines were added above it: the code moved,
        # so it still lands, in the right place.
        write(f"{repo}/a.txt", "new\nalso new\none\ntwo\nthree\n")
        rift("apply", "--root", repo, "--message", msg(code_msg))
        assert open(f"{repo}/a.txt").read() == "new\nalso new\none\nTWO\nand a half\nthree\n"
        # And after those lines changed: refused, not put somewhere wrong.
        write(f"{repo}/a.txt", "one\nsomething else\nthree\n")
        out = rift("apply", "--root", repo, "--message", msg(code_msg), code=1)
        assert out["code"] == "apply_failed" and "aren't there any more" in out["message"], out
        assert open(f"{repo}/a.txt").read() == "one\nsomething else\nthree\n", "left alone"
        write(f"{repo}/a.txt", "one\ntwo\nthree\n")

    ok("a change whose code moved still lands; one whose code changed is refused", check_moved_and_changed)

    def check_many_files():
        patch = ("--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-one\n+ONE\n"
                 "--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1,1 +1,1 @@\n-const x = 1;\n+const x = 2;\n")
        path = os.path.join(TMP2, "both.diff")
        write(path, patch)
        out = rift("patch", "--root", repo, "--patch", path)
        assert [f["path"] for f in out["files"]] == ["a.txt", "src/app.ts"], out["files"]
        # Only one of them: the other is left alone (all or nothing, per run).
        rift("apply", "--root", repo, "--patch", path, "--only", "src/app.ts")
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n", "left out"
        assert open(f"{repo}/src/app.ts").read() == "const x = 2;\nexport default x;\n"
        # Then both: the first still lands, the second is already there, so the
        # whole run is refused and nothing moves.
        out = rift("apply", "--root", repo, "--patch", path, code=1)
        assert out["code"] == "apply_failed", out
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n", "all or nothing"
        rift("apply", "--root", repo, "--patch", path, "--only", "src/app.ts", "--reverse")
        assert open(f"{repo}/src/app.ts").read() == "const x = 1;\nexport default x;\n"
        # And whole, with no "diff --git" lines between the files: both land,
        # and backwards both go back.
        out = rift("apply", "--root", repo, "--patch", path)
        assert out["files"] == ["a.txt", "src/app.ts"], out
        assert open(f"{repo}/a.txt").read() == "ONE\ntwo\nthree\n"
        assert open(f"{repo}/src/app.ts").read() == "const x = 2;\nexport default x;\n"
        rift("apply", "--root", repo, "--patch", out["undo"], "--reverse")
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n"
        assert open(f"{repo}/src/app.ts").read() == "const x = 1;\nexport default x;\n"
        out = rift("apply", "--root", repo, "--patch", path, "--only", "nothing.txt", code=1)
        assert "nothing for nothing.txt" in out["message"], out

    ok("a patch across files: all of it or none, and --only leaves the rest alone", check_many_files)

    def check_many_places():
        # Two answered places in one file, named bottom first: one part of
        # the patch, both land, and each is a change of its own for --only.
        write(f"{repo}/thirty.txt", "".join(f"line {i}\n" for i in range(1, 31)))
        git(repo, "add", "-A")
        git(repo, "commit", "-qm", "thirty")
        two = {"rift": 1, "places": [
            {"file": "thirty.txt", "lines": [29, 29], "code": "line 29", "replace_with": "Y"},
            {"file": "thirty.txt", "lines": [2, 2], "code": "line 2", "replace_with": "X\nX and a half"},
            {"file": "a.txt", "lines": [3, 3], "code": "three", "replace_with": "THREE"}]}
        out = rift("patch", "--root", repo, "--message", msg(two, "two.json"))
        assert out["lands"] is True and out["why"] is None, out
        assert [f["path"] for f in out["files"]] == ["thirty.txt", "a.txt"], out["files"]
        hunks = out["files"][0]["hunks"]
        assert [(h["old_start"], h["new_start"]) for h in hunks] == [(2, 2), (29, 30)], hunks
        done = rift("apply", "--root", repo, "--message", msg(two, "two.json"))
        now = open(f"{repo}/thirty.txt").read().split("\n")
        assert (now[1], now[2], now[29], len(now)) == ("X", "X and a half", "Y", 32), now
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nTHREE\n"
        rift("apply", "--root", repo, "--patch", done["undo"], "--reverse")
        assert git(repo, "status", "--porcelain") == "", "all put back"
        # Only the second change of the file: the first line stays as it was.
        rift("apply", "--root", repo, "--message", msg(two, "two.json"), "--only", "thirty.txt@2")
        now = open(f"{repo}/thirty.txt").read().split("\n")
        assert (now[1], now[28]) == ("line 2", "Y"), now
        git(repo, "checkout", "--", "thirty.txt")
        # Two places that share a line: no telling which answer wins.
        both = {"rift": 1, "places": [
            {"file": "thirty.txt", "lines": [4, 6], "code": "line 4\nline 5\nline 6", "replace_with": "A"},
            {"file": "thirty.txt", "lines": [6, 7], "code": "line 6\nline 7", "replace_with": "B"}]}
        out = rift("apply", "--root", repo, "--message", msg(both, "both.json"), code=1)
        assert out["code"] == "bad_message" and out["message"] == "two places in thirty.txt share lines: 4-6 and 6-7", out
        assert git(repo, "status", "--porcelain") == "", "nothing moved"

    ok("a message with several places: one file's places are one part, each its own change; shared lines refused", check_many_places)

    def check_line_endings():
        # A file written with \r\n keeps them; a file with no newline at its
        # end still has none, and its last line can be changed.
        with open(f"{repo}/win.txt", "wb") as f:
            f.write(b"one\r\ntwo\r\nthree\r\n")
        with open(f"{repo}/open.txt", "wb") as f:
            f.write(b"one\ntwo\nthree")
        git(repo, "add", "-A")
        git(repo, "commit", "-qm", "endings")
        m = {"rift": 1, "places": [
            {"file": "win.txt", "lines": [2, 2], "code": "two", "replace_with": "TWO\nand a half"},
            {"file": "open.txt", "lines": [3, 3], "code": "three", "replace_with": "THREE"}]}
        out = rift("patch", "--root", repo, "--message", msg(m, "endings.json"))
        assert out["lands"] is True, out
        done = rift("apply", "--root", repo, "--message", msg(m, "endings.json"))
        assert open(f"{repo}/win.txt", "rb").read() == b"one\r\nTWO\r\nand a half\r\nthree\r\n"
        assert open(f"{repo}/open.txt", "rb").read() == b"one\ntwo\nTHREE"
        rift("apply", "--root", repo, "--patch", done["undo"], "--reverse")
        assert git(repo, "status", "--porcelain") == "", "and back, byte for byte"

    ok("a change keeps a file's line endings: \\r\\n, and no newline at the end", check_line_endings)

    def check_counts_by_hand():
        # An agent's patch whose @@ counts are wrong, in a plain diff of two
        # files: Rift counts the lines, shows them, and they land.
        hand = ("--- a/a.txt\n+++ b/a.txt\n@@ -1,9 +1,9 @@\n-one\n+ONE\n two\n"
                "--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1 +1 @@\n-const x = 1;\n-export default x;\n+export default 2;\n")
        path = os.path.join(TMP2, "hand.diff")
        write(path, hand)
        out = rift("patch", "--root", repo, "--patch", path)
        assert out["lands"] is True, out
        assert [(f["path"], f["add"], f["del"]) for f in out["files"]] == [("a.txt", 1, 1), ("src/app.ts", 1, 2)], out["files"]
        assert "@@ -1,2 +1,2 @@" in out["patch"] and "@@ -1,2 +1,1 @@" in out["patch"], out["patch"]
        done = rift("apply", "--root", repo, "--patch", path)
        assert open(f"{repo}/a.txt").read() == "ONE\ntwo\nthree\n"
        assert open(f"{repo}/src/app.ts").read() == "export default 2;\n"
        rift("apply", "--root", repo, "--patch", done["undo"], "--reverse")
        assert git(repo, "status", "--porcelain") == "", "and back"

    ok("a patch whose @@ counts were written by hand still lands, file by file", check_counts_by_hand)

    def check_propose():
        patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-one\n+ONE\n"
        path = os.path.join(TMP2, "one.diff")
        write(path, patch)
        out = rift("propose", "--root", repo, "--patch", path, "--from", "Kiro", "--note", "shout it")
        # A message has no kind: its diff says what it is.
        assert out["rift"] == 1 and "kind" not in out and set(out) == {"rift", "from", "root", "note", "base", "diff"}, out
        assert out["from"] == "Kiro" and out["note"] == "shout it"
        assert out["root"].endswith("api") and out["diff"] == patch
        assert len(out["base"]) == 40, out["base"]
        # And that message is one Rift reads back and can apply.
        wrapped = msg(out, "wrapped.json")
        assert rift("check", "--message", wrapped)["message"] == "change"
        rift("apply", "--root", repo, "--message", wrapped)
        assert open(f"{repo}/a.txt").read() == "ONE\ntwo\nthree\n"
        rift("apply", "--root", repo, "--message", wrapped, "--reverse")
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n"
        # A message's diff whose last line has no newline after it lands too.
        bare = msg({"rift": 1, "from": "Kiro", "diff": patch.rstrip("\n")}, "bare-diff.json")
        rift("apply", "--root", repo, "--message", bare)
        assert open(f"{repo}/a.txt").read() == "ONE\ntwo\nthree\n"
        rift("apply", "--root", repo, "--message", bare, "--reverse")
        assert open(f"{repo}/a.txt").read() == "one\ntwo\nthree\n"
        out = rift("propose", "--root", repo, "--patch", path, code=1)
        assert "--from says who" in out["message"], out

    ok("propose: a diff wrapped as a message, which Rift reads back and applies", check_propose)

    def check_one_change():
        # Two changes in one file, far apart, so git writes two hunks.
        write(f"{repo}/long.txt", "".join(f"line {i}\n" for i in range(1, 41)))
        git(repo, "add", "-A")
        git(repo, "commit", "-qm", "long")
        lines = [f"line {i}\n" for i in range(1, 41)]
        lines[1] = "LINE 2\n"
        lines[29] = "LINE 30\n"
        write(f"{repo}/long.txt", "".join(lines))
        patch = git(repo, "diff", "--", "long.txt")
        git(repo, "checkout", "--", "long.txt")
        path = os.path.join(TMP2, "two.diff")
        write(path, patch)
        out = rift("patch", "--root", repo, "--patch", path)
        assert len(out["files"]) == 1 and len(out["files"][0]["hunks"]) == 2, out["files"]
        # Just the second one: the first line is left as it was.
        rift("apply", "--root", repo, "--patch", path, "--only", "long.txt@2")
        now = open(f"{repo}/long.txt").read().split("\n")
        assert now[1] == "line 2" and now[29] == "LINE 30", now[:3]
        # Then the first, on top of it: both are in.
        rift("apply", "--root", repo, "--patch", path, "--only", "long.txt@1")
        now = open(f"{repo}/long.txt").read().split("\n")
        assert now[1] == "LINE 2" and now[29] == "LINE 30", now[:3]
        # A change that isn't there is refused by name, before anything moves.
        out = rift("apply", "--root", repo, "--patch", path, "--only", "long.txt@3", code=1)
        assert out["code"] == "bad_args" and "has 2 changes" in out["message"], out
        git(repo, "checkout", "--", "long.txt")

    ok("--only takes one change out of a file and leaves the rest of it alone", check_one_change)

    def check_words():
        # What a message says about itself comes back with the patch, so the
        # panel can show who it is from and why before anybody says yes.
        patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-one\n+ONE\n"
        path = os.path.join(TMP2, "words.diff")
        write(path, patch)
        sent = rift("propose", "--root", repo, "--patch", path, "--from", "Kiro", "--note", "shout it")
        out = rift("patch", "--root", repo, "--message", msg(sent, "words.json"))
        assert out["from"] == "Kiro" and out["note"] == "shout it", out
        assert len(out["base"]) == 40 and out["notes"] == [], out
        # A remark on some lines comes back the same way.
        out = rift("patch", "--root", repo, "--message", msg(
            {"rift": 1, "places": [
                {"file": "a.txt", "lines": [1, 1], "code": "one", "replace_with": "ONE", "note": "louder"},
                {"file": "a.txt", "lines": [2, 2], "code": "two", "replace_with": "TWO", "note": None}]},
            "noted.json"))
        assert out["notes"] == [{"file": "a.txt", "lines": [1, 1], "note": "louder", "state": "here"}], out["notes"]
        assert out["from"] is None and out["note"] is None, out
        # A bare patch says nothing about itself, and admits it.
        out = rift("patch", "--root", repo, "--patch", path)
        assert out["from"] is None and out["note"] is None and out["base"] is None and out["notes"] == [], out

    ok("patch: who a change is from, what it is for, and a remark on some lines", check_words)

    def check_pointers():
        # A message that only points at lines (an agent's review: notes, no
        # answers) changes nothing; it comes back as places, each with where
        # its code is now.
        write(f"{repo}/b.txt", "alpha\nbeta\ngamma\nbeta\n")
        git(repo, "add", "-A")
        git(repo, "commit", "-qm", "b")
        review = {"rift": 1, "places": [
            {"file": "b.txt", "lines": [1, 1], "code": "alpha", "replace_with": None, "note": "a name"},
            {"file": "b.txt", "lines": [1, 1], "code": "gamma", "replace_with": None, "note": "found it"},
            {"file": "b.txt", "lines": [3, 3], "code": "delta", "replace_with": None, "note": "gone"},
            {"file": "b.txt", "lines": [1, 1], "code": "beta", "replace_with": None, "note": None},
            {"file": "nope.txt", "lines": [1, 1], "code": "x", "replace_with": None, "note": None}]}
        out = rift("patch", "--root", repo, "--message", msg(review, "review.json"))
        assert out["files"] == [] and out["patch"] == "" and out["lands"] is False, out
        states = [(p["state"], p["at"]) for p in out["places"]]
        assert states == [("here", [1, 1]), ("moved", [3, 3]), ("changed", None), ("twice", None), ("missing", None)], states
        assert out["notes"] == [{"file": "b.txt", "lines": [1, 1], "note": "a name", "state": "here"},
                                {"file": "b.txt", "lines": [3, 3], "note": "found it", "state": "moved"},
                                {"file": "b.txt", "lines": [3, 3], "note": "gone", "state": "changed"}], out["notes"]
        # (A moved place's note is where its code is now: line 3, not the 1 it was sent with.)
        # apply has nothing to make of it, and says what an answer looks like.
        out = rift("apply", "--root", repo, "--message", msg(review, "review.json"), code=1)
        assert out["code"] == "bad_message" and "nothing to put in b.txt lines 1-1" in out["message"], out
        assert open(f"{repo}/b.txt").read() == "alpha\nbeta\ngamma\nbeta\n"
        # One answered place among pointers: that one is the change, the
        # others' notes still come with it.
        mixed = {"rift": 1, "places": [
            {"file": "b.txt", "lines": [1, 1], "code": "alpha", "replace_with": "ALPHA", "note": None},
            {"file": "b.txt", "lines": [3, 3], "code": "gamma", "replace_with": None, "note": "fine as is"}]}
        out = rift("patch", "--root", repo, "--message", msg(mixed, "mixed.json"))
        assert [f["path"] for f in out["files"]] == ["b.txt"] and out["lands"] is True, out
        assert out["notes"] == [{"file": "b.txt", "lines": [3, 3], "note": "fine as is", "state": "here"}], out["notes"]

    ok("a message that only points (a review's notes) comes back as places, found where they are now", check_pointers)

    def check_subfolder():
        # A space's folder can be inside a repository. Paths in messages and
        # patches are from the repository's top, as git and rift scan write
        # them, whichever folder is given.
        sub = os.path.join(repo, "src")
        m = {"rift": 1, "places": [
            {"file": "src/app.ts", "lines": [1, 1], "code": "const x = 1;", "replace_with": "const x = 5;", "note": None}]}
        out = rift("patch", "--root", sub, "--message", msg(m, "sub.json"))
        assert [f["path"] for f in out["files"]] == ["src/app.ts"] and out["lands"] is True, out
        assert out["root"] == os.path.realpath(sub) and out["top"] == os.path.realpath(repo), out
        out = rift("apply", "--root", sub, "--message", msg(m, "sub.json"))
        assert open(f"{repo}/src/app.ts").read() == "const x = 5;\nexport default x;\n"
        assert out["root"] == os.path.realpath(repo), out["root"]
        rift("apply", "--root", sub, "--patch", out["undo"], "--reverse")
        assert open(f"{repo}/src/app.ts").read() == "const x = 1;\nexport default x;\n"

    ok("a folder inside a repository: paths are from the repository's top", check_subfolder)

    def check_show():
        long = "".join(f"line {i}\n" for i in range(1, 31))
        write(f"{repo}/long.txt", long)
        out = rift("show", "--root", repo, "--path", "long.txt", "--lines", "10-12", "--context", "2")
        assert out["kind"] == "show" and out["lines"] == 30 and out["truncated"] is False, out
        ls = lines_of(out)
        assert [l[2] for l in ls] == list(range(8, 15)), ls
        assert all(l[0] == " " and l[1] == l[2] for l in ls), "every line unchanged, with both numbers"
        assert ls[2][3] == "line 10"
        # A:B reads as A-B, the way stage's runs are written.
        out = rift("show", "--root", repo, "--path", "long.txt", "--lines", "10:12", "--context", "0")
        assert [l[2] for l in lines_of(out)] == [10, 11, 12], lines_of(out)
        # Coloured as diffs are.
        out = rift("show", "--root", repo, "--path", "src/app.ts")
        parts = out["hunks"][0]["lines"][0]["parts"]
        assert any(p["class"] == "keyword" for p in parts), parts
        assert [l[2] for l in lines_of(out)] == [1, 2], "the whole file"
        # The end of the file is the end; a line past it is refused.
        out = rift("show", "--root", repo, "--path", "long.txt", "--lines", "29-40")
        assert [l[2] for l in lines_of(out)][-1] == 30
        out = rift("show", "--root", repo, "--path", "long.txt", "--lines", "31", code=1)
        assert out["code"] == "bad_args" and "has 30 lines" in out["message"], out
        assert rift("show", "--root", repo, "--path", "../x", code=1)["code"] == "bad_args"
        assert rift("show", "--root", repo, "--path", "nope.txt", code=1)["code"] == "no_such_file"
        assert rift("show", "--root", repo, "--path", "src", code=1)["code"] == "no_such_file"
        # An empty file, a binary one, and a folder that isn't a repository.
        write(f"{repo}/empty.txt", "")
        out = rift("show", "--root", repo, "--path", "empty.txt")
        assert out["lines"] == 0 and out["hunks"] == [], out
        with open(f"{repo}/blob.bin", "wb") as fh:
            fh.write(b"\x00\x01\x02 binary")
        out = rift("show", "--root", repo, "--path", "blob.bin")
        assert out["binary"] is True and out["hunks"] == [], out
        plain = os.path.join(TMP2, "plain2")
        write(f"{plain}/notes.md", "# hi\n")
        out = rift("show", "--root", plain, "--path", "notes.md")
        assert lines_of(out) == [(" ", 1, 1, "# hi")], lines_of(out)
        # From a folder inside the repository, the path is from its top.
        out = rift("show", "--root", os.path.join(repo, "src"), "--path", "src/app.ts", "--lines", "2")
        assert [l[3] for l in lines_of(out)] == ["const x = 1;", "export default x;"], lines_of(out)
        for name in ["long.txt", "empty.txt", "blob.bin"]:
            os.remove(f"{repo}/{name}")

    ok("show: a file as it is now, or the lines around a place, drawn like a diff", check_show)

    def check_places():
        reply = (
            "I looked at it:\n"
            "- `src/app.ts:1` \u2014 x could be const-folded\n"
            "- a.txt:2-3: these two read oddly\n"
            "- missing.rs:4 is in no folder\n"
            "Also see [the export](src/app.ts#L2), and at 10:30 a.txt:2-3 again.\n"
            f"{repo}/a.txt:1 by its whole path\n"
        )
        path = os.path.join(TMP2, "reply.txt")
        write(path, reply)
        out = rift("places", "--root", repo, "--text", path)
        got = [(p["file"], p["lines"], p["note"]) for p in out["places"]]
        assert got == [("src/app.ts", [1, 1], "x could be const-folded"),
                       ("a.txt", [2, 3], "these two read oddly"),
                       ("src/app.ts", [2, 2], "Also see the export, and at 10:30 again."),
                       ("a.txt", [1, 1], "by its whole path")], got
        assert all(p["root"] == p["top"] == os.path.realpath(repo) for p in out["places"]), out
        # Several folders: each place is in the one that has its file.
        other = os.path.join(TMP2, "other")
        write(f"{other}/only-here.md", "x\n")
        write(path, "only-here.md:1 and a.txt:1\n")
        out = rift("places", "--root", repo, "--root", other, "--text", path)
        got = [(os.path.basename(p["root"]), p["file"]) for p in out["places"]]
        assert got == [("other", "only-here.md"), ("api", "a.txt")], got
        write(path, "nothing here\n")
        assert rift("places", "--root", repo, "--text", path)["places"] == []
        assert rift("places", "--root", repo, code=1)["code"] == "bad_args"

    ok("places: the file:line places an agent's reply names, with the rest of each line as its note", check_places)

    def check_discard():
        # Throwing an agent's change away is its own diff applied backwards,
        # and Rift's undo is the same diff forwards: for a changed file, a
        # new one (headers and mode included), and an empty new one.
        r = os.path.join(TMP2, "discard")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/a.txt", "one\ntwo\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "one\nTWO\n")
        write(f"{r}/new.sh", "#!/bin/sh\necho hi\n")
        os.chmod(f"{r}/new.sh", 0o755)
        write(f"{r}/empty.txt", "")
        files = {f["path"]: f for f in one_root("--root", r)["files"]}
        assert files["a.txt"]["staged"] is False and files["new.sh"]["untracked"] is True, files
        git(r, "add", "a.txt")
        assert {f["path"]: f for f in one_root("--root", r)["files"]}["a.txt"]["staged"] is True, "staged says so"
        git(r, "reset", "-q", "a.txt")
        empty = rift("diff", "--root", r, "--path", "empty.txt")
        assert empty["binary"] is False and empty["hunks"] == [], "an empty new file is empty, not binary"
        for name, gone in [("a.txt", "one\ntwo\n"), ("new.sh", None), ("empty.txt", None)]:
            d = rift("diff", "--root", r, "--path", name, "--no-syntax")
            path = os.path.join(TMP2, f"discard-{name}.diff")
            write(path, d["patch"])
            before = open(f"{r}/{name}").read()
            rift("apply", "--root", r, "--patch", path, "--reverse")
            if gone is None:
                assert not os.path.exists(f"{r}/{name}"), f"{name}: the new file goes"
            else:
                assert open(f"{r}/{name}").read() == gone, name
            # And back, exactly, mode included.
            rift("apply", "--root", r, "--patch", path)
            assert open(f"{r}/{name}").read() == before, name
        assert os.stat(f"{r}/new.sh").st_mode & 0o111, "still executable"
        # One change of a file thrown away, the other kept.
        write(f"{r}/a.txt", "".join(f"l{i}\n" for i in range(1, 31)))
        git(r, "add", "-A")
        git(r, "commit", "-qm", "long")
        lines = [f"l{i}\n" for i in range(1, 31)]
        lines[1], lines[27] = "L2\n", "L28\n"
        write(f"{r}/a.txt", "".join(lines))
        d = rift("diff", "--root", r, "--path", "a.txt", "--no-syntax")
        assert len(d["hunks"]) == 2
        path = os.path.join(TMP2, "discard-two.diff")
        write(path, d["patch"])
        rift("apply", "--root", r, "--patch", path, "--only", "a.txt@2", "--reverse")
        now = open(f"{r}/a.txt").read().split("\n")
        assert (now[1], now[27]) == ("L2", "l28"), "the second change thrown away, the first kept"

    ok("throwing a change away and getting it back: a changed file, a new one, an empty one, one change of two", check_discard)

    def review_repo(name):
        r = os.path.join(TMP2, name)
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        return r

    def cached(r, path):
        return subprocess.run(["git", "cat-file", "blob", f":{path}"], cwd=r, env=ENV, capture_output=True).stdout

    def files_of(r, *args):
        return {f["path"]: f for f in one_root("--root", r, *args)["files"]}

    def changed_lines(d):
        return [(l["kind"], l["old"], l["new"], l["text"], l["reviewed"]) for h in d["hunks"] for l in h["lines"] if l["kind"] in "+-"]

    def check_reviewed_is_staged():
        r = review_repo("review")
        write(f"{r}/a.txt", "".join(f"{i}\n" for i in range(1, 11)))
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\neleven\n")
        write(f"{r}/new.txt", "n1\nn2\n")
        # Nothing staged: nothing reviewed, everything left to review.
        f = files_of(r)
        assert (f["a.txt"]["changed"], f["a.txt"]["reviewed"], f["a.txt"]["staged"], f["a.txt"]["todo"]) == (7, 0, False, True), f["a.txt"]
        assert (f["new.txt"]["changed"], f["new.txt"]["reviewed"], f["new.txt"]["todo"]) == (2, 0, True), f["new.txt"]
        d = rift("diff", "--root", r, "--path", "a.txt")
        assert all(l[4] is False for l in changed_lines(d)), changed_lines(d)
        assert all(l["reviewed"] is None for h in d["hunks"] for l in h["lines"] if l["kind"] == " "), "an unchanged line has nothing to review"
        # git add -p style: line 2's change staged by git itself counts.
        write(f"{TMP2}/stage.diff", "--- a/a.txt\n+++ b/a.txt\n@@ -2 +2 @@\n-2\n+TWO\n")
        git(r, "apply", "--cached", "--unidiff-zero", f"{TMP2}/stage.diff")
        f = files_of(r)
        assert (f["a.txt"]["changed"], f["a.txt"]["reviewed"], f["a.txt"]["staged"], f["a.txt"]["todo"]) == (7, 2, True, True), f["a.txt"]
        got = changed_lines(rift("diff", "--root", r, "--path", "a.txt"))
        assert got[:2] == [("-", 2, None, "2", True), ("+", None, 2, "TWO", True)], got
        assert all(l[4] is False for l in got[2:]), got
        # What's left to review is the index against the file: line 2 isn't in it.
        todo = one_root("--root", r, "--source", "todo")
        assert todo["source"] == {"kind": "todo", "rev": None}, todo["source"]
        t = by_path(todo)
        assert set(t) == {"a.txt", "new.txt"} and (t["a.txt"]["add"], t["a.txt"]["del"]) == (3, 2), t
        assert (t["a.txt"]["changed"], t["a.txt"]["reviewed"]) == (7, 2), "the file's own progress, as in diff"
        td = rift("diff", "--root", r, "--path", "a.txt", "--source", "todo")
        assert [(l[0], l[1], l[2]) for l in changed_lines(td)][:2] == [("-", 6, None), ("+", None, 6)], changed_lines(td)
        assert all(l[4] is False for l in changed_lines(td))
        # Everything staged: reviewed, and nothing left in todo.
        git(r, "add", "-A")
        f = files_of(r)
        assert (f["a.txt"]["reviewed"], f["new.txt"]["reviewed"], f["a.txt"]["todo"]) == (7, 2, False), f
        assert one_root("--root", r, "--source", "todo")["files"] == []
        assert all(l[4] for l in changed_lines(rift("diff", "--root", r, "--path", "a.txt")))
        assert rift("diff", "--root", r, "--path", "a.txt", "--source", "todo", code=1)["code"] == "no_such_file"
        # A file staged, then changed again: its new lines are left to review.
        write(f"{r}/new.txt", "n1\nn2\nn3\n")
        got = changed_lines(rift("diff", "--root", r, "--path", "new.txt"))
        assert got == [("+", None, 1, "n1", True), ("+", None, 2, "n2", True), ("+", None, 3, "n3", False)], got
        assert files_of(r)["new.txt"]["reviewed"] == 2
        # A commit is done: nothing in it is reviewed or not.
        git(r, "commit", "-qm", "two")
        c = rift("diff", "--root", r, "--path", "a.txt", "--source", "show", "--rev", "HEAD")
        assert all(l["reviewed"] is None for h in c["hunks"] for l in h["lines"]), "a commit has no review"
        assert by_path(one_root("--root", r, "--source", "show"))["a.txt"]["changed"] is None
        # --rev names the commit: the one before HEAD only added a.txt.
        older = by_path(one_root("--root", r, "--source", "show", "--rev", "HEAD~1"))
        assert set(older) == {"a.txt"} and (older["a.txt"]["status"], older["a.txt"]["add"]) == ("A", 10), older

    ok("reviewed is staged: each file's lines reviewed, each changed line's flag, and todo is what isn't staged", check_reviewed_is_staged)

    def check_index_ids():
        # Each changed file says its index object (git status's hI), so a
        # panel can tell whose staged content changed from a scan alone.
        r = review_repo("index-ids")
        write(f"{r}/a.txt", "".join(f"{i}\n" for i in range(1, 21)))
        write(f"{r}/b.txt", "b1\nb2\n")
        write(f"{r}/gone.txt", "bye\n")
        write(f"{r}/old name.txt", "same\ntext\nhere\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "1\nTWO\n" + "".join(f"{i}\n" for i in range(3, 15)) + "FIFTEEN\n" + "".join(f"{i}\n" for i in range(16, 21)))
        write(f"{r}/b.txt", "b1\nB2\n")
        write(f"{r}/fresh.txt", "new\n")
        git(r, "rm", "-q", "gone.txt")
        git(r, "mv", "old name.txt", "new name.txt")

        def blob(path):
            out = git(r, "ls-files", "-s", "-z", "--", path).split("\0")[0]
            return out.split(" ")[1] if out else None

        zero = "0" * len(git(r, "rev-parse", "HEAD").strip())
        f = files_of(r)
        assert f["a.txt"]["index"] == blob("a.txt") and f["b.txt"]["index"] == blob("b.txt"), (f["a.txt"], f["b.txt"])
        assert f["a.txt"]["index"] == git(r, "rev-parse", "HEAD:a.txt").strip(), "nothing of it staged: the index has what HEAD has"
        assert f["fresh.txt"]["index"] is None, "an untracked file has no index entry"
        assert f["gone.txt"]["index"] == zero, "staged as deleted: git's zero id"
        assert f["new name.txt"]["index"] == blob("new name.txt") and f["new name.txt"]["old_path"] == "old name.txt", f["new name.txt"]
        # Every source that lists from the status says the same; a commit's
        # own change has none; a file's diff carries it too.
        t = files_of(r, "--source", "todo")
        assert t["a.txt"]["index"] == f["a.txt"]["index"] and t["fresh.txt"]["index"] is None, t
        s = files_of(r, "--source", "staged")
        assert s["gone.txt"]["index"] == zero and s["new name.txt"]["index"] == f["new name.txt"]["index"], s
        assert all(x["index"] is None for x in files_of(r, "--source", "show", "--rev", "HEAD").values())
        assert rift("diff", "--root", r, "--path", "a.txt")["file"]["index"] == f["a.txt"]["index"]
        # One change of a.txt staged: a.txt's id moves to the staged blob, no
        # other file's does.
        write(f"{TMP2}/index-ids.diff", "--- a/a.txt\n+++ b/a.txt\n@@ -2 +2 @@\n-2\n+TWO\n")
        git(r, "apply", "--cached", "--unidiff-zero", f"{TMP2}/index-ids.diff")
        g = files_of(r)
        assert g["a.txt"]["index"] == blob("a.txt") != f["a.txt"]["index"], (g["a.txt"], f["a.txt"])
        assert {p: x["index"] for p, x in g.items() if p != "a.txt"} == {p: x["index"] for p, x in f.items() if p != "a.txt"}
        # The other change staged instead, by the same number of lines: the
        # counts read the same, the id doesn't (what only the id can tell).
        git(r, "reset", "-q", "--", "a.txt")
        write(f"{TMP2}/index-ids-2.diff", "--- a/a.txt\n+++ b/a.txt\n@@ -15 +15 @@\n-15\n+FIFTEEN\n")
        git(r, "apply", "--cached", "--unidiff-zero", f"{TMP2}/index-ids-2.diff")
        h = files_of(r)
        same = lambda x: {k: v for k, v in x.items() if k != "index"}
        assert same(h["a.txt"]) == same(g["a.txt"]) and h["a.txt"]["index"] not in (g["a.txt"]["index"], f["a.txt"]["index"]), (h["a.txt"], g["a.txt"])
        # git rewriting its index with nothing changed (a status refreshing
        # it, a file touched): every id stays, the scan answers byte for byte.
        before = subprocess.run([BIN, "scan", "--root", r, "--json"], env=ENV, capture_output=True).stdout
        os.utime(f"{r}/b.txt")
        git(r, "status", "--porcelain")
        subprocess.run(["git", "update-index", "-q", "--refresh"], cwd=r, env=ENV, capture_output=True)
        assert subprocess.run([BIN, "scan", "--root", r, "--json"], env=ENV, capture_output=True).stdout == before, "nothing changed: the same answer"
        # A conflict: three stages, no one entry.
        c = review_repo("index-ids-conflict")
        write(f"{c}/x.txt", "base\n")
        git(c, "add", "-A")
        git(c, "commit", "-qm", "base")
        git(c, "checkout", "-q", "-b", "other")
        write(f"{c}/x.txt", "other\n")
        git(c, "commit", "-qam", "other")
        git(c, "checkout", "-q", "main")
        write(f"{c}/x.txt", "mine\n")
        git(c, "commit", "-qam", "mine")
        subprocess.run(["git", "merge", "-q", "other"], cwd=c, env=ENV, capture_output=True)
        x = files_of(c)["x.txt"]
        assert x["conflict"] and x["index"] is None, x

    ok("scan: each file's index object as git status gives it (an untracked file none, a conflict none, staged as deleted git's zero id), moving only with what's staged", check_index_ids)

    def check_renamed_review():
        # A renamed file's staged lines are reviewed like any other's; in todo
        # (the index against the files) there is no rename, only what's left.
        r = review_repo("renamed")
        write(f"{r}/old.txt", "1\n2\n3\n4\n5\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        git(r, "mv", "old.txt", "new.txt")
        write(f"{r}/new.txt", "1\n2\n4\n5\n")
        git(r, "add", "-A")
        write(f"{r}/new.txt", "1\n2\n4\n5\n6\n")
        f = files_of(r)["new.txt"]
        assert (f["status"], f["old_path"], f["changed"], f["reviewed"]) == ("R", "old.txt", 2, 1), f
        got = changed_lines(rift("diff", "--root", r, "--path", "new.txt"))
        assert got == [("-", 3, None, "3", True), ("+", None, 5, "6", False)], got
        t = files_of(r, "--source", "todo")["new.txt"]
        assert (t["status"], t["old_path"], t["add"], t["del"]) == ("M", None, 1, 0), t
        # Unstaged from todo, a rename is both its names, as it is from diff:
        # the old name's deletion isn't left staged behind it.
        rift("stage", "--root", r, "--path", "new.txt", "--unstage", "--source", "todo")
        st = git(r, "status", "--porcelain")
        assert sorted(st.splitlines()) == [" D old.txt", "?? new.txt"], st

    ok("a renamed file: its staged lines are reviewed, todo shows only what's left with no rename, and unstaging it there takes both names back", check_renamed_review)

    def check_stage_lines():
        r = review_repo("stage")
        write(f"{r}/a.txt", "".join(f"{i}\n" for i in range(1, 11)))
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\neleven\n")
        # Line 2's change, by the numbers diff shows: -2 (removed) and +2 (added).
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "-2,+2")
        assert out["kind"] == "staged" and out["files"] == ["a.txt"] and out["undo"], out
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n", cached(r, "a.txt")
        assert open(f"{r}/a.txt").read() == "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\neleven\n", "the file itself isn't touched"
        # A sign that isn't + or - (a typographic minus, a dash) is refused, not a crash.
        for sign in ["\u2212", "\u2013"]:
            bad = rift("stage", "--root", r, "--path", "a.txt", "--lines", f"{sign}9", code=1)
            assert bad["code"] == "bad_args" and "--lines wants" in bad["message"], bad
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n", "and nothing moved"
        # Nothing staged shows in todo, so its lines can't be unstaged from there.
        assert rift("stage", "--root", r, "--path", "a.txt", "--lines", "+2", "--unstage", "--source", "todo", code=1)["code"] == "bad_args"
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n", "and nothing moved"
        # From todo, a removed line is the index's number: line 9's change there is -9 too,
        # but after line 6 is staged as two lines... here: stage line 11 (eleven) and nine's removal.
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "+11,-9", "--source", "todo")
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n10\neleven\n", cached(r, "a.txt")
        # Staged again: nothing to do, nothing to undo.
        again = rift("stage", "--root", r, "--path", "a.txt", "--lines", "-2,+2")
        assert again["files"] == [] and again["undo"] is None, again
        # Unstage the removal of 9 (by the last commit's numbers): 9 is back in the index.
        back = rift("stage", "--root", r, "--path", "a.txt", "--lines", "-9", "--unstage")
        assert back["kind"] == "unstaged" and back["files"] == ["a.txt"] and back["undo"], back
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\neleven\n", cached(r, "a.txt")
        # An added line not staged yet can't be unstaged: nothing happens.
        assert rift("stage", "--root", r, "--path", "a.txt", "--lines", "+6", "--unstage")["files"] == []
        # Unstage eleven by the file's own number (+11).
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "+11", "--unstage")
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n", cached(r, "a.txt")
        # An undo is for the repository it was made in.
        assert rift("undo", "--root", repo, "--undo", out["undo"], code=1)["code"] == "bad_args"
        # u: the unstage undone, exactly; once.
        done = rift("undo", "--root", r, "--undo", out["undo"])
        assert done["kind"] == "undone" and done["files"] == ["a.txt"], done
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\neleven\n", cached(r, "a.txt")
        assert rift("undo", "--root", r, "--undo", out["undo"], code=1)["code"] == "no_such_file", "an undo is taken once"
        # Every line left picked is the whole file staged.
        rift("stage", "--root", r, "--path", "a.txt", "--lines", "-6:9,+6,+9")
        assert git(r, "diff", "--name-only") == "", git(r, "diff")
        assert files_of(r)["a.txt"]["reviewed"] == 7
        # Every staged line picked is the whole file unstaged: back to the last commit.
        rift("stage", "--root", r, "--path", "a.txt", "--lines", "-2,-6,-9,+2,+6,+9,+11", "--unstage")
        assert git(r, "diff", "--cached", "--name-only") == "", "nothing staged"
        # An undo over something newer is refused, and nothing is touched.
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "+2,-2")
        git(r, "add", "a.txt")
        e = rift("undo", "--root", r, "--undo", out["undo"], code=1)
        assert e["code"] == "changed" and "a.txt" in e["message"], e
        assert git(r, "diff", "--name-only") == "", "the newer staging stayed"
        # Wrong lines are refused before anything happens.
        for bad in ["2", "+0", "+3:1", "x"]:
            assert rift("stage", "--root", r, "--path", "a.txt", "--lines", bad, code=1)["code"] == "bad_args", bad
        assert rift("stage", "--root", r, "--path", "a.txt", "--path", "a.txt2", "--lines", "+1", code=1)["code"] in ("bad_args", "no_such_file")
        assert rift("stage", "--root", r, "--path", "../x", code=1)["code"] == "bad_args"
        assert rift("stage", "--root", r, "--path", "a.txt", "--source", "show", code=1)["code"] == "bad_args"

    ok("stage: some lines (as diff or todo numbers them) or every line, unstage them, and undo once", check_stage_lines)

    def check_stage_numbers():
        # -N is the last commit's number, wherever the staged lines above it
        # moved that line to in the index.
        r = review_repo("numbers")
        write(f"{r}/a.txt", "1\n2\n3\n4\n5\n6\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "1\n3\n4\n5\n6\n")
        git(r, "add", "a.txt")
        write(f"{r}/a.txt", "1\n5\n6\n")
        # The last commit's 4 is the index's line 3, under 2's staged removal.
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "-4")
        assert out["files"] == ["a.txt"] and cached(r, "a.txt") == b"1\n3\n5\n6\n", (out, cached(r, "a.txt"))
        # 2's removal is reviewed already: picked again, nothing happens (3's is still left).
        again = rift("stage", "--root", r, "--path", "a.txt", "--lines", "-2")
        assert again["files"] == [] and again["undo"] is None, again
        assert cached(r, "a.txt") == b"1\n3\n5\n6\n", cached(r, "a.txt")
        # An added line that isn't staged has nothing to take back, whatever is staged at its number.
        s = review_repo("numbers-added")
        write(f"{s}/a.txt", "1\n2\n3\n")
        git(s, "add", "-A")
        git(s, "commit", "-qm", "first")
        write(f"{s}/a.txt", "1\nX\n2\n3\n")
        git(s, "add", "a.txt")
        write(f"{s}/a.txt", "1\nY\nX\n2\n3\n")
        none = rift("stage", "--root", s, "--path", "a.txt", "--lines", "+2", "--unstage")
        assert none["files"] == [] and cached(s, "a.txt") == b"1\nX\n2\n3\n", (none, cached(s, "a.txt"))
        # X, by the file's own number (3), is what unstaging takes back.
        rift("stage", "--root", s, "--path", "a.txt", "--lines", "+3", "--unstage")
        assert cached(s, "a.txt") == b"1\n2\n3\n", cached(s, "a.txt")

    ok("stage: lines are numbered as the view shows them, even under staged lines that moved the rest; staging a reviewed line again, or unstaging one that isn't staged, changes nothing", check_stage_numbers)

    def check_stage_files():
        r = review_repo("whole")
        write(f"{r}/m.txt", "m\n")
        write(f"{r}/gone.txt", "g\n")
        write(f"{r}/old.txt", "same text\nsecond line\nthird\n")
        with open(f"{r}/bin.dat", "wb") as fh:
            fh.write(b"\x00\x01\x02")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/m.txt", "M\n")
        os.remove(f"{r}/gone.txt")
        os.rename(f"{r}/old.txt", f"{r}/new.txt")
        git(r, "add", "-A", "new.txt", "old.txt")
        write(f"{r}/new.txt", "same text\nsecond line\nthird\nfourth\n")
        write(f"{r}/fresh.txt", "f\n")
        with open(f"{r}/bin.dat", "ab") as fh:
            fh.write(b"\x03")
        status = lambda: git(r, "status", "--porcelain=v1", "-uall")
        before = status()
        out = rift("stage", "--root", r, "--path", "m.txt", "--path", "gone.txt", "--path", "new.txt", "--path", "fresh.txt", "--path", "bin.dat")
        assert sorted(out["files"]) == ["bin.dat", "fresh.txt", "gone.txt", "m.txt", "new.txt"], out
        assert git(r, "diff", "--name-only") == "", "all of it staged"
        assert "R  old.txt -> new.txt" in status() and "D  gone.txt" in status() and "A  fresh.txt" in status(), status()
        # Unstaged again, whole: back to the last commit in the index, a new file new to git again.
        back = rift("stage", "--root", r, "--path", "m.txt", "--path", "gone.txt", "--path", "new.txt", "--path", "fresh.txt",
                    "--path", "bin.dat", "--unstage")
        assert git(r, "diff", "--cached", "--name-only") == "", git(r, "diff", "--cached", "--name-only")
        assert "?? fresh.txt" in status() and "?? new.txt" in status(), status()
        # Undone: everything staged again, exactly as it was.
        rift("undo", "--root", r, "--undo", back["undo"])
        assert git(r, "diff", "--name-only") == "" and "R  old.txt -> new.txt" in status(), status()
        rift("undo", "--root", r, "--undo", out["undo"])
        assert status() == before, (status(), before)
        # A binary file has no lines to stage one by one.
        assert rift("stage", "--root", r, "--path", "bin.dat", "--lines", "+1", code=1)["code"] == "bad_args"
        # git add -N: there, but empty; staged whole, and put back as it was.
        write(f"{r}/ita.txt", "x\ny\n")
        git(r, "add", "-N", "ita.txt")
        assert files_of(r)["ita.txt"]["todo"] is True and files_of(r)["ita.txt"]["reviewed"] == 0
        part = rift("stage", "--root", r, "--path", "ita.txt", "--lines", "+2")
        assert cached(r, "ita.txt") == b"y\n", cached(r, "ita.txt")
        rift("undo", "--root", r, "--undo", part["undo"])
        assert git(r, "status", "--porcelain=v2", "--", "ita.txt").startswith("1 .A "), "intent to add again"
        # Every line of a deleted file picked: the deletion is staged, as whole.
        rift("stage", "--root", r, "--path", "gone.txt", "--lines", "-1")
        assert "D  gone.txt" in status(), status()
        # A link is one line, its target: it stages whole, never one side of it.
        ln = review_repo("link")
        os.symlink("a.txt", f"{ln}/link")
        git(ln, "add", "-A")
        git(ln, "commit", "-qm", "link")
        os.remove(f"{ln}/link")
        os.symlink("b.txt", f"{ln}/link")
        for lines in ("+1", "-1"):
            assert rift("stage", "--root", ln, "--path", "link", "--lines", lines, code=1)["code"] == "bad_args", lines
        assert git(ln, "diff", "--cached", "--name-only") == "", "nothing staged"
        rift("stage", "--root", ln, "--path", "link")
        assert git(ln, "status", "--porcelain=v1") == "M  link\n", git(ln, "status", "--porcelain=v1")
        # A conflict is git's to settle.
        c = review_repo("conflict")
        write(f"{c}/x.txt", "base\n")
        write(f"{c}/my file.txt", "base\n")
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
        for cmd in (("stage",), ("stage", "--lines", "+1"), ("discard",)):
            e = rift(cmd[0], "--root", c, "--path", "x.txt", *cmd[1:], code=1)
            assert e["code"] == "conflict", (cmd, e)
        # A conflicted file's name is read whole, spaces and all.
        u = files_of(c)
        assert (u["my file.txt"]["status"], u["my file.txt"]["conflict"]) == ("U", True), sorted(u)
        assert rift("stage", "--root", c, "--path", "my file.txt", code=1)["code"] == "conflict"
        # No commit yet: unstaging leaves the file new to git.
        i = review_repo("initial")
        write(f"{i}/a.txt", "a\nb\n")
        rift("stage", "--root", i, "--path", "a.txt")
        assert git(i, "status", "--porcelain=v1") == "A  a.txt\n"
        rift("stage", "--root", i, "--path", "a.txt", "--lines", "+2", "--unstage")
        assert cached(i, "a.txt") == b"a\n", cached(i, "a.txt")
        rift("stage", "--root", i, "--path", "a.txt", "--unstage")
        assert git(i, "status", "--porcelain=v1") == "?? a.txt\n"
        plain = os.path.join(TMP2, "plain-stage")
        os.makedirs(plain)
        write(f"{plain}/a.txt", "a\n")
        assert rift("stage", "--root", plain, "--path", "a.txt", code=1)["code"] == "not_a_repo"

    ok("stage: whole files (changed, deleted, renamed, new, binary, intent to add), unstaged and undone; a link whole only; conflicts and plain folders refused", check_stage_files)

    def check_discard_lines():
        r = review_repo("away")
        write(f"{r}/a.txt", "".join(f"{i}\n" for i in range(1, 11)))
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\n")
        rift("stage", "--root", r, "--path", "a.txt", "--lines", "-2,+2")
        # Throwing away line 6's change (and line 2's, which is reviewed: it stays).
        out = rift("discard", "--root", r, "--path", "a.txt", "--lines", "-2,+2,-6,+6")
        assert out["kind"] == "discarded" and out["files"] == ["a.txt"], out
        assert open(f"{r}/a.txt").read() == "1\nTWO\n3\n4\n5\n6\n7\n8\nnine\n10\n", open(f"{r}/a.txt").read()
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n", "the index is never touched"
        # Undone: six is back.
        rift("undo", "--root", r, "--undo", out["undo"])
        assert open(f"{r}/a.txt").read() == "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\n"
        # Only reviewed lines picked: nothing to throw away.
        assert rift("discard", "--root", r, "--path", "a.txt", "--lines", "-2,+2")["files"] == []
        # The whole file: back to what's staged, reviewed lines kept.
        out = rift("discard", "--root", r, "--path", "a.txt")
        assert open(f"{r}/a.txt").read() == "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n"
        # Changed after the throw-away: the undo won't overwrite it.
        write(f"{r}/a.txt", "edited\n")
        assert rift("undo", "--root", r, "--undo", out["undo"], code=1)["code"] == "changed"
        assert open(f"{r}/a.txt").read() == "edited\n"
        write(f"{r}/a.txt", "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n")
        rift("undo", "--root", r, "--undo", out["undo"])
        assert open(f"{r}/a.txt").read() == "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\n"
        # A new file: some of its lines, then all of it (it goes); a script keeps its mode.
        write(f"{r}/new.sh", "#!/bin/sh\necho one\necho two\n")
        os.chmod(f"{r}/new.sh", 0o755)
        rift("discard", "--root", r, "--path", "new.sh", "--lines", "+3")
        assert open(f"{r}/new.sh").read() == "#!/bin/sh\necho one\n" and os.stat(f"{r}/new.sh").st_mode & 0o111
        gone = rift("discard", "--root", r, "--path", "new.sh")
        assert not os.path.exists(f"{r}/new.sh")
        rift("undo", "--root", r, "--undo", gone["undo"])
        assert open(f"{r}/new.sh").read() == "#!/bin/sh\necho one\n" and os.stat(f"{r}/new.sh").st_mode & 0o111
        # Every line of a new file picked: it goes, as it does whole.
        write(f"{r}/two.txt", "a\nb\n")
        out = rift("discard", "--root", r, "--path", "two.txt", "--lines", "+1:2")
        assert out["files"] == ["two.txt"] and not os.path.exists(f"{r}/two.txt"), out
        rift("undo", "--root", r, "--undo", out["undo"])
        assert open(f"{r}/two.txt").read() == "a\nb\n"
        os.remove(f"{r}/two.txt")
        # Added with git add -N: it goes whole, from the index too, and comes back as it was.
        write(f"{r}/ita.txt", "x\n")
        git(r, "add", "-N", "ita.txt")
        out = rift("discard", "--root", r, "--path", "ita.txt")
        assert out["files"] == ["ita.txt"] and not os.path.exists(f"{r}/ita.txt"), out
        assert git(r, "status", "--porcelain=v1", "--", "ita.txt") == "", git(r, "status", "--porcelain=v1")
        rift("undo", "--root", r, "--undo", out["undo"])
        assert open(f"{r}/ita.txt").read() == "x\n"
        assert git(r, "status", "--porcelain=v2", "--", "ita.txt").startswith("1 .A "), "intent to add again"
        # A file deleted from the disk comes back from the index.
        os.remove(f"{r}/a.txt")
        rift("discard", "--root", r, "--path", "a.txt")
        assert open(f"{r}/a.txt").read() == "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n"
        assert rift("discard", "--root", r, "--path", "a.txt", "--source", "show", code=1)["code"] == "bad_args"

    ok("discard: what isn't reviewed yet, some lines or a whole file (a new one goes), reviewed lines never; undo once, never over newer", check_discard_lines)

    def check_odd_bytes():
        r = review_repo("bytes")
        with open(f"{r}/crlf.txt", "wb") as fh:
            fh.write(b"a\r\nb\r\nc\r\n")
        with open(f"{r}/latin.txt", "wb") as fh:
            fh.write(b"caf\xe9\nna\xefve\n")
        with open(f"{r}/end.txt", "wb") as fh:
            fh.write(b"x\ny")
        with open(f"{r}/tail.txt", "wb") as fh:
            fh.write(b"a\nb\n")
        with open(f"{r}/open.txt", "wb") as fh:
            fh.write(b"1\n2\nx")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        with open(f"{r}/crlf.txt", "wb") as fh:
            fh.write(b"a\r\nB\r\nc\r\nd\r\n")
        with open(f"{r}/latin.txt", "wb") as fh:
            fh.write(b"CAF\xc9\nna\xefve\nnouveau \xe0\n")
        with open(f"{r}/end.txt", "wb") as fh:
            fh.write(b"x\ny\nz\n")
        rift("stage", "--root", r, "--path", "crlf.txt", "--lines", "+4")
        assert cached(r, "crlf.txt") == b"a\r\nb\r\nc\r\nd\r\n", cached(r, "crlf.txt")
        rift("stage", "--root", r, "--path", "latin.txt", "--lines", "-1,+1")
        assert cached(r, "latin.txt") == b"CAF\xc9\nna\xefve\n", cached(r, "latin.txt")
        # z after a last line that had no newline: y gets one, as git would.
        rift("stage", "--root", r, "--path", "end.txt", "--lines", "+3")
        assert cached(r, "end.txt") == b"x\ny\nz\n" or cached(r, "end.txt") == b"x\ny\n", cached(r, "end.txt")
        rift("discard", "--root", r, "--path", "latin.txt", "--lines", "+3")
        with open(f"{r}/latin.txt", "rb") as fh:
            assert fh.read() == b"CAF\xc9\nna\xefve\n"
        # A new last line with no newline, staged alone: the index's copy has none either.
        with open(f"{r}/tail.txt", "wb") as fh:
            fh.write(b"A\nb\nc")
        rift("stage", "--root", r, "--path", "tail.txt", "--lines", "+3")
        assert cached(r, "tail.txt") == b"a\nb\nc", cached(r, "tail.txt")
        # A last line with no newline, thrown away from its change: it comes back without one.
        with open(f"{r}/open.txt", "wb") as fh:
            fh.write(b"ONE\n2\nX\n")
        rift("discard", "--root", r, "--path", "open.txt", "--lines", "-3,+3")
        with open(f"{r}/open.txt", "rb") as fh:
            assert fh.read() == b"ONE\n2\nx"

    ok("stage and discard keep a file's bytes: CRLF, not UTF-8, no newline at the end", check_odd_bytes)

    # Inside a change, lines pair up by position as side by side shows them:
    # the k-th removed line beside the k-th added one, and a longer run's last
    # lines beside nothing. A pair picked whole changes in its own place, and
    # a half picked alone goes right after the half that stays.
    def nums(spec):
        """A file's bytes from "1-39 400 41": each word a line, A-B the lines
        A to B, each one's text its number."""
        out = []
        for w in spec.split():
            a, _, b = w.partition("-")
            out += [str(i) for i in range(int(a), int(b) + 1)] if b else [w]
        return "".join(f"{x}\n" for x in out).encode()

    def pick_repo(name, head, now):
        r = review_repo(name)
        with open(f"{r}/f.txt", "wb") as fh:
            fh.write(head)
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        with open(f"{r}/f.txt", "wb") as fh:
            fh.write(now)
        return r

    def on_disk(r):
        with open(f"{r}/f.txt", "rb") as fh:
            return fh.read()

    def pick(r, args, file_after, index_after):
        """rift ARGS on f.txt: the file's bytes and the index's after it, then
        its undo puts both back exactly."""
        before = (on_disk(r), cached(r, "f.txt"))
        out = rift(args[0], "--root", r, "--path", "f.txt", *args[1:])
        assert out["files"] == ["f.txt"] and out["undo"], out
        got = (on_disk(r), cached(r, "f.txt"))
        assert got == (file_after, index_after), f"rift {' '.join(args)}: file {got[0]!r}, index {got[1]!r}"
        done = rift("undo", "--root", r, "--undo", out["undo"])
        assert done["files"] == ["f.txt"], done
        assert (on_disk(r), cached(r, "f.txt")) == before, f"the undo of rift {' '.join(args)}: {(on_disk(r), cached(r, 'f.txt'))!r}"

    def check_picks_in_a_change():
        # Lines 40-42 became 400, 410, 420: one change, 40|400, 41|410, 42|420.
        head, now = nums("1-45"), nums("1-39 400 410 420 43-45")
        r = pick_repo("pick-pairs", head, now)
        # Line 41 back as it was, the others still changed; the index untouched.
        pick(r, ["discard", "--lines", "-41,+41"], nums("1-39 400 41 420 43-45"), head)
        # The index gets 410 in 41's place.
        pick(r, ["stage", "--lines", "-41,+41"], now, nums("1-40 410 42-45"))
        # A half alone: 410 staged goes in after 41; 41 brought back comes after 410.
        pick(r, ["stage", "--lines", "+41"], now, nums("1-41 410 42-45"))
        pick(r, ["discard", "--lines", "-41"], nums("1-39 400 410 41 420 43-45"), head)
        # All of it staged: unstaging -41,+41 puts 41 back in its place in the index.
        git(r, "add", "f.txt")
        pick(r, ["stage", "--lines", "-41,+41", "--unstage"], now, nums("1-39 400 41 420 43-45"))
        pick(r, ["stage", "--lines", "-41", "--unstage"], now, nums("1-39 400 410 41 420 43-45"))
        # Three removed lines, two added: 10|100, 11|110, and 12 beside nothing.
        head, now = nums("1-20"), nums("1-9 100 110 13-20")
        r = pick_repo("pick-three-two", head, now)
        # 12 brought back alone comes back below the added lines, where it was.
        pick(r, ["discard", "--lines", "-12"], nums("1-9 100 110 12 13-20"), head)
        pick(r, ["stage", "--lines", "-12"], now, nums("1-11 13-20"))
        # 110 staged alone goes in after 11, the line beside it; 12 stays below.
        pick(r, ["stage", "--lines", "+11"], now, nums("1-11 110 12-20"))
        git(r, "add", "f.txt")
        pick(r, ["stage", "--lines", "-12", "--unstage"], now, nums("1-9 100 110 12 13-20"))
        pick(r, ["stage", "--lines", "-10", "--unstage"], now, nums("1-9 100 10 110 13-20"))
        # Two removed, three added: 120 beside nothing goes in after the pairs.
        head, now = nums("1-20"), nums("1-9 100 110 120 12-20")
        r = pick_repo("pick-two-three", head, now)
        pick(r, ["stage", "--lines", "+12"], now, nums("1-11 120 12-20"))
        pick(r, ["stage", "--lines", "+10,+12"], now, nums("1-9 10 100 11 120 12-20"))
        pick(r, ["discard", "--lines", "-11"], nums("1-9 100 110 11 120 12-20"), head)
        git(r, "add", "f.txt")
        pick(r, ["stage", "--lines", "-11", "--unstage"], now, nums("1-9 100 110 11 120 12-20"))
        # Several lines beside nothing keep their own order after the pair.
        head, now = nums("1-20"), nums("1-9 100 14-20")
        r = pick_repo("pick-four-one", head, now)
        pick(r, ["discard", "--lines", "-12,-13"], nums("1-9 100 12 13 14-20"), head)
        head, now = nums("1-20"), nums("1-9 100 110 120 11-20")
        r = pick_repo("pick-one-three", head, now)
        pick(r, ["stage", "--lines", "+11,+12"], now, nums("1-10 110 120 11-20"))
        # With diff.interHunkContext set, git itself writes nearby changes as
        # one hunk with the unchanged lines between them (3 went, 6-7 became
        # 60, 9 became 90); rift asks for hunks of their own, and each change
        # pairs on its own.
        head, now = nums("1-12"), nums("1 2 4 5 60 8 90 10-12")
        r = pick_repo("pick-one-hunk", head, now)
        git(r, "config", "diff.interHunkContext", "3")
        assert git(r, "diff", "-U0").count("\n@@ ") == 1, git(r, "diff", "-U0")
        pick(r, ["stage", "--lines", "+5"], now, nums("1-6 60 7-12"))
        pick(r, ["discard", "--lines", "-7"], nums("1 2 4 5 60 7 8 90 10-12"), head)
        pick(r, ["discard", "--lines", "-3,-6"], nums("1-5 60 6 8 90 10-12"), head)
        git(r, "add", "f.txt")
        pick(r, ["stage", "--lines", "-7", "--unstage"], now, nums("1 2 4 5 60 7 8 90 10-12"))

    ok("line picks inside a change keep their places (pairs as side by side shows them) in the file and the index; undo puts each back", check_picks_in_a_change)

    def check_picks_at_the_ends():
        # The last line had no newline: 3 and 4 became 30, 40 and 50, and
        # git's note on 4 doesn't keep 4 from pairing with 40.
        head, now = b"1\n2\n3\n4", b"1\n2\n30\n40\n50\n"
        r = pick_repo("pick-open-end", head, now)
        pick(r, ["discard", "--lines", "-4,+4"], b"1\n2\n30\n4\n50\n", head)
        # Last again, 4 has no newline, as it had.
        pick(r, ["discard", "--lines", "-4,+4:5"], b"1\n2\n30\n4", head)
        pick(r, ["stage", "--lines", "+3"], now, b"1\n2\n3\n30\n4")
        git(r, "add", "f.txt")
        pick(r, ["stage", "--lines", "-4,+4", "--unstage"], now, b"1\n2\n30\n4\n50\n")
        # CRLF lines keep their \r\n.
        head, now = b"a\r\nb\r\nc\r\nd\r\n", b"a\r\nB\r\nC\r\nd\r\n"
        r = pick_repo("pick-crlf", head, now)
        pick(r, ["discard", "--lines", "-3"], b"a\r\nB\r\nC\r\nc\r\nd\r\n", head)
        pick(r, ["stage", "--lines", "+2"], now, b"a\r\nb\r\nB\r\nc\r\nd\r\n")
        git(r, "add", "f.txt")
        pick(r, ["stage", "--lines", "-2", "--unstage"], now, b"a\r\nB\r\nb\r\nC\r\nd\r\n")

    ok("line picks inside a change at a file's end with no newline, and in a CRLF file, keep their places and endings", check_picks_at_the_ends)

    # Lines thrown away come back with the line ending the file uses around
    # them: git converts some files' line ends (core.autocrlf, an eol
    # attribute), so git's diff and index have LF where the file has CR LF.
    # A file git doesn't convert gets the index's own bytes back, whatever
    # mix of endings it has.
    def converted_repo(name, config, attributes, head, now):
        """f.txt committed from HEAD's bytes with CONFIG set (and a
        .gitattributes), checked out again so the file is as git writes
        it, then NOW written over it."""
        r = review_repo(name)
        for key, value in config.items():
            git(r, "config", key, value)
        if attributes:
            write(f"{r}/.gitattributes", attributes)
        with open(f"{r}/f.txt", "wb") as fh:
            fh.write(head)
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        os.remove(f"{r}/f.txt")
        git(r, "checkout", "--", "f.txt")
        with open(f"{r}/f.txt", "wb") as fh:
            fh.write(now)
        return r

    def thrown(r, args, file_after):
        """rift discard ARGS on f.txt: the file's bytes after it, the index
        untouched, git warning of no line ending it would change that it
        didn't warn of before, then the undo puts the file back exactly."""
        warns = lambda: "will be replaced" in subprocess.run(["git", "diff", "--no-color"], cwd=r, env=ENV, capture_output=True, text=True).stderr
        before = (on_disk(r), cached(r, "f.txt"), warns())
        out = rift("discard", "--root", r, "--path", "f.txt", *args)
        assert out["files"] == ["f.txt"] and out["undo"], out
        assert (on_disk(r), cached(r, "f.txt")) == (file_after, before[1]), f"discard {' '.join(args)}: {on_disk(r)!r}"
        assert warns() == before[2], f"discard {' '.join(args)}: git's warning {'went' if before[2] else 'came'}"
        left = git(r, "diff", "--no-color")
        done = rift("undo", "--root", r, "--undo", out["undo"])
        assert done["files"] == ["f.txt"], done
        assert (on_disk(r), cached(r, "f.txt")) == before[:2], f"the undo of discard {' '.join(args)}: {on_disk(r)!r}"
        return left

    def check_line_ends_put_back():
        lf = b"a\nb\nc\nd\ne\n"
        crlf = b"a\r\nb\r\nc\r\nd\r\ne\r\n"
        for name, config, attributes in (("autocrlf", {"core.autocrlf": "true"}, None),
                                         ("eol-attr", {}, "f.txt text eol=crlf\n"),
                                         ("autocrlf-attr", {"core.autocrlf": "true"}, "* text=auto\n")):
            r = converted_repo(f"ends-{name}", config, attributes, lf, b"a\r\nB\r\nc\r\nD\r\ne\r\n")
            assert cached(r, "f.txt") == lf and git(r, "diff", "-U0", "--no-color").count("\n@@") == 2, (name, cached(r, "f.txt"))
            # A pair, a half alone, the other change, two lines at once.
            left = thrown(r, ["--lines", "-2,+2"], b"a\r\nb\r\nc\r\nD\r\ne\r\n")
            assert "-b" not in left and "+D" in left, (name, left)
            thrown(r, ["--lines", "-2"], b"a\r\nB\r\nb\r\nc\r\nD\r\ne\r\n")
            thrown(r, ["--lines", "-4,+4"], b"a\r\nB\r\nc\r\nd\r\ne\r\n")
            thrown(r, ["--lines", "-2,-4"], b"a\r\nB\r\nb\r\nc\r\nD\r\nd\r\ne\r\n")
            # As todo numbers them, too.
            thrown(r, ["--lines", "-4,+4", "--source", "todo"], b"a\r\nB\r\nc\r\nd\r\ne\r\n")
            # Staging lines is right as it was: the index keeps git's LF.
            pick(r, ["stage", "--lines", "-2,+2"], b"a\r\nB\r\nc\r\nD\r\ne\r\n", b"a\nB\nc\nd\ne\n")
            # Deleted lines: at the top (the line after says), in the middle
            # (the line above), and the last line had its newline taken.
            with open(f"{r}/f.txt", "wb") as fh:
                fh.write(b"b\r\nc\r\nE\r\n")
            thrown(r, ["--lines", "-1"], b"a\r\nb\r\nc\r\nE\r\n")
            thrown(r, ["--lines", "-4"], b"b\r\nc\r\nE\r\nd\r\n")
            with open(f"{r}/f.txt", "wb") as fh:
                fh.write(b"a\r\nB\r\nc")
            thrown(r, ["--lines", "-4:5"], b"a\r\nB\r\nc\r\nd\r\ne\r\n")
            thrown(r, ["--lines", "-2,+2,-5"], b"a\r\nb\r\nc\r\ne\r\n")
        # The person's file written with LF alone where git would write CR LF:
        # a line put back follows the file's LF.
        r = converted_repo("ends-autocrlf-lf", {"core.autocrlf": "true"}, None, lf, b"a\nB\nc\nD\ne\n")
        thrown(r, ["--lines", "-2,+2"], b"a\nb\nc\nD\ne\n")
        # A last line with no newline, in git and on the disk: back last, it
        # still has none (and no CR); back before it, a line gets its CR LF.
        r = converted_repo("ends-autocrlf-open", {"core.autocrlf": "true"}, None, b"a\nb\nc", b"a\r\nB\r\nC")
        assert on_disk(r) == b"a\r\nB\r\nC" and cached(r, "f.txt") == b"a\nb\nc"
        thrown(r, ["--lines", "-3,+3"], b"a\r\nB\r\nc")
        thrown(r, ["--lines", "-2,+2"], b"a\r\nb\r\nC")
        # A CR LF file git doesn't convert: the index's lines have their CR.
        r = converted_repo("ends-crlf", {}, None, crlf, b"a\r\nB\r\nc\r\nD\r\ne\r\n")
        assert cached(r, "f.txt") == crlf
        thrown(r, ["--lines", "-2,+2"], b"a\r\nb\r\nc\r\nD\r\ne\r\n")
        thrown(r, ["--lines", "-4"], b"a\r\nB\r\nc\r\nD\r\nd\r\ne\r\n")
        # A mix of endings on purpose (no conversion): each line back exactly
        # as the index has it, LF between CR LF lines and CR LF between LF.
        mixed = b"a\r\nb\nc\r\nd\ne\r\n"
        r = converted_repo("ends-mixed", {}, None, mixed, b"a\r\nB\r\nc\r\nD\ne\r\n")
        assert cached(r, "f.txt") == mixed
        thrown(r, ["--lines", "-2,+2"], b"a\r\nb\nc\r\nD\ne\r\n")
        thrown(r, ["--lines", "-4,+4"], b"a\r\nB\r\nc\r\nd\ne\r\n")
        thrown(r, ["--lines", "-2"], b"a\r\nB\r\nb\nc\r\nD\ne\r\n")
        with open(f"{r}/f.txt", "wb") as fh:
            fh.write(b"a\r\nc\r\nd\nE\r\n")
        thrown(r, ["--lines", "-2"], b"a\r\nb\nc\r\nd\nE\r\n")
        # The same mix under core.autocrlf: git keeps a file that has CR LF in
        # the index as it is, so it's still the index's own bytes.
        git(r, "config", "core.autocrlf", "true")
        with open(f"{r}/f.txt", "wb") as fh:
            fh.write(b"a\r\nB\r\nc\r\nD\ne\r\n")
        thrown(r, ["--lines", "-2,+2"], b"a\r\nb\nc\r\nD\ne\r\n")

    ok("discard --lines puts lines back with the file's own line ending: CR LF where git converts the file (core.autocrlf, an eol attribute), the index's bytes where it doesn't (a CR LF file, a mix on purpose); git sees no ending changed, and undo puts each back", check_line_ends_put_back)

    def check_grep():
        r = review_repo("grep")
        write(f"{r}/app.ts", "const a = 1; // TODO old, already committed\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/app.ts", "const a = 1; // TODO old, already committed\nconsole.log(a); // TODO take out\nconst b = 2; // todo too\n")
        write(f"{r}/new.rs", "fn main() {\n    let x = y.unwrap();\n}\n")
        got = lambda *a: [(p["file"], p["lines"], p["note"]) for p in rift("grep", "--root", r, *a)["places"]]
        # Smart case: lower case finds both, a capital letter only its own.
        assert got("--find", "todo") == [("app.ts", [2, 2], "console.log(a); // TODO take out"),
                                         ("app.ts", [3, 3], "const b = 2; // todo too")], got("--find", "todo")
        assert [x[1] for x in got("--find", "TODO")] == [[2, 2]]
        assert got("--find", "Todo") == [], "one capital letter is enough to match case"
        assert got("--find", "unwrap") == [("new.rs", [2, 2], "let x = y.unwrap();")], "a file nobody added yet counts"
        out = rift("grep", "--root", r, "--find", "todo")
        assert out["kind"] == "places" and out["what"] == "\u201ctodo\u201d" and out["more"] is False, out
        # What's left to review only: a staged line isn't in todo.
        git(r, "add", "app.ts")
        assert [x[1] for x in got("--find", "todo", "--source", "todo")] == [], "staged is reviewed"
        assert len(got("--find", "todo")) == 2, "but it's still not committed"
        git(r, "commit", "-qm", "two")
        assert [x[1] for x in got("--find", "todo", "--source", "show", "--rev", "HEAD")] == [[2, 2], [3, 3]]
        assert rift("grep", "--root", r, code=1)["code"] == "bad_args"
        assert rift("grep", "--root", r, "--find", "", code=1)["code"] == "bad_args"
        # Only what the changes add: a line they take out isn't found.
        write(f"{r}/app.ts", "const a = 1; // TODO old, already committed\nconst b = 2; // todo too\n")
        assert got("--find", "take out") == [], got("--find", "take out")
        # 1000 places at most, and it says there were more.
        write(f"{r}/many.txt", "".join(f"hit {i}\n" for i in range(1001)))
        out = rift("grep", "--root", r, "--find", "hit")
        assert (len(out["places"]), out["more"]) == (1000, True), (len(out["places"]), out["more"])

    ok("grep: the added lines that have some text (smart case), in what's compared, new files too, 1000 at most", check_grep)

    def check_grep_all():
        # --all: every line the diffs show, removed and unchanged ones too,
        # each saying which side it is on; a removed line by its old number.
        r = review_repo("grep-all")
        write(f"{r}/a.txt", "".join(f"line {i}\n" for i in range(1, 11)))
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "line 1\nline 2\nline 3\nline 4\nLINE 5\nline 6\nline 7\nline 8\nline 9\nline 10\n")
        write(f"{r}/new.txt", "fresh line\n")
        got = lambda *a: [(p["file"], p["lines"], p.get("side"), p["note"]) for p in rift("grep", "--root", r, *a)["places"]]
        plain = got("--find", "line")
        assert plain == [("a.txt", [5, 5], None, "LINE 5"), ("new.txt", [1, 1], None, "fresh line")], plain
        every = got("--find", "line", "--all")
        assert every == [("a.txt", [2, 2], " ", "line 2"), ("a.txt", [3, 3], " ", "line 3"), ("a.txt", [4, 4], " ", "line 4"),
                         ("a.txt", [5, 5], "-", "line 5"), ("a.txt", [5, 5], "+", "LINE 5"),  # the removed line first, as a diff has them
                         ("a.txt", [6, 6], " ", "line 6"), ("a.txt", [7, 7], " ", "line 7"), ("a.txt", [8, 8], " ", "line 8"),
                         ("new.txt", [1, 1], "+", "fresh line")], every
        # Smart case still: "line 5" finds both sides of that line.
        assert got("--find", "line 5", "--all") == [("a.txt", [5, 5], "-", "line 5"), ("a.txt", [5, 5], "+", "LINE 5")]
        assert got("--find", "LINE 5", "--all") == [("a.txt", [5, 5], "+", "LINE 5")]
        # --context says how far around, as it does for diff.
        assert [x[1][0] for x in got("--find", "line", "--all", "--context", "1")] == [4, 5, 5, 6, 1]
        # In todo and show too.
        git(r, "add", "a.txt")
        assert got("--find", "line 5", "--all", "--source", "todo") == [], "staged: nothing left"
        assert [x[2] for x in got("--find", "line 5", "--all", "--source", "staged")] == ["-", "+"]
        git(r, "commit", "-qm", "two")
        assert [x[2] for x in got("--find", "line", "--all", "--source", "show")] == [" ", " ", " ", "-", "+", " ", " ", " "]

    ok("grep --all: every line the diffs show, with its side, removed lines by their old numbers", check_grep_all)

    def check_staged():
        # A fourth view, what's reviewed: the last commit against the index.
        r = review_repo("staged")
        write(f"{r}/a.txt", "".join(f"{i}\n" for i in range(1, 11)))
        write(f"{r}/old.txt", "same text\nsecond line\nthird\n")
        write(f"{r}/gone.txt", "g\n")
        with open(f"{r}/bin.dat", "wb") as fh:
            fh.write(b"\x00\x01")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "1\nTWO\n3\n4\n5\nsix\n7\n8\nnine\n10\neleven\n")
        write(f"{TMP2}/staged.diff", "--- a/a.txt\n+++ b/a.txt\n@@ -2 +2 @@\n-2\n+TWO\n@@ -9 +9 @@\n-9\n+nine\n")
        git(r, "apply", "--cached", "--unidiff-zero", f"{TMP2}/staged.diff")
        git(r, "mv", "old.txt", "new.txt")
        write(f"{r}/new.txt", "same text\nsecond line\nthird\nfourth\n")
        git(r, "add", "new.txt")
        write(f"{r}/new.txt", "same text\nsecond line\nthird\nfourth\nfifth\n")
        os.remove(f"{r}/gone.txt")
        git(r, "add", "gone.txt")
        write(f"{r}/fresh.txt", "f\n")
        git(r, "add", "fresh.txt")
        with open(f"{r}/bin.dat", "ab") as fh:
            fh.write(b"\x02")
        git(r, "add", "bin.dat")
        write(f"{r}/untouched.txt", "zzz untracked\n")
        root = one_root("--root", r, "--source", "staged")
        assert root["source"] == {"kind": "staged", "rev": None}, root["source"]
        f = by_path(root)
        assert set(f) == {"a.txt", "new.txt", "gone.txt", "fresh.txt", "bin.dat"}, sorted(f)
        a = f["a.txt"]
        assert (a["status"], a["add"], a["del"], a["staged"], a["todo"], a["changed"], a["reviewed"]) == ("M", 2, 2, True, True, 4, 4), a
        n = f["new.txt"]
        assert (n["status"], n["old_path"], n["add"], n["del"], n["todo"], n["changed"], n["reviewed"]) == ("R", "old.txt", 1, 0, True, 1, 1), n
        assert (f["gone.txt"]["status"], f["gone.txt"]["todo"], f["gone.txt"]["del"]) == ("D", False, 1), f["gone.txt"]
        assert (f["fresh.txt"]["status"], f["fresh.txt"]["untracked"], f["fresh.txt"]["todo"]) == ("A", False, False), f["fresh.txt"]
        assert f["bin.dat"]["binary"] and f["bin.dat"]["changed"] is None and f["bin.dat"]["staged"], f["bin.dat"]
        assert (root["add"], root["del"]) == (4, 3), (root["add"], root["del"])
        # Its diff: HEAD against the index, every changed line reviewed.
        d = rift("diff", "--root", r, "--path", "a.txt", "--source", "staged")
        got = [(l["kind"], l["old"], l["new"], l["text"], l["reviewed"]) for h in d["hunks"] for l in h["lines"] if l["kind"] in "+-"]
        assert got == [("-", 2, None, "2", True), ("+", None, 2, "TWO", True), ("-", 9, None, "9", True), ("+", None, 9, "nine", True)], got
        assert all(l["reviewed"] is None for h in d["hunks"] for l in h["lines"] if l["kind"] == " ")
        assert d["file"]["reviewed"] == 4 and d["source"]["kind"] == "staged", d["file"]
        # Coloured from the index's text, not the file's: the file's "six" isn't in it.
        assert "six" not in d["patch"] and "eleven" not in d["patch"], d["patch"]
        moved = rift("diff", "--root", r, "--path", "new.txt", "--source", "staged")
        assert moved["file"]["old_path"] == "old.txt" and lines_of(moved)[-1] == ("+", None, 4, "fourth"), lines_of(moved)
        assert rift("diff", "--root", r, "--path", "untouched.txt", "--source", "staged", code=1)["code"] == "no_such_file"
        e = rift("diff", "--root", r, "--path", "untouched.txt", "--source", "staged", code=1)
        assert e["message"] == "nothing in untouched.txt is staged", e
        # grep looks through the staged diff's lines.
        places = rift("grep", "--root", r, "--find", "nine", "--source", "staged")["places"]
        assert [(p["file"], p["lines"]) for p in places] == [("a.txt", [9, 9])], places
        assert rift("grep", "--root", r, "--find", "zzz", "--source", "staged")["places"] == [], "an untracked file isn't staged"
        # Taking a review back from staged: +N is the index's line, -N the last
        # commit's. The added "nine" alone leaves 9's removal reviewed.
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "+9", "--unstage", "--source", "staged")
        assert out["kind"] == "unstaged" and out["files"] == ["a.txt"] and out["undo"], out
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n10\n", cached(r, "a.txt")
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "-9", "--unstage", "--source", "staged")
        assert cached(r, "a.txt") == b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n", cached(r, "a.txt")
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "-2", "--unstage", "--source", "staged")
        # 2 comes back right after TWO, the line beside it, which stays staged.
        assert cached(r, "a.txt") == b"1\nTWO\n2\n3\n4\n5\n6\n7\n8\n9\n10\n", cached(r, "a.txt")
        rift("undo", "--root", r, "--undo", out["undo"])
        # From diff, +9 would have been the file's line 9 ("nine" is the file's line 9 too here): the same.
        # Every staged line picked: the whole file, back to the last commit.
        rift("stage", "--root", r, "--path", "a.txt", "--lines", "-2,+2", "--unstage", "--source", "staged")
        assert git(r, "diff", "--cached", "--name-only", "--", "a.txt") == "", git(r, "diff", "--cached")
        assert "a.txt" not in by_path(one_root("--root", r, "--source", "staged")), "nothing of it is staged now"
        # Whole files, as from diff: a rename by both names.
        out = rift("stage", "--root", r, "--path", "new.txt", "--path", "gone.txt", "--unstage", "--source", "staged")
        assert sorted(out["files"]) == ["gone.txt", "new.txt", "old.txt"], out
        st = git(r, "status", "--porcelain=v1")
        assert " D old.txt" in st and "?? new.txt" in st and " D gone.txt" in st, st
        # Nothing is thrown away from staged, and nothing more is staged from it.
        e = rift("discard", "--root", r, "--path", "fresh.txt", "--source", "staged", code=1)
        assert (e["code"], e["message"], e["help"]) == ("bad_args", "a staged change is reviewed: Rift never throws it away", "m takes the review back first"), e
        e = rift("discard", "--root", r, "--path", "fresh.txt", "--lines", "+1", "--source", "staged", code=1)
        assert e["code"] == "bad_args" and "never throws it away" in e["message"], e
        assert rift("stage", "--root", r, "--path", "fresh.txt", "--source", "staged", code=1)["code"] == "bad_args"
        assert git(r, "status", "--porcelain=v1", "--", "fresh.txt") == "A  fresh.txt\n"
        # A conflict shows as one, unreviewed, and is refused as everywhere.
        c = review_repo("staged-conflict")
        write(f"{c}/x.txt", "base\n")
        git(c, "add", "-A")
        git(c, "commit", "-qm", "base")
        git(c, "checkout", "-qb", "side")
        write(f"{c}/x.txt", "side\n")
        git(c, "commit", "-qam", "side")
        git(c, "checkout", "-q", "main")
        write(f"{c}/x.txt", "main\n")
        git(c, "commit", "-qam", "main")
        subprocess.run(["git", "merge", "side"], cwd=c, env=ENV, capture_output=True)
        u = by_path(one_root("--root", c, "--source", "staged"))["x.txt"]
        assert (u["status"], u["conflict"], u["staged"], u["todo"]) == ("U", True, False, True), u
        assert rift("stage", "--root", c, "--path", "x.txt", "--unstage", "--source", "staged", code=1)["code"] == "conflict"
        # A repository with no commit: staged is the index against nothing.
        i = review_repo("staged-initial")
        write(f"{i}/a.txt", "a\nb\n")
        write(f"{i}/b.txt", "b\n")
        git(i, "add", "a.txt")
        f = by_path(one_root("--root", i, "--source", "staged"))
        assert set(f) == {"a.txt"} and (f["a.txt"]["status"], f["a.txt"]["add"], f["a.txt"]["reviewed"]) == ("A", 2, 2), f
        assert lines_of(rift("diff", "--root", i, "--path", "a.txt", "--source", "staged")) == [("+", None, 1, "a"), ("+", None, 2, "b")]
        assert "staged (what's reviewed)" in rift("scan", "--root", r, "--source", "sideways", code=1)["help"]

    ok("staged: the last commit against the index as a fourth view; its diff all reviewed; unstaging from it by the index's numbers; nothing thrown away", check_staged)

    def check_redo():
        # An undo answers with a redo: the same snapshot the other way round,
        # so undoing it does the thing again, and that answers a redo too.
        r = review_repo("redo")
        write(f"{r}/a.txt", "1\n2\n3\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/a.txt", "1\nTWO\n3\nfour\n")
        out = rift("stage", "--root", r, "--path", "a.txt", "--lines", "+4")
        assert cached(r, "a.txt") == b"1\n2\n3\nfour\n"
        undone = rift("undo", "--root", r, "--undo", out["undo"])
        assert undone["files"] == ["a.txt"] and os.path.exists(undone["redo"]), undone
        assert cached(r, "a.txt") == b"1\n2\n3\n", "undone"
        redone = rift("undo", "--root", r, "--undo", undone["redo"])
        assert redone["kind"] == "undone" and redone["files"] == ["a.txt"] and redone["redo"], redone
        assert cached(r, "a.txt") == b"1\n2\n3\nfour\n", "redone"
        assert not os.path.exists(undone["redo"]), "a redo is taken once too"
        again = rift("undo", "--root", r, "--undo", redone["redo"])
        assert cached(r, "a.txt") == b"1\n2\n3\n", "and back again"
        # A redo over something newer is refused like an undo.
        git(r, "add", "a.txt")
        e = rift("undo", "--root", r, "--undo", again["redo"], code=1)
        assert e["code"] == "changed", e
        git(r, "reset", "-q", "a.txt")
        # A throw-away's redo brings the file's bytes back, mode included.
        write(f"{r}/s.sh", "#!/bin/sh\necho hi\n")
        os.chmod(f"{r}/s.sh", 0o755)
        gone = rift("discard", "--root", r, "--path", "s.sh")
        back = rift("undo", "--root", r, "--undo", gone["undo"])
        assert os.path.exists(f"{r}/s.sh")
        rift("undo", "--root", r, "--undo", back["redo"])
        assert not os.path.exists(f"{r}/s.sh"), "thrown away again"
        rift("undo", "--root", r, "--undo", rift("undo", "--root", r, "--undo", back["redo"], code=1) and gone["undo"], code=1)
        # A kept change (a patch) goes back and forth exactly: CRLF and no
        # newline at the end included.
        with open(f"{r}/win.txt", "wb") as fh:
            fh.write(b"one\r\ntwo\r\nthree\r\n")
        with open(f"{r}/open.txt", "wb") as fh:
            fh.write(b"one\ntwo\nthree")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "endings")
        m = {"rift": 1, "places": [
            {"file": "win.txt", "lines": [2, 2], "code": "two", "replace_with": "TWO\nand a half"},
            {"file": "open.txt", "lines": [3, 3], "code": "three", "replace_with": "THREE\nFOUR"}]}
        done = rift("apply", "--root", r, "--message", msg(m, "redo-endings.json"))
        after = (open(f"{r}/win.txt", "rb").read(), open(f"{r}/open.txt", "rb").read())
        assert after == (b"one\r\nTWO\r\nand a half\r\nthree\r\n", b"one\ntwo\nTHREE\nFOUR"), after
        rift("apply", "--root", r, "--patch", done["undo"], "--reverse")
        assert (open(f"{r}/win.txt", "rb").read(), open(f"{r}/open.txt", "rb").read()) == (b"one\r\ntwo\r\nthree\r\n", b"one\ntwo\nthree")
        assert git(r, "status", "--porcelain") == "", "back, byte for byte"
        rift("apply", "--root", r, "--patch", done["undo"])
        assert (open(f"{r}/win.txt", "rb").read(), open(f"{r}/open.txt", "rb").read()) == after, "and forth again"

    ok("redo: an undo answers with its own undo; a patch goes back and forth exactly, CRLF and no last newline included", check_redo)

    def check_detail():
        # A place may list each of its lines (the detail); then the code
        # edited in place is an answer, and the detail's kept lines are the
        # place's text to find in the file.
        r = review_repo("detail")
        write(f"{r}/a.txt", "one\ntwo\nthree\nfour\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        detail = [{"kind": "removed", "old": 2, "new": None, "text": "old two", "reviewed": False},
                  {"kind": "added", "old": None, "new": 2, "text": "two", "reviewed": False},
                  {"kind": "same", "old": 3, "new": 3, "text": "three", "reviewed": None}]
        place = lambda code, rw=None: {"rift": 1, "places": [
            {"file": "a.txt", "lines": [2, 3], "code": code, "replace_with": rw, "note": None, "detail": detail}]}
        # Unedited: the message points.
        out = rift("check", "--message", msg(place("two\nthree"), "d1.json"))
        assert out["places"][0]["answered"] is False, out
        out = rift("patch", "--root", r, "--message", msg(place("two\nthree"), "d1.json"))
        assert out["files"] == [] and out["places"][0]["state"] == "here", out
        # Edited in place: the answer.
        out = rift("check", "--message", msg(place("TWO\nthree"), "d2.json"))
        assert out["places"][0]["answered"] is True, out
        out = rift("patch", "--root", r, "--message", msg(place("TWO\nthree"), "d2.json"))
        assert out["lands"] is True and out["patch"].endswith("@@ -2,2 +2,2 @@\n-two\n-three\n+TWO\n+three\n"), out["patch"]
        done = rift("apply", "--root", r, "--message", msg(place("TWO\nthree"), "d2.json"))
        assert open(f"{r}/a.txt").read() == "one\nTWO\nthree\nfour\n"
        rift("apply", "--root", r, "--patch", done["undo"], "--reverse")
        # replace_with still wins over an edited code.
        rift("apply", "--root", r, "--message", msg(place("TWO\nthree", "deux\ntrois"), "d3.json"))
        assert open(f"{r}/a.txt").read() == "one\ndeux\ntrois\nfour\n"
        git(r, "checkout", "--", "a.txt")
        # An empty edited code takes the lines out.
        rift("apply", "--root", r, "--message", msg(place(""), "d4.json"))
        assert open(f"{r}/a.txt").read() == "one\nfour\n"
        git(r, "checkout", "--", "a.txt")
        # The detail's lines moved: found by their text; changed: refused.
        write(f"{r}/a.txt", "zero\none\ntwo\nthree\nfour\n")
        out = rift("patch", "--root", r, "--message", msg(place("TWO\nthree"), "d2.json"))
        assert out["places"][0]["state"] == "moved" and out["places"][0]["at"] == [3, 4], out["places"]
        rift("apply", "--root", r, "--message", msg(place("TWO\nthree"), "d2.json"))
        assert open(f"{r}/a.txt").read() == "zero\none\nTWO\nthree\nfour\n"
        write(f"{r}/a.txt", "one\n2\n3\nfour\n")
        e = rift("apply", "--root", r, "--message", msg(place("TWO\nthree"), "d2.json"), code=1)
        assert e["code"] == "apply_failed", e
        assert open(f"{r}/a.txt").read() == "one\n2\n3\nfour\n", "left alone"
        git(r, "checkout", "--", "a.txt")
        # A detail that doesn't fit its lines is refused, saying what doesn't fit.
        off = place("two\nthree")
        off["places"][0]["detail"] = [{"kind": "added", "old": None, "new": 2, "text": "two", "reviewed": False}]
        for cmd in (("check",), ("patch", "--root", r), ("apply", "--root", r)):
            e = rift(*cmd, "--message", msg(off, "d5.json"), code=1)
            assert e["code"] == "bad_message" and "doesn't fit its lines" in e["message"], (cmd, e)
            assert "2-3" in e["help"] and "[2]" in e["help"], e["help"]
        assert open(f"{r}/a.txt").read() == "one\ntwo\nthree\nfour\n", "nothing moved"
        bad_kind = place("two\nthree")
        bad_kind["places"][0]["detail"] = [{"kind": "gone", "old": 2, "new": 2, "text": "two"}, {"kind": "same", "old": 3, "new": 3, "text": "three"}]
        assert '"kind" is "gone"' in rift("check", "--message", msg(bad_kind, "d6.json"), code=1)["message"]
        # Without a detail, an edited code is nothing to go on: the place only points.
        plain = {"rift": 1, "places": [{"file": "a.txt", "lines": [2, 2], "code": "TWO", "replace_with": None}]}
        assert rift("check", "--message", msg(plain, "d7.json"))["places"][0]["answered"] is False
        assert rift("patch", "--root", r, "--message", msg(plain, "d7.json"))["files"] == []

    ok("a place's detail: each line one by one, checked against its lines; an edited code is the answer, found by the detail's lines", check_detail)

    def check_places_text():
        # The ways an agent or a compiler writes a place, and what isn't one.
        r = review_repo("places-text")
        write(f"{r}/app.ts", "".join(f"line {i}\n" for i in range(1, 6)))
        write(f"{r}/src/x.js", "x\ny\n")
        write(f"{r}/my file.ts", "m\n")
        write(f"{r}/odd:name.ts", "o\n")
        write(f"{r}/y.ts", "y\n")
        text = os.path.join(TMP2, "trace.txt")
        write(text, (
            "app.ts:12:5 - error TS2322: x is unused\n"
            "app.ts(2,5): error TS2322: y is unused\n"
            "    at f (src/x.js:1:5)\n"
            f"    at g ({r}/src/x.js:2:9)\n"
            "listening on localhost:8080 and http://host:3000/x\n"
            "C:\\x\\y.ts:12 is on another machine\n"
            "see my file.ts:1 and odd:name.ts:1 here\n"
            "app.ts:99 is past the end\n"
            "app.ts:3 twice on one line: app.ts:3, and app.ts:2 again\n"
            "y.ts:1 \u2014 a note after the place\n"
        ))
        out = rift("places", "--root", r, "--text", text)
        got = [(p["file"], p["lines"], p["note"]) for p in out["places"]]
        assert got == [
            ("app.ts", [12, 12], "error TS2322: x is unused"),
            ("app.ts", [2, 2], "error TS2322: y is unused"),
            ("src/x.js", [1, 1], "at f"),
            ("src/x.js", [2, 2], "at g"),
            ("my file.ts", [1, 1], "see and here"),
            ("odd:name.ts", [1, 1], "see and here"),
            ("app.ts", [99, 99], "is past the end"),
            ("app.ts", [3, 3], "twice on one line:, and again"),
            ("y.ts", [1, 1], "a note after the place"),
        ], got
        # (localhost:8080, http://host:3000/x and C:\x\y.ts:12 are no places; a
        # place named twice, on one line or two, is one; a line past the end
        # is kept as written: show says what's there when it is opened.)
        assert rift("show", "--root", r, "--path", "app.ts", "--lines", "99", code=1)["code"] == "bad_args"

    ok("places: compiler and stack-trace forms, names with spaces or colons, addresses and Windows paths left out", check_places_text)

    def check_places_note_brackets():
        # A bracket at a note's end that closes one the note opened is the
        # note's own: Node's frame names (at Object.<anonymous>), a remark in
        # brackets. The brackets around a place, a pair with nothing in it
        # and a note in brackets whole are left out as before.
        r = review_repo("places-brackets")
        write(f"{r}/src/app.js", "".join(f"line {i}\n" for i in range(1, 9)))
        text = os.path.join(TMP2, "brackets.txt")
        write(text, (
            "    at Object.<anonymous> (src/app.js:1:5)\n"
            "    at new Server (src/app.js:2:9)\n"
            "    at f (src/app.js:3:1)\n"
            "src/app.js:4: the x is unused (twice)\n"
            "src/app.js:5 see [the docs] \u2014\n"
            "src/app.js:6 returns Map<K, V>\n"
            "(see) src/app.js:7\n"
            "(src/app.js:8 is wrong)\n"
        ))
        got = [(p["file"], p["lines"][0], p["note"]) for p in rift("places", "--root", r, "--text", text)["places"]]
        assert got == [
            ("src/app.js", 1, "at Object.<anonymous>"),
            ("src/app.js", 2, "at new Server"),
            ("src/app.js", 3, "at f"),
            ("src/app.js", 4, "the x is unused (twice)"),
            ("src/app.js", 5, "see [the docs]"),
            ("src/app.js", 6, "returns Map<K, V>"),
            ("src/app.js", 7, "see"),
            ("src/app.js", 8, "is wrong"),
        ], got

    ok("places: a note keeps a bracket at its end that closes one it opened (at Object.<anonymous>, (twice)); the brackets around a place stay out", check_places_note_brackets)

    def check_places_python():
        # A Python traceback's frames are places, as other stack frames are:
        # the file (as written, or a whole path inside the root), the line,
        # and the rest of the line as the note ("in main"). A file outside the
        # root or not there, and Python's own made-up names, are no places;
        # the same frame twice is one.
        r = review_repo("places-python")
        write(f"{r}/app.py", "".join(f"line {i}\n" for i in range(1, 9)))
        write(f"{r}/pkg/mod.py", "a\nb\nc\n")
        write(f"{r}/my app.py", "m\n")
        outside = os.path.join(TMP2, "outside.py")
        write(outside, "o\n")
        text = os.path.join(TMP2, "traceback.txt")
        write(text, (
            "Traceback (most recent call last):\n"
            f'  File "{r}/app.py", line 8, in <module>\n'
            "    main()\n"
            '  File "pkg/mod.py", line 2, in main\n'
            "    return f(0)\n"
            "           ^^^^\n"
            '  File "pkg/mod.py", line 2, in main\n'
            '  File "my app.py", line 1, in f\n'
            '  File "<frozen runpy>", line 88, in _run_code\n'
            f'  File "{outside}", line 1, in g\n'
            '  File "gone.py", line 3, in h\n'
            '  |   File "app.py", line 4, in grouped\n'
            "ZeroDivisionError: division by zero\n"
            '  File "app.py", line 2\n'
            "    def f(\n"
            "         ^\n"
            "SyntaxError: '(' was never closed\n"
            '  File "app.py" line 5, in f\n'
            '  File "app.py", line 6x\n'
        ))
        out = rift("places", "--root", r, "--text", text)
        got = [(p["file"], p["lines"], p["note"]) for p in out["places"]]
        assert got == [
            ("app.py", [8, 8], "in <module>"),
            ("pkg/mod.py", [2, 2], "in main"),
            ("my app.py", [1, 1], "in f"),
            ("app.py", [4, 4], "in grouped"),
            ("app.py", [2, 2], None),
        ], got
        assert all(p["root"] == p["top"] == os.path.realpath(r) for p in out["places"]), out
        # From a subfolder of the repository, a name relative to it, as the
        # other forms are read.
        write(text, '  File "mod.py", line 3, in k\n')
        out = rift("places", "--root", f"{r}/pkg", "--text", text)
        got = [(p["root"], p["top"], p["file"], p["lines"], p["note"]) for p in out["places"]]
        assert got == [(os.path.realpath(f"{r}/pkg"), os.path.realpath(r), "pkg/mod.py", [3, 3], "in k")], got
        # And a traceback as this Python writes one (in plain text, as a
        # terminal's copy has it).
        real = review_repo("places-python-real")
        write(f"{real}/app.py", "def f(x):\n    return 1 / x\n\n\ndef main():\n    return f(0)\n\n\nmain()\n")
        plain = {k: v for k, v in ENV.items() if k != "FORCE_COLOR"}
        ran = subprocess.run([sys.executable, "app.py"], cwd=real, env={**plain, "PYTHON_COLORS": "0", "NO_COLOR": "1"}, capture_output=True, text=True)
        assert ran.returncode == 1 and ran.stderr.startswith("Traceback (most recent call last):"), ran.stderr
        write(text, ran.stderr)
        got = [(p["file"], p["lines"], p["note"]) for p in rift("places", "--root", real, "--text", text)["places"]]
        assert got == [("app.py", [9, 9], "in <module>"), ("app.py", [6, 6], "in main"), ("app.py", [2, 2], "in f")], (got, ran.stderr)

    ok("places: a Python traceback's frames (File \"app.py\", line 2, in f): the file, the line and the note, as other stack frames; Python's made-up names, files outside the root or not there are none", check_places_python)

    def check_refusals():
        write(os.path.join(TMP2, "empty.diff"), "\n")
        assert rift("patch", "--root", repo, "--patch", os.path.join(TMP2, "empty.diff"), code=1)["code"] == "bad_message"
        assert rift("patch", "--root", repo, code=1)["code"] == "bad_args"
        assert rift("apply", "--root", repo, "--message", "/nope.json", code=1)["code"] == "no_such_file"
        plain = os.path.join(TMP2, "plain")
        os.makedirs(plain, exist_ok=True)
        write(f"{plain}/a.txt", "one\n")
        write(f"{plain}/a.txt", "one\ntwo\nthree\n")
        before = rift("patch", "--root", plain, "--message", msg(code_msg))
        assert before["lands"] is True and [f["path"] for f in before["files"]] == ["a.txt"], before
        out = rift("apply", "--root", plain, "--message", msg(code_msg))
        assert open(f"{plain}/a.txt").read() == "one\nTWO\nand a half\nthree\n", "a plain folder takes it"
        rift("apply", "--root", plain, "--patch", out["undo"], "--reverse")
        assert open(f"{plain}/a.txt").read() == "one\ntwo\nthree\n", "and gives it back"
        # A message that names a file outside the folder never gets that far.
        out = rift("patch", "--root", repo, "--message", msg(
            {"rift": 1, "places": [{"file": "../../etc/hosts", "lines": [1, 1], "code": "x",
                                                    "replace_with": "y"}]}, "out.json"), code=1)
        assert out["code"] == "bad_message" and "outside the folder" in out["message"], out

    ok("every refusal on the way in: empty, missing, a path leading out; a plain folder takes a change", check_refusals)

    # ---------------------------------------------------------------- git settings
    # Settings in a repository's own config (the person's global config can't
    # be counted on to have them, so the repository has them), and in git's
    # environment, that change what git writes where rift reads it. With
    # every one of them set, rift answers exactly as with none: the same
    # JSON, and the same files and index after a stage, a throw-away, an
    # apply and their undos.
    def settings_repo():
        top = os.path.join(TMP2, "settings")
        inner = os.path.join(top, "inner")
        os.makedirs(inner)
        git(inner, "init", "-q", "-b", "main", ".")
        write(f"{inner}/i.txt", "inner\n")
        git(inner, "add", "-A")
        git(inner, "commit", "-qm", "inner one")
        r = os.path.join(top, "clean", "repo")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        nums = lambda first, last, fmt="{}": "".join(fmt.format(i) + "\n" for i in range(first, last + 1))
        write(f"{r}/f.txt", nums(1, 20))
        write(f"{r}/g.txt", nums(1, 30, "g{}"))
        write(f"{r}/h.txt", nums(1, 30, "h{}"))
        write(f"{r}/blank.txt", "a\n\nb\n\nc\n")
        write(f"{r}/old.txt", nums(1, 10, "old {}"))
        write(f"{r}/src.txt", nums(1, 10, "source line {}"))
        write(f"{r}/caf\u00e9.txt", "caf\u00e9\n")
        write(f"{r}/dir/in.txt", "in\n")
        write(f"{r}/ws.txt", "a\nb\nc\n")
        write(f"{r}/ctx.txt", "x y\nz\n")
        case_sensitive = not os.path.exists(f"{r}/F.TXT")
        if case_sensitive:
            write(f"{r}/ci.txt", "lower\n")
            write(f"{r}/CI.txt", "upper\n")
        git(r, "add", "-A")
        # The first commit: its subject has an accent.
        git(r, "commit", "-qm", "caf\u00e9: the first")
        # A signed commit (an ssh key: no gpg needed) with a copy of a
        # changed file in it, and two changes ten lines apart in h.txt.
        write(f"{r}/src.txt", nums(1, 10, "source line {}").replace("line 5\n", "line five\n"))
        write(f"{r}/copy.txt", nums(1, 10, "source line {}"))
        write(f"{r}/h.txt", nums(1, 30, "h{}").replace("h3\n", "H3\n").replace("h14\n", "H14\n"))
        git(r, "add", "-A")
        signed = shutil.which("ssh-keygen") is not None
        if signed:
            key = os.path.join(top, "key")
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True)
            git(r, "-c", "gpg.format=ssh", "-c", f"user.signingKey={key}.pub", "commit", "-qS", "-m", "signed, with a copy")
        else:
            git(r, "commit", "-qm", "signed, with a copy")
        git(r, "-c", "protocol.file.allow=always", "submodule", "add", "-q", inner, "sub")
        git(r, "commit", "-qm", "the submodule")
        # What isn't committed: the submodule has a new commit and a change.
        write(f"{r}/sub/i.txt", "inner two\n")
        git(f"{r}/sub", "commit", "-qam", "inner two")
        write(f"{r}/sub/i.txt", "inner dirty\n")
        # 5 and 8 staged, 6 changed as well: three changes, a line apart.
        write(f"{r}/f.txt", nums(1, 20).replace("\n5\n", "\nfive\n").replace("\n8\n", "\neight\n"))
        git(r, "add", "f.txt")
        write(f"{r}/f.txt", nums(1, 20).replace("\n5\n", "\nfive\n").replace("\n6\n", "\nsix\n").replace("\n8\n", "\neight\n"))
        # Two changes ten lines apart: two hunks of their own even with context.
        write(f"{r}/g.txt", nums(1, 30, "g{}").replace("g3\n", "G3\n").replace("g14\n", "G14\n"))
        write(f"{r}/blank.txt", "a\n\nB\n\nc\n")
        git(r, "mv", "old.txt", "new.txt")
        write(f"{r}/new.txt", nums(1, 10, "old {}").replace("old 3\n", "new 3\n"))
        git(r, "add", "new.txt")
        write(f"{r}/caf\u00e9.txt", "CAF\u00c9\n")
        write(f"{r}/dir/in.txt", "IN\n")
        write(f"{r}/u.txt", "untracked\n")
        if case_sensitive:
            write(f"{r}/ci.txt", "LOWER\n")
            write(f"{r}/CI.txt", "UPPER\n")
        return top, r, signed, case_sensitive

    def check_git_settings():
        top, clean, signed, case_sensitive = settings_repo()
        ext = os.path.join(top, "junk.sh")
        write(ext, "#!/bin/sh\necho junk from an external diff\n")
        os.chmod(ext, 0o755)
        attrs = os.path.join(top, "attributes")
        write(attrs, "* diff=hostile\n")
        common = {
            "diff.context": "9", "diff.noprefix": "true", "diff.mnemonicPrefix": "true", "diff.relative": "true",
            "diff.external": ext, "core.attributesFile": attrs, "diff.hostile.textconv": "tr a-z A-Z",
            "diff.hostile.command": ext, "color.ui": "always", "color.diff": "always", "color.status": "always",
            "status.showUntrackedFiles": "no", "status.relativePaths": "false", "core.quotePath": "false",
            "diff.suppressBlankEmpty": "true", "log.showSignature": "true", "log.showRoot": "false",
        }
        settings = {
            "one": {**common, "diff.interHunkContext": "5", "diff.renames": "copies", "status.renames": "false",
                    "diff.ignoreSubmodules": "all", "diff.submodule": "log", "i18n.logOutputEncoding": "ISO-8859-1",
                    "apply.whitespace": "fix", "apply.ignoreWhitespace": "change"},
            "two": {**common, "diff.interHunkContext": "9", "diff.renames": "false", "status.renames": "copies",
                    "diff.ignoreSubmodules": "dirty", "diff.submodule": "diff", "i18n.commitEncoding": "ISO-8859-1",
                    "apply.whitespace": "error"},
        }
        # git's environment: a -u that beats every -U, pathspecs taken as
        # plain names or in any case, and messages in another language (the
        # person's own locale, so it exists, with LANGUAGE asking for German).
        hostile_env = {**ENV, "GIT_DIFF_OPTS": "-u5", "GIT_LITERAL_PATHSPECS": "1", "GIT_ICASE_PATHSPECS": "1", "LANGUAGE": "de"}
        if hostile_env.get("LC_ALL", "") in ("", "C", "POSIX"):
            hostile_env.pop("LC_ALL", None)
            if hostile_env.get("LANG", "") in ("", "C", "POSIX"):
                hostile_env["LANG"] = "en_US.UTF-8"
        plain = os.path.join(top, "plain")
        write(f"{plain}/a.txt", "a\n")
        english = subprocess.run(["git", "rev-parse", "--show-toplevel"], cwd=plain, env=hostile_env, capture_output=True, text=True)
        translated = "not a git repository" not in english.stderr.lower()
        text = os.path.join(top, "reply.txt")
        write(text, "- f.txt:6 six\n- caf\u00e9.txt:1 the accent\n- g.txt:14-14 far\n")
        ws_msg = os.path.join(top, "ws.json")
        write(ws_msg, json.dumps({"rift": 1, "places": [{"file": "ws.txt", "lines": [2, 2], "code": "b", "replace_with": "B  "}]}))
        # Its context has two spaces where the file has one: refused, unless
        # whitespace changes are ignored.
        ctx_patch = os.path.join(top, "ctx.diff")
        write(ctx_patch, "--- a/ctx.txt\n+++ b/ctx.txt\n@@ -1,2 +1,2 @@\n x  y\n-z\n+Z\n")

        def answer(r, args, env):
            p = subprocess.run([BIN, *[a.replace("<R>", r) for a in args]], env=env, capture_output=True, text=True)
            return p.returncode, p.stdout

        def plainly(r, out):
            for spelled in sorted({r, os.path.realpath(r)}, key=len, reverse=True):
                out = out.replace(spelled, "<R>")
            return re.sub(r"[^\"]*/rift-undo(-\d+)?/[A-Za-z0-9._-]+", "<UNDO>", out)

        def state(r):
            files = {}
            for base, dirs, names in os.walk(r):
                dirs[:] = [d for d in dirs if d != ".git"]
                for n in names:
                    p = os.path.join(base, n)
                    with open(p, "rb") as fh:
                        files[os.path.relpath(p, r)] = fh.read()
            index = subprocess.run(["git", "ls-files", "-s", "-z"], cwd=r, env=ENV, capture_output=True).stdout
            return files, index

        def copy(name, src):
            # (Every copy's folder has the same name: a scan names the repository by it.)
            dst = os.path.join(top, "copies", name, "repo")
            if os.path.exists(dst):
                shutil.rmtree(dst)
            shutil.copytree(src, dst, symlinks=True)
            return dst

        hostile = {}
        for name, values in settings.items():
            h = copy(f"{name}-src", clean)
            for key, value in values.items():
                git(h, "config", key, value)
            hostile[name] = h
        # The settings change what git itself writes (else this proves nothing).
        one = hostile["one"]
        raw = ["--no-ext-diff", "--no-textconv", "--no-color"]
        assert git(clean, "diff", *raw, "HEAD", "-U0", "--", "f.txt").count("\n@@") == 2, "two changes, two hunks"
        assert git(one, "diff", *raw, "HEAD", "-U0", "--", "f.txt").count("\n@@") == 1, "interHunkContext joins the changes"
        assert " sub" not in git(one, "status", "--porcelain"), "diff.ignoreSubmodules hides the submodule"
        assert "\\303\\251" not in git(one, "diff", *raw, "HEAD", "--", "caf\u00e9.txt"), "core.quotePath=false writes the name as it is: " + git(one, "diff", *raw, "HEAD", "--", "caf\u00e9.txt")[:300]
        assert "\\303\\251" in git(clean, "diff", *raw, "HEAD", "--", "caf\u00e9.txt"), "else it's quoted"
        lands = lambda r: subprocess.run(["git", "apply", "--check", ctx_patch], cwd=r, env=ENV, capture_output=True).returncode
        assert (lands(clean), lands(one)) == (1, 0), "apply.ignoreWhitespace=change lands a patch whose spaces differ"
        wrong = []
        compared = 0

        def same(what, c, hs):
            nonlocal compared
            compared += 1
            for name, h in hs.items():
                if c != h:
                    a, b = repr(c), repr(h)
                    at = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
                    wrong.append(f"{what} ({name}), from character {at}: clean {a[max(0, at - 80):at + 160]} | set {b[max(0, at - 80):at + 160]}")

        reads = [
            ["scan", "--root", "<R>"], ["scan", "--root", "<R>", "--source", "todo"], ["scan", "--root", "<R>", "--source", "staged"],
            ["scan", "--root", "<R>", "--source", "show"], ["scan", "--root", "<R>", "--source", "show", "--rev", "HEAD~1"],
            ["scan", "--root", "<R>", "--source", "show", "--rev", "HEAD~2"], ["scan", "--root", "<R>/dir"],
            ["scan", "--root", plain], ["scan", "--root", "<R>", "--root", plain],
            ["show", "--root", "<R>", "--path", "f.txt"], ["show", "--root", "<R>", "--path", "caf\u00e9.txt", "--lines", "1"],
            ["places", "--root", "<R>", "--text", text], ["grep", "--root", "<R>", "--find", "e"],
            ["grep", "--root", "<R>", "--find", "g", "--all"], ["grep", "--root", "<R>", "--find", "i", "--source", "todo"],
            ["grep", "--root", "<R>", "--find", "line", "--all", "--source", "show", "--rev", "HEAD~1"],
            ["grep", "--root", "<R>", "--find", "h", "--all", "--source", "show", "--rev", "HEAD~1"],
            ["patch", "--root", "<R>", "--message", ws_msg], ["patch", "--root", "<R>", "--patch", ctx_patch],
            ["apply", "--root", "<R>", "--patch", ctx_patch, "--check"],
        ]
        for src in ([], ["--source", "todo"], ["--source", "staged"], ["--source", "show", "--rev", "HEAD~1"], ["--source", "show", "--rev", "HEAD~2"]):
            listed = rift("scan", "--root", clean, *src)["roots"][0]["files"]
            assert listed, src
            for f in listed:
                for more in ([], ["--context", "0"], ["--context", "9", "--no-syntax"]):
                    reads.append(["diff", "--root", "<R>", "--path", f["path"], *src, *more])
        assert any(a[1:5] == ["--root", "<R>", "--path", "sub"] for a in reads), "the submodule is among the files"
        for args in reads:
            c = answer(clean, args, ENV)
            same(" ".join(args), (c[0], plainly(clean, c[1])),
                 {name: (lambda o: (o[0], plainly(h, o[1])))(answer(h, args, hostile_env)) for name, h in hostile.items()})
        steps = [
            [["stage", "--root", "<R>", "--path", "f.txt", "--lines", "-6,+6"], ["scan", "--root", "<R>"],
             ["diff", "--root", "<R>", "--path", "f.txt"], ["undo", "--root", "<R>", "--undo", "<UNDO>"]],
            [["discard", "--root", "<R>", "--path", "f.txt", "--lines", "-6,+6"], ["diff", "--root", "<R>", "--path", "f.txt"],
             ["undo", "--root", "<R>", "--undo", "<UNDO>"]],
            [["stage", "--root", "<R>", "--path", "f.txt", "--lines", "-5,+5,-8", "--unstage"], ["scan", "--root", "<R>", "--source", "staged"],
             ["stage", "--root", "<R>", "--path", "f.txt", "--lines", "+6", "--source", "todo"], ["scan", "--root", "<R>", "--source", "todo"]],
            [["stage", "--root", "<R>", "--path", "g.txt", "--lines", "+14"], ["discard", "--root", "<R>", "--path", "g.txt", "--lines", "-3,+3"],
             ["scan", "--root", "<R>"], ["undo", "--root", "<R>", "--undo", "<UNDO>"]],
            [["stage", "--root", "<R>", "--path", "new.txt", "--lines", "-3,+3", "--unstage"], ["scan", "--root", "<R>"],
             ["stage", "--root", "<R>", "--path", "new.txt"], ["scan", "--root", "<R>", "--source", "staged"]],
            [["stage", "--root", "<R>", "--path", "blank.txt", "--lines", "+3"], ["diff", "--root", "<R>", "--path", "blank.txt"],
             ["discard", "--root", "<R>", "--path", "caf\u00e9.txt"], ["discard", "--root", "<R>", "--path", "dir/in.txt", "--lines", "-1,+1"],
             ["scan", "--root", "<R>"]],
            [["apply", "--root", "<R>", "--message", ws_msg], ["diff", "--root", "<R>", "--path", "ws.txt"],
             ["apply", "--root", "<R>", "--patch", "<UNDO>", "--reverse"], ["scan", "--root", "<R>"]],
        ]
        if case_sensitive:
            steps.append([["discard", "--root", "<R>", "--path", "ci.txt"], ["stage", "--root", "<R>", "--path", "CI.txt"], ["scan", "--root", "<R>"]])
        for k, seq in enumerate(steps):
            runs = {}
            for name, src in [("clean", clean), *hostile.items()]:
                r = copy(f"{name}-{k}", src)
                env = ENV if name == "clean" else hostile_env
                outs, undo = [], None
                for step in seq:
                    args = [(undo or "/no/undo/came") if a == "<UNDO>" else a for a in step]
                    code, out = answer(r, args, env)
                    try:
                        undo = json.loads(out).get("undo") or undo
                    except (json.JSONDecodeError, AttributeError):
                        pass
                    outs.append((code, plainly(r, out)))
                runs[name] = (outs, state(r))
            for i, step in enumerate(seq):
                same(" ".join(step), runs["clean"][0][i], {name: runs[name][0][i] for name in hostile})
            same(f"the files and the index after {' then '.join(s[0] for s in seq)}", runs["clean"][1], {name: runs[name][1] for name in hostile})
        assert not wrong, f"{len(wrong)} answers differ from the clean config's ({compared} compared, each with both sets of settings):\n    " + "\n    ".join(wrong[:12])
        # The run proved what it says only if it saw each thing the settings change.
        scans = {s: one_root("--root", clean, *s) for s in (("--source", "show", "--rev", "HEAD~1"), ("--source", "show", "--rev", "HEAD~2"))}
        assert by_path(scans[("--source", "show", "--rev", "HEAD~2")])["f.txt"]["status"] == "A", "the first commit's files show"
        assert scans[("--source", "show", "--rev", "HEAD~2")]["commit"]["subject"] == "caf\u00e9: the first"
        assert by_path(scans[("--source", "show", "--rev", "HEAD~1")])["copy.txt"]["old_path"] is None, "a copy is a new file"
        d = rift("diff", "--root", clean, "--path", "blank.txt")
        assert [(l["kind"], l["old"], l["new"]) for h in d["hunks"] for l in h["lines"]][:3] == [(" ", 1, 1), (" ", 2, 2), ("-", 3, None)], d["hunks"]
        # Changes ten lines apart are two hunks, in the files and in a commit.
        assert len(rift("diff", "--root", clean, "--path", "g.txt")["hunks"]) == 2
        assert len(rift("diff", "--root", clean, "--path", "h.txt", "--source", "show", "--rev", "HEAD~1")["hunks"]) == 2
        print(f"    ({compared} answers and states compared; signed commit: {'yes' if signed else 'no, ssh-keygen missing'}; "
              f"names in another case: {'yes' if case_sensitive else 'no, the folder ignores case'}; "
              f"git's own messages in German: {'yes' if translated else 'no, this git has no translations'})")

    ok("git settings in a repository's config and git's environment change nothing rift answers: scan, diff, show, places, grep, patch and apply, stage and discard --lines and their undos, exactly as with none", check_git_settings)

    # git's variables that choose a repository, a work tree, an index or an
    # object store (a git hook has some set for its own repository): each
    # one pointing at another repository, rift still acts on the root it was
    # given, answering exactly as with none, and leaves the other repository
    # alone, byte for byte. The config given with git -c stays the person's.
    def env_repos():
        top = os.path.join(TMP2, "env")
        r = os.path.join(top, "clean", "repo")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        nums = lambda first, last, fmt="{}": "".join(fmt.format(i) + "\n" for i in range(first, last + 1))
        write(f"{r}/f.txt", nums(1, 10))
        write(f"{r}/g.txt", nums(1, 5, "g{}"))
        write(f"{r}/keep.txt", "keep\n")
        write(f"{r}/sub/s.txt", "s\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "one")
        write(f"{r}/h.txt", "h one\nh two\n")
        write(f"{r}/f.txt", nums(1, 10).replace("\n5\n", "\nfive\n"))
        git(r, "add", "-A")
        git(r, "commit", "-qm", "two")
        write(f"{r}/g.txt", nums(1, 5, "g{}").replace("g2\n", "G2\n"))
        git(r, "commit", "-qam", "three")
        # The root's own replacement of its second commit (another subject):
        # git reads it unless told to look elsewhere for replacements.
        mid = git(r, "rev-parse", "HEAD~1").strip()
        x = git(r, "commit-tree", git(r, "rev-parse", "HEAD~1^{tree}").strip(), "-p", "HEAD~2", "-m", "two, as replaced").strip()
        git(r, "replace", mid, x)
        # What isn't committed: two changes in f.txt, g.txt staged and changed
        # again, a new file, a change in a subfolder.
        write(f"{r}/f.txt", nums(1, 10).replace("\n3\n", "\nthree\n").replace("\n5\n", "\nfive\n").replace("\n7\n", "\nseven\n"))
        write(f"{r}/g.txt", nums(1, 5, "g{}").replace("g2\n", "G2\n").replace("g4\n", "G4\n"))
        git(r, "add", "g.txt")
        write(f"{r}/g.txt", nums(1, 5, "g{}").replace("g2\n", "G2\n").replace("g4\n", "G4\n") + "g6\n")
        write(f"{r}/u.txt", "untracked\n")
        write(f"{r}/sub/s.txt", "s changed\n")
        # The other repository: its own files, commits, index, and a grafts
        # and a shallow file that name the root's second commit.
        o = os.path.join(top, "clean", "other")
        os.makedirs(o)
        git(o, "init", "-q", "-b", "main", ".")
        for i in range(2):
            write(f"{o}/o.txt", nums(1, i + 2, "o{}"))
            git(o, "add", "-A")
            git(o, "commit", "-qm", f"other {i}")
        write(f"{o}/o.txt", "o staged\n")
        git(o, "add", "-A")
        write(f"{o}/f.txt", "the other's f\n")
        write(f"{o}/.git/info/grafts", f"{mid}\n")
        write(f"{o}/.git/shallow", f"{mid}\n")
        return top, r, o

    def check_git_environment():
        top, clean, other = env_repos()
        other_head = git(other, "rev-parse", "HEAD").strip()
        text = os.path.join(top, "reply.txt")
        write(text, "- f.txt:3 three\n- h.txt:1 the second commit's\n- o.txt:1 the other's\n")
        m = os.path.join(top, "m.json")
        write(m, json.dumps({"rift": 1, "places": [{"file": "f.txt", "lines": [7, 7], "code": "seven", "replace_with": "SEVEN"}]}))
        p = os.path.join(top, "p.diff")
        write(p, "--- a/keep.txt\n+++ b/keep.txt\n@@ -1 +1 @@\n-keep\n+kept\n")
        excludes = os.path.join(top, "excludes")
        write(excludes, "u.txt\n")

        def values(o):
            g = os.path.join(o, ".git")
            return {
                "GIT_DIR": g, "GIT_WORK_TREE": o, "GIT_IMPLICIT_WORK_TREE": "0", "GIT_COMMON_DIR": g,
                "GIT_INDEX_FILE": os.path.join(g, "index"), "GIT_OBJECT_DIRECTORY": os.path.join(g, "objects"),
                "GIT_ALTERNATE_OBJECT_DIRECTORIES": os.path.join(g, "objects"), "GIT_GRAFT_FILE": os.path.join(g, "info", "grafts"),
                "GIT_NO_REPLACE_OBJECTS": "1", "GIT_REPLACE_REF_BASE": "refs/other-replace/", "GIT_SHALLOW_FILE": os.path.join(g, "shallow"),
                "GIT_PREFIX": "sub/", "GIT_CONFIG": os.path.join(g, "config"),
            }

        # Each alone, the pair a hook has, GIT_DIR with no work tree, all at once.
        sets = [[name] for name in values(other)] + [["GIT_DIR", "GIT_WORK_TREE"], ["GIT_DIR", "GIT_IMPLICIT_WORK_TREE"], list(values(other))]
        # The variables change what git itself answers in the root (else this
        # proves nothing): all but GIT_PREFIX, GIT_IMPLICIT_WORK_TREE alone
        # (it only counts with GIT_DIR) and GIT_CONFIG (git config's own).
        probes = [["rev-parse", "--show-toplevel", "--absolute-git-dir", "--git-common-dir"], ["status", "--porcelain=v2", "--branch"],
                  ["ls-files", "-s"], ["show", "-s", "--format=%H %s | %P", "HEAD~1"], ["cat-file", "-t", other_head]]
        plain_git = lambda env, args: subprocess.run(["git", "--no-optional-locks", *args], cwd=clean, env=env, capture_output=True, text=True)
        effective = set()
        for name, value in values(other).items():
            env = {**ENV, name: value}
            if any((lambda a, b: (a.returncode, a.stdout) != (b.returncode, b.stdout))(plain_git(ENV, args), plain_git(env, args)) for args in probes):
                effective.add(name)
        assert effective == set(values(other)) - {"GIT_PREFIX", "GIT_IMPLICIT_WORK_TREE", "GIT_CONFIG"}, sorted(effective)

        reads = [
            ["scan", "--root", "<R>"], ["scan", "--root", "<R>", "--source", "todo"], ["scan", "--root", "<R>", "--source", "staged"],
            ["scan", "--root", "<R>", "--source", "show"], ["scan", "--root", "<R>", "--source", "show", "--rev", "HEAD~1"],
            ["scan", "--root", "<R>", "--source", "show", "--rev", "HEAD~2"], ["scan", "--root", "<R>", "--source", "show", "--rev", other_head],
            ["scan", "--root", "<R>/sub"], ["diff", "--root", "<R>", "--path", "f.txt"], ["diff", "--root", "<R>", "--path", "g.txt", "--source", "staged"],
            ["diff", "--root", "<R>", "--path", "g.txt", "--source", "todo"], ["diff", "--root", "<R>", "--path", "u.txt"],
            ["diff", "--root", "<R>", "--path", "h.txt", "--source", "show", "--rev", "HEAD~1"],
            ["diff", "--root", "<R>/sub", "--path", "sub/s.txt", "--no-syntax"], ["show", "--root", "<R>", "--path", "f.txt", "--lines", "2-3"],
            ["places", "--root", "<R>", "--text", text], ["grep", "--root", "<R>", "--find", "e"],
            ["grep", "--root", "<R>", "--find", "h", "--all", "--source", "show", "--rev", "HEAD~1"],
            ["patch", "--root", "<R>", "--message", m], ["apply", "--root", "<R>", "--message", m, "--check"],
            ["propose", "--root", "<R>", "--patch", p, "--from", "me"],
        ]
        steps = [
            [["stage", "--root", "<R>", "--path", "f.txt", "--lines", "-3,+3"], ["scan", "--root", "<R>"], ["undo", "--root", "<R>", "--undo", "<UNDO>"],
             ["scan", "--root", "<R>", "--source", "staged"]],
            [["stage", "--root", "<R>", "--path", "f.txt", "--path", "u.txt"], ["stage", "--root", "<R>", "--path", "g.txt", "--unstage"],
             ["scan", "--root", "<R>"], ["undo", "--root", "<R>", "--undo", "<UNDO>"], ["scan", "--root", "<R>", "--source", "todo"]],
            [["discard", "--root", "<R>", "--path", "f.txt", "--lines", "-7,+7"], ["diff", "--root", "<R>", "--path", "f.txt"],
             ["undo", "--root", "<R>", "--undo", "<UNDO>"]],
            [["discard", "--root", "<R>", "--path", "g.txt"], ["scan", "--root", "<R>"], ["undo", "--root", "<R>", "--undo", "<UNDO>"],
             ["stage", "--root", "<R>", "--path", "sub/s.txt", "--lines", "-1,+1", "--unstage"]],
            [["apply", "--root", "<R>", "--message", m], ["diff", "--root", "<R>", "--path", "f.txt"],
             ["apply", "--root", "<R>", "--patch", "<UNDO>", "--reverse"], ["scan", "--root", "<R>"]],
        ]

        def tree(d):
            """Every file under D, .git included, by its bytes."""
            out = {}
            for base, _, names in os.walk(d):
                for n in names:
                    with open(os.path.join(base, n), "rb") as fh:
                        out[os.path.relpath(os.path.join(base, n), d)] = fh.read()
            return out

        def state(r):
            files = {k: v for k, v in tree(r).items() if not k.startswith(".git" + os.sep)}
            return files, subprocess.run(["git", "ls-files", "-s", "-z"], cwd=r, env=ENV, capture_output=True).stdout

        def copies(name):
            run = os.path.join(top, "runs", name)
            if os.path.exists(run):
                shutil.rmtree(run)
            r, o = os.path.join(run, "repo"), os.path.join(run, "other")
            shutil.copytree(clean, r, symlinks=True)
            shutil.copytree(other, o, symlinks=True)
            return r, o

        def plainly(out, r, o):
            for spelled in sorted({r, os.path.realpath(r), o, os.path.realpath(o)}, key=len, reverse=True):
                out = out.replace(spelled, "<O>" if spelled in (o, os.path.realpath(o)) else "<R>")
            return re.sub(r"[^\"]*/rift-undo(-\d+)?/[A-Za-z0-9._-]+", "<UNDO>", out)

        def one_run(name, env_of):
            """Every read, then each sequence on fresh copies, with ENV_OF(other)
            as rift's environment: the answers, the root's files and index
            after each sequence, and whether the other repository was left
            exactly as it was."""
            answers, after, untouched = [], [], True
            r, o = copies(f"{name}-reads")
            before = tree(o)
            for args in reads:
                res = subprocess.run([BIN, *[a.replace("<R>", r) for a in args]], env=env_of(o), capture_output=True, text=True)
                answers.append((res.returncode, plainly(res.stdout, r, o)))
            untouched &= tree(o) == before
            for k, seq in enumerate(steps):
                r, o = copies(f"{name}-{k}")
                before = tree(o)
                undo = None
                for args in seq:
                    args = [(undo or "/no/undo/came") if a == "<UNDO>" else a.replace("<R>", r) for a in args]
                    res = subprocess.run([BIN, *args], env=env_of(o), capture_output=True, text=True)
                    try:
                        undo = json.loads(res.stdout).get("undo") or undo
                    except (json.JSONDecodeError, AttributeError):
                        pass
                    answers.append((res.returncode, plainly(res.stdout, r, o)))
                after.append(state(r))
                untouched &= tree(o) == before
            return answers, after, untouched

        want = one_run("clean", lambda o: ENV)
        assert want[2], "nothing touches the other repository"
        hostile = {"+".join(names): (lambda names: lambda o: {**ENV, **{n: values(o)[n] for n in names}})(names) for names in sets}
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 2)) as pool:
            got = dict(zip(hostile, pool.map(lambda kv: one_run(kv[0], kv[1]), hostile.items())))
        labels = [" ".join(a) for a in reads] + [" ".join(a) for seq in steps for a in seq]
        wrong = []
        for name, (answers, after, untouched) in got.items():
            for label, w, g in zip(labels, want[0], answers):
                if w != g:
                    at = next((i for i, (x, y) in enumerate(zip(repr(w), repr(g))) if x != y), 0)
                    wrong.append(f"{name}: rift {label}: from character {at}: none {repr(w)[max(0, at - 60):at + 120]} | set {repr(g)[max(0, at - 60):at + 120]}")
            for k, (w, g) in enumerate(zip(want[1], after)):
                if w != g:
                    wrong.append(f"{name}: the root's files or index after sequence {k + 1} ({' then '.join(s[0] for s in steps[k])})")
            if not untouched:
                wrong.append(f"{name}: the other repository changed")
        assert not wrong, f"{len(wrong)} differ from the run with none set:\n    " + "\n    ".join(wrong[:14])
        # The run with none set saw the root: its answers are the root's.
        answer = lambda args: json.loads(want[0][reads.index(args)][1])
        c = answer(["scan", "--root", "<R>", "--source", "show", "--rev", "HEAD~1"])["roots"][0]["commit"]
        assert c["subject"] == "two, as replaced" and c["parent"], c
        e = answer(["scan", "--root", "<R>", "--source", "show", "--rev", other_head])["roots"][0]["error"]
        assert e["code"] == "no_commit", "the other's commit isn't the root's"
        files = {f["path"] for f in answer(["scan", "--root", "<R>"])["roots"][0]["files"]}
        assert files == {"f.txt", "g.txt", "u.txt", "sub/s.txt"}, files
        # git -c config stays the person's: an excludes file given through
        # GIT_CONFIG_PARAMETERS or GIT_CONFIG_COUNT counts, as in a config file.
        r, _ = copies("config")
        git(r, "config", "core.excludesFile", excludes)
        in_config = subprocess.run([BIN, "scan", "--root", r], env=ENV, capture_output=True, text=True).stdout
        git(r, "config", "--unset", "core.excludesFile")
        assert "u.txt" not in in_config and "f.txt" in in_config, in_config
        for env in ({**ENV, "GIT_CONFIG_PARAMETERS": f"'core.excludesFile'='{excludes}'"},
                    {**ENV, "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "core.excludesFile", "GIT_CONFIG_VALUE_0": excludes}):
            assert subprocess.run([BIN, "scan", "--root", r], env=env, capture_output=True, text=True).stdout == in_config, env
        print(f"    ({len(hostile)} sets of variables, {len(labels)} answers and {len(steps)} states each, against the run with none)")

    ok("git's variables that choose a repository, a work tree, an index or objects (GIT_DIR, GIT_WORK_TREE, GIT_INDEX_FILE, GIT_OBJECT_DIRECTORY and the rest a hook can have), each pointing at another repository: every command still acts on the root it was given, and the other repository is left as it was; git -c config still counts", check_git_environment)

finally:
    shutil.rmtree(TMP2, ignore_errors=True)


# ---- Part three: older gits ---------------------------------------------------------
# rift works with git 2.17 and newer (OLDEST: run.rs's line), and answers on
# each of them exactly as on the newest: where an older git lacks an option rift
# uses, rift gets the same answer without it. RIFT_OLD_GITS names real older
# gits to check with (git programs, ':' between them: tests/oldgit.sh builds
# some). Without it a stand-in plays an older git on top of this one: rev-parse
# as before 2.31 (no --path-format) and 2.25 (nothing printed where there is no
# work tree), the diffs that compare the index as before 2.19 (a file added
# with -N is in it), and a commit's time in UTC as before 2.45 (+00:00) -- the
# ways the gits rift supports answer differently, each of them one option or
# one line of git's own answer.
OLDEST = (2, 17)
OLD_GITS = [os.path.abspath(g) for g in os.environ.get("RIFT_OLD_GITS", "").split(os.pathsep) if g]
TMP3 = os.path.realpath(tempfile.mkdtemp(prefix="rift-e2e3."))
try:
    HOME3 = os.path.join(TMP3, "home")
    os.makedirs(HOME3)
    # The git everything else here runs: the stand-ins pass their work to it
    # (on macOS the one behind Apple's /usr/bin/git stub, as rift runs it).
    REAL_GIT = shutil.which("git", path=ENV.get("PATH"))
    if sys.platform == "darwin" and REAL_GIT == "/usr/bin/git":
        found = subprocess.run(["xcrun", "--find", "git"], capture_output=True, text=True).stdout.strip()
        REAL_GIT = found if found and os.path.exists(found) else REAL_GIT

    def version_of(g):
        """(major, minor) and the version as G writes it."""
        said = subprocess.run([g, "--version"], capture_output=True, text=True).stdout.strip()
        m = re.match(r"git version (\d+)\.(\d+)", said)
        return (int(m.group(1)), int(m.group(2))), said.split()[2]

    def git_env(gits=None, **more):
        """rift's environment with GITS (a folder holding a git) first on
        PATH, and no config of the person's: older gits read neither
        GIT_CONFIG_GLOBAL nor GIT_CONFIG_SYSTEM (2.32), so HOME is a folder
        of its own and GIT_CONFIG_NOSYSTEM says no system config."""
        env = {**ENV, "HOME": HOME3, "XDG_CONFIG_HOME": os.path.join(HOME3, ".config"), "GIT_CONFIG_NOSYSTEM": "1", **more}
        if gits:
            env["PATH"] = gits + os.pathsep + ENV.get("PATH", "")
        return env

    def stand_in(name, script):
        """A folder with a program called git in it: SCRIPT, run by this Python."""
        d = os.path.join(TMP3, name)
        os.makedirs(d)
        with open(os.path.join(d, "git"), "w") as fh:
            fh.write(f"#!{sys.executable}\n" + script)
        os.chmod(os.path.join(d, "git"), 0o755)
        return d

    # One stand-in for every part, told by rift's environment (which rift
    # passes on to git) what to be: RIFT_TEST_REAL_GIT does the work,
    # RIFT_TEST_SAYS is the version it says (else the real git's own),
    # RIFT_TEST_LIKE what older git it answers as ("2.14": it doesn't know
    # --no-optional-locks; "2.18": rev-parse as before 2.31 and 2.25, the
    # diffs that compare the index as before 2.19, a time in UTC as before
    # 2.45), and RIFT_TEST_GIT_LOG where it writes down every call.
    STAND_IN = r"""import json, os, re, subprocess, sys
REAL = os.environ["RIFT_TEST_REAL_GIT"]
SAYS, LIKE, LOG = os.environ.get("RIFT_TEST_SAYS"), os.environ.get("RIFT_TEST_LIKE", ""), os.environ.get("RIFT_TEST_GIT_LOG")
args = sys.argv[1:]
if LOG:
    with open(LOG, "a") as fh:
        fh.write(json.dumps(args) + "\n")
# Where git's own arguments start (after -c pairs and options like --no-optional-locks).
i = 0
while i < len(args) and args[i].startswith("-") and args[i] != "--version":
    i += 2 if args[i] == "-c" else 1
if SAYS and i < len(args) and args[i] == "--version":
    print(f"git version {SAYS}")
    sys.exit(0)
if LIKE == "2.14" and "--no-optional-locks" in args[:i]:
    sys.stderr.write("Unknown option: --no-optional-locks\nusage: git [--version] [--help] [-C <path>] [-c name=value]\n")
    sys.exit(129)
pre, sub, rest = args[:i], (args[i] if i < len(args) else ""), args[i + 1:]

def real(more):
    return subprocess.run([REAL, *pre, *more], capture_output=True)

if LIKE == "2.18" and sub == "rev-parse" and "--path-format=absolute" in rest:
    # Before 2.31 an option rev-parse doesn't know comes back as a line; before
    # 2.25 --show-toplevel prints nothing where there is no work tree.
    setup = real(["rev-parse", "--git-dir"])
    if setup.returncode != 0:
        sys.stderr.buffer.write(setup.stderr)
        sys.exit(setup.returncode)
    out = b""
    for a in rest:
        if a == "--path-format=absolute":
            out += a.encode() + b"\n"
            continue
        r = real(["rev-parse", a])
        if r.returncode != 0 and b"must be run in a work tree" in r.stderr:
            continue
        if r.returncode != 0:
            sys.stderr.buffer.write(r.stderr)
            sys.exit(r.returncode)
        out += r.stdout
    sys.stdout.buffer.write(out)
    sys.exit(0)
if LIKE == "2.18" and sub == "diff" and "--ita-invisible-in-index" not in rest:
    # Before 2.19 a file added with -N is in the index, as an empty one, in
    # the diffs that compare the index (not in one from a commit to the files).
    upto = rest[:rest.index("--")] if "--" in rest else rest
    tree = any(a == "HEAD" or re.fullmatch(r"[0-9a-f]{40}", a) for a in upto)
    if "--cached" in upto or not tree:
        rest = ["--ita-visible-in-index", *rest]
if LIKE == "2.18" and sub == "show" and any("%aI" in a for a in rest):
    # Before 2.45 a strict ISO time in UTC ends +00:00, not Z.
    r = real([sub, *rest])
    sys.stdout.buffer.write(re.sub(rb"(T\d\d:\d\d:\d\d)Z(?=\x00)", rb"\1+00:00", r.stdout))
    sys.stderr.buffer.write(r.stderr)
    sys.exit(r.returncode)
os.execv(REAL, [REAL, *pre, sub, *rest] if sub else [REAL, *args])
"""
    STAND_INS = stand_in("stand-in-git", STAND_IN)
    # The stand-ins: an older git rift supports, and two too old for it (one
    # that fails at --no-optional-locks, one that doesn't).
    OLDER = {"RIFT_TEST_SAYS": "2.18.0", "RIFT_TEST_LIKE": "2.18"}
    TOO_OLD = [{"RIFT_TEST_SAYS": "2.14.6", "RIFT_TEST_LIKE": "2.14"}, {"RIFT_TEST_SAYS": "2.16.2", "RIFT_TEST_LIKE": "2.18"}]

    too_old_gits = [g for g in OLD_GITS if version_of(g)[0] < OLDEST]
    older_gits = [g for g in OLD_GITS if version_of(g)[0] >= OLDEST]
    print(f"    (older gits: {', '.join(version_of(g)[1] for g in OLD_GITS) or 'none given: RIFT_OLD_GITS; the stand-ins play them'})")

    def older_repos(g, top):
        """Repositories made by the git G, with commands every git rift
        supports has: every kind of change (a file added with -N among them),
        a merge, commits in UTC, a linked worktree, a repository whose git
        dir is elsewhere (a .git file names it) and one whose .git is a link,
        a bare one, and a plain folder."""
        env = {**git_env(), "GIT_AUTHOR_DATE": "2026-01-02T03:04:05+0000", "GIT_COMMITTER_DATE": "2026-01-02T03:04:05+0000"}

        def run(cwd, *args):
            r = subprocess.run([g, *args], cwd=cwd, env=env, capture_output=True, text=True)
            if r.returncode != 0:
                raise RuntimeError(f"{g} {' '.join(args)}: {r.stderr.strip()}")
            return r.stdout

        nums = lambda first, last: "".join(f"{i}\n" for i in range(first, last + 1))
        R = {k: os.path.join(top, v) for k, v in {"main": "main", "sub": "main/sub", "wt": "wt", "sep": "sep", "sep_in": "sep/in",
                                                  "linked": "linked", "linked_in": "linked/in", "dotgit": "main/.git",
                                                  "bare": "bare.git", "plain": "plain"}.items()}
        m = R["main"]
        os.makedirs(m)
        run(m, "init", "-q")
        run(m, "symbolic-ref", "HEAD", "refs/heads/main")
        write(f"{m}/a.txt", nums(1, 20))
        write(f"{m}/sub/b.txt", "b\n")
        write(f"{m}/moved.txt", "same\ntext\nhere\n")
        write(f"{m}/gone.txt", "going\n")
        write(f"{m}/keep.txt", "keep\n")
        write(f"{m}/old-name.txt", "".join(f"line {i}\n" for i in range(1, 11)))
        write(f"{m}/x.sh", "echo x\n")
        os.chmod(f"{m}/x.sh", 0o755)
        run(m, "add", "-A")
        run(m, "commit", "-qm", "one")
        run(m, "checkout", "-q", "-b", "side")
        write(f"{m}/a.txt", nums(1, 20).replace("\n3\n", "\nthree\n"))
        write(f"{m}/side.txt", "from the side\n")
        run(m, "add", "-A")
        run(m, "commit", "-qm", "side")
        run(m, "checkout", "-q", "main")
        write(f"{m}/a.txt", nums(1, 20).replace("\n18\n", "\neighteen\n"))
        run(m, "commit", "-qam", "main")
        run(m, "merge", "-q", "--no-ff", "side", "-m", "merge side")
        # What isn't committed.
        write(f"{m}/a.txt", nums(1, 20).replace("\n3\n", "\nthree\n").replace("\n5\n", "\nfive\n").replace("\n8\n", "\neight\n").replace("\n18\n", "\neighteen\n"))
        write(f"{m}/keep.txt", "keep\nstaged\n")
        run(m, "add", "keep.txt")
        write(f"{m}/keep.txt", "keep\nstaged\nnot yet\n")
        run(m, "mv", "moved.txt", "renamed.txt")
        os.remove(f"{m}/gone.txt")
        write(f"{m}/new.txt", "new\n")
        write(f"{m}/ita.txt", "i\nj\n")
        write(f"{m}/ita.sh", "echo ita\n")
        os.chmod(f"{m}/ita.sh", 0o755)
        run(m, "add", "-N", "ita.txt", "ita.sh")
        # Moved in the work tree, the new name added with -N: a rename in the
        # status (git 2.15 and 2.16 before 2.16.3 named only the old name).
        os.rename(f"{m}/old-name.txt", f"{m}/new-name.txt")
        run(m, "add", "-N", "new-name.txt")
        write(f"{m}/sub/b.txt", "b\nmore b\n")
        # A linked worktree, with a change of its own.
        run(m, "worktree", "add", "--detach", R["wt"], "HEAD~1")
        write(f"{R['wt']}/a.txt", nums(1, 21))
        # A repository whose git dir is elsewhere, and one whose .git is a link.
        os.makedirs(os.path.join(top, "store"))
        run(top, "init", "-q", f"--separate-git-dir={os.path.join(top, 'store', 'sep.git')}", R["sep"])
        run(top, "init", "-q", "--bare", os.path.join(top, "store", "elsewhere.git"))
        run(os.path.join(top, "store", "elsewhere.git"), "config", "core.bare", "false")
        os.makedirs(R["linked"])
        os.symlink(os.path.join("..", "store", "elsewhere.git"), os.path.join(R["linked"], ".git"))
        for k in ("sep", "linked"):
            r = R[k]
            run(r, "symbolic-ref", "HEAD", "refs/heads/main")
            write(f"{r}/in/s.txt", nums(1, 4))
            run(r, "add", "-A")
            run(r, "commit", "-qm", f"{k} one")
            write(f"{r}/in/s.txt", nums(1, 4).replace("2\n", "two\n"))
        run(top, "init", "-q", "--bare", R["bare"])
        write(f"{R['plain']}/p.txt", "plain\n")
        return R

    def older_runs(top, R):
        """The reads (RIFT ARGS with <K> for R's folders) and the sequences
        of commands on copies of TOP."""
        k = lambda name: f"<{name}>"
        text = os.path.join(top, "reply.txt")
        write(text, "- a.txt:5 five\n- in/s.txt:2 two\n- renamed.txt:1 moved\n")
        m = os.path.join(top, "m.json")
        write(m, json.dumps({"rift": 1, "places": [{"file": "a.txt", "lines": [8, 8], "code": "eight", "replace_with": "EIGHT"}]}))
        p = os.path.join(top, "p.diff")
        write(p, "--- a/keep.txt\n+++ b/keep.txt\n@@ -1 +1 @@\n-keep\n+kept\n")
        reads = [["scan", "--root", k(name)] for name in ("main", "sub", "wt", "sep", "sep_in", "linked", "linked_in", "plain")]
        reads.append(["scan", *[a for name in ("main", "sub", "wt", "sep", "linked", "plain") for a in ("--root", k(name))]])
        sources = [[], ["--source", "todo"], ["--source", "staged"], ["--source", "show"], ["--source", "show", "--rev", "HEAD~1"],
                   ["--source", "show", "--rev", "HEAD^2"], ["--source", "show", "--rev", "HEAD~9"]]
        reads += [["scan", "--root", k("main"), *src] for src in sources[1:]]
        files = ["a.txt", "keep.txt", "renamed.txt", "gone.txt", "new.txt", "ita.txt", "ita.sh", "new-name.txt", "sub/b.txt", "side.txt"]
        for src in sources[:6]:
            reads += [["diff", "--root", k("main"), "--path", f, *src] for f in files]
        reads += [["diff", "--root", k("sub"), "--path", "sub/b.txt", "--no-syntax"], ["diff", "--root", k("wt"), "--path", "a.txt"],
                  ["diff", "--root", k("sep_in"), "--path", "in/s.txt"], ["diff", "--root", k("linked"), "--path", "in/s.txt", "--source", "todo"]]
        for src in sources[:5]:
            reads += [["grep", "--root", k("main"), "--find", "e", *src], ["grep", "--root", k("main"), "--find", "i", "--all", *src]]
        reads += [["show", "--root", k("sub"), "--path", "a.txt", "--lines", "4-6"], ["places", "--root", k("main"), "--root", k("sep"), "--text", text],
                  ["patch", "--root", k("main"), "--message", m], ["apply", "--root", k("main"), "--message", m, "--check"],
                  ["propose", "--root", k("main"), "--patch", p, "--from", "me"], ["apply", "--root", k("plain"), "--patch", p, "--check"]]
        steps = [
            [["stage", "--root", k("main"), "--path", "a.txt", "--lines", "-5,+5"], ["scan", "--root", k("main")],
             ["undo", "--root", k("main"), "--undo", "<UNDO>"], ["scan", "--root", k("main"), "--source", "staged"]],
            [["stage", "--root", k("main"), "--path", "ita.txt", "--lines", "+1"], ["diff", "--root", k("main"), "--path", "ita.txt", "--source", "staged"],
             ["scan", "--root", k("main"), "--source", "todo"], ["undo", "--root", k("main"), "--undo", "<UNDO>"]],
            [["discard", "--root", k("main"), "--path", "ita.sh"], ["scan", "--root", k("main")], ["undo", "--root", k("main"), "--undo", "<UNDO>"],
             ["scan", "--root", k("main")]],
            [["discard", "--root", k("main"), "--path", "a.txt", "--lines", "-8,+8"], ["diff", "--root", k("main"), "--path", "a.txt"],
             ["undo", "--root", k("main"), "--undo", "<UNDO>"]],
            [["stage", "--root", k("main"), "--path", "renamed.txt", "--unstage"], ["scan", "--root", k("main")],
             ["stage", "--root", k("main"), "--path", "keep.txt", "--lines", "+2", "--unstage"], ["scan", "--root", k("main"), "--source", "todo"],
             ["undo", "--root", k("main"), "--undo", "<UNDO>"]],
            [["stage", "--root", k("main"), "--path", "gone.txt", "--path", "new.txt", "--path", "keep.txt", "--path", "ita.sh"],
             ["scan", "--root", k("main"), "--source", "staged"], ["undo", "--root", k("main"), "--undo", "<UNDO>"]],
            [["apply", "--root", k("main"), "--message", m], ["scan", "--root", k("main")], ["apply", "--root", k("main"), "--patch", "<UNDO>", "--reverse"]],
            [["stage", "--root", k("main"), "--path", "new-name.txt"], ["scan", "--root", k("main"), "--source", "staged"],
             ["undo", "--root", k("main"), "--undo", "<UNDO>"], ["stage", "--root", k("main"), "--path", "new-name.txt", "--lines", "+2"],
             ["diff", "--root", k("main"), "--path", "new-name.txt", "--source", "staged"]],
            [["stage", "--root", k("linked_in"), "--path", "in/s.txt", "--lines", "-2,+2"], ["scan", "--root", k("linked"), "--source", "staged"],
             ["discard", "--root", k("linked"), "--path", "in/s.txt"], ["undo", "--root", k("linked"), "--undo", "<UNDO>"]],
        ]
        return reads, steps

    def tree_of(d):
        out = {}
        for base, dirs, names in os.walk(d):
            dirs[:] = [x for x in dirs if x != ".git"]
            for n in names:
                path = os.path.join(base, n)
                out[os.path.relpath(path, d)] = os.readlink(path) if os.path.islink(path) else open(path, "rb").read()
        return out

    def older_state(top, R):
        """main's and linked's files and index entries, as this git reads them."""
        return {name: (tree_of(R[name]), subprocess.run(["git", "ls-files", "-s", "-z"], cwd=R[name], env=ENV, capture_output=True).stdout)
                for name in ("main", "linked")}

    def answers_with(env, top, R, reads, steps, label):
        """Every read, then each sequence on a fresh copy of TOP: the
        answers (TOP's spellings and undo files written plainly) and the
        states after."""
        def plainly(text, t):
            for spelled in sorted({t, os.path.realpath(t)}, key=len, reverse=True):
                text = text.replace(spelled, "<TOP>")
            return re.sub(r"[^\"]*/rift-undo(-\d+)?/[A-Za-z0-9._-]+", "<UNDO>", text)

        def one(args, t, rr, undo=None):
            args = [(undo or "/no/undo/came") if a == "<UNDO>" else a for a in args]
            for name, path in rr.items():
                args = [a.replace(f"<{name}>", path) for a in args]
            res = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
            return res.returncode, res.stdout

        got = [(code, plainly(out, top)) for code, out in (one(a, top, R) for a in reads)]
        after = []
        for n, seq in enumerate(steps):
            t = os.path.join(TMP3, "copies", f"{label}-{n}")
            shutil.copytree(top, t, symlinks=True)
            rr = {name: path.replace(top, t, 1) for name, path in R.items()}
            undo = None
            for a in seq:
                code, out = one(a, t, rr, undo)
                got.append((code, plainly(out, t)))
                try:
                    undo = json.loads(out).get("undo") or undo
                except (json.JSONDecodeError, AttributeError):
                    pass
            after.append(older_state(t, rr))
            shutil.rmtree(t)
        return got, after

    def check_too_old():
        """A git older than OLDEST is refused, once per run, saying both
        versions: every command that runs git answers old_git, nothing is
        written, and what needs no git still answers."""
        log = os.path.join(TMP3, "too-old.log")
        r = os.path.join(TMP3, "too-old", "repo")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/a.txt", "one\ntwo\n")
        write(f"{r}/sub/b.txt", "b\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "one")
        write(f"{r}/a.txt", "one\nTWO\n")
        write(f"{r}/sub/b.txt", "b\nmore\n")
        git(r, "add", "sub/b.txt")
        write(f"{r}/new.txt", "new\n")
        m = os.path.join(TMP3, "too-old", "m.json")
        write(m, json.dumps({"rift": 1, "places": [{"file": "a.txt", "lines": [1, 1], "code": "one", "replace_with": "ONE"}]}))
        text = os.path.join(TMP3, "too-old", "reply.txt")
        write(text, "a.txt:1\n")
        # A folder that isn't in a repository, with a file the message changes.
        plain = os.path.join(TMP3, "too-old", "plain")
        write(f"{plain}/a.txt", "one\n")
        undo = rift("stage", "--root", r, "--path", "new.txt")["undo"]
        git(r, "reset", "-q", "--", "new.txt")
        before = (tree_of(r), git(r, "ls-files", "-s"), open(f"{r}/.git/index", "rb").read())
        cmds = [["scan", "--root", r, "--root", f"{r}/sub", "--root", os.path.join(TMP3, "nope")], ["scan", "--root", r, "--source", "show"],
                ["diff", "--root", r, "--path", "a.txt"], ["stage", "--root", r, "--path", "a.txt"], ["stage", "--root", r, "--path", "a.txt", "--lines", "+2"],
                ["stage", "--root", r, "--path", "sub/b.txt", "--unstage"], ["discard", "--root", r, "--path", "a.txt"],
                ["discard", "--root", r, "--path", "a.txt", "--lines", "-2,+2"], ["discard", "--root", r, "--path", "new.txt"], ["undo", "--root", r, "--undo", undo],
                ["patch", "--root", r, "--message", m], ["apply", "--root", r, "--message", m], ["apply", "--root", r, "--message", m, "--check"],
                ["propose", "--root", r, "--message", m, "--from", "me"], ["show", "--root", r, "--path", "a.txt"], ["places", "--root", r, "--text", text],
                ["grep", "--root", r, "--find", "TWO"], ["apply", "--root", plain, "--message", m], ["apply", "--root", plain, "--message", m, "--check"]]
        # What git isn't asked about at all: a file in a folder that isn't in
        # a repository. A git that fails where the repository is (before
        # 2.15, at --no-optional-locks) is refused there too.
        plain_reads = [["show", "--root", plain, "--path", "a.txt"], ["places", "--root", plain, "--text", text]]
        sets = [(STAND_INS, like["RIFT_TEST_SAYS"], like) for like in TOO_OLD] + [(os.path.dirname(g), version_of(g)[1], None) for g in too_old_gits]
        for gits, said, like in sets:
            logged = like is not None
            open(log, "w").close()
            env = git_env(gits, RIFT_TEST_GIT_LOG=log, RIFT_TEST_REAL_GIT=REAL_GIT, **(like or {}))
            for args in cmds:
                res = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
                out = json.loads(res.stdout)
                assert res.returncode == 1 and out.get("kind") == "error" and out.get("code") == "old_git", (said, args, out)
                assert out["message"] == f"rift needs git {OLDEST[0]}.{OLDEST[1]} or newer; this machine has git {said}", out
                assert f"is git {said}" in out["help"] and "/git is" in out["help"], out
            assert (tree_of(r), git(r, "ls-files", "-s"), open(f"{r}/.git/index", "rb").read()) == before, f"git {said} changed the repository"
            assert open(f"{plain}/a.txt").read() == "one\n", f"git {said} changed the plain folder"
            fails_at_locks = (like or {}).get("RIFT_TEST_LIKE") == "2.14" or (like is None and version_of(os.path.join(gits, "git"))[0] < (2, 15))
            for args in plain_reads:
                res = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
                out = json.loads(res.stdout)
                assert out.get("code") == "old_git" if fails_at_locks else out.get("kind") in ("show", "places"), (said, args, out)
            if logged:
                calls = [json.loads(line) for line in open(log)]
                asked = [c for c in calls if "--version" in c]
                runs = len(cmds) + (len(plain_reads) if fails_at_locks else 0)
                assert len(asked) == runs, f"{len(asked)} version checks in {runs} runs"
                writes = [c for c in calls if "--no-optional-locks" not in c and "--version" not in c]
                assert not writes, f"ran git that writes: {writes[:3]}"
            # What needs no git still answers (--help: its text, then its JSON).
            for args in (["version"], ["check", "--message", m], ["--help"]):
                res = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
                last = json.loads(res.stdout.strip().splitlines()[-1])
                assert res.returncode == 0 and last["kind"] in ("version", "check", "help"), (args, res.stdout[-200:])
        print(f"    (refused: {', '.join(s for _, s, _ in sets)})")

    ok(f"a git older than {OLDEST[0]}.{OLDEST[1]} is refused, its version asked once per run: every command that reads a repository or writes answers old_git with both versions and the git's path, before anything is written; a file in a plain folder is still shown (unless git fails before it can tell); check, version and --help still answer", check_too_old)

    def check_version_asked_only_when_needed():
        """A git that shows it knows rev-parse --path-format (2.31 and newer)
        is never asked its version: asking costs a process. An older one is
        asked once per run. A folder that isn't in a repository asks nothing,
        but before git writes."""
        log = os.path.join(TMP3, "asked.log")
        r = os.path.join(TMP3, "asked", "repo")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/a.txt", "one\ntwo\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "one")
        write(f"{r}/a.txt", "one\nTWO\n")
        write(f"{r}/new.txt", "new\n")
        plain = os.path.join(TMP3, "asked", "plain")
        write(f"{plain}/a.txt", "one\n")
        m = os.path.join(TMP3, "asked", "m.json")
        write(m, json.dumps({"rift": 1, "places": [{"file": "a.txt", "lines": [1, 1], "code": "one", "replace_with": "ONE"}]}))
        text = os.path.join(TMP3, "asked", "reply.txt")
        write(text, "a.txt:1\n")
        repo_runs = [["scan", "--root", r, "--root", plain], ["scan", "--root", r, "--source", "staged"], ["diff", "--root", r, "--path", "a.txt"],
                     ["grep", "--root", r, "--find", "TWO"], ["show", "--root", r, "--path", "a.txt"], ["places", "--root", r, "--text", text],
                     ["patch", "--root", r, "--message", m], ["stage", "--root", r, "--path", "a.txt", "--lines", "-2,+2"],
                     ["stage", "--root", r, "--path", "a.txt", "--unstage"], ["discard", "--root", r, "--path", "new.txt"]]
        plain_runs = [["show", "--root", plain, "--path", "a.txt"], ["places", "--root", plain, "--text", text], ["scan", "--root", plain]]
        plain_writes = [["apply", "--root", plain, "--message", m, "--check"]]
        # (name, the git doing the work, what the stand-in plays, version checks a repository's run makes)
        sets = [("this git", REAL_GIT, {}, 0), ("the stand-in for 2.18", REAL_GIT, OLDER, 1)]
        sets += [(f"git {version_of(g)[1]}", g, {}, 0 if version_of(g)[0] >= (2, 31) else 1) for g in older_gits]
        for name, real, like, per_run in sets:
            env = git_env(STAND_INS, RIFT_TEST_GIT_LOG=log, RIFT_TEST_REAL_GIT=real, **like)
            for runs, want in ((repo_runs, per_run), (plain_runs, 0), (plain_writes, 1)):
                for args in runs:
                    open(log, "w").close()
                    res = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
                    assert res.returncode == 0, (name, args, res.stdout[:300])
                    asked = sum(1 for line in open(log) if "--version" in json.loads(line))
                    assert asked == want, f"{name}: rift {' '.join(args)} asked git its version {asked} times, not {want}"
            git(r, "checkout", "-q", "--", "a.txt")
            write(f"{r}/a.txt", "one\nTWO\n")
            write(f"{r}/new.txt", "new\n")
        print(f"    ({len(sets)} gits: {', '.join(n for n, *_ in sets)})")

    ok("a git that knows rev-parse --path-format (2.31 and newer) is never asked its version, an older one once per run; a folder that isn't in a repository asks nothing but before git writes there", check_version_asked_only_when_needed)

    def check_older_gits_alike():
        """On every older git rift supports (and the stand-in for one), every
        answer and every change is the one this git gives, byte for byte, on
        repositories that git made: where each repository is and its name
        (from a folder inside it, a linked worktree, a git dir elsewhere, a
        .git that is a link), a file added with -N, a merge, a commit's time
        in UTC, a .git folder as the root. A bare repository is refused by
        both, in each git's own words."""
        sets = [("stand-in", STAND_INS, REAL_GIT)] + [(f"git-{version_of(g)[1]}", os.path.dirname(g), g) for g in older_gits]

        def compare(item):
            label, gits, maker = item
            top = os.path.join(TMP3, label)
            os.makedirs(top)
            R = older_repos(maker, top)
            reads, steps = older_runs(top, R)
            env = git_env(gits, RIFT_TEST_REAL_GIT=REAL_GIT, **(OLDER if label == "stand-in" else {}))
            this = answers_with(git_env(), top, R, reads, steps, f"{label}-this")
            older = answers_with(env, top, R, reads, steps, f"{label}-older")
            # A .git folder and a bare repository have no work tree: refused
            # by both, in each git's own words (2.38 to 2.43 call a .git
            # folder a bare repository); a git before 2.25, which says nothing
            # there, in 2.25's (rift's own fallback).
            p = os.path.join(top, "p.diff")
            refusals = []
            for e in (git_env(), env):
                for args in (["scan", "--root", R["dotgit"]], ["scan", "--root", R["bare"]], ["show", "--root", R["dotgit"], "--path", "a.txt"],
                             ["apply", "--root", R["dotgit"], "--patch", p, "--check"], ["places", "--root", R["dotgit"], "--text", p]):
                    res = subprocess.run([BIN, *args], env=e, capture_output=True, text=True)
                    out = json.loads(res.stdout)
                    refusals.append((args[0], args[2] == R["bare"], out["roots"][0]["error"] if args[0] == "scan" else out))
            return label, reads, steps, this, older, refusals

        with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 2)) as pool:
            results = list(pool.map(compare, sets))
        wrong, count = [], 0
        for label, reads, steps, this, older, refusals in results:
            labels = [" ".join(a) for a in reads] + [" ".join(a) for seq in steps for a in seq]
            for what, w, g in zip(labels, this[0], older[0]):
                count += 1
                if w != g:
                    at = next((i for i, (x, y) in enumerate(zip(repr(w), repr(g))) if x != y), 0)
                    wrong.append(f"{label}: rift {what}: from character {at}: this git {repr(w)[max(0, at - 60):at + 100]} | older {repr(g)[max(0, at - 60):at + 100]}")
            for n, (w, g) in enumerate(zip(this[1], older[1])):
                if w != g:
                    wrong.append(f"{label}: the files or the index after sequence {n + 1} ({' then '.join(s[0] for s in steps[n])})")
            before_225 = label == "stand-in" or version_of(next(g for g in older_gits if label == f"git-{version_of(g)[1]}"))[0] < (2, 25)
            for n, (cmd, is_bare, e) in enumerate(refusals):
                assert e.get("code") == "git_failed" and ("must be run in a work tree" in e["message"] or "cannot use bare repository" in e["message"]), (label, cmd, e)
                if n >= len(refusals) // 2 and before_225 and not is_bare:
                    assert e["message"] == "git rev-parse: fatal: this operation must be run in a work tree", (label, cmd, e)
            # What the answers say is right, not only alike: each repository
            # by its own name, the -N files not reviewed, the move a rename,
            # the commit's time in UTC, the .git folder refused.
            scan = json.loads(this[0][reads.index(["scan", *[a for n in ("main", "sub", "wt", "sep", "linked", "plain") for a in ("--root", f"<{n}>")]])][1])
            names = [(r["repo"] or {}).get("name") for r in scan["roots"]]
            # (The linked one's name is its git dir's, where its .git leads.)
            assert names == ["main", "main", "main", "sep", "elsewhere", None], (label, names)
            staged = json.loads(this[0][reads.index(["scan", "--root", "<main>", "--source", "staged"])][1])["roots"][0]["files"]
            assert sorted(f["path"] for f in staged) == ["keep.txt", "renamed.txt"], (label, staged)
            listed = json.loads(this[0][reads.index(["scan", "--root", "<main>"])][1])["roots"][0]["files"]
            moved = [(f["path"], f["status"], f["old_path"], f["staged"]) for f in listed if f["path"].endswith("-name.txt")]
            assert moved == [("new-name.txt", "R", "old-name.txt", False)], (label, moved)
            when = json.loads(this[0][reads.index(["scan", "--root", "<main>", "--source", "show"])][1])["roots"][0]["commit"]["when"]
            assert when == "2026-01-02T03:04:05Z", (label, when)
        assert not wrong, f"{len(wrong)} differ:\n    " + "\n    ".join(wrong[:12])
        print(f"    ({len(results)} gits: {', '.join(r[0] for r in results)}; {count // len(results)} answers and {len(results[0][2])} sequences each, against this git's)")

    ok("on every older git rift supports, and a stand-in for one, every answer and every change is this git's own, byte for byte: each repository's name and top from a folder in it, a linked worktree, a git dir elsewhere and a .git that is a link; a file added with -N never reviewed; a merge; a commit's time in UTC; a .git folder refused", check_older_gits_alike)

    def check_older_gits_run_nothing_else():
        """With a real older git: rift's reads start no program of git's (git
        2.16 to 2.35 take core.fsmonitor as a hook's path, and would run one
        called false on every read), and a GIT_INTERNAL_SUPER_PREFIX left in
        rift's environment (which git before 2.40 lists as a repository's own,
        and refuses most commands with) changes nothing."""
        if not older_gits:
            print("    (no older git given: RIFT_OLD_GITS; nothing a stand-in can show)")
            return
        r = os.path.join(TMP3, "quiet")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/a.txt", "one\ntwo\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "one")
        write(f"{r}/a.txt", "one\nTWO\n")
        write(f"{r}/b.txt", "b\n")
        hooked = 0
        for g in older_gits:
            (major_minor, said) = version_of(g)
            trace = os.path.join(TMP3, f"trace-{said}.log")
            env = git_env(os.path.dirname(g), GIT_TRACE=trace)
            # This git itself would run a hook named false.
            if (2, 16) <= major_minor < (2, 36):
                subprocess.run([g, "-c", "core.fsmonitor=false", "status"], cwd=r, env=env, capture_output=True)
                assert re.search(r"run_command:.*\bfalse\b", open(trace).read()), f"git {said} runs no hook named false?"
                hooked += 1
            open(trace, "w").close()
            for args in (["scan", "--root", r], ["diff", "--root", r, "--path", "a.txt"], ["grep", "--root", r, "--find", "TWO"],
                         ["scan", "--root", r, "--source", "todo"]):
                res = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
                assert res.returncode == 0, (said, args, res.stdout[:300])
            started = [line for line in open(trace) if "run_command" in line]
            assert not started, f"git {said}: {started[:2]}"
            # GIT_INTERNAL_SUPER_PREFIX: the same answers as without it.
            plain = git_env(os.path.dirname(g))
            for args in (["scan", "--root", r], ["diff", "--root", r, "--path", "a.txt"], ["show", "--root", r, "--path", "a.txt"]):
                want = subprocess.run([BIN, *args], env=plain, capture_output=True, text=True)
                got = subprocess.run([BIN, *args], env={**plain, "GIT_INTERNAL_SUPER_PREFIX": "sub/"}, capture_output=True, text=True)
                assert (got.returncode, got.stdout) == (want.returncode, want.stdout) and want.returncode == 0, (said, args, got.stdout[:300])
        print(f"    ({len(older_gits)} gits, {hooked} of them with core.fsmonitor as a hook's path)")

    ok("with a real older git: reads start no program of git's (core.fsmonitor is a hook's path in git 2.16 to 2.35), and a GIT_INTERNAL_SUPER_PREFIX in rift's environment (gits before 2.40 refuse most commands with one) changes nothing", check_older_gits_run_nothing_else)

finally:
    shutil.rmtree(TMP3, ignore_errors=True)

if failed:
    print(f"\n{len(failed)} of {checks} checks failed:")
    for f in failed:
        print(f"   {f}")
    sys.exit(1)
print(f"all {checks} end-to-end checks passed")
