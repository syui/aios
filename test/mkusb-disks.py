#!/usr/bin/env python3
# bin/mkusb.py が書くディスクをえらぶところ: 空の USB メモリのほかは、みな断るか
#   test/mkusb-disks.py          (ディスクには触らない。diskutil と lsblk の答えを、ここで作って渡す)
import importlib.util, io, contextlib, json, os, sys, tempfile

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location("mkusb", TOP + "/bin/mkusb.py")
m = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(m)
bad = 0
GB = 10**9


def check(name, ok, why=""):
    global bad
    bad += not ok
    print("%s %s%s" % ("ok  " if ok else "FAIL", name, "" if ok else ": %s" % (why,)))


def mac(parts, seq=7, fs="exfat", at=None, **kw):
    """Mac につないだ 1 台 (disk9) を見せたときの mkusb の答え"""
    whole = dict({"BusProtocol": "USB", "Internal": False, "WholeDisk": True, "RemovableMedia": True, "WritableMedia": True, "TotalSize": 16 * GB, "MediaName": "Flash"}, **kw)

    def plist(*a):
        if a[0] == "ioreg":
            return [{"BSD Name": "disk9", "IORegistryEntryID": seq}]
        if a[1] == "list":
            return {"AllDisksAndPartitions": [dict({"DeviceIdentifier": "disk9"}, **({"Partitions": parts} if parts is not None else {}))]}
        return whole if a[-1] == "disk9" and parts is not None else dict(whole, FilesystemType=fs, MountPoint=at)

    m.MAC, m.plist = True, plist
    return m.disks()[0]


def linux(*kids, **kw):
    d = dict({"path": "/dev/sdx", "kname": "no-such-disk", "tran": "usb", "type": "disk", "size": 16 * GB, "model": "Flash", "serial": "1", "ro": False, "rm": True,
              "label": None, "fstype": None, "pttype": None, "mountpoints": [None]}, **kw)
    return list(m.from_lsblk({"blockdevices": [dict(d, children=list(kids)) if kids else d]}))[0]


def stops(f, *a):
    """die で終わったときの言葉"""
    try:
        with contextlib.redirect_stdout(io.StringIO()):
            f(*a)
    except SystemExit as e:
        return str(e)
    return None


def main():
    d = tempfile.mkdtemp(prefix="mkusb-disks-")
    m.os.path.ismount = lambda p: p == d
    stat = lambda free: lambda p: os.statvfs_result((4096, 4096, 1000000, free, free, 0, 0, 0, 0, 255))
    m.os.statvfs = stat(999000)
    part = lambda kind, n=1: {"DeviceIdentifier": "disk9s%d" % n, "Content": kind}
    fat = [part("Microsoft Basic Data")]
    efi = [part("EFI"), part("Microsoft Basic Data", 2)]
    no = lambda name, r, want, full=False: check(name, r.why is not None and want in r.why and r.full == full, r)
    check("Mac: an empty exFAT stick", mac(fat, at=d).why is None, mac(fat, at=d))
    check("  with the EFI partition that Disk Utility makes", mac(efi, at=d).why is None, mac(efi, at=d))
    no("the inner disk", mac(fat, at=d, Internal=True), "USB に")
    no("  not USB", mac(fat, at=d, BusProtocol="Apple Fabric"), "USB に")
    no("an SSD or HDD on USB, empty or not", mac(fat, at=d, RemovableMedia=False), "SSD")
    no("  that does not say", mac(fat, at=d, RemovableMedia=None), "SSD")
    no("too big", mac(fat, at=d, TotalSize=128 * GB), "65 GB")
    no("too small", mac(fat, at=d, TotalSize=GB), "小さすぎる")
    no("read only", mac(fat, at=d, WritableMedia=False), "書きこみ禁止")
    no("a Linux stick (ESP and root)", mac([part("EFI"), part("Linux Filesystem", 2)], fs=None), "FAT でも", True)
    no("APFS", mac([part("EFI"), part("Apple_APFS", 2)], fs=None), "FAT でも", True)
    no("three partitions", mac(efi + [part("Microsoft Basic Data", 3)], at=d), "区画が 3", True)
    no("only an EFI partition", mac([part("EFI")], fs="msdos"), "マウント", True)
    no("nothing that the Mac can read", mac([], fs=None), "FAT でも", True)
    no("not mounted", mac(fat), "マウント", True)
    open(d + "/.DS_Store", "w").close()
    os.mkdir(d + "/.Spotlight-V100")
    check("what the Mac puts there itself is nothing", mac(fat, at=d).why is None, mac(fat, at=d))
    open(d + "/photo.jpg", "w").close()
    no("a file", mac(fat, at=d), "photo.jpg", True)
    os.remove(d + "/photo.jpg")
    m.os.statvfs = stat(900000)
    no("used, but no names (the trash)", mac(fat, at=d), "ゴミ箱", True)
    m.os.statvfs = stat(999000)

    mac([part("EFI"), part("Apple_APFS", 2)], fs=None, RemovableMedia=False)
    say = stops(m.usable, "/dev/disk9") or ""
    check("an SSD: no word about erasing it", "には書かない" in say and "消去" not in say, say)
    mac([part("Linux Filesystem")], fs=None)
    say = stops(m.usable, "/dev/disk9") or ""
    check("a full stick: how to empty it", "消去" in say, say)
    for n in ("/dev/rdisk9", "/dev/disk9s1", "disk9", "/dev/disk1"):
        check("  %s: not a name from the list" % n, "名前ではない" in (stops(m.usable, n) or ""))

    # 確かめたあとで替わったら、開きも、外しもしない
    ident = mac(fat, at=d).id
    touched = []
    m.run = lambda *a, **k: touched.append(a)
    m.os.open = lambda *a, **k: touched.append(a) or sys.exit("opened")
    mac(fat, at=d, seq=8)
    check("another disk took its name: nothing is opened", "替わった" in (stops(m.write_disk, "/dev/disk9", ident, d) or "") and not touched, touched)
    mac([part("Linux Filesystem")], fs=None)
    check("  or it is not empty any more", "には書かない" in (stops(m.write_disk, "/dev/disk9", ident, d) or "") and not touched, touched)
    none = mac(fat, at=d, seq=None).id
    check("  or there is no number to tell", "番号" in (stops(m.write_disk, "/dev/disk9", none, d) or "") and not touched, touched)
    mac(fat, at=d)
    check("  the same one is opened", stops(m.write_disk, "/dev/disk9", ident, d) == "opened" and touched[0][0] == "diskutil", touched)

    m.MAC = False
    check("Linux: a blank stick", linux().why is None, linux())
    no("  not USB", linux(tran="nvme"), "USB に")
    no("  an SSD or HDD on USB", linux(rm=False), "SSD")
    no("  read only", linux(ro=True), "書きこみ禁止")
    no("  partitions", linux({"path": "/dev/sdx1", "label": None, "fstype": "ext4"}), "区画", True)
    no("  a file system without partitions", linux(fstype="ext4"), "区画", True)
    no("  an empty partition table", linux(pttype="gpt"), "区画", True)
    no("  mounted", linux(mountpoints=["/"]), "区画", True)
    print("mkusb-disks: %d failed" % bad)
    sys.exit(1 if bad else 0)


main()
