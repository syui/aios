#!/usr/bin/env python3
# ap log と ap undo (user/src/lib/undo.rs、pkglog.rs)。小さなパッケージと file:// の置き場を作り、chroot の中で本物の ap を動かす
#   sudo python3 test/apundo.py BIN     BIN は、この CPU の静的な aipkg と aish (sh の役) のあるディレクトリ
#                                       (user/target/x86_64-unknown-linux-musl/release)。VM は要らない。しくじった数を終了コードで
# 見ること: 上げたもの・入れたもの・外したもの・置きかえたもの・ファイルの引っこしを戻す、置き場にない前の版は写しを作っておく、
# 手で変えた設定の中身は写さず、変えない、できないときは何も変えない、くり返しとやりなおし、-Sc、2 つ同時、post_install の中の ap
import hashlib, io, json, os, shutil, stat, subprocess, sys, tarfile, tempfile

BIN, CHROOT = sys.argv[1], shutil.which("chroot")
R = tempfile.mkdtemp(prefix="apundo-")
bad = 0


def check(name, got, *want):
    global bad
    miss = [w for w in want if not (w(got) if callable(w) else w in got if isinstance(got, str) else w == got)]
    print("%s %s%s" % ("FAIL" if miss else "ok  ", name, ": %r" % (got,) if miss else ""), flush=True)
    bad += bool(miss)


def pkg(name, ver, files, script=None, built=1000, first=(), **keys):
    """first: .PKGINFO より前に置くもの (Arch のものは .BUILDINFO、.MTREE、.PKGINFO の順のことがある)。files: 名前 → 中身 (bytes / str)、(中身, mode)、リンクなら ("->", 先)。できたファイルの (名前, 中身)"""
    info = "pkgname = %s\npkgver = %s\npkgdesc = test\nbuilddate = %d\narch = any\n" % (name, ver, built)
    info += "".join("%s = %s\n" % (k, x) for k, v in keys.items() for x in v)
    b = io.BytesIO()
    with tarfile.open(fileobj=b, mode="w", format=tarfile.GNU_FORMAT) as t:
        def add(n, data=None, mode=0o644, link=None, d=False):
            i = tarfile.TarInfo(n)
            i.mode, i.mtime = mode, 1000000000
            if d:
                i.type = tarfile.DIRTYPE
            elif link:
                i.type, i.linkname = tarfile.SYMTYPE, link
            else:
                i.size = len(data)
            t.addfile(i, io.BytesIO(data) if data is not None else None)
        for n in first:
            add(n, b"x = y\n")
        add(".PKGINFO", info.encode())
        if script:
            add(".INSTALL", script.encode())
        dirs = set()
        for n, v in files.items():
            for k in range(1, n.count("/") + 1):
                p = "/".join(n.split("/")[:k])
                if p not in dirs:
                    dirs.add(p)
                    add(p + "/", d=True, mode=0o755)
            if isinstance(v, tuple) and v[0] == "->":
                add(n, link=v[1], mode=0o777)
            else:
                data, mode = v if isinstance(v, tuple) else (v, 0o644)
                add(n, data.encode() if isinstance(data, str) else data, mode)
    z = subprocess.run(["zstd", "-q", "-3"], input=b.getvalue(), stdout=subprocess.PIPE, check=True).stdout
    return "%s-%s-any.pkg.tar.zst" % (name, ver), z, info


def repo(*pkgs):
    """置き場を、これだけにする (本物と同じで、新しい版だけ)"""
    d = R + "/repo"
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    b = io.BytesIO()
    with tarfile.open(fileobj=b, mode="w:gz") as t:
        for f, z, info in pkgs:
            with open(d + "/" + f, "wb") as o:
                o.write(z)
            names = {"pkgname": "NAME", "pkgver": "VERSION", "arch": "ARCH", "depend": "DEPENDS", "conflict": "CONFLICTS", "provides": "PROVIDES", "replaces": "REPLACES"}
            v = {"FILENAME": [f], "SHA256SUM": [hashlib.sha256(z).hexdigest()], "CSIZE": [str(len(z))]}
            for l in info.splitlines():
                k, x = l.split(" = ", 1)
                if k in names:
                    v.setdefault(names[k], []).append(x)
            s = "".join("%%%s%%\n%s\n\n" % (k, "\n".join(x)) for k, x in v.items()).encode()
            i = tarfile.TarInfo(f[: -len("-any.pkg.tar.zst")] + "/desc")
            i.size = len(s)
            t.addfile(i, io.BytesIO(s))
    with open(d + "/aios.db", "wb") as o:
        o.write(b.getvalue())


