#!/usr/bin/env python3
# こわれた ext4 のルートで、カーネルが落ちないか、止まらないか、区画の外に書かないか: test/badext.c を /init にした像をいちど
# 起こして中身を作り、その像のスーパーブロック、グループ、inode、extent、ディレクトリ、xattr、ジャーナルをこわしては起こす
# (1 つの像に 1 回)。チェックサムは合わせなおす (わざと作った像の形)。種は決まっている
#   python3 test/badext.py KERNEL [--data] [N (形ごとに。既定 120)] [形[:こわし方][:番号]...]
#     --data: ルートは無事なもので、こわした像は loop につないでマウントする (ルートのほかの ext4。chroot の中で同じことをして、外す)
#     KERNEL は aarch64 の Image か x86_64 の ELF。e2fsprogs がいる。形: plain (チェックサムなし、1 KiB)、old (間接ブロック)、
#     csum (metadata_csum、4 KiB)。こわし方の uninit は、言ったときだけ。番号をつければその 1 つだけで、記録と像を build/badext に残す
# AIOS_SECOND=1 なら、像をルートでなく 2 つめのディスク (SATA。x86_64 だけ) にして、test/second.c がマウントして chroot する。
# しくじった数で終わる
import atexit
import glob
import os
import random
import re
import shutil
import struct
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor

sys.dont_write_bytecode = True
import fragin

out = os.path.join(fragin.top, "build", "badext")
MB = 1 << 20
SIZE = 16 * MB
SHAPES = {
    "plain": ["-t", "ext4", "-b", "1024", "-J", "size=1", "-O", "^metadata_csum"],
    "old": ["-t", "ext3", "-b", "1024", "-J", "size=1", "-O", "^metadata_csum,^extent,dir_index"],
    "csum": ["-t", "ext4", "-b", "4096", "-J", "size=4"],
}
DATA = False
GUARD = b"\xee" * MB
# カーネルがみずから止まるもの: 像がこわれて、init を起こせない
FINE = re.compile(r"user_init: cannot exec|init exited with|no root")
JMAGIC = 0xC03B3998

T = []
for i in range(256):
    c = i
    for _ in range(8):
        c = c >> 1 ^ (0x82F63B78 if c & 1 else 0)
    T.append(c)


def crc(c, b):
    for x in b:
        c = T[(c ^ x) & 255] ^ c >> 8
    return c


