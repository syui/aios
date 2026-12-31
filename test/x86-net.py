#!/usr/bin/env python3
# x86_64 のカーネルの TCP の受ける側と送る側を、本物の LAN のように遅れのある相手で見る: python3 test/x86-net.py BUSYBOX
#   BUSYBOX は静的な x86_64 のもの (httpd か nc -l)。カーネルはここでビルドする (AIOS_KERNEL に ELF があればそれを)。
#   QEMU のつなぎかた (user) は SYN-ACK にすぐ答えるので、ここではイーサネットのフレームを自分でやりとりする (-netdev dgram。
#   QEMU 7.2 から)。DHCP も ARP も TCP の 3 つの手もこの中の小さな相手が話す。終わりに電源ボタンを押して、止まるかも見る
#   (QEMU の system_powerdown: 固定のボタンは PM1 のできごとで SCI が来る。kernel/src/ged.rs)。しくじった数を終了コードで
import concurrent.futures
import hashlib
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "x86-net")
FAR, RTT = 12 << 20, 0.2
PEER, GUEST = bytes([10, 0, 9, 1]), bytes([10, 0, 9, 15])
PMAC = bytes([2, 0, 0, 0, 0, 1])
SYN, FIN, RST, PSH, ACK = 2, 1, 4, 8, 16
INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys
die=$(sed -n 's/.*aios-die=\([a-z_]*\).*/\1/p' /proc/cmdline)
# 前の起動が落ちていれば、その記録がある (RAM は、起こしなおしても消えない)
k=/proc/ai/crash/kernel; [ -e $k ] && { echo "kept: $(ls -l $k | cut -c1-10) $(head -1 $k) $(grep -A1 'panic: panicked at' $k | tail -1)"; echo "boxed: $(unshare -Ur cat $k 2>&1 | head -1)"; echo "end: $(tail -1 $k)"; poweroff -f; }
i=0; until ifconfig eth0 | grep -q 'inet addr:10.0.9.15'; do i=$((i+1)); [ $i -gt 100 ] && break; sleep 0.2; done
[ "$die" = panic ] && echo "panic last words" > /proc/ai/ctl
# 時計を進める cpu0 で: ほかの CPU はみな休んでいて、ロックを待つものがいない
# 1 秒ごとに残す記録に、これ (落ちたプログラムの行) が入るまで待って
[ "$die" = lockup_all ] && { sh -c 'kill -6 $$'; sleep 3; }
case $die in lockup*) a=$(echo $die | cut -d_ -f2 -s); taskset 1 sh -c "echo lockup $a > /proc/ai/ctl" || echo lockup $a > /proc/ai/ctl;; esac
dd if=/dev/urandom of=/www/big bs=1k count=1024 2>/dev/null
dd if=/dev/urandom of=/www/out bs=1k count=12288 2>/dev/null
echo "out: $(md5sum /www/out | cut -d' ' -f1)"
httpd -p 80 -h /www
# 読まない相手: 90 はずっと、91 は 1 秒でおわる (読んでいないものをのこして)
nc -l -p 90 -e sleep 1000 &
nc -l -p 91 -e sleep 1 &
nc -l -p 92 -e sleep 1000 &
# 93: つながったら待つ口を閉じ、つながりはのこす。2 つ目は、そのあとで同じポートに (sshd のやりなおしと同じ)
nc -l -p 93 -e sleep 1000 &
(until grep -q ':005D [0-9A-F:]* 01 ' /proc/net/tcp /proc/net/tcp6; do sleep 0.2; done; nc -l -p 93 -e sleep 1000) &
for f in far lossy; do echo "$f: $(wget -q -O - http://10.0.9.1/$f | md5sum)"; done
for e in /sys/class/input/input*; do echo "input: $(cat $e/name) $(readlink -f $e | sed 's,.*/devices/,,; s,input/input.*,input,')"; done
echo "x86-net: ready"
echo "event: $(dd if=/dev/input/event0 bs=24 count=1 2>/dev/null | od -An -tu2 -j16 | tr -s ' ' | sed 's,^ ,,')"
poweroff -f
"""


def csum(b):
    b += b"\0" * (len(b) % 2)
    s = sum(struct.unpack("!%dH" % (len(b) // 2), b))
    while s >> 16:
        s = (s & 0xffff) + (s >> 16)
    return ~s & 0xffff


class Peer:
    """イーサネットの向こうの機械 1 つ"""

    def __init__(self, to):
        self.s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        # KVM の aios は窓 1 つ分をいちどに送るので、受け口を広げる (net.core.rmem_max まで)
        self.s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8 << 20)
        self.s.bind(("127.0.0.1", 0))
        self.to, self.gmac, self.got, self.cv = to, None, [], threading.Condition()
        self.port = self.s.getsockname()[1]
        self.srv, self.took, self.words = {}, {}, b""
        threading.Thread(target=self.run, daemon=True).start()

    def ip(self, proto, data, dst=GUEST, mac=None, src=PEER):
        h = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(data), 0, 0x4000, 64, proto, 0, src, dst)
        h = h[:10] + struct.pack("!H", csum(h)) + h[12:]
        self.s.sendto((mac or self.gmac) + PMAC + b"\x08\x00" + h + data, self.to)

    def tcp(self, sport, dport, seq, ack, flags, data=b"", opt=b"", src=PEER, dst=GUEST):
        opt = opt or (b"\x02\x04\x05\xb4" if flags & SYN else b"")
        h = struct.pack("!HHIIBBHHH", sport, dport, seq & 0xffffffff, ack & 0xffffffff, (20 + len(opt)) << 2, flags, 65535, 0, 0) + opt + data
        c = csum(src + dst + struct.pack("!BBH", 0, 6, len(h)) + h)
        self.ip(6, h[:16] + struct.pack("!H", c) + h[18:], dst=dst, src=src)

    def run(self):
        while True:
            f = self.s.recv(65536)
            if f[12:14] == b"\x08\x06" and f[20:22] == b"\0\1" and f[38:42] == PEER:
                self.s.sendto(f[6:12] + PMAC + f[12:20] + b"\0\2" + PMAC + PEER + f[22:32], self.to)
            elif f[12:14] == b"\x08\x00" and f[23] == 17 and f[36:38] == b"\0\x43":
                self.dhcp(f[42:], f[6:12])
            elif f[12:14] == b"\x08\x00" and f[23] == 17 and f[30:34] == PEER and f[36:38] == b"\x1a\x0a":
                if csum(f[14:34]) == 0:
                    self.words += f[42:34 + struct.unpack("!H", f[38:40])[0]]
            elif f[12:14] == b"\x08\x00" and f[23] == 6 and f[30:34] == PEER:
                t = f[34:14 + struct.unpack("!H", f[16:18])[0]]
                sp, dp, seq, ack, off, fl = struct.unpack("!HHIIBB", t[:14])
                if dp == 80:
                    self.serve(sp, seq, ack, fl, struct.unpack("!H", t[14:16])[0], t[20:(off >> 4) * 4], t[(off >> 4) * 4:])
                    continue
                with self.cv:
                    self.got.append((time.time(), sp, dp, seq, ack, fl & 0x17, t[(off >> 4) * 4:]))
                    self.cv.notify_all()

    def serve(self, sp, seq, ack, fl, win, opt, data):
        """aios がこちらの 80 番から落とすとき。SYN のたびに、遠い相手 (send_far) を 1 つ"""
        if fl & SYN and sp not in self.srv:
            self.srv[sp] = []
            threading.Thread(target=self.send_far, args=(sp, seq, opt), daemon=True).start()
        elif sp in self.srv:
            self.srv[sp].append((time.time() + RTT, seq, ack, win, opt, data))

    def send_far(self, sp, seq, opt):
        """RTT 秒はなれた相手: 来たものを RTT 秒あとに見る。箱 (窓) と、倍々に増える cwnd の分だけ送る。/lossy は
        ところどころ落とし、SACK を見て穴だけ送りなおす。1 秒なにも進まなければ、届いたとわかっていないものをみな
        (混んだ機械では、QEMU の受け口があふれて終わりのほうがまとめて落ちる)"""
        def options(o):
            i, r = 0, {}
            while i < len(o) and o[i]:
                if o[i] == 1:
                    i += 1
                    continue
                r[o[i]] = o[i + 2:i + o[i + 1]]
                i += max(2, o[i + 1])
            return r
        shift = options(opt).get(3, b"\0")[0]
        me, inbox, at = 7000, self.srv[sp], 0
        self.tcp(80, sp, me, seq + 1, SYN | ACK, opt=b"\x02\x04\x05\xb4\x01\x03\x03\x07\x04\x02\x01\x01")
        base, peer, body, una, sent, edge, cwnd = me + 1, seq + 1, None, 0, 0, 0, 14600
        lose, sacked, again, gone, t0, moved = set(), set(), {}, 0, time.time(), time.time()
        while time.time() - t0 < 100:
            while at < len(inbox) and inbox[at][0] <= time.time():
                _, seq, ack, win, o, data = inbox[at]
                at += 1
                # 送りなおしてきた GET (往復がやりなおしの間と同じくらいなので、よくある) は、もう受けとっている
                if data and seq == peer & 0xffffffff:
                    peer += len(data)
                    name = data.split()[1].decode()[1:]
                    body = b"HTTP/1.0 200 OK\r\n\r\n" + far_bytes()
                    if name == "lossy":
                        lose = {n * 1460 for n in (300, 302, 304, 306, 308, 310, 312, 900, 2000, 2001, 5000)}
                    self.took[name] = None
                    t0 = moved = time.time()
                ack = (ack - base) & 0xffffffff
                if ack > 1 << 31:
                    continue
                if ack > una:
                    cwnd += ack - una
                    una, moved = ack, time.time()
                edge = max(edge, ack + (win << shift))
                s = options(o).get(5, b"")
                for k in range(0, len(s), 8):
                    a, b = ((x - base) & 0xffffffff for x in struct.unpack("!II", s[k:k + 8]))
                    sacked.update(range(a, b, 1460))
                if body and una >= len(body):
                    self.took[name] = time.time() - t0
                    self.tcp(80, sp, base + len(body), peer, ACK | FIN)
                    return
            if not body:
                time.sleep(0.001)
                continue
            top, out = max(gone, max(sacked, default=0)), []
            for a in range(una, top, 1460):
                if a not in sacked and time.time() - again.get(a, 0) > RTT * 1.2:
                    out.append(a)
            if time.time() - moved > 1 and sent > una:
                out, moved, gone = [una], time.time(), sent
            for a in out[:32]:
                again[a] = time.time()
                self.tcp(80, sp, base + a, peer, ACK, body[a:a + 1460])
            n = 0
            while n < 24 and sent < len(body) and sent + len(body[sent:sent + 1460]) <= min(edge, una + cwnd):
                d = body[sent:sent + 1460]
                if sent in lose:
                    again[sent] = time.time()
                else:
                    self.tcp(80, sp, base + sent, peer, ACK, d)
                sent += len(d)
                n += 1
            time.sleep(0.001)

    def dhcp(self, b, mac):
        o, kind = 240, 0
        while o < len(b) and b[o] != 255:
            if b[o] == 53:
                kind = b[o + 2]
            o += 1 if b[o] == 0 else 2 + b[o + 1]
        if kind not in (1, 3):
            return
        self.gmac = mac
        opt = b"\x63\x82\x53\x63" + bytes([53, 1, 2 if kind == 1 else 5, 54, 4]) + PEER + b"\x33\x04\0\1\0\0\x01\x04\xff\xff\xff\0\x03\x04" + PEER + b"\xff"
        r = b"\x02\x01\x06\0" + b[4:8] + bytes(4) + bytes(4) + GUEST + PEER + bytes(4) + b[28:44] + bytes(192) + opt
        self.ip(17, struct.pack("!HHHH", 67, 68, 8 + len(r), 0) + r, b"\xff" * 4, b"\xff" * 6)

    def wait(self, dp, want, secs):
        """ポート dp に来たもののうち、want に合うはじめのもの"""
        end = time.time() + secs
        with self.cv:
            while True:
                for g in self.got:
                    if g[2] == dp and want(g):
                        return g
                if time.time() >= end:
                    return None
                self.cv.wait(max(0.01, end - time.time()))

    def again(self, sport, dport):
        """dport に 1 つつないでのこし、待ちなおしたものにもつながるか (だめなら何が来たか)"""
        self.tcp(sport, dport, 1000, 0, SYN)
        a = self.wait(sport, lambda g: g[5] & (SYN | RST), 5)
        if not a or not a[5] & SYN:
            return "no first SYN-ACK: %s" % (a,)
        self.tcp(sport, dport, 1001, a[3] + 1, ACK)
        for i in range(1, 11):
            time.sleep(0.5)
            self.tcp(sport + i, dport, 1000, 0, SYN)
            b = self.wait(sport + i, lambda g: g[5] & (SYN | RST), 5)
            if b and b[5] & SYN:
                return None
        return "nobody listens again: %s" % (b,)

    def fetch(self, sport, late, path=b"/hello"):
        """SYN に答えが来てから late 秒おいて 3 つ目の手。GET の答えの中身 (だめなら何が来たか)"""
        self.tcp(sport, 80, 1000, 0, SYN)
        a = self.wait(sport, lambda g: g[5] & (SYN | RST), 5)
        if not a or not a[5] & SYN:
            return "no SYN-ACK: %s" % (a,)
        time.sleep(late)
        req = b"GET " + path + b" HTTP/1.0\r\n\r\n"
        self.tcp(sport, 80, 1001, a[3] + 1, ACK)
        time.sleep(late)
        self.tcp(sport, 80, 1001, a[3] + 1, ACK | PSH, req)
        nxt, body, end = a[3] + 1, b"", time.time() + 5
        while time.time() < end:
            g = self.wait(sport, lambda g: g[3] == nxt & 0xffffffff and (g[6] or g[5] & (FIN | RST)) and not g[5] & SYN, 5)
            if not g or g[5] & RST:
                break
            body += g[6]
            nxt += len(g[6]) + (g[5] & FIN)
            self.tcp(sport, 80, 1001 + len(req), nxt, ACK | (g[5] & FIN))
            if g[5] & FIN:
                return body.split(b"\r\n\r\n", 1)[-1].decode(errors="replace")
        return "broken off after %d bytes: %s" % (len(body), [g[3:6] for g in self.got if g[2] == sport][:6])

    def overrun(self, sport, dport):
        """読まれないつながりに、知らせた窓より少し先まで送る (だめならなぜか)"""
        self.tcp(sport, dport, 1000, 0, SYN, opt=b"\x02\x04\x05\xb4\x01\x03\x03\x07")
        a = self.wait(sport, lambda g: g[5] & SYN, 5)
        if not a:
            return "no SYN-ACK"
        # 1 バイトめで窓が半端になり、2 の wscale 乗に切りすてられる
        self.tcp(sport, dport, 1001, a[3] + 1, ACK | PSH, b"x")
        if not self.wait(sport, lambda g: g[4] == 1002, 5):
            return "no ACK"
        for at in range(1, 70000, 1000):
            self.tcp(sport, dport, 1001 + at, a[3] + 1, ACK, b"y" * 1000)
        g = self.wait(sport, lambda g: g[4] > 1001 + 60000, 5)
        return None if g else "stuck at %s" % max(g[4] for g in self.got if g[2] == sport)

    def after_fin(self, sport, dport):
        """終わり (FIN) のあとに、もっと送る (だめならなぜか): 受けとられない (確認の番号は FIN まで)"""
        self.tcp(sport, dport, 1000, 0, SYN)
        a = self.wait(sport, lambda g: g[5] & SYN, 5)
        if not a:
            return "no SYN-ACK"
        self.tcp(sport, dport, 1001, a[3] + 1, ACK | PSH | FIN, b"abc")
        if not self.wait(sport, lambda g: g[4] == 1005, 5):
            return "no ACK of the FIN"
        # 番号のつづいたものと、FIN の前からまたぐもの
        for k in range(5):
            self.tcp(sport, dport, 1005, a[3] + 1, ACK | PSH, b"z" * 10)
            self.tcp(sport, dport, 1004, a[3] + 1, ACK | PSH, b"z" * 10)
        # 知らせた窓の外 (古い番号) には、いまの番号で答える
        time.sleep(0.3)
        self.tcp(sport, dport, 1001, a[3] + 1, ACK | PSH, b"a")
        time.sleep(0.5)
        acks = sorted({g[4] for g in self.got if g[2] == sport and not g[5] & SYN})
        return None if acks == [1005] else "acknowledged up to %s" % acks

    def far_get(self, sport, path, lose=(), rtt=RTT, stall=0, late=None):
        """rtt 秒はなれた相手として aios の httpd から落とす (aios が送る側): 届いたものを rtt 秒あとに見て、2 つに 1 つ
        ACK を返す (穴があれば、すぐに SACK をつけて)。窓は 8 MiB (wscale 7)。lose 番目の新しいセグメントは、はじめの
        1 度は落とす。late(n) は、n 番目の新しいセグメントがおくれて着く秒数。もう持つものがまた来たら、そう言う (D-SACK)。stall があれば、
        30 このセグメントを見たあとに 1 度だけ、その秒数だけ止まる。新しいセグメントの数は self.segs。(中身、かかった秒、もう見た番号でまた来たセグメントの数、1 秒ごとに受けた KiB)"""
        self.tcp(sport, 80, 1000, 0, SYN, opt=b"\x02\x04\x05\xb4\x01\x03\x03\x07\x01\x01\x04\x02")
        a = self.wait(sport, lambda g: g[5] & SYN, 5)
        if not a:
            return None, 0, 0, []
        req, base = b"GET " + path + b" HTTP/1.0\r\n\r\n", a[3] + 1
        me = 1001 + len(req)
        # 入れかわりを待つ長さと、slow start の終わり (HyStart) は、いちばん短い往復で決まるので、はじめから遠く
        time.sleep(rtt)
        self.tcp(sport, 80, 1001, base, ACK)
        t0 = time.time()
        self.tcp(sport, 80, 1001, base, ACK | PSH, req)
        data, rng, seen, pend, dup, fin, owed, owed_at, i, end = {}, [], set(), [], 0, None, 0, 0, 0, time.time() + 60
        steps, came = [], {}

        def delay(g):
            if not late or g[3] in came:
                return 0
            came[g[3]] = len(came)
            return late(came[g[3]])

        def ack(last=None, twice=None):
            nxt = rng[0][1] if rng and rng[0][0] == 0 else 0
            blocks = sorted((r for r in rng if r[0] > 0), key=lambda r: not (last is not None and r[0] <= last < r[1]))[:3]
            blocks = [twice][:twice is not None] + blocks
            opt = b"\x01\x01\x05" + bytes([2 + 8 * len(blocks)]) + b"".join(struct.pack("!II", (base + x) & 0xffffffff, (base + y) & 0xffffffff) for x, y in blocks) if blocks else b""
            self.tcp(sport, 80, me, base + nxt, ACK, opt=opt)

        while time.time() < end:
            with self.cv:
                if i >= len(self.got):
                    self.cv.wait(0.002)
                new, i = self.got[i:], len(self.got)
            pend += [(g[0] + rtt + delay(g), g) for g in new if g[2] == sport and not g[5] & SYN and (g[6] or g[5] & FIN)]
            if late:
                pend.sort(key=lambda p: p[0])
            now = time.time()
            k = next((k for k, p in enumerate(pend) if p[0] > now), len(pend))
            due, pend = pend[:k], pend[k:]
            if stall and len(seen) >= 30:
                time.sleep(stall)
                stall = 0
            for _, g in due:
                seq = (g[3] - base) & 0xffffffff
                if seq not in seen and len(seen) in lose:
                    seen.add(seq)
                    continue
                dup += seq in seen
                seen.add(seq)
                self.segs = len(seen)
                twice = (seq, seq + len(g[6])) if g[6] and any(r[0] <= seq and seq + len(g[6]) <= r[1] for r in rng) else None
                old = rng[0][1] if rng and rng[0][0] == 0 else 0
                data[seq] = g[6]
                if g[5] & FIN:
                    fin = seq + len(g[6])
                rng = sorted(rng + [[seq, seq + len(g[6]) + (g[5] & FIN)]])
                merged = []
                for r in rng:
                    if merged and r[0] <= merged[-1][1]:
                        merged[-1][1] = max(merged[-1][1], r[1])
                    else:
                        merged.append(r)
                rng = merged
                nxt = rng[0][1] if rng and rng[0][0] == 0 else 0
                while len(steps) < now - t0:
                    steps.append(nxt >> 10)
                if fin is not None and nxt == fin + 1:
                    self.tcp(sport, 80, me, base + nxt, ACK | FIN)
                    took = time.time() - t0
                    body = bytearray(fin)
                    for at, d in data.items():
                        body[at:at + len(d)] = d
                    return bytes(body).split(b"\r\n\r\n", 1)[-1], took, dup, steps
                # 穴があるか、穴がうまったら、すぐ。ほかは 2 つに 1 つ (Linux の __tcp_ack_snd_check)
                owed += 1
                if seq != old or len(rng) > 1 or nxt - old > len(g[6]) or owed >= 2:
                    ack(seq, twice)
                    owed = 0
                elif owed == 1:
                    owed_at = now
            if owed and now - owed_at > 0.04:
                ack()
                owed = 0
        return None, time.time() - t0, dup, steps

    def bulk(self, sport, late, lose=(), win=65535):
        """1 MiB を受けとる。ACK は late 秒おきにまとめて、lose 番目の (新しい) セグメントははじめの 1 度は落とす。
        (そろったか、届いたセグメントのうちむだだったもの、かかった秒)"""
        self.tcp(sport, 80, 1000, 0, SYN)
        a = self.wait(sport, lambda g: g[5] & SYN, 5)
        if not a:
            return False, 0, 0
        req, base, t0 = b"GET /big HTTP/1.0\r\n\r\n", a[3] + 1, time.time()
        self.tcp(sport, 80, 1001, base, ACK | PSH, req)
        have, seen, lost, dup, nxt, fin, i, at, end = {}, set(), set(), 0, base, None, 0, 0, time.time() + 40
        ack = lambda: self.tcp(sport, 80, 1001 + len(req), nxt, ACK)
        while time.time() < end:
            with self.cv:
                if i >= len(self.got):
                    self.cv.wait(0.005)
                new, i = self.got[i:], len(self.got)
            for g in new:
                if g[2] != sport or g[5] & SYN or not (g[6] or g[5] & FIN):
                    continue
                if g[3] not in seen and len(seen) in lose and g[3] not in lost:
                    lost.add(g[3])
                    seen.add(g[3])
                    continue
                seen.add(g[3])
                dup += g[3] in have
                have[g[3]] = len(g[6])
                if g[5] & FIN:
                    fin = g[3] + len(g[6])
                hole = nxt not in have
                while have.get(nxt):
                    nxt += have[nxt]
                # 穴があれば、届くたびにすぐ (Linux も macOS も)
                if hole:
                    ack()
            if nxt == fin:
                self.tcp(sport, 80, 1001 + len(req), nxt + 1, ACK | FIN)
                return nxt - base > 1 << 20, dup, time.time() - t0
            if time.time() - at >= late:
                ack()
                at = time.time()
        return False, dup, time.time() - t0


def udp_drops():
    """この機械の UDP の受け口があふれて捨てた数 (Linux の /proc/net/snmp の RcvbufErrors。ほかでは 0)"""
    try:
        rows = [l.split() for l in open("/proc/net/snmp") if l.startswith("Udp:")]
        return int(rows[1][rows[0].index("RcvbufErrors")])
    except (OSError, ValueError, IndexError):
        return 0


def far_bytes():
    return b"".join(hashlib.sha256(b"%d" % i).digest() * 32 for i in range(FAR >> 10))


def kernel():
    if os.environ.get("AIOS_KERNEL"):
        return os.environ["AIOS_KERNEL"]
    env = dict(os.environ, AIOS_INITRD="none", CARGO_TARGET_DIR=os.path.join(out, "target"))
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=env, check=True)
    return os.path.join(out, "target", "x86_64-unknown-none", "release", "aios")


def make(busybox):
    root, img = os.path.join(out, "root"), os.path.join(out, "root.img")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "etc", "proc", "sys", "tmp", "www"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
    open(os.path.join(root, "init"), "w").write(INIT)
    open(os.path.join(root, "www", "hello"), "w").write("hello")
    open(os.path.join(root, "www", "page"), "w").write("p" * 13000)
    for f in ("init", "bin/busybox"):
        os.chmod(os.path.join(root, f), 0o755)
    mke2fs = shutil.which("mke2fs") or shutil.which("mke2fs", path="/usr/sbin:/sbin:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin") or sys.exit("x86-net: no mke2fs")
    if os.path.exists(img):
        os.remove(img)
    subprocess.run([mke2fs, "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, img, "64M"], check=True)
    return img


def die(elf, img, how, args, more=[]):
    """カーネルをわざと落として、LAN に来た最後の言葉と、起こしなおすまでの秒 (-no-reboot なので QEMU がおわる。more で変えられる)"""
    t = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    t.bind(("127.0.0.1", 0))
    to = t.getsockname()
    t.close()
    peer = Peer(to)
    q = qemu(elf, img, to, peer, os.path.join(out, how + ".log"), "aios-die=%s panic=1 netconsole=@/eth0,@10.0.9.1/ %s" % (how, args), more)
    t0 = time.time()
    try:
        q.wait(120)
    except subprocess.TimeoutExpired:
        q.kill()
    return peer.words.decode(errors="replace"), time.time() - t0


def qemu(elf, img, to, peer, log, args, more):
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    return subprocess.Popen(["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "1G", "-display", "none",
                             "-serial", "file:" + log, "-no-reboot", "-kernel", elf, "-append", "console=ttyS0 root=/dev/vda rw " + args, "-drive", "if=none,id=d,format=raw,snapshot=on,file=" + img, "-device", "virtio-blk-pci,drive=d",
                             "-netdev", "dgram,id=n,local.type=inet,local.host=127.0.0.1,local.port=%d,remote.type=inet,remote.host=127.0.0.1,remote.port=%d" % (to[1], peer.port),
                             "-device", "virtio-net-pci,netdev=n"] + more + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL)


def main():
    # 受ける糸 (Peer.run) が長く待たされないように (既定は 5 ms ごとに GIL をわたす)
    sys.setswitchinterval(0.0005)
    if len(sys.argv) != 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-net.py BUSYBOX   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    os.makedirs(out, exist_ok=True)
    elf, img = kernel(), make(sys.argv[1])
    t = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    t.bind(("127.0.0.1", 0))
    to = t.getsockname()
    t.close()
    peer = Peer(to)
    log = os.path.join(out, "serial.log")
    # 前の回の「ready」を見ないように
    open(log, "w").close()
    mon = os.path.join(tempfile.mkdtemp(), "mon")
    q = qemu(elf, img, to, peer, log, "", ["-monitor", "unix:%s,server,nowait" % mon])
    text = lambda: open(log, errors="replace").read() if os.path.exists(log) else ""
    end, bad = time.time() + 120, 0

    def check(name, ok, why=""):
        nonlocal bad
        bad += not ok
        print("%s %s%s" % ("ok" if ok else "FAIL", name, "" if ok else ": %s" % (why,)), flush=True)

    try:
        while "x86-net: ready" not in text() and "panic:" not in text() and time.time() < end and q.poll() is None:
            time.sleep(0.2)
        time.sleep(0.3)
        # 64 KB の箱のままなら、1 往復 0.2 秒に 64 KB なので 38 秒かかる
        for name, most in (("far", 12), ("lossy", 20)):
            took, whole = peer.took.get(name), "%s: %s" % (name, hashlib.md5(far_bytes()).hexdigest()) in text()
            check("12 MiB from a peer 200 ms away%s, in less than %d s" % (" that loses some" if name == "lossy" else "", most), whole and took and took < most, (whole, took))
            print("   %s: %s s" % (name, took and round(took, 1)))
        # 32 KB の箱のままなら、1 往復 0.2 秒に 32 KB なので 77 秒かかる
        sum_out = next((l.split()[1] for l in text().split("\n") if l.startswith("out: ")), None)
        # はじめの時間切れは、握手の往復 + 200 ms。250 ms の相手や、1 秒止まる相手では、落ちたものがないのに鳴る。まちがいだったと
        # わからなければ (F-RTO)、窓が 1 からのやりなおしで 12 秒かかる。順番が入れかわっただけのものを落ちたと思いつづけると、1 分より長い。続けて 100 こ落ちたとき、1 往復に 1 つずつなら 20 秒より長い
        for name, sport, how, most in (("", 6000, {}, 12), (" that loses some", 6010, {"lose": (300, 302, 304, 306, 308, 310, 312, 900, 2000, 2001, 5000)}, 20), (" that loses 100 in a row", 6040, {"lose": range(300, 400)}, 12), (" that stands still for a second", 6020, {"stall": 1.0}, 8), (" and 50 more", 6030, {"rtt": 0.25}, 8), (" where one in 50 comes 20 ms late", 6050, {"late": lambda n: 0.02 if n % 50 == 49 else 0}, 12)):
            drops = udp_drops()
            body, took, dup, steps = peer.far_get(sport, b"/out", **how)
            drops = udp_drops() - drops
            whole = body is not None and hashlib.md5(body).hexdigest() == sum_out
            check("12 MiB to a peer 200 ms away%s, in less than %d s" % (name, most), whole and took < most, (whole, took, dup))
            print("   to%s: %s s, %d segments again, %d frames dropped here; KiB by the second: %s" % (name, round(took, 1), dup, drops, " ".join(map(str, steps))))
        # 短い返事の終わりの 2 つが落ちる: 時間切れ (往復 + 200 ms) より早く、終わりの 1 つでさぐる (TLP: 往復 2 つ + 10 ms)
        peer.far_get(6060, b"/page", rtt=0.04)
        n, took = peer.segs, []
        for i in range(5):
            body, secs, dup, _ = peer.far_get(6061 + i, b"/page", rtt=0.04, lose=(n - 2, n - 1))
            took.append(secs if body == b"p" * 13000 else 99)
        took.sort()
        check("the end of a short answer is lost: less than 260 ms", took[2] < 0.26, took)
        print("   the end lost: %s ms" % [round(t * 1000) for t in took])
        for k, late in enumerate((0, 0.02, 0.3)):
            r = [peer.fetch(2000 + k * 10 + i, late) for i in range(3)]
            check("a connection whose ACK comes %d ms after the SYN-ACK" % (late * 1000), r == ["hello"] * 3, r)
        ok, dup, secs = peer.bulk(2500, 0.04)
        check("a peer that holds its ACKs for 40 ms gets 1 MiB without a repeat", ok and dup == 0, "whole %s, %d segments twice, %.1f s" % (ok, dup, secs))
        ok, dup, secs = peer.bulk(2510, 0.001, (20, 22, 300))
        check("a lost segment is sent again alone", ok and dup <= 3, "whole %s, %d segments twice, %.1f s" % (ok, dup, secs))
        # つながりかけのまま答えないもの
        for p in range(3000, 3003):
            peer.tcp(p, 80, 5000, 0, SYN)
        time.sleep(0.3)
        half = [peer.wait(p, lambda g: g[5] & SYN, 2) for p in range(3000, 3003)]
        r = peer.fetch(3010, 0.02)
        check("three half-open connections do not hold up the next one", all(half) and r == "hello", (half, r))
        # やりなおしの SYN には、同じ番号の SYN-ACK
        n = len(peer.got)
        peer.tcp(3000, 80, 5000, 0, SYN)
        again = None
        for _ in range(30):
            time.sleep(0.1)
            again = next((g for g in peer.got[n:] if g[2] == 3000), None)
            if again:
                break
        check("a SYN sent again belongs to the same connection", again and half[0] and again[3] == half[0][3] and not again[5] & RST, (half[0], again))
        # いちどにたくさん: あふれたものは捨てる (RST は返さない)
        for p in range(4000, 4040):
            peer.tcp(p, 80, 5000, 0, SYN)
        time.sleep(1)
        rst = [g for g in peer.got if 4000 <= g[2] < 4040 and g[5] & RST]
        check("a burst of SYNs is never answered with a RST", not rst, len(rst))
        for p in range(4000, 4040):
            peer.tcp(p, 80, 5001, 0, RST)
        time.sleep(0.2)
        r = peer.fetch(4100, 0.02)
        check("and after it connections work", r == "hello", r)
        peer.tcp(5000, 81, 5000, 0, SYN)
        g = peer.wait(5000, lambda g: True, 2)
        check("a port nobody listens on answers with a RST", g and g[5] & RST, g)
        # TCP は 1 対 1 の番地どうしだけ: 0.0.0.0 からと、組とブロードキャストからと、そこあての SYN は捨てる (答えない)
        n = len(peer.got)
        for src, dst in ((bytes(4), GUEST), (b"\xff" * 4, GUEST), (b"\xe0\0\0\x01", GUEST), (b"\x0a\0\x09\xff", GUEST), (PEER, b"\xff" * 4), (PEER, b"\x0a\0\x09\xff"), (PEER, b"\xe0\0\0\x01")):
            peer.tcp(5100, 80, 5000, 0, SYN, src=src, dst=dst)
        time.sleep(0.5)
        bogus = [g for g in peer.got[n:] if g[2] == 5100]
        r = peer.fetch(5110, 0.02)
        check("SYNs from 0.0.0.0 and to and from broadcast and multicast are dropped", not bogus and r == "hello", (bogus, r))
        # 知らせた窓 (wscale のぶん切りすてたもの) の先まで、読まれないまま送る。相手の箱には入るので受けとる
        r = peer.overrun(5200, 90)
        check("data past the edge of the window that fits the buffer", r is None, r)
        r = peer.after_fin(5220, 92)
        check("data after the FIN is not taken", r is None, r)
        r = peer.fetch(5210, 0.02)
        check("and the kernel lives on", r == "hello", r)
        # 読んでいないものをのこして閉じたら、FIN でなく RST
        peer.tcp(5300, 91, 1000, 0, SYN)
        a = peer.wait(5300, lambda g: g[5] & SYN, 5)
        if a:
            peer.tcp(5300, 91, 1001, a[3] + 1, ACK | PSH, b"never read")
        g = a and peer.wait(5300, lambda g: g[5] & (FIN | RST), 8)
        check("closing with unread data sends a RST", g and g[5] & RST, (a, g))
        # 外から来たつながりがのこっていても、SO_REUSEADDR なら同じポートで待ちなおせる
        r = peer.again(5400, 93)
        check("a port can be listened on again while a connection to it stays", r is None, r)
        m = socket.socket(socket.AF_UNIX)
        m.connect(mon)
        m.sendall(b"system_powerdown\n")
        try:
            q.wait(20)
        except subprocess.TimeoutExpired:
            pass
        # EV_KEY (1) の KEY_POWER (116) が 1
        want = ["input: Power Button platform/LNXPWRBN:00/input\n", "event: 1 116 1 0\n"]
        check("the power button turns it off", q.poll() == 0 and all(w in text() for w in want), (q.poll(), want))
        check("no panic", "panic:" not in text())
    finally:
        q.kill()
    # カーネルが落ちたら、記録の終わりを LAN に流して (netconsole=)、起こしなおす (panic=1)。止まった CPU も見つける
    # 起こしなおしたカーネルが、前の記録を見せる (init が見つけて、電源を切る)
    t0 = time.time()
    w, secs = die(elf, img, "panic", "", ["-action", "reboot=reset"])
    check("a panic sends its last words and restarts", "panic: panicked at" in w and "last words" in w and "backtrace: 0x" in w and secs < 100, (w[-600:], secs))
    kept = re.findall(r"^kept: (.*)", open(os.path.join(out, "panic.log"), errors="replace").read().replace("\r", ""), re.M)
    m = re.match(r"-r-------- time (\d+) \[ *[\d.]+\] /proc/ai/ctl: last words$", kept[0]) if len(kept) == 1 else None
    check("the next boot has the log of the one that died", m and t0 - 5 < int(m[1]) < time.time() + 5, kept)
    # user の namespace の中の root (箱の中) には見せない: /proc/ai のほかのものと同じ (aiproc.rs の allowed)
    boxed = re.findall(r"^boxed: (.*)", open(os.path.join(out, "panic.log"), errors="replace").read().replace("\r", ""), re.M)
    check("root of a user namespace cannot read it", len(boxed) == 1 and boxed[0].endswith("Permission denied"), boxed)
    # 大きなロックを持ったまま、ほかのロックを待って、何も待たずに。言わなくても、落ちたことにして起こしなおす (3 つ同時に)
    hows = {"lockup": "soft lockup at rip=0x", "lockup_wait": "waited 20s for a lock or another CPU", "lockup_silent": "soft lockup at rip=0x"}
    # 計数器のある CPU (KVM の中) なら、自分への NMI のほうが先に見つけることもある
    hard = "Watchdog detected hard LOCKUP on cpu "
    with concurrent.futures.ThreadPoolExecutor() as ex:
        got = {how: ex.submit(die, elf, img, how, "") for how in hows}
    for how, want in hows.items():
        w, secs = got[how].result()
        check("a stuck CPU is found (%s)" % how, (want in w or hard in w) and "Comm: " in w and w.count("backtrace: 0x") and secs < 100, (w[-900:], secs))
    # どの CPU もみな止まる: カーネルの見張りも動かないので、装置の番犬 (iTCO) が起こしなおし、1 秒ごとに残していた記録が次の起動で読める
    t0 = time.time()
    die(elf, img, "lockup_all", "iTCO_wdt.heartbeat=4", ["-action", "reboot=reset"])
    log = open(os.path.join(out, "lockup_all.log"), errors="replace").read().replace("\r", "")
    m = re.search(r"^kept: -r-------- time (\d+) .*\nboxed: .*\nend: \[ *[\d.]+\] pid \d+ \(sh\): killed by signal 6", log, re.M)
    check("the chipset's watchdog restarts a frozen machine", "iTCO_wdt: the last restart was by the watchdog" in log)
    check("the next boot has the log up to the freeze", m and t0 - 5 < int(m[1]) < time.time() + 5, log[-600:])
    if bad:
        for f in ("serial", "panic", *hows, "lockup_all"):
            print("   %s.log:" % f)
            print("\n".join("   | " + l for l in open(os.path.join(out, f + ".log"), errors="replace").read().split("\n")[-30:]))
    print("x86-net: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
