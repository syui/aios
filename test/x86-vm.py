#!/usr/bin/env python3
# x86_64 のカーネルを QEMU で起こし、カーネルの C のテスト (test/vm-ctests.sh) と sysdiff (test/sysdiff-ci.sh) を動かす。
# x86_64 のパッケージはまだないので、ルートは busybox と、sudo や fetch のかわりの小さなもので作る:
#   作る (x86_64 の Linux で): python3 test/x86-vm.py build [BUSYBOX]     build/x86-vm/ に、静的なテスト、sudo、busybox
#                              (ほかの機械で動かすなら、build/x86-vm/bin と build/x86-vm/applets を写す)
#   動かす (どこでも):         python3 test/x86-vm.py run [ctests] [sysdiff] [NAME...]   NAME をあげれば、その C のテストだけ
#   カーネルは動かすたびにビルドする (AIOS_KERNEL に ELF があればそれを)。/dev/kvm が使えれば KVM で (AIOS_ACCEL で決められる)
#   AIOS_NVIDIA (kernel/nvidia/build.sh の nvidia.o) があれば、それを入れたカーネルで、aios.nvidia=test もいっしょに走らせる (装置は QEMU の edu)。
#   AIOS_SMP (4)、AIOS_MEM (4G)、AIOS_CPU、AIOS_QEMU_ARGS、AIOS_ARGS (コマンドラインに足す。pti=on なら、どの CPU でも KPTI で)。AIOS_DISK_BUS=usb なら root を USB のストレージに。mke2fs と debugfs (e2fsprogs) が要る。しくじった数を終了コードで
#   いちどに 2 つ動かすなら、AIOS_WORK に別の置き場を (root.img と serial.log。同じ置き場の 2 つめは断る)
import fcntl
import os
import platform
import re
import select
import shutil
import subprocess
import sys
import time

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "x86-vm")
work = os.path.abspath(os.environ.get("AIOS_WORK", out))
# 動かさないもの。はじめの組は aarch64 の命令やレジスタを使うか、作るのに要るものがないもの、次の組は aarch64 の形が前提で
# x86_64 の Linux でもしくじるもの、終わりの組は aios の x86_64 にまだないもの (doc/todo.json の x86) と、この root にない
# もの (aios の timesyncd と init) がいるもの
SKIP = {
    "apparmor", "cpuid", "cpuvuln", "deleg", "fasync", "perf3", "ptrace4", "rdpmc", "signalfd", "landlock-eexist",
    "pagecache", "procfiles", "ptrace3", "sigtramp", "seccomp", "vmsplice", "perf2",
    "procknobs",
    "timesyncd", "initctl",
}
# KVM でなければ動かさないもの: 100 ms に 100 回をこえるシグナルは、QEMU の TCG では Linux でも 60 回ほど
SLOW = {"hrtimers"}
SUDO = """#define _GNU_SOURCE
#include <grp.h>
#include <string.h>
#include <unistd.h>
int main(int c, char **v) {
  int i = c > 1 && !strcmp(v[1], "-n") ? 2 : 1;
  if (setgroups(0, 0) || setresgid(0, 0, 0) || setresuid(0, 0, 0)) return 1;
  execvp(v[i], v + i);
  return 127;
}
"""
INIT = """#!/bin/sh
export PATH=/bin HOME=/home/ai
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /dev/pts /dev/shm; mount -t devpts devpts /dev/pts
chown -R 1000:1000 /home/ai; chmod 1777 /tmp; chown -R 0:0 /bin /etc /t; chmod 4755 /bin/sudo
echo "x86-vm: up $(uname -rm), $(nproc) cpus, $(grep MemTotal /proc/meminfo | tr -s ' ')"
su ai -s /bin/sh -c 'export HOME=/home/ai; cd; sh /t/todo.sh'
sync
echo "x86-vm: done"
poweroff -f
"""
# test/ を http で見せる VM のかわりに、/t から (URL のおしまいの名前)
FETCH = """#!/bin/sh
f=/t/${1##*/}
[ "$2" = -o ] && exec cp "$f" "$3"
exec cat "$f"
"""


