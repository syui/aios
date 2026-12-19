#!/usr/bin/env python3
# ファームウェアの画面の DRM (kernel/src/drivers/gpu/simpledrm.rs) が、UEFI の QEMU (画面は VGA) で動くか:
#   python3 test/x86-simpledrm.py SH     SH は x86-boot.py と同じもの (となりに modprobe も)。zig (build/zig か ZIG) で
#                                        test/simpledrm.c を作る
# 見ること: 番号と力と断るもの (simpledrm.c の check)、/sys の場所、映した絵と DIRTYFB と PAGE_FLIP と消したものが、その
# とおり画面に出るか (画面を撮って)、プログラムが終わると字がもどるか、映しているあいだに落ちた (panic) ときに字が出るか
import glob
import importlib.util
import os
import re
import select
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("x86_boot", os.path.join(here, "x86-boot.py"))
xb = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(xb)
bad = 0


def ok(name, good, more=""):
    global bad
    print("%s %s%s" % ("ok" if good else "FAIL", name, "" if good else ": " + str(more)))
    bad += not good


class Vm:
    def __init__(self, code, esp):
        self.mon = os.path.join(tempfile.mkdtemp(), "mon")
        accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
        self.p = subprocess.Popen(["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", os.environ.get("AIOS_CPU", "max"), "-smp", "4", "-m", "1G", "-nographic", "-no-reboot", "-vga", "std",
                                   "-monitor", "unix:%s,server,nowait" % self.mon, "-drive", "if=pflash,format=raw,readonly=on,file=" + code, "-drive", "format=raw,snapshot=on,file=" + esp],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.buf = ""

    def until(self, want, secs, at=0):
        end = time.time() + secs
        while True:
            text = re.sub(r"\x1b(\[[?0-9;]*[a-zA-Z]|\]133;[^\a]*\a)", "", self.buf[at:])
            m = re.search(want, text, re.M)
            if m or time.time() > end:
                return m, text
            if select.select([self.p.stdout], [], [], 0.2)[0]:
                d = os.read(self.p.stdout.fileno(), 65536)
                if not d:
                    end = 0
                self.buf += d.decode(errors="replace").replace("\r", "")

    def type(self, line, want, secs=20):
        at = len(self.buf)
        self.p.stdin.write(line.encode() + b"\r")
        self.p.stdin.flush()
        return self.until(want, secs, at)


def colors(mon, points):
    """画面の (横, 縦) の割合のところの色"""
    w, h, px = xb.shot(mon)
    at = lambda x, y: px[(y * w + x) * 3:][:3].hex()
    return (w, h), [at(int(x) if x > 1 else min(int(x * w), w - 1), int(y) if y > 1 else min(int(y * h), h - 1)) for x, y in points]


def main():
    if len(sys.argv) < 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-simpledrm.py SH", file=sys.stderr)
        return 2
    code = next((c for c in xb.CODES if c and os.path.isfile(c)), None)
    zig = os.environ.get("ZIG") or next(iter(glob.glob(os.path.join(xb.top, "build", "zig", "*", "zig"))), None)
    if not code or not zig:
        print("x86-simpledrm: no UEFI firmware for x86_64 (AIOS_EFI_CODE), or no zig (ZIG)", file=sys.stderr)
        return 2
    os.makedirs(xb.out, exist_ok=True)
    prog = os.path.join(xb.out, "simpledrm")
    subprocess.run([zig, "cc", "-target", "x86_64-linux-musl", "-O2", "-static", "-s", "-o", prog, os.path.join(here, "simpledrm.c")], check=True)
    vm = Vm(code, xb.esp(xb.build(sys.argv[1], [(prog, "bin/simpledrm")])))
    try:
        if not vm.until(r"^init: /bin/sh$", 90)[0]:
            print("FAIL no shell\n" + vm.buf[-2000:])
            return 1
        m, t = vm.type("modprobe simpledrm; echo load $?", r"^load 0\n")
        ok("modprobe simpledrm", m, t[-300:])
        m, t = vm.type("simpledrm check", r"^simpledrm: \d+ failed\n", 60)
        for l in t.split("\n"):
            if l.startswith(("ok ", "FAIL ", "mode ")):
                ok(l.split(" ", 1)[1], not l.startswith("FAIL"))
        ok("simpledrm check", m and "simpledrm: 0 failed" in m.group(), t[-300:])
        text = xb.screen(vm.mon)
        ok("the console keeps the screen", "\nsimpledrm: 0 failed\n" in text, text[-600:])
        # 80 字より短く (シェルはシリアルの 80 桁で折りかえす)
        sys_ = [("(cd -P /sys/class/drm/card0/device; pwd -P)", r"^/sys/devices/pci0000:00/0000:00:01.0/simple-framebuffer.0\n"), ("read u < /sys/class/drm/card0/device/uevent; echo $u", r"^DRIVER=simple-framebuffer\n"),
                ("(cd -P /sys/class/drm/card0/device/driver; pwd -P)", r"^/sys/bus/platform/drivers/simple-framebuffer\n"), ("(cd -P /sys/bus/platform/devices/simple*; pwd -P)", r"^/sys/devices/pci0000:00/0000:00:01.0/simple-framebuffer.0\n")]
        for cmd, want in sys_:
            m, t = vm.type(cmd, want)
            ok(cmd, m, t[-300:])
        m, t = vm.type("simpledrm show", r"^shown .*(?=\n)", 60)
        quarters = [(0, 0), (.49, .49), (.51, 0), (1, .49), (0, .51), (.49, 1), (.51, .51), (1, 1)]
        size, c = colors(vm.mon, quarters)
        ok("the picture is on the screen (%dx%d)" % size, m and m.group() == "shown 0" and c == ["ff0000"] * 2 + ["00ff00"] * 2 + ["0000ff"] * 2 + ["ffffff"] * 2, c)
        m, t = vm.type("", r"^dirty .*(?=\n)", 60)
        _, c = colors(vm.mon, [(100, 50), (299, 149), (99, 50), (100, 49), (300, 149), (299, 150)] + quarters)
        ok("only the dirty rectangle changes", m and m.group() == "dirty 0" and c == ["ff00ff"] * 2 + ["ff0000"] * 4 + ["ff0000"] * 2 + ["00ff00"] * 2 + ["0000ff"] * 2 + ["ffffff"] * 2, c)
        m, t = vm.type("", r"^flipped .*(?=\n)")
        _, c = colors(vm.mon, [(5, 7), (200, 100), (257, 258)])
        ok("page flip", m and m.group() == "flipped 0 1 32" and c == ["050740", "c86440", "010240"], (t, c))
        m, t = vm.type("", r"^blank .*(?=\n)")
        _, c = colors(vm.mon, quarters)
        ok("removing the framebuffer blanks the screen", m and m.group() == "blank 0" and set(c) == {"000000"}, c)
        m, t = vm.type("", r"^simpledrm: 0 failed\n")
        time.sleep(1)
        text = xb.screen(vm.mon)
        ok("the console comes back", m and all("\n%s\n" % l in text for l in ("shown 0", "dirty 0", "flipped 0 1 32", "blank 0", "simpledrm: 0 failed")) and "\0" not in text, (bool(m), [l for l in text.replace("\0", "~").split("\n") if "~" in l], text[-800:]))
        m, t = vm.type("simpledrm show < /dev/zero > /tmp/o &", r"^\[1\]")
        time.sleep(6)
        _, c = colors(vm.mon, quarters)
        ok("the picture again, under a shell", c[::2] == ["ff0000", "00ff00", "0000ff", "ffffff"], c)
        vm.type("echo panic screen-test > /proc/ai/ctl", r"^.*screen-test\n", 30)
        time.sleep(3)
        text = xb.screen(vm.mon)
        ok("a panic shows its words over the picture", re.search(r"^panic: panicked .*\n.*screen-test$", text, re.M) and "\0" not in text, text[-800:].replace("\0", "~"))
    finally:
        vm.p.kill()
        vm.p.wait()
        open(os.path.join(xb.out, "simpledrm.log"), "w").write(vm.buf)
    print("x86-simpledrm: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
