#!/usr/bin/env python3
"""How long each read command takes: the median of N runs, per repository.

    python3 tests/bench.py [--bin NAME=PATH]... [--runs 15] [--small DIR]

Three repositories: a small one (--small, read-only: the default is
~/projects/rift-try when it is there), a medium one (a clone of this
repository with a few hundred lines changed in 10 files, some staged) and a
large one (2,000 generated files, 50 of them changed), the last two made
fresh under a temp folder and removed at the end. Every binary runs the same
commands on the same repositories, so the medians can be read side by side.
Only read commands run: nothing in any repository changes.
"""
import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
ENV = {
    **os.environ,
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_CONFIG_SYSTEM": "/dev/null",
    "GIT_AUTHOR_NAME": "Bench",
    "GIT_AUTHOR_EMAIL": "bench@test",
    "GIT_COMMITTER_NAME": "Bench",
    "GIT_COMMITTER_EMAIL": "bench@test",
    "GIT_TERMINAL_PROMPT": "0",
}


def git(cwd, *args):
    r = subprocess.run(["git", *args], cwd=cwd, env=ENV, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)}: {r.stderr.strip()}")
    return r.stdout


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def medium_repo(tmp):
    """A clone of this repository, 10 files changed (a few hundred lines),
    three staged whole, one staged then changed again, one new, one gone."""
    r = os.path.join(tmp, "medium")
    git(tmp, "clone", "-q", ROOT, r)
    files = [p for p in git(r, "ls-files").split("\n") if p.endswith((".rs", ".py", ".md", ".toml"))]
    files = sorted(files)[:10]
    changed = 0
    for i, p in enumerate(files):
        full = os.path.join(r, p)
        lines = open(full, encoding="utf-8").read().split("\n")
        # Every 7th line changed, and a few added, so each file has several hunks.
        for k in range(3, len(lines), 7):
            lines[k] = lines[k] + f" // bench {i}"
            changed += 1
        lines.insert(len(lines) // 2, f"// bench added in {p}")
        write(full, "\n".join(lines))
    for p in files[:3]:
        git(r, "add", p)
    # Staged, then changed again: partly reviewed.
    full = os.path.join(r, files[3])
    git(r, "add", files[3])
    text = open(full, encoding="utf-8").read()
    write(full, text + "\n// bench after staging\n")
    write(os.path.join(r, "bench-new.rs"), "fn bench() {\n    let x = 1;\n}\n")
    os.remove(os.path.join(r, "LICENSE")) if os.path.exists(os.path.join(r, "LICENSE")) else None
    return r, files[0], changed


def large_repo(tmp, files=2000, changed=50):
    """FILES generated files in 40 folders, CHANGED of them edited (10 staged),
    5 new, 3 gone, 2 renamed."""
    r = os.path.join(tmp, "large")
    os.makedirs(r)
    git(r, "init", "-q", "-b", "main")
    names = []
    for i in range(files):
        p = f"src/mod{i % 40:02}/file{i:04}.js"
        names.append(p)
        body = "".join(
            f"export function f{i}_{k}(a, b) {{\n  // line {k} of {i}\n  const x = a + {k};\n  return x * b; // {i}\n}}\n\n"
            for k in range(1 + (i % 12))
        )
        write(os.path.join(r, p), body)
    git(r, "add", "-A")
    git(r, "commit", "-qm", "generated")
    for i in range(changed):
        p = names[i * 37 % files]
        full = os.path.join(r, p)
        lines = open(full, encoding="utf-8").read().split("\n")
        lines[2] = lines[2] + " // changed"
        lines.append("// tail")
        write(full, "\n".join(lines))
        if i < 10:
            git(r, "add", p)
    for i in range(5):
        write(os.path.join(r, f"src/new{i}.js"), f"export const n{i} = {i};\n")
    for i in range(3):
        os.remove(os.path.join(r, names[-1 - i]))
    for i in range(2):
        old = names[1000 + i]
        new = old.replace(".js", ".renamed.js")
        git(r, "mv", old, new)
    return r, names[0], changed


def first_file(bin_path, repo, *source):
    """A file the source lists, so each diff command has one to read."""
    out = subprocess.run([bin_path, "scan", "--root", repo, *source], env=ENV, capture_output=True, text=True)
    try:
        files = json.loads(out.stdout)["roots"][0]["files"]
        return next((f["path"] for f in files if not f["binary"]), None)
    except (json.JSONDecodeError, KeyError, IndexError, TypeError, StopIteration):
        return None


def commands(repo, path, tmp, new_fields):
    """Every read command, with the files it needs written under TMP."""
    bin_path = new_fields["bin"]
    todo_path = first_file(bin_path, repo, "--source", "todo") or path
    show_path = first_file(bin_path, repo, "--source", "show") or path
    d = subprocess.run([bin_path, "diff", "--root", repo, "--path", path, "--no-syntax"], env=ENV, capture_output=True, text=True)
    patch = os.path.join(tmp, "bench.diff")
    text = ""
    try:
        text = json.loads(d.stdout).get("patch") or ""
    except json.JSONDecodeError:
        pass
    write(patch, text or f"--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,1 @@\n-x\n+y\n")
    msg = os.path.join(tmp, "bench.json")
    write(msg, json.dumps({"rift": 1, "from": "bench", "diff": text or "@@ -1 +1 @@\n-x\n+y\n"}))
    places = os.path.join(tmp, "places.txt")
    write(places, f"see {path}:3 and {path}:5-7 for it\n- `{path}:2` \u2014 a note\n")
    return [
        ("version", ["version"]),
        ("scan", ["scan", "--root", repo]),
        ("scan todo", ["scan", "--root", repo, "--source", "todo"]),
        ("scan show", ["scan", "--root", repo, "--source", "show", "--rev", "HEAD"]),
        ("scan staged", ["scan", "--root", repo, "--source", "staged"]),
        ("diff", ["diff", "--root", repo, "--path", path]),
        ("diff --no-syntax", ["diff", "--root", repo, "--path", path, "--no-syntax"]),
        ("diff todo", ["diff", "--root", repo, "--path", todo_path, "--source", "todo"]),
        ("diff show", ["diff", "--root", repo, "--path", show_path, "--source", "show", "--rev", "HEAD"]),
        ("show", ["show", "--root", repo, "--path", path]),
        ("places", ["places", "--root", repo, "--text", places]),
        ("grep", ["grep", "--root", repo, "--find", "a"]),
        ("patch", ["patch", "--root", repo, "--patch", patch]),
        ("apply --check", ["apply", "--root", repo, "--patch", patch, "--check", "--reverse"]),
        ("check", ["check", "--message", msg]),
    ]


def median_ms(bin_path, args, runs):
    times = []
    rc = 0
    for _ in range(runs):
        t = time.perf_counter()
        r = subprocess.run([bin_path, *args], env=ENV, capture_output=True)
        times.append((time.perf_counter() - t) * 1000)
        rc = r.returncode
    return statistics.median(times), rc


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", action="append", default=[], help="NAME=PATH of a rift binary; repeat it")
    ap.add_argument("--runs", type=int, default=15)
    ap.add_argument("--small", default=os.path.expanduser("~/projects/rift-try"))
    ap.add_argument("--large-files", type=int, default=2000)
    ap.add_argument("--json", help="also write the medians to this file")
    a = ap.parse_args()
    bins = []
    for b in a.bin or [f"new={os.path.join(ROOT, 'target', 'release', 'rift')}"]:
        name, _, path = b.partition("=")
        if not path:
            name, path = os.path.basename(b), b
        if not os.path.exists(path):
            sys.exit(f"no binary at {path}")
        bins.append((name, os.path.abspath(path)))
    tmp = tempfile.mkdtemp(prefix="rift-bench.")
    results = {}
    try:
        repos = []
        if os.path.isdir(os.path.join(a.small, ".git")):
            st = git(a.small, "status", "--porcelain").split("\n")
            changed = [l[3:] for l in st if l and l[1] in "MA" or (l and l[0] in "MA")]
            if changed:
                repos.append(("small", a.small, changed[0].split(" -> ")[-1]))
        repos.append(("medium",) + medium_repo(tmp)[:2])
        repos.append(("large",) + large_repo(tmp, files=a.large_files)[:2])
        width = max(len(n) for n, _ in bins)
        for label, repo, path in repos:
            print(f"\n== {label}: {repo} (file {path}), median of {a.runs} runs, ms")
            print(f"{'command':18}" + "".join(f"{n:>{width + 4}}" for n, _ in bins))
            results[label] = {}
            for what, args in commands(repo, path, tmp, {"bin": bins[-1][1]}):
                row = []
                for name, path_bin in bins:
                    ms, rc = median_ms(path_bin, args, a.runs)
                    row.append((ms, rc))
                    results[label].setdefault(what, {})[name] = round(ms, 1)
                cells = "".join(f"{ms:>{width + 4 - 2}.1f}{'  ' if rc == 0 else ' !'}" for ms, rc in row)
                print(f"{what:18}{cells}")
        print("\n(! marks a command that exited with an error for that binary)")
        if a.json:
            with open(a.json, "w") as f:
                json.dump(results, f, indent=1)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
