# QEMU のキーボードの明かり (LED) を、VNC の口から見る (x86-usb.py と x86-boot.py が使う)。QEMU には -vnc unix:PATH を
import socket
import threading
import time

LED = (-261).to_bytes(4, "big", signed=True)


def watch(path):
    """path の VNC につなぐ。LED のようす (1 ScrollLock、2 NumLock、4 CapsLock の和) が、はじめと、変わるたびに、答えのリストに足される"""
    seen = []
    threading.Thread(target=leds, args=(path, seen), daemon=True).start()
    return seen


def leds(path, seen):
    """QEMU の VNC (path) につないで、キーボードの LED のようすが変わるたびに seen へ"""
    s = socket.socket(socket.AF_UNIX)
    for _ in range(100):
        try:
            s.connect(path)
            break
        except OSError:
            time.sleep(0.1)
    f = s.makefile("rwb", buffering=0)

    def get(n):
        b = b""
        while len(b) < n:
            c = f.read(n - len(b))
            if not c:
                raise EOFError
            b += c
        return b
    try:
        f.write(get(12))
        get(get(1)[0])
        f.write(b"\x01")
        get(4)
        f.write(b"\x01")
        get(int.from_bytes(get(24)[20:], "big"))
        # SetEncodings: QEMU の LED state (-261) だけ。画面はたのまない
        f.write(b"\x02\0\0\x01" + LED)
        while True:
            # FramebufferUpdate の中の、LED state の四角
            if get(4)[:1] == b"\0" and get(12)[8:] == LED:
                seen.append(get(1)[0])
    except (EOFError, OSError):
        pass
