#!/usr/bin/env python3
"""nvidia-kms shot が書いたもの (出している plane の中身) を、画面と同じ順に重ねて PNG にする。
  test/nvidia-shot.py SHOT OUT.png [CRTC]
NVIDIA の block linear (16Bx2) は、ふつうの行のならびにもどす。順番は primary、overlay、cursor。"""
import struct, sys, zlib


def planes(b):
    at = 0
    while at < len(b):
        end = b.index(b"\n", at)
        w = b[at:end].decode().split()
        kind, crtc, fmt, width, height, pitch, mod, rows = int(w[1]), int(w[3]), w[4], int(w[5]), int(w[6]), int(w[7]), int(w[8], 16), int(w[9])
        n = pitch * rows
        yield kind, crtc, fmt, width, height, pitch, mod, rows, [int(x) for x in w[10:18]], b[end + 1 : end + 1 + n]
        at = end + 1 + n


def gob_order(i):
    """GOB (64 バイト x 8 行) の中の、16 バイトのかたまり i の場所 (バイト, 行)"""
    y0, y1, x4, y2, x5 = i & 1, i >> 1 & 1, i >> 2 & 1, i >> 3 & 1, i >> 4
    return x4 * 16 + x5 * 32, y0 + y1 * 2 + y2 * 4


def linear(data, pitch, rows, mod):
    if not mod:
        return data
    block = 8 << (mod & 15)
    out = bytearray(len(data))
    at = 0
    for by in range(0, rows, block):
        for x in range(0, pitch, 64):
            for y in range(by, by + block, 8):
                for i in range(32):
                    dx, dy = gob_order(i)
                    o = (y + dy) * pitch + x + dx
                    out[o : o + 16] = data[at : at + 16]
                    at += 16
    return bytes(out)


def from10(row, alpha):
    """10 ビットの色 (XR30、XB30 など: 下から 10、10、10、2) を、8 ビットの 4 つ組に (ならびは XR24、XB24 と同じに)"""
    out = bytearray(len(row))
    for x, (v,) in enumerate(struct.iter_unpack("<I", row)):
        out[x * 4 : x * 4 + 4] = bytes((v >> 2 & 255, v >> 12 & 255, v >> 22 & 255, (v >> 30) * 85 if alpha else 255))
    return bytes(out)


def main():
    b = open(sys.argv[1], "rb").read()
    all_ = list(planes(b))
    crtc = int(sys.argv[3]) if len(sys.argv) > 3 else all_[0][1]
    # type: 1 primary、0 overlay、2 cursor
    order = sorted((p for p in all_ if p[1] == crtc), key=lambda p: {1: 0, 0: 1, 2: 2}[p[0]])
    w = max(p[8][4] + p[8][6] for p in order if p[0] != 2)
    h = max(p[8][5] + p[8][7] for p in order if p[0] != 2)
    px = [bytearray(w * 3) for _ in range(h)]
    for kind, _, fmt, fw, fh, pitch, mod, rows, (sx, sy, sw, sh, cx, cy, cw, ch), data in order:
        print(f"type {kind} {fmt} {fw}x{fh} modifier {mod:x} src {sx},{sy} {sw}x{sh} dst {cx},{cy} {cw}x{ch}")
        d = linear(data, pitch, rows, mod)
        alpha, swap = fmt[0] == "A", fmt[1] == "B"
        for y in range(ch):
            if not 0 <= cy + y < h:
                continue
            row = d[(sy + y) * pitch + sx * 4 : (sy + y) * pitch + (sx + cw) * 4]
            if fmt[2:] == "30":
                row = from10(row, alpha)
            o = px[cy + y]
            if not alpha and cx >= 0 and cx + cw <= w:
                r, g, bl = row[2::4], row[1::4], row[0::4]
                if swap:
                    r, bl = bl, r
                o[cx * 3 : (cx + cw) * 3 : 3], o[cx * 3 + 1 : (cx + cw) * 3 : 3], o[cx * 3 + 2 : (cx + cw) * 3 : 3] = r, g, bl
                continue
            for x in range(cw):
                if not 0 <= cx + x < w:
                    continue
                c = row[x * 4 : x * 4 + 4]
                a = c[3] if alpha else 255
                if a:
                    i = (cx + x) * 3
                    v = (c[0], c[1], c[2]) if swap else (c[2], c[1], c[0])
                    for k in range(3):
                        o[i + k] = min(255, v[k] + o[i + k] * (255 - a) // 255)
    raw = b"".join(b"\0" + bytes(r) for r in px)
    part = lambda t, c: struct.pack(">I", len(c)) + t + c + struct.pack(">I", zlib.crc32(t + c))
    open(sys.argv[2], "wb").write(b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(raw)) + part(b"IEND", b""))


main()
