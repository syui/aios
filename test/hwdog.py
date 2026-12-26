#!/usr/bin/env python3
# チップセットの番犬 (kernel/src/drivers/watchdog): python3 test/hwdog.py [場合...]     先に python3 test/x86-vm.py build (busybox)
# x86_64 のカーネルを QEMU で動かし、番犬の数える時間より長く動いていられるか。どの CPU も止めると起こしなおして、止まる前の記録が
# 読めるか。kernel.panic が 0 なら、止まったままか
#   itco wdat wdat-rtc wdat-off    ふつうの QEMU で (言わなければ、これだけ。ACPI の WDAT は、QEMU の TCO のことを書いた表を渡す)
#   cnl cnl-locked spt spt-locked zen carrizo hudson sb700 fast
#                                  test/qemu-dog.patch の QEMU で (AIOS_QEMU に、その qemu-system-x86_64)。all なら、みな
#   AIOS_KERNEL に ELF があればそれを。AIOS_ACCEL で KVM か。しくじった数を終了コードで
import concurrent.futures
import importlib.util
import os
import re
import shutil
import struct
import subprocess
import sys
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(os.environ.get("AIOS_WORK", os.path.join(lc.vm.top, "build")), "hwdog")
lc.INIT = r"""#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t tmpfs tmpfs /tmp; mkdir -p /w
n=$(cat /w/boots 2>/dev/null || echo 0)
echo $((n + 1)) > /w/boots; sync
echo "boot $((n + 1)): before: $(grep -c 'hwdog: freezing' /proc/ai/crash/kernel 2>/dev/null)"
[ $n = 0 ] || echo 0 > /proc/sys/kernel/panic
sleep 12
echo "hwdog: freezing" > /dev/kmsg; sleep 2; sync
echo "boot $((n + 1)): freezes"; sleep 0.2
echo lockup all > /proc/ai/ctl
"""


def gas(space, addr, width, shift=0):
    return struct.pack("<BBBBQ", space, 8 << (width - 1), shift, width, addr)


def wdat(flags=1, rtc=False):
    """QEMU の ICH9 の TCO (I/O の口の 0x660 から) と GCS のことを書いた WDAT (頭の 36 バイトは QEMU がつける)"""
    READ, COUNTDOWN, WRITE, SET, KEEP = 0, 1, 2, 3, 0x80
    rld, sts2, cnt1, tmr = gas(1, 0x660, 2), gas(1, 0x666, 2, 1), gas(1, 0x668, 2, 11), gas(1, 0x672, 2)
    rows = [
        (1, WRITE, rld, 1, 0x3ff), (4, COUNTDOWN, rld, 0, 0x3ff), (6, SET | KEEP, tmr, 0, 0x3ff),
        (8, READ, cnt1, 0, 1), (9, WRITE | KEEP, cnt1, 0, 1), (11, WRITE | KEEP, cnt1, 1, 1),
        (17, WRITE | KEEP, gas(0, 0xfed1f410, 3, 5), 0, 1), (32, READ, sts2, 1, 1), (33, WRITE, gas(1, 0x666, 2), 4, 0xffff),
        # 知らないことの行は、飛ばす
        (99, WRITE, gas(1, 0x80, 1), 0, 0xff),
    ]
    if rtc:
        rows.append((33, WRITE, gas(1, 0x72, 1), 0, 0xff))
    b = struct.pack("<IHBBB3xIIIB3xI", 0x20, 0xff, 0xff, 0xff, 0xff, 600, 0x3ff, 2, flags, len(rows))
    return b + b"".join(struct.pack("<BBH", a, i, 0) + g + struct.pack("<II", v, m) for a, i, g, v, m in rows)


def intel(dev, *more):
    return ["-device", "aios-dog,addr=1f.4,multifunction=on,vendor=0x8086,device=%s%s" % (dev, "".join("," + m for m in more))]


def amd(vendor, dev, rev, *more):
    return ["-device", "aios-dog,vendor=%s,device=%s,rev=%s%s" % (vendor, dev, rev, "".join("," + m for m in more))]


