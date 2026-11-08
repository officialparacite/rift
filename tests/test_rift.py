#!/usr/bin/env python3
"""End-to-end tests for rift: runs the real script in a pseudo-terminal with real
fzf, delta and bat, presses keys, and reads fzf's state through rift's own socket.

Usage: python3 tests/test_rift.py     (needs git, fzf, delta, bat, jq, perl, curl)
"""
import fcntl, glob, json, os, pty, re, select, shutil, signal, socket, struct, subprocess, tempfile, termios, time

signal.alarm(480)  # hard stop so the suite can never hang
RIFT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "rift"))
BASH = shutil.which("bash")  # the PATH bash (5.x); macOS /bin/bash is 3.2
ESC_RE = re.compile(rb"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()][A-Z0-9]|\x1b[=>]")

H = tempfile.mkdtemp()
TMP = os.path.join(H, "tmp")
os.makedirs(TMP)
EDITOR_LOG, PAGER_LOG = os.path.join(H, "editor.log"), os.path.join(H, "pager.log")
EDITOR, PAGER = os.path.join(H, "fake-editor"), os.path.join(H, "fake-pager")
open(EDITOR, "w").write(f"#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" > '{EDITOR_LOG}'\n")
open(PAGER, "w").write(f"#!/bin/sh\ncat > '{PAGER_LOG}'\n")
for f in (EDITOR, PAGER):
    os.chmod(f, 0o755)

fails = 0
def check(name, cond, detail=""):
    global fails
    print(("PASS " if cond else "FAIL ") + name + ("" if cond else f"  -> {str(detail)[:500]}"))
    fails += 0 if cond else 1

def write(repo, path, text):
    full = os.path.join(repo, path)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    open(full, "w").write(text)

def git(repo, *a):
    subprocess.run(["git", "-C", repo, *a], check=True, capture_output=True)

def new_repo(commit=True):
    r = tempfile.mkdtemp(dir=H)
    git(r, "init", "-q", "-b", "main")
    git(r, "config", "user.email", "t@t")
    git(r, "config", "user.name", "t")
    for p, c in {"src/app.ts": "one\ntwo\nthree\n", "old.txt": "keep\n", "del.txt": "gone\n",
                 "before.md": "rename me\nline2\nline3\n", "my dir/a b.txt": "x\n"}.items():
        write(r, p, c)
    git(r, "add", "-A")
    if commit:
        git(r, "commit", "-qm", "init")
    return r

def changed_repo():
    r = new_repo()
    write(r, "src/app.ts", "one\nTWO\nthree\nfour\n")
    git(r, "rm", "-q", "del.txt")
    git(r, "mv", "before.md", "after.md")
    write(r, "staged.txt", "staged new\n")
    git(r, "add", "staged.txt")
    write(r, "my dir/new file.txt", "untracked\nfile\n")
    write(r, "my dir/a b.txt", "x\ny\n")
    open(os.path.join(r, "bin.dat"), "wb").write(b"\x00\x01\x02")
    return r

ALL = ["after.md", "del.txt", "my dir/a b.txt", "src/app.ts", "staged.txt", "bin.dat", "my dir/new file.txt"]
UNSTAGED = ["my dir/a b.txt", "src/app.ts", "bin.dat", "my dir/new file.txt"]
STAGED = ["after.md", "del.txt", "staged.txt"]

class Session:
    """rift in a pseudo-terminal (40 x 160)."""
    def __init__(self, *args, cwd):
        self.out = b""
        before = set(glob.glob(f"{TMP}/rift.*"))
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(cwd)
            os.environ.update({"EDITOR": EDITOR, "DELTA_PAGER": PAGER, "TMPDIR": TMP, "TERM": "xterm-256color"})
            os.environ.pop("RIFT_STATE", None)
            os.execv(BASH, [BASH, RIFT, *args])
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
        self.sock, end = None, time.time() + 15
        while not self.sock and time.time() < end:
            self.pump(0.2)
            for d in set(glob.glob(f"{TMP}/rift.*")) - before:
                if os.path.exists(f"{d}/fzf.sock"):
                    self.sock, self.state = f"{d}/fzf.sock", d
        self.pump(0.5)

    def pump(self, t):
        end = time.time() + t
        while time.time() < end:
            r, _, _ = select.select([self.fd], [], [], 0.05)
            if r:
                try:
                    self.out += os.read(self.fd, 65536)
                except OSError:
                    return

    def key(self, b, wait=0.8):
        try:
            os.write(self.fd, b)
        except OSError:
            pass
        self.pump(wait)

    def api(self):
        for _ in range(60):
            try:
                s = socket.socket(socket.AF_UNIX)
                s.settimeout(5)
                s.connect(self.sock)
                s.sendall(b"GET /?limit=200 HTTP/1.1\r\nHost: fzf\r\nConnection: close\r\n\r\n")
                data = b""
                while True:
                    chunk = s.recv(65536)
                    if not chunk:
                        break
                    data += chunk
                s.close()
                head, _, body = data.partition(b"\r\n\r\n")
                if b" 200 " in head.split(b"\r\n")[0]:
                    return json.loads(body)
            except (OSError, ValueError, TypeError):
                pass
            self.pump(0.25)
        raise RuntimeError("fzf isn't answering on " + str(self.sock))

    def rows(self, want=None, timeout=12):
        """The rows' paths once the list settles (or once it equals want)."""
        last, end = None, time.time() + timeout
        while True:
            d = self.api()
            cur = [m["text"].split("\x00:")[0] for m in d["matches"]]
            if want is not None and cur == want:
                return cur
            if want is None and not d["reading"] and cur == last or time.time() > end:
                return cur
            last = cur
            self.pump(0.3)

    def post(self, action):
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(5)
        s.connect(self.sock)
        body = action.encode()
        s.sendall(b"POST / HTTP/1.1\r\nHost: fzf\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % len(body) + body)
        s.recv(4096)
        s.close()
        self.pump(0.5)

    def current(self):
        d = self.api()
        return (d.get("current") or {}).get("text", "").split("\x00:")[0]

    def screen(self, since=0):
        return ESC_RE.sub(b"", self.out[since:]).decode(errors="replace")

    def until(self, mark, needle, timeout=8):
        end = time.time() + timeout
        while needle not in self.screen(mark) and time.time() < end:
            self.pump(0.2)
        return self.screen(mark)

    def finish(self, keys):
        """Press the keys that end rift; return what it printed after fzf closed."""
        mark = len(self.out)
        self.key(keys, 1.5)
        end = time.time() + 10
        while time.time() < end:
            self.pump(0.2)
            pid, _ = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                break
        self.pump(0.5)
        tail = self.out[mark:]
        cut = tail.rfind(b"\x1b[?1049l")
        if cut >= 0:
            tail = tail[cut:]
        return ESC_RE.sub(b"", tail).replace(b"\r", b"").decode(errors="replace").strip()

def cli(*args, cwd=None):
    p = subprocess.run([BASH, RIFT, *args], cwd=cwd or H, capture_output=True, text=True,
                       stdin=subprocess.DEVNULL, timeout=10, env={**os.environ, "TMPDIR": TMP})
    return p.returncode, p.stdout + p.stderr

CLEAR = b"\x7f" * 30
ESC = b"\x1b"
ALT = lambda c: b"\x1b" + c

# ---------- command line ----------
rc, out = cli("-h")
check("-h prints the usage and the keys", rc == 0 and "Usage: rift" in out and all(k in out for k in ("Alt-S", "Ctrl-O", "Alt-/  F1")), out)
rc, out = cli()
check("outside a repo without two files: a clear error", rc == 1 and "not inside a git repository" in out, (rc, out))
rc, out = cli("--bogus", cwd=new_repo())
check("an unknown option is an error", rc == 1 and "unknown option" in out, (rc, out))
rc, out = cli("--no-git", "only-one")
check("--no-git needs two files", rc == 1 and "two files" in out, (rc, out))
for tool in ("delta", "fzf"):
    path = os.pathsep.join(d for d in os.environ["PATH"].split(os.pathsep) if not os.path.exists(os.path.join(d, tool)))
    p = subprocess.run([BASH, RIFT], cwd=new_repo(), capture_output=True, text=True, timeout=10,
                       env={**os.environ, "PATH": path}, stdin=subprocess.DEVNULL)
    check(f"missing {tool} is named", p.returncode == 1 and f"{tool} is not installed" in p.stderr, p.stderr)

# ---------- the list, previews and keys ----------
repo = changed_repo()
s = Session(cwd=repo)
check("starts with every change: staged, unstaged, renamed, deleted, new and binary", s.rows() == ALL, s.rows())
scr = s.until(0, "7 files")
check("header names the repo and branch, then the set and totals",
      f"rift · {os.path.basename(repo)} · main" in scr and "all changes · 7 files  +6 −2" in scr, scr[-3000:])
check("the box lists the keys", all(k in scr for k in ("^e: edit", "^o: full_screen", "M-s: show_unstaged", "M-f: show_file",
                                                       "M-d: side_by_side", "M-o: preview_top", "M-n: numbers_off", "M-/: keys")), scr[-3000:])
check("rows show status, path and counts", "M  src/app.ts" in scr and "+2 −1" in scr and "bin.dat" in scr and "binary" in scr
      and "R  after.md ← before.md" in scr, scr[-3000:])
check("a rename previews as a rename", "renamed: before.md" in scr, scr[-3000:])

mark = len(s.out)
s.key(b"app.ts", 1.2)
check("typing filters the list", s.rows() == ["src/app.ts"] and s.current() == "src/app.ts", s.rows())
scr = s.until(mark, "four")
check("the preview is delta's diff with line numbers", "TWO" in scr and "four" in scr and "│" in scr, scr[-2500:])

s.key(b"\x05", 1.5)  # Ctrl-E
log = open(EDITOR_LOG).read().split("\n") if os.path.exists(EDITOR_LOG) else []
check("Ctrl-E opens the file at its first change, from the repo's top", log[:3] == [os.path.realpath(repo), "src/app.ts", "+2"] or
      log[:3] == [repo, "src/app.ts", "+2"], log)
check("rift is back after the editor", s.rows() == ["src/app.ts"], s.rows())

s.key(b"\x0f", 2)  # Ctrl-O
paged = open(PAGER_LOG).read() if os.path.exists(PAGER_LOG) else ""
check("Ctrl-O shows the whole diff through delta's pager", "TWO" in ESC_RE.sub(b"", paged.encode()).decode() and "four" in paged, paged[:400])
check("rift is back after the pager", s.rows() == ["src/app.ts"], s.rows())

for k, label, shown in ((b"f", "M-f: show_diff", "preview shows the file itself"),
                        (b"d", "M-d: unified", "side by side"),
                        (b"n", "M-n: numbers", "line numbers off"),
                        (b"w", "M-w: wrap_off", "wrap on"),
                        (b"o", "M-o: preview_right", "preview on top"),
                        (b"/", "M-/: hide_keys", "keys shown")):
    mark = len(s.out)
    s.key(ALT(k), 1)
    scr = s.until(mark, label)
    check(f"Alt-{k.decode()}: {shown}, and the box says what it does next", label in scr, scr[-2000:])
scr = s.until(0, "Typing fuzzy-filters")
check("Alt-/ puts the keys in the preview", "Ctrl-E      Open the file" in scr, scr[-2000:])
for k in (b"/", b"o", b"w", b"n", b"d", b"f"):
    s.key(ALT(k), 0.6)
mark = len(s.out)
s.key(CLEAR, 1)
s.key(ALT(b"s"), 1.5)
check("Alt-S shows only the unstaged changes", s.rows(UNSTAGED) == UNSTAGED, s.rows())
check("and the header says so", "unstaged · 4 files" in s.until(mark, "unstaged · 4 files"), s.screen(mark)[-1500:])
s.key(ALT(b"s"), 1.5)
check("Alt-S again: only the staged changes", s.rows(STAGED) == STAGED, s.rows())
s.key(ALT(b"s"), 1.5)
check("and again: all changes", s.rows(ALL) == ALL, s.rows())

write(repo, "live.txt", "appeared while open\n")
check("the list reloads by itself when a file changes", "live.txt" in s.rows(ALL + ["live.txt"], timeout=10), s.rows())
os.remove(os.path.join(repo, "live.txt"))
check("and when it goes away", s.rows(ALL, timeout=10) == ALL, s.rows())

s.post("first")
s.key(b"\t\t", 1)
out = s.finish(b"\r")
check("Enter prints the selected files, one per line", out.split("\n") == ["after.md", "del.txt"], out)
check("the temp folder and the watcher are gone", not os.path.exists(s.state), os.listdir(TMP))

# ---------- output from a subfolder, JSON ----------
s = Session(cwd=os.path.join(repo, "src"))
s.rows()
s.key(b"a b.txt", 1.2)
out = s.finish(b"\r")
check("paths print relative to where rift started", out == "../my dir/a b.txt", out)

s = Session(cwd=repo)
s.rows()
s.key(b"app.ts", 1.2)
s.rows(["src/app.ts"])
out = s.finish(b"\x1b\r")
try:
    j = json.loads(out)
except ValueError:
    j = None
check("Alt-Enter prints JSON with status and counts",
      j == {"repo": repo, "mode": "all", "files": [{"file": "src/app.ts", "old": None, "status": "M", "added": 2, "removed": 1}]}
      or j == {"repo": os.path.realpath(repo), "mode": "all", "files": [{"file": "src/app.ts", "old": None, "status": "M", "added": 2, "removed": 1}]}, out)

s = Session(cwd=repo)
s.rows()
s.key(b"del.txt", 1.2)
mark = len(s.out)
if os.path.exists(EDITOR_LOG):
    os.remove(EDITOR_LOG)
s.key(b"\x05", 1)
check("Ctrl-E on a deleted file says so and opens nothing", "deleted: nothing to edit" in s.until(mark, "deleted") and not os.path.exists(EDITOR_LOG),
      s.screen(mark)[-1500:])
s.finish(ESC)

# ---------- paths, start options, delta options ----------
s = Session("src", cwd=repo)
check("a path limits the list", s.rows() == ["src/app.ts"], s.rows())
s.finish(ESC)
s = Session("--staged", cwd=repo)
check("--staged starts with the staged changes", s.rows() == STAGED, s.rows())
s.finish(ESC)
s = Session("--", "--line-numbers", "--syntax-theme=Nord", cwd=repo)
s.rows()
mark = len(s.out)
s.key(b"app.ts", 1.2)
check("delta options after -- work, even one rift also sets", "four" in s.until(mark, "four"), s.screen(mark)[-1500:])
s.finish(ESC)

# ---------- no commits yet, nothing changed ----------
fresh = new_repo(commit=False)
s = Session(cwd=fresh)
check("a repo with no commits lists its staged files", s.rows() == ["before.md", "del.txt", "my dir/a b.txt", "old.txt", "src/app.ts"], s.rows())
check("and says there are no commits yet", "all changes (no commits yet) · 5 files" in s.until(0, "5 files"), s.screen()[-1500:])
s.finish(ESC)
clean = new_repo()
s = Session(cwd=clean)
check("a clean repo: an empty list", s.rows() == [], s.rows())
check("and 0 files in the header", "all changes · 0 files" in s.until(0, "0 files"), s.screen()[-1500:])
s.finish(ESC)

# ---------- two files ----------
plain = tempfile.mkdtemp(dir=H)
write(plain, "a.txt", "alpha\nbeta\n")
write(plain, "b.txt", "alpha\nBETA\ngamma\n")
s = Session("a.txt", "b.txt", cwd=plain)
check("two files outside a repo: one row", s.rows() == ["b.txt"], s.rows())
scr = s.until(0, "gamma")
check("previewing their diff", "BETA" in scr and "gamma" in scr and "rift · a.txt ↔ b.txt" in scr and "two files  +2 −1" in scr, scr[-2000:])
out = s.finish(b"\r")
check("Enter prints both files", out.split("\n") == ["a.txt", "b.txt"], out)
s = Session("--no-git", "src/app.ts", "old.txt", cwd=repo)
check("--no-git compares two files inside a repo", s.rows() == ["old.txt"], s.rows())
s.finish(ESC)

shutil.rmtree(H, ignore_errors=True)
print(f"\n{fails} failure(s)")
raise SystemExit(1 if fails else 0)
