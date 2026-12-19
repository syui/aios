#!/usr/bin/env python3
"""usage: bin/mkusb.py [-k KEY.pub] [-p "PACKAGE ..."] [-m "MODULE ..."] [-o "OPTION ..."] [-w] DISK
       bin/mkusb.py [-k KEY.pub] [-p "PACKAGE ..."] [-m "MODULE ..."] [-o "OPTION ..."] [-w] -s SIZE FILE
       bin/mkusb.py -l

x86_64 の aios を、空の USB メモリ (DISK) か、新しいファイル (FILE。SIZE は 8G など) に入れる。

書くのは、空の USB メモリ (2〜65 GB。既定の組は 4 GB から) だけ。中のディスク、外付けの SSD と HDD、何か入っている USB メモリには書かない。

  -l          ディスクの一覧: 書けるものと、書かないもの (そのわけ)
  -k KEY.pub  ssh で入る公開鍵 (ssh-mldsa44-ed25519)。付けると sshd が起動のたびに動く (ユーザーは ai)
  -p "..."    入れるパッケージ (依存も入る。既定: %s)
  -m "..."    起動のときに起こすモジュール (asix: USB の LAN の AX88772、ahci: SATA のディスク)
  -o "..."    カーネルの引数に足すもの (efi=noruntime: 古い EFI の PC)
  -w          Windows も入っている PC で使う (PC の時計がローカル時刻)

時刻帯は、これを動かしたコンピュータと同じになる。

要るもの: Mac は brew install e2fsprogs mtools zstd、Linux は e2fsprogs mtools zstd curl
"""
import binascii
import collections
import glob
import hashlib
import json
import os
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import uuid

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PACKAGES = "aikernel aiboot aiwm aifile aiclip aikey aibt aivol openssh curl-static less"
SERVICES = ["aiwm", "aibt"]
MAC = sys.platform == "darwin"
SECTOR, MIB = 512, 1 << 20
ESP_AT, ESP_SIZE = MIB, 512 * MIB
ESP, ROOT = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709"
MIN_DISK, MAX_DISK, MAX_USED = 1800 * MIB, 65 * 10**9, 64 * MIB
JUNK = {".Spotlight-V100", ".fseventsd", ".Trashes", ".TemporaryItems", ".DS_Store", ".metadata_never_index", "System Volume Information"}
EMPTY = ("空の USB メモリにだけ書きます。中身が要らないものなら、先に自分で消してください: ディスクユーティリティで、その USB メモリを exFAT に「消去」"
         if MAC else "空の USB メモリにだけ書きます。中身が要らないものなら、先に自分で消してください: sudo wipefs -a で、区画とディスクの両方")
Disk = collections.namedtuple("Disk", "path size name parts id why full")


def die(why):
    sys.exit("mkusb: %s" % why)


def tool(name):
    p = shutil.which(name) or shutil.which(name, path="/usr/sbin:/sbin:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin")
    return p or die("no %s (%s)" % (name, "brew install e2fsprogs mtools zstd" if MAC else "e2fsprogs, mtools, zstd, curl"))


def run(*a, **k):
    r = subprocess.run(a, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, **k)
    if r.returncode:
        die("%s: %s" % (" ".join(a[:3]), r.stdout.decode(errors="replace").strip()[-800:]))
    return r.stdout.decode(errors="replace")


def plist(*a):
    return plistlib.loads(subprocess.run(a, check=True, stdout=subprocess.PIPE).stdout)


def mac_disks():
    ids = {m.get("BSD Name"): m.get("IORegistryEntryID") for m in plist("ioreg", "-a", "-r", "-c", "IOMedia", "-d", "1")}
    for e in plist("diskutil", "list", "-plist", "physical")["AllDisksAndPartitions"]:
        d, parts = e["DeviceIdentifier"], e.get("Partitions") or [e]
        i = plist("diskutil", "info", "-plist", d)
        usb = i.get("BusProtocol") == "USB" and i.get("Internal") is False and i.get("WholeDisk") is True
        name, size = i.get("MediaName") or "", i["TotalSize"]
        why = not_a_stick(usb, i.get("RemovableMedia") is True, i.get("WritableMedia") is True, size)
        full = None if why else mac_full(parts)
        yield Disk("/dev/" + d, size, name.strip(), [p.get("VolumeName") or p.get("Content") or "?" for p in parts], [ids.get(d), size, name], why or full, bool(full))


