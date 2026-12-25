#!/usr/bin/env python3
# でたらめなシステムコール (test/fuzz.c) で、カーネルが倒れないか、止まらないかを QEMU の中で見る。
#   使い方: python3 test/fuzz.py KERNEL [秒 (30)] [種 (今の時刻)] [同時の数 (8)] [--linux]
#     KERNEL は aios の ELF か Image (x86_64 と aarch64)。--linux なら Linux の bzImage か Image (くらべるとき)
#   種がちがえば、いくつもいっしょに動かせる (build/fuzz/種/)。AIOS_SMP (4)、AIOS_MEM (2G)、AIOS_QEMU_ARGS
# しくじったら、その種でまた動かす (いくつも同時に動くので、いつも同じにはならない)。ログは build/fuzz/種/log
import glob
import os
import re
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fragin


def main():
    a = [x for x in sys.argv[1:] if not x.startswith("--")]
    linux = "--linux" in sys.argv
    secs, seed, many = (a[1:] + ["30", str(int(time.time())), "8"][len(a) - 1:])[:3]
    head = open(a[0], "rb").read(64)
    arm = head[56:60] == b"ARMd" or (head[:4] == b"\x7fELF" and head[18] == 183)
    out = os.path.join(fragin.top, "build", "fuzz", seed)
    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("dev", "proc", "sys", "tmp", "etc"):
        os.makedirs(os.path.join(root, d))
    zig = sorted(glob.glob(os.path.join(os.environ.get("AIOS_ZIG", os.path.join(fragin.top, "build", "zig")), "*", "zig")))
    cc = [zig[-1], "cc", "-target", ("aarch64" if arm else "x86_64") + "-linux-musl"] if zig else ["gcc"]
    subprocess.run(cc + ["-O2", "-static", "-w", "-o", os.path.join(root, "init"), os.path.join(fragin.top, "test", "fuzz.c")], check=True)
    fragin.out = out
    disk, args = fragin.pack(root, linux)
    log = os.path.join(out, "log")
    open(log, "w").close()
    if arm:
        disk = [x.replace("virtio-blk-pci", "virtio-blk-device") for x in disk]
        accel = "hvf" if sys.platform == "darwin" else "kvm" if os.access("/dev/kvm", os.W_OK) and os.uname().machine == "aarch64" else "tcg"
        q = ["qemu-system-aarch64", "-global", "virtio-mmio.force-legacy=false", "-M", "virt"]
        con = "ttyAMA0"
    else:
        accel = "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg"
        q, con = ["qemu-system-x86_64", "-M", "q35"], "ttyS0"
    q += ["-accel", accel, "-cpu", "max" if accel == "tcg" else "host", "-smp", os.environ.get("AIOS_SMP", "4"), "-m", os.environ.get("AIOS_MEM", "2G"), "-display", "none", "-serial", "file:" + log,
          "-no-reboot", "-nic", "none", "-device", "virtio-gpu-device" if arm else "virtio-gpu-pci", "-kernel", a[0], "-append", "console=%s init=/init panic=1 softlockup_panic=1 fuzz=%s,%s,%s %s" % (con, secs, seed, many, args)] + disk + os.environ.get("AIOS_QEMU_ARGS", "").split()
    p = subprocess.Popen(q, stdin=subprocess.DEVNULL)
    end = time.time() + float(secs) + 90
    try:
        p.wait(end - time.time())
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    text = open(log, errors="replace").read().replace("\r", "")
    ok = "\nfuzz: alive\n" in text and not re.search(r"panic: |Kernel panic|BUG:|borrowed: ", text)
    for l in text.split("\n"):
        # 端末にでたらめを書くものもあるので、行の途中からでも
        m = re.search(r"\d+ rounds, .*|accepted: .*|mem \w+.*kB|left: .*|seed \d+: .*|panic: .*|watchdog: .*|heap: no.*|borrowed: .*|backtrace: .*|NMI backtrace.*", l)
        if m:
            print("  " + m.group()[:400])
    if "\nfuzz: " not in text:
        print("\n".join(l[:200] for l in text.split("\n")[-6:]))
    shutil.rmtree(root)
    print("%s fuzz: %s s from seed %s" % ("ok" if ok else "FAIL", secs, seed))
    return not ok


if __name__ == "__main__":
    sys.exit(main())
