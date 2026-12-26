#!/usr/bin/env python3
# キーボードの SysRq (kernel/src/sysrq.rs): python3 test/sysrq.py     先に python3 test/x86-vm.py build (busybox)
# x86_64 のカーネルを QEMU で、USB のキーボードで Alt + SysRq を押す。書いている人がいるまま s、u、b で起こしなおし、ext4 がきれいで、書いた
# ものがみなあって、前の記録も読めるか。それから e、i、f (プロセス)、c (落ちて、起きる)、o (電源を切る)。字は読む人に行かず、
# Alt + SysRq だけなら行くか。許していないものはしないか
#   AIOS_KERNEL に ELF があればそれを。AIOS_ACCEL で KVM か。しくじった数を終了コードで
import importlib.util
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(os.environ.get("AIOS_WORK", os.path.join(lc.vm.top, "build")), "sysrq")
lc.INIT = r"""#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
echo "aios-module usbhid" > /tmp/usbhid.ko; insmod /tmp/usbhid.ko
named() { for e in /sys/class/input/event*; do [ "$(cat $e/device/name)" = "QEMU QEMU USB Keyboard" ] && echo /dev/input/${e##*/}; done | head -1; }
i=0; while [ -z "$(named)" ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
n=$(cat /w/boots 2>/dev/null || echo 0)
mkdir -p /w; echo $((n + 1)) > /w/boots; sync
case $n in
0) echo "root: $(awk '$5 == "/" {print $6}' /proc/self/mountinfo)"
   /t/sysrq keys $(named) &
   /t/sysrq writer /w/log /w/map &
   wait;;
1) echo "boot 2: before: $(grep -c 'sysrq: Resetting' /proc/ai/crash/kernel)"
   echo "log: $(wc -l < /w/log) lines, $(awk '$1 != NR - 1' /w/log | wc -l) wrong"
   /t/sysrq rt & rt=$!; sh -c 'trap "echo child: SIGTERM; exit 3" TERM; echo child: ready; while :; do sleep 0.1; done' & c=$!
   wait $c; echo "child: $?"; wait $rt; echo "rt: $?"
   sh -c 'trap "" TERM; echo child: deaf; while :; do sleep 0.1; done'; echo "deaf child: $?"
   sh -c 'a=x; i=0; while [ $i -lt 25 ]; do a=$a$a; i=$((i + 1)); done; echo child: big; while :; do sleep 0.1; done'; echo "big child: $?"
   /t/sysrq keys $(named) &
   echo 0 > /proc/sys/kernel/sysrq; echo "sysrq: off"; sleep 5
   echo 176 > /proc/sys/kernel/sysrq; echo "sysrq: some"; sleep 5
   echo 1 > /proc/sys/kernel/sysrq; echo "sysrq: all"; wait;;
*) echo "boot 3: before: $(grep -c 'sysrq triggered crash' /proc/ai/crash/kernel)"; sleep 1000;;
esac
"""


class Vm:
    def __init__(self, kernel, img):
        accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
        self.qmp = "/tmp/sysrq-%d.qmp" % os.getpid()
        self.p = subprocess.Popen([
            "qemu-system-x86_64", "-M", "q35,i8042=off", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "2", "-m", "1G", "-display", "none", "-serial", "stdio",
            "-qmp", "unix:%s,server=on,wait=off" % self.qmp, "-kernel", kernel, "-append", "console=ttyS0 init=/init root=/dev/vda rw panic=1",
            "-drive", "if=none,id=d,format=raw,file=" + img, "-device", "virtio-blk-pci,drive=d", "-device", "qemu-xhci,id=hc", "-device", "usb-kbd,bus=hc.0"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.buf, self.at = b"", 0
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        while d := os.read(self.p.stdout.fileno(), 65536):
            self.buf += d.replace(b"\r", b"")

    def until(self, *want, secs=90):
        """want がみな (どの順でも) 出るまで。ここまでに (前の until のあとに) 出たものを答える。出なければ None"""
        end = time.time() + secs
        while True:
            t = self.buf[self.at:]
            if all(re.search(w.encode(), t) for w in want):
                time.sleep(0.3)
                t = self.buf[self.at:]
                self.at += len(t)
                return t.decode(errors="replace")
            if time.time() > end or self.p.poll() is not None:
                print("      waited for %s; the last lines: %s" % (want, t.decode(errors="replace").split("\n")[-6:]))
                self.at += len(t)
                return None
            time.sleep(0.05)

    def press(self, *keys):
        s = socket.socket(socket.AF_UNIX)
        s.connect(self.qmp)
        f = s.makefile("rwb", buffering=0)
        f.readline()
        for c in ({"execute": "qmp_capabilities"}, {"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": k} for k in keys], "hold-time": 100}}):
            f.write(json.dumps(c).encode() + b"\n")
            while b'"return"' not in (l := f.readline()) and l:
                if b'"error"' in l:
                    sys.exit("sysrq: " + l.decode())
        s.close()