def mac_full(parts):
    data = [p for p in parts if p.get("Content") != "EFI" or len(parts) == 1]
    if len(data) != 1:
        return "区画が %d つある" % len(parts)
    i = plist("diskutil", "info", "-plist", data[0]["DeviceIdentifier"])
    if i.get("FilesystemType") not in ("msdos", "exfat"):
        return "FAT でも exFAT でもない中身がある (%s)" % (i.get("FilesystemType") or data[0].get("Content") or "わからない形")
    return full_dir(i.get("MountPoint"))


def full_dir(at):
    if not at or not os.path.ismount(at):
        return "マウントされていないので、空かどうか見えない"
    try:
        names = [n for n in os.listdir(at) if n not in JUNK and not n.startswith("._")]
        v = os.statvfs(at)
    except OSError as e:
        return "空かどうか見えない (%s)" % e.strerror
    if names:
        return "ファイルがある (%s%s)" % (", ".join(sorted(names)[:3]), " など %d こ" % len(names) if len(names) > 3 else "")
    if (v.f_blocks - v.f_bfree) * v.f_frsize > MAX_USED:
        return "見えないファイルか、ゴミ箱の中身がある"
    return None


def linux_disks():
    return from_lsblk(json.loads(run("lsblk", "-bJT", "-o", "PATH,KNAME,TRAN,TYPE,SIZE,MODEL,SERIAL,RO,RM,LABEL,FSTYPE,PTTYPE,MOUNTPOINTS")))


def from_lsblk(r):
    for d in r["blockdevices"]:
        if d["type"] != "disk" or not d["size"]:
            continue
        kids, size = d.get("children", []), int(d["size"])
        why = not_a_stick(d["tran"] == "usb", d["rm"] is True, d["ro"] is False, size)
        full = not why and bool(kids or d["fstype"] or d["pttype"] or any(d["mountpoints"] or []))
        try:
            with open("/sys/block/%s/diskseq" % d["kname"]) as f:
                seq = f.read().strip()
        except OSError:
            seq = None
        yield Disk(d["path"], size, (d["model"] or "").strip(), [p["label"] or p["fstype"] or "?" for p in kids or [d]], [seq, size, d["model"], d["serial"]], why or ("区画かファイルシステムがある" if full else None), full)


