#!/usr/bin/env python3
# 答えなくなった USB のディスクから、カーネルがもどるか (test/deadusb.c)。USB のディスクを、この中の小さな NBD のサーバーにつなぎ、決めた
# ところの読み書きに、コマンドの時間切れ (raw は 1 秒、files は 3 秒にしてある) より長く答えない。QEMU は、転送をとりやめるときに、
# サーバーの答えを待って止まるので、そのすこしあとに答える (Linux の時間切れは、秒に切り上げる)
#   raw      ディスクをじかに読み書きする: 1 度だけ答えない、いつも答えない、エラーを言う、待っているときに抜く、リセットしてももどらない
#   files    ディスクの上の ext4 (aios では root) に書いているとき、ときどき答えない: なくなるものはないか、ほかの人は止まらないか
#   cable    USB 3 のポートの、つながりだけが切れる (SS.Inactive: warm reset でしかもどらない): 装置は抜けていないので、同じディスクの
#            まま。だれもいないポートと、もどらないポートも。root の ext4 に書いているときも (cablefs)。xHCI だけ。AIOS_QEMU に、
#            test/qemu-inactive.patch をあてた QEMU が要る (aarch64 のものも、同じところに)
#   ports    ハブのポートが雑音で止まる、だまる、電気の流しすぎで切れる、つなぎなおされる: キーボードとディスクは、そのまま使えるか
#            (電気の切れたキーボードは、数えなおして)。ルートのポートの電気が切れるのも。QEMU は cable と同じもの
#   sshub    raw、files、cable、cablefs と power を、USB 3 のハブの下のハブ (10 Gbps のもの) につないだディスクで。QEMU は、cable のものに、
#            test/qemu-ss-hub.patch もあてたもの
#   power    root の ext4 に書いているとき、電気ごと切れて、ディスクの中のキャッシュ (flush していない書き) が、ところどころ消える:
#            fsync できたと言ったものは、みなあって、ファイルシステムは、ジャーナルを当てれば正しいか。QEMU は cable と同じもの
#   parallel コマンドを並べて出すディスク (usb-uas と scsi-hd。aios.uas=1): どの答えも 5 ms おくれるディスクで、8 人の読み書きは 1 人の何倍か、
#            エラーになる読みがまじっても、ほかの人の中身は合っているか。xhci と言えば、同じものを usb-storage で (くらべるため)
#            名前に、ディスクのつなぎかた uas を足すと、raw、files、cable、cablefs と power も、usb-uas のディスクで。QEMU に test/qemu-uas.patch
#            もあてると、uasalt (ほんものの箱のように、UAS が alternate setting の 1)、uasbad と uasmute (UAS だと言うのに、転送がことわられる、
#            答えない: Bulk-Only にもどる) も
#   python3 test/deadusb.py KERNEL [raw] [files] [cable] [cablefs] [ports] [power] [parallel] [xhci] [ehci] [hub] [sshub] [uas] [uasalt] [uasbad] [uasmute]
#                                    KERNEL は Image (aarch64) か ELF (x86_64)。名前がなければみな (同時に。AIOS_QEMU がなければ cable のほか)
#   python3 test/deadusb.py linux:VMLINUZ:MODULES_DIR ...                手本の Linux (initramfs で)
#     AIOS_SHOW=1 で、カーネルの言ったことも。AIOS_SEED で files の答えないところが変わる
# しくじった数を終了コードで
import concurrent.futures
import glob
import gzip
import json
import os
import random
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
top = os.path.dirname(here)
out = os.path.join(top, "build", "deadusb-%d" % os.getpid())
prog = "deadusb"  # /init にするもの (dropcache.py は自分のものに)
MB = 1 << 20
ROOT = "16M"
READ, WRITE, FLUSH = 0, 1, 3
MODS = "crc16 mbcache jbd2 ext4 scsi_common scsi_mod sd_mod usb-common usbcore xhci-hcd xhci-pci ehci-hcd ehci-pci usb-storage".split()


