#!/usr/bin/env python3
# 答えない相手と、RST を返す相手への外向きの TCP (写しの smoltcp の give_up と、kernel/src/inet.rs の ext_sync):
#   python3 test/tcpdead.py BUSYBOX [--linux VMLINUZ MODULES]
#   使いかたは test/fragin.py と同じ (BUSYBOX は静的な x86_64 のもの。AIOS_KERNEL に ELF があればそれを)。ここが外の相手になり、
#   中の test/tcpdead.c が見たことと、外に出てきたセグメントの時刻を WANT (Linux のもの) とくらべる。--linux なら Linux で
#   8000 番台のポートは何も答えない。9000 番台はつながって、はじめの 1 文字のとおりに: Q だまる、R RST、D 中身と RST、
#   F FIN のあと RST、H ACK だけで、FIN は 75 秒あとに (FIN_WAIT2 は 60 秒で忘れるので、RST が返る)
#   しくじった数を終了コードで。Linux と同じ 131 秒を待つので 3 分ほど
import os
import re
import shutil
import subprocess
import struct
import sys
import time

sys.dont_write_bytecode = True
import fragin
from fragin import GUEST, PEER, csum

fragin.out = out = os.path.join(fragin.top, "build", "tcpdead")
INIT = r"""#!/bin/busybox sh
/bin/busybox mount -t proc proc /proc; /bin/busybox mount -t devtmpfs dev /dev 2>/dev/null
for m in $(/bin/busybox cat /modules 2>/dev/null); do /bin/busybox insmod /mod/$m; done
/bin/busybox ifconfig lo 127.0.0.1 up
/bin/busybox ifconfig eth0 10.0.9.15 netmask 255.255.255.0 up
/bin/busybox sleep 1
/bin/tcpdead
# fd のないものがあきらめるまで
/bin/busybox sleep 5
/bin/busybox poweroff -f
"""
FIN, SYN, RST, PSH, ACK = 1, 2, 4, 8, 16
# 中で見えること。「after N」の N は 15% か 1 秒まで遅くてよい (Linux の長いタイマーは目盛りがあらい)
WANT = {
    "syn": "connect=ETIMEDOUT after 131 s",
    "syn syncnt 1": "connect=ETIMEDOUT after 3 s",
    "syn syncnt 3": "connect=ETIMEDOUT after 19 s",
    "syn user timeout": "connect=ETIMEDOUT after 2.5 s",
    "syn send timeout": "connect=EINPROGRESS after 2.5 s",
    "syn nonblock": "connect=EINPROGRESS poll=1 1c after 3 s SO_ERROR=ETIMEDOUT SO_ERROR=0",
    "syn closed": "connect=EINPROGRESS",
    "quiet": "read=ETIMEDOUT after 3 s poll=2015 SO_ERROR=0 read=0 write=EPIPE",
    "reset": "read=ECONNRESET poll=2015 SO_ERROR=0 read=0 write=EPIPE",
    "data then reset": "poll=201d read=3 read=ECONNRESET read=0",
    "fin then reset": "poll=201d read=0 SO_ERROR=EPIPE read=0 write=EPIPE",
    "orphan": "",
    "orphan user timeout": "",
    "half closed": "",
}
# 外に出たもの: (ポート、種類) → はじめからの秒
SYNS = [("SYN", t) for t in (0, 1, 2, 3, 4, 5, 7, 11, 19, 35, 67)]
ASKED = [("SYN", 0), ("data", 0)]
SENT = {
    8001: SYNS[:3], 8003: SYNS[:8], 8006: SYNS, 8010: SYNS[:3], 8012: SYNS[:3], 8020: SYNS[:1], 8025: SYNS[:3],
    9001: ASKED + [("data", t) for t in (0.2, 0.6, 1.4)], 9002: ASKED, 9003: ASKED, 9004: ASKED,
    9005: ASKED + [("FIN", t) for t in (0, 0.2, 0.6, 1.4, 3, 6.2, 12.6, 25.4, 51)], 9006: ASKED + [("FIN", 1), ("RST", 75)],
    9007: ASKED + [("FIN", t) for t in (0, 0.2, 0.6, 1.4)],
}


