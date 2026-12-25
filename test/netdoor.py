#!/usr/bin/env python3
# 外 (eth0) から来たおかしなパケットが、中のどこに届くか (kernel/src/net.rs の sound と routed、inet.rs の ext_door、写しの
# smoltcp): フレームを自分で作って送り、受ける側 (test/netdoor.c が /init) の言うことと、返ってきた TCP を WANT とくらべる
#   python3 test/netdoor.py KERNEL [--linux [MODULES]] [--slow]
#   KERNEL は aarch64 か x86_64 のもの (aios の Image か ELF)。--linux なら Linux のもので、MODULES は lib/modules/VER
#   (virtio_net などがモジュールのとき: Alpine の linux-virt)。WANT は Linux 7.3.10 の答え。
#   --slow は、窓を 0 にしたまま黙る相手の孤児を、時間切れ (100 秒ほど) まで見る。しくじった数を終了コードで
import glob
import os
import re
import shutil
import struct
import subprocess
import sys
import time

sys.dont_write_bytecode = True
import fragin
from fragin import GMAC, GUEST, PEER, PEER6, PMAC, csum

out = os.path.join(fragin.top, "build", "netdoor")
FIN, SYN, RST, PSH, ACK = 1, 2, 4, 8, 16
SECOND, LOOP = bytes([10, 0, 9, 16]), bytes([127, 0, 0, 1])
ALL6 = bytes.fromhex("ff02" + "00" * 13 + "01")
MAPPED = bytes.fromhex("00" * 10 + "ffff7f000001")

WANT = {
    "tcp": "SYN|ACK, accepted from 10.0.9.1",
    "tcp to 127.0.0.1": "nothing",
    "tcp from 127.0.0.1": "nothing",
    "tcp from our own address": "nothing",
    "tcp to the second address": "SYN|ACK, accepted from 10.0.9.1",
    "tcp to a bound address": "SYN|ACK, accepted from 10.0.9.1",
    "tcp to the second address, another one bound": "RST|ACK",
    "tcp over IPv6 to an AF_INET listener": "RST|ACK",
    "tcp over IPv6 to an IPv6 only listener": "SYN|ACK, accepted from PEER6",
    "tcp over IPv4 to an IPv6 only listener": "RST|ACK",
    "tcp over IPv6 to a listener for both": "SYN|ACK, accepted from PEER6",
    "tcp over IPv4 to a listener for both": "SYN|ACK, accepted from ::ffff:10.0.9.1",
    "tcp over IPv6 from ::ffff:127.0.0.1": "nothing",
    "udp": "got from 10.0.9.1",
    "udp to the second address": "got from 10.0.9.1",
    "udp to the broadcast address": "got from 10.0.9.1",
    "udp to everyone": "got from 10.0.9.1",
    "udp from 127.0.0.1": "nothing",
    "udp from our own address": "nothing",
    "udp from 0.0.0.0": "nothing",
    "udp from everyone": "nothing",
    "udp to 127.0.0.1": "nothing",
    "udp to another address": "nothing",
    "udp to another machine": "nothing",
    "udp with an 8 byte IPv4 header": "nothing",
    "udp with a bad IPv4 checksum": "nothing",
    "udp to one of two, from its peer": "7001 the connected",
    "udp to one of two, from another": "7001 the open",
    "udp to one of two, the connected first, from its peer": "7002 the connected",
    "udp to one of two, the connected first, from another": "7002 the open",
    "udp to one of two, by broadcast from the peer": "7001 the open",
    "udp over IPv6": "got from PEER6",
    "udp over IPv6 from a group": "nothing",
    "udp over IPv6 from ::1": "nothing",
    "a reset with the wrong number": "ACK, still open",
    "a reset with the right number": "end Connection reset by peer",
    "connect, port unreachable": "Connection refused",
    "connect, host unreachable": "Host is unreachable",
    "connect, administratively prohibited": "Host is unreachable",
    "connect, time exceeded": "Host is unreachable",
    "connect, parameter problem": "Protocol error",
    "connect, fragmentation needed": "still trying",
    "connect, port unreachable with the wrong number": "still trying",
    "connect, port unreachable with a bad checksum": "still trying",
    "connect again with the same addresses and ports": "connected, Address not available",
    "keepalive, no answer": "2 probes, RST|ACK, end Operation timed out",
    "keepalive, answered": "5 probes, still open",
    "first numbers": "the same connection: the clock, others: not near",
    "addresses from 120 prefixes": "at most 16",
    "a connection after 100 SYNs that nobody finished": "accepted",
    "an orphan with a closed window, TCP_USER_TIMEOUT": "gone",
}
SLOW = {"an orphan with a closed window, silent": "gone"}


