#!/usr/bin/env python3
# 外 (eth0) から断片で来た IPv4 と IPv6 (kernel/src/defrag.rs) と、IPv6 の destination options (写しの smoltcp):
#   python3 test/fragin.py BUSYBOX [--nft DIR] [--linux VMLINUZ MODULES]
#   BUSYBOX は静的な x86_64 のもの。カーネルはここでビルドする (AIOS_KERNEL に ELF があればそれを)。受ける側は test/fragin.c
#   (zig か gcc で静的に)。イーサネットのフレームを自分で作って送り (-netdev dgram)、届いた UDP と、返ってきた ICMP を
#   見る。答え (WANT) は Linux のもの: --linux に x86_64 の Linux (Alpine の linux-virt の vmlinuz-virt と lib/modules/VER)
#   をわたすと、それで同じことをして、WANT と同じかを見る
#   --nft DIR は nft の入ったルート (bin、lib、usr)。つながりを見る決まりと見ない決まりで、断片の通りかたも
#   しくじった数を終了コードで。組みたての時間切れ (60 秒) を待つので 1 分半ほどかかる
import glob
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "fragin")
PEER, GUEST, OTHER = bytes([10, 0, 9, 1]), bytes([10, 0, 9, 15]), bytes([10, 0, 9, 99])
PMAC, GMAC = bytes([2, 0, 0, 0, 0, 1]), bytes([0x52, 0x54, 0, 0x12, 0x34, 0x56])
PEER6 = bytes.fromhex("fe80" + "00" * 6 + "000000fffe000001")
INIT = r"""#!/bin/busybox sh
/bin/busybox mount -t proc proc /proc; /bin/busybox mount -t sysfs sys /sys; /bin/busybox mount -t devtmpfs dev /dev 2>/dev/null
for m in $(/bin/busybox cat /modules 2>/dev/null); do /bin/busybox insmod /mod/$m; done
/bin/busybox ifconfig lo 127.0.0.1 up
/bin/busybox ifconfig eth0 10.0.9.15 netmask 255.255.255.0 up
# IPv6 の番地の DAD が終わるまで (2 秒ほど)
/bin/busybox sleep 4
rules=$(/bin/busybox sed -n 's/.*fragin-nft=\([a-z]*\).*/\1/p' /proc/cmdline)
[ -n "$rules" ] && { /usr/sbin/nft -f /nft.$rules || echo "fragin: nft failed"; }
/bin/fragin
[ -n "$rules" ] && /usr/sbin/nft list ruleset | /bin/busybox grep -o 'comment.*\|counter packets [0-9]*' | /bin/busybox tr '\n' ' '
echo
/bin/busybox awk '/^Ip: [0-9]/ {print "snmp: timeout " $14 " reqds " $15 " oks " $16 " fails " $17}' /proc/net/snmp
/bin/busybox sed -n 's/^\(FRAG.*\) memory.*/left: \1/p' /proc/net/sockstat /proc/net/sockstat6
echo "fragin: done"
/bin/busybox poweroff -f
"""
# どちらも: 中へは UDP 7000 だけ。断片のまま見えるか (PRE_ROUTING の frag-off) を数える
NFT = """table inet t {
  chain pre { type filter hook prerouting priority -300; ip frag-off & 0x1fff != 0 counter; }
  chain in { type filter hook input priority 0; policy drop; %s udp dport 7000 accept; meta l4proto ipv6-icmp accept; }
}
"""


