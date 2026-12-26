#!/usr/bin/env python3
# ルートでないディスクの ext4 (test/ext4disk.c)。x86_64 のカーネルを QEMU で: ルートは virtio、もう 1 つのディスクは USB か SATA に。
#   python3 test/ext4disk.py [usb|sata]     先に python3 test/x86-vm.py build (busybox)
#     AIOS_KERNEL に ELF があればそれを (なければ作る)
# 使って止めたあと e2fsck -fn で見て、もう 1 度起こして中身をくらべ、書いているとちゅうで電源を切って (QEMU を SIGKILL)、
# e2fsck -fy の直したものがジャーナルの再生と orphan の片づけだけか、aios が再生しても同じか。しくじった数を終了コードで
import importlib.util
import os
import re
import socket
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", "ext4disk")
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
for m in usbhid usb_storage; do echo "aios-module $m" > /tmp/$m.ko; insmod /tmp/$m.ko; done
d=/dev/$(sed 's/.*late=//; s/-.*//' /proc/cmdline) how=$(sed 's/.*late=[a-z0-9]*-//; s/ .*//' /proc/cmdline)
for i in 1 2 3 4 5 6 7 8 9 10; do [ -e $d ] && break; sleep 1; done
case $how in
first) /t/ext4disk $d /m ;;
again) /t/ext4disk $d /m again ;;
ext2) /t/ext4disk $d /m ext2 ;;
unplug)
  mkdir -p /m; mount -t ext4 $d /m; head -c 3000000 /dev/zero > /m/keep; sync
  (n=0; while head -c 1000000 /dev/zero > /m/z$((n % 9)); do n=$((n + 1)); done 2> /dev/null; echo "unplug: a write failed") &
  sleep 2; echo "@device_del u"; sleep 3
  date > /m/late 2> /dev/null || echo "unplug: so does the next"
  ls -l /m > /dev/null 2>&1; [ -e $d ] || echo "unplug: the disk is gone"
  umount /m && echo "unplug: unmounted"
  echo "@device_add usb-storage,drive=e,id=v"
  for i in 1 2 3 4 5 6 7 8 9 10; do n=$(ls /dev/sd? 2> /dev/null); [ "$n" ] && break; sleep 1; done
  mount -t ext4 $n /m && echo "unplug: mounted again"; echo "unplug: keep $(wc -c < /m/keep)"
  date > /m/new; umount /m && echo "unplug: unmounted again" ;;
write)
  mkdir -p /m; mount -t ext4 $d /m && rm -rf /m/w? && sync && echo "ext4disk: writing"
  for k in 1 2 3; do (n=0; while mkdir -p /m/w$k/$n && head -c 300000 /dev/zero > /m/w$k/$n/f && ln /m/w$k/$n/f /m/w$k/$n/g && mv /m/w$k/$n/f /m/w$k/$n/h; do
    [ $((n % 5)) = 4 ] && sync /m/w$k/$n/h && echo "SYNC w$k/$n/h"
    [ $n -gt 20 ] && rm -r /m/w$k/$((n - 20)); n=$((n + 1)); done; echo "a writer died") & done
  wait ;;
check)
  mkdir -p /m; mount -t ext4 $d /m && echo "ext4disk: mounted"; ls /m/w1 /m/w2 /m/w3 | wc -l; umount /m && echo "ext4disk: unmounted" ;;
