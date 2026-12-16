#!/usr/bin/env python3
# x86_64 のカーネルが QEMU で起きて sh が動くか: python3 test/x86-boot.py SH [pvh] [uefi]
#   SH は静的な x86_64 のシェル (initramfs の /bin/sh にする)。aios のものなら、x86_64 の Linux で
#     cd user && RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target x86_64-unknown-linux-gnu --bin aish
#   pvh   QEMU の -kernel に ELF をわたす (32 ビットの入口)
#   uefi  ESP に aiboot (BOOTX64.EFI) と /Image を置いて、EDK2 から (mtools が要る。ファームウェアは AIOS_EFI_CODE か下の CODES)
#   どちらも書かなければ両方。カーネルと aiboot はここでビルドし (build/x86-boot/)、起きたらシェルに打って答えを見る。
#   AIOS_QEMU_ARGS は QEMU にそのまま足す。AIOS_SMP (4)、AIOS_MEM (2G)、AIOS_CPU。/dev/kvm が使えれば KVM で (AIOS_ACCEL で決められる)。
#   AIOS_NVIDIA (kernel/nvidia/build.sh の nvidia.o) があれば、それを入れたカーネルで、RM の始めと終わりもたしかめる (GPU はなくてよい。装置は QEMU の edu)。
#   しくじった数を終了コードで
import os
import select
import shutil
import struct
import subprocess
import sys
import time

top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
out = os.path.join(top, "build", "x86-boot")
CODES = [os.environ.get("AIOS_EFI_CODE", ""), "/usr/share/edk2/x64/OVMF_CODE.4m.fd", "/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_CODE.fd",
         "/usr/share/qemu/edk2-x86_64-code.fd", "/opt/homebrew/share/qemu/edk2-x86_64-code.fd", "/usr/local/share/qemu/edk2-x86_64-code.fd"]
# 打つものと、出るはずの行
STEPS = [("echo hello from $0", "hello from /bin/sh"),
         ("for i in 1 2 3; do echo n=$((i*i)); done | while read l; do echo got $l; done", "got n=9"),
         ("(exit 7); echo status $?", "status 7"),
         ("echo kept > /tmp/f; read x < /tmp/f; echo $x", "kept")]


NVIDIA = bool(os.environ.get("AIOS_NVIDIA"))
ARGS = "console=ttyS0 init=/bin/sh" + (" aios.nvidia=test" if NVIDIA else "")


def build(sh):
    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "proc", "sys", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(sh, os.path.join(root, "bin", "sh"))
    os.chmod(os.path.join(root, "bin", "sh"), 0o755)
    env = dict(os.environ, AIOS_INITRD=root, CARGO_TARGET_DIR=os.path.join(out, "target"))
    subprocess.run(["cargo", "build", "--release", "--target", "x86_64-unknown-none"], cwd=top, env=env, check=True)
    return os.path.join(out, "target", "x86_64-unknown-none", "release", "aios")


def image(elf, to):
    """ELF の PT_LOAD を物理の番地の順に並べたもの (objcopy -O binary と同じ。PE の頭がここにある)"""
    d = open(elf, "rb").read()
    at, n = struct.unpack_from("<Q", d, 32)[0], struct.unpack_from("<H", d, 56)[0]
    segs = [struct.unpack_from("<IIQQQQQQ", d, at + i * 56) for i in range(n)]
    load = [(s[4], s[2], s[5]) for s in segs if s[0] == 1 and s[5]]
    base = min(p for p, _, _ in load)
    buf = bytearray(max(p + z for p, _, z in load) - base)
    for p, o, z in load:
        buf[p - base:p - base + z] = d[o:o + z]
    open(to, "wb").write(buf)


