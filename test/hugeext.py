#!/usr/bin/env python3
# 1 TB の ext4 (穴あきの像) で、まだ使っていないグループへ書いても、カーネルのヒープがふくらまず、書いたものが読めて、おわったあとの
# e2fsck -fn もきれいか (中の仕事は test/hugeext.c)。ほんとうに新しいグループを使いはじめたかも、像の印 (BLOCK_UNINIT) の数で見る
#   python3 test/hugeext.py KERNEL
import os
import shutil
import struct
import subprocess
import sys

sys.dont_write_bytecode = True
import badext
import fragin

out = os.path.join(fragin.top, "build", "hugeext")
env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")


def run(*a):
    return subprocess.run(a, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)


def fresh(disk):
    """BLOCK_UNINIT のグループの数 (4 KiB のブロック、64 バイトの記述子)"""
    with open(disk, "rb") as f:
        f.seek(1024)
        sb = f.read(1024)
        blocks = struct.unpack_from("<I", sb, 4)[0] | struct.unpack_from("<I", sb, 0x150)[0] << 32
        groups = -(-blocks // struct.unpack_from("<I", sb, 0x20)[0])
        f.seek(4096)
        gdt = f.read(groups * 64)
    return sum(gdt[g * 64 + 0x12] >> 1 & 1 for g in range(groups)), groups


def main():
    kernel = sys.argv[1]
    shutil.rmtree(out, ignore_errors=True)
    for d in ("dev", "proc", "sys", "mnt", "tmp"):
        os.makedirs(os.path.join(out, "root", d))
    badext.compile_init(kernel, os.path.join(out, "root", "init"), "hugeext.c")
    root, disk, log = (os.path.join(out, x) for x in ("root.img", "disk", "log"))
    for a in (["-d", os.path.join(out, "root"), root, "40M"], ["-b", "4096", "-J", "size=16", "-E", "lazy_itable_init=1", disk, "1000G"]):
        r = run("mke2fs", "-q", "-F", "-r", "1", "-t", "ext4", "-O", "64bit,metadata_csum", *a)
        if r.returncode:
            sys.exit("mke2fs: " + r.stdout)
    before, groups = fresh(disk)
    os.environ.pop("AIOS_SECOND", None)
    os.environ["AIOS_MORE"] = disk
    text, late = badext.machine(kernel, root, log, 110, b"hugeext: done", " aios.disks=all", "/dev/vda")
    for x in text.split("\n"):
        if x.startswith(("ok: ", "FAIL: ", "the heap's", "hugeext:")) or "panicked" in x or "corrupted" in x or "heap: " in x or "memory allocation" in x:
            print(x)
    bad = "hugeext: done, 0 failed" not in text or late or "corrupted" in text
    after, _ = fresh(disk)
    print("%s: %d of %d groups were used for the first time" % ("ok" if before - after >= 20 else "FAIL", before - after, groups))
    bad |= before - after < 20
    r = run("e2fsck", "-fn", disk)
    print("%s: e2fsck%s" % (("FAIL", ": " + r.stdout[-400:]) if r.returncode else ("ok", "")))
    bad |= r.returncode != 0
    print("hugeext: %d failed" % bad)
    return int(bad)


if __name__ == "__main__":
    sys.exit(main())
