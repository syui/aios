#!/usr/bin/env python3
# AML をためす SSDT を作る: python3 -I test/aml-ssdt.py OUT [x86]
#   aios には aiboot の /loader/acpi で (test/acpi-boot.sh の AIOS_ACPI_TABLES)、手本の Linux には initrd の
#   kernel/firmware/acpi/ で (ACPI_TABLE_UPGRADE: test/linux-vm.sh の LINUX_FILES) わたし (QEMU の arm の virt は
#   -acpitable を読まない)、x86 ならどちらも QEMU の -acpitable file=OUT でわたし、test/aml.c で /sys/bus/acpi の AIOS000N:00 の hid、uid、description、status と、platform
#   の装置があるか (_CRS) をくらべる。iasl を使わず、AML のバイトをここで組む
#   (ACPI 6.5 の 20 章)。ためすもの: CreateBitField、CreateByteField、CreateWordField、CreateDWordField、
#   CreateQWordField、CreateField (メソッドの Name と Arg と Local の Buffer、Device の中の静的なもの)、Index の参照に
#   Store と Increment、RefOf と DerefOf、ObjectType、Mid、ToString、ToHexString、ToDecimalString、Concatenate の暗黙の
#   変換、While、メソッドの _HID、_UID、_STR、_STA、_CRS、Device の中にじかに書かれた If / Else と Store (_OSI で決める)、
#   番地が名前や Arg の OperationRegion (SystemMemory と、x86 では SystemIO も)、IndexField、Alias、Timer と Sleep、小さな文字と * の ID、_STA が 0 の装置とその子
import struct
import sys


def pkg(body):
    # PkgLength (長さそのものを含む)
    n = len(body)
    for k in range(1, 5):
        total = n + k
        if k == 1 and total < 0x40:
            return bytes([total]) + body
        if k > 1 and total < 1 << (4 + 8 * (k - 1)):
            lead = ((k - 1) << 6) | (total & 0x0f)
            rest = [(total >> (4 + 8 * j)) & 0xff for j in range(k - 1)]
            return bytes([lead] + rest) + body
    raise ValueError('too long')


def seg(s):
    return s.ljust(4, '_').encode()


def name(p):
    # NameString: \ から、^、または NameSeg を . でつないだもの
    out = b''
    if p.startswith('\\'):
        out += b'\\'
        p = p[1:]
    while p.startswith('^'):
        out += b'^'
        p = p[1:]
    segs = [s for s in p.split('.') if s]
    if not segs:
        return out + b'\x00'
    if len(segs) == 1:
        return out + seg(segs[0])
    if len(segs) == 2:
        return out + b'\x2e' + seg(segs[0]) + seg(segs[1])
    return out + b'\x2f' + bytes([len(segs)]) + b''.join(seg(s) for s in segs)


def num(v):
    if v == 0:
        return b'\x00'
    if v == 1:
        return b'\x01'
    if v == (1 << 64) - 1:
        return b'\xff'
    if v < 0x100:
        return b'\x0a' + bytes([v])
    if v < 0x10000:
        return b'\x0b' + struct.pack('<H', v)
    if v < 1 << 32:
        return b'\x0c' + struct.pack('<I', v)
    return b'\x0e' + struct.pack('<Q', v)


def string(s):
    return b'\x0d' + s.encode() + b'\x00'


def buf(data, size=None):
    data = bytes(data)
    return b'\x11' + pkg(num(len(data) if size is None else size) + data)


def package(*elems):
    return b'\x12' + pkg(bytes([len(elems)]) + b''.join(elems))


def unicode(s):
    return buf(s.encode('utf-16-le') + b'\x00\x00')


def scope(p, *body):
    return b'\x10' + pkg(name(p) + b''.join(body))


def device(p, *body):
    return b'\x5b\x82' + pkg(name(p) + b''.join(body))


