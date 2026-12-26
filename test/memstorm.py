#!/usr/bin/env python3
# メモリがほとんどないところへ、VM のような大きなプロセスと、ビルドのような仕事をのせても、機械は止まらないか (test/memstorm.c)。
# x86_64 のカーネルを QEMU で、root はおそい USB のディスクか、virtio に。
#   python3 test/memstorm.py [SECS (既定 40)] [人 (既定 6)] [大きなプロセス (RAM の %。既定 55)]      先に python3 test/x86-vm.py build (busybox)
#   python3 test/memstorm.py swap [SECS]     スワップから正しい中身がもどるか (AIOS_SWAP は既定 400)
#   python3 test/memstorm.py memswap         cgroup ごとのスワップ (test/memswap.c)
#     AIOS_KERNEL に ELF があればそれを。AIOS_MEM (既定 512M)、AIOS_ROOT に usb (既定) か virtio、AIOS_SWAP に swap のファイルの MiB。
#     AIOS_SLOWDISK に QEMU の -drive へ足すもの。しくじった数を終了コードで
import importlib.util
import os
import re
import sys

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", os.environ.get("AIOS_OUT", "memstorm"))
mode = sys.argv.pop(1) if sys.argv[1:2] in (["swap"], ["memswap"]) else "storm"
secs, who, big = (int(sys.argv[i]) if len(sys.argv) > i else n for i, n in ((1, 40), (2, 6), (3, 55)))
swap, usb = int(os.environ.get("AIOS_SWAP", "400" if mode == "swap" else "0")), os.environ.get("AIOS_ROOT", "usb") == "usb"
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /w
[ %d = 0 ] || { dd if=/dev/zero of=/swap bs=1M count=%d 2>/dev/null; mkswap /swap >/dev/null; swapon /swap; }
sync
/t/%s
echo "memstorm: end"
poweroff -f
""" % (swap, swap, {"swap": "memstorm swap /swap %d" % secs, "memswap": "memswap /w", "storm": "memstorm /w %d %d %d" % (secs, who, big)}[mode])


def main():
    os.makedirs(lc.out, exist_ok=True)
    lc.SIZE = 4 << 30
    kernel, img = lc.vm.kernel(), lc.build("memswap" if mode == "memswap" else "memstorm", junk=0)
    slow = os.environ.get("AIOS_SLOWDISK", "throttling.bps-write=20000000,throttling.iops-write=300,throttling.bps-read=60000000")
    dev = ["-device", "qemu-xhci", "-device", "usb-storage,drive=d"] if usb else ["-device", "virtio-blk-pci,drive=d"]
    drive = lambda d: ["-m", os.environ.get("AIOS_MEM", "512M"), "-drive", "if=none,id=d,format=raw,file=%s,%s" % (d, slow), *dev]
    text = lc.boot(kernel, img, drive, lambda b: b"memstorm: end" in b or b"end Kernel panic" in b, secs + 150, root="/dev/sda" if usb else "/dev/vda")
    open(os.path.join(lc.out, "run.log"), "w").write(text)
    os.remove(img)
    if mode == "memswap":
        i = text.find("\nswapon (64 MiB")
        print(text[i + 1:].split("memstorm: end")[0])
        m = re.search(r"^memswap: (\d+) bad", text, re.M)
        return int(m.group(1)) if m else 1
    print("\n".join(re.findall(r"^(?:ok|FAIL|  +\d+ s:|  a job|  a thread|  the child|  at the end|  \d+ pages|  swapoff|swap:|  the big|  exec:|oom:|memstorm:|panic|watchdog).*", text, re.M)))
    m = re.search(r"^memstorm: (\d+) failed", text, re.M)
    if not m:
        print("FAIL the machine stopped: " + lc.last_words(text))
        print("memstorm: 1 failed")
        return 1
    return int(m.group(1))


sys.exit(main())
