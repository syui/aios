#!/usr/bin/env python3
# ジャーナルに残っているメタデータのブロックが、放されて、ほかのファイルの中身になったあとで落ちても、再生が古いメタデータを上に書かないか
# (Linux は revoke を書く。aios は、ジャーナルの後ろが過ぎるまで取らない: kernel/src/jbd2.rs)。e2fsck には見えないので、中身をくらべる。
# x86_64 のカーネルを QEMU で。
#   python3 test/logreuse.py [N (切る回数。既定 9)]     先に python3 test/x86-vm.py build (busybox)
#     AIOS_KERNEL に ELF があればそれを。しくじった数を終了コードで
# 空きのすくないディスクで、ディレクトリをたくさん作って sync、消して sync、その空きに大きなファイルを書いて sync、をくりかえし、でたらめな
# ところで QEMU を SIGKILL。起こしなおして (再生も aios が)、sync できたと言ったファイルの中身を見る
import importlib.util
import os
import random
import re
import sys
import time
from concurrent.futures import ThreadPoolExecutor

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", os.environ.get("AIOS_LOGREUSE_OUT", "logreuse"))
lc.SIZE, lc.LIST = 64 << 20, 1 << 20
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t tmpfs tmpfs /tmp
pat() { yes "file $1 line" | head -c 3000000; }
if [ -d /w ]; then
  for f in /w/d*; do n=${f#/w/d}; pat $n | cmp -s - $f && echo "GOOD $n" || echo "BAD $n $(stat -c %s $f)"; done
  sync; mount -o remount,ro /
  echo "logreuse: looked"
  poweroff -f
fi
mkdir /w
dd if=/dev/zero of=/fill bs=1M count=$(( $(df -m / | awk 'NR == 2 { print $4 }') - 14 )) 2> /dev/null
sync
echo "logreuse: running"
n=0
while :; do
  n=$((n + 1))
  mkdir /m; (cd /m; mkdir $(seq 1 700)); sync
  rm -r /m; sync
  rm -f /w/d$((n - 2))
  pat $n > /w/d$n; sync
  echo "SYNC $n"
done
"""


def one(job):
    i, kernel, base, wait = job
    img = os.path.join(lc.out, "vm-%d.img" % i)
    lc.copy(base, img)
    drive = lambda d: ["-drive", "if=none,id=d,format=raw,file=%s,throttling.iops-write=400" % d, "-device", "virtio-blk-pci,drive=d"]
    t0 = []

    def stop(b):
        if b"panic" in b:
            return True
        if not t0 and b"SYNC 2" in b:
            t0.append(time.time())
        return bool(t0) and time.time() - t0[0] > wait

    text = lc.boot(kernel, img, drive, stop, 120)
    said = [int(x) for x in re.findall(r"^SYNC (\d+)$", text, re.M)]
    if len(said) < 2 or "panic" in text:
        return i, "the writer stopped: " + lc.last_words(text), 0
    # ジャーナルの再生が要ったか、e2fsck と、中身
    look = img + ".look"
    lc.copy(img, look)
    why = lc.fsck(look, "-fy")[:4]
    os.unlink(look)
    text = lc.boot(kernel, img, drive, lambda b: b"logreuse: looked" in b or b"panic" in b, 120)
    good = {int(x) for x in re.findall(r"^GOOD (\d+)$", text, re.M)}
    # さいごに sync できたと言ったものは、かならず正しくのこっている (1 つ前は、次の回が消しているかもしれない)
    if said[-1] not in good:
        why.append("file %d was synced, but: %s" % (said[-1], " ".join(re.findall(r"^BAD .*", text, re.M)) or lc.last_words(text)))
    os.unlink(img)
    return i, " / ".join(why), int((re.findall(r"replayed (\d+) blocks", text) or [0])[0])


def main():
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 9
    os.makedirs(lc.out, exist_ok=True)
    kernel, base = lc.vm.kernel(), lc.build("logreuse", junk=0, mkfs=("-J", "size=8"))
    rnd, bad = random.Random(int(os.environ.get("AIOS_SEED", "1"))), 0
    with ThreadPoolExecutor(3) as pool:
        for i, why, n in pool.map(one, [(i, kernel, base, rnd.uniform(0, 12)) for i in range(1, n + 1)]):
            print("%s cut %d (replayed %d blocks)%s" % ("FAIL" if why else "ok", i, n, ": " + why if why else ""), flush=True)
            bad += bool(why)
    print("logreuse: %d failed" % bad)
    return min(bad, 125)


sys.exit(main())
