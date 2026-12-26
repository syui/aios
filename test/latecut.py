#!/usr/bin/env python3
# 書いているとちゅうで電源が切れても、ext4 のファイルが約束どおりか (test/latecut.c に、その約束)。x86_64 のカーネルを QEMU で。
#   python3 test/latecut.py [N (既定 6)]
#     先に python3 test/x86-vm.py build (busybox)。latecut は build/zig の zig cc か、x86_64 の gcc で作る。
#     AIOS_KERNEL に ELF があればそれを (なければ作る)。AIOS_LATECUT_DISK に QEMU の -drive へ足すもの (既定 20 MB/s)
# 1 回ごとに: 空きをごみ (0xee) で埋めて放したディスクで latecut run を動かし、何秒かたったら QEMU を SIGKILL。写しを
# e2fsck -fy して、直したものがジャーナルの再生と orphan の片づけだけか。もとのほうは aios で起こしなおし (ジャーナルの再生も
# aios がする)、latecut check で中身をくらべ、きれいに止めてから e2fsck -fn。しくじった数を終了コードで
import glob
import importlib.util
import os
import random
import re
import select
import shutil
import subprocess
import sys
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("x86vm", os.path.join(here, "x86-vm.py"))
vm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(vm)
out = os.path.join(vm.top, "build", "latecut")
# ディスクの大きさ。おしまいの 1 MiB は ext4 の外で、fsync できたものの一覧を渡すところ
SIZE, LIST = 2 << 30, 1 << 20
INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
if [ -e /w/started ]; then
  /t/latecut check /w /dev/vda %d
else
  rm /junk; sync; mkdir -p /w; : > /w/started; sync
  (while :; do sleep 1; echo "fs $(cat /proc/ai/fs)"; done) &
  /t/latecut $(sed 's/.*late=//; s/ .*//' /proc/cmdline) /w
