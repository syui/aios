#!/usr/bin/env python3
# x86_64 のカーネルが QEMU で起きて sh が動くか: python3 test/x86-boot.py SH [pvh] [uefi]
#   SH は静的な x86_64 のシェル (initramfs の /bin/sh にする)。aios のものなら、x86_64 の Linux で
#     cd user && RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target x86_64-unknown-linux-gnu --bin aish
#   pvh   QEMU の -kernel に ELF をわたす (32 ビットの入口)。CPU は rdrand と rdseed なしで、乱数が時計のゆらぎからできるかも
#   uefi  ESP に aiboot (BOOTX64.EFI) と /Image を置いて、EDK2 から (mtools が要る。ファームウェアは AIOS_EFI_CODE か下の CODES)。
#         initrd には、AMD と Intel のどの CPU にも当たる、にせのマイクロコード (本物の CPU は署名のないものをことわるし、KVM は
#         書きこみをすてる)。CPU は、TCG なら Zen 3 のふり、どちらもハイパーバイザーの印なし (Intel は AIOS_CPU=SandyBridge,-hypervisor)
#         画面 (QEMU の VGA) にもシリアルと同じ字が出るか (kernel/src/fbcon.rs) も、画面を撮って font.txt で読みもどして見る。
#         SH のとなりに modprobe (user/) があれば、USB のキーボードで打った字がコンソールに届くか (kernel/src/kbd.rs) と、
#         CapsLock の明かりも
#   どちらも書かなければ両方。カーネルと aiboot はここでビルドし (build/x86-boot/)、起きたらシェルに打って答えを見る。
#   USB のコントローラは AIOS_USB (qemu-xhci。usb-ehci で EHCI)。
#   AIOS_QEMU_ARGS は QEMU にそのまま足す。AIOS_SMP (4)、AIOS_MEM (2G)、AIOS_CPU、AIOS_ARGS (コマンドラインに足す)。/dev/kvm が使えれば KVM で (AIOS_ACCEL で決められる)。
#   AIOS_NVIDIA (kernel/nvidia/build.sh の nvidia.o) があれば、それを入れたカーネルで、RM の始めと終わりもたしかめる (GPU はなくてよい。装置は QEMU の edu)。
#   しくじった数を終了コードで
import os
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

import vncled

top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
out = os.path.join(top, "build", "x86-boot")
CODES = [os.environ.get("AIOS_EFI_CODE", ""), "/usr/share/edk2/x64/OVMF_CODE.4m.fd", "/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_CODE.fd",
         "/usr/share/qemu/edk2-x86_64-code.fd", "/opt/homebrew/share/qemu/edk2-x86_64-code.fd", "/usr/local/share/qemu/edk2-x86_64-code.fd"]
# 打つものと、出るはずの行。プロンプトと合わせて 80 字より短く (シェルはシリアルの 80 桁で折りかえすが、画面はもっと広い)
STEPS = [("echo hello from $0", "hello from /bin/sh"),
         ("for i in 1 3; do echo $((i*i)); done | while read l; do echo got $l; done", "got 9"),
         ("(exit 7); echo status $?", "status 7"),
         ("echo kept > /tmp/f; read x < /tmp/f; echo $x", "kept")]


NVIDIA = bool(os.environ.get("AIOS_NVIDIA"))
ARGS = "console=ttyS0 init=/bin/sh" + (" aios.nvidia=test" if NVIDIA else "") + " " + os.environ.get("AIOS_ARGS", "")


def build(sh, more=()):
    """sh を /bin/sh にした initramfs のカーネル。more は、足すファイル (ここの道, 中の道)"""
    root = os.path.join(out, "root")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "dev", "proc", "sys", "tmp"):
        os.makedirs(os.path.join(root, d))
    shutil.copy(sh, os.path.join(root, "bin", "sh"))
    os.chmod(os.path.join(root, "bin", "sh"), 0o755)
    mod = os.path.join(os.path.dirname(os.path.abspath(sh)), "modprobe")
    if os.path.exists(mod):
        shutil.copy(mod, os.path.join(root, "bin"))
        os.makedirs(os.path.join(root, "usr", "lib", "modules"))
        for m in ("usbhid", "simpledrm"):
            open(os.path.join(root, "usr", "lib", "modules", m + ".ko"), "w").write("aios-module %s\n" % m)
    for a, b in more:
        shutil.copy(a, os.path.join(root, b))
    env = dict(os.environ, AIOS_INITRD=root, CARGO_TARGET_DIR=os.path.join(out, "target"))
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=env, check=True)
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