class Peer(fragin.Wire):
    def ip(self, proto, data, src=PEER, dst=GUEST, mac=GMAC, bad=False):
        h = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(data), self.new(), 0, 64, proto, 0, src, dst)
        self.frame(mac + PMAC + b"\x08\x00" + h[:10] + struct.pack("!H", csum(h) ^ bad) + h[12:] + data)

    def udp(self, sport, data=b"xy", src=PEER, dst=GUEST, dport=7000, **k):
        u = struct.pack("!HHHH", sport, dport, 8 + len(data), 0) + data
        c = csum(src + dst + struct.pack("!BBH", 0, 17, len(u)) + u) or 0xffff
        self.ip(17, u[:6] + struct.pack("!H", c) + u[8:], src, dst, **k)

    def raw(self, nh, data, src, dst):
        self.frame(GMAC + PMAC + b"\x86\xdd" + struct.pack("!IHBB", 6 << 28, len(data), nh, 64) + src + dst + data)

    def udp6(self, sport, src=PEER6):
        u = struct.pack("!HHHH", sport, 7006, 10, 0) + b"xy"
        c = csum(src + self.g6 + struct.pack("!II", len(u), 17) + u) or 0xffff
        self.raw(17, u[:6] + struct.pack("!H", c) + u[8:], src, self.g6)

    def tcp(self, sport, dport, seq, ack, flags, data=b"", src=PEER, dst=GUEST, win=60000):
        h = struct.pack("!HHIIBBHHH", sport, dport, seq & 0xffffffff, ack & 0xffffffff, 5 << 4, flags, win, 0, 0)
        n = len(h) + len(data)
        pseudo = struct.pack("!BBH", 0, 6, n) if len(dst) == 4 else struct.pack("!II", n, 6)
        t = h[:16] + struct.pack("!H", csum(src + dst + pseudo + h + data)) + h[18:] + data
        self.ip(6, t, src, dst) if len(dst) == 4 else self.raw(6, t, src, dst)

    def answers(self, port, at=0):
        """こちらの port に来たもの: (時刻、番号、ack、旗、中身の長さ)"""
        r = []
        for t, f in self.got[at:]:
            if f[12:14] == b"\x08\x00" and f[23] == 6:
                p = f[34:14 + struct.unpack("!H", f[16:18])[0]]
            elif f[12:14] == b"\x86\xdd" and f[20] == 6:
                p = f[54:54 + struct.unpack("!H", f[18:20])[0]]
            else:
                continue
            _, to, seq, ack, off, fl = struct.unpack("!HHIIBB", p[:14])
            if to == port:
                r.append((t, seq, ack, fl, len(p) - (off >> 4) * 4))
        return r

    def wait(self, port, flags, secs=1.0):
        end = time.time() + secs
        while time.time() < end:
            a = [x for x in self.answers(port) if x[3] & 0x17 == flags]
            if a:
                return a[-1]
            time.sleep(0.01)

    def open(self, port, dport, win=60000, **k):
        """3 つのやりとりでつなぐ。相手のはじめの番号を"""
        self.tcp(port, dport, 1000, 0, SYN, win=win, **k)
        a = self.wait(port, SYN | ACK)
        if a:
            self.tcp(port, dport, 1001, a[1] + 1, ACK, win=win, **k)
        return a and a[1]


def name(fl):
    return "|".join(n for b, n in ((SYN, "SYN"), (RST, "RST"), (FIN, "FIN"), (ACK, "ACK")) if fl & b)