class Disk:
    """NBD のサーバー (newstyle の固定のもの。1 つの相手)。log に (時刻, 種類, 番地)"""

    def __init__(self, path, f, rule, stall):
        self.log, self.f, self.rule, self.stall, self.seen = [], f, rule, stall, {}
        self.late = 0  # 答えなかったもののうち、いちばん遅く答えたのは、stall より何秒あとか (この箱が忙しいと)
        self.cache, self.lock = [], threading.Lock()  # flush していない書き: (番地, 前の中身, 中身)
        self.s = socket.socket(socket.AF_UNIX)
        self.s.bind(path)
        self.s.listen(1)
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        try:
            self.serve(self.s.accept()[0])
        except OSError:  # QEMU が終わった
            pass

    def serve(self, c):
        r = c.makefile("rb")
        c.sendall(b"NBDMAGICIHAVEOPT" + struct.pack(">H", 3))
        r.read(4)
        while True:
            h = r.read(16)
            if len(h) < 16:
                return
            _, opt, n = struct.unpack(">QII", h)
            r.read(n)
            rep = lambda t, d=b"": c.sendall(struct.pack(">QIII", 0x3E889045565A9, opt, t, len(d)) + d)
            if opt in (6, 7):  # INFO, GO
                rep(3, struct.pack(">HQH", 0, os.path.getsize(self.f), 1 | 4))  # HAS_FLAGS, SEND_FLUSH
                rep(1)
                if opt == 7:
                    break
            else:
                rep(0x80000001)
        with open(self.f, "r+b", buffering=0) as d:
            while True:
                h = r.read(28)
                if len(h) < 28:
                    return
                _, _, typ, handle, off, n = struct.unpack(">IHHQQI", h)
                data = r.read(n) if typ == WRITE else b""
                self.log.append((time.time(), typ, off))
                k = (typ, off // MB)
                self.seen[k] = self.seen.get(k, 0) + 1
                what, came = self.rule(self, typ, off // MB, self.seen[k]), time.time()
                self.what = what
                if what == "stall":
                    time.sleep(self.stall)
                with self.lock:
                    d.seek(off)
                    if typ == WRITE and what != "error":
                        old = d.read(n)
                        d.seek(off)
                        d.write(data)
                        self.cache.append((off, old, data))
                    elif typ == READ:
                        data = d.read(n)
                    elif typ == FLUSH and what != "error":
                        self.cache = []
                if typ != READ or what == "error":
                    data = b""
                c.sendall(struct.pack(">IIQ", 0x67446698, 5 if what == "error" else 0, handle) + data)
                if what == "stall":
                    self.late = max(self.late, time.time() - came - self.stall)

    def power(self, r=None):
        """電気が切れた: flush していない書きは、消えるか (r があれば、ところどころ) 残るか。消えた数"""
        with self.lock, open(self.f, "r+b", buffering=0) as d:
            keep = [r is not None and r.random() < 0.5 for _ in self.cache]
            for off, old, _ in reversed(self.cache):
                d.seek(off)
                d.write(old)
            for k, (off, _, new) in zip(keep, self.cache):
                if k:
                    d.seek(off)
                    d.write(new)
            self.cache = []
            return keep.count(False)

    def count(self, typ, mb):
        return self.seen.get((typ, mb), 0)


def qemu(arch):
    mine = os.environ.get("AIOS_QEMU")
    return os.path.join(os.path.dirname(mine), "qemu-system-" + arch) if mine else "qemu-system-" + arch


def raw_rule(d, typ, mb, nth):
    if (typ, mb) in ((READ, 3), (READ, 7)) or nth == 1 and (typ, mb) in ((READ, 1), (WRITE, 2), (READ, 9), (READ, 10)):
        return "stall"
    if typ == FLUSH and d.count(WRITE, 6) and not getattr(d, "flushed", 0):
        d.flushed = 1
        return "stall"
    if (typ, mb) == (READ, 4) or nth == 1 and (typ, mb) in ((READ, 5), (WRITE, 8)):
        return "error"


# ハブと、その n 番のポート (なければルートのポート)
HUBS = {"hub": ["-device", "usb-hub,bus=hc.0,port=1,id=hub"], "sshub": ["-device", "usb-ss-hub,bus=hc.0,port=1,id=top", "-device", "usb-ss-hub,bus=hc.0,port=1.4,id=hub,ssp=on"]}


# aios.uas=1 で起こすもの: ふつうの QEMU の usb-uas と、test/qemu-uas.patch の、UAS が alternate setting の 1 のもの (ほんものの箱のように) と、
# UAS だと言うのに、転送がことわられるもの、答えないもの (Bulk-Only にもどる)
UAS = {"uas": [], "uasalt": ["-global", "usb-uas.bot=on"], "uasbad": ["-global", "usb-storage.uas=1"], "uasmute": ["-global", "usb-storage.uas=2"]}


def port(hc, n):
    return {"hub": "1.%d", "sshub": "1.4.%d"}.get(hc, "%d") % n


class Machine:
    def __init__(self, kernel, name, hc, disk_args, more="", usb_root=False):
        self.log = os.path.join(out, name + ".log")
        linux = kernel.startswith("linux:")
        path = kernel.split(":")[1] if linux else kernel
        head = open(path, "rb").read(64)
        arm = head[:4] != b"\x7fELF" or head[18] == 183
        hvf, kvm = sys.platform == "darwin", os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
        if arm:
            q = [qemu("aarch64"), "-global", "virtio-mmio.force-legacy=false", "-M", "virt", "-accel", "hvf" if hvf else "tcg", "-cpu", "host" if hvf else "max"]
        else:
            q = [qemu("x86_64"), "-M", "q35,i8042=off", "-accel", kvm, "-cpu", "host" if kvm == "kvm" else "max"]
        self.qmp = os.path.join("/tmp", "%s-%d-%s.qmp" % (prog, os.getpid(), name))
        q += ["-smp", "2", "-m", os.environ.get("AIOS_MEM", "512M"), "-display", "none", "-serial", "file:" + self.log, "-no-reboot", "-qmp", "unix:%s,server=on,wait=off" % self.qmp, "-kernel", path]
        console = "console=" + ("ttyAMA0" if arm else "ttyS0")
        if linux:
            q += ["-initrd", initrd(kernel.split(":")[2], arm), "-append", console + " panic=1 loglevel=7 rdinit=/init" + more]
        elif usb_root:
            q += ["-append", "root=/dev/sda rw init=/init panic=1 " + console + more]
        else:
            q += ["-append", "root=/dev/vda rw init=/init panic=1 aios.disks=all " + console + more, "-drive", "file=%s,if=none,format=raw,snapshot=on,id=r" % root(arm), "-device", "virtio-blk-%s,drive=r" % ("device" if arm else "pci")]
        if hc in UAS:
            q[q.index("-append") + 1] += " aios.uas=1"
            q += UAS[hc]
        q += ["-device", {"ehci": "usb-ehci"}.get(hc, "qemu-xhci") + ",id=hc", *HUBS.get(hc, []), *disk_args]
        self.at = "/machine/peripheral/" + ("hub" if hc == "sshub" else "hc/xhci-core")
        open(self.log, "w").close()
        # ルートに書いたもの (snapshot) はメモリに: 外のディスクが遅いと、ルートの人の待ちに見える
        env = dict(os.environ, TMPDIR="/dev/shm") if os.path.isdir("/dev/shm") else None
        self.p = subprocess.Popen(q, stdin=subprocess.DEVNULL, env=env)

    def monitor(self, cmd, **args):
        s = socket.socket(socket.AF_UNIX)
        s.connect(self.qmp)
        f = s.makefile("rwb", buffering=0)
        f.readline()
        for c in ({"execute": "qmp_capabilities"}, {"execute": cmd, "arguments": args}):
            f.write(json.dumps(c).encode() + b"\n")
            while b'"return"' not in (l := f.readline()) and b'"error"' not in l and l:
                pass
        s.close()
        return l.decode()

    def plug(self, hc, drive, i, **more):
        """ディスクをつなぐ (usb-uas は、ディスクをのせてから、USB につながる)"""
        r = self.monitor("device_add", driver="usb-uas" if hc in ("uas", "uasalt") else "usb-storage", bus="hc.0", id=i, **({} if hc in ("uas", "uasalt") else {"drive": drive}), **more)
        if hc in ("uas", "uasalt"):
            self.monitor("device_add", driver="scsi-hd", drive=drive, bus=i + ".0", id=i + "-disk")
            self.monitor("qom-set", path="/machine/peripheral/" + i, property="attached", value=True)
        return r

    def cut(self, n):
        """USB 3 の n 番のポートのつながりを切る (qemu-inactive.patch と qemu-ss-hub.patch: +0x100 は空、+0x200 は warm reset でももどらない)"""
        return self.monitor("qom-set", path=self.at, property="inactive", value=n)

    def glitch(self, n):
        """ハブのポートをおかしくする (qemu-inactive.patch の usb-hub の glitch)"""
        return self.monitor("qom-set", path="/machine/peripheral/hub", property="glitch", value=n)

    def resets(self):
        """これまでの hot reset と warm reset の数"""
        n = json.loads(self.monitor("qom-get", path=self.at, property="inactive"))["return"]
        return n & 0xffff, n >> 16

    def text(self):
        return open(self.log, "rb").read().replace(b"\r", b"").decode(errors="replace")

    def wait(self, limit, each=lambda: None):
        end = time.time() + limit
        while time.time() < end and self.p.poll() is None and prog + ": done" not in self.text():
            each()
            time.sleep(0.05)
        try:
            self.p.wait(3)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait()
        if os.path.exists(self.qmp):
            os.unlink(self.qmp)
        return self.text()


def init(arm):
    to = os.path.join(out, "init-" + ("arm" if arm else "x86"))
    if not os.path.exists(to):
        zig = sorted(glob.glob(os.path.join(os.environ.get("AIOS_ZIG", os.path.join(top, "build", "zig")), "*", "zig")))
        cc = [zig[-1], "cc", "-target", ("aarch64" if arm else "x86_64") + "-linux-musl"] if zig else ["aarch64-linux-gnu-gcc" if arm else "gcc"]
        subprocess.run(cc + ["-O2", "-static", "-w", "-s", "-o", to, os.path.join(here, prog + ".c")], check=True)
    return to


ENV = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")


def tree(arm):
    d = os.path.join(out, "root")
    if os.path.exists(d):
        return d
    for n in ("dev", "proc", "sys", "tmp", "run", "mods"):
        os.makedirs(os.path.join(d, n))
    shutil.copy(init(arm), os.path.join(d, "init"))
    return d


def root(arm):
    to = os.path.join(out, "root-" + ("arm" if arm else "x86"))
    if not os.path.exists(to):
        subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree(arm), to, ROOT], check=True, env=ENV, stderr=subprocess.DEVNULL)
    return to


