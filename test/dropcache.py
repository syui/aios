#!/usr/bin/env python3
# キャッシュを捨てながらファイルを使う (test/dropcache.c): どの操作も、読むものがキャッシュにないところから始まる。終わったら、中身が
# あるはずのとおりか、e2fsck がきれいと言うか、カーネルがしくじりを言わなかったか。ext4 の形 4 つを、種を変えて何度も
#   python3 test/dropcache.py KERNEL [種の数 (なければ 4)]       KERNEL は Image (aarch64) か ELF (x86_64)
#   python3 test/dropcache.py linux:VMLINUZ:MODULES_DIR [種の数]  手本の Linux (initramfs で)
#     AIOS_SEED ではじめの種、AIOS_OPS で cmdline に足すもの (dropcache.c のはじめ)、AIOS_SHOW=1 でカーネルの言ったことも
#     AIOS_MEM=168M AIOS_OPS="keep n=3000" なら、捨てずに、本当にメモリが足りないところで (手本の Linux は、これで OOM になる。
#     aios も、もっと小さければなる: "wrong exit: 9" だけなら、殺されただけで、中身は正しい)
# しくじった数を終了コードで
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
import deadusb as d

SHAPES = {
    "1k": ["-b", "1024"],
    "4k": ["-b", "4096"],
    "small groups": ["-b", "4096", "-g", "2048"],
    "no extents": ["-b", "1024", "-O", "^extent,^64bit,^metadata_csum"],
}


def one(kernel, arm, shape, seed):
    name = "%s-%d" % (shape.replace(" ", "-"), seed)
    f = os.path.join(d.out, name + ".img")
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", *SHAPES[shape], "-E", "root_owner=0:0", "-d", d.tree(arm), f, "96M"], check=True, env=d.ENV, stderr=subprocess.DEVNULL)
    m = d.Machine(kernel, name, "xhci", ["-drive", "file=%s,if=none,format=raw,id=s" % f, "-device", "usb-storage,drive=s,bus=hc.0"], " seed=%d %s" % (seed, os.environ.get("AIOS_OPS", "")), True)
    t = m.wait(180)
    bad = re.findall(r"dropcache: wrong .*|.*(?:broke off|corrupted|could not free|panicked|BUG:|EXT4-fs error).*", t)[:6]
    if "dropcache: done" not in t:
        bad.append("did not finish: " + t[-600:])
    r = subprocess.run(["e2fsck", "-fn", f], env=d.ENV, capture_output=True, text=True)
    if r.returncode:
        bad += [l for l in r.stdout.split("\n") if l and not l.startswith("Pass ") and "could be" not in l][:6]
    os.unlink(f)
    print("%s: %s, seed %d" % ("FAIL" if bad else "ok", shape, seed), *bad, *([t] if os.environ.get("AIOS_SHOW") else []), sep="\n    ", flush=True)
    return bool(bad)


if __name__ == "__main__":
    kernel, seeds = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 4
    first = int(os.environ.get("AIOS_SEED", "1"))
    d.prog, d.out = "dropcache", os.path.join(d.top, "build", "dropcache-%d" % os.getpid())
    os.makedirs(d.out)
    try:
        linux = kernel.startswith("linux:")
        arm = open(kernel.split(":")[1] if linux else kernel, "rb").read(20)[18:] != b"\x3e\x00"
        d.initrd(kernel.split(":")[2], arm) if linux else d.tree(arm)
        with concurrent.futures.ThreadPoolExecutor(max(2, os.cpu_count() // 2)) as ex:
            bad = sum(ex.map(lambda x: one(kernel, arm, *x), [(s, first + k) for k in range(seeds) for s in SHAPES]))
    finally:
        shutil.rmtree(d.out, ignore_errors=True)
    print("%d failed" % bad)
    sys.exit(min(bad, 100))
