#!/usr/bin/env python3
# 正しい ext4 を、こわれていると言わないか: mke2fs の作りかたを変えた像を 1 つずつ起こして、test/badext.c の仕事 (読む、書く、
# 消す、うめる) をさせ、カーネルが何も見つけず、おわったあとも e2fsck -fn がきれいか
# (revoke は、ジャーナルを手で書いて、再生を e2fsck と比べる。cut は、切りつめのとちゅうで切れた形を手で作る)
#   python3 test/goodext.py KERNEL [形...]
# しくじった数で終わる
import os
import re
import shutil
import struct
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

sys.dont_write_bytecode = True
import badext
import fragin

out = os.path.join(fragin.top, "build", "goodext")
# 名前: (MiB、mke2fs のひきすう)
KINDS = {
    "default": (64, []),
    "default-1k": (64, ["-b", "1024"]),
    "default-2k": (64, ["-b", "2048"]),
    "big": (1500, []),
    "tiny": (4, ["-b", "1024"]),
    "ext2": (40, ["-t", "ext2"]),
    "ext2-1k": (40, ["-t", "ext2", "-b", "1024"]),
    "ext3": (64, ["-t", "ext3"]),
    "ext3-1k": (64, ["-t", "ext3", "-b", "1024"]),
    "rev0": (20, ["-t", "ext2", "-b", "1024", "-E", "revision=0"]),
    "orphan-file": (64, ["-O", "orphan_file"]),
    "no-csum": (64, ["-O", "^metadata_csum"]),
    "no-64bit": (64, ["-O", "^64bit"]),
    "no-flex": (64, ["-b", "1024", "-O", "^flex_bg"]),
    "no-resize": (64, ["-b", "1024", "-O", "^resize_inode"]),
    "no-journal": (64, ["-O", "^has_journal"]),
    "no-index": (64, ["-O", "^dir_index"]),
    "no-sparse": (64, ["-b", "1024", "-O", "^sparse_super,^flex_bg,^resize_inode"]),
    "sparse2": (64, ["-b", "1024", "-O", "sparse_super2"]),
    "sparse2-one": (64, ["-b", "1024", "-O", "sparse_super2", "-E", "num_backup_sb=1"]),
    "largedir": (64, ["-O", "large_dir"]),
    "seed": (64, ["-O", "metadata_csum_seed"]),
    "inode-128": (64, ["-I", "128"]),
    "inode-512": (64, ["-I", "512"]),
    "inode-1024": (64, ["-I", "1024", "-b", "4096"]),
    "inode-bsize": (64, ["-I", "1024", "-b", "1024"]),
    "small-groups": (40, ["-b", "1024", "-g", "1024", "-N", "2048"]),
    "many-inodes": (64, ["-b", "4096", "-i", "4096"]),
    "few-inodes": (64, ["-b", "4096", "-N", "600"]),
    "flex-4": (300, ["-b", "4096", "-G", "4"]),
    "packed": (600, ["-E", "packed_meta_blocks=1"]),
    "resize": (100, ["-b", "1024", "-E", "resize=4000000"]),
    "log-end": (300, ["-J", "location=60000"]),
    "log-big": (300, ["-J", "size=64"]),
    "odd-size": (9, ["-b", "1024"]),
}


