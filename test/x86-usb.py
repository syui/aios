#!/usr/bin/env python3
# EHCI (USB 2.0 のコントローラ: kernel/src/drivers/usb/ehci.rs) が QEMU の x86_64 の PC で動くか: python3 test/x86-usb.py BUSYBOX [ehci] [tree]
#   BUSYBOX は静的な x86_64 のもの。カーネルはここでビルドする (AIOS_KERNEL に ELF があればそれを)。/dev/kvm が使えれば KVM で
#   ehci  companion (UHCI) のある EHCI 2 つに、HS のキーボード、マウスとストレージ: 打った字と動きが /dev/input に、ストレージの
#         読み書き、抜き差し (読んでいる途中でも)、じかにさした FS の装置は companion へ
#   tree  HS のハブの下の FS の装置 (split): FS のキーボード、FS のハブとその下のマウス、HS のストレージと、FS の bulk。ふつうの
#         QEMU のハブは FS だけなので、test/qemu-hs-hub.patch をあてた QEMU を AIOS_QEMU に。その QEMU は、EHCI の QH の速さ、TT の
#         番地、S-mask と C-mask がつないだ形と合うかを見張って ttcheck: の行に書く
#   どちらも書かなければ、AIOS_QEMU がなければ ehci、あれば両方。しくじった数を終了コードで
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "x86-usb")
QEMU = os.environ.get("AIOS_QEMU", "qemu-system-x86_64")
MIB = 1 << 20

