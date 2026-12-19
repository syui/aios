#!/usr/bin/env python3
# 512 バイトのセクタの GPT のディスクの写しを、4 KiB のセクタの GPT に書きかえる (区画の中身はそのまま。区画は
# 4 KiB にそろっていること): 4 KiB の LBA の NVMe (4Kn) のたしかめに (doc/hw.md の「4 KiB の LBA の NVMe」)
#   test/gpt4k.py IMG   (cp aios.img IMG してから。QEMU は -global nvme.logical_block_size=4096 で)
import os
import struct
import sys
import zlib

p = sys.argv[1]
LB = 4096
f = open(p, 'r+b')
f.seek(512)
h = f.read(92)
assert h[:8] == b'EFI PART', 'no 512-byte GPT'
ent_lba, n, esz = struct.unpack_from('<QII', h, 72)
disk_guid = h[56:72]
f.seek(ent_lba * 512)
ents = bytearray(f.read(n * esz))
for i in range(n):
    e = ents[i * esz:(i + 1) * esz]
    if e[:16] == b'\0' * 16:
        continue
    first, last = struct.unpack_from('<QQ', e, 32)
    assert first % 8 == 0 and (last + 1) % 8 == 0, (i, first, last)
    struct.pack_into('<QQ', ents, i * esz + 32, first // 8, (last + 1) // 8 - 1)
size = os.path.getsize(p)
total = size // LB
last_lba = total - 1
ent_lbas = (n * esz + LB - 1) // LB
first_use = 2 + ent_lbas
last_use = last_lba - 1 - ent_lbas
ents = bytes(ents) + b'\0' * (ent_lbas * LB - len(ents))
ecrc = zlib.crc32(ents[:n * esz])


def header(cur, alt, entries):
    hd = bytearray(struct.pack('<8sIII4xQQQQ16sQIII', b'EFI PART', 0x10000, 92, 0, cur, alt, first_use, last_use, disk_guid, entries, n, esz, ecrc))
    struct.pack_into('<I', hd, 16, zlib.crc32(bytes(hd)))
    return bytes(hd) + b'\0' * (LB - len(hd))


# 保護の MBR (区画は 4 KiB のセクタで)
f.seek(0)
mbr = bytearray(f.read(512))
mbr[446:510] = b'\0' * 64
mbr[446:462] = struct.pack('<B3sB3sII', 0, b'\x00\x02\x00', 0xee, b'\xff\xff\xff', 1, min(total - 1, 0xffffffff))
mbr[510:512] = b'\x55\xaa'
f.seek(0)
f.write(bytes(mbr) + b'\0' * (LB - 512))
f.seek(LB)
f.write(header(1, last_lba, 2))
f.write(ents)
f.seek((last_use + 1) * LB)
f.write(ents)
f.seek(last_lba * LB)
f.write(header(last_lba, 1, last_use + 1))
f.close()
print(f'{p}: GPT with {LB}-byte sectors, {total} sectors, usable {first_use}..{last_use}')