def esp(elf):
    boot = os.path.join(top, "boot")
    subprocess.run(["cargo", "build", "--release", "--target", "x86_64-unknown-uefi"], cwd=boot, env=dict(os.environ, CARGO_TARGET_DIR=os.path.join(out, "target")), check=True)
    img, kernel, conf = (os.path.join(out, n) for n in ("esp.img", "Image", "aios.conf"))
    image(elf, kernel)
    open(conf, "w").write("title aios\nlinux /Image\noptions %s\n" % ARGS)
    with open(img, "wb") as f:
        f.truncate(96 << 20)
    run = lambda *a: subprocess.run([a[0], "-i", img, *a[1:]], check=True)
    run("mformat", "-F", "::")
    run("mmd", "::/EFI", "::/EFI/BOOT", "::/loader", "::/loader/entries")
    run("mcopy", os.path.join(out, "target", "x86_64-unknown-uefi", "release", "aiboot.efi"), "::/EFI/BOOT/BOOTX64.EFI")
    run("mcopy", kernel, "::/Image")
    run("mcopy", conf, "::/loader/entries/aios.conf")
    return img


def check(name, args):
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    smp = os.environ.get("AIOS_SMP", "4")
    qemu = ["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", os.environ.get("AIOS_CPU", "host" if accel == "kvm" else "max"), "-smp", smp, "-m", os.environ.get("AIOS_MEM", "2G"), "-nographic", "-no-reboot"]
    if NVIDIA:
        args = args + ["-device", "edu"]
    p = subprocess.Popen(qemu + args + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf = b""

    def until(want, secs, at):
        nonlocal buf
        end = time.time() + secs
        while time.time() < end:
            if want in buf[at:]:
                return True
            if select.select([p.stdout], [], [], 0.2)[0]:
                d = os.read(p.stdout.fileno(), 65536)
                if not d:
                    break
                buf += d.replace(b"\r", b"")
        return want in buf[at:]

    bad = 0
    if not until(b"init: /bin/sh\n", 90, 0):
        print("FAIL %s: no shell" % name)
        bad = 1
    else:
        for cmd, want in STEPS:
            at = len(buf)
            # Enter は CR: シェルが行の編集 (raw) に入っていれば、LF では行が終わらない (cooked なら ICRNL が LF にする)
            p.stdin.write(cmd.encode() + b"\r")
            p.stdin.flush()
            ok = until(b"\n" + want.encode() + b"\n", 15, at)
            print("%s %s: %s" % ("ok" if ok else "FAIL", name, cmd))
            bad += not ok
        ok = smp == "1" or b"smp: %s cpus\n" % smp.encode() in buf
        print("%s %s: %s cpus" % ("ok" if ok else "FAIL", name, smp))
        bad += not ok
        if NVIDIA:
            until(b"nvidia: test ", 120, 0)
            until(b"\n", 5, max(buf.find(b"nvidia: test "), 0))
            for l in (l for l in buf.decode(errors="replace").split("\n") if l.startswith(("nvidia", "NVRM"))):
                print("   " + l)
            ok = b"\nnvidia: test ok: " in buf
            print("%s %s: nvidia" % ("ok" if ok else "FAIL", name))
            bad += not ok
    p.kill()
    p.wait()
    log = os.path.join(out, name + ".log")
    open(log, "wb").write(buf)
    if bad:
        print("\n".join(buf.decode(errors="replace").split("\n")[-40:]))
        print("x86-boot: the whole log is in %s" % os.path.relpath(log, top))
    return bad


def main():
    if len(sys.argv) < 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-boot.py SH [pvh] [uefi]   (SH: a static x86_64 shell)", file=sys.stderr)
        return 2
    how = sys.argv[2:] or ["pvh", "uefi"]
    elf = build(sys.argv[1])
    bad = 0
    if "pvh" in how:
        bad += check("pvh", ["-kernel", elf, "-append", ARGS])
    if "uefi" in how:
        code = next((c for c in CODES if c and os.path.isfile(c)), None)
        if not code:
            print("x86-boot: no UEFI firmware for x86_64 (set AIOS_EFI_CODE)", file=sys.stderr)
            return 2
        bad += check("uefi", ["-drive", "if=pflash,format=raw,readonly=on,file=" + code, "-drive", "format=raw,snapshot=on,file=" + esp(elf)])
    print("x86-boot: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