def csum(b):
    b += b"\0" * (len(b) % 2)
    s = sum(struct.unpack("!%dH" % (len(b) // 2), b))
    while s >> 16:
        s = (s & 0xffff) + (s >> 16)
    return ~s & 0xffff


def fnv(b):
    h = 2166136261
    for x in b:
        h = (h ^ x) * 16777619 & 0xffffffff
    return "%08x" % h


def body(n, seed):
    return bytes((i * 7 + (i >> 8) + seed) & 0xff for i in range(n))


class Wire:
    def __init__(self, to):
        self.s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20)
        self.s.bind(("127.0.0.1", 0))
        self.to, self.port, self.got, self.g6, self.id = to, self.s.getsockname()[1], [], None, 100
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        while True:
            f = self.s.recv(65536)
            if f[12:14] == b"\x08\x06" and f[20:22] == b"\0\1" and f[38:42] == PEER:
                self.s.sendto(f[6:12] + PMAC + f[12:20] + b"\0\2" + PMAC + PEER + f[22:32], self.to)
            elif f[12:14] == b"\x86\xdd" and f[20] == 58 and f[54] == 135 and f[62:78] == PEER6:
                # NS に NA
                self.send6(58, b"\x88\0\0\0\x60\0\0\0" + PEER6 + b"\x02\x01" + PMAC, dst=f[22:38], hop=255)
            else:
                self.got.append((time.time(), f))

    def new(self):
        self.id += 1
        return self.id

    def frame(self, f):
        self.s.sendto(f, self.to)
        time.sleep(0.002)

    def ip4(self, proto, data, off=0, more=False, id=0, dst=GUEST, tos=0, df=False, mac=GMAC):
        h = struct.pack("!BBHHHBBH4s4s", 0x45, tos, 20 + len(data), id, off >> 3 | more << 13 | df << 14, 64, proto, 0, PEER, dst)
        self.frame(mac + PMAC + b"\x08\x00" + h[:10] + struct.pack("!H", csum(h)) + h[12:] + data)

    def udp4(self, sport, data, dst=GUEST):
        u = struct.pack("!HHHH", sport, 7000, 8 + len(data), 0) + data
        c = csum(PEER + dst + struct.pack("!BBH", 0, 17, len(u)) + u) or 0xffff
        return u[:6] + struct.pack("!H", c) + u[8:]

    def sum6(self, nh, data, dst):
        return csum(PEER6 + dst + struct.pack("!II", len(data), nh) + data) or 0xffff

    def raw6(self, nh, data, dst=None, tc=0, hop=64):
        dst = dst or self.g6
        mac = b"\x33\x33" + dst[12:] if dst[0] == 0xff else GMAC
        self.frame(mac + PMAC + b"\x86\xdd" + struct.pack("!IHBB", 6 << 28 | tc << 20, len(data), nh, hop) + PEER6 + dst + data)

    def send6(self, nh, data, dst=None, hop=64):
        """ICMPv6 のチェックサムを入れて"""
        dst = dst or self.g6
        self.raw6(nh, data[:2] + struct.pack("!H", self.sum6(nh, data, dst)) + data[4:], dst, hop=hop)

    def udp6(self, sport, data):
        u = struct.pack("!HHHH", sport, 7000, 8 + len(data), 0) + data
        return u[:6] + struct.pack("!H", self.sum6(17, u, self.g6)) + u[8:]

    def ip6(self, nh, data, off=0, more=False, id=0, tc=0, before=b"", first=44):
        """before は Fragment ヘッダの前の拡張ヘッダ (first はその番号)"""
        self.raw6(first, before + struct.pack("!BBHI", nh, 0, off | more, id) + data, tc=tc)


def cut(u, size):
    return [(a, u[a:a + size], a + size < len(u)) for a in range(0, len(u), size)]


def cases(w):
    """(名前、ポート、送るもの)。ポートは場合ごとにちがう"""
    c, port = [], [20000]

    def case(name, f):
        port[0] += 1
        c.append((name, port[0], f))

    def v4(name, n, order=lambda p: p, size=1480, **k):
        def f(p):
            id = w.new()
            for off, d, more in order(cut(w.udp4(p, body(n, p), k.get("dst", GUEST)), size)):
                w.ip4(17, d, off, more, id, **k)
        case(name, f)

    def v6(name, n, order=lambda p: p, size=1448, **k):
        def f(p):
            id = w.new()
            for off, d, more in order(cut(w.udp6(p, body(n, p)), size)):
                w.ip6(17, d, off, more, id, **k)
        case(name, f)

    case("v4 whole", lambda p: w.ip4(17, w.udp4(p, body(500, p)), id=w.new()))
    case("v6 whole", lambda p: w.raw6(17, w.udp6(p, body(500, p))))

    def burst(p):
        # 読み手が起きるより先に、つづけて来るもの (体の動き: 5 KB を 1 秒に 120)
        for i in range(12):
            id, u = w.new(), w.udp4(p, body(4968, p))
            for off, d, more in cut(u, 1480):
                w.ip4(17, d, off, more, id)
    case("v4 twelve of 4968 bytes", burst)
    for tag, v in (("v4", v4), ("v6", v6)):
        v(tag + " 4968 bytes in order", 4968)
        v(tag + " backwards", 4968, lambda p: p[::-1])
        v(tag + " the last first, the first last", 4968, lambda p: [p[-1]] + p[1:-1][::-1] + [p[0]])
        v(tag + " a fragment twice", 4968, lambda p: p[:2] + [p[1]] + [p[0]] + p[2:])
        v(tag + " part of what came, again", 4968, lambda p: p[:2] + [(8, p[0][1][8:800], True)] + p[2:])
        v(tag + " an overlap of 8 bytes", 4968, lambda p: p[:1] + [(p[1][0] - 8, p[0][1][-8:] + p[1][1][:1000 - 8], True)] + p[1:])
        v(tag + " a fragment over two others", 4968, lambda p: [p[0], p[2], (p[0][0] + 8, p[0][1][8:] + p[1][1][:8], True)] + p[1:2] + p[3:])
        v(tag + " two ends that differ", 4968, lambda p: [p[-1], (p[-1][0] + 8, p[-1][1], False)] + p[:-1])
        v(tag + " more after the end", 4968, lambda p: [p[-1], (p[-1][0] + 1600, b"x" * 800, True)] + p[:-1])
        v(tag + " an empty fragment", 4968, lambda p: p[:1] + [(p[1][0], b"", True)] + p[1:])
        v(tag + " in pieces of 8 bytes", 600, size=8)
        v(tag + " the largest", 65507 if tag == "v4" else 65527)

    def odd(p):
        # 8 の倍数でないつづき: IPv4 は切って使う
        id, u = w.new(), w.udp4(p, body(3000, p))
        w.ip4(17, u[:1480] + b"abc", 0, True, id)
        w.ip4(17, u[1480:], 1480, False, id)
    case("v4 three bytes too many", odd)

    def death(p):
        id, u = w.new(), w.udp4(p, body(60000, p))
        for off, d, _ in cut(u, 1480):
            w.ip4(17, d, off, True, id)
        n = (len(u) + 7) // 8 * 8
        for off in range(n, 65528, 1480):
            w.ip4(17, b"x" * 1480, off, off + 1480 < 65528, id)
    case("v4 more than 65535 bytes", death)

    def ecn(a, b):
        def f(p):
            id = w.new()
            for i, (off, d, more) in enumerate(cut(w.udp4(p, body(2000, p)), 1480)):
                w.ip4(17, d, off, more, id, tos=(a, b)[i])
        return f
    case("v4 ECN in one half only", ecn(0, 2))
    case("v4 ECT and CE", ecn(2, 3))

    def two(p):
        a, b = w.new(), w.new()
        x, y = cut(w.udp4(p, body(4000, p)), 1480), cut(w.udp4(p, body(4001, p)), 1480)
        for i in range(3):
            w.ip4(17, x[i][1], x[i][0], x[i][2], a)
            w.ip4(17, y[i][1], y[i][0], y[i][2], b)
    case("v4 two at once", two)

    def far(n):
        def f(p):
            id, (a, b) = w.new(), cut(w.udp4(p, body(2000, p)), 1480)
            w.ip4(17, a[1], a[0], True, id)
            for i in range(n):
                w.ip4(17, b"y" * 8, 8, False, 40000 + p % 100 * 200 + i, dst=GUEST)
            w.ip4(17, b[1], b[0], False, id)
        return f
    case("v4 60 other fragments between", far(60))
    case("v4 70 other fragments between", far(70))
    v4("v4 for another address", 3000, dst=OTHER)
    v4("v4 for another machine", 3000, mac=bytes([2, 0, 0, 0, 0, 9]))
    v4("v4 to everyone", 3000, dst=b"\xff" * 4, mac=b"\xff" * 6)

    def ping(p):
        id, e = w.new(), struct.pack("!BBHHH", 8, 0, 0, p, 1) + body(3000, p)
        e = e[:2] + struct.pack("!H", csum(e)) + e[4:]
        for off, d, more in cut(e, 1480):
            w.ip4(1, d, off, more, id)
    case("v4 ping -s 3000", ping)

    def atomic(p):
        w.ip6(17, w.udp6(p, body(500, p)), 0, False, w.new())
    case("v6 an atomic fragment", atomic)
    v6("v6 after hop-by-hop options", 3000, first=0, before=bytes([44, 0, 1, 4, 0, 0, 0, 0]))

    def ping6(p):
        id, e = w.new(), struct.pack("!BBHHH", 128, 0, 0, p, 1) + body(3000, p)
        e = e[:2] + struct.pack("!H", w.sum6(58, e, w.g6)) + e[4:]
        for off, d, more in cut(e, 1448):
            w.ip6(58, d, off, more, id)
    case("v6 ping -s 3000", ping6)

    def nd(p):
        n = b"\x87\0\0\0\0\0\0\0" + w.g6 + b"\x01\x01" + PMAC
        w.ip6(58, n[:2] + struct.pack("!H", w.sum6(58, n, w.g6)) + n[4:], 0, False, w.new())
    case("v6 a neighbour solicitation in a fragment", nd)
    case("v6 a length that is not a multiple of 8", lambda p: w.ip6(17, w.udp6(p, body(1000, p))[:1003], 0, True, w.new()))
    case("v6 a first fragment without the whole UDP header", lambda p: w.ip6(6, b"z" * 16, 0, True, w.new()))
    case("v6 a fragment past 65535", lambda p: w.ip6(17, b"z" * 800, 65528, False, w.new()))
    case("v4 the first only", lambda p: w.ip4(17, w.udp4(p, body(3000, p))[:1480], 0, True, w.new()))
    case("v4 all but the first", lambda p: w.ip4(17, w.udp4(p, body(3000, p))[1480:], 1480, False, w.new()))
    case("v6 the first only", lambda p: w.ip6(17, w.udp6(p, body(3000, p))[:1448], 0, True, w.new()))
    case("v6 all but the first", lambda p: w.ip6(17, w.udp6(p, body(3000, p))[1448:], 1448, False, w.new()))

    # destination options (次の頭 60: ipv6_destopt_rcv)。ICMP を返すものは、あいだをあけて (Linux は相手ごとに 1 秒に 4 つ)
    def opts(nh, o=b""):
        """destination options の頭。o は TLV で、8 の倍数になるよう Pad1 か PadN で埋める"""
        n = -(2 + len(o)) % 8
        o += b"" if n == 0 else b"\0" if n == 1 else bytes([1, n - 2]) + b"\0" * (n - 2)
        return bytes([nh, (2 + len(o)) // 8 - 1]) + o

    def dst6(name, o=b"", head=None, dst=None, n=500):
        case(name, lambda p: w.raw6(60, (head or opts(17, o)) + w.udp6(p, body(n, p)), dst))

    def inside(p):
        id = w.new()
        for off, d, more in cut(opts(17) + w.udp6(p, body(3000, p)), 1448):
            w.ip6(60, d, off, more, id)

    def closed(p):
        u = struct.pack("!HHHH", p, 7001, 508, 0) + body(500, p)
        w.raw6(60, opts(17) + u[:6] + struct.pack("!H", w.sum6(17, u, w.g6)) + u[8:])

    def syn(p):
        t = struct.pack("!HHIIBBHHH", p, 7000, 1, 0, 5 << 4, 2, 64240, 0, 0)
        w.raw6(60, opts(6) + t[:16] + struct.pack("!H", w.sum6(6, t, w.g6)) + t[18:])

    def chain(n):
        return b"".join(opts(60) for _ in range(n - 1)) + opts(17)

    group = bytes.fromhex("ff02" + "00" * 13 + "01")
    dst6("v6 after destination options")
    case("v6 after hop-by-hop and destination options", lambda p: w.raw6(0, bytes([60, 0, 1, 4, 0, 0, 0, 0]) + opts(17) + w.udp6(p, body(500, p))))
    v6("v6 fragments after destination options", 3000, first=60, before=opts(44))
    case("v6 destination options inside the fragments", inside)
    dst6("v6 an unknown option to skip", bytes([0x1e, 2, 9, 9]))
    dst6("v6 an unknown option that drops", bytes([0x5e, 2, 9, 9]))
    dst6("v6 an unknown option that answers", bytes([0x9e, 2, 9, 9]))
    dst6("v6 padding that is not zero", head=bytes([17, 0, 1, 4, 0, 0, 1, 0]))
    dst6("v6 an unknown option that answers unless to a group", bytes([0xde, 2, 9, 9]))
    dst6("v6 eight bytes of padding", head=bytes([17, 1, 1, 6] + [0] * 6 + [1, 4, 0, 0, 0, 0]))
    dst6("v6 an unknown option that answers, to everyone", bytes([0x9e, 2, 9, 9]), dst=group)
    dst6("v6 an unknown option that answers unless to a group, to everyone", bytes([0xde, 2, 9, 9]), dst=group)
    dst6("v6 eight options to skip", bytes([0x1e, 0] * 8))
    case("v6 a closed port after destination options", closed)
    dst6("v6 nine options to skip", bytes([0x1e, 0] * 9))
    case("v6 an unknown header after destination options", lambda p: w.raw6(60, opts(253) + struct.pack("!H", p) + b"\0" * 14))
    dst6("v6 an option past the end of its header", head=bytes([17, 0, 0x1e, 9, 0, 0, 0, 0]))
    case("v6 an unknown header", lambda p: w.raw6(253, struct.pack("!H", p) + b"\0" * 14))
    dst6("v6 twelve destination options headers", head=chain(12))
    dst6("v6 thirteen destination options headers", head=chain(13))
    dst6("v6 the home address option", bytes([201, 16]) + PEER6)
    case("v6 a TCP SYN after destination options", syn)
    return c


def replies(got):
    """こちらに来た ICMP と ICMPv6 を、ポート (か echo の id) ごとに。断片は集めてから"""
    r, parts = {}, {}
    for t, f in got:
        if f[12:14] == b"\x08\x00" and f[23] == 1:
            h, tot = 34, struct.unpack("!H", f[16:18])[0]
            fo = struct.unpack("!H", f[20:22])[0]
            if fo & 0x3fff:
                parts.setdefault((4, f[18:20]), {})[(fo & 0x1fff) * 8] = f[34:14 + tot]
                continue
            p = f[34:14 + tot]
            if p[0] in (3, 11, 12):
                q = p[8:]
                r.setdefault(struct.unpack("!H", q[20:22])[0], []).append((t, "icmp %d/%d quoting %d bytes of %d%s" % (p[0], p[1], len(q), struct.unpack("!H", q[2:4])[0], "" if csum(p) == 0 else " BAD SUM")))
        elif f[12:14] == b"\x86\xdd" and f[20] in (44, 58):
            p = f[54:54 + struct.unpack("!H", f[18:20])[0]]
            if f[20] == 44:
                parts.setdefault((6, p[4:8]), {})[struct.unpack("!H", p[2:4])[0] & ~7] = p[8:]
            elif p[0] < 128:
                # 引用の上の層の頭 (hop-by-hop、routing、断片、destination options のうしろ) のはじめの 2 バイト
                q, at = p[8:], 40
                nh = q[6]
                while nh in (0, 43, 44, 60) and at + 2 <= len(q):
                    nh, at = q[at], at + (q[at + 1] + 1) * 8
                key = struct.unpack("!H", q[at:at + 2])[0]
                r.setdefault(key, []).append((t, "icmp6 %d/%d at %d quoting %d bytes" % (p[0], p[1], struct.unpack("!I", p[4:8])[0], len(q))))
            elif p[0] == 136 and f[38:54] == PEER6:
                r.setdefault("na", []).append((t, "a neighbour advertisement"))
        elif f[12:14] == b"\x86\xdd" and f[20] == 6:
            p = f[54:54 + struct.unpack("!H", f[18:20])[0]]
            r.setdefault(struct.unpack("!H", p[2:4])[0], []).append((t, "tcp flags %#x" % p[13]))
    for (v, _), x in parts.items():
        b = b"".join(x[k] for k in sorted(x))
        if b[0] in (0, 129):
            r.setdefault(struct.unpack("!H", b[4:6])[0], []).append((0, "echo reply %d bytes %s" % (len(b) - 8, fnv(b[8:]))))
    return r


def kernel():
    if os.environ.get("AIOS_KERNEL"):
        return os.environ["AIOS_KERNEL"]
    env = dict(os.environ, AIOS_INITRD="none", CARGO_TARGET_DIR=os.path.join(top, "build", "x86-net", "target"))
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=env, check=True)
    return os.path.join(top, "build", "x86-net", "target", "x86_64-unknown-none", "release", "aios")


def tree(busybox, nft, modules):
    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    if nft:
        shutil.copytree(nft, root, symlinks=True)
    for d in ("bin", "dev", "etc", "proc", "sys", "tmp", "mod"):
        os.makedirs(os.path.join(root, d), exist_ok=True)
    shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
    zig = sorted(glob.glob(os.path.join(top, "build", "zig", "*", "zig")))
    cc = [zig[-1], "cc", "-target", "x86_64-linux-musl"] if zig else ["gcc"]
    subprocess.run(cc + ["-O2", "-static", "-o", os.path.join(root, "bin", "fragin"), os.path.join(top, "test", "fragin.c")], check=True)
    open(os.path.join(root, "init"), "w").write(INIT)
    open(os.path.join(root, "nft.plain"), "w").write(NFT % "")
    open(os.path.join(root, "nft.ct"), "w").write(NFT % "ct state established accept; ct state invalid drop;")
    for f in ("init", "bin/busybox", "bin/fragin"):
        os.chmod(os.path.join(root, f), 0o755)
    if modules:
        # modules.dep の順 (要るものから)
        dep = dict(l.strip().split(":", 1) for l in open(os.path.join(modules, "modules.dep")))
        path, order = {os.path.basename(k).split(".")[0]: k for k in dep}, []

        def need(k):
            for d in reversed(dep[k].split()):
                need(d)
            if k not in order:
                order.append(k)
        for m in ("virtio_net", "ipv6") + (("nf_tables", "nft_ct", "nf_conntrack") if nft else ()):
            if m in path:
                need(path[m])
        for k in order:
            z = subprocess.run(["gzip", "-dc", os.path.join(modules, k)], stdout=subprocess.PIPE, check=True).stdout if k.endswith(".gz") else open(os.path.join(modules, k), "rb").read()
            open(os.path.join(root, "mod", os.path.basename(k).removesuffix(".gz")), "wb").write(z)
        open(os.path.join(root, "modules"), "w").write("\n".join(os.path.basename(k).removesuffix(".gz") for k in order) + "\n")
    return root


def find_mke2fs():
    return shutil.which("mke2fs") or shutil.which("mke2fs", path="/usr/sbin:/sbin:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin") or sys.exit("fragin: no mke2fs")


def pack(root, linux):
    """aios は ext4 のディスク、Linux は initramfs"""
    if linux:
        cpio = os.path.join(out, "initramfs")
        names = subprocess.run(["find", "."], cwd=root, stdout=subprocess.PIPE, check=True).stdout
        with open(cpio, "wb") as f:
            subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], cwd=root, input=names, stdout=f, check=True)
        return ["-initrd", cpio], "rdinit=/init"
    img = os.path.join(out, "root.img")
    mke2fs = find_mke2fs()
    if os.path.exists(img):
        os.remove(img)
    subprocess.run([mke2fs, "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, img, "128M"], check=True)
    return ["-drive", "if=none,id=d,format=raw,snapshot=on,file=" + img, "-device", "virtio-blk-pci,drive=d"], "root=/dev/vda rw"


def free():
    t = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    t.bind(("127.0.0.1", 0))
    to = t.getsockname()
    t.close()
    return to


def boot(elf, disk, args, log, to, port):
    """QEMU: 中から出たフレームは port に、to に送ったものが中へ (test/tcpdead.py も)"""
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    open(log, "w").close()
    return subprocess.Popen(["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "2", "-m", "1G", "-display", "none", "-serial", "file:" + log, "-no-reboot",
                             "-kernel", elf, "-append", "console=ttyS0 panic=1 " + args,
                             "-netdev", "dgram,id=n,local.type=inet,local.host=127.0.0.1,local.port=%d,remote.type=inet,remote.host=127.0.0.1,remote.port=%d" % (to[1], port),
                             "-device", "virtio-net-pci,netdev=n,mac=" + ":".join("%02x" % b for b in GMAC)] + disk, stdin=subprocess.DEVNULL)


def run(elf, disk, args, log, rules):
    """1 回動かして {場合: 答え} と、終わりの数"""
    to = free()
    w = Wire(to)
    q = boot(elf, disk, args + (" fragin-nft=" + rules if rules else ""), log, to, w.port)
    text = lambda: open(log, errors="replace").read()
    try:
        end = time.time() + 120
        while "fragin: ready" not in text():
            if time.time() > end or q.poll() is not None:
                print("\n".join(text().split("\n")[-30:]))
                sys.exit("fragin: the guest did not come up (%s)" % log)
            time.sleep(0.2)
        # 相手の link-local の番地: ff02::1 への ping の答えから
        echo = struct.pack("!BBHHH", 128, 0, 0, 7, 7)
        for _ in range(20):
            w.send6(58, echo, bytes.fromhex("ff02" + "00" * 13 + "01"))
            time.sleep(0.3)
            a = [f[22:38] for _, f in w.got if f[12:14] == b"\x86\xdd" and f[20] == 58 and f[54] == 129]
            if a:
                w.g6 = a[0]
                break
        else:
            sys.exit("fragin: no IPv6 address")
        res, at = {}, {}
        todo = cases(w)
        w.ip4(1, b"\x08\0\xf7\xff\0\0\0\0")
        time.sleep(0.3)
        for name, port, f in todo:
            if rules and not any(k in name for k in ("in order", "backwards", "atomic", "overlap of")):
                continue
            n = len(w.got)
            at[port] = time.time()
            f(port)
            time.sleep(0.15)
            res[name] = (port, n)
        wait = 0 if rules else 68
        time.sleep(wait + 1)
        r = replies(w.got)
        w.ip4(17, w.udp4(1, b"bye"))
        end = time.time() + 20
        while "fragin: done" not in text() and time.time() < end:
            time.sleep(0.2)
        got = {}
        for l in text().split("\n"):
            if l.startswith("got v"):
                _, v, p, n, h = l.split()
                got.setdefault(int(p), []).append("%s bytes %s" % (n, h))
        ans = {}
        for name, (port, _) in res.items():
            a = list(got.get(port, []))
            want = [fnv(body(int(x.split()[0]), port)) == x.split()[2] for x in a]
            a = ["%s bytes%s" % (x.split()[0], "" if ok else " CHANGED") for x, ok in zip(a, want)]
            key = {"v6 a first fragment without the whole UDP header": 0x7a7a, "v6 a fragment past 65535": 0x7a7a}.get(name, port)
            # 断片の中の z は 2 つの場合で同じなので、種類で分ける
            for t, x in r.get(key, []):
                if key == 0x7a7a and ("4/3" in x) != ("without" in name):
                    continue
                if x.startswith("echo"):
                    x = "echo reply%s" % ("" if x == "echo reply 3000 bytes " + fnv(body(3000, port)) else " CHANGED: " + x)
                elif t - at[port] > 5:
                    # Linux の長いタイマーは目盛りがあらい (60 秒なら 4 秒ほど)
                    s = t - at[port]
                    x += " after %s s" % next((str(k) for k in (30, 60) if k - 1 < s < k + 6), "%.1f" % s)
                a.append(x)
            if "neighbour" in name:
                a += [x for _, x in r.get("na", [])]
            ans[name] = ", ".join(a) or "nothing"
        # nf_defrag_ipv6 の組は sockstat6 の FRAG6 に入らない (aios の表は 1 つ)
        tail = [l.strip() for l in text().split("\n") if l.startswith(("snmp:", "left:", "counter")) or l.startswith(("fragin: nft failed", "panic:", "Kernel panic"))]
        tail = [l for l in tail if rules != "ct" or "FRAG6" not in l]
        return ans, tail
    finally:
        q.kill()


# Linux 7.3.9 (Alpine の linux-virt) の答え。つながりを見ない決まり (plain) だけでちがうものは [plain]
WANT = {
    "v4 whole": "500 bytes",
    "v6 whole": "500 bytes",
    "v4 twelve of 4968 bytes": "4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes, 4968 bytes",
    "v4 4968 bytes in order": "4968 bytes",
    "v4 backwards": "4968 bytes",
    "v4 the last first, the first last": "4968 bytes",
    "v4 a fragment twice": "4968 bytes",
    "v4 part of what came, again": "4968 bytes",
    "v4 an overlap of 8 bytes": "nothing",
    "v4 a fragment over two others": "nothing",
    "v4 two ends that differ": "icmp 11/1 quoting 548 bytes of 1500 after 30 s",
    "v4 more after the end": "icmp 11/1 quoting 548 bytes of 1500 after 30 s",
    "v4 an empty fragment": "nothing",
    "v4 in pieces of 8 bytes": "600 bytes",
    "v4 the largest": "65507 bytes",
    "v6 4968 bytes in order": "4968 bytes",
    "v6 backwards": "4968 bytes",
    "v6 the last first, the first last": "4968 bytes",
    "v6 a fragment twice": "4968 bytes",
    "v6 part of what came, again": "4968 bytes",
    "v6 an overlap of 8 bytes": "nothing",
    "v6 a fragment over two others": "nothing",
    "v6 two ends that differ": "icmp6 3/1 at 0 quoting 1232 bytes after 60 s",
    "v6 more after the end": "icmp6 3/1 at 0 quoting 1232 bytes after 60 s",
    "v6 an empty fragment": "nothing",
    "v6 in pieces of 8 bytes": "600 bytes",
    "v6 the largest": "65527 bytes",
    "v4 three bytes too many": "3000 bytes",
    "v4 more than 65535 bytes": "nothing",
    "v4 ECN in one half only": "nothing",
    "v4 ECT and CE": "2000 bytes",
    "v4 two at once": "4000 bytes, 4001 bytes",
    "v4 60 other fragments between": "2000 bytes",
    "v4 70 other fragments between": "nothing",
    "v4 for another address": "nothing",
    "v4 for another machine": "nothing",
    "v4 to everyone": "3000 bytes",
    "v4 ping -s 3000": "echo reply",
    "v6 an atomic fragment": "500 bytes",
    "v6 after hop-by-hop options": "3000 bytes",
    "v6 ping -s 3000": "echo reply",
    "v6 a neighbour solicitation in a fragment": "nothing",
    "v6 a length that is not a multiple of 8": "icmp6 4/0 at 4 quoting 1051 bytes",
    "v6 a first fragment without the whole UDP header": "icmp6 4/3 at 0 quoting 64 bytes",
    "v6 a fragment past 65535": "icmp6 4/0 at 42 quoting 848 bytes",
    "v4 the first only": "icmp 11/1 quoting 548 bytes of 1500 after 30 s",
    "v4 all but the first": "nothing",
    "v6 the first only": "icmp6 3/1 at 0 quoting 1232 bytes after 60 s",
    "v6 all but the first": "nothing",
    "v6 after destination options": "500 bytes",
    "v6 after hop-by-hop and destination options": "500 bytes",
    "v6 fragments after destination options": "3000 bytes",
    "v6 destination options inside the fragments": "3000 bytes",
    "v6 an unknown option to skip": "500 bytes",
    "v6 an unknown option that drops": "nothing",
    "v6 an unknown option that answers": "icmp6 4/2 at 42 quoting 556 bytes",
    "v6 padding that is not zero": "nothing",
    "v6 an unknown option that answers unless to a group": "icmp6 4/2 at 42 quoting 556 bytes",
    "v6 eight bytes of padding": "nothing",
    "v6 an unknown option that answers, to everyone": "icmp6 4/2 at 42 quoting 556 bytes",
    "v6 an unknown option that answers unless to a group, to everyone": "nothing",
    "v6 eight options to skip": "500 bytes",
    "v6 a closed port after destination options": "icmp6 1/4 at 0 quoting 556 bytes",
    "v6 nine options to skip": "nothing",
    "v6 an unknown header after destination options": "icmp6 4/1 at 40 quoting 64 bytes",
    "v6 an option past the end of its header": "nothing",
    "v6 an unknown header": "icmp6 4/1 at 6 quoting 56 bytes",
    "v6 twelve destination options headers": "500 bytes",
    "v6 thirteen destination options headers": "nothing",
    "v6 the home address option": "nothing",
    "v6 a TCP SYN after destination options": "tcp flags 0x14",
    "end": "snmp: timeout 138 reqds 416 oks 26 fails 146; left: FRAG: inuse 0; left: FRAG6: inuse 0",
    "v6 4968 bytes in order [plain]": "nothing",
    "v6 backwards [plain]": "nothing",
    "end with plain": "counter packets 10; snmp: timeout 0 reqds 13 oks 2 fails 1; left: FRAG: inuse 1; left: FRAG6: inuse 3",
    "end with ct": "counter packets 0; snmp: timeout 0 reqds 13 oks 2 fails 1; left: FRAG: inuse 1",
}


def main():
    a = sys.argv[1:]
    take = lambda k, n: [a.pop(a.index(k) + 1) for _ in range(n)] + [a.remove(k)] if k in a else None
    linux, nft = take("--linux", 2), take("--nft", 1)
    if len(a) != 1 or not os.path.isfile(a[0]):
        print("usage: python3 test/fragin.py BUSYBOX [--nft DIR] [--linux VMLINUZ MODULES]", file=sys.stderr)
        return 2
    os.makedirs(out, exist_ok=True)
    elf = linux[0] if linux else kernel()
    who = "linux" if linux else "aios"
    disk, args = pack(tree(a[0], nft and nft[0], linux and linux[1]), bool(linux))
    bad = n = 0
    for rules in [""] + (["plain", "ct"] if nft else []):
        ans, tail = run(elf, disk, args, os.path.join(out, who + (rules and "-" + rules) + ".log"), rules)
        with open(os.path.join(out, who + (rules and "-" + rules) + ".txt"), "w") as f:
            for k, v in list(ans.items()) + [(rules or "end", "; ".join(tail))]:
                print("%s: %s" % (k, v), file=f)
        for k, v in list(ans.items()) + [("end" + (rules and " with " + rules), "; ".join(tail))]:
            want = WANT.get("%s [%s]" % (k, rules), WANT.get(k))
            ok = v == want
            n += 1
            bad += not ok
            print("%s %s%s: %s%s" % ("ok" if ok else "FAIL", k, " [%s]" % rules if rules else "", v, "" if ok else "   (want: %s)" % want), flush=True)
    print("fragin (%s): %d of %d failed" % (who, bad, n))
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