def run(w, text, slow):
    res, port = {}, [20000]
    show = lambda s: s.replace(peer6, "PEER6")
    import ipaddress
    peer6 = str(ipaddress.ip_address(PEER6))

    def fresh():
        port[0] += 1
        return port[0]

    # つなぐものと UDP は、みな送ってから見る
    todo = []

    def tcp(what, dport, **k):
        p = fresh()
        w.tcp(p, dport, 1000, 0, SYN, **k)
        todo.append((what, p, dport, k))

    def udp(what, f):
        p = fresh()
        f(p)
        todo.append((what, p, None, None))

    v6 = dict(src=PEER6, dst=w.g6)
    tcp("tcp", 8000)
    tcp("tcp to 127.0.0.1", 8000, dst=LOOP)
    tcp("tcp from 127.0.0.1", 8000, src=LOOP)
    tcp("tcp from our own address", 8000, src=GUEST)
    tcp("tcp to the second address", 8000, dst=SECOND)
    tcp("tcp to a bound address", 8001)
    tcp("tcp to the second address, another one bound", 8001, dst=SECOND)
    tcp("tcp over IPv6 to an AF_INET listener", 8000, **v6)
    tcp("tcp over IPv6 to an IPv6 only listener", 8002, **v6)
    tcp("tcp over IPv4 to an IPv6 only listener", 8002)
    tcp("tcp over IPv6 to a listener for both", 8003, **v6)
    tcp("tcp over IPv4 to a listener for both", 8003)
    tcp("tcp over IPv6 from ::ffff:127.0.0.1", 8003, src=MAPPED, dst=w.g6)
    udp("udp", lambda p: w.udp(p))
    udp("udp to the second address", lambda p: w.udp(p, dst=SECOND))
    udp("udp to the broadcast address", lambda p: w.udp(p, dst=bytes([10, 0, 9, 255]), mac=b"\xff" * 6))
    udp("udp to everyone", lambda p: w.udp(p, dst=b"\xff" * 4, mac=b"\xff" * 6))
    udp("udp from 127.0.0.1", lambda p: w.udp(p, src=LOOP))
    udp("udp from our own address", lambda p: w.udp(p, src=GUEST))
    udp("udp from 0.0.0.0", lambda p: w.udp(p, src=bytes(4)))
    udp("udp from everyone", lambda p: w.udp(p, src=b"\xff" * 4))
    udp("udp to 127.0.0.1", lambda p: w.udp(p, dst=LOOP))
    udp("udp to another address", lambda p: w.udp(p, dst=fragin.OTHER))
    udp("udp to another machine", lambda p: w.udp(p, mac=bytes([2, 0, 0, 0, 0, 9])))
    udp("udp with a bad IPv4 checksum", lambda p: w.udp(p, bad=True))
    udp("udp over IPv6", lambda p: w.udp6(p))
    udp("udp over IPv6 from a group", lambda p: w.udp6(p, src=ALL6))
    udp("udp over IPv6 from ::1", lambda p: w.udp6(p, src=bytes(15) + b"\1"))

    def short(p):
        # IHL 2: IPv4 の頭は 8 バイトで、そのうしろ (チェックサムと番地のところ) が UDP の頭になる。長さとチェックサムは
        # 送り元の番地の 4.0.0.0 (1024 バイト、チェックサムなし)、あて先のポートは頭のチェックサムのところ
        h = bytearray(struct.pack("!BBHHHBBH4s4s", 0x42, 0, 1032, 0, 0, 64, 17, 7000, bytes([4, 0, 0, 0]), GUEST)) + bytes(1012)
        h[4:6] = struct.pack("!H", csum(bytes(h[:8])))
        w.frame(GMAC + PMAC + b"\x08\x00" + bytes(h))
    # 送り元のポートは TTL と protocol のところ (0x4011)
    short(0)
    time.sleep(0.6)
    for what, p, dport, k in todo:
        a = w.answers(p)
        r = [name(a[0][3])] if a else []
        if dport and a and a[0][3] & 0x17 == SYN | ACK:
            w.tcp(p, dport, 1001, a[0][1] + 1, ACK, **k)
    time.sleep(0.5)
    got = {}
    for kind, p, d, src in re.findall(r"^got (tcp|udp) (\d+) (\d+) from (\S+)", text(), re.M):
        got[int(p)] = (kind, show(src))
    for what, p, dport, k in todo:
        a = w.answers(p)
        r = [name(a[0][3])] if a else []
        if p in got:
            r.append(("accepted from " if dport else "got from ") + got[p][1])
        res[what] = ", ".join(r) or "nothing"
    res["udp with an 8 byte IPv4 header"] = "got from " + got[0x4011][1] if 0x4011 in got else "nothing"

    # 同じポートのソケットが 2 つ: つないだものには、その相手から自分の番地へのものだけ
    def two(what, sport, dport, **k):
        n = len(text())
        w.udp(sport, dport=dport, **k)
        time.sleep(0.3)
        r = [int(x) for x in re.findall(r"^got udp %d (\d+) from" % sport, text()[n:], re.M)]
        res[what] = ", ".join("%d the %s" % (x % 10000, "connected" if x > 10000 else "open") for x in sorted(r, reverse=True)) or "nothing"
    two("udp to one of two, from its peer", 7101, 7001)
    two("udp to one of two, from another", 7102, 7001)
    two("udp to one of two, the connected first, from its peer", 7101, 7002)
    two("udp to one of two, the connected first, from another", 7102, 7002)
    two("udp to one of two, by broadcast from the peer", 7101, 7001, dst=b"\xff" * 4, mac=b"\xff" * 6)

    # つなぐ途中に来る ICMP のエラー
    def connect(what, typ, code, off=0, info=0, bad=0):
        p = fresh()
        w.udp(fresh(), b"C%d" % p)
        end, syn = time.time() + 2, None
        while time.time() < end and not syn:
            syn = next((f[14:] for _, f in w.got if f[12:14] == b"\x08\x00" and f[23] == 6 and f[36:38] == struct.pack("!H", p)), None)
            time.sleep(0.01)
        if not syn:
            res[what] = "no SYN"
            return
        inner = syn[:24] + struct.pack("!I", (struct.unpack("!I", syn[24:28])[0] + off) & 0xffffffff)
        m = struct.pack("!BBHI", typ, code, 0, info) + inner
        w.ip(1, m[:2] + struct.pack("!H", csum(m) ^ bad) + m[4:])
        time.sleep(0.4)
        e = re.search(r"^end %d ([^\r\n]*)" % p, text(), re.M)
        res[what] = e[1] if e else "still trying"
    connect("connect, port unreachable", 3, 3)
    connect("connect, host unreachable", 3, 1)
    connect("connect, administratively prohibited", 3, 13)
    connect("connect, time exceeded", 11, 0)
    connect("connect, parameter problem", 12, 0)
    connect("connect, fragmentation needed", 3, 4, info=576)
    connect("connect, port unreachable with the wrong number", 3, 3, off=1000)

    connect("connect, port unreachable with a bad checksum", 3, 3, bad=1)

    # 閉じたばかりの (相手の FIN がまだの) 組で、もう 1 度つなぐ
    p = fresh()
    w.udp(fresh(), b"R%d" % p)
    end, syn = time.time() + 2, None
    while time.time() < end and not syn:
        syn = next((x for x in w.answers(p) if x[3] & 0x17 == SYN), None)
        time.sleep(0.01)
    w.tcp(p, 6000, 5000, syn[1] + 1 if syn else 0, SYN | ACK)
    time.sleep(0.5)
    res["connect again with the same addresses and ports"] = ", ".join(re.findall(r"^again \d: ([^\r\n]*)", text(), re.M))
    w.tcp(p, 6000, 5001, 0, RST)    # のこりを片づける

    # SO_KEEPALIVE: だまっていると 1 秒ごとに聞いてくる (前の番号のもの)。答えなければ 2 回であきらめて RST
    def keep(what, answer, secs):
        p = fresh()
        isn = w.open(p, 8004)
        n, end, probes = len(w.got), time.time() + secs, 0
        while time.time() < end:
            m = len(w.got)
            new = [x for x in w.answers(p, n) if x[1] == isn and x[3] & 7 == 0]
            n = m
            probes += len(new)
            if new and answer:
                w.tcp(p, 8004, 1001, isn + 1, ACK)
            time.sleep(0.02)
        rst = [name(x[3]) for x in w.answers(p) if x[3] & RST][:1]
        e = re.search(r"^end %d ([^\r\n]*)" % p, text(), re.M)
        res[what] = ", ".join(["%d probes" % probes] + rst + ["end " + e[1] if e else "still open"])
    keep("keepalive, no answer", False, 5)
    keep("keepalive, answered", True, 5.5)

    # RST: 窓の中でも、ちょうど次の番号でなければ ACK を返すだけ (RFC 5961)
    p = fresh()
    isn = w.open(p, 8000)
    n = len(w.got)
    w.tcp(p, 8000, 1001 + 500, 0, RST)
    time.sleep(0.3)
    a = w.answers(p, n)
    ended = lambda: re.search(r"^end %d ([^\r\n]*)" % p, text(), re.M)
    res["a reset with the wrong number"] = ", ".join([name(x[3]) for x in a[:1]] + [ended() and ended()[1] or "still open"])
    w.tcp(p, 8000, 1001, 0, RST)
    time.sleep(0.3)
    res["a reset with the right number"] = "end " + ended()[1] if ended() else "still open"

    # はじめの番号: 同じ組は時計 (64 ns に 1) のとおりに進み、ほかの組とは関係がない (RFC 6528)
    def first(p):
        n = len(w.got)
        t = time.time()
        w.tcp(p, 8000, 1000, 0, SYN)
        w.wait(p, SYN | ACK)
        a = [x for x in w.answers(p, n) if x[3] & 0x17 == SYN | ACK]
        w.tcp(p, 8000, 1001, 0, RST)
        time.sleep(0.05)
        return (t, a[0][1]) if a else (t, 0)
    p = fresh()
    (t0, x), (t1, y), others = first(p), first(p), [first(fresh()) for _ in range(6)]
    went, clock = (y - x) % 2**32, (t1 - t0) * 1e9 / 64
    near = [o for t, o in others if min((o - x) % 2**32, (x - o) % 2**32) < 2**26]
    res["first numbers"] = "the same connection: %s, others: %s" % ("the clock" if abs(went - clock) < 3e6 else "%d in %d ticks" % (went, clock), "near" if len(near) > 3 else "not near")

    # RA: 1 つに 40 の prefix、3 つ
    for k in range(3):
        o = b""
        for i in range(40):
            o += struct.pack("!BBBBIII", 3, 4, 64, 0xc0, 0xffffffff, 0xffffffff, 0) + bytes([0x20, 1, 0xd, 0xb8, 0, k, 0, i]) + bytes(8)
        w.send6(58, b"\x86\0\0\0\x40\0\0\0" + bytes(8) + o, ALL6, hop=255)
    time.sleep(0.5)
    w.udp(fresh(), b"A")
    time.sleep(0.3)
    m = re.findall(r"^addresses (\d+)", text(), re.M)
    res["addresses from 120 prefixes"] = "at most 16" if m and 2 <= int(m[-1]) <= 16 else "%s addresses" % (m and m[-1])

    # つなぎかけでうめる (答えない SYN)。aios は SYN cookies がまだなので、古いものがやめるまで (7 秒) 待つ
    for i in range(100):
        w.tcp(40000 + i, 8001, 1000, 0, SYN)
    end, p = time.time() + 12, None
    while time.time() < end and not (p and re.search(r"^got tcp %d " % p, text(), re.M)):
        p = fresh()
        w.open(p, 8001)
        time.sleep(0.3)
    res["a connection after 100 SYNs that nobody finished"] = "accepted" if re.search(r"^got tcp %d " % p, text(), re.M) else "nothing"

    # 窓を 0 にして黙る
    def orphan(dport):
        p = fresh()
        isn = w.open(p, dport, win=1000)
        if isn is None:
            return
        w.tcp(p, dport, 1001, isn + 1, ACK | PSH, b"x", win=1000)
        a = w.wait(p, ACK, 1)
        time.sleep(0.2)
        end = max((x[1] + x[4] for x in w.answers(p)), default=isn + 1)
        w.tcp(p, dport, 1002, end, ACK, win=0)

    def count():
        n = len(re.findall(r"^orphans", text(), re.M))
        w.udp(fresh(), b"O")
        for _ in range(100):
            m = re.findall(r"^orphans (\d+)", text(), re.M)
            if len(m) > n:
                return int(m[-1])
            time.sleep(0.02)
        return -1

    def leaves(secs):
        t = time.time()
        if count() < 1:
            return "never there"
        while time.time() < t + secs:
            if count() == 0:
                print("     gone after %d s" % (time.time() - t))
                return "gone"
            time.sleep(0.5)
        return "still there"
    orphan(8006)
    res["an orphan with a closed window, TCP_USER_TIMEOUT"] = leaves(15)
    if slow:
        orphan(8005)
        res["an orphan with a closed window, silent"] = leaves(260)
    return res


