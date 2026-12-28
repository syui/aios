#!/usr/bin/env python3
# カーネルが落ちた記録が、電源を切っても UEFI の変数に残るか (kernel/src/efipstore.rs): python3 test/efipstore.py
#   先に python3 test/x86-vm.py build (busybox)。x86_64 の QEMU と OVMF と mtools。AIOS_KERNEL に ELF があればそれを (なければ作る)
# 落として (SysRq の c)、変数に書いたところで QEMU を止める (RAM は消え、フラッシュの vars.fd だけが残る)。起こしなおすと
# /proc/ai/crash/kernel で読めるか。まだ片づいていないうちにまた落ちても、はじめのものが残るか。読んだあと、変数が消えるか。きれいに
# 止めたあとは、何もなく、また落ちれば書くか。ファームウェアの中で例外が出ても、カーネルは動きつづけるか。しくじった数を終了コードで
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
sys.path.insert(0, here)


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, path))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


lc, xb = load("latecut", "latecut.py"), load("x86boot", "x86-boot.py")
work = os.environ.get("AIOS_WORK", os.path.join(lc.vm.top, "build"))
lc.out = os.path.join(work, "efipstore")
lc.INIT = r"""#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp; mkdir -p /w
vars=/sys/firmware/efi/efivars
mount -t efivarfs efivarfs $vars 2>/dev/null
n=$(($(cat /w/boots 2>/dev/null || echo 0) + 1)); echo $n > /w/boots
k=/proc/ai/crash/kernel
echo "boot $n: vars $(ls $vars | grep -c dump-type0-), $(head -1 $k 2>/dev/null)"
echo "boot $n: marks $(grep -o 'mark [0-9]' $k 2>/dev/null | tr '\n' ' '), why $(grep -c 'sysrq triggered crash' $k 2>/dev/null)"
echo "boot $n: fillers $(sed -n 's/.*filler \([0-9]*\) of.*/\1/p' $k 2>/dev/null | awk 'NR > 1 && $1 != p + 1 { bad++ } { p = $1 } END { print NR, p + 0, bad + 0 }')"
if [ $n = 3 ] || [ $n = 5 ]; then
  sleep 75
  umount $vars; mount -t efivarfs efivarfs $vars
  echo "boot $n: after it was read: vars $(ls $vars | grep -c dump-type0-)"
  sync; mount -o remount,ro / ; poweroff -f
fi
if [ $n = 6 ]; then
  echo efi fault > /proc/ai/ctl
  echo "boot $n: after the fault: $(cat $vars/BootOrder-* 2>&1 >/dev/null | sed 's/.*: //'), alive"
fi
i=0; while [ $n != 2 ] && [ $i -lt 400 ]; do i=$((i + 1)); echo "filler $i of a log that is longer than what is kept ........................................"; done > /tmp/f
while read -r l; do echo "$l" > /dev/kmsg; done < /tmp/f
echo "mark $n" > /dev/kmsg; sync
echo "boot $n: crashes"
echo c > /proc/sysrq-trigger
"""
xb.ARGS = "console=ttyS0 init=/init root=/dev/vda rw panic=5"


