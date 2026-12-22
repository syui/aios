#!/usr/bin/env python3
# aipkg -Sy が db の署名を見るか (user/src/lib/dbsig.rs、aipkg.rs の Repo::fetch_db と refresh)。QEMU の aarch64 の aios の中で、
# このマシンの http の置き場 (だれかに中身をかえられたサーバーの役) から取る。鍵はここで作って SigKey で渡す
#   AIOS_KERNEL=Image python3 test/dbsig.py AIPKG     AIPKG は aarch64 の静的なもの。しくじった数を終了コードで
import glob
import hashlib
import http.server
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

sys.dont_write_bytecode = True
import fragin

top = fragin.top
out = os.path.join(top, "build", "dbsig")
T0 = 1790000000


def main():
    kernel, aipkg = os.environ["AIOS_KERNEL"], sys.argv[1]
    home = tempfile.mkdtemp(prefix="gpg")
    os.chmod(home, 0o700)
    env = dict(os.environ, GNUPGHOME=home)
    gpg = lambda *a, **k: subprocess.run(["gpg", "--batch", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", *a], env=env, check=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, **k).stdout
    keys = {}
    for n in ("one", "two"):
        gpg("--faked-system-time", "%d!" % (T0 - 10**7), "--quick-gen-key", n, "ed25519", "sign", "never")
        raw = gpg("--export", n)
        i = raw.index(bytes.fromhex("092b06010401da470f010107 40".replace(" ", "")))
        keys[n] = raw[i + 13:i + 45].hex()

    def sign(data, key="one", what="aarch64/rust", at=T0, *more):
        f = os.path.join(home, "db")
        open(f, "wb").write(data)
        return gpg("--faked-system-time", "%d!" % at, "-u", key, "--digest-algo", "SHA512", *more, "-N", "aios-db@syui.ai=" + what, "-o", "-", "--detach-sign", f)

    files, confs, want = {}, [], []

    def case(name, db, sig, conf, says, now, kept):
        """db と sig を置いて aipkg -Sy: 出力に says、終わったあとの db の中身が now (頭)、署名が残っているか"""
        i = len(confs)
        files["/%d/aios.db" % i] = db
        if sig is not None:
            files["/%d/aios.db.sig" % i] = sig
        confs.append("[options]\nArchitecture = aarch64\n%s[rust]\nServer = http://10.0.2.2:PORT/%d\n%s" % (conf[0], i, conf[1]))
        want.append((name, says, now, kept))
    k = ("", "SigKey = %s\n" % keys["one"])
    a, b, c = b"db A", b"db B", b"db C"
    case("a good signature", a, sign(a), k, "rust is up to date", "db A", 1)
    case("no signature", b, None, k, "HTTP 404", "db A", 1)
    case("by another key", b, sign(b, "two"), k, "not by a trusted key", "db A", 1)
    case("for another repository", b, sign(b, what="aarch64/c"), k, "for another repository", "db A", 1)
    case("for another CPU", b, sign(b, what="x86_64/rust"), k, "for another repository", "db A", 1)
    case("changed after the signature", b + b"!", sign(b), k, "the signature is bad", "db A", 1)
    case("text in its place", b, b"<html>404</html>", k, "no signature that aipkg can read", "db A", 1)
    case("an older one, well signed", b, sign(b, at=T0 - 86400), k, "older than the one here", "db A", 1)
    case("a newer one", b, sign(b, at=T0 + 86400), k, "rust is up to date", "db B", 1)
    case("the one before it, again", a, sign(a), k, "older than the one here", "db B", 1)
    case("two signatures (a change of keys)", c, sign(c, "two", at=T0 + 2 * 86400) + sign(c, at=T0 + 2 * 86400), k, "rust is up to date", "db C", 1)
    case("without SigKey only ai's keys count", a, sign(a, at=T0 + 3 * 86400), ("", ""), "not by a trusted key", "db C", 1)
    case("a pinned sha256 needs no signature", a, None, ("", "DbSha256 = %s\n" % hashlib.sha256(a).hexdigest()), "rust is up to date", "db A", 0)
    case("another sha256", b, sign(b, at=T0 + 9 * 86400), ("", k[1] + "DbSha256 = %s\n" % hashlib.sha256(c).hexdigest()), "does not match DbSha256", "db A", 0)
    case("SigLevel = Never for the repository", b, None, ("", "SigLevel = Never\n"), "rust is up to date", "db B", 0)
    case("SigLevel = Never for all", c, None, ("SigLevel = Never\n", ""), "rust is up to date", "db C", 0)
    case("SigLevel = Required over it", a, None, ("SigLevel = Never\n", "SigLevel = Required\n"), "HTTP 404", "db C", 0)
    case("SigLevel = Optional", a, None, ("", "SigLevel = Optional\n"), "SigLevel is Required or Never", "db C", 0)

    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            d = files.get(self.path)
            self.send_response(200 if d is not None else 404)
            self.send_header("Content-Length", str(len(d or b"")))
            self.end_headers()
            self.wfile.write(d or b"")

        def log_message(self, *a):
            pass
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()

    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("dev", "proc", "etc", "conf", "var/lib/aipkg", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(aipkg, os.path.join(root, "aipkg"))
    for i, t in enumerate(confs):
        open(os.path.join(root, "conf", str(i)), "w").write(t.replace("PORT", str(srv.server_port)))
    zig = sorted(glob.glob(os.path.join(os.environ.get("AIOS_ZIG", os.path.join(top, "build", "zig")), "*", "zig")))
    cc = [zig[-1], "cc", "-target", "aarch64-linux-musl"] if zig else ["aarch64-linux-gnu-gcc"]
    subprocess.run(cc + ["-O2", "-static", "-w", "-o", os.path.join(root, "init"), os.path.join(top, "test", "dbsig.c")], check=True)
    fragin.out = out
    disk, args = fragin.pack(root, False)
    disk = [x.replace("virtio-blk-pci", "virtio-blk-device") for x in disk]
    log = os.path.join(out, "log")
    open(log, "w").close()
    hvf = sys.platform == "darwin"
    q = subprocess.Popen(["qemu-system-aarch64", "-global", "virtio-mmio.force-legacy=false", "-M", "virt", "-accel", "hvf" if hvf else "tcg", "-cpu", "host" if hvf else "max", "-m", "1G",
                          "-display", "none", "-serial", "file:" + log, "-no-reboot", "-kernel", kernel, "-append", "init=/init " + args, "-netdev", "user,id=n", "-device", "virtio-net-device,netdev=n"] + disk, stdin=subprocess.DEVNULL)
    text = lambda: open(log, errors="replace").read().replace("\r", "")
    end = time.time() + (40 if hvf else 240)
    while "dbsig: done" not in text() and q.poll() is None and time.time() < end:
        time.sleep(0.2)
    q.kill()
    q.wait()
    subprocess.run(["gpgconf", "--kill", "all"], env=env)
    shutil.rmtree(home, ignore_errors=True)
    got = dict((int(n), (o, d, int(s))) for n, o, d, s in re.findall(r"^== (\d+)\n(.*?)^-- ([^\n]*) sig (\d)$", text(), re.M | re.S))
    fails = 0
    for i, (name, says, now, kept) in enumerate(want):
        o, d, s = got.get(i, ("", None, None))
        ok = says in o and d == now and s == kept
        fails += not ok
        print("%s %s%s" % ("ok  " if ok else "FAIL", name, "" if ok else ": %r, %r, sig %r (want %r, %r, sig %r)" % (o.strip(), d, s, says, now, kept)))
    print("dbsig: %d failed" % fails)
    return fails


if __name__ == "__main__":
    sys.exit(main())