def initrd(mods, arm):
    to = os.path.join(out, "initrd")
    if not os.path.exists(to):
        d, names = tree(arm), []
        for m in MODS:
            for f in glob.glob(os.path.join(mods, "**", m + ".ko*"), recursive=True):
                data = open(f, "rb").read()
                open(os.path.join(d, "mods", m + ".ko"), "wb").write(gzip.decompress(data) if f.endswith(".gz") else data)
                names.append("/mods/%s.ko\n" % m)
        open(os.path.join(d, "mods", "list"), "w").writelines(names)
        subprocess.run("find . | cpio -o -H newc -R 0:0 2>/dev/null > ../initrd", shell=True, cwd=d, check=True)
    return to


def stick(hc, drive, i, at=None, more=""):
    """ディスク 1 つの -device (hc が uas なら、usb-uas の下の scsi-hd)。シリアル番号は -global で"""
    more += ",port=" + at if at else ""
    if hc in ("uas", "uasalt"):
        return ["-device", "usb-uas,bus=hc.0,id=%s%s" % (i, more), "-device", "scsi-hd,drive=%s,bus=%s.0,id=%s-disk" % (drive, i, i)]
    return ["-device", "usb-storage,drive=%s,bus=hc.0,id=%s%s" % (drive, i, more)]


