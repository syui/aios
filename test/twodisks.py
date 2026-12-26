#!/usr/bin/env python3
# 遅いディスクに書きつづける人がいても、ほかのディスクに書く人が遅くならないか (test/twodisks.c)。x86_64 のカーネルを QEMU で、
# ルートは速いディスク、/slow は書きこみをしぼった USB のディスクに。
#   python3 test/twodisks.py     先に python3 test/x86-vm.py build (busybox)
#     AIOS_KERNEL に ELF があればそれを。AIOS_SLOWDISK に QEMU の -drive へ足すもの (既定 3 MB/s、1 秒に 150 回)。しくじった数を終了コードで
import importlib.util
import os
import re
import subprocess
import sys

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", "twodisks")
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
for m in usbhid usb_storage; do echo "aios-module $m" > /tmp/$m.ko; insmod /tmp/$m.ko; done
mkdir -p /w /slow
for i in 1 2 3 4 5 6 7 8 9 10; do [ -e /dev/sda ] && break; sleep 1; done
mount -t ext4 /dev/sda /slow || poweroff -f
/t/twodisks /w /slow
echo "twodisks: end"
poweroff -f
"""


def main():
    os.makedirs(lc.out, exist_ok=True)
    kernel, img = lc.vm.kernel(), lc.build("twodisks", junk=0)
    slow = os.path.join(lc.out, "slow.img")
    with open(slow, "wb") as f:
        f.truncate(1 << 30)
    subprocess.run([lc.vm.tool("mke2fs"), "-q", "-F", "-t", "ext4", "-E", "lazy_itable_init=0,lazy_journal_init=0", slow], check=True)
    limit = os.environ.get("AIOS_SLOWDISK", "throttling.bps-write=3000000,throttling.iops-write=150")
    drive = lambda d: ["-drive", "if=none,id=d,format=raw,file=%s" % d, "-device", "virtio-blk-pci,drive=d", "-drive", "if=none,id=e,format=raw,file=%s,%s" % (slow, limit), "-device", "qemu-xhci", "-device", "usb-storage,drive=e"]
    text = lc.boot(kernel, img, drive, lambda b: b"twodisks: end" in b or b"end Kernel panic" in b, 400, "x aios.disks=all")
    open(os.path.join(lc.out, "run.log"), "w").write(text)
    os.remove(img)
    os.remove(slow)
    print("\n".join(re.findall(r"^(?:ok|FAIL|alone:|the other|twodisks:|panic|watchdog).*", text, re.M)))
    m = re.search(r"^twodisks: (\d+) failed", text, re.M)
    if not m:
        print("FAIL the machine stopped: " + lc.last_words(text))
        print("twodisks: 1 failed")
        return 1
    return int(m[1])


sys.exit(main())
