// ファームウェアの画面の DRM (kernel/src/drivers/gpu/simpledrm.rs) を、プログラムの側から: test/x86-simpledrm.py が UEFI の
// QEMU (画面は VGA) で動かす。card0 が simpledrm でなければ何もしない。1 行に ok NAME か FAIL NAME
//   simpledrm check    番号と力 (GETRESOURCES、GETCONNECTOR、plane、カーソルと render の口のないこと)、断るもの
//   simpledrm show     SETCRTC で 4 色の絵を映して shown、改行をもらうたびに: DIRTYFB で四角 1 つだけ (dirty)、PAGE_FLIP と
//                      そのできごと (flipped)、RMFB (blank)、おわり
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define IOWR(nr, sz) (3ul << 30 | (unsigned long)(sz) << 16 | 'd' << 8 | (nr))

struct modeinfo {
  uint32_t clock;
  uint16_t hdisplay, hsync_start, hsync_end, htotal, hskew, vdisplay, vsync_start, vsync_end, vtotal, vscan;
  uint32_t vrefresh, flags, type;
  char name[32];
};
struct card_res {
  uint64_t fbs, crtcs, connectors, encoders;
  uint32_t count_fbs, count_crtcs, count_connectors, count_encoders, min_width, max_width, min_height, max_height;
};
struct crtc {
  uint64_t connectors;
  uint32_t count, id, fb, x, y, gamma, valid;
  struct modeinfo mode;
};
struct connector {
  uint64_t encoders, modes, props, values;
  uint32_t count_modes, count_props, count_encoders, encoder, id, type, type_id, connection, mm_width, mm_height, subpixel, pad;
};
struct dumb {
  uint32_t height, width, bpp, flags, handle, pitch;
  uint64_t size;
};
struct fb2 {
  uint32_t id, width, height, format, flags, handles[4], pitches[4], offsets[4];
  uint64_t modifier[4];
};
struct plane {
  uint32_t id, crtc, fb, crtcs, gamma, count;
  uint64_t formats;
};

static int fd, bad;
static struct modeinfo mode;
static uint32_t crtc_id, conn_id;

static int call(int nr, void *a, int size) { return ioctl(fd, IOWR(nr, size), a) ? -errno : 0; }
#define CALL(nr, a) call(nr, &(a), sizeof(a))

static void ok(const char *name, int good) {
  printf("%s %s\n", good ? "ok" : "FAIL", name);
  fflush(stdout);
  bad += !good;
}

static int setup(void) {
  struct card_res r = {0};
  if (CALL(0xa0, r) || r.count_crtcs != 1 || r.count_connectors != 1)
    return -1;
  uint32_t enc, fb;
  r.crtcs = (uintptr_t)&crtc_id, r.connectors = (uintptr_t)&conn_id, r.encoders = (uintptr_t)&enc, r.fbs = (uintptr_t)&fb;
  if (CALL(0xa0, r))
    return -1;
  struct connector c = {.id = conn_id};
  if (CALL(0xa7, c) || c.count_modes != 1)
    return -1;
  c = (struct connector){.id = conn_id, .count_modes = 1, .modes = (uintptr_t)&mode};
  if (CALL(0xa7, c))
    return -1;
  printf("mode %s %u Hz, %ux%u mm, type %u-%u, framebuffers %ux%u to %ux%u\n", mode.name, mode.vrefresh, c.mm_width, c.mm_height, c.type, c.type_id, r.min_width,
         r.min_height, r.max_width, r.max_height);
  ok("connector", c.connection == 1 && c.type == 0 && c.type_id == 1 && mode.vrefresh == 60 && c.mm_width == mode.hdisplay * 254 / 960);
  ok("resources", r.min_width == mode.hdisplay && r.min_height == mode.vdisplay && r.max_width == 4096 && r.count_encoders == 1);
  return 0;
}

static uint32_t *map(uint32_t w, uint32_t h, uint32_t *handle, uint32_t *pitch) {
  struct dumb d = {.width = w, .height = h, .bpp = 32};
  if (CALL(0xb2, d))
    return 0;
  struct { uint32_t handle, pad; uint64_t offset; } m = {.handle = d.handle};
  if (CALL(0xb3, m))
    return 0;
  *handle = d.handle, *pitch = d.pitch;
  void *p = mmap(0, d.size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, m.offset);
  return p == MAP_FAILED ? 0 : p;
}

static int addfb(uint32_t w, uint32_t h, uint32_t handle, uint32_t pitch, uint32_t format, uint64_t modifier, uint32_t *id) {
  struct fb2 f = {.width = w, .height = h, .format = format, .flags = modifier == ~0ull ? 0 : 2, .handles = {handle}, .pitches = {pitch}};
  if (f.flags)
    f.modifier[0] = modifier;
  int r = CALL(0xb8, f);
  *id = f.id;
  return r;
}

#define XR24 0x34325258u