P2SB = ["-device", "aios-p2sb,addr=1f.1,multifunction=on"]
ITCO, WDAT, SP = "iTCO_wdt.heartbeat=4", "wdat_wdt.timeout=4", "sp5100_tco.heartbeat=5"
NONE = "(wdt|tco): initialized"
# 名前: (QEMU の引数、カーネルの引数、起動のときに出る字、起こしなおすか、出ないはずの字)
CASES = {
    "itco": ([], ITCO, "iTCO_wdt: initialized. heartbeat=4 sec, TCOBASE=0x0660", True, "wdat"),
    "wdat": (wdat(), WDAT, "wdat_wdt: initialized. timeout=4 sec", True, "iTCO"),
    "wdat-rtc": (wdat(rtc=True), ITCO, "(?s)Skipping WDAT .*iTCO_wdt: initialized", True, "wdat_wdt"),
    "wdat-off": (wdat(0), ITCO, "wdat_wdt: turned off by the firmware", False, NONE),
    "cnl": (intel("0xa323"), ITCO, "iTCO_wdt: initialized. heartbeat=4 sec, TCOBASE=0x0400", True, "sp5100"),
    "cnl-locked": (intel("0x7a23", "locked=on"), ITCO, "iTCO_wdt: unable to reset NO_REBOOT flag", False, NONE),
    "spt": (intel("0xa123") + P2SB, ITCO, "iTCO_wdt: initialized. heartbeat=4 sec, TCOBASE=0x0400", True, "sp5100"),
    "spt-locked": (intel("0xa2a3", "locked=on") + P2SB, ITCO, "iTCO_wdt: unable to reset NO_REBOOT flag", False, NONE),
    "zen": (amd("0x1022", "0x790b", "0x61"), ITCO.replace("4", "0") + " " + SP, "sp5100-tco: initialized. heartbeat=5 sec, MMIO 0xfeb00000", True, "iTCO"),
    "carrizo": (amd("0x1022", "0x790b", "0x49"), ITCO.replace("4", "0") + " " + SP, "sp5100-tco: initialized. heartbeat=5 sec, MMIO 0xfed80b00", True, "iTCO"),
    "hudson": (amd("0x1022", "0x780b", "0x14"), ITCO.replace("4", "0") + " " + SP, "sp5100-tco: initialized. heartbeat=5 sec, MMIO 0xfed90000", True, "iTCO"),
    "sb700": (amd("0x1002", "0x4385", "0x3c"), ITCO.replace("4", "0") + " " + SP, "sp5100-tco: initialized. heartbeat=5 sec, MMIO 0xfed90000", True, "iTCO"),
    "fast": (amd("0x1022", "0x790b", "0x61", "tick-us=100"), ITCO.replace("4", "0") + " " + SP, "sp5100-tco: it counted .* not used", False, "last restart"),
}
STOCK = ["itco", "wdat", "wdat-rtc", "wdat-off"]


class Vm:
    def __init__(self, kernel, img, more, args):
        # 4G: RAM が 4 GiB の上にもつづくと、装置の番地は RAM の範囲の中の穴になる (ふつうの PC と同じ)
        accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
        self.p = subprocess.Popen([
            os.environ.get("AIOS_QEMU", "qemu-system-x86_64"), "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "2", "-m", "4G", "-display", "none",
            "-serial", "stdio", "-kernel", kernel, "-append", "console=ttyS0 init=/init root=/dev/vda rw " + args,
            "-drive", "if=none,id=d,format=raw,file=" + img, "-device", "virtio-blk-pci,drive=d"] + more, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.buf = ""
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        while d := os.read(self.p.stdout.fileno(), 65536):
            self.buf += d.decode(errors="replace").replace("\r", "")

    def until(self, want, secs):
        end = time.time() + secs
        while not (m := re.search(want, self.buf)) and time.time() < end and self.p.poll() is None:
            time.sleep(0.05)
        return m


def case(name, kernel, base):
    more, args, says, restarts, no = CASES[name]
    img, out = os.path.join(lc.out, name + ".img"), []
    lc.copy(base, img)
    if isinstance(more, bytes):
        table = os.path.join(lc.out, name + ".wdat")
        open(table, "wb").write(more)
        more = ["-acpitable", "sig=WDAT,data=" + table]
    v = Vm(kernel, img, more, args)
    try:
        t = v.until(r"boot 1: freezes", 180) and v.buf
        out.append(("stays up", t and "boot 2" not in t))
        out.append(("says what it found", t and re.search(says, t) and not re.search(no, t)))
        # 起こしなおすのは、数える時間の 2 回分まで (iTCO)
        m = v.until(r"boot 2: before: (\d+)", 90 if restarts else 25)
        if restarts:
            out.append(("restarts a machine with no CPU left", m))
            out.append(("knows why it restarted", m and "the last restart was by the watchdog" in v.buf))
            out.append(("has the log up to the freeze", m and m[1] != "0"))
            out.append(("freezes again", v.until("boot 2: freezes", 120)))
            m = v.until("boot 3", 25)
            out.append(("with kernel.panic 0, it stays as it is", not m and v.p.poll() is None))
        else:
            out.append(("does not restart", not m and v.p.poll() is None))
    finally:
        v.p.kill()
        v.p.wait()
        os.remove(img)
        open(os.path.join(lc.out, name + ".log"), "w").write(v.buf)
    return out, v.buf


def main():
    names = sys.argv[1:] or STOCK
    names = list(CASES) if names == ["all"] else names
    if wrong := [n for n in names if n not in CASES]:
        sys.exit("hwdog: no such case: %s (%s)" % (" ".join(wrong), " ".join(CASES)))
    shutil.rmtree(lc.out, ignore_errors=True)
    os.makedirs(lc.out)
    kernel, base, bad = lc.vm.kernel(), lc.build("hwdog", junk=0), 0
    # 待つ時間がほとんどなので、2 つずつ
    with concurrent.futures.ThreadPoolExecutor(2) as ex:
        for name, got in [(n, ex.submit(case, n, kernel, base)) for n in names]:
            rows, log = got.result()
            for what, ok in rows:
                bad += not ok
                print("%s %s: %s" % ("ok" if ok else "FAIL", name, what), flush=True)
            if not all(ok for _, ok in rows):
                print("\n".join("   | " + l for l in log.split("\n") if re.search("wdt|sp5100|WDAT|boot|panic|BUG", l)))
    os.remove(base)
    print("hwdog: %d failed" % bad)
    return min(bad, 125)


sys.exit(main())
