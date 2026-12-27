#!/usr/bin/env python3
# おそいディスクに、たくさんの人が書きつづけても、ほかの人は止まらず、機械も落ちないか (test/slowdisk.c)。x86_64 のカーネルを
# QEMU で、書きこみをしぼったディスクに。
#   python3 test/slowdisk.py [SECS (既定 50)] [人 (既定 128)] [mke2fs に足すひきすう...]     先に python3 test/x86-vm.py build (busybox)
#     そのあと、大きなファイルを書きつづける 4 人 (wide) で、SECS の半分
#     ジャーナルのないディスク: python3 test/slowdisk.py 25 128 -O ^has_journal
#   python3 test/slowdisk.py map [SECS (既定 25)]     大きなファイルの写し (MAP_SHARED) に書きつづける人がいるあいだ、ほかの人が小さなファイルを
#     作って名前を変えられるか。RAM は 1 GiB
#   python3 test/slowdisk.py msync [SECS (既定 25)]   それを 4 MiB ごとに msync する人がいるあいだ
#   python3 test/slowdisk.py again [SECS (既定 25)] [人 (既定 1)]   10 MiB のファイルを書きなおしては閉じる人がいるあいだの、ほかの人の
#     小さな fsync。ディスクは 50 MB/s
#     AIOS_KERNEL に ELF があればそれを。AIOS_SLOWDISK に QEMU の -drive へ足すもの (既定 10 MB/s (map は 3 MB/s)、1 秒に 150 回。again は 50 MB/s、1000 回)。
#     しくじった数を終了コードで
# 前は、書く人が書き出しを待つのを 1 秒であきらめ、3 倍までたまると大きなロックを持ったまま自分でぜんぶ書いた: 26 秒で
# 「CPU が 20 秒止まった」と見張り (lastwords.rs) が機械を落とした。ジャーナルのないディスクでは、書き出しのスレッドも持ったまま書いた
# (ほかの人が 15 秒待った)。msync は、書き出しがぜんぶ終わるまで大きなロックを持ったままだった。写しに書く人だけは待たせなかったので、書いたものが RAM の分だけたまり、ファイルを作る人が 17 秒待った
import importlib.util
import os
import re
import sys

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", "slowdisk")
mapped = sys.argv.pop(1) if sys.argv[1:2] in (["map"], ["msync"]) else ""
again = not mapped and sys.argv[1:2] == ["again"] and sys.argv.pop(1)
secs, who = (int(sys.argv[i]) if len(sys.argv) > i else n for i, n in ((1, 25 if mapped or again else 50), (2, 1 if again else 128)))
# (エミュレーションでは、人の数だけ CPU の番を待つのが長い)
kvm = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg") == "kvm"
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /w
%s
echo "slowdisk: end"
poweroff -f
""" % ("cat /junk > /dev/null\n/t/slowdisk /w %d 1 %d %s /junk" % (secs, 500 if mapped == "msync" else 1000 if kvm else 2000, mapped) if mapped else
       # (はじめの fsync は、書きなおす人がその前にためたものを待つ。Linux は 4 人で 5.1 秒)
       "/t/slowdisk /w %d %d 2500 again" % (secs, who) if again else
       "/t/slowdisk /w %d %d %d\nrm -r /w/*\n/t/slowdisk /w %d 4 %d wide" % (secs, who, 1000 if kvm else 5000, secs // 2, 1000 if kvm else 2000))


def main():
    os.makedirs(lc.out, exist_ok=True)
    kernel, img = lc.vm.kernel(), lc.build("slowdisk", junk=400 if mapped else 0, mkfs=sys.argv[3:])
    slow = os.environ.get("AIOS_SLOWDISK", "throttling.bps-write=%d,throttling.iops-write=%d" % ((50000000, 1000) if again else (3000000 if mapped else 10000000, 150)))
    # cache=unsafe: ディスクの速さは throttling だけで決める (ゲストの flush のたびに、動かしている機械のディスクを待たないように)
    drive = lambda d: ["-drive", "if=none,id=d,format=raw,cache=unsafe,file=%s,%s" % (d, slow), "-device", "virtio-blk-pci,drive=d", *(["-m", "1G"] if mapped else [])]
    text = lc.boot(kernel, img, drive, lambda b: b"slowdisk: end" in b or b"end Kernel panic" in b, secs + secs // 2 + 300)
    open(os.path.join(lc.out, "run.log"), "w").write(text)
    os.remove(img)
    print("\n".join(re.findall(r"^(?:ok|FAIL|  +\d+ s:|slowdisk:|panic|watchdog).*", text, re.M)))
    m = re.findall(r"^slowdisk: (\d+) failed", text, re.M)
    if len(m) != (1 if mapped or again else 2):
        print("FAIL the machine stopped: " + lc.last_words(text))
        print("slowdisk: 1 failed")
        return 1
    return sum(map(int, m))


sys.exit(main())
