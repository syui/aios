// 端末の設定を速さの数もいっしょに読み書きする TCGETS2、TCSETS2、TCSETSW2、TCSETSF2 (カーネル: tty.rs。Linux の
// tty_ioctl.c の set_termios)。glibc は 2.42 から tcgetattr も isatty もこれだけを使う。
//   - はじめの速さは 38400。古い TCGETS と同じ設定が見える (36 バイトしか書かない)
//   - c_cflag が B115200 なら数は 115200 になる (渡した数は見ない)。BOTHER なら渡した数のまま
//   - 入力の速さは、c_cflag の上のところ (IBSHIFT) が 0 なら出力と同じ
//   - 古い TCSETS で BOTHER のままにすると、数は前のまま
//   - TCSETSF2 は読んでいない入力を捨てる。端末でなければ ENOTTY、悪い番地は EFAULT
// (cc -O2 -static -o termios2 test/termios2.c。手本の Linux で 0 failed)
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

struct t1 { unsigned i, o, c, l; unsigned char line, cc[19]; };
struct t2 { struct t1 t; unsigned is, os; };
#define GET 0x5401
#define SET 0x5402
#define GET2 0x802c542aul
#define SET2 0x402c542bul
#define SETW2 0x402c542cul
#define SETF2 0x402c542dul
#define CB 0010017u
#define OTHER 0010000u
#define B115 0010002u

static int bad;
static void ck(const char *what, long got, long want) {
  if (got != want) {
    printf("FAIL %s: %ld, not %ld\n", what, got, want);
    bad++;
  }
}

static long io(int fd, unsigned long req, void *p) { return ioctl(fd, req, p) < 0 ? -errno : 0; }

int main(void) {
  int m = open("/dev/ptmx", O_RDWR | O_NOCTTY), zero = 0, n = -1;
  ioctl(m, TIOCSPTLCK, &zero);
  ioctl(m, TIOCGPTN, &n);
  char name[32];
  snprintf(name, sizeof name, "/dev/pts/%d", n);
  int s = open(name, O_RDWR | O_NOCTTY);
  ck("open", m >= 0 && s >= 0, 1);

  struct { struct t2 t; unsigned char pad[8]; } a, b;
  memset(&a, 0xee, sizeof a);
  memset(&b, 0xee, sizeof b);
  ck("TCGETS", io(s, GET, &a), 0);
  ck("TCGETS writes 36 bytes", a.t.is, 0xeeeeeeeeu);
  ck("TCGETS2", io(s, GET2, &b), 0);
  ck("TCGETS2 writes 44 bytes", b.pad[0], 0xee);
  ck("same settings", memcmp(&a, &b, sizeof(struct t1)), 0);
  ck("first c_cflag speed", b.t.t.c & CB, 017);
  ck("first c_ispeed", b.t.is, 38400);
  ck("first c_ospeed", b.t.os, 38400);

  struct t2 t = b.t, g;
  t.t.c = (t.t.c & ~CB) | B115;
  t.is = t.os = 7;
  ck("TCSETS2 B115200", io(s, SET2, &t), 0);
  io(s, GET2, &g);
  ck("B115200 c_ispeed", g.is, 115200);
  ck("B115200 c_ospeed", g.os, 115200);

  t.t.c = (t.t.c & ~CB) | OTHER;
  t.is = 11111;
  t.os = 12345;
  ck("TCSETSW2 BOTHER", io(s, SETW2, &t), 0);
  io(s, GET2, &g);
  ck("BOTHER c_ospeed", g.os, 12345);
  ck("BOTHER c_ispeed (no input speed in c_cflag)", g.is, 12345);

  t.t.c |= OTHER << 16;
  ck("TCSETS2 BOTHER both", io(s, SET2, &t), 0);
  io(m, GET2, &g);
  ck("from the master: c_ospeed", g.os, 12345);
  ck("from the master: c_ispeed", g.is, 11111);

  struct t1 o = t.t;
  o.l &= ~8u;
  ck("TCSETS keeps the numbers", io(s, SET, &o), 0);
  io(s, GET2, &g);
  ck("kept c_ospeed", g.os, 12345);
  ck("kept c_ispeed", g.is, 11111);
  ck("ECHO off", g.t.l & 8, 0);

  t.t.c = (t.t.c & ~(CB | CB << 16)) | 017 | B115 << 16;
  ck("TCSETS2 split", io(s, SET2, &t), 0);
  io(s, GET2, &g);
  ck("split c_ospeed", g.os, 38400);
  ck("split c_ispeed", g.is, 115200);

  t = b.t;
  t.t.l &= ~(2u | 8u);
  t.t.cc[6] = 0;
  t.t.cc[5] = 0;
  io(s, SET2, &t);
  ck("write", write(m, "abc", 3), 3);
  usleep(50000);
  ck("TCSETS2 keeps the input", io(s, SET2, &t), 0);
  ioctl(s, FIONREAD, &n);
  ck("input kept", n, 3);
  ck("TCSETSF2", io(s, SETF2, &t), 0);
  ioctl(s, FIONREAD, &n);
  ck("input flushed", n, 0);

  int p[2];
  if (pipe(p))
    return 1;
  ck("a pipe", io(p[0], GET2, &g), -ENOTTY);
  ck("bad address", io(s, GET2, (void *)8), -EFAULT);
  ck("bad address to set", io(s, SET2, (void *)8), -EFAULT);
  ck("isatty", isatty(s), 1);
  printf("termios2: %d failed\n", bad);
  return bad != 0;
}
