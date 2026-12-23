#!/usr/bin/env python3
# メモリがほとんどないとき、使っているページまで捨てては読みなおしつづけないか (test/thrash.c)。160 MB の VM と、1 秒に 100 MB の
# ディスクで、形ごとに 1 回起こす
#   python3 test/thrash.py KERNEL [grow] [tight] [fit] [stream] [held]      KERNEL は Image (aarch64) か ELF (x86_64)
#   python3 test/thrash.py linux:VMLINUZ:MODULES_DIR [形...]         手本の Linux (initramfs で)
#     AIOS_MEM で VM のメモリ、AIOS_SHOW=1 でカーネルの言ったことも
# しくじった数を終了コードで
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
os.environ.setdefault("AIOS_MEM", "160M")
import deadusb as d

MEM = int(os.environ["AIOS_MEM"].rstrip("M"))

def boot(kernel, name, more):
    disk = ["-drive", "file=%s/%s,if=none,format=raw,id=s,snapshot=on,throttling.bps-total=100000000" % (d.out, "held" if more == "held" else "disk"), "-device", "usb-storage,drive=s,bus=hc.0"]
    m = d.Machine(kernel, name, "xhci", disk, " case=" + more, True)
    t = m.wait(90)
    if os.environ.get("AIOS_SHOW"):
        print(t)
    r = re.search(r"rounds (\d+) in (\d+) ms, last (\d+) ms, worst (\d+) ms, hog (\d+) MB (\w+)", t)
    bad = re.findall(r"thrash: wrong .*|.*(?:panicked|BUG:).*", t)
    if more == "held" and "thrash: done" in t:
        return bad, None, [], "done"
    if not r:
        return bad + ["did not finish: " + t[-600:]], None, [], ""
    return bad, [int(x) for x in r.groups()[:5]] + [r[6]], re.findall(r".*(?:oom:|Out of memory:).*", t), r[0]


def one(kernel, case):
    bad, r, kills, line = boot(kernel, case, case)
    if r and case == "grow":
        if r[5] == "alive":
            bad.append("the hog was not killed")
        if r[3] > 3000:
            bad.append("the worker stood still for %d ms" % r[3])
    elif r and case == "tight":
        if kills:
            bad.append("something was killed")
        if r[3] > 1000:
            bad.append("the worker stood still for %d ms" % r[3])
        if r[4] < MEM * 0.4:
            bad.append("the pages in use were dropped before the cache nobody used")
    elif r and case == "stream":
        if kills:
            bad.append("something was killed")
        if r[3] > 6000:
            bad.append("it read the file too slowly")
    return bad, line, kills


def fit(kernel):
    """tight で hog が止まったところの 10 MB まえまで"""
    bad, r, _, _ = boot(kernel, "fit-1", "tight secs=1")
    if not r:
        return bad, "", []
    bad, r, kills, line = boot(kernel, "fit", "fit most=%d secs=5" % (r[4] - 10))
    if r and (kills or r[3] > 1000 or r[0] < 100):
        bad.append("it should have fitted")
    return bad, line, kills


if __name__ == "__main__":
    kernel, cases = sys.argv[1], sys.argv[2:] or ["grow", "tight", "fit", "stream", "held"]
    d.prog, d.out = "thrash", os.path.join(d.top, "build", "thrash-%d" % os.getpid())
    os.makedirs(d.out)
    bad = 0
    try:
        linux = kernel.startswith("linux:")
        arm = open(kernel.split(":")[1] if linux else kernel, "rb").read(20)[18:] != b"\x3e\x00"
        d.initrd(kernel.split(":")[2], arm) if linux else d.tree(arm)
        t = d.tree(arm)
        for name, mb in (("W", 16), ("S", 256)):
            with open(os.path.join(t, name), "wb") as f:
                for _ in range(mb):
                    f.write(os.urandom(1 << 20))
        subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-b", "4096", "-E", "root_owner=0:0", "-d", t, d.out + "/disk", "320M"], check=True, env=d.ENV, stderr=subprocess.DEVNULL)
        for name in "WS":
            os.unlink(os.path.join(t, name))
        subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-b", "1024", "-O", "^extent,^64bit", "-E", "root_owner=0:0", "-d", t, d.out + "/held", "96M"], check=True, env=d.ENV, stderr=subprocess.DEVNULL)
        with concurrent.futures.ThreadPoolExecutor(4) as ex:
            for case, (b, line, kills) in zip(cases, ex.map(lambda c: fit(kernel) if c == "fit" else one(kernel, c), cases)):
                print("%s: %s: %s" % ("FAIL" if b else "ok", case, line), *b, *kills[:2], sep="\n    ", flush=True)
                bad += bool(b)
    finally:
        shutil.rmtree(d.out, ignore_errors=True)
    print("thrash: %d failed" % bad)
    sys.exit(bad)