def typed(text):
    return re.findall(r"^key (\d+/\d)$", text or "", re.M)


def main():
    os.makedirs(lc.out, exist_ok=True)
    kernel, img = lc.vm.kernel(), lc.build("sysrq", junk=0)
    v, bad = Vm(kernel, img), 0

    def check(name, ok, why=""):
        nonlocal bad
        bad += not ok
        print("%s %s%s" % ("ok" if ok else "FAIL", name, "" if ok else ": %s" % (why,)), flush=True)

    try:
        check("the machine starts", v.until("keys: ready", "writer: ready", secs=180))
        v.press("a")
        t = v.until("key 30/0")
        check("a key", typed(t) == ["30/1", "30/0"], t)
        v.press("alt", "sysrq", "h")
        t = v.until("sysrq: HELP : loglevel", "key 56/0")
        check("Alt + SysRq + h: a list, and nobody else sees the h", typed(t) == ["56/1", "56/0"], t)
        v.press("alt", "sysrq")
        t = v.until("key 99/0", "(?s)key 99/0.*key 56/0")
        check("Alt + SysRq alone: for the others", typed(t) == ["56/1", "56/0", "56/1", "99/1", "99/0", "56/0"], t)
        v.press("alt", "sysrq", "8")
        check("8", v.until("sysrq: Loglevel set to 8"))
        v.press("alt", "sysrq", "s")
        check("s", v.until("sysrq: Emergency Sync", "Emergency Sync complete"))
        v.press("alt", "sysrq", "u")
        t = v.until("Emergency Remount complete", r"writer: errno \d+ after \d+ lines", r"writer: signal \d+")
        m = re.search(r"writer: errno (\d+) after (\d+)", t or "")
        check("u: writing fails from now on (EROFS, and SIGBUS for a map)", m and m[1] == "30" and "writer: signal 7 " in t, t)
        time.sleep(2)
        look = os.path.join(lc.out, "look.img")
        lc.copy(img, look)
        r = subprocess.run([lc.vm.tool("e2fsck"), "-fn", look], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        os.remove(look)
        check("and the disk is clean", r.returncode == 0 and "recover" not in r.stdout, r.stdout)
        v.press("alt", "sysrq", "b")
        t = v.until("sysrq: Resetting", r"boot 2: before: \d", r"log: \d+ lines", "child: ready", "rt: ready", secs=180)
        check("b: starts again, and the last messages are there", re.search("boot 2: before: [1-9]", t or ""), t)
        k = re.search(r"log: (\d+) lines, (\d+) wrong", t or "")
        check("everything written is there", m and k and k[1] == m[2] and k[2] == "0", "%s; %s" % (m and m[0], k and k[0]))
        v.press("alt", "sysrq", "e")
        t = v.until("child: SIGTERM", r"child: \d", r"rt: \d+", "child: deaf")
        check("e: SIGTERM to all but init", t and "child: 3" in t and "rt: 143" in t, t)
        v.press("alt", "sysrq", "i")
        t = v.until(r"deaf child: \d+", "child: big", secs=180)
        check("i: SIGKILL to all but init", t and "deaf child: 137" in t, t)
        v.press("alt", "sysrq", "f")
        t = v.until(r"big child: \d+", "keys: ready", "sysrq: off")
        check("f: kills the one with the most memory", t and "big child: 137" in t and "Manual OOM execution" in t, t)
        v.press("alt", "sysrq", "h")
        t = v.until("key 56/0", "key 99/0", "key 35/0")
        check("with /proc/sys/kernel/sysrq 0: only keys", t and "HELP" not in t and typed(t)[:3] == ["56/1", "99/1", "35/1"], t)
        v.until("sysrq: some")
        v.press("alt", "sysrq", "m")
        check("with 176: m is not allowed", v.until("This sysrq operation is disabled"))
        v.press("alt", "sysrq", "s")
        check("but s is", v.until("Emergency Sync complete"))
        v.until("sysrq: all")
        v.press("alt", "sysrq", "c")
        t = v.until("sysrq triggered crash", r"boot 3: before: \d", secs=180)
        check("c: panics, starts again", re.search("boot 3: before: [1-9]", t or ""), t)
        v.press("alt", "sysrq", "o")
        v.until("aios: power off")
        try:
            v.p.wait(20)
        except subprocess.TimeoutExpired:
            pass
        check("o: turns the power off", v.p.poll() == 0)
    finally:
        v.p.kill()
        v.p.wait()
        open(os.path.join(lc.out, "run.log"), "wb").write(v.buf)
        for f in (img, v.qmp):
            if os.path.exists(f):
                os.remove(f)
    print("sysrq: %d failed" % bad)
    return bad


sys.exit(main())
