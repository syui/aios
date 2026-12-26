#!/usr/bin/env python3
# おそいディスクに、たくさんの人が書きつづけても、ほかの人は止まらず、機械も落ちないか (test/slowdisk.c)。x86_64 のカーネルを
# QEMU で、書きこみをしぼったディスクに。
#   python3 test/slowdisk.py [SECS (既定 50)] [人 (既定 128)] [mke2fs に足すひきすう...]     先に python3 test/x86-vm.py build (busybox)
#     そのあと、大きなファイルを書きつづける 4 人 (wide) で、SECS の半分
#     ジャーナルのないディスク: python3 test/slowdisk.py 25 128 -O ^has_journal
#     AIOS_KERNEL に ELF があればそれを。AIOS_SLOWDISK に QEMU の -drive へ足すもの (既定 10 MB/s、1 秒に 150 回)。
#     しくじった数を終了コードで
# 前は、書く人が書き出しを待つのを 1 秒であきらめ、3 倍までたまると大きなロックを持ったまま自分でぜんぶ書いた: 26 秒で
# 「CPU が 20 秒止まった」と見張り (lastwords.rs) が機械を落とした。ジャーナルのないディスクでは、書き出しのスレッドも持ったまま書いた
# (ほかの人が 15 秒待った)
import importlib.util
import os
import re
import sys

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", "slowdisk")
secs, who = (int(sys.argv[i]) if len(sys.argv) > i else n for i, n in ((1, 50), (2, 128)))
# (エミュレーションでは、人の数だけ CPU の番を待つのが長い)
kvm = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg") == "kvm"
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /w
/t/slowdisk /w %d %d %d
rm -r /w/*
/t/slowdisk /w %d 4 %d wide
echo "slowdisk: end"
poweroff -f
""" % (secs, who, 1000 if kvm else 5000, secs // 2, 1000 if kvm else 2000)


def main():
    os.makedirs(lc.out, exist_ok=True)
    kernel, img = lc.vm.kernel(), lc.build("slowdisk", junk=0, mkfs=sys.argv[3:])
    slow = os.environ.get("AIOS_SLOWDISK", "throttling.bps-write=10000000,throttling.iops-write=150")
    drive = lambda d: ["-drive", "if=none,id=d,format=raw,file=%s,%s" % (d, slow), "-device", "virtio-blk-pci,drive=d"]
    text = lc.boot(kernel, img, drive, lambda b: b"slowdisk: end" in b or b"end Kernel panic" in b, secs + secs // 2 + 300)
    open(os.path.join(lc.out, "run.log"), "w").write(text)
    os.remove(img)
    print("\n".join(re.findall(r"^(?:ok|FAIL|  +\d+ s:|slowdisk:|panic|watchdog).*", text, re.M)))
    m = re.findall(r"^slowdisk: (\d+) failed", text, re.M)
    if len(m) != 2:
        print("FAIL the machine stopped: " + lc.last_words(text))
        print("slowdisk: 1 failed")
        return 1
    return sum(map(int, m))


sys.exit(main())