def usb(sock, hc, serial=False):
    named = ["-global", "usb-storage.serial=ONE", "-global", "usb-uas.serial=ONE"] if serial else []
    return ["-blockdev", "driver=nbd,node-name=d,server.type=unix,server.path=" + sock, *stick(hc, "d", "u", port(hc, 1) if hc in HUBS else None), *named]


def tell(name, text, bad):
    print("%s %s%s" % ("FAIL" if bad else "ok", name, "".join("\n    " + b for b in bad)), flush=True)
    if bad or os.environ.get("AIOS_SHOW"):
        print("\n".join("      " + l for l in text.split("\n") if re.search(r"deadusb|usb|sd |sda|I/O|scsi|panick", l)), flush=True)
    return bool(bad)


def raw(kernel, hc):
    linux = kernel.startswith("linux:")
    f, sock = os.path.join(out, "disk-" + hc), "/tmp/deadusb-%d-raw-%s" % (os.getpid(), hc)
    with open(f, "wb") as d:
        d.write(b"".join(struct.pack("<I", s) + b"\0" * 508 for s in range(16 * 2048)))
    disk = Disk(sock, f, raw_rule, 2.6)
    sock2 = sock + "-2"
    Disk(sock2, f, lambda d, typ, mb, nth: "stall" if nth > 1 else None, 8)  # はじめの 1 度は、QEMU がディスクの形を見るもの
    m = Machine(kernel, "raw-" + hc, hc, [*usb(sock, hc), "-blockdev", "driver=nbd,node-name=d2,server.type=unix,server.path=" + sock2])
    state = {}

    def each():  # 7 MiB の読みが来たら抜いて、2 秒あとに、またつなぐ
        if disk.count(READ, 7) and "del" not in state:
            state["del"] = time.time()
            if hc == "sshub":  # ほんとうに抜いたときのように、つながりが切れてから、ポートが空く (warm reset はいらない)
                state["resets"] = m.resets()
                m.cut(0x801)
                time.sleep(0.5)
                state["after"] = m.resets()
            if hc in ("uas", "uasalt"):  # 答えを待っている usb-uas をそのまま消すと、QEMU が自分の assert で終わる
                m.monitor("qom-set", path="/machine/peripheral/u", property="attached", value=False)
            m.monitor("device_del", id="u")
        if "del" in state and "add" not in state and time.time() > state["del"] + 4:
            state["add"] = m.plug(hc, "d", "u2", **({"port": port(hc, 2)} if hc in HUBS else {}))
        if "two" not in state and "two more, please" in m.text():
            state["two"] = m.plug(hc, "d2", "u3")
            time.sleep(0.5)
            m.monitor("device_add", driver="usb-kbd", bus="hc.0", id="k")

    text = m.wait(int(os.environ.get("AIOS_LIMIT", "90")), each)
    os.unlink(sock)
    os.unlink(sock2)
    want = [
        ("plain read", "ok", 500, None),
        ("read, no answer once", "ok", 4000, (READ, 1, 2)),
        ("write, no answer once", "ok", 4000, (WRITE, 2, 2)),
        ("read it back", "ok", 500, None),
        ("flush, no answer once", "ok", 4000, None),
        ("read, error once", "ok", 500, (READ, 5, 2)),
        ("write, error once", "ok", 500, (WRITE, 8, 2)),
        ("read, always an error", "I/O error", 1000, (READ, 4, 6)),
        ("read, never an answer", "I/O error", 60000 if linux else 20000, (READ, 3, 6)),
        ("plain read after it", "ok", 1000, None),
        ("read, unplugged while waiting", "No such device" if linux else "I/O error", 4000, None),  # Linux も、O_DIRECT でなければ EIO
        ("read after the unplug", "ok SHORT", 100, None),
        ("read from the new disk", "ok", 1000, None),
        ("a keyboard, next to a disk that does not answer", "ok", 3000, None),
    ]
    if not linux:
        want += [("read, one more reset", "ok", 6000, (READ, 9, 2)), ("read, lost after the resets", "I/O error", 12000, (READ, 10, 1)), ("read from the disk that came back", "ok", 1000, None)]
    bad = []
    for name, r, ms, n in want:
        g = re.search(r"deadusb: %s: (.*) in (\d+) ms" % re.escape(name), text)
        if not g or g.group(1) != r or int(g.group(2)) > ms:
            bad.append("%s: %s (want %s within %d ms)" % (name, g.group(0)[9:] if g else "nothing", r, ms))
        if n and disk.count(*n[:2]) != n[2]:
            bad.append("%s: the disk saw it %d times (want %d)" % (name, disk.count(*n[:2]), n[2]))
    for l in ("timeout 1 s\n", "state running\n", "the disk went away: yes", "a new disk: yes", *([] if linux else ["it came back as another disk: yes"]), "done"):
        if "deadusb: " + l not in text:
            bad.append("no line: " + l.strip())
    if hc == "sshub" and state.get("resets") != state.get("after", 0):
        bad.append("unplugged: (hot, warm) resets %s, then %s" % (state.get("resets"), state.get("after")))
    return tell("raw " + hc, text, bad + place(hc, text))


