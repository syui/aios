#!/usr/bin/env python3
# Windows が作った NTFS の像を正しく読めるか、こわれた像でカーネルが落ちないか、止まらないか: test/badntfs.c を /init にして、
# 区画 2 つのディスク (1 が根の ext4、2 が像の NTFS) で起こす
#   python3 test/badntfs.py KERNEL [IMAGE LIST] [--usb] [--secs N] [--seed N]
#       KERNEL は aarch64 の Image か x86_64 の ELF。e2fsprogs がいる
#       IMAGE LIST: 像と、Windows から見た中身の表。なければ test/ntfs.img.xz と test/ntfs.tsv (作りかたは test/mkntfs.ps1)
#       --usb: 像を、そのまま USB のメモリとしてつなぐ (根は virtio)。--secs 0: こわさない (大きい像の読みだけ)
#       --nvme: 像を NVMe に、根を USB に: ほかの OS のはいった PC で、rd.modules_load=nvme でそのディスクを読む形。1 バイトも
#               変わっていないことも見る (--secs は 0)
#   python3 test/badntfs.py --pack OUT.vhd test/ntfs.img.xz     作った像を、作った機械の番号 (SID) を消して固める
# しくじれば 1 で終わる
import glob
import hashlib
import lzma
import os
import shutil
import struct
import subprocess
import sys
import time

sys.dont_write_bytecode = True
import fragin

MB = 1 << 20


def ntfs_part(f):
    # 像の中の NTFS の区画の (番号、場所、大きさ)。区画の表 (GPT) がなければ、ぜんぶ (番号は "")
    f.seek(512)
    head = f.read(512)
    if head[:8] == b"EFI PART":
        f.seek(struct.unpack_from("<Q", head, 72)[0] * 512)
        for i in range(struct.unpack_from("<I", head, 80)[0]):
            e = f.read(128)
            if e[:16] == bytes.fromhex("a2a0d0ebe5b9334487c068b6b72699c7"):
                a, b = struct.unpack_from("<QQ", e, 32)
                return i + 1, a * 512, (b + 1 - a) * 512
    return "", 0, f.seek(0, 2)


def pack(vhd, to):
    b = bytearray(open(vhd, "rb").read()[:-512])  # 終わりの 512 バイトは VHD の見出し
    sid = b"\1\5\0\0\0\0\0\5" + struct.pack("<I", 21)
    at = b.find(sid)
    while at >= 0:
        b[at + 12:at + 24] = struct.pack("<3I", 1, 2, 3)
        at = b.find(sid, at + 24)
    open(to, "wb").write(lzma.compress(bytes(b), preset=9 | lzma.PRESET_EXTREME))