def method(p, args, *body, serialized=False):
    return b'\x14' + pkg(name(p) + bytes([args | (8 if serialized else 0)]) + b''.join(body))


def nm(p, v):
    return b'\x08' + name(p) + v


L = [bytes([0x60 + k]) for k in range(8)]
A = [bytes([0x68 + k]) for k in range(7)]
NUL = b'\x00'


def op(code, *args):
    return bytes(code if isinstance(code, (list, tuple)) else [code]) + b''.join(args)


def ret(v):
    return op(0xa4, v)


def store(v, t):
    return op(0x70, v, t)


def add(a, b, t=NUL):
    return op(0x72, a, b, t)


def concat(a, b, t=NUL):
    return op(0x73, a, b, t)


def shl(a, b, t=NUL):
    return op(0x79, a, b, t)


def shr(a, b, t=NUL):
    return op(0x7a, a, b, t)


def band(a, b, t=NUL):
    return op(0x7b, a, b, t)


def bor(a, b, t=NUL):
    return op(0x7d, a, b, t)


def index(s, i, t=NUL):
    return op(0x88, s, i, t)


def deref(x):
    return op(0x83, x)


def refof(x):
    return op(0x71, x)


def sizeof(x):
    return op(0x87, x)


def objtype(x):
    return op(0x8e, x)


def incr(x):
    return op(0x75, x)


def lless(a, b):
    return op(0x95, a, b)


def lgreater(a, b):
    return op(0x94, a, b)


def if_(pred, *body):
    return b'\xa0' + pkg(pred + b''.join(body))


def else_(*body):
    return b'\xa1' + pkg(b''.join(body))


def osi(s):
    return name('\\_OSI') + string(s)


def region(p, base, size, space=0):
    # space は 0 SystemMemory、1 SystemIO
    return op([0x5b, 0x80], name(p), bytes([space]), base, size)


def field(reg, acc, *units):
    # units: (名前, ビット) か (None, 飛ばすビット)。acc は AccessType (1 Byte、2 Word、3 DWord)
    return b'\x5b\x81' + pkg(name(reg) + bytes([acc]) + b''.join(unit(*u) for u in units))


def indexfield(idx, data, acc, *units):
    return b'\x5b\x86' + pkg(name(idx) + name(data) + bytes([acc]) + b''.join(unit(*u) for u in units))


def unit(p, bits):
    # ビットの数は PkgLength と同じ形 (長さそのものは足さない)
    if bits < 0x40:
        n = bytes([bits])
    else:
        k = 1 if bits < 1 << 12 else 2
        n = bytes([k << 6 | bits & 0x0f]) + bytes((bits >> (4 + 8 * j)) & 0xff for j in range(k))
    return (seg(p) if p else NUL) + n


TIMER = b'\x5b\x33'


def while_(pred, *body):
    return b'\xa2' + pkg(pred + b''.join(body))


def mid(s, i, n, t=NUL):
    return op(0x9e, s, i, n, t)


def tostring(s, n, t=NUL):
    return op(0x9c, s, n, t)


def tohex(s, t=NUL):
    return op(0x98, s, t)


def todec(s, t=NUL):
    return op(0x97, s, t)


def create(width, src, idx, p):
    code = {1: 0x8d, 8: 0x8c, 16: 0x8b, 32: 0x8a, 64: 0x8f}[width]
    return op(code, src, idx, name(p))


def createfield(src, bit, bits, p):
    return op([0x5b, 0x13], src, bit, bits, name(p))


def mem32fixed(base, size):
    # Memory32Fixed (ReadWrite) と End Tag
    return bytes([0x86, 9, 0, 1]) + struct.pack('<II', base, size) + bytes([0x79, 0])


def ssdt(body):
    hdr = b'SSDT' + struct.pack('<I', 36 + len(body)) + bytes([2, 0]) + b'AIOS  ' + b'AMLTEST ' + struct.pack('<I', 1)
    hdr += b'AIOS' + struct.pack('<I', 1)
    t = bytearray(hdr + body)
    t[9] = (-sum(t)) & 0xff
    return bytes(t)


