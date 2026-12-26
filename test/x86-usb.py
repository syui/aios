#!/usr/bin/env python3
# EHCI (USB 2.0 のコントローラ: kernel/src/drivers/usb/ehci.rs) が QEMU の x86_64 の PC で動くか: python3 test/x86-usb.py BUSYBOX [ehci] [tree] [dead] [stuck]
#   BUSYBOX は静的な x86_64 のもの。カーネルはここでビルドする (AIOS_KERNEL に ELF があればそれを)。/dev/kvm が使えれば KVM で
#   ehci  companion (UHCI) のある EHCI 2 つに、HS のキーボード、マウスとストレージ: 打った字と動きが /dev/input に、evdev に書いた
#         LED がキーボードに (QEMU の VNC で見る)、ストレージの読み書き、抜き差し (読んでいる途中でも)、じかにさした FS の装置は
#         companion へ
#   tree  HS のハブの下の FS の装置 (split): FS のキーボード、FS のハブとその下のマウス、HS のストレージと、FS の bulk。ふつうの
#         QEMU のハブは FS だけなので、test/qemu-hs-hub.patch をあてた QEMU を AIOS_QEMU に。その QEMU は、EHCI の QH の速さ、TT の
#         番地、S-mask と C-mask がつないだ形と合うかを見張って ttcheck: の行に書く
#   dead  つながっているのに何をきいても答えない装置が、ハブの下とルートのポートに: ほかの仕事 (test/usbgap.c) を止めない、
#         modprobe が待ちすぎない、となりの装置は使える。EHCI と xHCI で。AIOS_QEMU に test/qemu-dead.patch も。zig (build/zig か ZIG) が要る
#   stuck xHCI のコマンドがいつまでも終わらない (AIOS_QEMU に test/qemu-stuck.patch も): 取りやめて出しなおし、どの装置も使える
#   書かなければ、AIOS_QEMU がなければ ehci、あれば ehci と tree (パッチがあれば dead と stuck も)。しくじった数を終了コードで
import glob
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