def not_a_stick(usb, removable, writable, size):
    if not usb:
        return "USB につないだディスクではない"
    if not removable:
        return "USB メモリではない (外付けの SSD か HDD)"
    if not writable:
        return "書きこみ禁止になっている"
    if size > MAX_DISK:
        return "%d GB より大きい" % (MAX_DISK // 10**9)
    if size < MIN_DISK:
        return "小さすぎる (%.1f GB から)" % (MIN_DISK / 1e9)
    return None


def disks():
    return list(mac_disks() if MAC else linux_disks())


def usable(path):
    d = next((d for d in disks() if d.path == path), None)
    if not d:
        die("%s: ディスクの名前ではない (bin/mkusb.py -l で見る)" % path)
    if d.why:
        die("%s には書かない: %s\n  %s\n%s" % (path, d.why, show(d), EMPTY if d.full else "空の USB メモリにだけ書きます。"))
    return d


def show(d):
    return "%s  %.1f GB  %s  [%s]" % (d.path, d.size / 1e9, d.name, ", ".join(d.parts))


def gpt(size, parts):
    n = size // SECTOR
    table = b"".join(uuid.UUID(t).bytes_le + uuid.UUID(u).bytes_le + struct.pack("<QQQ", at // SECTOR, (at + len_) // SECTOR - 1, 0) + name.encode("utf-16le").ljust(72, b"\0")
                     for t, u, at, len_, name in parts).ljust(128 * 128, b"\0")
    disk = uuid.uuid4().bytes_le

    def head(me, other, tab):
        h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, 0, 0, me, other, 34, n - 34, disk, tab, 128, 128, binascii.crc32(table))
        return (h[:16] + struct.pack("<I", binascii.crc32(h)) + h[20:]).ljust(SECTOR, b"\0")

    mbr = bytes(446) + struct.pack("<B3sB3sII", 0, b"\0\2\0", 0xee, b"\xff\xff\xff", 1, min(n - 1, 0xffffffff)) + bytes(48) + b"\x55\xaa"
    return mbr + head(1, n - 1, 2) + table, table + head(n - 1, 1, n - 33)


def modes():
    out = {}
    for d in glob.glob(TOP + "/rootfs/var/lib/aipkg/local/*/desc"):
        t = open(d, encoding="utf-8").read()
        name, ver, arch = (re.search(r"%%%s%%\n(.*)" % k, t).group(1) for k in ("NAME", "VERSION", "ARCH"))
        f = glob.glob("%s/repo/x86_64/*/%s-%s-%s.pkg.tar.zst" % (TOP, glob.escape(name), glob.escape(ver), arch))
        if not f:
            die("no package file for %s %s" % (name, ver))
        p = subprocess.Popen([tool("zstd"), "-dcq", f[0]], stdout=subprocess.PIPE)
        with tarfile.open(fileobj=p.stdout, mode="r|") as tar:
            for m in tar:
                out[m.name.strip("/")] = (m.mode & 0o7777, m.uid, m.gid)
        if p.wait():
            die("%s is broken" % f[0])
    return out


def enable(name):
    unit = "/usr/lib/systemd/system/%s.service" % name
    if os.path.exists(TOP + "/rootfs" + unit):
        os.symlink(unit, TOP + "/rootfs/etc/systemd/system/multi-user.target.wants/%s.service" % name)


def make_root(img, size, key, local, modules):
    root, own = TOP + "/rootfs", modes()
    if os.path.exists("/etc/localtime"):
        shutil.copyfile("/etc/localtime", root + "/etc/localtime")
        own["etc/localtime"] = (0o644, 0, 0)
    if local:
        with open(root + "/etc/adjtime", "w") as f:
            f.write("0.0 0 0.0\n0\nLOCAL\n")
        own["etc/adjtime"] = (0o644, 0, 0)
    if modules:
        with open(root + "/etc/modules-load.d/mkusb.conf", "w") as f:
            f.write("\n".join(modules) + "\n")
        own["etc/modules-load.d/mkusb.conf"] = (0o644, 0, 0)
    for s in SERVICES:
        enable(s)
    if key:
        os.makedirs(root + "/home/ai/.ssh")
        shutil.copyfile(key, root + "/home/ai/.ssh/authorized_keys")
        own |= {"home/ai": (0o700, 1000, 1000), "home/ai/.ssh": (0o700, 1000, 1000), "home/ai/.ssh/authorized_keys": (0o600, 1000, 1000)}
        enable("sshd")
    boot = root + "/boot"
    with open(img, "wb") as f:
        f.truncate(size)
    esp = img + ".boot"
    shutil.move(boot, esp)
    os.mkdir(boot)
    run(tool("mke2fs"), "-q", "-F", "-t", "ext4", "-m", "1", "-L", "aios", "-d", root, "-E", "root_owner=0:0,lazy_itable_init=0", img)
    cmds = []
    for d, ds, fs in os.walk(root):
        for n in ds + fs:
            p = os.path.join(d, n)
            rel = os.path.relpath(p, root)
            if '"' in rel or "\n" in rel:
                die("a name that debugfs cannot take: %r" % rel)
            st = os.lstat(p)
            mode, uid, gid = own.get(rel, (st.st_mode & 0o7777, 0, 0))
            cmds += ['sif "/%s" uid %d' % (rel, uid), 'sif "/%s" gid %d' % (rel, gid)]
            if not os.path.islink(p):
                cmds.append('sif "/%s" mode 0%o' % (rel, st.st_mode & 0o170000 | mode))
    r = subprocess.run([tool("debugfs"), "-w", "-f", "/dev/stdin", img], input="\n".join(cmds).encode(), stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    bad = [l for l in r.stderr.decode(errors="replace").splitlines() if l and not l.startswith("debugfs ")]
    if r.returncode or bad:
        die("debugfs: %s" % bad[:5])
    run(tool("e2fsck"), "-fn", img)
    return esp


def make_esp(img, tree, partuuid, options):
    entry = tree + "/loader/entries/aios.conf"
    with open(entry, encoding="utf-8") as f:
        text = "".join(l for l in f if not l.startswith("#"))
    with open(entry, "w", encoding="utf-8") as f:
        f.write(text + "options %s\n" % " ".join(["root=PARTUUID=" + partuuid, *options]))
    if not os.path.exists(tree + "/EFI/BOOT/BOOTX64.EFI"):
        die("no EFI/BOOT/BOOTX64.EFI (aiboot)")
    with open(img, "wb") as f:
        f.truncate(ESP_SIZE)
    env = dict(os.environ, MTOOLS_SKIP_CHECK="1")
    run(tool("mformat"), "-i", img, "-F", "-v", "AIOS", "-T", str(ESP_SIZE // SECTOR), "-h", "255", "-s", "63", "::", env=env)
    run(tool("mcopy"), "-s", "-i", img, *sorted(glob.glob(tree + "/*")), "::/", env=env)


def used(img):
    t = run(tool("dumpe2fs"), img)
    size, count = (int(re.search(r"^%s: +(\d+)" % k, t, re.M).group(1)) for k in ("Block size", "Block count"))
    at = 0
    for a, b in re.findall(r"(\d+)(?:-(\d+))?", " ".join(re.findall(r"^  Free blocks: (.*)", t, re.M))):
        if int(a) > at:
            yield at * size, int(a) * size
        at = int(b or a) + 1
    if at < count:
        yield at * size, count * size


def tail(img):
    with open(img, "rb") as f:
        at = os.path.getsize(img)
        while at:
            f.seek(at - MIB)
            if f.read(MIB).strip(b"\0"):
                break
            at -= MIB
    return at


def write_disk(disk, ident, work):
    if ident[0] is None:
        die("%s: 抜き差しに気づくための番号が読めないので、書かない" % disk)
    if usable(disk).id != ident:
        die("%s: 確かめたあとに、ほかのディスクに替わった。何も書いていません" % disk)
    if MAC:
        run("diskutil", "unmountDisk", disk)
    elif subprocess.run(["blkid", "-p", disk], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode != 2:
        die("%s には書かない: 中身がある\n%s" % (disk, EMPTY))
    raw = disk.replace("/dev/disk", "/dev/rdisk") if MAC else disk
    fd = os.open(raw, os.O_RDWR | (0 if MAC else os.O_EXCL))
    if [d.id for d in disks() if d.path == disk] != [ident]:
        die("%s: 確かめたあとに、ほかのディスクに替わった。何も書いていません" % disk)
    write(fd, raw, ident[1], work)


def write(fd, disk, size, work):
    with open(work + "/plan.json") as f:
        plan = json.load(f)
    if any(a < 0 or at + b > size for _, at, r in plan for a, b in r):
        die("the plan does not fit on %s" % disk)
    total = sum(b - a for _, _, r in plan for a, b in r)
    done, sums = 0, []
    for name, at, ranges in plan:
        with open(os.path.join(work, name), "rb") as f:
            for a, b in ranges:
                f.seek(a)
                os.lseek(fd, at + a, os.SEEK_SET)
                while a < b:
                    d = f.read(min(MIB, b - a))
                    sums.append((at + a, len(d), hashlib.sha256(d).digest()))
                    if os.write(fd, d) != len(d):
                        die("%s: short write" % disk)
                    a += len(d)
                    done += len(d)
                    print("\rwrite: %d / %d MiB" % (done >> 20, total >> 20), end="", flush=True)
    try:
        os.fsync(fd)
    except OSError:
        pass
    os.close(fd)
    if not MAC and shutil.which("blockdev") and not os.path.isfile(disk):
        run("blockdev", "--flushbufs", disk)
    print()
    fd = os.open(disk, os.O_RDONLY)
    for i, (at, n, want) in enumerate(sums):
        os.lseek(fd, at, os.SEEK_SET)
        if hashlib.sha256(os.read(fd, n)).digest() != want:
            die("%s: what was read back at %d is not what was written" % (disk, at))
        if i % 16 == 0 or i == len(sums) - 1:
            print("\rcheck: %d / %d" % (i + 1, len(sums)), end="", flush=True)
    os.close(fd)
    print()


def main():
    a, opt = sys.argv[1:], {}
    if a[:1] == ["--write"]:
        return write_disk(a[1], json.loads(a[2]), a[3])
    while a and a[0].startswith("-"):
        o = a.pop(0)
        if o in ("-l", "-w"):
            opt[o] = True
        elif o in ("-k", "-p", "-s", "-m", "-o") and a:
            opt[o] = a.pop(0)
        else:
            sys.exit(__doc__ % PACKAGES)
    if "-l" in opt:
        all_ = disks()
        print("書けるもの (空の USB メモリ):")
        print("\n".join("  " + show(d) for d in all_ if not d.why) or "  なし")
        print("書かないもの:")
        print("\n".join("  %s\n      %s" % (show(d), d.why) for d in all_ if d.why) or "  なし")
        return
    if len(a) != 1:
        sys.exit(__doc__ % PACKAGES)
    for t in ("mke2fs", "debugfs", "dumpe2fs", "e2fsck", "mformat", "mcopy", "zstd", "curl"):
        tool(t)
    key = opt.get("-k")
    if key and not open(key).read().startswith("ssh-mldsa44-ed25519 "):
        die("%s: aios takes ssh-mldsa44-ed25519 keys only (ssh-keygen -t mldsa44-ed25519)" % key)
    disk = a[0]
    if "-s" in opt:
        if os.path.lexists(disk):
            die("%s はもうある。-s は、新しいファイルを作るだけ" % disk)
        m = re.fullmatch(r"(\d+)([MG])", opt["-s"]) or die("-s: 8G or 4096M")
        size = int(m[1]) << {"M": 20, "G": 30}[m[2]]
    else:
        stick = usable(disk)
        size = stick.size
        print("%s\n空なのを確かめました。書く前に、もう一度聞きます。" % show(stick))
    size = size // MIB * MIB if "-s" in opt else size // SECTOR * SECTOR
    if size < MIN_DISK:
        die("%s is too small (%.1f GB or more)" % (disk, MIN_DISK / 1e9))
    env = dict(os.environ, CARCH="x86_64")
    subprocess.run(["sh", TOP + "/bin/mkrootfs.sh", "-r", *opt.get("-p", PACKAGES).split()], check=True, env=env)
    work = tempfile.mkdtemp(prefix="mkusb-", dir=os.environ.get("TMPDIR"))
    try:
        at = ESP_AT + ESP_SIZE
        length = (size - 33 * SECTOR - at) // MIB * MIB
        ids = [str(uuid.uuid4()) for _ in range(2)]
        make_esp(work + "/esp.img", make_root(work + "/root.img", length, key, "-w" in opt, opt.get("-m", "").split()), ids[1], opt.get("-o", "").split())
        first, last = gpt(size, [(ESP, ids[0], ESP_AT, ESP_SIZE, "ESP"), (ROOT, ids[1], at, length, "aios")])
        for name, data in (("first", first), ("last", last)):
            with open(os.path.join(work, name), "wb") as f:
                f.write(data)
        plan = [("root.img", at, list(used(work + "/root.img"))), ("esp.img", ESP_AT, [(0, tail(work + "/esp.img"))]),
                ("last", size - len(last), [(0, len(last))]), ("first", 0, [(0, len(first))])]
        with open(work + "/plan.json", "w") as f:
            json.dump(plan, f)
        if "-s" in opt:
            with open(disk, "xb") as f:
                f.truncate(size)
            write(os.open(disk, os.O_RDWR), disk, size, work)
        else:
            print("\n%s\nこの USB メモリに書きます。" % show(stick))
            if input("よければ %s と打ってください: " % disk).strip() != disk:
                die("やめました。何も書いていません")
            raw = disk.replace("/dev/disk", "/dev/rdisk") if MAC else disk
            sudo = [] if os.access(raw, os.W_OK) else ["sudo"]
            if subprocess.run([*sudo, sys.executable, "-I", os.path.abspath(__file__), "--write", disk, json.dumps(stick.id), work]).returncode:
                sys.exit(1)
            if MAC:
                subprocess.run(["diskutil", "eject", disk])
    finally:
        shutil.rmtree(work)
        shutil.rmtree(TOP + "/rootfs", ignore_errors=True)
    print("%s: aios (x86_64) を入れました" % disk)


if __name__ == "__main__":
    main()