class Vm:
    """落ちても起きなおさない (-no-reboot) QEMU。フラッシュの変数 (vars) とディスク (img) だけが、つぎの起動に残る"""

    def __init__(self, esp, img, code, vars):
        accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
        self.p = subprocess.Popen([
            "qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "1G", "-display", "none", "-no-reboot", "-serial", "stdio",
            "-drive", "if=pflash,format=raw,readonly=on,file=" + code, "-drive", "if=pflash,format=raw,file=" + vars, "-drive", "format=raw,snapshot=on,file=" + esp,
            "-drive", "if=none,id=d,format=raw,file=" + img, "-device", "virtio-blk-pci,drive=d"] + os.environ.get("AIOS_QEMU_ARGS", "").split(),
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.buf = ""
        self.t = threading.Thread(target=self.read, daemon=True)
        self.t.start()

    def read(self):
        while d := os.read(self.p.stdout.fileno(), 65536):
            self.buf += d.decode(errors="replace").replace("\r", "")

    def until(self, want, secs):
        end = time.time() + secs
        while not (m := re.search(want, self.buf)) and time.time() < end and self.p.poll() is None:
            time.sleep(0.05)
        return m or re.search(want, self.buf)

    def off(self):
        """電源を切る"""
        self.p.kill()
        self.p.wait()
        self.t.join(5)
        return self.buf


WROTE = r"efi_pstore: the last (\d+) bytes of the log are in (\d+) variables"


def main():
    code = next((c for c in xb.CODES if c and os.path.isfile(c)), None)
    if not code:
        sys.exit("efipstore: no UEFI firmware for x86_64 (set AIOS_EFI_CODE)")
    shutil.rmtree(lc.out, ignore_errors=True)
    os.makedirs(lc.out)
    os.makedirs(xb.out, exist_ok=True)
    esp, img, vars = xb.esp(lc.vm.kernel()), lc.build("efipstore", junk=0), os.path.join(lc.out, "vars.fd")
    shutil.copyfile(code.replace("CODE", "VARS"), vars)
    bad, log = 0, ""

    def check(what, ok):
        nonlocal bad
        bad += not ok
        print("%s %s" % ("ok" if ok else "FAIL", what), flush=True)

    def boot(want, secs=240):
        nonlocal log
        v = Vm(esp, img, code, vars)
        v.until(want, secs)
        time.sleep(0.5)
        log += v.off()
        return v.buf

    a = boot(WROTE)
    m = re.search(WROTE, a)
    check("the first boot finds nothing", "boot 1: vars 0, \n" in a)
    check("a panic writes the log to the firmware (%s)" % (m[0][12:] if m else "no"), m and m[2] == "16" and int(m[1]) > 16000)
    check("it says who was running, in what, and how much memory was left", re.search(r"\nCPU: \d+ PID: [1-9]\d* Comm: \S.* Syscall: [A-Z]\w+\nMem: \d+ MiB free of \d+.*; heap: \d+ of \d+ MiB in use\n", a))
    a = boot("Rebooting in")
    check("after the power was cut, the log is there", re.search(r"boot 2: vars [1-9]\d*, time \d+\n", a) and re.search("boot 2: marks .*mark 1 , why [1-9]", a))
    f = re.search(r"boot 2: fillers (\d+) (\d+) (\d+)", a)
    check("whole and in order (%s)" % (f and f[0]), f and int(f[1]) > 100 and f[2] == "400" and f[3] == "0")
    check("another panic before it was put away leaves the first one", "panic: " in a and not re.search(WROTE, a))
    # (止まるまで)
    a = boot("(?!)", 330)
    check("the third boot still sees the first one", re.search("boot 3: marks .*mark 1 , why [1-9]", a) and not re.search("boot 3: marks .*mark 2", a))
    check("it is erased after it was read", "boot 3: after it was read: vars 0" in a)
    a = boot(WROTE)
    check("after a clean stop there is nothing", "boot 4: vars 0, \n" in a and "efi_pstore: the kernel died" not in a)
    check("and the next panic is written again", re.search(WROTE, a))
    a = boot("(?!)", 330)
    check("which the next boot reads", re.search("boot 5: marks .*mark 4 , why [1-9]", a))
    a = boot("Rebooting in")
    check("a fault in the firmware does not stop the kernel", re.search(r"\[Firmware Bug\]: a runtime service faulted at 0x\w+ \(address 0x10\)", a) and "of a bad address: 0x8000000000000015" in a and "boot 6: after the fault: Input/output error, alive" in a)
    check("which does not call it again, even in a panic", "panic: " in a and "efi_pstore: cannot ask for the room: 0x8000000000000007" in a)
    open(os.path.join(lc.out, "serial.log"), "w").write(log)
    if bad:
        print("\n".join("   | " + l for l in log.split("\n") if re.search("efi|boot \\d|panic|extfs", l)))
    for f in (img, vars):
        os.remove(f)
    print("efipstore: %d failed (the serial log is %s)" % (bad, os.path.relpath(os.path.join(lc.out, "serial.log"))))
    return bad


sys.exit(main())