class Peer(fragin.Wire):
    def tcp(self, sport, dport, seq, ack, flags, data=b""):
        h = struct.pack("!HHIIBBHHH", sport, dport, seq & 0xffffffff, ack & 0xffffffff, 5 << 4, flags, 60000, 0, 0)
        c = csum(PEER + GUEST + struct.pack("!BBH", 0, 6, len(h) + len(data)) + h + data)
        self.ip4(6, h[:16] + struct.pack("!H", c) + h[18:] + data)

    def serve(self, until):
        """until() まで相手をして、外に出てきたものを {ポート: [(時刻, 旗, 中身の長さ)]} で"""
        seen, i, quiet, asked, later = {}, 0, set(), set(), []
        while not until():
            if later and time.time() >= later[0][0]:
                self.tcp(*later.pop(0)[1:])
                later.sort()
            if i == len(self.got):
                time.sleep(0.005)
                continue
            t, f = self.got[i]
            i += 1
            if f[12:14] != b"\x08\x00" or f[23] != 6:
                continue
            p = f[14:14 + struct.unpack("!H", f[16:18])[0]][(f[14] & 15) * 4:]
            me, port, seq, ack, off, fl = struct.unpack("!HHIIBB", p[:14])
            d = p[(off >> 4) * 4:]
            seen.setdefault(port, []).append((t, fl, len(d)))
            if port < 9000 or port in quiet or fl & RST:
                continue
            if fl & SYN:
                self.tcp(port, me, 5000, seq + 1, SYN | ACK)
            elif d and port not in asked:
                asked.add(port)
                c, end = d[:1], seq + len(d)
                if c == b"Q":
                    quiet.add(port)
                    continue
                self.tcp(port, me, 5001, end, ACK)
                if c == b"R":
                    self.tcp(port, me, 5001, end, RST | ACK)
                elif c == b"D":
                    self.tcp(port, me, 5001, end, ACK | PSH, b"abc")
                    self.tcp(port, me, 5004, end, RST | ACK)
                elif c == b"H":
                    later.append((time.time() + 75, port, me, 5001, end + 1, FIN | ACK))
                elif c == b"F":
                    self.tcp(port, me, 5001, end, ACK | FIN)
                    later.append((time.time() + 0.2, port, me, 5002, end, RST | ACK))
                later.sort()
            elif d or fl & FIN:
                self.tcp(port, me, 5001, seq + len(d) + (fl & FIN), ACK)
        return seen


def tree(busybox, modules):
    """fragin の木から、中身だけをかえる"""
    root = fragin.tree(busybox, None, modules)
    zig = sorted(__import__("glob").glob(os.path.join(fragin.top, "build", "zig", "*", "zig")))
    cc = [zig[-1], "cc", "-target", "x86_64-linux-musl"] if zig else ["gcc"]
    subprocess.run(cc + ["-O2", "-static", "-w", "-o", os.path.join(root, "bin", "tcpdead"), os.path.join(fragin.top, "test", "tcpdead.c")], check=True)
    open(os.path.join(root, "init"), "w").write(INIT)
    os.chmod(os.path.join(root, "bin", "tcpdead"), 0o755)
    return root


def run(elf, disk, args, log):
    to = fragin.free()
    w = Peer(to)
    q = fragin.boot(elf, disk, args, log, to, w.port)
    text = lambda: open(log, errors="replace").read()
    end = time.time() + 300
    try:
        sent = w.serve(lambda: time.time() > end or q.poll() is not None)
    finally:
        q.kill()
        q.wait()
    got = dict(re.findall(r"^case ([^:\n]*): ?([^\r\n]*)", text(), re.M))
    if "tcpdead: done" not in text():
        print("\n".join(text().split("\n")[-30:]))
    return got, sent


def same(got, want):
    """数でない文字が同じで、after の秒が近いか"""
    cut = lambda s: re.split(r"after ([\d.]+) s", s or "")
    a, b = cut(got), cut(want)
    return len(a) == len(b) and all(x == y if i % 2 == 0 else close(float(x), float(y)) for i, (x, y) in enumerate(zip(a, b)))


def close(x, y):
    return y - 0.3 <= x <= y * 1.15 + 1


def main():
    a = sys.argv[1:]
    linux = a.index("--linux") if "--linux" in a else None
    vm, modules = (a[linux + 1], a[linux + 2]) if linux is not None else (None, None)
    os.makedirs(out, exist_ok=True)
    root = tree(a[0], modules)
    disk, args = fragin.pack(root, linux is not None)
    got, sent = run(vm or fragin.kernel(), disk, args, os.path.join(out, ("linux" if vm else "aios") + ".log"))
    fails = 0
    for k in sorted(set(WANT) | set(got)):
        ok = same(got.get(k), WANT.get(k))
        fails += not ok
        print("%s %s: %s%s" % ("ok  " if ok else "FAIL", k, got.get(k), "" if ok else "\n     want: %s" % WANT.get(k)))
    kind = lambda f, n: "SYN" if f & SYN else "RST" if f & RST else "FIN" if f & FIN else "data" if n else None
    for port in sorted(set(SENT) | set(sent)):
        l = sent.get(port, [])
        t0 = l[0][0] if l else 0
        g = [(kind(f, n), round(t - t0, 1)) for t, f, n in l if kind(f, n)]
        want = SENT.get(port, [])
        ok = [x[0] for x in g] == [x[0] for x in want] and all(close(x[1], y[1]) for x, y in zip(g, want))
        fails += not ok
        print("%s sent to %d: %s%s" % ("ok  " if ok else "FAIL", port, g, "" if ok else "\n     want: %s" % want))
    print("tcpdead: %d failed" % fails)
    return fails


if __name__ == "__main__":
    sys.exit(main())
