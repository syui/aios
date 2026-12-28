#!/usr/bin/env python3
# こわれた FAT のディスクで、カーネルが落ちないか、止まらないか: test/badfat.c を /init にして、区画 2 つのディスク (1 が根の
# ext4、2 がこわれた FAT を書くところ) で起こす
#   python3 test/badfat.py KERNEL [--usb]      aarch64 の Image か x86_64 の ELF。e2fsprogs がいる
#       --usb: FAT を USB のメモリに (根は virtio)。virtio の読みは回って待つが、USB はいつも眠って待つ
# しくじれば 1 で終わる
import glob
import os
import shutil
import struct
import subprocess
import sys
import time

sys.dont_write_bytecode = True
import fragin

out = os.path.join(fragin.top, "build", "badfat")
MB = 1 << 20


def main():
    kernel, usb = sys.argv[1], "--usb" in sys.argv[2:]
    head = open(kernel, "rb").read(64)
    arm = head[:4] != b"\x7fELF" or head[18] == 183
    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("dev", "proc", "sys", "tmp", "etc"):
        os.makedirs(os.path.join(root, d))
    zig = sorted(glob.glob(os.path.join(os.environ.get("AIOS_ZIG", os.path.join(fragin.top, "build", "zig")), "*", "zig")))
    cc = [zig[-1], "cc", "-target", ("aarch64" if arm else "x86_64") + "-linux-musl"] if zig else ["gcc"]
    # いっぱいの FAT、名前を変える、開いたまま消す (test/fatfull.c) も、先に同じ区画で (badfat が動かす)
    for exe, name in (("init", "badfat"), ("fatfull", "fatfull")):
        subprocess.run(cc + ["-O2", "-static", "-w", "-o", os.path.join(root, exe), os.path.join(fragin.top, "test", name + ".c")], check=True)
    img = os.path.join(out, "disk")
    part = os.path.join(out, "part")
    for f in (img, part):
        if os.path.exists(f):
            os.remove(f)
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, part, "16M"], check=True, env=env, stderr=subprocess.DEVNULL)
    with open(img, "wb") as f:
        # MBR: 1 MiB から 16 MiB の ext4 と、そのあと 40 MiB
        entry = lambda kind, at, n: struct.pack("<B3sB3sII", 0, b"\xfe\xff\xff", kind, b"\xfe\xff\xff", at // 512, n // 512)
        f.write(b"\0" * 440 + struct.pack("<IH", 0x5e1f0002, 0) + entry(0x83, MB, 16 * MB) + (b"\0" * 16 if usb else entry(0x0c, 17 * MB, 40 * MB)) + b"\0" * 32 + b"\x55\xaa")
        f.seek(MB)
        f.write(open(part, "rb").read())
        f.truncate(57 * MB)
    stick = os.path.join(out, "stick")
    if usb:
        with open(stick, "wb") as f:
            f.write(b"\0" * 440 + struct.pack("<IH", 0x5e1f0004, 0) + entry(0x0c, MB, 40 * MB) + b"\0" * 48 + b"\x55\xaa")
            f.truncate(41 * MB)
    os.remove(part)
    log = os.path.join(out, "log")
    open(log, "w").close()
    hvf = sys.platform == "darwin"
    kvm = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    if arm:
        q = ["qemu-system-aarch64", "-global", "virtio-mmio.force-legacy=false", "-M", "virt", "-accel", "hvf" if hvf else "tcg", "-cpu", "host" if hvf else "max"]
    else:
        q = ["qemu-system-x86_64", "-M", "q35", "-accel", kvm, "-cpu", "host" if kvm == "kvm" else "max"]
    q += ["-smp", "2", "-m", "1G", "-display", "none", "-serial", "file:" + log, "-no-reboot", "-kernel", kernel, "-append", "root=/dev/vda1 rw init=/init panic=1 " + ("aios.disks=all " if usb else "") + "console=" + ("ttyAMA0" if arm else "ttyS0"),
          "-drive", "file=%s,if=none,format=raw,id=r" % img, "-device", "virtio-blk-%s,drive=r" % ("device" if arm else "pci")]
    if usb:
        q += ["-drive", "file=%s,if=none,format=raw,id=u" % stick, "-device", "qemu-xhci", "-device", "usb-storage,drive=u"]
    p = subprocess.Popen(q, stdin=subprocess.DEVNULL)
    end = time.time() + 180
    text = lambda: open(log, errors="replace").read()
    while p.poll() is None and time.time() < end and "panicked" not in text():
        time.sleep(0.2)
    late = p.poll() is None
    time.sleep(0.5)
    p.kill()
    p.wait()
    for f in filter(os.path.exists, (img, stick)):
        os.remove(f)
    lines = [l for l in text().split("\n") if l.startswith(("ok ", "FAIL", "at ", "badfat:", "borrowed:", "panic", "backtrace"))]
    good = not any(l.startswith("borrowed:") for l in lines) and any(l.startswith("badfat:") and l.endswith(" 0 failed") for l in lines)
    show = lines if not good else [l for l in lines if not l.startswith("at ")]
    print("\n".join(show[-20:]))
    if not good:
        print("FAIL badfat: %s (%s)" % ("the machine stopped" if late else "it ended early or failed", log))
    return not good


if __name__ == "__main__":
    sys.exit(main())