import vncled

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
exec 3< $(named Keyboard) 4< $(named Mouse) # 打つ前に開いておく (開く前の字は来ない)
cat <&3 > /tmp/k & cat <&4 > /tmp/m &
exec 3<&- 4<&-; sleep 0.5; echo "@MON sendkey a; sendkey shift-b; mouse_move 5 7; mouse_button 1; mouse_button 0"; sleep 3
echo "keys: $(ev /tmp/k)"; echo "mouse: $(ev /tmp/m)"
led() { head -c 16 /dev/zero; printf "\\021\\0\\00$1\\0\\00$2\\0\\0\\0"; head -c 24 /dev/zero; }
for l in "1 1" "0 1" "1 0" "2 1" "0 0" "2 0"; do led $l > /tmp/l; cat /tmp/l > $(named Keyboard); sleep 0.3; done
blockdev --setrw /dev/sda; dd if=/dev/urandom of=/tmp/r bs=1M count=16 2>/dev/null; a=$(md5sum < /tmp/r)
dd if=/tmp/r of=/dev/sda bs=1M conv=fsync 2>/dev/null; echo 3 > /proc/sys/vm/drop_caches
[ "$(dd if=/dev/sda bs=64k count=256 2>/dev/null | md5sum)" = "$a" ] && echo "disk: same"
echo 3 > /proc/sys/vm/drop_caches; dd if=/dev/sda of=/dev/null bs=64k 2>/tmp/dd & sleep 0.2
echo "@MON device_del st; device_del k"; wait $!; r=$?; sleep 1.5; echo "dd: $r $(tr '\n' ',' < /tmp/dd)"; if grep -qE 'I/O error|Input/output error' /tmp/dd || [ "$(awk -F+ '/records in/ {print $1}' /tmp/dd)" -lt 1024 ]; then echo "pulled out: the read ended"; fi; devs gone; ls /dev/sda 2>/dev/null
echo "@MON device_add usb-kbd,id=k2,bus=KBUS"; sleep 2.5; devs back; who back $(named Keyboard)
exec 3< $(named Keyboard); cat <&3 > /tmp/k2 & exec 3<&-; sleep 0.5; echo "@MON sendkey c"; sleep 1; echo "keys again: $(ev /tmp/k2)"
echo "x86-usb: done"; poweroff -f
"""
DEAD = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t tmpfs t /tmp
devs() { for d in /sys/bus/usb/devices/*; do [ -e $d/idVendor ] && echo "$1: ${d##*/} $(cat $d/speed) $(cat $d/product)"; done; }
up() { awk '{printf "%d", $1 * 1000}' /proc/uptime; }
usbgap 14 > /tmp/g & sleep 0.5
echo "aios-module usbhid" > /tmp/usbhid.ko; a=$(up); insmod /tmp/usbhid.ko; echo "insmod: $(($(up) - a)) ms"; devs soon
wait; echo "stopped: $(cat /tmp/g) ms"; devs at
usbgap 10 > /tmp/g & sleep 0.5; echo "@MON device_add usb-dead,bus=h.0,port=4DEAD"; sleep 1; echo "@MON device_add usb-kbd,id=k2,bus=KBUS"
wait; echo "stopped again: $(cat /tmp/g) ms"; devs back
echo "x86-usb: done"; poweroff -f
"""
STUCK = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t tmpfs t /tmp
devs() { for d in /sys/bus/usb/devices/*; do [ -e $d/idVendor ] && echo "$1: ${d##*/} $(cat $d/speed) $(cat $d/product)"; done; }
echo "aios-module usbhid" > /tmp/usbhid.ko; insmod /tmp/usbhid.ko; sleep 8; devs at
echo "@MON device_add usb-kbd,id=k2,bus=KBUS"; sleep 3; devs back
echo "x86-usb: done"; poweroff -f
"""
EHCI = ["-device", "ich9-usb-ehci2,id=a,addr=0x1a.7,multifunction=on", "-device", "ich9-usb-uhci4,masterbus=a.0,firstport=0,addr=0x1a.0,multifunction=on",
        "-device", "ich9-usb-ehci1,id=h,addr=0x1d.7,multifunction=on", "-device", "ich9-usb-uhci1,masterbus=h.0,firstport=0,addr=0x1d.0,multifunction=on"]
KEYS = ["leds: 0 4 6 2 3 1 0\n", "who at: 660 0:994 660 0:994 ai\n", "who back: 660 0:994 660 0:994 ai\n", "keys: 1/30/1 1/30/0 1/42/1 1/48/1 1/48/0 1/42/0 \n", "mouse: 2/0/5 2/1/7 1/272/1 1/272/0 \n", "disk: same", "pulled out: the read ended", "keys again: 1/46/1 1/46/0 \n", "x86-usb: done"]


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


def gap():
    """test/usbgap.c (静的な x86_64)"""
    zig = os.environ.get("ZIG") or next(iter(glob.glob(os.path.join(top, "build", "zig", "*", "zig"))), None) or shutil.which("zig")
    if not zig:
        sys.exit("x86-usb: zig is needed (ZIG)")
    exe = os.path.join(out, "usbgap")
    subprocess.run([zig, "cc", "-target", "x86_64-linux-musl", "-O2", "-static", "-s", "-o", exe, os.path.join(top, "test", "usbgap.c")], check=True)
    return exe


def run(elf, busybox, name, kbus, args, init=INIT, tools=()):
    root, img, disk = (os.path.join(out, name + e) for e in (".root", ".ext4", ".disk"))
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "proc", "sys", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
    open(os.path.join(root, "init"), "w").write(init.replace("KBUS", kbus))
    for t in tools:
        shutil.copy(t, os.path.join(root, "bin"))
    for f in ("bin/busybox", "init"):
        os.chmod(os.path.join(root, f), 0o755)
    subprocess.run([tool("mke2fs"), "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, img, "32M"], check=True)
    with open(disk, "wb") as f:
        f.truncate(64 * MIB)
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    mon = os.path.join(tempfile.mkdtemp(), "mon")
    # PS/2 のキーボードがあると、QEMU は sendkey をそちらに送ることがある
    qemu = [QEMU, "-M", "q35,i8042=off", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "1G", "-nographic", "-no-reboot", "-vga", "std",
            "-monitor", "unix:%s,server,nowait" % mon, "-vnc", "unix:" + mon + ".vnc", "-kernel", elf, "-append", "console=ttyS0 root=/dev/vda rw init=/init",
            "-drive", "if=none,id=r,format=raw,file=" + img, "-device", "virtio-blk-pci,drive=r", "-drive", "if=none,id=d,format=raw,file=" + disk]
    p = subprocess.Popen(qemu + args + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    seen = vncled.watch(mon + ".vnc")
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
    log = buf.decode(errors="replace") + "\nleds: %s\n" % " ".join(map(str, seen))
    open(os.path.join(out, name + ".log"), "w").write(log)
    # ファームウェアの EHCI の使いかたは見ない
    return log[max(log.find("ehci: version"), 0):]


def main():
    if len(sys.argv) < 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-usb.py BUSYBOX [ehci] [tree]   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    how = sys.argv[2:]
    if not how:
        dead = "usb-dead" in subprocess.run([QEMU, "-device", "help"], capture_output=True, text=True).stdout
        how = ["ehci"] + ["tree"] * bool(os.environ.get("AIOS_QEMU")) + ["dead"] * dead
        how += ["stuck"] * ("stuck=" in subprocess.run([QEMU, "-device", "qemu-xhci,help"], capture_output=True, text=True).stdout)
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
    if "dead" in how:
        # QEMU の xHCI の Address Device は、装置がすぐ答えるものと決めている (assert): そちらでは番地はもらって、そのあとだまる
        hub = ["-device", "usb-hub,bus=h.0,port=1", "-device", "usb-kbd,bus=h.0,port=1.1", "-device", "usb-dead,bus=h.0,port=1.2", "-device", "usb-mouse,bus=h.0,port=1.3"]
        ports = ["-device", "qemu-xhci,id=h,p2=8,p3=8", "-device", "usb-kbd,bus=h.0,port=1", "-device", "usb-dead,address=on,bus=h.0,port=2", "-device", "usb-mouse,bus=h.0,port=3"]
        for hc, args, kbus, on, mouse, want in (
                ("ehci", EHCI + hub, "a.0,port=3", "", "2-1.3", ["soon: 2-1.1 480", "hub port 1.2: SET_ADDRESS failed", "at: 2-1.1 480", "ehci: port 4: SET_ADDRESS failed", "back: 1-3 480"]),
                ("xhci", ports, "h.0,port=5", ",address=on", "1-3", ["soon: 1-1 480", "xhci: port 10: ", "at: 1-1 480", "xhci: port 12: ", "back: 1-5 480"])):
            log = run(elf, sys.argv[1], "dead-" + hc, kbus, args, DEAD.replace("DEAD", on), [gap()])
            check("%s: a device which never answers: the others are found" % hc, log,
                  [w + " QEMU USB Keyboard" * (w[-1] == "0") for w in want] + ["at: %s 480 QEMU USB Mouse" % mouse, "x86-usb: done"], ["panic:", "the controller is dead"])
            for what, most in (("insmod", 4000), ("stopped", 200), ("stopped again", 200)):
                ms = re.search(r"^%s: (\d+) ms" % what, log, re.M)
                ok = bool(ms) and int(ms[1]) <= most
                print("%s %s: %s: %s ms (at most %d)" % ("ok" if ok else "FAIL", hc, what, ms[1] if ms else "no answer,", most))
                bad += not ok
            # 装置 2 つに 3 回ずつ (Linux の PORT_INIT_TRIES)。つながったままの装置を、いつまでも数えなおさない
            n = len(re.findall(r"port [\d.]+: (?:SET_ADDRESS failed|no device descriptor)", log))
            print("%s %s: gave up after %d tries (6)" % ("ok" if n == 6 else "FAIL", hc, n))
            bad += n != 6
    if "stuck" in how:
        # Enable Slot (9)、Address Device (11)、Configure Endpoint (12) が 1 度ずつ
        for n, what in ((9, "Enable Slot"), (11, "Address Device"), (12, "Configure Endpoint")):
            args = ["-device", "qemu-xhci,id=h,p2=8,p3=8,stuck=%d" % (256 + n), "-device", "usb-kbd,bus=h.0,port=1", "-device", "usb-mouse,bus=h.0,port=2"]
            log = run(elf, sys.argv[1], "stuck-%d" % n, "h.0,port=3", args, STUCK)
            check("xhci: %s never finishes once" % what, log,
                  ["xhci: a command did not finish: aborting it", "at: 1-1 480 QEMU USB Keyboard", "at: 1-2 480 QEMU USB Mouse", "back: 1-3 480 QEMU USB Keyboard", "x86-usb: done"],
                  ["panic:", "the controller does not answer", "the controller is dead"])
    print("x86-usb: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
