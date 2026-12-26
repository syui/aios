#!/usr/bin/env python3
# どこで電源が切れても ext4 がこわれないか: ディスクへの書きこみを QEMU に 1 つずつ記録させ (blklogwrites)、あとで切れめごとに
# 像を作りなおして e2fsck で見る (運よくわるい瞬間に切れるのを待たない)。x86_64 のカーネルを QEMU で。
#   python3 test/everycut.py [CUTS (形ごとに。既定 1000)] [形...]
#     先に python3 test/x86-vm.py build (busybox)。AIOS_KERNEL に ELF があればそれを (なければ作る)
# 形は ext4 の作り方: csum (ふつう。輪が何度も回るように、ジャーナルは 4 MiB)、plain (metadata_csum なし: ジャーナルにも
# チェックサムがない)、small (1 KiB のブロックに 1 MiB のジャーナル、
# チェックサムなし: 輪が重なるのを、チェックサムがかくさない)。形ごとに:
#   order  書いた順に、切れめまで
#   lost   切れめの前の FLUSH からあとの書きこみは、どれが残ってどれが消えたか分からない (ディスクのキャッシュ): でたらめに半分
#   end    reboot(2) で止めたあとは、回復の印がなく、直すところもない
#   aios   切れめのいくつかを、e2fsck でなく aios が起こして片づける (ジャーナルの再生)。remount,ro のあとに切って e2fsck -fn
# e2fsck -fy が直してよいのは、ジャーナルの再生と orphan の片づけだけ。しくじった数を終了コードで
# 根に枝が 2 つある 3 段の木の、切りつめのとちゅうで切れたものは、e2fsck 1.47 が片づけをまちがえる (Linux の書いた木でも
# "Already cleared indirect block"): それは aios が起こして片づけたあとを見る
import collections
import glob
import importlib.util
import os
import random
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from concurrent.futures import ProcessPoolExecutor

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
vm = lc.vm
out = os.path.join(vm.top, "build", "everycut")
SIZE = 64 << 20
SHAPES = {
    "csum": ["-b", "4096", "-J", "size=4"],
    "plain": ["-b", "4096", "-J", "size=4", "-O", "^metadata_csum"],
    "small": ["-b", "1024", "-J", "size=1", "-O", "^metadata_csum"],
}
ODD = "Already cleared indirect block"
MAGIC, FLUSH, FUA, DISCARD = 0x6A736677736872, 1, 2, 4
INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t tmpfs tmpfs /tmp
[ -d /w ] && again=1
[ -d /w ] || { mkdir -p /w; /t/everycut /w 4 150; }
ls -lR /w /etc /bin > /dev/null; cat $(find /w -type f) > /dev/null
[ -z "$again" ] || { sync; mount -o remount,ro / && echo "everycut: read-only"; }
echo "everycut: done"
poweroff -f
"""


def build(shape):
    prog = os.path.join(out, "everycut")
    zig = glob.glob(os.path.join(vm.top, "build", "zig", "*", "zig"))
    cc = [zig[0], "cc", "-target", "x86_64-linux-musl"] if zig else ["gcc"]
    subprocess.run(cc + ["-O2", "-static", "-Wall", "-o", prog, os.path.join(here, "everycut.c")], check=True)
    r = os.path.join(out, "root")
    shutil.rmtree(r, ignore_errors=True)
    for d in ("bin", "dev", "etc", "proc", "sys", "t", "tmp"):
        os.makedirs(os.path.join(r, d))
    b = os.path.join(vm.out, "bin", "busybox")
    if not os.path.isfile(b):
        sys.exit("everycut: run `python3 test/x86-vm.py build` first")
    shutil.copy(b, os.path.join(r, "bin", "busybox"))
    for n in set(open(os.path.join(vm.out, "applets")).read().split()) - {"busybox"}:
        os.symlink("busybox", os.path.join(r, "bin", n))
    shutil.copy(prog, os.path.join(r, "t"))
    with open(os.path.join(r, "init"), "w") as f:
        f.write(INIT)
    os.chmod(os.path.join(r, "init"), 0o755)
    img = os.path.join(out, "base.img")
    with open(img, "wb") as f:
        f.truncate(SIZE)
    subprocess.run([vm.tool("mke2fs"), "-q", "-F", "-t", "ext4", *SHAPES[shape], "-d", r, "-E", "root_owner=0:0", img], check=True)
    shutil.rmtree(r)
    return img


def entries(log):
    """記録の (書く場所, 長さ, 旗, 記録の中の中身の場所)。dm-log-writes と同じ形"""
    with open(log, "rb") as f:
        magic, _, _, sec = struct.unpack("<QQQI", f.read(28))
        assert magic == MAGIC, "not a write log"
        at, end, got = sec, os.fstat(f.fileno()).st_size, []
        while at + 32 <= end:
            f.seek(at)
            s, n, flags, _ = struct.unpack("<QQQQ", f.read(32))
            if not (n or flags):
                break
            at += sec
            got.append((s * sec, n * sec, flags, at))
            if not flags & DISCARD:
                at += n * sec
    return got


def image(cut, at):
    """書いた順に cut までの像を at に"""
    lc.copy(os.path.join(out, "base.img"), at)
    with open(at, "r+b") as f, open(os.path.join(out, "log"), "rb") as lf:
        for s, n, flags, where in entries(lf.name)[:cut]:
            if n:
                f.seek(s)
                lf.seek(where)
                f.write(b"\0" * n if flags & DISCARD else lf.read(n))


def clean(img):
    """きれいに止めた像か。答えはおかしなところ"""
    h = subprocess.run([vm.tool("dumpe2fs"), "-h", img], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout
    return lc.fsck(img, "-fn")[:6] + (["needs_recovery is still there"] if "needs_recovery" in h else []) + ([] if re.search(r"^Journal start: +0$", h, re.M) else ["the journal is not empty"])


def recover(job):
    """切れめ cut の像 (img がなければ、書いた順のもの) を aios で起こして、読むだけにして、切る"""
    cut, img = job
    if not img:
        img = os.path.join(out, "aios-%d.img" % cut)
        image(cut, img)
    text = lc.boot(os.environ["EVERYCUT_KERNEL"], img, lambda d: ["-drive", "if=none,id=d,format=raw,file=" + d, "-device", "virtio-blk-pci,drive=d"], lambda b: b"everycut: done" in b or b"panic" in b, 120)
    why = clean(img) if "everycut: read-only" in text else ["the boot: " + " / ".join(text.strip().split("\n")[-4:])]
    os.unlink(img)
    m = re.findall(r"journal replayed \d+ blocks|finished \d+ truncate", text)
    return cut, why, ", ".join(m) or "nothing to replay"


def check(job):
    """how の切れめ cuts (増える順) を 1 つずつ。答えは (切れめ, e2fsck の言ったこと, 像) の、しくじったもの (像は ODD のものだけ)"""
    how, cuts, seed = job
    bad, rnd = [], random.Random(seed)
    log = os.path.join(out, "log")
    ent = entries(log)
    with tempfile.TemporaryDirectory(dir=out) as d, open(log, "rb") as lf:
        img, look = os.path.join(d, "img"), os.path.join(d, "look")
        lc.copy(os.path.join(out, "base.img"), img)

        def put(f, e):
            f.seek(e[0])
            if e[2] & DISCARD:
                f.write(b"\0" * e[1])
            else:
                lf.seek(e[3])
                f.write(lf.read(e[1]))

        done, held = 0, []      # held: 前の FLUSH からあとのもの (lost では、まだ像に書いていない)
        for cut in cuts:
            with open(img, "r+b") as f:
                for e in ent[done:cut]:
                    if how == "lost":
                        if e[2] & FLUSH:
                            for x in held:
                                put(f, x)
                            held = []
                        if e[1] and not e[2] & FUA:
                            held.append(e)
                            continue
                    if e[1]:
                        put(f, e)
            done = cut
            lc.copy(img, look)
            kept = [x for x in held if rnd.random() < 0.5]
            if kept:
                with open(look, "r+b") as f:
                    for x in kept:
                        put(f, x)
            why = lc.fsck(look, "-fy")
            if any(ODD in x for x in why):
                keep = os.path.join(out, "odd-%s-%d.img" % (how, cut))
                lc.copy(img, keep)
                if kept:
                    with open(keep, "r+b") as f:
                        for x in kept:
                            put(f, x)
                bad.append((cut, why[:6], keep))
            elif why:
                bad.append((cut, why[:6], None))
                if len(bad) == 1:
                    shutil.copy(look, os.path.join(out, "fail-%s-%d.img" % (how, cut)))
    return bad


def main():
    want = int(sys.argv[1]) if len(sys.argv) > 1 else 1000
    os.makedirs(out, exist_ok=True)
    for f in glob.glob(os.path.join(out, "fail-*")) + glob.glob(os.path.join(out, "odd-*")):
        os.unlink(f)
    os.environ["EVERYCUT_KERNEL"] = kernel = vm.kernel()
    failed = 0
    for shape in sys.argv[2:] or SHAPES:
        failed += one(shape, kernel, want)
    print("everycut: %d failed" % failed)
    return min(failed, 125)


def one(shape, kernel, want):
    base = build(shape)
    img, log = os.path.join(out, "vm.img"), os.path.join(out, "log")
    lc.copy(base, img)
    open(log, "wb").close()
    drive = "if=none,id=d,driver=blklogwrites,file.driver=file,file.filename=%s,log.driver=file,log.filename=%s,log-sector-size=512,throttling.iops-write=%s" % (
        img, log, os.environ.get("AIOS_EVERYCUT_IOPS", "300"))
    text = lc.boot(kernel, img, lambda _: ["-drive", drive, "-device", "virtio-blk-pci,drive=d"], lambda b: b"power off" in b or b"panic" in b, 240)
    with open(os.path.join(out, "run.log"), "w") as f:
        f.write(text)
    if "everycut: ran, 0 failed" not in text or "everycut: done" not in text:
        print("FAIL the run: " + " / ".join(text.strip().split("\n")[-6:]))
        return 1
    n = len(entries(log))
    flushes = sum(1 for e in entries(log) if e[2] & FLUSH)
    cuts = sorted(random.Random(1).sample(range(1, n + 1), min(want, n)))
    jobs = min(8, os.cpu_count() or 1)
    size = -(-len(cuts) // jobs)
    failed, odd = 0, []
    print("== %s: %d writes, %d flushes, %d cuts" % (shape, n, flushes, len(cuts)), flush=True)
    with ProcessPoolExecutor(jobs) as pool:
        for how in ("order", "lost"):
            bad = sum(pool.map(check, [(how, cuts[i:i + size], i) for i in range(0, len(cuts), size)]), [])
            odd += [(cut, img) for cut, _, img in bad if img]
            bad = [(cut, why) for cut, why, img in bad if not img]
            says = collections.Counter(w for _, why in bad for w in {re.sub(r"\d+", "N", x) for x in why})
            print("%s %s: %d of %d cuts" % ("FAIL" if bad else "ok", how, len(bad), len(cuts)), flush=True)
            for w, c in says.most_common(6):
                print("  %d x %s" % (c, w))
            for cut, why in bad[:2]:
                print("  cut %d: %s" % (cut, " / ".join(why)))
            failed += len(bad)
    image(n, img)
    why = clean(img)
    print("%s end%s" % ("FAIL" if why else "ok", "".join("\n  " + w for w in why)))
    failed += bool(why)
    with ProcessPoolExecutor(2) as pool:
        some = [(cut, None) for cut in random.Random(2).sample(cuts[len(cuts) // 4:], min(4, len(cuts) // 2))]
        for cut, why, how in pool.map(recover, some + odd):
            print("%s aios from cut %d: %s%s" % ("FAIL" if why else "ok", cut, how, "".join("\n  " + w for w in why)), flush=True)
            failed += bool(why)
    return failed


if __name__ == "__main__":
    sys.exit(main())