# 装置のレジスタ: virt は PL031 の ID と fw_cfg (番号は 8 から 2 バイト、中身は 0)、x86 は HPET の ID と fw_cfg のポート
# (番号は 0x510 から 2 バイト、中身は 0x511: 重なっている)
X86 = sys.argv[2:] == ['x86']
REGS = 0xfed00000 if X86 else 0x09010000
IDS = (0, 2, 4, 6) if X86 else (0xfe0, 0xfe4, 0xfe8, 0xff0)
if X86:
    FWCFG = region('FWC0', num(0x510), num(2), 1) + field('FWC0', 1, (None, 8), ('FDAT', 8)) + field('FWC0', 2, ('FSEL', 16))
else:
    FWCFG = region('FWC0', num(0x09020000), num(16)) + field('FWC0', 1, ('FDAT', 8)) + field('FWC0', 2, (None, 64), ('FSEL', 16))

aml = scope(
    '\\_SB',
    # TST0: メソッドの Name の Buffer に CreateDWordField など。_CRS は Memory32Fixed の番地をメソッドで書く
    device(
        'TST0',
        method('_HID', 0, ret(string('AIOS0001'))),
        method(
            '_UID', 0,
            nm('BUF0', buf([0] * 8)),
            create(32, name('BUF0'), num(2), 'DW0'),
            store(num(0x12345678), name('DW0')),
            create(16, name('BUF0'), num(1), 'W0'),
            create(1, name('BUF0'), num(19), 'B0'),
            createfield(name('BUF0'), num(12), num(12), 'F0'),
            create(8, name('BUF0'), num(5), 'BY0'),
            store(num(0xab), name('BY0')),
            store(add(deref(index(name('BUF0'), num(3))), name('W0')), L[0]),
            add(L[0], shl(name('B0'), num(20)), L[0]),
            add(L[0], shl(name('F0'), num(24)), L[0]),
            add(L[0], shl(deref(index(name('BUF0'), num(5))), num(40)), L[0]),
            ret(L[0]),
        ),
        method('_STR', 0, ret(concat(buf(b'A\x00'), buf(b'B\x00\x00\x00')))),
        method(
            '_STA', 0,
            nm('SBUF', buf([0x0b])),
            create(1, name('SBUF'), num(2), 'SB2'),
            store(num(1), name('SB2')),
            ret(deref(index(name('SBUF'), NUL))),
        ),
        method(
            '_CRS', 0,
            nm('RBUF', buf(mem32fixed(0, 0x1000))),
            create(32, name('RBUF'), num(4), 'BAS0'),
            store(num(0x0b000000), name('BAS0')),
            ret(name('RBUF')),
            serialized=True,
        ),
    ),
    # TST1: _OSC のように Arg の Buffer に CreateDWordField して書き、その Arg を返す
    device(
        'TST1',
        nm('_HID', string('AIOS0002')),
        method(
            'OSCX', 1,
            create(32, A[0], NUL, 'CDW1'),
            create(32, A[0], num(8), 'CDW3'),
            bor(name('CDW1'), num(8), name('CDW1')),
            band(name('CDW3'), num(0x0f), name('CDW3')),
            ret(A[0]),
        ),
        method(
            '_UID', 0,
            store(name('OSCX') + buf([1, 0, 0, 0, 2, 0, 0, 0, 0x1f, 0, 0, 0]), L[0]),
            create(32, L[0], NUL, 'X0'),
            create(32, L[0], num(8), 'X2'),
            store(num(0x100), name('X2')),
            ret(add(shl(name('X0'), num(16)), deref(index(L[0], num(9))))),
        ),
    ),
    # TST2: Package の Index に Store、RefOf と DerefOf、Local の写し
    device(
        'TST2',
        nm('_HID', string('AIOS0003')),
        nm('PKG0', package(num(1), string('two'), buf([3, 4]))),
        method(
            '_UID', 0,
            store(name('PKG0'), L[0]),
            store(num(0x2a), index(L[0], NUL)),
            store(deref(index(L[0], NUL)), L[1]),
            store(refof(name('PKG0')), L[2]),
            store(deref(index(deref(L[2]), num(2))), L[3]),
            store(num(5), index(name('PKG0'), NUL)),
            store(num(7), index(L[3], num(1))),
            add(L[1], deref(index(name('PKG0'), NUL)), L[4]),
            add(L[4], shl(deref(index(L[3], num(1))), num(8)), L[4]),
            add(L[4], shl(sizeof(deref(index(name('PKG0'), num(1)))), num(16)), L[4]),
            add(L[4], shl(deref(index(L[0], NUL)), num(24)), L[4]),
            add(L[4], shl(objtype(L[0]), num(32)), L[4]),
            ret(L[4]),
        ),
    ),
    # TST3: 文字の命令と、Concatenate の暗黙の変換
    device(
        'TST3',
        nm('_HID', string('AIOS0004')),
        method(
            '_UID', 0,
            store(concat(tohex(num(0x2a)), todec(num(1234))), L[0]),
            concat(L[0], mid(string('abcdef'), num(2), num(3)), L[0]),
            concat(L[0], tostring(buf(b'xy\x00z'), num((1 << 64) - 1)), L[0]),
            concat(L[0], concat(string('-'), num(0x2a)), L[0]),
            concat(L[0], concat(string('-'), buf([1, 0x2a])), L[0]),
            concat(L[0], concat(string('-'), tohex(buf([1, 0x2a]))), L[0]),
            concat(L[0], concat(string('-'), todec(buf([1, 0x2a]))), L[0]),
            ret(L[0]),
        ),
        method('_STR', 0, ret(unicode('aml test'))),
    ),
    # TST4: While で Index に書き、Package の Index に Increment、CreateQWordField、ObjectType
    device(
        'TST4',
        nm('_HID', string('AIOS0005')),
        method(
            '_UID', 0,
            nm('BUF1', buf([], 16)),
            nm('PKG1', package(num(5), num(6))),
            store(NUL, L[0]),
            while_(lless(L[0], num(16)), store(L[0], index(name('BUF1'), L[0])), incr(L[0])),
            create(64, name('BUF1'), num(8), 'Q0'),
            incr(index(name('PKG1'), num(1))),
            store(add(shr(name('Q0'), num(32)), deref(index(name('PKG1'), num(1)))), L[1]),
            add(L[1], shl(objtype(name('Q0')), num(40)), L[1]),
            add(L[1], shl(objtype(name('BUF1')), num(36)), L[1]),
            ret(L[1]),
        ),
    ),
    # TST5: Device の中の静的な CreateDWordField (そのあとの名前も読む)
    device(
        'TST5',
        nm('SBF0', buf([1, 2, 3, 4, 5, 6, 7, 8])),
        create(32, name('SBF0'), num(4), 'SDW0'),
        nm('_HID', string('AIOS0006')),
        method('_UID', 0, store(num(0x11), name('SDW0')), ret(deref(index(name('SBF0'), num(4))))),
        method('_STA', 0, ret(band(name('SDW0'), num(0x0f)))),
    ),
    # TST6: しくじるもの (Buffer の Index の参照は数でないので Increment できない: ACPICA の AE_AML_OPERAND_TYPE) と、
    # Buffer でなく文字を返す _STR
    device(
        'TST6',
        nm('_HID', string('AIOS0007')),
        method('_UID', 0, nm('BUF2', buf([1, 2])), incr(index(name('BUF2'), NUL)), ret(num(1))),
        method('_STR', 0, ret(string('str'))),
    ),
    # TST7: Device の中にじかに書かれた If / Else と Store (読みながら動かす: Windows を見て決める BIOS の形)
    device(
        'TST7',
        nm('_HID', string('AIOS0008')),
        nm('MLC0', num(0)),
        if_(
            op([0x5b, 0x12], name('\\_OSI'), NUL),
            if_(osi('Windows 2015'), store(num(0x70), name('MLC0'))),
            if_(osi('Linux'), store(num(0x71), name('MLC0'))),
        ),
        nm('MLC1', num(0)),
        if_(op(0x93, name('MLC0'), num(0)), store(num(1), name('MLC1'))),
        else_(store(num(2), name('MLC1')), device('SUB0', nm('_HID', string('AIOS0009')), nm('_UID', num(9)))),
        method(
            '_UID', 0,
            store(name('MLC0'), L[0]),
            add(L[0], shl(name('MLC1'), num(8)), L[0]),
            if_(osi('Windows 2022'), add(L[0], num(0x10000), L[0])),
            if_(osi('Processor Aggregator Device'), add(L[0], num(0x20000), L[0])),
            if_(osi('3.0 _SCP Extensions'), add(L[0], num(0x40000), L[0])),
            if_(osi('Windows 3000'), add(L[0], num(0x80000), L[0])),
            add(L[0], shl(name('\\_REV'), num(20)), L[0]),
            ret(L[0]),
        ),
        nm('_STR', unicode('osi')),
    ),
    # TST8: 番地が名前の OperationRegion (ID のレジスタ) と、Arg の番地でメソッドの中に作るもの (2 度)、Alias
    device(
        'TST8',
        nm('_HID', string('*aios000a')),
        nm('_CID', string('aios00ff')),
        nm('REGB', num(REGS)),
        region('RGN0', name('REGB'), num(0x1000)),
        field('RGN0', 3, *([(None, IDS[0] * 8)] if IDS[0] else []), ('PID0', 8), (None, (IDS[1] - IDS[0] - 1) * 8), ('PID1', 8)),
        op(0x06, name('PID1'), name('ALI1')),
        method('RD32', 1, region('RGN1', A[0], num(4)), field('RGN1', 3, ('VAL0', 32)), ret(name('VAL0'))),
        method(
            '_UID', 0,
            store(name('RD32') + num(REGS + IDS[2] // 4 * 4), L[0]),
            add(L[0], shl(name('RD32') + num(REGS + IDS[3] // 4 * 4), num(8)), L[0]),
            add(L[0], shl(name('PID0'), num(16)), L[0]),
            add(L[0], shl(name('ALI1'), num(24)), L[0]),
            ret(L[0]),
        ),
    ),
    # TST9: IndexField (fw_cfg: 番号 0 の署名の 1 バイトめは 'Q') と、Sleep のあいだに Timer が進むか
    device(
        'TST9',
        nm('_HID', string('AIOS000B')),
        FWCFG,
        indexfield('FSEL', 'FDAT', 1, ('SIG0', 8), ('SIG1', 8)),
        method(
            '_UID', 0,
            store(TIMER, L[0]),
            op([0x5b, 0x22], num(20)),
            store(op(0x74, TIMER, L[0], NUL), L[1]),
            store(name('SIG0'), L[2]),
            if_(lgreater(L[1], num(199999)), add(L[2], num(0x100), L[2])),
            if_(lless(L[1], num(5000000)), add(L[2], num(0x200), L[2])),
            add(L[2], shl(name('SIG1'), num(16)), L[2]),
            ret(L[2]),
        ),
    ),
    # TSTA: _STA が 0 の装置とその子: 名前はあるが、modalias は空 (子は自分の _STA で) で、platform の装置にならない
    device(
        'TSTA',
        nm('_HID', string('AIOS000C')),
        nm('_STA', num(0)),
        device('SUB1', nm('_HID', string('AIOS000D')), nm('_UID', num(1))),
    ),
)

open(sys.argv[1], 'wb').write(ssdt(aml))