def place(hc, text):
    """USB 3 のハブの下のハブのディスクは、その場所に、その速さで。UAS は、使ったか、使えずに Bulk-Only にもどったか"""
    g = re.search(r"deadusb: at (.*) Mb/s", text)
    if hc in UAS and ("using usb-storage instead" in text) != (hc in ("uasbad", "uasmute")) or hc in UAS and not re.search(r"scsi host\d+: uas 2-\d", text):
        return ["not by uas"] if hc in ("uas", "uasalt") else ["did not turn to usb-storage"]
    return ["the disk is at %s" % (g.group(1) if g else "nowhere")] if hc == "sshub" and (not g or g.group(1) != "2-1.4.1, 10000") else []


def files(kernel, hc, cut=False):
    hc, bus = hc + "-cut" * cut, hc
    f, sock = os.path.join(out, "fs-" + hc), "/tmp/deadusb-%d-files-%s" % (os.getpid(), hc)
    linux = kernel.startswith("linux:")
    arm = linux or os.path.exists(os.path.join(out, "root-arm"))
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", *([] if linux else ["-d", tree(arm)]), f, "48M"], check=True, env=ENV, stderr=subprocess.DEVNULL)
    r = random.Random(int(os.environ.get("AIOS_SEED", "1")))

    def rule(d, typ, mb, nth):
        n = len(d.log)
        if cut or one and typ == FLUSH:
            return None
        if "deadusb: timeout" in (m.text() if not d.stalls else "deadusb: timeout") and n >= d.next and d.stalls < 8 and time.time() > d.quiet:  # ときどき 1 度だけ
            d.next, d.stalls = n + r.randrange(20, 90), d.stalls + 1
            d.quiet = time.time() + d.stall + 0.3 if one else 0
            return "silent" if one else "stall"

    # ふつうの QEMU の usb-uas は、ディスクに 2 つ以上たのんでいるときにリセットすると、もうないものに触る (test/qemu-uas.patch でなおる):
    # 黙るのは 1 つだけ (flush は、QEMU の中でほかの flush も待たせるので、黙らない) で、ほかのものには (そのあいだにみな終わらないように、すこしおくれて) 答える
    one = bus == "uas" and not os.environ.get("AIOS_QEMU")
    disk = (Slow if one else Disk)(sock, f, rule, 4.2 if linux else 3.6)
    disk.stalls = disk.next = disk.quiet = 0
    disk.delay = 0.05
    m = Machine(kernel, "files-" + hc, bus, usb(sock, bus, True), " deadusb.files" + "=long" * cut, not linux)

    def each():  # 書いているあいだ、つながりを何度も切る
        if cut and "deadusb: timeout" in m.text() and time.time() > disk.next and "deadusb: files" not in m.text():
            disk.next, disk.stalls = time.time() + r.uniform(0.3, 1.5), disk.stalls + 1
            m.cut(1)

    text = m.wait(int(os.environ.get("AIOS_LIMIT", "90")), each)
    os.unlink(sock)
    bad = place(bus, text) + ([] if "deadusb: files: 0 failed" in text else ["the guest saw an error"])
    if disk.stalls < (2 if one else 4):
        bad.append("only %d %s" % (disk.stalls, "cuts" if cut else "requests got no answer"))
    gap = re.search(r"the others waited (\d+) ms", text)
    # 時間切れから、サーバーが答えるまでは、QEMU が止まっている (このファイルのはじめ)。答えの遅れた分は、カーネルのせいではない
    if not gap or int(gap.group(1)) > 2000 + disk.late * 1000:
        bad.append("another process stood still for %s ms (the server was %d ms late)" % (gap.group(1) if gap else "?", disk.late * 1000))
    c = subprocess.run(["e2fsck", "-fn", f], env=ENV, capture_output=True, text=True)
    if c.returncode:
        bad.append("e2fsck: " + c.stdout[-300:])
    cat = subprocess.run(["debugfs", "-R", "rdump %s %s" % ("/" if linux else "/w", tree_out(hc)), f], env=ENV, capture_output=True, text=True)
    for p in range(4):
        for i in range(40):
            q = os.path.join(out, "dump-" + hc, *([] if linux else ["w"]), "f%d-%d" % (p, i))
            if not os.path.exists(q) or open(q, "rb").read() != bytes([97 + (p * 40 + i) % 26]) * ((i % 8 + 1) << 13):
                bad.append("f%d-%d is wrong" % (p, i))
    return tell("files %s (%d %s, the others waited %s ms)" % (hc, disk.stalls, "cuts" if cut else "requests without an answer", gap.group(1) if gap else "?"), text, bad[:5])