def tests():
    names = re.search(r'^TESTS="([^"]*)"', open(os.path.join(top, "test", "vm-ctests.sh")).read(), re.M).group(1).split()
    return [n for n in names if n not in SKIP]


def tool(name):
    for d in (None, "/usr/sbin:/sbin", "/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin"):
        p = shutil.which(name, path=d)
        if p:
            return p
    sys.exit("x86-vm: no %s (e2fsprogs)" % name)


def build(busybox):
    if platform.machine() != "x86_64" or platform.system() != "Linux":
        sys.exit("x86-vm: build runs on an x86_64 Linux")
    os.makedirs(out, exist_ok=True)
    names = tests()
    subprocess.run(["sh", os.path.join(top, "test", "vm-ctests.sh"), "build", "gcc", *names], check=True)
    subprocess.run(["sh", os.path.join(top, "test", "sysdiff-ci.sh"), "build", "gcc"], check=True)
    b = os.path.join(out, "bin")
    shutil.rmtree(b, ignore_errors=True)
    os.makedirs(b)
    for n in names + ["sysdiff"]:
        shutil.copy(os.path.join(top, "test", "bin", n), b)
    subprocess.run(["gcc", "-O2", "-static", "-xc", "-", "-o", os.path.join(b, "sudo")], input=SUDO.encode(), check=True)
    shutil.copy(busybox, os.path.join(b, "busybox"))
    open(os.path.join(out, "applets"), "w").write(subprocess.run([busybox, "--list"], check=True, stdout=subprocess.PIPE, text=True).stdout)
    print("x86-vm: %d tests in %s" % (len(names), os.path.relpath(b, top)))


def root(what, names):
    r = os.path.join(work, "root")
    b = os.path.join(out, "bin")
    if not os.path.isfile(os.path.join(b, "busybox")):
        sys.exit("x86-vm: no %s: run `python3 test/x86-vm.py build` on an x86_64 Linux first" % os.path.relpath(b, top))
    shutil.rmtree(r, ignore_errors=True)
    for d in ("bin", "dev", "etc", "home/ai", "proc", "root", "run", "sys", "t", "tmp", "var/tmp"):
        os.makedirs(os.path.join(r, d))

    def put(path, text, mode=0o755):
        p = os.path.join(r, path)
        open(p, "w").write(text)
        os.chmod(p, mode)

    for n in os.listdir(b):
        shutil.copy(os.path.join(b, n), os.path.join(r, "bin" if n in ("busybox", "sudo") else "t", n))
    for n in set(open(os.path.join(out, "applets")).read().split()) - {"busybox", "sudo", "fetch"}:
        os.symlink("busybox", os.path.join(r, "bin", n))
    for n in ("vm-ctests.sh", "sysdiff-ci.sh"):
        shutil.copy(os.path.join(top, "test", n), os.path.join(r, "t"))
    put("bin/fetch", FETCH)
    put("init", INIT)
    put("etc/passwd", "root:x:0:0:root:/root:/bin/sh\nai:x:1000:1000:ai:/home/ai:/bin/sh\nnobody:x:65534:65534:nobody:/:/bin/false\n", 0o644)
    put("etc/group", "root:x:0:\naudio:x:996:ai\ninput:x:994:ai\nrender:x:989:ai\nvideo:x:985:ai\nai:x:1000:\nnobody:x:65534:\n", 0o644)
    todo = ""
    if "ctests" in what:
        todo += "sh /t/vm-ctests.sh run %s\n" % " ".join(names)
    if "sysdiff" in what:
        todo += "sh /t/sysdiff-ci.sh run; cp -r /tmp/sysdiff /home/ai/sysdiff\n"
    put("t/todo.sh", todo)
    img = os.path.join(work, "root.img")
    with open(img, "wb") as f:
        f.truncate(2 << 30)
    subprocess.run([tool("mke2fs"), "-q", "-F", "-t", "ext4", "-d", r, "-E", "root_owner=0:0", img], check=True)
    return img


def kernel():
    if os.environ.get("AIOS_KERNEL"):
        return os.environ["AIOS_KERNEL"]
    env = dict(os.environ, AIOS_INITRD="none", CARGO_TARGET_DIR=os.path.join(out, "target"))
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=env, check=True)
    return os.path.join(out, "target", "x86_64-unknown-none", "release", "aios")


