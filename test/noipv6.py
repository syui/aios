#!/usr/bin/env python3
# IPv6 を切ったら、線の上でも切れているか: python3 test/noipv6.py BUSYBOX     (静的な x86_64 の busybox。1 分ほど)
#   カーネルは x86-net.py と同じ (AIOS_KERNEL に ELF があればそれを、なければ作る)。イーサネットのフレームをじかにやりとりして
#   (-netdev dgram)、aios の link-local と ff02::1 に、近所さがし (NS)、ping (ICMPv6 の echo)、待っているポートへの SYN を送り、
#   答えと、aios が出した IPv6 のフレームをみな数える: はじめは答える、disable_ipv6 を 1 にしたら 1 つも出さない、0 にもどしたら
#   また答える。ipv6.disable=1 で起きたら、はじめから 1 つも出さない。IPv4 (ARP) はどのときも答える。中の答えは noipv6.c
import importlib.util
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("x86net", os.path.join(here, "x86-net.py"))
net = importlib.util.module_from_spec(spec)
spec.loader.exec_module(net)

GMAC, PMAC = bytes([0x52, 0x54, 0, 0x12, 0x34, 0x56]), bytes([2, 0, 0, 0, 0, 1])
GUEST6 = socket.inet_pton(socket.AF_INET6, "fe80::5054:ff:fe12:3456")
PEER6 = socket.inet_pton(socket.AF_INET6, "fe80::ff:fe00:1")
ALL6 = socket.inet_pton(socket.AF_INET6, "ff02::1")
INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc
i=0; until ifconfig eth0 | grep -q 'inet addr:10.0.9.15'; do i=$((i+1)); [ $i -gt 100 ] && break; sleep 0.2; done
httpd -p 80 -h /www
d=/proc/sys/net/ipv6/conf/all/disable_ipv6
[ -e $d ] || { echo "phase: none"; sleep 5; echo "phase: end"; poweroff -f; }
sleep 3; echo "phase: on"; sleep 5
echo 1 > $d; echo "phase: off"; sleep 5; echo "phase: between"; sleep 2
echo 0 > $d; sleep 3; echo "phase: again"; sleep 5; echo "phase: end"
poweroff -f
"""


def csum6(src, dst, nh, b):
    return net.csum(src + dst + struct.pack("!II", len(b), nh) + b)


def frame6(dst, nh, body, at, hops=255, mac=GMAC):
    c = struct.pack("!H", csum6(PEER6, dst, nh, body))
    body = body[:at] + c + body[at + 2:]
    return mac + PMAC + b"\x86\xdd" + struct.pack("!IHBB", 6 << 28, len(body), nh, hops) + PEER6 + dst + body


class Wire:
    """eth0 の線: aios から来たフレームを、いまの段 (phase) ごとに数える"""

    def __init__(self, to):
        self.s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.s.bind(("127.0.0.1", 0))
        self.port, self.to, self.phase, self.seen = self.s.getsockname()[1], to, "boot", {}
        threading.Thread(target=self.run, daemon=True).start()

    def add(self, what):
        self.seen.setdefault(self.phase, {}).setdefault(what, 0)
        self.seen[self.phase][what] += 1

    def run(self):
        peer = net.Peer.__new__(net.Peer)
        peer.s, peer.to = self.s, self.to
        while True:
            f = self.s.recv(65536)
            if f[12:14] == b"\x08\x00" and f[23] == 17 and f[36:38] == b"\0\x43":
                peer.gmac = f[6:12]
                peer.dhcp(f[42:], f[6:12])
            elif f[12:14] == b"\x08\x06" and f[20:22] == b"\0\2":
                self.add("arp")
            elif f[12:14] == b"\x86\xdd":
                self.add("ipv6")
                if f[20] == 58:
                    self.add({129: "echo", 136: "na"}.get(f[54], "icmp6 %d" % f[54]))
                    # aios からの NS には答える (SYN-ACK と echo の答えのために)
                    if f[54] == 135 and f[62:78] == PEER6:
                        self.s.sendto(frame6(f[22:38], 58, struct.pack("!BBHI", 136, 0, 0, 0x60000000) + PEER6 + b"\2\1" + PMAC, 2, mac=f[6:12]), self.to)
                elif f[20] == 6 and f[67] & 0x12 == 0x12:
                    self.add("syn-ack")

    def poke(self, n):
        ns = struct.pack("!BBHI", 135, 0, 0, 0) + GUEST6 + b"\1\1" + PMAC
        echo = struct.pack("!BBHHH", 128, 0, 0, 7, n) + b"noipv6"
        syn = struct.pack("!HHIIBBHHH", 6000 + n, 80, 1000, 0, 5 << 4, 2, 65535, 0, 0)
        arp = b"\0\1\x08\0\6\4\0\1" + PMAC + net.PEER + bytes(6) + net.GUEST
        for f in (frame6(GUEST6, 58, ns, 2), frame6(GUEST6, 58, echo, 2), frame6(ALL6, 58, echo, 2, mac=b"\x33\x33\0\0\0\1"), frame6(GUEST6, 6, syn, 16), b"\xff" * 6 + PMAC + b"\x08\x06" + arp):
            self.s.sendto(f, self.to)


def boot(elf, img, name, args):
    t = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    t.bind(("127.0.0.1", 0))
    to = t.getsockname()
    t.close()
    w, log, n = Wire(to), os.path.join(net.out, name + ".log"), 0
    open(log, "w").close()
    q = net.qemu(elf, img, to, w, log, args, [])
    end = time.time() + 90
    try:
        while q.poll() is None and time.time() < end and w.phase != "end":
            text = open(log, errors="replace").read()
            now = ([l.split()[1] for l in text.split("\n") if l.startswith("phase: ")] or ["boot"])[-1]
            if now != w.phase:
                # 切るまえに出たものが、あとから届くことがある
                time.sleep(0.5)
                w.phase = now
            if now in ("on", "off", "again", "none"):
                n += 1
                w.poke(n)
            time.sleep(0.3)
    finally:
        q.kill()
    return w.seen, "panic:" in open(log, errors="replace").read()


def main():
    if len(sys.argv) != 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/noipv6.py BUSYBOX   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    net.INIT, elf = INIT, net.kernel()
    net.out = tempfile.mkdtemp(prefix="noipv6-")
    bad = 0
    try:
        img, got = net.make(sys.argv[1]), {}
        run = [threading.Thread(target=lambda k, a: got.update({k: boot(elf, img, k, a)}), args=x) for x in (("switch", ""), ("boot", "ipv6.disable=1"))]
        [t.start() for t in run]
        [t.join() for t in run]
        for name, phases in (("switch", ("on", "off", "again")), ("boot", ("boot", "none"))):
            seen, panic = got[name]
            for p in phases:
                s = seen.get(p, {})
                if p in ("on", "again"):
                    ok, want = all(s.get(k) for k in ("na", "echo", "syn-ack", "arp")), "answers"
                else:
                    ok, want = not s.get("ipv6") and (p == "boot" or s.get("arp")), "not one IPv6 frame, IPv4 answers"
                bad += not ok
                print("%s %s, %s: %s %s" % ("ok" if ok else "FAIL", "ipv6.disable=1" if name == "boot" else "disable_ipv6", p, want, s))
            bad += panic
            print("%s no panic" % ("FAIL" if panic else "ok"))
    finally:
        shutil.rmtree(net.out, ignore_errors=True)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