class Img:
    """ext4 の像。get / put は小さい順、番号は i"""
    def __init__(self, data):
        self.b = bytearray(data)
        self.bs = 1024 << self.get(1024 + 24)
        self.first, self.bpg, self.ipg = (self.get(1024 + o) for o in (20, 32, 40))
        self.isz = self.get(1024 + 88, 2)
        self.bits64 = self.get(1024 + 96) & 0x80 != 0
        self.dsz = self.get(1024 + 0xFE, 2) if self.bits64 else 32
        self.blocks = self.get(1024 + 4)
        self.groups = -(-(self.blocks - self.first) // self.bpg)
        self.csum = self.get(1024 + 100) & 0x400 != 0
        self.seed = self.get(1024 + 0x270) if self.get(1024 + 96) & 0x2000 else crc(0xFFFFFFFF, self.b[1024 + 0x68:1024 + 0x78])
        self.used = [i for i in range(1, self.ipg * self.groups + 1) if self.get(self.inode(i), 2) and (i == 2 or i >= 8)]
        self.dirty = set()      # チェックサムを直す inode

    def get(self, at, n=4):
        return int.from_bytes(self.b[at:at + n], "little")

    def put(self, at, v, n=4):
        self.b[at:at + n] = (v & (1 << 8 * n) - 1).to_bytes(n, "little")

    def gd(self, g):
        return (self.first + 1) * self.bs + g * self.dsz

    def inode(self, i):
        g, k = divmod(i - 1, self.ipg)
        return self.get(self.gd(g) + 8) * self.bs + k * self.isz

    def mode(self, i):
        return self.get(self.inode(i), 2) & 0xF000

    def nodes(self, i):
        """inode の extent の木か間接ブロックの、ブロックにあるもの (番地)"""
        at, got = self.inode(i) + 40, []
        if self.get(self.inode(i) + 32) & 0x80000:
            def down(a):
                if self.get(a, 2) == 0xF30A and self.get(a + 6, 2) and len(got) < 60:
                    for k in range(min(self.get(a + 2, 2), 340)):
                        c = self.get(a + 12 + 12 * k + 4) * self.bs
                        if 0 < c < len(self.b):
                            got.append(c)
                            down(c)
            down(at)
        else:
            for k in range(12, 15):
                c = self.get(at + 4 * k) * self.bs
                if 0 < c < len(self.b):
                    got.append(c)
        return got

    def data(self, i):
        """中身のブロックの番地 (並びの順)"""
        at, got = self.inode(i) + 40, []
        if self.get(self.inode(i) + 32) & 0x80000:
            for a in [at] + self.nodes(i):
                if self.get(a, 2) == 0xF30A and not self.get(a + 6, 2):
                    for k in range(self.get(a + 2, 2)):
                        e = a + 12 + 12 * k
                        n, p = self.get(e + 4, 2), self.get(e + 8)
                        got += [(p + x) * self.bs for x in range(n if n <= 32768 else n - 32768)]
        else:
            got = [self.get(at + 4 * k) * self.bs for k in range(12)]
            for k, a in enumerate(self.nodes(i)[:2]):
                l = [self.get(a + 4 * x) * self.bs for x in range(self.bs // 4)]
                got += l if k == 0 else [self.get(y + 4 * x) * self.bs for y in l if y for x in range(self.bs // 4)]
        return [x for x in got if 0 < x < len(self.b)]

    def seal(self):
        """変えたところのチェックサムを合わせなおす (inode、グループ、スーパーブロック)"""
        if not self.csum:
            return
        for i in self.dirty:
            a = self.inode(i)
            if not 0 < a < len(self.b) - self.isz:
                continue
            d = bytearray(self.b[a:a + self.isz])
            big = self.isz > 128 and int.from_bytes(d[128:130], "little") >= 4
            d[0x7C:0x7E] = b"\0\0"
            if big:
                d[0x82:0x84] = b"\0\0"
            c = crc(crc(crc(self.seed, struct.pack("<I", i)), d[100:104]), d)
            self.put(a + 0x7C, c, 2)
            if big:
                self.put(a + 0x82, c >> 16, 2)
        for g in range(self.groups):
            a = self.gd(g)
            d = bytearray(self.b[a:a + self.dsz])
            d[30:32] = b"\0\0"
            self.put(a + 30, crc(crc(self.seed, struct.pack("<I", g)), d), 2)
        self.put(1024 + 0x3FC, crc(0xFFFFFFFF, self.b[1024:1024 + 0x3FC]))


def value(r, old, n):
    top = (1 << 8 * n) - 1
    return r.choice([0, 1, 2, 3, r.randrange(256), top, top - 1, top >> 1, (top >> 1) + 1, old + 1, old - 1, old * 2, old // 2, old ^ 1 << r.randrange(8 * n), r.randrange(top + 1), r.randrange(1 << 14)]) & top


def poke(r, m, at, n):
    old = m.get(at, n)
    v = value(r, old, n)
    m.put(at, v, n)
    return "%#x:%d %#x->%#x" % (at, n, old, v)


SB = [(0, 4), (4, 4), (12, 4), (16, 4), (20, 4), (24, 4), (28, 4), (32, 4), (36, 4), (40, 4), (76, 4), (84, 4), (88, 2), (92, 4), (96, 4), (100, 4), (0xCE, 2), (0xE0, 4), (0xE8, 4),
      (0xFC, 1), (0xFE, 2), (0x104, 4), (0x150, 4), (0x158, 4), (0x15C, 2), (0x15E, 2), (0x174, 1), (0x175, 1), (0x24C, 4), (0x270, 4)]


def bad_sb(r, m):
    return "sb " + ", ".join(poke(r, m, 1024 + o, n) for o, n in r.sample(SB, r.choice([1, 1, 1, 2])))


def bad_gd(r, m):
    o, n = r.choice([(0, 4), (4, 4), (8, 4), (12, 2), (14, 2), (16, 2), (18, 2), (28, 2)] + ([(0x20, 4), (0x24, 4), (0x28, 4)] if m.dsz >= 64 else []))
    return "gd " + poke(r, m, m.gd(r.randrange(m.groups)) + o, n)


def bad_uninit(r, m):
    """使っているグループに「まだ何も使っていない」の印 (BLOCK_UNINIT、INODE_UNINIT): 信じれば、動いている /init の上にも書く
    (HOWS には入れない。csum:uninit:0 のように言って)"""
    return "uninit " + ", ".join("gd %d" % g for g in range(m.groups) if m.put(m.gd(g) + 0x12, m.get(m.gd(g) + 0x12, 2) | r.choice([2, 3]), 2) is None)


def init_blocks(m):
    """/init の中身のブロックの番地"""
    want = open(os.path.join(out, "root", "init"), "rb").read()
    for i in m.used:
        if m.mode(i) == 0x8000 and m.get(m.inode(i) + 4) == len(want) and b"".join(m.b[a:a + m.bs] for a in m.data(i))[:len(want)] == want:
            return m.data(i)
    sys.exit("badext: no /init in the image")


def some_inode(r, m):
    i = r.choice([2, 2, 8] + m.used[-12:] * 2 + r.sample(m.used, 3) + [i for i in m.used if m.mode(i) == 0x4000] * 2)
    m.dirty.add(i)
    return i


def bad_inode(r, m):
    i = some_inode(r, m)
    f = [(0, 2), (4, 4), (4, 4), (20, 4), (26, 2), (28, 4), (32, 4), (104, 4), (108, 4), (118, 2), (128, 2)]
    return "inode %d " % i + ", ".join(poke(r, m, m.inode(i) + o, n) for o, n in r.sample(f, r.choice([1, 1, 2])))


def bad_tree(r, m):
    i = some_inode(r, m)
    a = r.choice([m.inode(i) + 40] * 2 + m.nodes(i))
    w = 60 if a % m.bs else 200
    o, n = r.choice([(0, 2), (2, 2), (2, 2), (4, 2), (6, 2), (6, 2), (12, 4), (16, 2), (18, 2), (20, 4), (16, 4), (4 * r.randrange(w // 4), 4), (4 * r.randrange(w // 4), 4)])
    return "tree of inode %d " % i + poke(r, m, a + o, n)


def bad_dir(r, m):
    i = r.choice([i for i in m.used if m.mode(i) == 0x4000])
    a = r.choice(m.data(i)[:12] or [m.inode(2)])
    o, seen = 0, []
    while o + 8 <= m.bs and len(seen) < 60:
        seen.append(o)
        o += max(m.get(a + o + 4, 2), 8)
    f, n = r.choice([(0, 4), (4, 2), (4, 2), (6, 1), (7, 1), (8, 1), (8, 2)])
    return "dir %d " % i + poke(r, m, a + r.choice(seen[:3] + seen) + f, n)


def bad_index(r, m):
    dirs = [i for i in m.used if m.mode(i) == 0x4000 and m.get(m.inode(i) + 32) & 0x1000]
    if not dirs:
        return bad_dir(r, m)
    i = r.choice(dirs)
    a = m.data(i)[0]
    o, n = r.choice([(24, 4), (28, 1), (29, 1), (30, 1), (31, 1), (32, 2), (34, 2), (36, 4), (40, 4), (44, 4), (48, 4), (52, 4)])
    return "index of dir %d " % i + poke(r, m, a + o, n)


def bad_xattr(r, m):
    has = [i for i in m.used if m.get(m.inode(i) + 104)]
    i = r.choice(has or [2])
    a = m.get(m.inode(i) + 104) * m.bs
    if not has or r.randrange(3) == 0:     # inode の中のもの
        i = r.choice(m.used[-12:])
        a = m.inode(i) + 128 + m.get(m.inode(i) + 128, 2) - 28
        m.dirty.add(i)
    o, n = r.choice([(0, 4), (4, 4), (8, 4), (12, 4)] + [(32 + 20 * k + f, w) for k in range(3) for f, w in ((0, 1), (1, 1), (2, 2), (4, 4), (8, 4), (16, 2))])
    return "xattr of inode %d " % i + poke(r, m, a + o, n)


def bad_bitmap(r, m):
    a = m.get(m.gd(r.randrange(m.groups)) + r.choice([0, 4])) * m.bs
    how = r.randrange(3)
    m.b[a:a + m.bs] = b"\xff" * m.bs if how == 0 else b"\0" * m.bs if how == 1 else r.randbytes(m.bs)
    return "bitmap at %#x: %s" % (a, ("ones", "zeros", "noise")[how])


def bad_any(r, m):
    a = r.choice([1024, m.gd(0), m.inode(r.choice(m.used)) & -m.bs] + [x for i in m.used[-12:] for x in m.nodes(i)] + m.data(2))
    k = r.randrange(1, 40)
    for _ in range(k):
        m.b[a + r.randrange(m.bs)] = r.randrange(256)
    m.dirty.update(i for i in m.used if m.inode(i) & -m.bs == a & -m.bs)
    return "%d bytes in the block at %#x" % (k, a)


def bad_journal(r, m):
    """書き終えたトランザクションの残ったジャーナルを作って、そこをこわす"""
    j = m.data(8)
    jb = lambda k: j[k % len(j)]
    be = lambda at, v, n=4: m.b.__setitem__(slice(at, at + n), (v & (1 << 8 * n) - 1).to_bytes(n, "big"))
    gb = lambda at, n=4: int.from_bytes(m.b[at:at + n], "big")
    m.put(1024 + 96, m.get(1024 + 96) | 4)
    s, inc = j[0], gb(j[0] + 0x28)
    v3, b64 = inc & 0x10 != 0, inc & 2 != 0
    seed = crc(0xFFFFFFFF, m.b[s + 0x30:s + 0x40])
    first, seq = gb(s + 0x14), 7000 + r.randrange(1000)
    note, at = [], first
    be(s + 0x18, seq), be(s + 0x1C, first)
    odd = lambda: r.choice([0, 1, 2, m.first, m.first + 1, m.blocks - 1, m.blocks, m.blocks + 5, SIZE // m.bs + 3, 0xFFFFFFFF, 1 << 31, (1 << 55) + 9, (1 << 54) + 2, r.randrange(m.blocks), j[0] // m.bs, r.randrange(1 << 40)])
    what = r.choice(["super", "super", "target", "target", "flags", "revoke", "data", "commit", "long"])
    for t in range(r.choice([1, 2, 3])):
        d, tags = jb(at), r.choice([1, 3, 8])
        m.b[d:d + m.bs] = b"\0" * m.bs
        be(d, JMAGIC), be(d + 4, 1), be(d + 8, seq)
        o, k = 12, 0
        for k in range(tags):
            to = r.choice([m.inode(r.choice(m.used)) // m.bs, m.gd(0) // m.bs, m.first, r.choice(m.data(2)) // m.bs])
            body = bytearray(m.b[to * m.bs:to * m.bs + m.bs])
            if what == "target" and r.randrange(2):
                to = odd()
                note.append("target %#x" % to)
            if what == "data" and r.randrange(2):
                for _ in range(r.randrange(1, 60)):
                    body[r.randrange(m.bs)] = r.randrange(256)
                note.append("noise to %#x" % to)
            x = jb(at + 1 + k)
            m.b[x:x + m.bs] = body
            fl = (2 if k else 0) | (8 if k == tags - 1 else 0)
            if what == "flags" and r.randrange(2):
                fl = r.randrange(16)
                note.append("flags %d" % fl)
            size = 16 if v3 else 12 if b64 else 8
            if o + size + 16 > m.bs - 4:
                break
            be(d + o, to)
            if v3:
                be(d + o + 4, fl), be(d + o + 8, to >> 32), be(d + o + 12, crc(crc(seed, seq.to_bytes(4, "big")), body))
            else:
                be(d + o + 6, fl, 2)
                if b64:
                    be(d + o + 8, to >> 32)
            o += size + (0 if fl & 2 else 16)
        if v3:
            be(d + m.bs - 4, crc(seed, m.b[d:d + m.bs]))
        at += 2 + k
        if what == "revoke" or r.randrange(4) == 0:
            x = jb(at)
            m.b[x:x + m.bs] = r.randbytes(m.bs) if what == "revoke" else b"\0" * m.bs
            be(x, JMAGIC), be(x + 4, 5), be(x + 8, seq)
            n = r.choice([0, 1, 15, 16, 17, 20, 24, m.bs - 1, m.bs, m.bs + 1, 0x7FFFFFFF, 0xFFFFFFFF]) if what == "revoke" else 24
            be(x + 12, n)
            note.append("revoke count %#x" % n)
            at += 1
        x = jb(at)
        m.b[x:x + m.bs] = b"\0" * m.bs
        be(x, JMAGIC), be(x + 4, 2), be(x + 8, seq + (1 if what == "commit" and r.randrange(2) else 0))
        if v3:
            be(x + 16, crc(seed, m.b[x:x + m.bs]))
        at += 1
        seq += 1
    if what == "long":      # おわりの印のない記述ブロックでジャーナルをうめる
        for k in range(1, len(j)):
            be(j[k], JMAGIC), be(j[k] + 4, r.choice([1, 1, 2, 5])), be(j[k] + 8, gb(s + 0x18) + (0 if r.randrange(3) else k))
    if what == "super":
        for o in r.sample([0xC, 0x10, 0x10, 0x14, 0x14, 0x18, 0x1C, 0x1C, 0x28, 4, 0x40], r.choice([1, 1, 2])):
            v = r.choice([0, 1, 2, first - 1, len(j) - 1, len(j), len(j) + 1, 0x7FFFFFFF, 0xFFFFFFFF, r.randrange(len(j)), r.randrange(1 << 32)]) if o != 0x28 else r.randrange(0x20)
            be(s + o, v)
            note.append("jsb %#x=%#x" % (o, v))
    if v3 and gb(s + 0x28) & 0x18:
        be(s + 0xFC, 0), be(s + 0xFC, crc(0xFFFFFFFF, m.b[s:s + 1024]))
    return "journal %s: %s" % (what, ", ".join(note[:6]))


HOWS = [bad_sb, bad_gd, bad_inode, bad_tree, bad_dir, bad_index, bad_xattr, bad_bitmap, bad_any, bad_journal]


LOCK = threading.Lock()


def second_root(kernel):
    """AIOS_SECOND のときの小さなルート (test/second.c)"""
    d = os.path.join(fragin.top, "build", "second")
    img = os.path.join(d, "root-" + str(os.getpid()))
    with LOCK:
        if not os.path.exists(img):
            r = os.path.join(d, "tree")
            for x in ("dev", "proc", "sys", "tmp", "run", "m"):
                os.makedirs(os.path.join(r, x), exist_ok=True)
            compile_init(kernel, os.path.join(r, "init"), "second.c")
            env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
            subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-d", r, img, "16m"], check=True, env=env, stderr=subprocess.DEVNULL)
            atexit.register(os.remove, img)
    return img


def machine(kernel, disk, log, limit, stop=b"\0", more="", root="/dev/vda1"):
    """起こして、おわりか stop か limit 秒まで。(記録, 時間切れか)"""
    head = open(kernel, "rb").read(64)
    arm = head[:4] != b"\x7fELF" or head[18] == 183
    kvm = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    hvf = sys.platform == "darwin"
    if arm:
        q = ["qemu-system-aarch64", "-global", "virtio-mmio.force-legacy=false", "-M", "virt", "-accel", "hvf" if hvf else "tcg", "-cpu", "host" if hvf else "max"]
    else:
        q = ["qemu-system-x86_64", "-M", "q35", "-accel", kvm, "-cpu", "host" if kvm == "kvm" else "max"]
    second = os.environ.get("AIOS_SECOND")
    if second:
        root, more = "/dev/vda", more + " aios.disks=all second=" + root.replace("/dev/vd", "sd")
    q += ["-smp", "2", "-m", "512M", "-display", "none", "-serial", "file:" + log, "-no-reboot", "-kernel", kernel, "-append", "root=%s rw init=/init panic=1 console=" % root + ("ttyAMA0" if arm else "ttyS0") + more,
          "-drive", "file=%s,if=none,format=raw,cache=unsafe,id=r" % (second_root(kernel) + ",snapshot=on" if second else disk), "-device", "virtio-blk-%s,drive=r" % ("device" if arm else "pci")]
    if second:
        q += ["-drive", "file=%s,if=none,format=raw,cache=unsafe,id=s" % disk, "-device", "ide-hd,drive=s,bus=ide.0"]
    if os.environ.get("AIOS_MORE"):
        # もう 1 台 (/dev/vdb。test/hugeext.py)
        q += ["-drive", "file=%s,if=none,format=raw,cache=unsafe,id=m" % os.environ["AIOS_MORE"], "-device", "virtio-blk-%s,drive=m" % ("device" if arm else "pci")]
    open(log, "w").close()
    p = subprocess.Popen(q, stdin=subprocess.DEVNULL)
    end, text, late = time.time() + limit, b"", True
    while time.time() < end:
        done = p.poll() is not None
        text = open(log, "rb").read()
        if done or b"panicked at" in text and b"backtrace" in text or stop in text:
            late = False
            break
        time.sleep(0.05)
    time.sleep(0.1 if b"panicked at" in text and p.poll() is None else 0)
    p.kill()
    p.wait()
    return open(log, "rb").read().replace(b"\r", b"").decode(errors="replace"), late


def disk_of(fs, at):
    # MBR: 1 MiB から像。前とうしろに見張りの字
    entry = struct.pack("<B3sB3sII", 0, b"\xfe\xff\xff", 0x83, b"\xfe\xff\xff", MB // 512, SIZE // 512)
    with open(at, "wb") as f:
        f.write(b"\0" * 440 + struct.pack("<IH", 0x5E1F0003, 0) + entry + b"\0" * 48 + b"\x55\xaa" + GUARD[512:])
        f.write(fs)
        f.write(GUARD)


def compile_init(kernel, to, source="badext.c", more=()):
    head = open(kernel, "rb").read(64)
    arm = head[:4] != b"\x7fELF" or head[18] == 183
    zig = sorted(glob.glob(os.path.join(os.environ.get("AIOS_ZIG", os.path.join(fragin.top, "build", "zig")), "*", "zig")))
    cc = [zig[-1], "cc", "-target", ("aarch64" if arm else "x86_64") + "-linux-musl"] if zig else ["gcc"]
    subprocess.run(cc + ["-O2", "-static", "-w", "-s", "-o", to, *more, os.path.join(fragin.top, "test", source)], check=True)
    return to


def build(shape, kernel):
    """中身を作った像 (いちど起こして)"""
    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("dev", "proc", "sys", "tmp", "run"):
        os.makedirs(os.path.join(root, d))
    compile_init(kernel, os.path.join(root, "init"))
    part, disk = os.path.join(out, "part"), os.path.join(out, "disk-" + shape)
    if os.path.exists(part):
        os.remove(part)
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    subprocess.run(["mke2fs", "-q", "-F", *SHAPES[shape], "-U", "5e1f0003-0000-4000-8000-000000000002", "-I", "256", "-N", "1024", "-E", "root_owner=0:0,hash_seed=5e1f0003-0000-4000-8000-000000000001", "-d", root, part, "%dk" % (SIZE >> 10)], check=True, env=env, stderr=subprocess.DEVNULL)
    disk_of(open(part, "rb").read(), disk)
    os.remove(part)
    text, _ = machine(kernel, disk, os.path.join(out, "make-" + shape), 60, b"badext: made", " badext.make")
    if "badext: made" not in text:
        sys.exit("badext: cannot make the image: " + text[-600:])
    fs = open(disk, "rb").read()[MB:MB + SIZE]
    os.remove(disk)
    return fs


def data_disk(name, fs, at):
    """無事なルートに、こわした像を /img として"""
    root = os.path.join(out, "root-" + name.replace(":", "-"))
    for d in ("dev", "proc", "sys", "tmp", "run", "mnt"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(os.path.join(out, "root", "init"), root)
    open(os.path.join(root, "img"), "wb").write(fs)
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, at, "40M"], check=True, env=env, stderr=subprocess.DEVNULL)
    shutil.rmtree(root)


def one(job):
    shape, how, n, kernel, fs, keep = job
    name = "%s:%s:%d" % (shape, how.__name__[4:], n)
    r, m = random.Random(name), Img(fs)
    what = how(r, m)
    m.seal()
    disk, log = (os.path.join(out, x + name.replace(":", "-")) for x in ("disk-", "log-"))
    data_disk(name, bytes(m.b), disk) if DATA else disk_of(bytes(m.b), disk)
    if keep:
        shutil.copy(disk, disk + ".before")
    t0 = time.time()
    text, late = machine(kernel, disk, log, float(os.environ.get("AIOS_BADEXT_SECS", "20")), **(dict(more=" badext.data", root="/dev/vda") if DATA else {}))
    why = ""
    panic = re.search(r"panicked at.*(\n.*)?", text)
    if panic and not FINE.search(panic.group(0)):
        why = panic.group(0).replace("\n", " ")[:200]
    elif late:
        why = "it stopped after: " + " / ".join(text.strip().split("\n")[-2:])[:200]
    if DATA:
        if "badext: done" not in text or "badext: cannot" in text:
            why += " " + (re.findall(r"badext: cannot.*", text) or ["it did not finish"])[0]
    else:
        with open(disk, "rb") as f:
            d = f.read(MB)
            f.seek(MB + SIZE)
            if d[512:] != GUARD[512:] or f.read() != GUARD:
                why += " it wrote outside the partition"
        if how is bad_uninit:
            now = open(disk, "rb").read()[MB:]
            over = [a // m.bs for a in init_blocks(m) if now[a:a + m.bs] != m.b[a:a + m.bs]]
            why += " it wrote over the running /init: blocks %s" % over if over else ""
    if not keep:
        os.remove(disk)
        if not why:
            os.remove(log)
    ran = "done" if "badext: done 0" in text else "not all" if "at read" in text else "no root"
    return name, what, why, ran, time.time() - t0


def main():
    global DATA
    DATA = "--data" in sys.argv
    kernel, args = sys.argv[1], [a for a in sys.argv[2:] if a != "--data"]
    count = int(args.pop(0)) if args and args[0].isdigit() else 120
    os.makedirs(out, exist_ok=True)
    for f in glob.glob(os.path.join(out, "*-*")):
        os.remove(f)
    jobs = []
    for a in args or SHAPES:
        shape, how, n = (a.split(":") + ["", ""])[:3]
        fs = build(shape, kernel)
        hows = [h for h in (HOWS + [bad_uninit] if how else HOWS) if how in ("", h.__name__[4:])]
        jobs += [(shape, hows[k % len(hows)], k // len(hows), kernel, fs, False) for k in range(count)] if not n else [(shape, hows[0], int(n), kernel, fs, True)]
    bad, ran, places = 0, {}, {}
    with ThreadPoolExecutor(int(os.environ.get("AIOS_BADEXT_JOBS", max(2, (os.cpu_count() or 2) * 3 // 4)))) as pool:
        for name, what, why, r, secs in pool.map(one, jobs):
            ran[r] = ran.get(r, 0) + 1
            if why or jobs[0][5]:
                print("%s %s (%s) %.1f s, %s: %s" % ("FAIL" if why else "ok", name, what, secs, r, why), flush=True)
            if why:
                bad += 1
                k = re.sub(r"\d+ but|index is \d+|index \d+|length \d+|\d+ out of|len is \d+", "N", re.sub(r"it stopped after.*", "it stopped", why))[:110]
                places[k] = places.get(k, 0) + 1
    for k, v in sorted(places.items(), key=lambda x: -x[1]):
        print("%4d x %s" % (v, k))
    print("badext: %d images (%s), %d failed" % (len(jobs), ", ".join("%d %s" % (v, k) for k, v in sorted(ran.items())), bad))
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