static int check(void) {
  struct { uint64_t cap, value; } cap = {3, 0};
  ok("depth 24", !CALL(0x0c, cap) && cap.value == 24);
  cap.cap = 4;
  ok("no shadow", !CALL(0x0c, cap) && cap.value == 0);
  struct stat st;
  ok("no render node", stat("/dev/dri/renderD128", &st) && errno == ENOENT && mknod("/dev/r", S_IFCHR | 0600, 226 << 8 | 128) == 0 && open("/dev/r", O_RDWR) < 0);
  unlink("/dev/r");
  struct { uint64_t cap, value; } client = {2, 1};
  ioctl(fd, 1ul << 30 | 16ul << 16 | 'd' << 8 | 0x0d, &client);
  uint32_t planes[4];
  struct { uint64_t ids; uint32_t count, pad; } pr = {(uintptr_t)planes, 4, 0};
  ok("one plane", !CALL(0xb5, pr) && pr.count == 1);
  uint32_t formats[8];
  struct plane p = {.id = planes[0], .count = 8, .formats = (uintptr_t)formats};
  ok("plane", !CALL(0xb6, p) && p.crtcs == 1 && p.count >= 1 && formats[p.count - 1] == XR24);
  uint32_t w = mode.hdisplay, h = mode.vdisplay, handle, pitch, id;
  uint32_t *m = map(w, h, &handle, &pitch);
  ok("dumb", m && pitch == w * 4 && !m[0] && !m[(uint64_t)w * h - 1]);
  ok("other formats are refused", addfb(w, h, handle, pitch, 0x36314752, ~0ull, &id) == -EINVAL);
  ok("smaller framebuffers are refused", addfb(w - 8, h, handle, pitch, XR24, ~0ull, &id) == -EINVAL);
  ok("the buffer must be large enough", addfb(w, h + 64, handle, pitch, XR24, ~0ull, &id) == -EINVAL);
  ok("linear", !addfb(w, h, handle, pitch, XR24, 0, &id));
  ok("tiled is refused", addfb(w, h, handle, pitch, XR24, 1ull << 56 | 1, &(uint32_t){0}) == -EINVAL);
  struct crtc c = {.id = crtc_id, .fb = id, .connectors = (uintptr_t)&conn_id, .count = 1, .valid = 1, .mode = mode};
  c.mode.hdisplay -= 8;
  ok("other modes are refused", CALL(0xa2, c) == -EINVAL);
  struct { uint32_t flags, crtc, x, y, w, h, handle; } cur = {1, crtc_id, 0, 0, 64, 64, handle};
  ok("no cursor", CALL(0xa3, cur) == -ENXIO);
  struct crtc now = {.id = crtc_id};
  ok("the console is shown", !CALL(0xa1, now) && now.fb && now.fb != id && now.valid);
  struct dumb big = {.width = 16384, .height = 16384, .bpp = 32};
  ok("too large a buffer is refused", CALL(0xb2, big) == -ENOMEM);
  return bad;
}

static void wait_line(void) {
  char c;
  while (read(0, &c, 1) == 1 && c != '\n' && c != '\r')
    ;
}

static int show(void) {
  uint32_t w = mode.hdisplay, h = mode.vdisplay, handle[2], pitch, id[2];
  uint32_t *m[2];
  for (int i = 0; i < 2; i++)
    if (!(m[i] = map(w, h, &handle[i], &pitch)) || addfb(w, h, handle[i], pitch, XR24, ~0ull, &id[i]))
      return 1;
  for (uint32_t y = 0; y < h; y++)
    for (uint32_t x = 0; x < w; x++) {
      m[0][y * w + x] = (y < h / 2 ? x < w / 2 ? 0xff0000 : 0x00ff00 : x < w / 2 ? 0x0000ff : 0xffffff);
      m[1][y * w + x] = (x & 0xff) << 16 | (y & 0xff) << 8 | 0x40;
    }
  struct crtc c = {.id = crtc_id, .fb = id[0], .connectors = (uintptr_t)&conn_id, .count = 1, .valid = 1, .mode = mode};
  int r = CALL(0xa2, c);
  printf("shown %d\n", r);
  fflush(stdout);
  wait_line();
  // ぜんぶ描きかえて、四角 1 つ (100, 50)-(300, 150) だけを知らせる
  for (uint64_t i = 0; i < (uint64_t)w * h; i++)
    m[0][i] = 0xff00ff;
  struct { uint16_t x1, y1, x2, y2; } clip = {100, 50, 300, 150};
  struct { uint32_t fb, flags, color, count; uint64_t clips; } d = {id[0], 0, 0, 1, (uintptr_t)&clip};
  r = CALL(0xb1, d);
  printf("dirty %d\n", r);
  fflush(stdout);
  wait_line();
  struct { uint32_t crtc, fb, flags, seq; uint64_t user; } f = {crtc_id, id[1], 1, 0, 42};
  r = CALL(0xb0, f);
  uint32_t e[8] = {0};
  int n = read(fd, e, sizeof(e));
  printf("flipped %d %d %d\n", r, n == 32 && e[0] == 2 && e[2] == 42, (int)e[1]);
  fflush(stdout);
  wait_line();
  r = call(0xaf, &id[1], 4);
  printf("blank %d\n", r);
  fflush(stdout);
  wait_line();
  return 0;
}

int main(int argc, char **argv) {
  struct { int v[3]; int pad; uint64_t nlen, name, dlen, date, slen, desc; } v = {0};
  char name[32] = "";
  fd = open("/dev/dri/card0", O_RDWR);
  v.nlen = sizeof(name) - 1, v.name = (uintptr_t)name;
  if (fd < 0 || CALL(0x00, v) || strcmp(name, "simpledrm")) {
    printf("simpledrm: no card (%s)\n", name);
    return 0;
  }
  if (setup()) {
    printf("FAIL setup\n");
    return 1;
  }
  int r = argc > 1 && !strcmp(argv[1], "show") ? show() : check();
  printf("simpledrm: %d failed\n", r);
  return r != 0;
}