# @MON の行を見たら、ここのものが QEMU のモニタへ送る。イベントは struct input_event の type/code/value。抜いたディスクの読みは
# EIO か、読みと読みのあいだなら大きさ 0 で終わり (Linux の blk_mark_disk_dead)
INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t tmpfs t /tmp; mkdir /etc
printf 'root:x:0:0::/:/bin/sh\nai:x:1000:1000::/:/bin/sh\nnobody:x:65534:65534::/:/bin/sh\n' > /etc/passwd; printf 'input:x:994:ai\n' > /etc/group
for m in usbhid usb_storage; do echo "aios-module $m" > /tmp/$m.ko; insmod /tmp/$m.ko; done
devs() { for d in /sys/bus/usb/devices/*; do [ -e $d/idVendor ] && echo "$1: ${d##*/} $(cat $d/speed) $(cat $d/product)"; done; }
who() { echo "who $1: $(stat -c '%a %u:%g' /dev/input/event* | sort -u) $(stat -Lc '%a %u:%g' /proc/self/fd/0 < $2) $(for u in ai nobody; do su $u -s /bin/sh -c ": <> $2" 2> /dev/null && echo $u; done)"; }
ev() { od -An -v -w24 -t d2 $1 | awk '$9 && $9 != 4 {printf "%d/%d/%d ", $9, $10, $11}'; }
named() { for e in /sys/class/input/event*; do [ "$(cat $e/device/name)" = "QEMU QEMU USB $1" ] && echo /dev/input/${e##*/}; done | head -1; }
devs at; who at $(named Keyboard)
cat $(named Keyboard) > /tmp/k & cat $(named Mouse) > /tmp/m &
sleep 0.5; echo "@MON sendkey a; sendkey shift-b; mouse_move 5 7; mouse_button 1; mouse_button 0"; sleep 3
echo "keys: $(ev /tmp/k)"; echo "mouse: $(ev /tmp/m)"
blockdev --setrw /dev/sda; dd if=/dev/urandom of=/tmp/r bs=1M count=16 2>/dev/null; a=$(md5sum < /tmp/r)
dd if=/tmp/r of=/dev/sda bs=1M conv=fsync 2>/dev/null; echo 3 > /proc/sys/vm/drop_caches
[ "$(dd if=/dev/sda bs=64k count=256 2>/dev/null | md5sum)" = "$a" ] && echo "disk: same"
echo 3 > /proc/sys/vm/drop_caches; dd if=/dev/sda of=/dev/null bs=64k 2>/tmp/dd & sleep 0.2
echo "@MON device_del st; device_del k"; wait $!; sleep 1.5; if grep -qE 'I/O error|Input/output error' /tmp/dd || [ "$(awk '/bytes/ {print $1}' /tmp/dd)" -lt 67108864 ]; then echo "pulled out: the read ended"; fi; devs gone; ls /dev/sda 2>/dev/null
echo "@MON device_add usb-kbd,id=k2,bus=KBUS"; sleep 2.5; devs back; who back $(named Keyboard)
cat $(named Keyboard) > /tmp/k2 & sleep 0.5; echo "@MON sendkey c"; sleep 1; echo "keys again: $(ev /tmp/k2)"
echo "x86-usb: done"; poweroff -f
"""
EHCI = ["-device", "ich9-usb-ehci2,id=a,addr=0x1a.7,multifunction=on", "-device", "ich9-usb-uhci4,masterbus=a.0,firstport=0,addr=0x1a.0,multifunction=on",
        "-device", "ich9-usb-ehci1,id=h,addr=0x1d.7,multifunction=on", "-device", "ich9-usb-uhci1,masterbus=h.0,firstport=0,addr=0x1d.0,multifunction=on"]
KEYS = ["who at: 660 0:994 660 0:994 ai\n", "who back: 660 0:994 660 0:994 ai\n", "keys: 1/30/1 1/30/0 1/42/1 1/48/1 1/48/0 1/42/0 \n", "mouse: 2/0/5 2/1/7 1/272/1 1/272/0 \n", "disk: same", "pulled out: the read ended", "keys again: 1/46/1 1/46/0 \n", "x86-usb: done"]


def tool(name):
    for d in os.environ["PATH"].split(":") + ["/sbin", "/usr/sbin", "/opt/homebrew/opt/e2fsprogs/sbin"]:
        if os.access(os.path.join(d, name), os.X_OK):
            return os.path.join(d, name)
    sys.exit("x86-usb: %s is needed" % name)


def kernel():
    if os.environ.get("AIOS_KERNEL"):
        return os.environ["AIOS_KERNEL"]
    # test/x86-disk.py と同じところに (あとから動かすものは、ビルドしなおさない)
    target = os.path.join(top, "build", "x86-disk", "target")
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=dict(os.environ, AIOS_INITRD="none", CARGO_TARGET_DIR=target), check=True)
    return os.path.join(target, "x86_64-unknown-none", "release", "aios")


def run(elf, busybox, name, kbus, args):
    root, img, disk = (os.path.join(out, name + e) for e in (".root", ".ext4", ".disk"))
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "proc", "sys", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
    open(os.path.join(root, "init"), "w").write(INIT.replace("KBUS", kbus))
    for f in ("bin/busybox", "init"):
        os.chmod(os.path.join(root, f), 0o755)
    subprocess.run([tool("mke2fs"), "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, img, "32M"], check=True)
    with open(disk, "wb") as f:
        f.truncate(64 * MIB)
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    mon = os.path.join(tempfile.mkdtemp(), "mon")
    # PS/2 のキーボードがあると、QEMU は sendkey をそちらに送ることがある
    qemu = [QEMU, "-M", "q35,i8042=off", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "1G", "-nographic", "-no-reboot", "-vga", "std",
            "-monitor", "unix:%s,server,nowait" % mon, "-kernel", elf, "-append", "console=ttyS0 root=/dev/vda rw init=/init",
            "-drive", "if=none,id=r,format=raw,file=" + img, "-device", "virtio-blk-pci,drive=r", "-drive", "if=none,id=d,format=raw,file=" + disk]
    p = subprocess.Popen(qemu + args + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf, end, sent = b"", time.time() + 150, 0
    while time.time() < end and p.poll() is None and b"panic:" not in buf:
        if select.select([p.stdout], [], [], 0.1)[0]:
            buf += os.read(p.stdout.fileno(), 65536).replace(b"\r", b"")
        for m in re.findall(rb"^@MON (.*)\n", buf, re.M)[sent:]:
            sent += 1
            for c in m.decode().split(";"):
                s = socket.socket(socket.AF_UNIX)
                s.connect(mon)
                s.sendall(c.strip().encode() + b"\n")
                time.sleep(0.15)
                s.close()
    if p.poll() is None:
        p.kill()
    buf += p.communicate()[0].replace(b"\r", b"")
    log = buf.decode(errors="replace")
    open(os.path.join(out, name + ".log"), "w").write(log)
    # ファームウェアの EHCI の使いかたは見ない
    return log[max(log.find("ehci: version"), 0):]


def main():
    if len(sys.argv) < 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-usb.py BUSYBOX [ehci] [tree]   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    how = sys.argv[2:] or ["ehci"] + (["tree"] if os.environ.get("AIOS_QEMU") else [])
    os.makedirs(out, exist_ok=True)
    elf, bad = kernel(), 0

    def check(name, log, want, no):
        nonlocal bad
        # ttcheck の行は、ほかの行の途中に入ることがある
        text = re.sub(r"ttcheck: .*\n", "", log)
        miss = [w for w in want if w not in text]
        found = [w for w in no if w in log]
        print("%s %s" % ("FAIL" if miss or found else "ok", name))
        bad += bool(miss or found)
        for w in miss:
            print("   no: " + w.strip())
        for w in found:
            print("   there is: " + w)
        if miss or found:
            print("\n".join("   | " + l for l in log.split("\n")[-60:]))

    if "ehci" in how:
        log = run(elf, sys.argv[1], "ehci", "h.0,port=4", EHCI + ["-device", "usb-kbd,id=k,bus=a.0,port=1", "-device", "usb-mouse,bus=h.0,port=1", "-device",
                  "usb-storage,id=st,drive=d,bus=h.0,port=3", "-device", "usb-tablet,usb_version=1,bus=h.0,port=2"])
        check("two controllers: keyboard, mouse, disk, unplugging and plugging", log,
              ["at: 1-1 480 QEMU USB Keyboard", "at: 2-1 480 QEMU USB Mouse", "at: 2-3 480 QEMU USB HARDDRIVE", "port 2: a full or low speed device", "back: 2-4 480 QEMU USB Keyboard"] + KEYS,
              ["gone: 2-3", "gone: 1-1", "panic:", "the controller is dead"])
    if "tree" in how:
        hub = ["-device", "usb-hub,bus=h.0,port=1", "-device", "usb-kbd,usb_version=1,id=k,bus=h.0,port=1.1", "-device", "usb-hub,fs=on,bus=h.0,port=1.2",
               "-device", "usb-mouse,usb_version=1,bus=h.0,port=1.2.1", "-device", "usb-storage,id=st,drive=d,bus=h.0,port=1.3"]
        log = run(elf, sys.argv[1], "tree", "h.0,port=1.4,usb_version=1", EHCI + hub)
        check("full speed devices behind a high speed hub (split transactions)", log,
              ["at: 2-1 480 QEMU USB Hub", "at: 2-1.1 12 QEMU USB Keyboard", "at: 2-1.2 12 QEMU USB Hub", "at: 2-1.2.1 12 QEMU USB Mouse", "at: 2-1.3 480 QEMU USB HARDDRIVE",
               "back: 2-1.4 12 QEMU USB Keyboard"] + KEYS,
              ["gone: 2-1.3", "gone: 2-1.1", "ttcheck: BAD", "panic:", "the controller is dead"])
        seen = [w for w in ("(path 1.1) ep 1 speed 1 periodic mps 8 tt 1.1", "(path 1.2.1) ep 1 speed 1 periodic mps 4 tt 1.2", "(path 1.2) ep 0 speed 1 async") if w not in log]
        print("%s the controller was told the right hub and port" % ("FAIL" if seen else "ok"))
        bad += bool(seen)
    print("x86-usb: %d failed" % bad)
    return min(bad, 125)


sys.exit(main())