def microcode(to):
    """にせの amd-ucode.img と intel-ucode.img: cpio の中の AuthenticAMD.bin に、family 0x17、0x19、0x1a のどの model と stepping の版も
    1 つずつ。GenuineIntel.bin に、当たる CPU のないものと、うしろの表で family 6 のどれにも当たるもの"""
    d = b"DMA\0" + struct.pack("<II", 0, 16) + bytes(16)
    for i in range(3 << 12):
        rev = (8, 10, 11)[i >> 12] << 24 | (i >> 8 & 15) << 20 | (i >> 4 & 15) << 12 | (i & 15) << 8 | 0xfe
        d += struct.pack("<II", 1, 64) + struct.pack("<II", 0x20261216, rev) + bytes(56)
    neg = lambda b: -sum(struct.unpack("<%dI" % (len(b) // 4), b)) & 0xffffffff

    def intel(rev, sigs):
        head = lambda cks: struct.pack("<9I12x", 1, rev, 0x12162026, 0, cks, 1, 0x80, 2000, 2048 + (20 + 12 * len(sigs) if sigs else 0))
        cks = neg(head(0) + b"\x5a" * 2000)
        # 表の 1 つずつの合計は、頭のものと入れかえても合うように
        t = b"".join(struct.pack("<3I", s, 0xff, 0x80 + cks - s - 0xff & 0xffffffff) for s in sigs)
        return head(cks) + b"\x5a" * 2000 + (struct.pack("<2I12x", len(sigs), neg(struct.pack("<I", len(sigs)) + t)) + t if sigs else b"")

    i = intel(0x7f000001, []) + intel(0x7e0000fe, [(m >> 4) << 16 | 6 << 8 | (m & 15) << 4 | s for m in range(256) for s in range(16)]) + intel(0x7f000002, [])
    f = b""
    for name, data in (("kernel", b""), ("kernel/x86/microcode/AuthenticAMD.bin", d), ("kernel/x86/microcode/GenuineIntel.bin", i), ("TRAILER!!!", b"")):
        n = name.encode() + b"\0"
        f += b"070701" + b"".join(b"%08x" % v for v in (0, 0o100644, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(n), 0)) + n
        f += bytes(-len(f) % 4) + data
        f += bytes(-len(f) % 4)
    open(to, "wb").write(bytes(512) + f)


def esp(elf):
    boot = os.path.join(top, "boot")
    subprocess.run(["cargo", "build", "--release", "--target", "x86_64-unknown-uefi"], cwd=boot, env=dict(os.environ, CARGO_TARGET_DIR=os.path.join(out, "target")), check=True)
    img, kernel, ucode, conf = (os.path.join(out, n) for n in ("esp.img", "Image", "ucode.img", "aios.conf"))
    image(elf, kernel)
    microcode(ucode)
    open(conf, "w").write("title aios\nlinux /Image\ninitrd /ucode.img\noptions %s\n" % ARGS)
    with open(img, "wb") as f:
        f.truncate(96 << 20)
    run = lambda *a: subprocess.run([a[0], "-i", img, *a[1:]], check=True)
    run("mformat", "-F", "::")
    run("mmd", "::/EFI", "::/EFI/BOOT", "::/loader", "::/loader/entries")
    run("mcopy", os.path.join(out, "target", "x86_64-unknown-uefi", "release", "aiboot.efi"), "::/EFI/BOOT/BOOTX64.EFI")
    run("mcopy", kernel, "::/Image")
    run("mcopy", ucode, "::/ucode.img")
    run("mcopy", conf, "::/loader/entries/aios.conf")
    return img


def font():
    """kernel/src/font.txt の字: 16 バイト -> 文字"""
    glyphs, at = {}, None
    for l in open(os.path.join(top, "kernel", "src", "font.txt")).read().split("\n"):
        if l.startswith("= "):
            ch, row = l[2:].rsplit(" ", 1)
            at = glyphs[ch] = [0] * 16
            row = int(row)
        elif at and row < 16:
            at[row] = sum(0x80 >> i for i, c in enumerate(l) if c == "#")
            row += 1
    return {bytes(v): k for k, v in glyphs.items()} | {bytes(16): " "}


def shot(mon):
    """QEMU の画面を撮る: 横、縦、RGB の並び"""
    ppm = os.path.join(out, "screen.ppm")
    if os.path.exists(ppm):
        os.remove(ppm)
    s = socket.socket(socket.AF_UNIX)
    s.connect(mon)
    s.sendall(("screendump %s\n" % ppm).encode())
    end = time.time() + 10
    while time.time() < end and not (os.path.exists(ppm) and os.path.getsize(ppm) > 20):
        time.sleep(0.1)
    time.sleep(0.5)
    s.close()
    d = open(ppm, "rb").read()
    _, w, h, _ = d.split(None, 4)[:4]
    w, h = int(w), int(h)
    return w, h, d[len(d) - w * h * 3:]


def screen(mon):
    """画面を字に読みもどす"""
    w, h, px = shot(mon)
    glyphs, lines = font(), []
    for y in range(0, h - 15, 16):
        l = ""
        for x in range(0, w - 7, 8):
            g = bytes(sum(0x80 >> k for k in range(8) if max(px[((y + r) * w + x + k) * 3:][:3]) > 100) for r in range(16))
            l += glyphs.get(g) or glyphs.get(bytes(b ^ 0xff for b in g), "\x00")
        lines.append(l.rstrip())
    return "\n".join(lines) + "\n"


def keyboard(mon, until, length):
    """QEMU の USB のキーボードで打つ: Shift、記号、Backspace、Ctrl (行を捨てる)、矢印 (1 つ前の行)、CapsLock (明かりも)"""
    seen = vncled.watch(mon + ".vnc")
    keys = [("e c h o spc shift-k b d shift-minus 1 2 shift-equal 3 x backspace ret", "Kbd_12+3"),
            ("e c h o spc n o ctrl-u e c h o spc shift-4 shift-9 shift-9 6 shift-8 7 shift-0 shift-0 ret", "42"),
            ("up up ret", "Kbd_12+3"),
            ("e c h o spc caps_lock o shift-n 1 caps_lock o f f ret", "On1off")]
    bad = 0
    for k, want in keys:
        at = length()
        for c in k.split():
            s = socket.socket(socket.AF_UNIX)
            s.connect(mon)
            s.sendall(("sendkey %s 20\n" % c).encode())
            time.sleep(0.1)
            s.close()
        ok = until(b"\n" + want.encode() + b"\n", 10, at)
        print("%s uefi: the USB keyboard types: %s" % ("ok" if ok else "FAIL", want))
        bad += not ok
    ok = seen == [0, 4, 0]
    print("%s uefi: the CapsLock light: %s" % ("ok" if ok else "FAIL", seen))
    return bad + (not ok)


def check(name, args):
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    smp = os.environ.get("AIOS_SMP", "4")
    cpu = os.environ.get("AIOS_CPU") or ("host" if accel == "kvm" else "max") + ((",-hypervisor" if accel == "kvm" else ",-hypervisor,family=25,model=33,stepping=2") if name == "uefi" else "")
    qemu = ["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", cpu, "-smp", smp, "-m", os.environ.get("AIOS_MEM", "2G"), "-nographic", "-no-reboot"]
    if name == "pvh" and not os.environ.get("AIOS_CPU"):
        # 乱数の命令のない CPU のふり (Sandy Bridge まで): もとは時計のゆらぎ
        qemu[qemu.index(cpu)] += ",-rdrand,-rdseed"
    if NVIDIA:
        args = args + ["-device", "edu"]
    mon = None
    if name == "uefi":
        mon = os.path.join(tempfile.mkdtemp(), "mon")
        args = args + ["-vga", "std", "-monitor", "unix:%s,server,nowait" % mon, "-vnc", "unix:" + mon + ".vnc", "-device", os.environ.get("AIOS_USB", "qemu-xhci"), "-device", "usb-kbd"]
    p = subprocess.Popen(qemu + args + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf = b""

    def until(want, secs, at):
        nonlocal buf
        # aish が出す、貼りつけの合図 (?2004) と、プロンプトと出力の印 (OSC 133) は、ないものとして
        seen = lambda: want in re.sub(rb"\x1b(\[\?2004[hl]|\]133;[^\a]*\a)", b"", buf[at:])
        end = time.time() + secs
        while time.time() < end:
            if seen():
                return True
            if select.select([p.stdout], [], [], 0.2)[0]:
                d = os.read(p.stdout.fileno(), 65536)
                if not d:
                    break
                buf += d.replace(b"\r", b"")
        return seen()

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
        if mon:
            text = screen(mon)
            miss = [w for w in ["smp: %s cpus" % smp, "init: /bin/sh"] + [w for _, w in STEPS] if "\n%s\n" % w not in text]
            ok = not miss and "\x00" not in text
            print("%s %s: the same text on the screen" % ("ok" if ok else "FAIL", name))
            if not ok:
                print("   no: %s\n%s" % (miss, text.replace("\x00", "~")))
            bad += not ok
            if os.path.exists(os.path.join(out, "root", "bin", "modprobe")):
                p.stdin.write(b"modprobe usbhid; echo loaded\r")
                p.stdin.flush()
                until(b"\nloaded\n", 10, 0)
                bad += keyboard(mon, until, lambda: len(buf))
        if name == "uefi":
            line = re.search(r"^microcode: .*$", buf.decode(errors="replace"), re.M)
            ok = bool(line) and re.search(r"0x[0-9a-f]+fe\b", line.group()) is not None
            print("%s %s: %s" % ("ok" if ok else "FAIL", name, line.group() if line else "no microcode line"))
            bad += not ok
        line = re.search(r"^rand: .*$", buf.decode(errors="replace"), re.M)
        ok = bool(line) and line.group().startswith("rand: ready (ChaCha20) from " + ("jitter" if "-rdrand" in " ".join(qemu) else ""))
        print("%s %s: %s" % ("ok" if ok else "FAIL", name, line.group() if line else "no rand line"))
        bad += not ok
        ok = b"Checked W+X mappings: passed" in buf
        print("%s %s: no kernel page is both writable and executable" % ("ok" if ok else "FAIL", name))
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