esac
echo "ext4disk: end"
poweroff -f
"""
DISKS = {
    "usb": ("sda", ["-device", "qemu-xhci", "-device", "usb-storage,drive=e,id=u"]),
    "sata": ("sda", ["-device", "ahci,id=ahci", "-device", "ide-hd,drive=e,bus=ahci.0"]),
}


def main():
    kind = sys.argv[1] if len(sys.argv) > 1 else "usb"
    node, dev = DISKS[kind]
    os.makedirs(lc.out, exist_ok=True)
    os.makedirs(os.path.join(lc.out, "m"), exist_ok=True)
    kernel, img = lc.vm.kernel(), lc.build("ext4disk", junk=0)
    disk, mon, bad = os.path.join(lc.out, "disk.img"), os.path.join(tempfile.mkdtemp(), "mon"), 0

    def mkfs(kind):
        with open(disk, "wb") as f:
            f.truncate(1 << 30)
        subprocess.run([lc.vm.tool("mke2fs"), "-q", "-F", "-t", kind, disk], check=True)

    mkfs("ext4")

    def boot(how, stop=lambda b: False, limit=400):
        drive = lambda d: ["-drive", "if=none,id=d,format=raw,file=%s" % d, "-device", "virtio-blk-pci,drive=d", "-blockdev", "driver=raw,node-name=e,file.driver=file,file.filename=%s" % disk, "-monitor", "unix:%s,server,nowait" % mon, *dev]
        # (x86_64 では、ルートでないディスクは、言わなければ読むだけ)
        text = lc.boot(kernel, img, drive, lambda b: b"ext4disk: end" in b or b"end Kernel panic" in b or stop(b), limit, "%s-%s aios.disks=all" % (node, how))
        open(os.path.join(lc.out, how + ".log"), "w").write(text)
        return text

    def ok(c, what, why=""):
        nonlocal bad
        print("%s %s%s" % ("ok  " if c else "FAIL", what, "" if c else ": " + why))
        sys.stdout.flush()
        bad += not c

    for how in ("first", "again"):
        text = boot(how)
        print("\n".join(re.findall(r"^(?:FAIL|     |panic|extfs: sda: error).*", text, re.M)))
        m = re.search(r"^ext4disk: (\d+) failed", text, re.M)
        ok(m and m[1] == "0", "%s: %s checks" % (how, len(re.findall(r"^ok  ", text, re.M))), m[0] if m else "the machine stopped: " + lc.last_words(text))
        left = lc.fsck(disk, "-fn")
        ok(not left, "e2fsck -fn", " / ".join(left[:6]))
    for i in range(3):
        t0 = []

        def cut(b):
            if b"ext4disk: writing" in b and not t0:
                t0.append(time.time())
            # (遅い機械では、fsync がいくつかすむまで)
            dt = time.time() - t0[0] if t0 else 0
            return b"a writer died" in b or dt > 8 + 5 * i and (b.count(b"\nSYNC w") > 3 + i or dt > 90)

        text = boot("write", cut)
        done = re.findall(r"^SYNC (w\d)/(\d+)/h$", text, re.M)
        look = os.path.join(lc.out, "look.img")
        lc.copy(disk, look)
        left = lc.fsck(look, "-fy")
        ok(len(done) > 3 and "a writer died" not in text and not left, "cut off after %d fsyncs, e2fsck only replays" % len(done), " / ".join(left[:6]) or lc.last_words(text))
        last = {w: int(n) for w, n in done}
        gone = [w for w, n in last.items() if "Size: 300000" not in subprocess.run([lc.vm.tool("debugfs"), "-R", "stat /%s/%d/h" % (w, n), look], capture_output=True, text=True).stdout]
        ok(not gone, "what was fsynced is there", str(gone))
        text = boot("check")
        left = lc.fsck(disk, "-fn")
        ok("ext4disk: unmounted" in text and not left, "aios replays it, e2fsck -fn", " / ".join(left[:6]) or lc.last_words(text))
        os.remove(look)
    if kind == "usb":
        sent = [0]

        def pull(b):
            for c in re.findall(rb"^@(.*?)\r?\n", b, re.M)[sent[0]:]:
                sent[0] += 1
                m = socket.socket(socket.AF_UNIX)
                m.connect(mon)
                m.sendall(c + b"\n")
                time.sleep(0.2)
                m.close()
            return False

        text = boot("unplug", pull)
        want = ["a write failed", "so does the next", "the disk is gone", "unmounted", "mounted again", "keep 3000000", "unmounted again"]
        lost = [w for w in want if not re.search("^unplug: %s$" % w, text, re.M)]
        left = lc.fsck(disk, "-fn")
        ok(not lost and not left, "pulled out while writing, and put back", "%s / %s / %s" % (lost, " / ".join(left[:6]), lc.last_words(text)))
    mkfs("ext2")
    text = boot("ext2")
    print("\n".join(re.findall(r"^(?:FAIL|     |panic|extfs: sda: error).*", text, re.M)))
    left = lc.fsck(disk, "-fn")
    ok("ext4disk: 0 failed" in text and not left, "ext2", " / ".join(left[:6]) or lc.last_words(text))
    if not bad:
        os.remove(img)
        os.remove(disk)
    print("ext4disk %s: %d failed" % (kind, bad))
    return bad


sys.exit(main())