def cable(kernel, hc):
    linux = kernel.startswith("linux:")
    f = os.path.join(out, "disk-cable-" + hc)
    with open(f, "wb") as d:
        d.write(b"".join(struct.pack("<I", s) + b"\0" * 508 for s in range(16 * 2048)))
    m = Machine(kernel, "cable-" + hc, hc, ["-blockdev", "driver=file,node-name=d,filename=" + f, *stick(hc, "d", "u", port(hc, 1), ",serial=ONE"),
                                      "-blockdev", "driver=file,node-name=d2,read-only=on,locking=off,filename=" + f], " deadusb.cable")
    done, n = set(), {}

    def each():
        new = [c for c in re.findall(r"deadusb: cut: (\w+)", m.text()) if c not in done]
        for c in new:
            done.add(c)
            n[c] = m.resets()
            if c == "idle":
                m.cut(1)
            elif c in ("busy", "twice"):
                time.sleep(1)
                m.cut(1)
                if c == "twice":  # もどしているところ (20 ms を 5 回待つので、warm reset のあとまで。ハブの warm reset は、ほんもののように 60 ms かかる)
                    for _ in range(3):
                        time.sleep(0.25 if hc == "sshub" else 0.12)
                        m.cut(1)
            elif c == "empty":
                m.cut(0x102)
                time.sleep(1)
                m.plug(hc, "d2", "u2", port=port(hc, 2), serial="TWO")
            elif c == "dead":
                m.cut(0x201)
            elif c == "mended":
                m.cut(0)
                m.monitor("device_del", id="u")
                time.sleep(0.5)
                m.plug(hc, "d", "u3", port=port(hc, 1), serial="ONE")

    text = m.wait(int(os.environ.get("AIOS_LIMIT", "90")), each)
    bad = ["no line: " + l for l in ("still the same disk: yes", "a disk in the port that was cut: yes", "the disk went away: yes", "a new disk: yes", "done") if "deadusb: %s\n" % l not in text]
    for name, r, ms in (("read, cut while idle", "ok", 500), ("write after it", "ok", 500), ("read it back", "ok", 500), ("read, cut for good", "I/O error", 15000)):
        g = re.search(r"deadusb: %s: (.*) in (\d+) ms" % name, text)
        if not g or g.group(1) not in (r, "No such device" if linux else r) or int(g.group(2)) > ms:
            bad.append("%s: %s (want %s within %d ms)" % (name, g.group(0)[9:] if g else "nothing", r, ms))
    for how, ms in (("once", 3000), ("twice", 4000)):
        g = re.search(r"deadusb: reads, cut %s: (\d+) bad, the longest (\d+) ms" % how, text)
        if not g or int(g.group(1)) or int(g.group(2)) > ms:
            bad.append("reads, cut %s: %s" % (how, g.group(0)[9:] if g else "nothing"))
    if "busy" in n and (n["busy"][0] != n["idle"][0] or n["busy"][1] != n["idle"][1] + 1):
        bad.append("one cut: (hot, warm) resets %s, then %s" % (n["idle"], n["busy"]))
    return tell("cable %s (hot, warm) resets %s" % (hc, ", ".join("%s %s" % x for x in n.items())), text, bad + place(hc, text))


def cablefs(kernel, hc):
    return files(kernel, hc, True)


