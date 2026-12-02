#!/usr/bin/env python3
"""End to end: the real rift binary on real repositories in a temp folder.

Nothing is stubbed. It makes repositories with git, changes files, runs rift
and checks the JSON against what git itself says. It writes only inside its
own temp folder and removes it at the end.

    cargo build && python3 tests/e2e.py
    RIFT_BIN=target/release/rift python3 tests/e2e.py
"""
import json
import os
import pty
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
        assert root["source"] == {"kind": "worktree", "rev": None}, root["source"]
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
        root = one_root("--root", repo, "--source", "commit", "--rev", "HEAD")
        assert root["source"] == {"kind": "commit", "rev": "HEAD"}, root["source"]
        assert root["commit"]["subject"] == "first" and root["commit"]["id"] == first
        assert root["commit"]["author"] == "Test" and root["commit"]["when"]
        files = by_path(root)
        assert files["src/main.rs"]["status"] == "A", files["src/main.rs"]
        assert files["src/main.rs"]["add"] == 4 and files["src/main.rs"]["del"] == 0
        assert "fresh.txt" not in files, "the commit's own change, not the working tree's"
        d = rift("diff", "--root", repo, "--path", "src/main.rs", "--source", "commit", "--rev", first)
        assert [l[0] for l in lines_of(d)] == ["+"] * 4, lines_of(d)
        assert lines_of(d)[1] == ("+", None, 2, "    let x = 1;"), "the file as that commit made it"

    ok("a commit: what it changed, and the diff of one file in it (the first commit too)", check_commit)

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
            (("diff", "--root", repo, "--path", "src/main.rs", "--source", "commit", "--rev", "nosuchrev"), "no_such_file"),
            (("scan", "--root", f"{repo}/keep.txt"), None),
        ]:
            out = rift(*args, code=1) if code else rift(*args)
            if code:
                assert out["kind"] == "error" and out["code"] == code, (args, out)
                assert out["message"] and not out["message"].endswith("."), out
            else:
                assert out["roots"][0]["error"]["code"] == "no_folder", out

    ok("every refusal comes back with a code the panel can act on", check_errors)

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

    code_msg = {"rift": 1, "kind": "code", "places": [
        {"file": "a.txt", "lines": [2, 2], "code": "two", "replace_with": "TWO\nand a half", "note": "why not"}]}

    def check_check():
        out = rift("check", "--message", msg(code_msg))
        assert out["kind"] == "check" and out["message"] == "code", out
        assert out["places"][0]["answered"] is True
        assert out["places"][0]["lines"] == [2, 2]
        # And the same message without an answer is still a good message.
        bare = {"rift": 1, "kind": "code", "places": [{"file": "a.txt", "lines": [1, 1], "code": "one",
                                                       "replace_with": None, "note": None}]}
        assert rift("check", "--message", msg(bare, "bare.json"))["places"][0]["answered"] is False
        # What isn't one says why, with a code the panel can act on.
        for text, want in [("nope", "isn't JSON"), ('{"kind":"code"}', 'no "rift"'),
                           ('{"rift":1,"kind":"code","places":[{"file":"/etc/passwd","lines":[1,1]}]}', "outside the folder")]:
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
        assert out["patch"].startswith("--- a/a.txt\n+++ b/a.txt\n@@ -2,1 +2,2 @@\n"), out["patch"]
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
        out = rift("apply", "--root", repo, "--patch", path, "--only", "nothing.txt", code=1)
        assert "nothing for nothing.txt" in out["message"], out

    ok("a patch across files: all of it or none, and --only leaves the rest alone", check_many_files)

    def check_propose():
        patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-one\n+ONE\n"
        path = os.path.join(TMP2, "one.diff")
        write(path, patch)
        out = rift("propose", "--root", repo, "--patch", path, "--from", "Kiro", "--note", "shout it")
        assert out["rift"] == 1 and out["kind"] == "change", out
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
            {"rift": 1, "kind": "code", "places": [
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
        review = {"rift": 1, "kind": "code", "places": [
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
        mixed = {"rift": 1, "kind": "code", "places": [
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
        m = {"rift": 1, "kind": "code", "places": [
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

    def check_seen():
        # A repository of its own, so the record starts empty.
        r = os.path.join(TMP2, "seen")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/a.txt", "".join(f"a{i}\n" for i in range(1, 21)))
        write(f"{r}/b.txt", "b\n")
        write(f"{r}/c.txt", "c\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        paths = lambda root: [(f["path"], f["status"], f["add"], f["del"]) for f in root["files"]]
        status = lambda: git(r, "status", "--porcelain=v1", "-uall")
        # Nothing reviewed yet: since you last looked is since the last commit.
        lines = [f"a{i}\n" for i in range(1, 21)]
        lines[0] = "A1\n"
        write(f"{r}/a.txt", "".join(lines))
        write(f"{r}/new.txt", "fresh\n")
        seen = one_root("--root", r, "--source", "seen")
        assert seen["seen"] is None and seen["source"]["kind"] == "seen", seen
        assert paths(seen) == [("a.txt", "M", 1, 1), ("new.txt", "A", 1, 0)], paths(seen)
        assert paths(seen) == paths(one_root("--root", r)), "the same as since the last commit"
        before = status()
        # You review everything: nothing is left since you looked, while
        # since the last commit still has it all.
        out = rift("seen", "--root", r)
        assert out["before"] is None and len(out["seen"]) == 40, out
        assert one_root("--root", r, "--source", "seen")["files"] == []
        assert [p[0] for p in paths(one_root("--root", r))] == ["a.txt", "new.txt"]
        # Git itself is untouched: the same status, nothing staged, no commit.
        assert status() == before, (status(), before)
        assert git(r, "diff", "--cached", "--name-only") == ""
        assert git(r, "log", "--all", "--oneline").count("\n") == 1, "git log --all doesn't list the record"
        # The agent changes another line of a.txt: only that change is new.
        lines[14] = "A15\n"
        write(f"{r}/a.txt", "".join(lines))
        seen = one_root("--root", r, "--source", "seen")
        assert paths(seen) == [("a.txt", "M", 1, 1)], paths(seen)
        d = rift("diff", "--root", r, "--path", "a.txt", "--source", "seen")
        changed = [(l["kind"], l["old"], l["new"], l["text"]) for h in d["hunks"] for l in h["lines"] if l["kind"] != " "]
        assert changed == [("-", 15, None, "a15"), ("+", None, 15, "A15")], changed
        assert len(d["hunks"]) == 1, "line 1's change, already seen, isn't in it"
        assert any(p["class"] for l in d["hunks"][0]["lines"] for p in l["parts"]) is False, "plain text has no colours"
        # Staged or new to git is git's own status, whatever is compared, so
        # the panel can leave a staged file to git here too.
        write(f"{r}/fresh.txt", "new\n")
        git(r, "add", "a.txt")
        got = {f["path"]: f for f in one_root("--root", r, "--source", "seen")["files"]}
        assert got["a.txt"]["staged"] is True and got["a.txt"]["untracked"] is False, got["a.txt"]
        assert got["fresh.txt"]["untracked"] is True and got["fresh.txt"]["staged"] is False, got["fresh.txt"]
        git(r, "reset", "-q", "a.txt")
        os.remove(f"{r}/fresh.txt")
        assert one_root("--root", r, "--source", "seen")["files"][0]["staged"] is False
        # One file at a time: b.txt reviewed, c.txt still to look at.
        write(f"{r}/b.txt", "B\n")
        write(f"{r}/c.txt", "C\n")
        out = rift("seen", "--root", r, "--path", "b.txt")
        assert out["paths"] == ["b.txt"] and out["before"], out
        assert [p[0] for p in paths(one_root("--root", r, "--source", "seen"))] == ["a.txt", "c.txt"]
        # Put back: the record as it was before, so b.txt is there again.
        rift("seen", "--root", r, "--set", out["before"])
        assert [p[0] for p in paths(one_root("--root", r, "--source", "seen"))] == ["a.txt", "b.txt", "c.txt"]
        # A deleted file and a renamed one since you looked; reviewing the
        # rename by both its names.
        os.remove(f"{r}/new.txt")
        os.rename(f"{r}/c.txt", f"{r}/c2.txt")
        seen = one_root("--root", r, "--source", "seen")
        got = {p[0]: p[1] for p in paths(seen)}
        assert got.get("new.txt") == "D", got
        assert got.get("c2.txt") == "A", got   # c.txt was C\n and reviewed as c\n, so git doesn't pair them
        rift("seen", "--root", r, "--path", "c2.txt", "--path", "c.txt", "--path", "new.txt")
        got = {p[0] for p in paths(one_root("--root", r, "--source", "seen"))}
        assert got == {"a.txt", "b.txt"}, got
        # A name that is nowhere (not on disk, not reviewed) is left out, not an error.
        rift("seen", "--root", r, "--path", "never.txt")
        # A new file too big to copy into git's objects isn't compared.
        with open(f"{r}/huge.bin", "wb") as fh:
            fh.write(b"x" * (9 << 20))
        assert "huge.bin" not in {p[0] for p in paths(one_root("--root", r, "--source", "seen"))}
        assert "huge.bin" in {p[0] for p in paths(one_root("--root", r))}, "since the last commit still lists it"
        os.remove(f"{r}/huge.bin")
        # A file moved since you looked (its text mostly the same) is a rename.
        os.rename(f"{r}/a.txt", f"{r}/a2.txt")
        got = {p[0]: p[1] for p in paths(one_root("--root", r, "--source", "seen"))}
        assert got.get("a2.txt") == "R" and "a.txt" not in got, got
        os.rename(f"{r}/a2.txt", f"{r}/a.txt")
        # Each review is a round, kept in the record's own history: the last
        # first, with what it was.
        rounds = rift("seen", "--root", r, "--list")["rounds"]
        whats = [x["what"] for x in rounds]
        # (Reviewing never.txt changed nothing, so it isn't a round.)
        assert whats[:3] == ["reviewed 3 paths", "put back", "reviewed b.txt"], whats
        assert whats[-1] == "reviewed everything" and [x["back"] for x in rounds] == list(range(len(rounds))), rounds
        assert one_root("--root", r, "--source", "seen")["rounds"] == len(rounds)
        # Compared with the first round: a.txt changed after it (line 15).
        first_round = one_root("--root", r, "--source", "seen", "--back", str(len(rounds) - 1))
        assert "a.txt" in {p[0] for p in paths(first_round)}, paths(first_round)
        # Further back than there were rounds is the first round, for that
        # folder (another may have more), and says how far back it went.
        far = one_root("--root", r, "--source", "seen", "--back", "99")
        assert far["error"] is None and far["back"] == len(rounds) - 1, far
        assert paths(far) == paths(first_round), (paths(far), paths(first_round))
        assert first_round["back"] == len(rounds) - 1 and one_root("--root", r, "--source", "seen")["back"] == 0
        assert one_root("--root", r)["back"] is None
        assert rift("diff", "--root", r, "--path", "a.txt", "--source", "seen", "--back", "99") == \
            rift("diff", "--root", r, "--path", "a.txt", "--source", "seen", "--back", str(len(rounds) - 1))
        # Forget it all: since you last looked is since the last commit again.
        rift("seen", "--root", r, "--clear")
        assert one_root("--root", r, "--source", "seen")["seen"] is None
        assert rift("seen", "--root", r, "--list")["rounds"] == [], "and its rounds with it"
        assert paths(one_root("--root", r, "--source", "seen")) == paths(one_root("--root", r))
        # What isn't allowed is said.
        assert rift("seen", "--root", r, "--set", "nope", code=1)["code"] == "bad_args"
        assert rift("seen", "--root", r, "--path", "../x", code=1)["code"] == "bad_args"
        plain = os.path.join(TMP2, "plain3")
        os.makedirs(plain, exist_ok=True)
        assert rift("seen", "--root", plain, code=1)["code"] == "not_a_repo"
        assert status() != "", "and the files themselves were never touched"

    ok("since you last looked: only what changed after you said you'd reviewed it, kept in git", check_seen)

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
        # Since the last commit, which files you haven't looked at since.
        root = one_root("--root", r)
        assert root["seen"] is None and root["unseen"] is None
        rift("seen", "--root", r)
        write(f"{r}/b.txt", "new since\n")
        root = one_root("--root", r)
        assert root["unseen"] == ["b.txt"], root["unseen"]

    ok("throwing a change away and getting it back: a changed file, a new one, an empty one, one change of two", check_discard)

    def check_why():
        # Kiro's session logs, as a test folder of its own: never the real ones.
        r = os.path.join(TMP2, "why")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/app.ts", "let x = 1;\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/app.ts", "let x = 2;\nlet y = 3;\n")
        sess = os.path.join(TMP2, "sessions", "abcd", "sess_1")
        os.makedirs(sess)
        write(f"{sess}/session.json", json.dumps({"title": "count better"}))
        path = os.path.realpath(f"{r}/app.ts")
        log = [
            {"timestamp": "2026-12-01T09:00:00Z", "payload": {"type": "user", "content": "make x two and add y"}},
            {"timestamp": "2026-12-01T09:00:03Z", "payload": {"type": "tool_call", "toolName": "fs_write", "status": "approved",
             "turnId": "t1", "filePath": path, "args": {"path": path, "text": "let x = 2;\nlet y = 3;\n"}}},
            {"timestamp": "2026-12-01T09:00:04Z", "payload": {"type": "assistant", "operationType": "Say", "turnId": "t1",
             "content": "Done: x is 2, and y is new."}},
        ]
        write(f"{sess}/messages.jsonl", "".join(json.dumps(l) + "\n" for l in log))
        sessions = os.path.join(TMP2, "sessions")
        out = rift("why", "--root", r, "--path", "app.ts", "--line", "let y = 3;", "--sessions", sessions)
        assert out["found"] is True and out["prompt"] == "make x two and add y", out
        assert out["said"] == "Done: x is 2, and y is new." and out["title"] == "count better" and out["tool"] == "fs_write", out
        assert rift("why", "--root", r, "--path", "app.ts", "--line", "let z = 4;", "--sessions", sessions)["found"] is False
        assert rift("why", "--root", r, "--path", "app.ts", "--line", "x", "--sessions", sessions, code=1)["code"] == "bad_args"
        assert rift("why", "--root", r, "--path", "../x", "--line", "let y = 3;", code=1)["code"] == "bad_args"
        # No logs at all: nothing found, not an error.
        assert rift("why", "--root", r, "--path", "app.ts", "--line", "let y = 3;", "--sessions", "/nonexistent")["found"] is False

    ok("why: the prompt that made Kiro write a line, from its session log", check_why)

    def check_grep():
        r = os.path.join(TMP2, "grep")
        os.makedirs(r)
        git(r, "init", "-q", "-b", "main", ".")
        write(f"{r}/app.ts", "const a = 1; // TODO old, already committed\n")
        git(r, "add", "-A")
        git(r, "commit", "-qm", "first")
        write(f"{r}/app.ts", "const a = 1; // TODO old, already committed\nconsole.log(a); // TODO take out\nconst b = 2;\n")
        write(f"{r}/new.rs", "fn main() {\n    let x = y.unwrap();\n}\n")
        out = rift("grep", "--root", r, "--find", "todo")
        got = [(p["file"], p["lines"], p["note"]) for p in out["places"]]
        assert got == [("app.ts", [2, 2], "console.log(a); // TODO take out")], got
        assert out["what"] == "TODO, FIXME and XXX" and {x["name"] for x in out["saved"]} == {"todo", "print", "panic", "skip", "lint"}
        assert [(p["file"], p["lines"]) for p in rift("grep", "--root", r, "--find", "print")["places"]] == [("app.ts", [2, 2])]
        assert [(p["file"], p["lines"]) for p in rift("grep", "--root", r, "--find", "panic")["places"]] == [("new.rs", [2, 2])], \
            "a file nobody committed yet counts too"
        assert [p["lines"] for p in rift("grep", "--root", r, "--line", "const b")["places"]] == [[3, 3]], "any text"
        e = rift("grep", "--root", r, "--find", "nope", code=1)
        assert e["code"] == "bad_args" and "todo, print, panic, skip, lint" in e["help"], e

    ok("grep: a saved search (TODO, debug prints, unwrap, skipped tests, lints off) over the lines a change adds", check_grep)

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
            {"rift": 1, "kind": "code", "places": [{"file": "../../etc/hosts", "lines": [1, 1], "code": "x",
                                                    "replace_with": "y"}]}, "out.json"), code=1)
        assert out["code"] == "bad_message" and "outside the folder" in out["message"], out

    ok("every refusal on the way in: empty, missing, a path leading out; a plain folder takes a change", check_refusals)

finally:
    shutil.rmtree(TMP2, ignore_errors=True)

if failed:
    print(f"\n{len(failed)} of {checks} checks failed:")
    for f in failed:
        print(f"   {f}")
    sys.exit(1)
print(f"all {checks} end-to-end checks passed")