fi
sync; mount -o remount,ro / 2>/dev/null
echo "latecut: done"
poweroff -f
""" % (SIZE - LIST)
FINE = r"^$|^e2fsck |^Pass |could be narrower|Optimize|FILE SYSTEM WAS MODIFIED|non-contiguous|recovering journal|[Cc]learing orphaned inode|[Tt]runcating orphaned inode|^Clear\? yes|Inode \d+ extent tree.*(shorter|narrower)"


def build(name="latecut", junk=1700, mkfs=()):
    """test/NAME.c (あれば) と busybox の入った ext4 の像 (junk MiB のごみ /junk も。mkfs は mke2fs に足すひきすう)"""
    prog, src = os.path.join(out, name), os.path.join(here, name + ".c")
    zig = glob.glob(os.path.join(vm.top, "build", "zig", "*", "zig"))
    cc = [zig[0], "cc", "-target", "x86_64-linux-musl"] if zig else ["gcc"]
    if os.path.isfile(src):
        subprocess.run(cc + ["-O2", "-static", "-Wall", "-o", prog, src], check=True)
    r = os.path.join(out, "root")
    shutil.rmtree(r, ignore_errors=True)
    for d in ("bin", "dev", "etc", "proc", "sys", "t", "tmp"):
        os.makedirs(os.path.join(r, d))
    b = os.path.join(vm.out, "bin", "busybox")
    if not os.path.isfile(b):
        sys.exit("latecut: run `python3 test/x86-vm.py build` first")
    shutil.copy(b, os.path.join(r, "bin", "busybox"))
    for n in set(open(os.path.join(vm.out, "applets")).read().split()) - {"busybox"}:
        os.symlink("busybox", os.path.join(r, "bin", n))
    if os.path.isfile(src):
        shutil.copy(prog, os.path.join(r, "t"))
    with open(os.path.join(r, "init"), "w") as f:
        f.write(INIT)
    os.chmod(os.path.join(r, "init"), 0o755)
    with open(os.path.join(r, "junk"), "wb") as f:
        for _ in range(junk):
            f.write(b"\xee" * (1 << 20))
    img = os.path.join(out, "base.img")
    with open(img, "wb") as f:
        f.truncate(SIZE)
    subprocess.run([vm.tool("mke2fs"), "-q", "-F", "-t", "ext4", *mkfs, "-d", r, "-E", "root_owner=0:0", img, "%dk" % ((SIZE - LIST) >> 10)], check=True)
    shutil.rmtree(r)
    return img


def copy(a, b):
    subprocess.run(["cp", *(["-c"] if sys.platform == "darwin" else ["--reflink=auto", "--sparse=always"]), a, b], check=True)


def boot(kernel, img, extra, stop, limit, how="run", root="/dev/vda"):
    """起こして、stop(出力) が True か、終わりか、limit 秒まで。出力を答える"""
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    q = ["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "2G", "-nographic", "-no-reboot",
         "-kernel", kernel, "-append", "console=ttyS0 init=/init root=%s late=%s" % (root, how), *extra(img)]
    p = subprocess.Popen(q, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf, end = b"", time.time() + limit
    while time.time() < end and not stop(buf):
        if select.select([p.stdout], [], [], 0.2)[0]:
            d = os.read(p.stdout.fileno(), 65536)
            if not d:
                break
            buf += d
    p.kill()
    p.wait()
    return buf.replace(b"\r", b"").decode(errors="replace")


def fsck(img, how):
    t = subprocess.run([vm.tool("e2fsck"), how, img], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True).stdout
    return [x for x in t.split("\n") if not re.search(FINE, x) and not re.match(r"\S+: (\*+ )?.*\d+/\d+ (files|blocks)|\S+: \d+/\d+", x)]


def last_words(text):
    """落ちたのなら、そのわけから。でなければ、おしまいの 4 行"""
    a = text.strip().split("\n")
    at = next((i for i, x in enumerate(a) if "panic: panicked" in x), len(a) - 4)
    return " / ".join(a[max(at, 0):][:12])


def main():
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 6
    os.makedirs(out, exist_ok=True)
    kernel, base = vm.kernel(), build()
    slow = os.environ.get("AIOS_LATECUT_DISK", "throttling.bps-write=20000000,throttling.iops-write=400")
    img, look = (os.path.join(out, x) for x in ("vm.img", "look.img"))
    bad = 0
    for i in range(1, n + 1):
        copy(base, img)
        how = "run" if i % 2 else "race"
        wait, t0, at = random.uniform(4, 20) , [], []

        def stop(b):
            if not t0 and b"latecut: running" in b:
                t0.append(time.time())
            if b"a writer died" in b or b"panic" in b:
                return True
            if not t0 or time.time() - t0[0] < wait:
                return False
            # ここから先に、書いてしばらくしてからの fsync ができたら、すぐに切る (できたと言っただけで、まだ書いていないものを
            # 見つける)
            at.append(len(b))
            return time.time() - t0[0] > wait + 10 or bool(re.search(rb"SYNC f \d+ \d+\r?\n", b[at[0]:]))

        text = boot(kernel, img, lambda d: ["-drive", "if=none,id=d,format=raw,file=%s,%s" % (d, slow), "-device", "virtio-blk-pci,drive=d"], stop, 300, how)
        open(os.path.join(out, "run.log"), "w").write(text)
        why = []
        if not t0 or "a writer died" in text or "panic" in text:
            why.append("the writers stopped: " + last_words(text))
        # 行の途中で切れたものは使わない
        synced = re.findall(r"^SYNC \w \d+ \d+(?=\n)", text, re.M)
        data = ("\n".join(synced) + "\n").encode()
        with open(img, "r+b") as f:
            f.seek(SIZE - LIST)
            f.write(data[-(LIST - 4096):] + b"\0" * 4096)
        copy(img, look)
        why += ["e2fsck: " + x for x in fsck(look, "-fy")[:6]]
        text2 = boot(kernel, img, lambda d: ["-drive", "if=none,id=d,format=raw,file=" + d, "-device", "virtio-blk-pci,drive=d"], lambda b: b"latecut: done" in b and b"power off" in b or b"panic" in b, 300)
        open(os.path.join(out, "check.log"), "w").write(text2)
        why += re.findall(r"^FAIL .*", text2, re.M)[:6]
        m = re.search(r"^latecut: (\d+) synced, .*", text2, re.M)
        if not m or "latecut: done" not in text2:
            why.append("the check did not finish: " + last_words(text2))
        why += ["e2fsck after: " + x for x in fsck(img, "-fn")[:6]]
        late = re.findall(r'"data_rounds":(\d+),"yields":(\d+),"late_commits":(\d+),"late_blocks":(\d+)', text)
        print("%s %d: %s %.1f s, %s%s" % ("FAIL" if why else "ok", i, how, wait, m.group(0)[9:] if m else "?", ", rounds %s yields %s late commits %s blocks %s" % late[-1] if late else ""), flush=True)
        for w in why:
            print("  " + w, flush=True)
        if why:
            bad += 1
            for x in ("run.log", "check.log"):
                shutil.copy(os.path.join(out, x), os.path.join(out, "fail%d-%s" % (i, x)))
            copy(look, os.path.join(out, "fail%d.img" % i))
    print("latecut: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