def start(*args, **env):
    e = {"PATH": "/bin", "SUDO_USER": "ai", **env}
    return subprocess.Popen([CHROOT, R, "/bin/ap", *args], env=e, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)


def ap(line, **env):
    p = start(*line.split(), **env)
    o = p.communicate()[0].decode()
    return o + "[%d]" % p.returncode


def user(line):
    """root でない人として"""
    return subprocess.run([CHROOT, "--userspec=1000:1000", R, "/bin/ap", *line.split()], stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout.decode()


def read(p):
    try:
        with open(R + "/" + p) as f:
            return f.read()
    except FileNotFoundError:
        return None


def write(p, s):
    os.makedirs(os.path.dirname(R + "/" + p), exist_ok=True)
    with open(R + "/" + p, "w") as f:
        f.write(s)


def tree():
    """/usr /etc /opt と、入っているものの記録の、名前・種類・mode・中身 (時刻と、入れた時刻は見ない)"""
    out = {}
    for top in ("usr", "etc", "opt", "var/lib/aipkg/local", "boot"):
        for d, ds, fs in os.walk(R + "/" + top):
            for n in ds + fs:
                p = os.path.join(d, n)
                m = os.lstat(p)
                if stat.S_ISLNK(m.st_mode):
                    v = os.readlink(p)
                elif stat.S_ISDIR(m.st_mode):
                    v = None
                else:
                    with open(p, "rb") as f:
                        v = f.read()
                    if n == "desc":
                        v, keep = [], v.decode().split("\n\n")
                        v = sorted(x for x in keep if x.split("\n")[0] not in ("%INSTALLDATE%", "%SHA256SUM%", "%FILENAME%"))
                    elif n == "files":
                        v = sorted(v.split())
                out[os.path.relpath(p, R)] = (stat.S_IMODE(m.st_mode), v)
    return out


def same(a, b=None):
    b = b or tree()
    return sorted(k for k in a.keys() | b.keys() if a.get(k) != b.get(k))


def wipe_cache():
    shutil.rmtree(R + "/var/cache/aipkg", ignore_errors=True)


def last():
    return json.loads(ap("log --json").rsplit("[", 1)[0])[0]


try:
    os.makedirs(R + "/bin")
    os.makedirs(R + "/etc")
    for d in ("tmp", "usr/bin", "usr/lib"):
        os.makedirs(R + "/" + d)
    os.chmod(R, 0o755)
    shutil.copy(BIN + "/aipkg", R + "/bin/ap")
    os.symlink("ap", R + "/bin/vercmp")
    shutil.copy(BIN + "/aish", R + "/bin/sh")
    write("etc/aipkg.conf", "[options]\nArchitecture = auto\n\n[t]\nServer = file:///repo\nSigLevel = Never\n")
    write("etc/passwd", "root:x:0:0::/root:/bin/sh\nai:x:1000:1000::/home/ai:/bin/sh\n")

    a1 = pkg("a", "1-1", {"usr/lib/a/a": "a1", "usr/bin/a": ("prog1", 0o4755), "usr/bin/alink": ("->", "a"), "usr/lib/a/only1": "x", "etc/a.conf": "conf1", "etc/a.d/own": "own1"}, depend=["b"], backup=["etc/a.conf"])
    a2 = pkg("a", "2-1", {"usr/lib/a/a": "a2", "usr/bin/a": ("prog2", 0o755), "usr/bin/alink": ("->", "../lib/a/a"), "usr/lib/a/only2": "y", "etc/a.conf": "conf2", "etc/a.d/own": "own2"}, depend=["b>=2"], backup=["etc/a.conf"])
    b1, b2 = pkg("b", "1-1", {"usr/lib/b": "b1"}), pkg("b", "2-1", {"usr/lib/b": "b2"})

    check("the log is empty at first", ap("log"), "nothing yet", "[0]")
    check("nothing to undo at first", ap("undo"), "nothing to undo", "[1]")
    repo(a1, b1)
    t0 = tree()
    check("install", ap("-Sy a"), "[0]")
    check("the record", last(), lambda r: (r["run"], r["by"], r["cmd"], r["undo"]) == (1, "ai", "ap -Sy a", None) and r["changes"] == [{"pkg": "b", "from": None, "to": "1-1"}, {"pkg": "a", "from": None, "to": "1-1"}])
    t1 = tree()
    repo(a2, b2)
    check("upgrade", ap("-Syu"), "to go back to the versions before it: ap undo 2", "[0]")
    t2 = tree()
    check("it did change", same(t1, t2), lambda d: "usr/lib/a/only1" in d and "usr/bin/a" in d)
    check("-n shows it", ap("undo -n"), "undo run 2", "a 2-1 -> 1-1", "b 2-1 -> 1-1", "[0]")
    check("-n changes nothing", same(t2), [])
    check("undo an upgrade", ap("undo"), "run 2 is undone. to put it back: ap undo 3", "[0]")
    check("everything is as before", same(t1), [])
    check("the log tells", ap("log"), "(undo of 2)", "(undone)", "a 2-1 -> 1-1")
    check("undo the undo", ap("undo 3"), "a 1-1 -> 2-1", "[0]")
    check("everything is new again", same(t2), [])
    check("undo once more, by the number", ap("undo 2"), "[0]")
    check("and again: nothing left", ap("undo 2"), "a is already as it was before", "nothing to do", "[0]")
    check("undo goes on to the install", ap("undo"), "undo run 1", "- a 1-1", "- b 1-1", "[0]")
    check("it is all gone", same(t0), [])
    check("nothing left to undo", ap("undo"), "nothing to undo", "[1]")
    check("the log about one package", ap("log a"), lambda o: "  - a 1-1" in o and " b " not in o)
    check("the log about one run", ap("log 2"), "nothing of it is left to undo")

    # 前の版のファイルが置き場にない (イメージにはじめから入っていたもの): 写しから
    repo(a1, b1)
    ap("-Sy a")
    wipe_cache()
    write("etc/a.conf", "my secret 5up3r")
    write("etc/a.d/own", "changed by hand 5up3r")
    t1 = tree()
    repo(a2, b2)
    check("upgrade without the old files", ap("-Syu"), ".pacnew", "[0]")
    n = last()["run"]
    copy = R + "/var/cache/aipkg/a-1-1-any.pkg.tar.zst"
    text = subprocess.run("zstd -dcq " + copy, shell=True, stdout=subprocess.PIPE).stdout
    check("the copy: only for root", oct(stat.S_IMODE(os.stat(copy).st_mode)), "0o600")
    check("the copy: no settings changed by hand", (b"5up3r" in text, b"keep = etc/a.conf\t" in text, b"keep = etc/a.d/own" in text, b"prog1" in text), (False, True, True, True))
    # own は設定の印 (backup) がないので、上げたときに新しいものになっている
    write("etc/a.d/own", "changed by hand 5up3r")
    check("not root: the copy is there, only not readable", user("log %d" % n), "to undo it: sudo ap undo %d" % n)
    check("not root: undo -n", user("undo -n"), "a 2-1 -> 1-1", "sudo ap undo -n checks them")
    check("undo from the copy", ap("undo"), "[0]")
    check("as before, the settings too (and no .pacnew left)", same(t1), [])
    check("redo from the cache", ap("undo %d" % last()["run"]), "[0]")
    check("the new version again", (read("usr/lib/a/a"), read("etc/a.conf")), ("a2", "my secret 5up3r"))

    # できないとき: 何も変えない
    t = tree()
    os.remove(copy)
    check("the old file is gone", ap("undo %d" % n), "a 1-1: /var/cache/aipkg/a-1-1-any.pkg.tar.zst is gone, and the repository has 2-1", "nothing was changed", "[1]")
    check("the log says so too", ap("log %d" % n), "cannot be undone as a whole: a 1-1")
    check("a part that breaks another", ap("undo %d b" % n), "a needs b>=2", "nothing was changed", "[1]")
    check("nothing changed", same(t), [])
    write("var/cache/aipkg/b-1-1-any.pkg.tar.zst", "x" * 100)
    check("another file in its place", ap("undo %d b" % n), "is not the file it was", "[1]")
    check("a package that is not in the run", ap("undo %d nope" % n), "did not change nope", "[1]")
    check("a run that is not there", ap("undo 999"), "no run 999", "[1]")
    check("undo is for root", user("undo"), "unless you are root")
    check("the log is for everyone", user("log"), "ap -Syu")

    # あとでまた変わったもの
    a3 = pkg("a", "3-1", {"usr/lib/a/a": "a3"}, depend=["b"])
    repo(a3, b2)
    ap("-Syu")
    m = last()["run"]
    check("changed again later", ap("undo %d" % n), "a is 3-1 now: run %d changed it after this one (ap undo %d first)" % (m, m), "[1]")

    # 外したもの: 置き場から、置き場になければリポジトリから
    t = tree()
    ap("-Rs a")
    check("removed", ap("-Q"), "[0]", lambda o: "a 3-1" not in o)
    check("undo a removal", ap("undo"), "+ a 3-1", "+ b 2-1", "[0]")
    check("back, with why it was there", same(t), [])
    ap("-R a")
    wipe_cache()
    check("undo a removal from the repository", ap("undo"), "+ a 3-1", "[0]")
    check("back again", same(t), [])
    ap("-R a")
    wipe_cache()
    repo(b2)
    ap("-Sy")
    check("no repository has it", ap("undo"), "and no repository has it", "[1]")

    # 入れたものに、あとから入れたものが依存している
    c = pkg("c", "1-1", {"usr/lib/c": "c"})
    d = pkg("d", "1-1", {"usr/lib/d": "d"}, depend=["c"])
    repo(c, d)
    ap("-Sy c")
    n = last()["run"]
    ap("-S d")
    check("something needs it", ap("undo %d" % n), "d needs c", "[1]")
    check("in order it goes", ap("undo") + ap("undo"), "- d 1-1", "- c 1-1", lambda o: o.count("[0]") == 2)

    # 1 回のうちに: 名前が変わり (replaces)、ファイルがほかのパッケージへ引っこす
    old = pkg("old", "1-1", {"usr/lib/main": "old", "usr/lib/shared": "s"})
    e1 = pkg("e", "1-1", {"usr/lib/e": "e1", "usr/lib/moved": "in e"})
    f1 = pkg("f", "1-1", {"usr/lib/f": "f1"})
    new = pkg("new", "2-1", {"usr/lib/main": "new", "usr/lib/shared": "s"}, replaces=["old"], conflict=["old"], provides=["old"])
    e2, f2 = pkg("e", "2-1", {"usr/lib/e": "e2"}), pkg("f", "2-1", {"usr/lib/f": "f2", "usr/lib/moved": "in f"})
    repo(old, e1, f1)
    ap("-Sy old e f")
    wipe_cache()
    t1 = tree()
    repo(new, e2, f2)
    check("replace and move", ap("-Syu"), "replacing old with new", "[0]")
    t2 = tree()
    check("undo it", ap("undo"), "- new 2-1", "+ old 1-1", "[0]")
    check("as before the move", same(t1), [])
    check("redo it", ap("undo %d" % last()["run"]), "[0]")
    check("as after the move", same(t2), [])
    check("and undo again", ap("undo"), "[0]")
    check("as before the move, again", same(t1), [])
    # つぎは f が先に戻る向き (moved を持つ f の新しい版から、e の前の版へ)
    ap("undo %d" % last()["run"])

    # -Sc は、つぎの undo が使うものを残す
    files = lambda: sorted(x.rsplit("-any", 1)[0] for x in os.listdir(R + "/var/cache/aipkg"))
    write("var/cache/aipkg/junk-1-1-any.pkg.tar.zst", "junk")
    ap("-Sc")
    check("-Sc keeps what undo needs", files(), lambda f: "old-1-1" in f and "e-1-1" in f and "junk-1-1" not in f)
    check("so undo still works", ap("undo"), "[0]")
    ap("undo %d" % last()["run"])
    ap("-Scc")
    check("-Scc does not", (files(), "is gone" in ap("undo")), ([], True))

    # post_install の中の ap は待たない。2 つ同時なら順に
    write("inner.pkg.tar.zst", "")
    with open(R + "/inner.pkg.tar.zst", "wb") as o:
        o.write(pkg("inner", "1-1", {"usr/lib/inner": "i"})[1])
    g = pkg("g", "1-1", {"usr/lib/g": "g"}, script="post_install() {\n  ap -U /inner.pkg.tar.zst\n}\n")
    # post_upgrade の中の vercmp (Arch の fontconfig などが、前の版を見る)
    v = [pkg("v", x, {"usr/lib/v": x}, script="post_upgrade() {\n  echo \"from $2: $(vercmp $2 1:2.0-1)\"\n}\n") for x in ("1:1.9-1", "1:2.0-1", "1:2.1-1")]
    repo(v[0])
    ap("-Sy v")
    for i, want in ((1, "from 1:1.9-1: -1\n"), (2, "from 1:2.0-1: 0\n")):
        repo(v[i])
        check("vercmp inside post_upgrade", ap("-Syu"), want)
    many = [pkg("m%d" % i, "1-1", {"usr/lib/m%d" % i: os.urandom(200000).hex()}) for i in range(8)]
    repo(g, *many)
    ap("-Sy")
    p = start("-S", "g")
    try:
        o = p.communicate(timeout=20)[0].decode()
    except subprocess.TimeoutExpired:
        p.kill()
        o = "timeout"
    check("ap inside post_install", o + ap("-Q inner"), "inner 1-1")
    ps = [start("-S", "m%d" % i) for i in range(8)]
    outs = [q.communicate()[0].decode() + "[%d]" % q.returncode for q in ps]
    check("eight at once", outs, lambda o: all(x.endswith("[0]") for x in o))
    runs = json.loads(ap("log --json").rsplit("[", 1)[0])[:8]
    check("each its own run", (len({r["run"] for r in runs}), sorted(r["changes"][0]["pkg"] for r in runs)), (8, ["m%d" % i for i in range(8)]))

    # パッケージの hook (user/src/lib/hooks.rs): 1 回に 1 度、終わりに。外すときの PreTransaction は消える前に
    hook = "[Trigger]\nType = Path\n%sTarget = usr/share/h/*.x\n[Action]\nDescription = %s\nWhen = %sTransaction\nExec = /bin/sh -c '%s'\n%s"
    ops = lambda *v: "".join("Operation = %s\n" % o for o in v)
    log = "while read f; do echo %s $f >> /hook.log; done"
    hk = pkg("hk", "1-1", {
        "usr/share/libalpm/hooks/10-all.hook": hook % (ops("Install", "Upgrade", "Remove"), "Indexing", "Post", log % "post", "NeedsTargets\n"),
        "usr/share/libalpm/hooks/20-gone.hook": hook % (ops("Remove"), "Cleaning", "Pre", "echo before /usr/share/h/*.x >> /hook.log", ""),
        "usr/share/libalpm/hooks/30-missing.hook": "[Trigger]\nType = Path\nOperation = Install\nTarget = *\n[Action]\nWhen = PostTransaction\nExec = /usr/bin/nothing\n",
        "usr/share/libalpm/hooks/40-off.hook": hook % (ops("Install"), "Off", "Post", "echo off >> /hook.log", ""),
        "usr/share/libalpm/hooks/50-dep.hook": hook % (ops("Install"), "Dep", "Post", "echo dep >> /hook.log", "Depends = nobody\n"),
        "usr/share/libalpm/hooks/60-bad.hook": hook % (ops("Upgrade"), "Bad", "Post", "exit 3", ""),
    })
    h1, h2, h3 = pkg("h", "1-1", {"usr/share/h/1.x": "1", "usr/share/h/1.y": "1"}), pkg("h", "2-1", {"usr/share/h/1.x": "2", "usr/share/h/2.x": "2"}), pkg("h3", "1-1", {"usr/share/h/3.x": "3"})
    os.makedirs(R + "/etc/pacman.d/hooks")
    os.symlink("/dev/null", R + "/etc/pacman.d/hooks/40-off.hook")

    def hooks(line, **env):
        write("hook.log", "")
        o = ap(line, **env)
        return o, read("hook.log").split("\n")[:-1]

    repo(hk, h1, h3)
    check("hooks: the package's own, in the same run", hooks("-Sy hk h h3"), lambda r: r[0].count(":: Indexing") == 1 and "warning" not in r[0] and r[1] == ["post usr/share/h/1.x", "post usr/share/h/3.x"])
    repo(hk, h2, h3)
    check("hooks: an upgrade, and one that fails", hooks("-Syu"), lambda r: r[1] == ["post usr/share/h/1.x", "post usr/share/h/2.x"] and "the hook 60-bad.hook failed" in r[0] and r[0].endswith("[0]"))
    check("hooks: nothing to do", hooks("-Syu"), lambda r: "Indexing" not in r[0] and r[1] == [])
    check("hooks: undo", hooks("undo"), lambda r: r[1] == ["post usr/share/h/1.x", "post usr/share/h/2.x"])
    check("hooks: removing, before and after", hooks("-R h"), lambda r: r[1] == ["before /usr/share/h/1.x /usr/share/h/3.x", "post usr/share/h/1.x"])

    # 電源が切れて、終わりの行が書きかけ
    with open(R + "/var/log/aipkg.log", "a") as f:
        f.write('{"t":1,"run":99')
    ap("-R m0")
    check("after a torn line", last(), lambda r: r["changes"] == [{"pkg": "m0", "from": "1-1", "to": None}])

    # 前の ap が入れたもの (sha256 を覚えていない) でも、同じ置き場のファイルなら写しを作らない
    repo(b1)
    ap("-Sy b")
    p = R + "/var/lib/aipkg/local/b-1-1/desc"
    with open(p) as f:
        s = f.read()
    with open(p, "w") as f:
        f.write("\n\n".join(x for x in s.split("\n\n") if x.split("\n")[0] not in ("%SHA256SUM%", "%FILENAME%")))
    repo(b2)
    ap("-Syu")
    with open(R + "/var/cache/aipkg/b-1-1-any.pkg.tar.zst", "rb") as f:
        check("the cached file is taken as it is", f.read() == b1[1], True)
    check("and undone", ap("undo") + (read("usr/lib/b") or ""), "[0]b1")

    # Arch のパッケージ: .PKGINFO が tar の 3 つめ。依存されているもの (版つきの provides でも) を戻せる
    arch = (".BUILDINFO", ".MTREE")
    lib1, lib2 = (pkg("lib", "%d-1" % v, {"usr/lib/lib.so": "lib%d" % v}, first=arch, provides=["lib.so=0-64"]) for v in (1, 2))
    app = pkg("app", "1-1", {"usr/lib/app": "app"}, depend=["lib", "lib.so=0-64"])
    repo(lib1, app)
    ap("-Sy app")
    t1 = tree()
    repo(lib2, app)
    ap("-Syu")
    n = last()["run"]
    check("Arch's order in the tar: -n", ap("undo -n"), "lib 2-1 -> 1-1", "[0]", lambda o: "needs" not in o)
    # 中身を読めないものは、抜かさずに、そう言う (記録の sha256 は合わせておく)
    kept = R + "/var/cache/aipkg/lib-1-1-any.pkg.tar.zst"
    shutil.copy(kept, R + "/keep")
    z = subprocess.run(["zstd", "-q"], input=bytes(1024), stdout=subprocess.PIPE, check=True).stdout
    good, sums = read("var/log/aipkg.log"), [hashlib.sha256(x).hexdigest() for x in (lib1[1], z)]
    with open(kept, "wb") as o:
        o.write(z)
    write("var/log/aipkg.log", good.replace(*sums))
    check("a package that cannot be read", ap("undo %d" % n), "has no .PKGINFO that can be read", "nothing was changed", "[1]", lambda o: "needs" not in o)
    shutil.move(R + "/keep", kept)
    write("var/log/aipkg.log", good)
    check("Arch's order in the tar: undo", ap("undo %d" % n), "[0]")
    check("as before", same(t1), [])

    # 上げたものが provides をやめて、上げていないものの依存が足りなくなる: -Syu がそれも入れて、undo は両方を戻す
    big1, big2 = pkg("big", "1-1", {"usr/lib/big": "1"}, provides=["part"]), pkg("big", "2-1", {"usr/lib/big": "2"})
    part, user1 = pkg("part", "1-1", {"usr/lib/part": "p"}), pkg("user1", "1-1", {"usr/lib/user1": "u"}, depend=["part"])
    repo(big1, user1)
    ap("-Sy big user1")
    t1 = tree()
    repo(big2, user1)
    check("nobody has what is missing", ap("-Syu"), "warning: part is needed", "[0]")
    repo(big2, user1, part)
    check("a dependency that is missing, with nothing to upgrade", ap("-Syu"), "installing missing dependencies: part", "[0]", lambda o: "nothing to do" not in o)
    n = last()["run"]
    check("what is needed is not taken away", ap("undo"), "user1 needs part", "nothing was changed", "[1]")
    check("the older one first", ap("undo %d" % (n - 1)) + ap("undo %d" % n), "big 2-1 -> 1-1", "- part 1-1", lambda o: o.count("[0]") == 2)
    check("back to the old one", same(t1), [])
    check("an upgrade that leaves a dependency missing", ap("-Syu") + ap("-Q part"), "part 1-1")
    check("and nothing more to do", ap("-Syu"), "nothing to do", "[0]")
    check("undo takes both back", ap("undo") + ap("-Q part"), "- part 1-1", "big 2-1 -> 1-1", "was not found")
    check("as before the split", same(t1), [])
finally:
    shutil.rmtree(R)
print("apundo: %d failed" % bad)
sys.exit(1 if bad else 0)