def main():
    if sys.argv[1:2] == ["--pack"]:
        return pack(*sys.argv[2:4])
    args, opt = [], {"--secs": "15", "--seed": "1"}
    a = iter(sys.argv[1:])
    usb = nvme = False
    for x in a:
        if x == "--usb":
            usb = True
        elif x == "--nvme":
            nvme = True
        elif x in opt:
            opt[x] = next(a)
        else:
            args.append(x)
    kernel = args[0]
    if nvme:
        opt["--secs"] = "0"
    head = open(kernel, "rb").read(64)
    arm = head[:4] != b"\x7fELF" or head[18] == 183
    out = os.path.join(fragin.top, "build", "badntfs-%d" % os.getpid())
    root = os.path.join(out, "root")
    for d in ("dev", "proc", "sys", "tmp", "etc"):
        os.makedirs(os.path.join(root, d))
    zig = sorted(glob.glob(os.path.join(os.environ.get("AIOS_ZIG", os.path.join(fragin.top, "build", "zig")), "*", "zig")))
    cc = [zig[-1], "cc", "-target", ("aarch64" if arm else "x86_64") + "-linux-musl"] if zig else ["gcc"]
    subprocess.run(cc + ["-O2", "-static", "-w", "-o", os.path.join(root, "init"), os.path.join(fragin.top, "test", "badntfs.c")], check=True)
    image, names = args[1:3] if len(args) > 2 else (os.path.join(fragin.top, "test", "ntfs.img.xz"), os.path.join(fragin.top, "test", "ntfs.tsv"))
    shutil.copy(names, os.path.join(root, "list"))
    with open(image, "rb") if not image.endswith(".xz") else lzma.open(image, "rb") as f:
        num, at, n = ntfs_part(f)
    # /init は引数をもらえないので、ファイルで
    with open(os.path.join(root, "args"), "w") as f:
        f.write("%s /list %s %s\n" % ("/dev/sda%s" % num if usb else "/dev/nvme0n1p%s" % num if nvme else "/dev/vda2", opt["--secs"], opt["--seed"]))
    img, part, stick = (os.path.join(out, n) for n in ("disk", "part", "stick"))
    env = dict(os.environ, PATH=os.environ["PATH"] + ":/opt/homebrew/opt/e2fsprogs/sbin:/usr/sbin:/sbin")
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, part, "24M"], check=True, env=env, stderr=subprocess.DEVNULL)

    def copy(f, o, n):
        # 0 のところは穴に
        while n > 0 and (b := f.read(min(MB, n))):
            o.seek(len(b), 1) if not any(b) else o.write(b)
            n -= len(b)
        o.truncate()

    with (lzma.open if image.endswith(".xz") else open)(image, "rb") as f, open(img, "wb") as o:
        entry = lambda kind, at, n: struct.pack("<B3sB3sII", 0, b"\xfe\xff\xff", kind, b"\xfe\xff\xff", at // 512, n // 512)
        o.write(b"\0" * 440 + struct.pack("<IH", 0x5e1f0003, 0) + entry(0x83, MB, 24 * MB) + entry(7, 25 * MB, n) + b"\0" * 32 + b"\x55\xaa")
        o.seek(MB)
        o.write(open(part, "rb").read())
        o.seek(25 * MB)
        f.seek(at)
        copy(f, o, n)
        if usb or nvme:
            f.seek(0)
            with open(stick, "wb") as o:
                copy(f, o, 1 << 62)
    os.remove(part)
    digest = lambda: hashlib.file_digest(open(stick, "rb"), "sha256").hexdigest() if nvme else ""
    was = digest()
    log = os.path.join(out, "log")
    open(log, "w").close()
    hvf = sys.platform == "darwin"
    kvm = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    if arm:
        q = ["qemu-system-aarch64", "-global", "virtio-mmio.force-legacy=false", "-M", "virt", "-accel", "hvf" if hvf else "tcg", "-cpu", "host" if hvf else "max"]
    else:
        q = ["qemu-system-x86_64", "-M", "q35", "-accel", kvm, "-cpu", "host" if kvm == "kvm" else "max"]
    blk = "virtio-blk-" + ("device" if arm else "pci")
    q += ["-smp", "2", "-m", "1G", "-device", "virtio-rng-" + ("device" if arm else "pci"), "-display", "none", "-serial", "file:" + log, "-no-reboot", "-kernel", kernel,
          "-append", ("root=/dev/sda1 aios.disks=root rd.modules_load=nvme" if nvme else "root=/dev/vda1 aios.disks=all") + " rw init=/init panic=1 console=" + ("ttyAMA0" if arm else "ttyS0"),
          "-drive", "file=%s,if=none,format=raw,id=r" % img, *(["-device", "qemu-xhci", "-device", "usb-storage,drive=r"] if nvme else ["-device", blk + ",drive=r"])]
    if nvme:
        q += ["-drive", "file=%s,if=none,format=raw,id=n" % stick, "-device", "nvme,drive=n,serial=win"]
    if usb:
        q += ["-drive", "file=%s,if=none,format=raw,id=n" % stick, "-device", "qemu-xhci", "-device", "usb-storage,drive=n"]
    p = subprocess.Popen(q, stdin=subprocess.DEVNULL)
    end = time.time() + 120 + int(opt["--secs"])
    text = lambda: open(log, errors="replace").read()
    while p.poll() is None and time.time() < end and "panicked" not in text():
        time.sleep(0.2)
    late = p.poll() is None
    time.sleep(0.5)
    p.kill()
    p.wait()
    lines = [l for l in text().split("\n") if l.startswith(("ok ", "FAIL", "at ", "badntfs:", "borrowed:", "panic", "backtrace"))]
    moved = digest() != was
    if moved:
        lines.append("FAIL something was written to the NVMe disk")
    good = "badntfs: 0 failed" in lines and not moved and not any(l.startswith("borrowed:") for l in lines)
    show = [l for l in lines if not l.startswith("at ")] if good else lines
    print("\n".join(show[-400:] if not good else show))
    if good:
        shutil.rmtree(out)
    else:
        for f in filter(os.path.exists, (img, stick)):
            os.remove(f)
        print("FAIL badntfs: %s (%s)" % ("the machine stopped" if late else "it ended early or failed", log))
    return not good


if __name__ == "__main__":
    sys.exit(main())