def main():
    a = [x for x in sys.argv[1:] if not x.startswith("--")]
    modules = a[1] if len(a) > 1 else None
    linux, slow = "--linux" in sys.argv, "--slow" in sys.argv
    head = open(a[0], "rb").read(64)
    arm = head[:4] != b"\x7fELF" or head[18] == 183
    os.makedirs(out, exist_ok=True)
    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "proc", "sys", "tmp", "etc"):
        os.makedirs(os.path.join(root, d))
    zig = sorted(glob.glob(os.path.join(os.environ.get("AIOS_ZIG", os.path.join(fragin.top, "build", "zig")), "*", "zig")))
    cc = [zig[-1], "cc", "-target", ("aarch64" if arm else "x86_64") + "-linux-musl"] if zig else ["gcc"]
    subprocess.run(cc + ["-O2", "-static", "-w", "-o", os.path.join(root, "init"), os.path.join(fragin.top, "test", "netdoor.c")], check=True)
    names = []
    for m in ("virtio", "virtio_ring", "virtio_mmio", "failover", "net_failover", "virtio_net", "ipv6") if modules else ():
        for f in glob.glob(os.path.join(modules, "kernel", "**", m + ".ko*"), recursive=True):
            data = subprocess.run(["gzip", "-dc", f], stdout=subprocess.PIPE, check=True).stdout if f.endswith(".gz") else open(f, "rb").read()
            names.append("/" + m + ".ko")
            open(os.path.join(root, m + ".ko"), "wb").write(data)
    open(os.path.join(root, "modules"), "w").write("".join(n + "\n" for n in names))
    fragin.out = out
    disk, args = fragin.pack(root, linux)
    to = fragin.free()
    w = Peer(to)
    log = os.path.join(out, ("linux" if linux else "aios") + ".log")
    open(log, "w").close()
    if arm:
        hvf = sys.platform == "darwin"
        disk = [x.replace("virtio-blk-pci", "virtio-blk-device") for x in disk]
        q = subprocess.Popen(["qemu-system-aarch64", "-global", "virtio-mmio.force-legacy=false", "-M", "virt", "-accel", "hvf" if hvf else "tcg", "-cpu", "host" if hvf else "max", "-smp", "2", "-m", "1G",
                              "-display", "none", "-serial", "file:" + log, "-no-reboot", "-kernel", a[0], "-append", "console=ttyAMA0 net.ifnames=0 init=/init panic=1 " + args,
                              "-netdev", "dgram,id=n,local.type=inet,local.host=127.0.0.1,local.port=%d,remote.type=inet,remote.host=127.0.0.1,remote.port=%d" % (to[1], w.port),
                              "-device", "virtio-net-device,netdev=n,mac=" + ":".join("%02x" % b for b in GMAC)] + disk, stdin=subprocess.DEVNULL)
    else:
        q = fragin.boot(a[0], disk, "init=/init " + args, log, to, w.port)
    text = lambda: open(log, errors="replace").read()
    try:
        end = time.time() + 90
        while "netdoor: ready" not in text():
            if time.time() > end or q.poll() is not None:
                print("\n".join(text().split("\n")[-30:]))
                sys.exit("netdoor: the guest did not come up (%s)" % log)
            time.sleep(0.1)
        echo = struct.pack("!BBHHH", 128, 0, 0, 7, 7)
        for _ in range(20):
            w.send6(58, echo, ALL6)
            time.sleep(0.3)
            x = [f[22:38] for _, f in w.got if f[12:14] == b"\x86\xdd" and f[20] == 58 and f[54] == 129]
            if x:
                w.g6 = x[0]
                break
        else:
            sys.exit("netdoor: no IPv6 address")
        # 近所さがしをすませる
        w.ip(1, b"\x08\0\xf7\xff\0\0\0\0")
        time.sleep(0.3)
        got = run(w, text, slow)
        w.udp(1, b"Q")
        time.sleep(0.5)
    finally:
        q.kill()
        q.wait()
    want = dict(WANT, **(SLOW if slow else {}))
    bad = [l for l in text().split("\n") if re.search(r"panicked|Kernel panic|^panic|netdoor: .*: -?[1-9]|netdoor: port|netdoor: udp:", l)]
    fails = len(bad)
    for l in bad:
        print("FAIL " + l.strip())
    for k in want:
        ok = got.get(k) == want[k]
        fails += not ok
        print("%s %s: %s%s" % ("ok  " if ok else "FAIL", k, got.get(k), "" if ok else "   (want: %s)" % want[k]))
    print("netdoor: %d failed" % fails)
    return fails


if __name__ == "__main__":
    sys.exit(main())
