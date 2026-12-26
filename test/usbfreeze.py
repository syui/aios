#!/usr/bin/env python3
# 遅くて、ときどき何秒も黙る USB のディスクが root で、メモリも少ないとき、機械がまるごと固まらないか (test/usbfreeze.c)。ディスクは
# 本物の USB メモリくらいの速さの NBD のサーバー (test/deadusb.py の)
#   silent  要求のいくつかに 6 秒答えない: ディスクにさわらない人は待たされず、カーネルは大きなロックを持ったままディスクを待たない
#   swap    そのディスクの上のスワップのファイルを、メモリが足りないところで使う: 中身は入れかわらず、だれも落ちず、待たされない
#   python3 test/usbfreeze.py KERNEL [silent] [swap]       KERNEL は Image (aarch64) か ELF (x86_64)。名前がなければ両方 (1 台ずつ: 箱の CPU が足りないと、
#     大きなロックを持ったまま VM の CPU が止められて、カーネルのせいでなく待つ)
#     AIOS_SECS (60)。AIOS_SEED で、答えないところが変わる。AIOS_SHOW=1 で、カーネルの言ったことも
# おわったら、ext4 も e2fsck で見る。しくじった数を終了コードで
import os
import random
import re
import shutil
import subprocess
import sys
import time

sys.dont_write_bytecode = True
import deadusb as d

STALL = 6
HELD = {"silent": 5, "swap": 100}
FINE = r"^$|^e2fsck |^Pass |could be narrower|Optimize|FILE SYSTEM WAS MODIFIED|non-contiguous|recovering journal|[Cc]learing orphaned inode|[Tt]runcating orphaned inode"


def one(kernel, arm, name):
    img, sock = os.path.join(d.out, name + ".img"), "/tmp/usbfreeze-%d-%s" % (os.getpid(), name)
    tree = os.path.join(d.out, "tree-" + name)
    shutil.copytree(d.tree(arm), tree)
    big = {"W": 96, **({"swapfile": 160} if name == "swap" else {})}
    for n, mb in big.items():  # 穴のないように (穴のあるスワップのファイルは使えない)
        with open(os.path.join(tree, n), "wb") as f:
            for _ in range(mb):
                f.write(os.urandom(1 << 20))
        os.chmod(os.path.join(tree, n), 0o600)
    if name == "swap":
        subprocess.run(["mkswap", os.path.join(tree, "swapfile")], check=True, env=d.ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-b", "4096", "-E", "root_owner=0:0", "-d", tree, img, "768M"], check=True, env=d.ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    shutil.rmtree(tree)
    r, silent = random.Random(int(os.environ.get("AIOS_SEED", "1"))), []

    def rule(disk, typ, mb, nth):
        time.sleep(0.0003 + (0.2 if typ == d.WRITE else 0.01) * r.random() ** 8)  # たいていは速く、ときどき遅い
        if name == "silent" and len(silent) < 4 and len(disk.log) > 500 * (len(silent) + 1):
            silent.append(typ)
            return "stall"

    d.Disk(sock, img, rule, STALL)
    secs = int(os.environ.get("AIOS_SECS", "60"))
    m = d.Machine(kernel, name, "xhci", [*d.usb(sock, "xhci"), "-smp", "4", "-m", "256M"], " secs=%d%s" % (secs, " swap=1" if name == "swap" else ""), True)
    text = m.wait(secs * 3 + 120)
    os.unlink(sock)
    bad = re.findall(r"usbfreeze: WRONG.*|.*(?:panicked|BUG:|soft lockup|EXT4-fs error|segfault).*", text)[:6]
    wait, held = re.search(r"the longest wait (\d+) ms", text), re.search(r"眠らずに待った: (\d+) 回 .*長いのは ([\d.]+) ms", text)
    if not wait or not held or "usbfreeze: done" not in text:
        bad.append("did not finish: " + text[-600:])
    else:
        if int(wait.group(1)) > STALL * 500:
            bad.append("the others stood still for %s ms" % wait.group(1))
        if float(held.group(2)) > 1000:
            bad.append("the kernel waited for the disk with the big lock held: " + held.group(0))
        if int(held.group(1)) > HELD[name]:  # 黙ったのがそのうちの 1 つなら、機械がまるごと止まっていた
            bad.append("too many waits with the big lock held: " + held.group(1))
        if name == "silent" and len(silent) < 3:
            bad.append("only %d requests got no answer" % len(silent))
    c = subprocess.run(["e2fsck", "-fy", img], env=d.ENV, capture_output=True, text=True)
    bad += [l for l in c.stdout.split("\n") if not re.search(FINE, l) and not re.match(re.escape(img) + r": .*files", l)][:6]
    os.unlink(img)
    says = "waited %s ms, %s, %d without an answer" % (wait and wait.group(1), held and held.group(0), len(silent))
    print("%s %s: %s" % ("FAIL" if bad else "ok", name, says), *bad, *([text] if os.environ.get("AIOS_SHOW") else []), sep="\n    ", flush=True)
    return bool(bad)


def main():
    kernel, names = sys.argv[1], sys.argv[2:] or ["silent", "swap"]
    d.prog, d.out = "usbfreeze", os.path.join(d.top, "build", "usbfreeze-%d" % os.getpid())
    os.makedirs(d.out)
    try:
        head = open(kernel, "rb").read(64)
        arm = head[:4] != b"\x7fELF" or head[18] == 183
        d.tree(arm)
        bad = sum([one(kernel, arm, n) for n in names])
    finally:
        shutil.rmtree(d.out, ignore_errors=True)
    print("usbfreeze: %d failed" % bad)
    return bad


if __name__ == "__main__":
    sys.exit(main())
