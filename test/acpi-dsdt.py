#!/usr/bin/env python3
# QEMU の virt の DSDT を書きかえて、PCI の根 (PCI0) のファームウェアのちがう形をためす:
#   python3 -I test/acpi-dsdt.py IN OUT KIND...
#   IN は QEMU の DSDT (aios の /sys/firmware/acpi/tables/DSDT。CPU の数で中身がかわるので、
#   くらべる起動と同じ -smp で)。OUT を aios には aiboot の /loader/acpi で (test/acpi-boot.sh の
#   AIOS_ACPI_TABLES。DSDT は FADT のさすものをとりかえる)、手本の Linux には initrd の
#   kernel/firmware/acpi/ で (ACPI_TABLE_UPGRADE の override: OEM ID と表の ID は同じまま、OEM の版は
#   1 つ上げる) わたし、test/pci.c などでくらべる。大きさのかわらない書きかえだけにして、入れものの
#   長さは直さない。KIND:
#   preserve    _DSM の関数 5 (PCI Boot Configuration) が 0 を返す: ファームウェアの BAR と窓を残す
#               (Linux の pci_acpi_preserve_config)
#   osc-fail    _OSC の UUID をかえて、_OSC が Invalid UUID を返す: OS は PCIe の機能をもらえない
#               (Linux の「platform retains control」と pcie_no_aspm。link/ の ASPM のファイルは残る)
#   crs-method  _CRS を Name でなく Method に (_STR を短くして長さをあわせる)
import sys


def patch(b, old, new, what):
    assert len(old) == len(new), what
    i = b.find(old)
    if i < 0 or b.find(old, i + 1) >= 0:
        sys.exit(f'acpi-dsdt: {what}: not found once')
    return b[:i] + new + b[i + len(old):]


def main():
    if len(sys.argv) < 4:
        sys.exit('usage: acpi-dsdt.py IN OUT KIND...')
    b = open(sys.argv[1], 'rb').read()
    if b[:4] != b'DSDT' or int.from_bytes(b[4:8], 'little') != len(b):
        sys.exit('acpi-dsdt: IN is not a DSDT')
    for kind in sys.argv[3:]:
        if kind == 'preserve':
            # If (Arg2 == Zero) { Return (Buffer (One) { 0x01 }) } を If (Arg2 == 0x05) { Return (Zero) } に
            b = patch(b, bytes.fromhex('a0 09 93 6a 00 a4 11 03 01 01'), bytes.fromhex('a0 09 93 6a 0a 05 a4 00 a3 a3'), kind)
        elif kind == 'osc-fail':
            # ToUUID ("33db4d5b-1ff7-401c-9657-7441c03dd766") のはじめのバイト
            b = patch(b, bytes.fromhex('11 13 0a 10 5b 4d db 33'), bytes.fromhex('11 13 0a 10 5c 4d db 33'), kind)
        elif kind == 'crs-method':
            # Name (_STR, Unicode ("PCIe 0 Device")) を Unicode ("PCIe Device") に (4 バイト短く)
            s_old = bytes.fromhex('08 5f 53 54 52 11 1f 0a 1c') + 'PCIe 0 Device\0'.encode('utf-16-le')
            s_new = bytes.fromhex('08 5f 53 54 52 11 1b 0a 18') + 'PCIe Device\0'.encode('utf-16-le')
            i = b.find(s_old)
            # PCI0 の Name (_CRS, ResourceTemplate () {...}) (WordBusNumber からはじまるもの) を
            # Method (_CRS, 0) { Return (ResourceTemplate () {...}) } に (4 バイト長く)
            j = b.find(bytes.fromhex('08 5f 43 52 53 11 48 07 0a 74 88'))
            if i < 0 or j < i:
                sys.exit('acpi-dsdt: crs-method: PCI0 _STR and _CRS not found')
            buf = b[j + 5:j + 5 + 1 + 0x78]
            body = b'_CRS' + b'\x00' + b'\xa4' + buf
            n = len(body) + 2
            m = b'\x14' + bytes([0x40 | (n & 0xf), n >> 4]) + body
            assert len(m) == 5 + len(buf) + 4
            b = b[:i] + s_new + b[i + len(s_old):j] + m + b[j + 5 + len(buf):]
        else:
            sys.exit(f'acpi-dsdt: unknown KIND {kind}')
    assert int.from_bytes(b[4:8], 'little') == len(b)
    b = b[:24] + (int.from_bytes(b[24:28], 'little') + 1).to_bytes(4, 'little') + b[28:]
    b = b[:9] + b'\x00' + b[10:]
    b = b[:9] + bytes([(-sum(b)) & 0xff]) + b[10:]
    open(sys.argv[2], 'wb').write(b)


main()
