#!/usr/bin/env python3
# 区画の表の読みかた (kernel/src/ptable.rs) と、読みなおし (BLKRRPART) と BLKPG: python3 test/ptable.py
#     先に python3 test/x86-vm.py build (busybox)。ホストに sfdisk。AIOS_KERNEL に ELF があればそれを (なければ作る)
# x86_64 のカーネルを QEMU で。sfdisk で作った表のあるディスク (SATA。GPT と、拡張区画のある MBR) が、起こしたときに同じ区画に
# 見えるか、カーネルをまたいで sfdisk が同じに読むか。それから test/ptable.c を、もう 1 つのディスクで (Linux でも
# losetup -P のディスクで動く。区画の表を読めるカーネルなら)。しくじった数を終了コードで
import importlib.util
import json
import os
import re
import subprocess
import sys

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
lc.out = os.path.join(lc.vm.top, "build", os.environ.get("AIOS_OUT", "ptable"))
lc.SIZE = 256 << 20
lc.INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
for d in sda sdb; do
  for p in /sys/block/$d/$d*; do
    [ -b /dev/${p##*/} ] && echo "part ${p##*/} $(cat $p/start) $(cat $p/size) $(sed -n 's/PARTUUID=//p' $p/uevent) $(sed -n 's/PARTNAME=//p' $p/uevent)"
  done
done
/t/ptable /dev/sdc
echo "ptable: end"
poweroff -f
"""
GPT = """label: gpt
size=4MiB, type=uefi, name="EFI system"
size=8MiB, name="root"
start=30MiB, size=3000, name="odd one"
"""
DOS = """label: dos
size=4MiB, type=c
size=20MiB, type=5
size=4MiB, type=82
size=6MiB, type=83
size=2MiB, type=83
size=3MiB, type=e
"""


def table(img):
    """sfdisk の読んだ区画: (番号, 始まり, 長さ, UUID, 名前)。拡張区画は、カーネルは 2 セクタだけ見せ、UUID はない"""
    r = json.loads(subprocess.run(["sfdisk", "-J", img], check=True, stdout=subprocess.PIPE).stdout)["partitiontable"]
    got = []
    for p in r["partitions"]:
        n = int(re.search(r"\d+$", p["node"][len(img):]).group())
        ext = r["label"] == "dos" and p["type"] == "5"
        uuid = "" if ext else p["uuid"].lower() if r["label"] == "gpt" else "%s-%02x" % (r["id"][2:], n)
        got.append((n, p["start"], 2 if ext else p["size"], uuid, p.get("name", "")))
    return sorted(got)


def main():
    os.makedirs(lc.out, exist_ok=True)
    kernel, img = lc.vm.kernel(), lc.build("ptable", junk=0)
    disks = [os.path.join(lc.out, n + ".img") for n in ("gpt", "dos", "scratch")]
    for d, t in zip(disks, (GPT, DOS, None)):
        with open(d, "wb") as f:
            f.truncate(64 << 20)
        if t:
            subprocess.run(["sfdisk", "-q", d], input=t, text=True, check=True)
    dev = lambda d: ["-drive", "if=none,id=d,format=raw,file=" + d, "-device", "virtio-blk-pci,drive=d", *(x for i, k in enumerate(disks) for x in ("-drive", "if=none,id=s%d,format=raw,file=%s" % (i, k), "-device", "ide-hd,drive=s%d,bus=ide.%d" % (i, i)))]
    text = lc.boot(kernel, img, dev, lambda b: b"ptable: end" in b or b"end Kernel panic" in b, 120, how="x aios.disks=all")
    open(os.path.join(lc.out, "run.log"), "w").write(text)
    os.remove(img)
    bad = 0
    for d, k in zip(("sda", "sdb"), disks):
        got = sorted((int(n), int(s), int(z), u, name.strip()) for n, s, z, u, name in re.findall(r"^part %s(\d+) (\d+) (\d+) (\S*) ?(.*)$" % d, text, re.M))
        want = table(k)
        bad += got != want
        print("%s %s: %d partitions as sfdisk made them" % ("ok  " if got == want else "FAIL", os.path.basename(k), len(got)) + ("" if got == want else "\n     wanted %s\n     got    %s" % (want, got)))
    print("\n".join(re.findall(r"^(?:ok  |FAIL|     ).*|^ptable: \d+ bad.*|^GPT: .*|.*panic.*", text, re.M)))
    # ptable.c の書いた GPT が、sfdisk にも正しいか (CRC も、終わりの表も)
    v = subprocess.run(["sfdisk", "-V", disks[2]], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True).stdout
    ok = "No errors detected" in v
    print("%s the last GPT of ptable.c is right for sfdisk too%s" % ("ok  " if ok else "FAIL", "" if ok else "\n" + v))
    m = re.search(r"^ptable: (\d+) bad", text, re.M)
    if not m:
        print("FAIL the machine stopped: " + lc.last_words(text))
    bad += (not ok) + (int(m.group(1)) if m else 1)
    for d in disks:
        os.remove(d)
    print("ptable: %d failed" % bad)
    return bad


if __name__ == "__main__":
    sys.exit(main())
