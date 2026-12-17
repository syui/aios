#!/usr/bin/env python3
"""cef-shim (pkg/desktop/cef-shim) が、libcef.so のほしがる関数をみんな持っているか。
  test/cef-shim.py list LIBCEF LIBDIR > pkg/desktop/cef-shim/names   CEF の版が変わったとき、一覧を作りなおす
  test/cef-shim.py LIBCEF LIBCEF-SHIM.so                             一覧と版がそろっているかを見る
LIBDIR は、身代わりにする本物のライブラリ (Arch のもの) を置いたところ: どの関数がどれのものかを知るためだけに使う"""
import os
import struct
import sys

names = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "pkg", "desktop", "cef-shim", "names")
LIBS = """libatk-1.0.so.0 libatk-bridge-2.0.so.0 libatspi.so.0 libcairo.so.2 libdbus-1.so.3 libgio-2.0.so.0 libglib-2.0.so.0
libgobject-2.0.so.0 libnspr4.so libnss3.so libnssutil3.so libpango-1.0.so.0 libsmime3.so libudev.so.1 libXcomposite.so.1
libXdamage.so.1 libXfixes.so.3 libXrandr.so.2""".split()


class Elf:
    def __init__(self, path):
        self.f = open(path, "rb")
        h = self.f.read(64)
        ph, n = struct.unpack("<Q", h[32:40])[0], struct.unpack("<H", h[56:58])[0]
        self.seg = [struct.unpack("<IIQQQQQQ", self.at(ph + i * 56, 56)) for i in range(n)]
        dyn = next(s for s in self.seg if s[0] == 2)
        pairs = [struct.unpack("<QQ", self.at(dyn[2] + i, 16)) for i in range(0, dyn[5], 16)]
        self.dyn = dict(reversed(pairs))
        self.str = self.at(self.off(self.dyn[5]), self.dyn[10])
        self.need = [self.name(v) for t, v in pairs if t == 1]

    def at(self, off, n):
        self.f.seek(off)
        return self.f.read(n)

    def off(self, va):
        return next(o + va - v for t, _, o, v, _, size, _, _ in self.seg if t == 1 and v <= va < v + size)

    def name(self, o):
        return self.str[o : self.str.index(b"\0", o)].decode()

    def count(self):
        if 4 in self.dyn:
            return struct.unpack("<II", self.at(self.off(self.dyn[4]), 8))[1]
        at = self.off(self.dyn[0x6FFFFEF5])
        buckets, first, bloom, _ = struct.unpack("<IIII", self.at(at, 16))
        at += 16 + bloom * 8
        last = max(struct.unpack(f"<{buckets}I", self.at(at, 4 * buckets)))
        if last < first:
            return first
        at += 4 * buckets
        while not struct.unpack("<I", self.at(at + (last - first) * 4, 4))[0] & 1:
            last += 1
        return last + 1

    def versions(self):
        """番号 → 版の名前 (verneed と verdef)"""
        out = {}
        if 0x6FFFFFFE in self.dyn:
            at = self.off(self.dyn[0x6FFFFFFE])
            while True:
                _, n, _, aux, nxt = struct.unpack("<HHIII", self.at(at, 16))
                q = at + aux
                for _ in range(n):
                    _, _, other, nm, anext = struct.unpack("<IHHII", self.at(q, 16))
                    out[other] = self.name(nm)
                    q += anext
                if not nxt:
                    break
                at += nxt
        if 0x6FFFFFFC in self.dyn:
            at = self.off(self.dyn[0x6FFFFFFC])
            while True:
                _, flags, ndx, _, _, aux, nxt = struct.unpack("<HHHHIII", self.at(at, 20))
                if not flags & 1:
                    out[ndx] = self.name(struct.unpack("<II", self.at(at + aux, 8))[0])
                if not nxt:
                    break
                at += nxt
        return out

    def symbols(self):
        """(名前, 版か -, 自分が持っているか)"""
        n, ver = self.count(), self.versions()
        syms = self.at(self.off(self.dyn[6]), n * 24)
        vs = struct.unpack(f"<{n}H", self.at(self.off(self.dyn[0x6FFFFFF0]), 2 * n)) if 0x6FFFFFF0 in self.dyn else (1,) * n
        for i in range(n):
            nm, _, _, sec, _, _ = struct.unpack("<IBBHQQ", syms[i * 24 : i * 24 + 24])
            if nm:
                yield self.name(nm), ver.get(vs[i] & 0x7FFF, "-"), sec != 0


def main():
    if sys.argv[1] == "list":
        cef = Elf(sys.argv[2])
        has = {l: {n for n, _, d in Elf(os.path.join(sys.argv[3], l)).symbols() if d} for l in LIBS if l in cef.need}
        rows = []
        for n, v, d in cef.symbols():
            lib = None if d else next((l for l in cef.need if l in has and n in has[l]), None)
            if lib:
                rows.append((lib, v, n))
        print("\n".join(" ".join(r) for r in sorted(rows)))
        return 0
    cef, shim = Elf(sys.argv[1]), Elf(sys.argv[2])
    want = [l.split() for l in open(names)]
    mine = {(n, v) for n, v, d in shim.symbols() if d}
    asked = {(n, v) for n, v, d in cef.symbols() if not d}
    bad = [f"{l} {n} {v}: cef-shim にない" for l, v, n in want if (n, v) not in mine]
    bad += [f"{l} {n} {v}: libcef.so は使わない (一覧が古い)" for l, v, n in want if (n, v) not in asked]
    bad += [f"{l}: libcef.so は要らない" for l in LIBS if l not in cef.need]
    print("\n".join(bad + [f"cef-shim: {len(want)} functions of {len({w[0] for w in want})} libraries, {len(bad)} failed"]))
    return len(bad)


sys.exit(main())