def ports(kernel, hc):
    f, f2, sock = os.path.join(out, "disk-ports"), os.path.join(out, "disk-ports2"), "/tmp/deadusb-%d-ports" % os.getpid()
    for x in (f, f2):
        with open(x, "wb") as d:
            d.write(b"".join(struct.pack("<I", s) + b"\0" * 508 for s in range(16 * 2048)))
    disk = Disk(sock, f, lambda *a: None, 0)
    m = Machine(kernel, "ports", hc, ["-device", "usb-hub,bus=hc.0,port=1,id=hub,port-power=on", "-device", "usb-kbd,bus=hc.0,port=1.1",
                                      "-blockdev", "driver=nbd,node-name=d,server.type=unix,server.path=" + sock, "-device", "usb-storage,drive=d,bus=hc.0,port=1.2,serial=ONE",
                                      "-blockdev", "driver=file,node-name=d2,filename=" + f2, "-device", "usb-storage,drive=d2,bus=hc.0,port=2,serial=TWO"], " deadusb.ports")
    done, lost = 0, []

    def each():
        nonlocal done
        for what, x in re.findall(r"deadusb: do: (\w+) (\w+)\n", m.text())[done:]:
            done += 1
            if what == "key":
                m.monitor("send-key", keys=[{"type": "qcode", "data": x}], **{"hold-time": 60})
            elif what == "root":
                m.cut(int(x, 16))
            else:
                if int(x, 16) & 0xa0f == 0x802:
                    lost.append(disk.power())
                m.glitch(int(x, 16))

    text = m.wait(int(os.environ.get("AIOS_LIMIT", "90")), each)
    os.unlink(sock)
    want = [("a key", "ok"), ("a key after the port was disabled", "ok"), ("a key after errors for a second", "ok"), ("the old keyboard, after its power was cut", "No such device"), ("the new keyboard", "ok"),
            ("still the same disks", "yes")]
    want += [(w, "I/O error" if w == "fsync, the writes are lost" else "ok") for w in (
        "read", "read after the port was disabled", "write", "fsync", "read, plugged again", "fsync, nothing was lost", "read, plugged again with writes in its cache", "fsync, the writes are lost",
        "write it again", "fsync of that", "read the other disk", "read the other disk, after its power was cut")]
    bad = []
    for name, r in want:
        g = re.search(r"deadusb: %s: (.*?)(?: in (\d+) ms)?\n" % re.escape(name), text)
        if not g or g.group(1) != r or int(g.group(2) or 0) > 3000:
            bad.append("%s (want %s)" % (g.group(0)[9:-1] if g else name + ": nothing", r))
    data = open(f, "rb").read()
    bad += ["the write at %d MiB is not on the disk" % mb for mb in (2, 3) if struct.unpack_from("<I", data, mb * MB + 4)[0] != 0x5a5a0000 + mb]
    if lost != [0, 1]:
        bad.append("the disk lost %s writes (want 0, then 1)" % lost)
    return tell("ports", text, bad)


def power(kernel, hc):
    r, bad, text, said = random.Random(int(os.environ.get("AIOS_SEED", "1"))), [], "", []
    for n in range(int(os.environ.get("AIOS_ROUNDS", "5"))):
        name = "power-%s-%d" % (hc, n)
        f, sock = os.path.join(out, name), "/tmp/deadusb-%d-%s" % (os.getpid(), name)
        subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree(os.path.exists(os.path.join(out, "root-arm"))), f, "64M"], check=True, env=ENV, stderr=subprocess.DEVNULL)
        disk = Disk(sock, f, lambda *a: None, 0)
        disk.next, disk.cuts = 0, []
        m = Machine(kernel, name, hc, usb(sock, hc, True), " deadusb.files=power", True)

        def each():
            if "deadusb: timeout" in m.text() and "deadusb: kept" not in m.text():
                disk.next = disk.next or time.time() + r.uniform(0.5, 2)
                if time.time() > disk.next:
                    # (先につながりを切る: そのあとの書きは届かない)
                    disk.next = time.time() + r.uniform(0.3, 1.5)
                    m.cut(0x101)
                    disk.cuts.append(disk.power(r))

        text = m.wait(int(os.environ.get("AIOS_LIMIT", "90")), each)
        os.unlink(sock)
        kept = {int(p): int(k) for p, k in re.findall(r"deadusb: kept (\d) (\d+)", text)}
        if "deadusb: files: 0 failed" not in text or len(kept) != 4 or not disk.cuts:
            bad.append("round %d: the guest did not finish" % n)
        # 消えた書きがあれば、だれかの fsync がしくじったはず
        if any(disk.cuts) and "to the end" in text:
            bad.append("round %d: %s writes were lost, and nobody was told" % (n, disk.cuts))
        subprocess.run(["e2fsck", "-y", "-E", "journal_only", f], env=ENV, capture_output=True)
        c = subprocess.run(["e2fsck", "-fn", f], env=ENV, capture_output=True, text=True)
        if c.returncode:
            bad.append("round %d: e2fsck: %s" % (n, c.stdout[-300:]))
        subprocess.run(["debugfs", "-R", "rdump /w %s" % tree_out(name), f], env=ENV, capture_output=True)
        for p, k in kept.items():
            for i in range(k):
                q = os.path.join(out, "dump-" + name, "w", "f%d-%d" % (p, i))
                if not os.path.exists(q) or open(q, "rb").read() != bytes([97 + (p * 40 + i) % 26]) * ((i % 8 + 1) << 10):
                    bad.append("round %d: f%d-%d was synced, and is wrong" % (n, p, i))
        said.append("%d files, %s lost" % (sum(kept.values()), "+".join(map(str, disk.cuts))))
        if bad:
            break
    return tell("power %s (%s)" % (hc, "; ".join(said)), text, bad[:5])


