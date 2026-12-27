#!/usr/bin/env python3
# 書きの 1 回に 0.2 秒かかる USB のメモリが root でも、小さな fsync がすぐ終わるか。x86_64 のカーネルを QEMU で (usb-storage)。
#   python3 test/flashsync.py [MS (fsync 1 回の平均のかぎり。既定 2000)]     先に python3 test/x86-vm.py build (busybox)
#     AIOS_KERNEL に ELF があればそれを。AIOS_FLASH_IOPS (既定 5) に 1 秒の書きの回数。しくじった数を終了コードで
# メタデータをディスクのあちこち (根の下のディレクトリは、ちがうグループに置かれる) で書きかえてから、4 KiB のファイルを 6 回 fsync する。前は、コミットのたびにメタデータを本当の
# 場所へも書いてから戻ったので、散らばったところの数だけ待った
import importlib.util
import os
import re
import sys

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", os.environ.get("AIOS_FLASH_OUT", "flashsync"))
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t tmpfs tmpfs /tmp
mkdir /w
for i in $(seq 1 16); do mkdir /d$i; done
sync
up() { read a b < /proc/uptime; echo $a; }
wr() { awk '$3 == "sda" { print $8 }' /proc/diskstats; }
for k in 1 2 3 4 5 6; do
  for i in $(seq 1 16); do echo $k > /d$i/f$k; done
  a=$(up); n=$(wr)
  dd if=/dev/zero of=/w/small bs=4k count=1 conv=fsync 2> /dev/null
  echo "flashsync: $k $a $(up) $n $(wr)"
done
echo "flashsync: end"
poweroff -f
"""


def main():
    most = int(sys.argv[1]) if len(sys.argv) > 1 else 2000
    os.makedirs(lc.out, exist_ok=True)
    kernel, img = lc.vm.kernel(), lc.build("flashsync", junk=0)
    iops = os.environ.get("AIOS_FLASH_IOPS", "5")
    drive = lambda d: ["-drive", "if=none,id=d,format=raw,cache=unsafe,file=%s,throttling.iops-write=%s" % (d, iops), "-device", "qemu-xhci", "-device", "usb-storage,drive=d"]
    text = lc.boot(kernel, img, drive, lambda b: b"flashsync: end" in b or b"end Kernel panic" in b, 240, root="/dev/sda")
    open(os.path.join(lc.out, "run.log"), "w").write(text)
    os.remove(img)
    m = [[float(x) for x in r] for r in re.findall(r"^flashsync: \d+ (\S+) (\S+) (\d+) (\d+)$", text, re.M)]
    if len(m) != 6:
        print("FAIL the machine stopped: " + lc.last_words(text) + "\nflashsync: 1 failed")
        return 1
    ms = [(b - a) * 1000 for a, b, _, _ in m]
    bad = sum(ms) / len(ms) > most
    print("%s fsync: %s ms (mean %d, limit %d), %s writes" % ("FAIL" if bad else "ok", " ".join("%d" % x for x in ms), sum(ms) / len(ms), most, " ".join("%d" % (d - c) for _, _, c, d in m)))
    print("flashsync: %d failed" % bad)
    return int(bad)


sys.exit(main())
