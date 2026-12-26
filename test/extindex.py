#!/usr/bin/env python3
# ディレクトリの索引 (htree) の、名前のハッシュが Linux と同じか: e2fsck -D が索引をつけた 3000 このファイルを aios が名前で
# 引いて (ハッシュがちがえば、別のブロックを見て、ないと言う)、1500 こ足して、引き直し、そのあと e2fsck -fn がきれいか
# (e2fsck も、名前のハッシュが索引の範囲に入るかを見る)。test/goodext.py は、aios が作った索引を aios が引くだけなので、これは見えない
#   python3 test/extindex.py KERNEL [形...]
# しくじった数で終わる
import os
import re
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

sys.dont_write_bytecode = True
import badext
import fragin

out = os.path.join(fragin.top, "build", "extindex")
HAVE, MORE = 3000, 1500
# 名前: (ハッシュ、htree_dump の言う番号、ブロックの大きさ)
KINDS = {
    "half_md4": ("half_md4", 1, 1024),
    "half_md4-4k": ("half_md4", 1, 4096),
    "tea": ("tea", 2, 1024),
    "legacy": ("legacy", 0, 1024),
}


def run(*a):
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    return subprocess.run(a, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")


def name(i):
    return ("f" if i % 3 else "あい") + "%d-" % i + "".join(chr(97 + (i + k) % 26) for k in range(i * 7 % 90))


def one(kind, kernel, root):
    algo, number, block = KINDS[kind]
    disk, log = os.path.join(out, kind + ".disk"), os.path.join(out, kind + ".log")
    r = run("mke2fs", "-q", "-F", "-t", "ext4", "-b", str(block), "-N", "8000", "-d", root, disk, "64m")
    if r.returncode:
        return "mke2fs: " + r.stdout.strip()[-300:]
    run("tune2fs", "-E", "hash_alg=" + algo, disk)
    run("e2fsck", "-fyD", disk)
    dump = run("debugfs", "-R", "htree_dump /d", disk).stdout
    got = re.search(r"Hash Version: *(\d+)", dump)
    if not got or int(got.group(1)) != number:
        return "no %s index to look at: %s" % (algo, dump.strip()[:200])
    text, _ = badext.machine(kernel, disk, log, 120, b"extindex: end-of-machine", "", "/dev/vda")
    said = re.search(r"extindex: .*\.", text)
    if not said or said.group(0) != "extindex: miss 0 wrong 0 refused 0 lost 0.":
        return said.group(0) if said else "not done: " + " / ".join(text.strip().split("\n")[-3:])[:300]
    r = run("e2fsck", "-fn", disk)
    return "e2fsck after: " + r.stdout.strip()[-400:] if r.returncode else ""


def main():
    kernel, kinds = sys.argv[1], sys.argv[2:] or [*KINDS]
    shutil.rmtree(out, ignore_errors=True)
    root = os.path.join(out, "root")
    for d in ("d", "dev", "proc", "sys", "tmp", "run"):
        os.makedirs(os.path.join(root, d))
    for i in range(HAVE):
        with open(os.path.join(root, "d", name(i)), "w") as f:
            f.write(str(i))
    badext.compile_init(kernel, os.path.join(root, "init"), "extindex.c", ["-DHAVE=%d" % HAVE, "-DMORE=%d" % MORE])
    bad = 0
    with ThreadPoolExecutor(2) as pool:
        for kind, why in zip(kinds, pool.map(lambda k: one(k, kernel, root), kinds)):
            print("%s %s%s" % ("FAIL" if why else "ok  ", kind, ": " + why if why else ""), flush=True)
            bad += bool(why)
    print("extindex: %d indexes, %d failed" % (len(kinds), bad))
    if not bad:
        shutil.rmtree(out)
    return bad


if __name__ == "__main__":
    sys.exit(main())