def one(job):
    name, kernel, init = job
    size, args = KINDS[name]
    d = os.path.join(out, name)
    os.makedirs(os.path.join(d, "root"))
    for x in ("dev", "proc", "sys", "tmp", "run"):
        os.mkdir(os.path.join(d, "root", x))
    shutil.copy(init, os.path.join(d, "root", "init"))
    part, disk, log = (os.path.join(d, x) for x in ("part", "disk", "log"))
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    run = lambda *a: subprocess.run(a, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    r = run("mke2fs", "-q", "-F", *(["-t", "ext4"] if "-t" not in args else []), *args, "-d", os.path.join(d, "root"), part, "%dk" % (size * 1024 + (7 if name == "odd-size" else 0)))
    if r.returncode:
        # 古い mke2fs が知らない作りかたは飛ばす
        return name, None if re.search(r"Invalid|Bad option|Bad extended", r.stdout) else "mke2fs: " + r.stdout.strip()
    r = run("e2fsck", "-fn", part)
    if r.returncode:
        return name, "e2fsck before: " + r.stdout.strip()[-300:]
    os.rename(part, disk)
    why, seen = [], []
    for more in (" badext.make", " badext.mix"):
        making = more == " badext.make"
        text, late = badext.machine(kernel, disk, log, 120, b"badext: made" if making else b"\0", more, "/dev/vda")
        seen += [x for x in text.split("\n") if "extfs: " in x]
        if os.environ.get("AIOS_SECOND") and not making and not ("second: umount: ok" in text and "second: the disk is free" in text):
            why.append("not unmounted: " + " / ".join(x for x in text.split("\n") if "second: " in x))
        if ("badext: made" if making else "badext: done 0") not in text or late:
            why.append("not done: " + " / ".join(text.strip().split("\n")[-3:])[:300])
        if not making and "mapmix: 0 failed" not in text:
            why.append("mapmix: " + " / ".join(x for x in text.split("\n") if "mapmix" in x)[:300])
        why += [x for x in text.split("\n") if "corrupted" in x or "panicked" in x or "bad orphan" in x or "orphan list" in x][:4]
    r = run("e2fsck", "-fn", disk)
    if r.returncode:
        why.append("e2fsck after: " + r.stdout.strip()[-400:])
    if not why:
        shutil.rmtree(d)
    return name, "; ".join(why)


def revoke(kernel, init):
    """ジャーナルに手で書いたもの: コミットした書きこみ、コミットした取り消し、コミットしていない取り消し。aios の再生が、
    e2fsck の再生と同じになるか"""
    d = os.path.join(out, "revoke")
    os.makedirs(os.path.join(d, "root"))
    for x in ("dev", "proc", "sys", "tmp", "run"):
        os.mkdir(os.path.join(d, "root", x))
    shutil.copy(init, os.path.join(d, "root", "init"))
    for i in range(4):
        with open(os.path.join(d, "root", "f%d" % i), "wb") as f:
            f.write(b"old%d" % i * 256)
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    disk, log = os.path.join(d, "disk"), os.path.join(d, "log")
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-b", "1024", "-J", "size=1", "-O", "^metadata_csum,^64bit", "-d", os.path.join(d, "root"), disk, "16m"], check=True, env=env, stderr=subprocess.DEVNULL)
    m = badext.Img(open(disk, "rb").read())
    at = [m.b.find(b"old%d" % i * 256) // 1024 for i in range(4)]
    log0 = m.b.find(struct.pack(">II", badext.JMAGIC, 4)) // 1024
    seq, n = struct.unpack(">I", m.b[log0 * 1024 + 0x18:log0 * 1024 + 0x1C])[0], [log0 + 1]

    def put(data):
        m.b[n[0] * 1024:n[0] * 1024 + 1024] = data.ljust(1024, b"\0")
        n[0] += 1

    head = lambda kind, s: struct.pack(">III", badext.JMAGIC, kind, s)
    # 1: f0 から f3 を書く。2: f1 を取り消す。3: f2 をもう 1 度書いて f3 も取り消すが、コミットがない
    put(head(1, seq) + b"".join(struct.pack(">IHH", b, 0, (2 if i else 0) | (8 if i == 3 else 0)) + (b"" if i else b"\0" * 16) for i, b in enumerate(at)))
    for i in range(4):
        put(b"new%d" % i * 256)
    put(head(2, seq))
    put(head(5, seq + 1) + struct.pack(">II", 20, at[1])), put(head(2, seq + 1))
    put(head(1, seq + 2) + struct.pack(">IHH", at[2], 0, 8)), put(b"bad2" * 256), put(head(5, seq + 2) + struct.pack(">II", 20, at[3]))
    j = log0 * 1024
    m.b[j + 0x1C:j + 0x20] = struct.pack(">I", 1)
    m.b[j + 0x28:j + 0x2C] = struct.pack(">I", 1)
    m.put(1024 + 96, m.get(1024 + 96) | 4)
    for x in (disk, disk + ".e2fsck"):
        with open(x, "wb") as f:
            f.write(m.b)
    subprocess.run(["e2fsck", "-fy", disk + ".e2fsck"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    text, _ = badext.machine(kernel, disk, log, 60, b"badext: made", " badext.make", "/dev/vda")
    got = []
    for x in (disk, disk + ".e2fsck"):
        b = open(x, "rb").read()
        got.append(" ".join(b[a * 1024:a * 1024 + 4].decode(errors="replace") for a in at))
    ok = got[0] == got[1] == "new0 old1 new2 new3" and "journal replayed" in text
    if ok:
        shutil.rmtree(d)
    return "revoke", "" if ok else "aios: %s, e2fsck: %s" % tuple(got)


def cut(kernel, init):
    """切りつめのとちゅうで切れたもの (大きさは変わって orphan の並びにあり、その先のブロックがのこっている): マウントが外しおわるか。
    大きいほうは、根に枝が 2 つある 3 段の木 (e2fsck 1.47 は、これの片づけをまちがえる)"""
    d = os.path.join(out, "cut")
    os.makedirs(os.path.join(d, "root"))
    for x in ("dev", "proc", "sys", "tmp", "run"):
        os.mkdir(os.path.join(d, "root", x))
    shutil.copy(init, os.path.join(d, "root", "init"))
    text = {"big": b"".join(b"%07d " % i * 128 + b"\0" * 1024 for i in range(8000)), "small": b"".join(b"%07d " % i * 128 + b"\0" * 1024 for i in range(100))}
    for n, b in text.items():
        # (badext.c は /tmp の中にはさわらない)
        with open(os.path.join(d, "root", "tmp", n), "wb") as f:
            f.write(b)
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    run = lambda *a: subprocess.run(a, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout
    disk, log, cmds = (os.path.join(d, x) for x in ("disk", "log", "cmds"))
    run("mke2fs", "-q", "-F", "-t", "ext4", "-b", "1024", "-d", os.path.join(d, "root"), disk, "64m")
    big, small = (int(re.search(r"Inode: (\d+)", run("debugfs", "-R", "stat /tmp/" + n, disk)).group(1)) for n in ("big", "small"))
    roots = len(re.findall(r"^ 0/ 2 ", run("debugfs", "-R", "ex /tmp/big", disk), re.M))
    with open(cmds, "w") as f:
        f.write("sif /tmp/big size 5000\nsif /tmp/big dtime %d\nsif /tmp/small size 0\nsif /tmp/small dtime 0\nssv last_orphan %d\n" % (small, big))
    run("debugfs", "-w", "-f", cmds, disk)
    said, _ = badext.machine(kernel, disk, log, 60, b"\0", "", "/dev/vda")
    why = [] if roots == 2 else ["the tree has %d branches, not 2 of 3 levels" % roots]
    if "freed 0 orphan inode(s), finished 2 truncate(s)" not in said:
        why.append("said: " + " / ".join(x for x in said.split("\n") if "extfs: " in x)[:300])
    r = subprocess.run(["e2fsck", "-fn", disk], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if r.returncode:
        why.append("e2fsck after: " + r.stdout.strip()[-400:])
    got = os.path.join(d, "got")
    run("debugfs", "-R", "dump /tmp/big " + got, disk)
    if open(got, "rb").read() != text["big"][:5000]:
        why.append("what stays is not right")
    if not why:
        shutil.rmtree(d)
    return "cut", "; ".join(why)


# 手で作る像
HAND = {"revoke": revoke, "cut": cut}


def main():
    kernel, names = sys.argv[1], sys.argv[2:] or [*KINDS, *HAND]
    if os.path.isdir(out):
        shutil.rmtree(out)
    os.makedirs(out)
    init = badext.compile_init(kernel, os.path.join(out, "init"))
    bad = 0
    with ThreadPoolExecutor(max(2, (os.cpu_count() or 2) // 2)) as pool:
        for name, why in pool.map(lambda n: HAND[n](kernel, init) if n in HAND else one((n, kernel, init)), names):
            print("%s %s%s" % ("FAIL" if why else "skip" if why is None else "ok  ", name, ": " + why if why else ""), flush=True)
            bad += bool(why)
    print("goodext: %d images, %d failed" % (len(names), bad))
    return bad


if __name__ == "__main__":
    sys.exit(main())