class Slow(Disk):
    """どの要求の答えも delay 秒あとの NBD (並べて来たものは、並べて。"silent" は stall 秒あと)"""

    def serve(self, c):
        self.most, self.out = 0, []
        send, wake = c.sendall, threading.Condition()

        def later():
            while True:
                with wake:
                    while not self.out:
                        wake.wait()
                    left = self.out[0][0] - time.time()
                    if left > 0 and wake.wait(left) and self.out[0][0] > time.time():
                        continue
                    data = self.out[0][1]
                try:
                    send(data)
                except OSError:  # QEMU が終わった
                    return
                with wake:
                    self.out.remove(next(x for x in self.out if x[1] is data))

        threading.Thread(target=later, daemon=True).start()

        class Late:
            """答えだけを、あとから"""
            def makefile(_, how):
                return c.makefile(how)

            def sendall(_, data):
                if data[:4] != struct.pack(">I", 0x67446698):
                    return send(data)
                with wake:
                    self.out.append((time.time() + (self.stall if self.what == "silent" else self.delay), data))
                    self.out.sort(key=lambda x: x[0])
                    self.most = max(self.most, len(self.out))
                    wake.notify()

        super().serve(Late())


def parallel(kernel, hc):
    f, sock = os.path.join(out, "disk-parallel-" + hc), "/tmp/deadusb-%d-parallel-%s" % (os.getpid(), hc)
    with open(f, "wb") as d:
        d.write(b"".join(struct.pack("<I", s) + b"\0" * 508 for s in range(20 * 2048)))
    disk = Slow(sock, f, lambda d, typ, mb, nth: "error" if (typ, mb) == (READ, 4) else "silent" if (typ, mb, nth) == (READ, 18, 1) else None, 3)
    disk.delay = 0.005
    m = Machine(kernel, "parallel-" + hc, hc, usb(sock, hc), " deadusb.uas")
    text = m.wait(int(os.environ.get("AIOS_LIMIT", "90")))
    os.unlink(sock)
    get = lambda how: [int(x) for x in (re.search(how, text) or [0, -1, -1, -1]).groups()] if re.search(how, text) else [-1] * 3
    r, w, e, many = get(r"reads by 1: (\d+), by 8: (\d+), (\d+) bad"), get(r"writes by 1: (\d+), by 8: (\d+), (\d+) bad"), get(r"reads with errors: (\d+), (\d+) bad"), get(r"reads by 32: (\d+), (\d+) bad")
    rest = get(r"reads beside a silent one: (\d+), (\d+) bad")
    bad = ["%s: %s bad" % (n, x) for n, x in (("reads", r[2]), ("writes", w[2]), ("reads with errors", e[1]), ("reads by 32", many[1]), ("reads beside a silent one", rest[1])) if x]
    bad += ["no line: " + l for l in ("errors among others: yes", "the silent one: 4096, right", "done") if "deadusb: " + l not in text]
    if hc in ("uas", "uasalt"):
        bad += ["%s: %d by 1, %d by 8" % (n, *x[:2]) for n, x in (("reads", r), ("writes", w)) if x[1] < 3 * x[0]]
        if "driver uas, queue_depth 14\n" not in text or disk.most < 8:
            bad.append("not uas (%d requests at once)" % disk.most)
    return tell("parallel %s (4 KiB and 64 KiB reads in 2 s: %d by 1, %d by 8; writes %d, %d; %d requests at once)" % (hc, *r[:2], *w[:2], disk.most), text, bad)


def tree_out(hc):
    d = os.path.join(out, "dump-" + hc)
    os.makedirs(d)
    return d


def main():
    kernel, names = sys.argv[1], sys.argv[2:]
    os.makedirs(out)
    if kernel.startswith("linux:"):
        initrd(kernel.split(":")[2], True)
    else:
        root(open(kernel, "rb").read(64)[:4] != b"\x7fELF" or open(kernel, "rb").read(64)[18] == 183)
    picked = lambda *of: set(of) & set(names) or set(of)
    kinds = picked("raw", "files", "cable", "cablefs", "ports", "power", "parallel")
    hcs = picked("xhci", "ehci", "hub", "sshub", *UAS)
    jobs = [(t, hc) for t in (raw, files) for hc in ("xhci", "ehci", "hub") if t.__name__ in kinds and hc in hcs]
    more = [t for t in (cable, cablefs, ports, power) if t.__name__ in kinds and (os.environ.get("AIOS_QEMU") or t.__name__ in names)]
    jobs += [(t, "xhci") for t in more if "xhci" in hcs]
    if "sshub" in names:
        jobs += [(t, "sshub") for t in (raw, files, *more) if t.__name__ in kinds and t != ports]
    for hc in UAS:
        if hc in (hcs if hc == "uas" else names):
            jobs += [(t, hc) for t in (parallel, raw, files, *more) if t.__name__ in kinds and t != ports]
    if "parallel" in names and "xhci" in names:
        jobs.append((parallel, "xhci"))
    with concurrent.futures.ThreadPoolExecutor(len(jobs)) as ex:
        bad = sum(ex.map(lambda j: j[0](kernel, j[1]), jobs))
    print("deadusb: %d failed" % bad)
    if not bad:
        shutil.rmtree(out)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