def run(args):
    what = {a for a in args if a in ("ctests", "sysdiff")}
    names = [a for a in args if a not in what]
    if names:
        what.add("ctests")
    what = what or {"ctests", "sysdiff"}
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    usb = os.environ.get("AIOS_DISK_BUS") == "usb"
    os.makedirs(work, exist_ok=True)
    lock = open(os.path.join(work, "lock"), "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        sys.exit("x86-vm: another one is running in %s (AIOS_WORK=DIR for a second one)" % work)
    img = root(what, names or [n for n in tests() if accel == "kvm" or n not in SLOW])
    qemu = ["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", os.environ.get("AIOS_CPU", "host" if accel == "kvm" else "max"), "-smp", os.environ.get("AIOS_SMP", "4"),
            "-m", os.environ.get("AIOS_MEM", "4G"), "-nographic", "-no-reboot", "-kernel", kernel(), "-append", "console=ttyS0 init=/init" + (" root=/dev/sda" if usb else "") + (" aios.nvidia=test" if os.environ.get("AIOS_NVIDIA") else "") + " " + os.environ.get("AIOS_ARGS", ""),
            "-drive", "if=none,id=d,format=raw,file=" + img, *(["-device", "qemu-xhci", "-device", "usb-storage,drive=d"] if usb else ["-device", "virtio-blk-pci,drive=d"]), "-netdev", "user,id=n", "-device", "virtio-net-pci,netdev=n"]
    if os.environ.get("AIOS_NVIDIA"):
        qemu += ["-device", "edu"]
    print("x86-vm: %s" % " ".join(qemu[3:11]), flush=True)
    p = subprocess.Popen(qemu + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf = b""
    shown = 0
    end = time.time() + int(os.environ.get("AIOS_TIMEOUT", "3600"))
    while time.time() < end:
        if select.select([p.stdout], [], [], 1)[0]:
            d = os.read(p.stdout.fileno(), 65536)
            if not d:
                break
            buf += d.replace(b"\r", b"")
            while b"\n" in buf[shown:]:
                n = buf.index(b"\n", shown)
                line = buf[shown:n].decode(errors="replace")
                shown = n + 1
                if re.match(r"(ok|FAIL) [\w-]+|x86-vm:|ctests:|sysdiff-ci:|smp:|panic|borrowed: |  ", line):
                    print(line, flush=True)
            if b"\nx86-vm: done\n" in buf:
                break
    p.kill()
    p.wait()
    log = os.path.join(work, "serial.log")
    open(log, "wb").write(buf)
    text = buf.decode(errors="replace")
    # borrowed: は、借りたままユーザーのメモリを写した道 (AIOS_YIELD=1 で作ったカーネルが言う)
    bad = len(re.findall(r"^borrowed: ", text, re.M))
    if "\nx86-vm: done\n" not in text:
        print("\n".join(text.split("\n")[-40:]))
        print("FAIL x86-vm: it did not come to the end")
        bad += 1
    if "ctests" in what:
        m = re.search(r"^ctests: (\d+) failed", text, re.M)
        bad += int(m.group(1)) if m else 1
    if "sysdiff" in what:
        to = os.path.join(work, "sysdiff")
        shutil.rmtree(to, ignore_errors=True)
        subprocess.run([tool("debugfs"), "-R", "rdump /home/ai/sysdiff %s" % work, img], stderr=subprocess.DEVNULL, check=True)
        bad += subprocess.run(["sh", os.path.join(top, "test", "sysdiff-ci.sh"), "compare", to]).returncode != 0
    print("x86-vm: %d failed (the serial log is %s)" % (bad, os.path.relpath(log)))
    return min(bad, 125)


def main():
    a = sys.argv[1:]
    if a[:1] == ["build"]:
        return build(a[1] if len(a) > 1 else "/usr/bin/busybox")
    if a[:1] == ["run"]:
        return run(a[1:])
    print("usage: python3 test/x86-vm.py build [BUSYBOX] | run [ctests] [sysdiff] [NAME...]", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
