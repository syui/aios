#!/usr/bin/env python3
# でたらめなシステムコール (test/fuzz.c) で、カーネルが倒れないか、止まらないかを QEMU の中で見る。
#   使い方: python3 test/fuzz.py KERNEL [秒 (30)] [種 (今の時刻)] [同時の数 (8)] [--linux]
#     KERNEL は aios の ELF か Image (x86_64 と aarch64)。--linux なら Linux の bzImage か Image (くらべるとき)
#   同時の数を 0 にすると、どこを通ったかを見て育てる (Linux の KCOV と syzkaller の考え)。数えるカーネルを、こう建てる:
#     AIOS_COV=1 RUSTC_BOOTSTRAP=1 AIOS_INITRD=none cargo build --release --config 'target.TARGET.rustflags=["-Cpasses=sancov-module",
#       "-Cllvm-args=-sanitizer-coverage-level=3","-Cllvm-args=-sanitizer-coverage-inline-8bit-counters"]'   (kernel/ で。分かれ道ごとに 1 バイト)
#     --corpus=FILE   はじめに試す列。のこした列は build/fuzz/種/corpus に (いくつもの VM のものは、cat でつなげる)。
#                     同時の数が 0 でなければ、その列を数人でいっしょに (どのカーネルでも。AIOS_YIELD のものがよい)
#     --prog=FILE     FILE の列だけを何度も (どのカーネルでも)。倒れたときに動かしていた列は build/fuzz/種/prog に
#   種がちがえば、いくつもいっしょに動かせる (build/fuzz/種/)。AIOS_SMP (4)、AIOS_MEM (2G)、AIOS_QEMU_ARGS
# しくじったら、その種でまた動かす (いくつも同時に動くので、いつも同じにはならない)。ログは build/fuzz/種/log
import glob
import os
import re
import mmap
import shutil
import struct
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fragin


STEPS = 30
PROG = 16 + STEPS * 12  # test/fuzz.c の struct prog


# VM のメモリから、のこした列 (kind 1) と、いま動かしている列 (kind 2) を
def pick(ram, out):
    kept, last = set(), b""
    with open(ram, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
        i = m.find(b"aios-cov")
        while i >= 0:
            kind, n = int.from_bytes(m[i + 8:i + 12], "little"), int.from_bytes(m[i + 12:i + 16], "little")
            if i % 4096 == 0 and kind in (1, 2) and n <= 10:
                got = [m[i + 16 + k * PROG:i + 16 + (k + 1) * PROG] for k in range(n)]
                if kind == 1:
                    kept.update(got)
                else:
                    last = got[0]
            i = m.find(b"aios-cov", i + 8)
    if not os.environ.get("AIOS_FUZZ_RAM"):  # (あれば、VM のメモリのファイルをのこす)
        os.remove(ram)
    if kept:
        open(os.path.join(out, "corpus"), "wb").write(b"".join(sorted(kept)))
    if last:
        open(os.path.join(out, "prog"), "wb").write(last)
    return len(kept)


# loop でマウントする小さな像: ブロックが 1 KiB の ext4 と ext2、FAT16
def images(to):
    os.makedirs(to)
    for name, kind in (("e4", "ext4"), ("e2", "ext2")):
        subprocess.run([fragin.find_mke2fs(), "-q", "-F", "-t", kind, "-b", "1024", os.path.join(to, name), "4M"], check=True)
    b = bytearray(9000 * 512)  # 予約 1 セクタ、FAT 2 つ (36 セクタずつ)、ルート 32 セクタ、クラスタは 1 セクタ
    b[0:11] = b"\xeb\x3c\x90MSDOS5.0"
    b[11:36] = struct.pack("<HBHBHHBHHHII", 512, 1, 1, 2, 512, 9000, 0xf8, 36, 63, 255, 0, 0)
    b[36], b[38], b[43:62], b[510:512] = 0x80, 0x29, b"FUZZ       FAT16   ", b"\x55\xaa"
    b[512:516] = b[37 * 512:37 * 512 + 4] = b"\xf8\xff\xff\xff"
    open(os.path.join(to, "fat"), "wb").write(b)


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
    for x in sys.argv[1:]:
        m = re.fullmatch(r"--(corpus|prog)=(.*)", x)
        if m:
            shutil.copy(m.group(2), os.path.join(root, m.group(1)))
    images(os.path.join(root, "img"))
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
          "-no-reboot", "-netdev", "user,id=n,restrict=on", "-device", ("virtio-net-device" if arm else "virtio-net-pci") + ",netdev=n", "-device", "virtio-gpu-device" if arm else "virtio-gpu-pci", "-kernel", a[0], "-append", "console=%s init=/init panic=1 softlockup_panic=1 fuzz=%s,%s,%s %s" % (con, secs, seed, many, args)] + disk + os.environ.get("AIOS_QEMU_ARGS", "").split()
    ram = os.path.join(out, "ram")
    if many == "0":
        q += ["-object", "memory-backend-file,id=ram,share=on,mem-path=%s,size=%s" % (ram, os.environ.get("AIOS_MEM", "2G")), "-machine", "memory-backend=ram"]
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
        m = re.search(r"\d+ rounds, .*|accepted: .*|mem\b.*kB|left: .*|cov: .*|.*does not count where.*|\d+ runs of the program|seed \d+: .*|panic: .*|watchdog: .*|heap: no.*|borrowed: .*|backtrace: .*|NMI backtrace.*", l)
        if m:
            print("  " + m.group()[:400])
    if "\nfuzz: " not in text:
        print("\n".join(l[:200] for l in text.split("\n")[-6:]))
    shutil.rmtree(root)
    if many == "0":
        print("  %d programs kept in %s" % (pick(ram, out), out))
    print("%s fuzz: %s s from seed %s" % ("ok" if ok else "FAIL", secs, seed))
    return not ok


if __name__ == "__main__":
    sys.exit(main())
