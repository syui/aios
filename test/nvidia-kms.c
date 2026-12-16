// NVIDIA の GPU の画面 (/dev/dri/card0 の KMS) を、Linux の nvidia-drm とくらべるために、同じ形で書き出す。
//   nvidia-kms list     つながるもの (connector、encoder、crtc、plane) とプロパティ。番号は出さない (Linux は作った順でかわる)
//   nvidia-kms show     つながっているモニタに絵を出して、GPU がモニタへ送った絵の CRC を読む (モニタの中身は見なくてよい)
//   nvidia-kms hold N   はじめの絵を N 秒出したままにする (目で見るため)
//   nvidia-kms watch N  ほかのプログラム (aiwm など) が出している絵の CRC を N 秒見て、出てきた順に書く。はじめと終わりに plane も
//   nvidia-kms shot F   出している plane の中身を F に書く (test/nvidia-shot.py が重ねて PNG にする。root で)
// watch と shot のほかは、モニタを使うので、ほかに card0 の master がいないときに。gcc -O2 -static -o nvidia-kms test/nvidia-kms.c
#include <drm/drm.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_mode.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define P(x) ((uint64_t)(uintptr_t)(x))
struct crc { uint32_t value; uint8_t ok, pad0; uint16_t pad1; };
struct crc_v2 { uint32_t crtc; struct crc c[3]; };
#define GET_CRTC_CRC32_V2 _IOWR('d', 0x40 + 0x0c, struct crc_v2)

struct dev_info { uint32_t gpu, mig, primary, alloc, kind, gen, sector, sync_fd, semsurf; };
#define GET_DEV_INFO _IOWR('d', 0x40 + 0x03, struct dev_info)

static int fd, bad;
static uint32_t conns[16], crtcs[8], encs[16], planes[32];
static int nconn, ncrtc, nenc, nplane;

static int io(unsigned long r, void *a) {
  int x;
  do x = ioctl(fd, r, a); while (x < 0 && (errno == EINTR || errno == EAGAIN));
  return x < 0 ? -errno : x;
}
static void want(const char *what, int r) {
  if (r) printf("%s: %s\n", what, strerror(-r)), bad++;
}
static uint64_t hash(const void *p, size_t n) {
  uint64_t h = 0xcbf29ce484222325;
  for (size_t i = 0; i < n; i++) h = (h ^ ((const uint8_t *)p)[i]) * 0x100000001b3;
  return h;
}

struct prop { uint32_t id, flags; char name[33]; uint64_t value; };
static int props(uint32_t obj, uint32_t type, struct prop *out, int max) {
  uint32_t ids[128];
  uint64_t vals[128];
  struct drm_mode_obj_get_properties g = {P(ids), P(vals), 128, obj, type};
  if (io(DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &g)) return 0;
  int n = 0;
  for (unsigned i = 0; i < g.count_props && i < 128 && n < max; i++) {
    struct drm_mode_get_property p = {.prop_id = ids[i]};
    if (io(DRM_IOCTL_MODE_GETPROPERTY, &p)) continue;
    out[n].id = ids[i], out[n].flags = p.flags, out[n].value = vals[i];
    snprintf(out[n].name, 33, "%.32s", p.name);
    n++;
  }
  return n;
}
static uint32_t prop_id(uint32_t obj, uint32_t type, const char *name) {
  struct prop p[128];
  int n = props(obj, type, p, 128);
  for (int i = 0; i < n; i++)
    if (!strcmp(p[i].name, name)) return p[i].id;
  return 0;
}
static uint64_t prop_val(uint32_t obj, uint32_t type, const char *name) {
  struct prop p[128];
  int n = props(obj, type, p, 128);
  for (int i = 0; i < n; i++)
    if (!strcmp(p[i].name, name)) return p[i].value;
  return ~0ull;
}
static int at(uint32_t *a, int n, uint32_t id) {
  for (int i = 0; i < n; i++)
    if (a[i] == id) return i;
  return -1;
}

static void print_props(uint32_t obj, uint32_t type) {
  struct prop p[128];
  int n = props(obj, type, p, 128);
  for (int i = 0; i < n; i++) {
    uint64_t vals[64];
    struct drm_mode_property_enum en[64];
    struct drm_mode_get_property g = {.values_ptr = P(vals), .enum_blob_ptr = P(en), .prop_id = p[i].id, .count_values = 64, .count_enum_blobs = 64};
    io(DRM_IOCTL_MODE_GETPROPERTY, &g);
    printf("    %s flags %x", p[i].name, p[i].flags & 0x7fffffff);
    uint32_t ext = p[i].flags & DRM_MODE_PROP_EXTENDED_TYPE;
    if (p[i].flags & (DRM_MODE_PROP_ENUM | DRM_MODE_PROP_BITMASK)) {
      for (unsigned k = 0; k < g.count_enum_blobs; k++) printf(" %s=%llu", en[k].name, (unsigned long long)en[k].value);
    } else if (!(p[i].flags & DRM_MODE_PROP_BLOB)) {
      for (unsigned k = 0; k < g.count_values; k++) printf(" %llx", (unsigned long long)vals[k]);
    }
    // 番号 (framebuffer、CRTC、blob) は値を出さない。blob は長さと中身のハッシュ
    if (p[i].flags & DRM_MODE_PROP_BLOB) {
      struct drm_mode_get_blob b = {.blob_id = p[i].value};
      if (!p[i].value) printf(" : none");
      else if (io(DRM_IOCTL_MODE_GETPROPBLOB, &b)) printf(" : ?");
      else {
        uint8_t *d = malloc(b.length + 1);
        b.data = P(d);
        io(DRM_IOCTL_MODE_GETPROPBLOB, &b);
        printf(" : blob %u %016llx", b.length, (unsigned long long)hash(d, b.length));
        free(d);
      }
    } else if (ext == DRM_MODE_PROP_OBJECT) {
      printf(" : object%s", p[i].value ? "" : " none");
    } else printf(" : %llx", (unsigned long long)p[i].value);
    printf("\n");
  }
}

static void resources(void) {
  struct drm_mode_card_res r = {.crtc_id_ptr = P(crtcs), .connector_id_ptr = P(conns), .encoder_id_ptr = P(encs), .count_crtcs = 8, .count_connectors = 16, .count_encoders = 16};
  want("GETRESOURCES", io(DRM_IOCTL_MODE_GETRESOURCES, &r));
  ncrtc = r.count_crtcs, nconn = r.count_connectors, nenc = r.count_encoders;
  struct drm_mode_get_plane_res pr = {P(planes), 32};
  want("GETPLANERESOURCES", io(DRM_IOCTL_MODE_GETPLANERESOURCES, &pr));
  nplane = pr.count_planes;
}

struct conn { struct drm_mode_get_connector c; struct drm_mode_modeinfo m[128]; uint32_t enc[8]; };
static int connector(uint32_t id, struct conn *k) {
  memset(k, 0, sizeof *k);
  k->c = (struct drm_mode_get_connector){.connector_id = id};
  int e = io(DRM_IOCTL_MODE_GETCONNECTOR, &k->c); // モードを数えなおす (probe)
  if (e) return e;
  struct drm_mode_get_connector c = {.connector_id = id, .modes_ptr = P(k->m), .encoders_ptr = P(k->enc), .count_modes = 128, .count_encoders = 8};
  e = io(DRM_IOCTL_MODE_GETCONNECTOR, &c);
  k->c = c;
  return e;
}

static void list(void) {
  struct drm_mode_card_res r = {0};
  io(DRM_IOCTL_MODE_GETRESOURCES, &r);
  printf("size %ux%u .. %ux%u\n", r.min_width, r.min_height, r.max_width, r.max_height);
  for (uint64_t c = 1; c <= 0x15; c++) {
    struct drm_get_cap g = {c, 0};
    int e = io(DRM_IOCTL_GET_CAP, &g);
    if (e) printf("cap %llx: %s\n", (unsigned long long)c, strerror(-e));
    else printf("cap %llx: %llu\n", (unsigned long long)c, (unsigned long long)g.value);
  }
  struct dev_info d = {0};
  int de = io(GET_DEV_INFO, &d);
  fprintf(stderr, "gpu id %x\n", d.gpu);
  printf("dev info: %d mig %x primary %u alloc %u kind %u gen %u sector %u sync_fd %u semsurf %u\n", de, d.mig, d.primary, d.alloc, d.kind, d.gen, d.sector, d.sync_fd, d.semsurf);
  for (int i = 0; i < nenc; i++) {
    struct drm_mode_get_encoder e = {.encoder_id = encs[i]};
    io(DRM_IOCTL_MODE_GETENCODER, &e);
    printf("encoder %d: type %u crtcs %x clones %x\n", i, e.encoder_type, e.possible_crtcs, e.possible_clones);
  }
  static struct conn k;
  for (int i = 0; i < nconn; i++) {
    int e = connector(conns[i], &k);
    printf("connector %d: type %u-%u connection %u %ux%u mm subpixel %u encoders", i, k.c.connector_type, k.c.connector_type_id, k.c.connection, k.c.mm_width, k.c.mm_height, k.c.subpixel);
    for (unsigned j = 0; j < k.c.count_encoders; j++) printf(" %d", at(encs, nenc, k.enc[j]));
    printf("%s\n", e ? " ?" : "");
    for (unsigned j = 0; j < k.c.count_modes; j++) {
      struct drm_mode_modeinfo *m = &k.m[j];
      printf("  %s %u: %u %u %u %u %u %u %u %u %u %u flags %x type %x %u Hz\n", m->name, m->clock, m->hdisplay, m->hsync_start, m->hsync_end, m->htotal, m->hskew, m->vdisplay, m->vsync_start, m->vsync_end, m->vtotal, m->vscan, m->flags, m->type, m->vrefresh);
    }
    print_props(conns[i], DRM_MODE_OBJECT_CONNECTOR);
  }
  for (int i = 0; i < ncrtc; i++) {
    struct drm_mode_crtc c = {.crtc_id = crtcs[i]};
    io(DRM_IOCTL_MODE_GETCRTC, &c);
    printf("crtc %d: gamma %u\n", i, c.gamma_size);
    print_props(crtcs[i], DRM_MODE_OBJECT_CRTC);
  }
  for (int i = 0; i < nplane; i++) {
    uint32_t f[64];
    struct drm_mode_get_plane p = {.plane_id = planes[i], .format_type_ptr = P(f), .count_format_types = 64};
    io(DRM_IOCTL_MODE_GETPLANE, &p);
    printf("plane %d: crtcs %x formats", i, p.possible_crtcs);
    for (unsigned j = 0; j < p.count_format_types; j++) printf(" %.4s", (char *)&f[j]);
    printf("\n");
    print_props(planes[i], DRM_MODE_OBJECT_PLANE);
  }
}

// ---- 絵を出す ----
struct fb { uint32_t id, handle, pitch, w, h; uint64_t size; uint32_t *px; };
static struct fb fb_new(uint32_t w, uint32_t h, uint32_t format) {
  struct fb f = {.w = w, .h = h};
  struct drm_mode_create_dumb d = {.width = w, .height = h, .bpp = 32};
  want("CREATE_DUMB", io(DRM_IOCTL_MODE_CREATE_DUMB, &d));
  f.handle = d.handle, f.pitch = d.pitch, f.size = d.size;
  struct drm_mode_map_dumb m = {.handle = d.handle};
  want("MAP_DUMB", io(DRM_IOCTL_MODE_MAP_DUMB, &m));
  f.px = mmap(0, d.size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, m.offset);
  if (f.px == MAP_FAILED) printf("mmap: %s\n", strerror(errno)), exit(1);
  struct drm_mode_fb_cmd2 a = {.width = w, .height = h, .pixel_format = format, .handles = {d.handle}, .pitches = {d.pitch}};
  want("ADDFB2", io(DRM_IOCTL_MODE_ADDFB2, &a));
  f.id = a.fb_id;
  return f;
}
static void fb_free(struct fb *f) {
  munmap(f->px, f->size);
  want("RMFB", io(DRM_IOCTL_MODE_RMFB, &f->id));
  struct drm_mode_destroy_dumb d = {f->handle};
  want("DESTROY_DUMB", io(DRM_IOCTL_MODE_DESTROY_DUMB, &d));
}
// 色のならびと市松 (kind でかえる)。alpha つきは premultiplied
static void paint(struct fb *f, int kind) {
  for (uint32_t y = 0; y < f->h; y++)
    for (uint32_t x = 0; x < f->w; x++) {
      uint32_t r = x * 255 / f->w, g = y * 255 / f->h, b = (x / 32 + y / 32 + kind) & 1 ? 255 : 64, v;
      if (kind < 10) v = 0xff000000 | r << 16 | g << 8 | b;
      else { // まん中に穴、ふちは半分すける
        int in = x > f->w / 4 && x < f->w * 3 / 4 && y > f->h / 4 && y < f->h * 3 / 4;
        uint32_t al = in ? 0 : (x < 64 || y < 64) ? 128 : 255;
        v = al << 24 | (r * al / 255) << 16 | (g * al / 255) << 8 | b * al / 255;
      }
      f->px[y * (f->pitch / 4) + x] = v;
    }
}

static struct { uint32_t obj[128], prop[128]; uint64_t val[128]; int n; } req;
static void set(uint32_t obj, uint32_t type, const char *name, uint64_t v) {
  uint32_t id = prop_id(obj, type, name);
  if (!id) printf("no property %s\n", name), bad++;
  req.obj[req.n] = obj, req.prop[req.n] = id, req.val[req.n++] = v;
}
static int commit(uint32_t flags, uint64_t user) {
  uint32_t objs[128], cnt[128], pr[128];
  uint64_t v[128];
  int no = 0, np = 0;
  for (int i = 0; i < req.n; i++) {
    if (at(objs, no, req.obj[i]) >= 0) continue;
    objs[no] = req.obj[i], cnt[no] = 0;
    for (int j = i; j < req.n; j++)
      if (req.obj[j] == req.obj[i]) pr[np] = req.prop[j], v[np++] = req.val[j], cnt[no]++;
    no++;
  }
  struct drm_mode_atomic a = {.flags = flags, .count_objs = no, .objs_ptr = P(objs), .count_props_ptr = P(cnt), .props_ptr = P(pr), .prop_values_ptr = P(v), .user_data = user};
  req.n = 0;
  return io(DRM_IOCTL_MODE_ATOMIC, &a);
}
static void plane_set(uint32_t pl, uint32_t crtc, struct fb *f, int sx, int sy, int sw, int sh, int x, int y, int w, int h) {
  const uint32_t t = DRM_MODE_OBJECT_PLANE;
  set(pl, t, "FB_ID", f ? f->id : 0), set(pl, t, "CRTC_ID", f ? crtc : 0);
  set(pl, t, "SRC_X", (uint64_t)sx << 16), set(pl, t, "SRC_Y", (uint64_t)sy << 16), set(pl, t, "SRC_W", (uint64_t)sw << 16), set(pl, t, "SRC_H", (uint64_t)sh << 16);
  set(pl, t, "CRTC_X", x), set(pl, t, "CRTC_Y", y), set(pl, t, "CRTC_W", w), set(pl, t, "CRTC_H", h);
}
static int event(struct drm_event_vblank *e, int ms) {
  struct pollfd p = {fd, POLLIN, 0};
  if (poll(&p, 1, ms) <= 0) return -ETIME;
  return read(fd, e, sizeof *e) == sizeof *e ? 0 : -EIO;
}
static int add(uint32_t *s, int n, int max, uint32_t v) { // 小さい順に、同じものは 1 つに
  int i = 0;
  while (i < n && s[i] < v) i++;
  if ((i < n && s[i] == v) || n == max) return n;
  memmove(s + i + 1, s + i, (n - i) * sizeof *s);
  s[i] = v;
  return n + 1;
}
// 重ねた絵の CRC が落ちつくまで待って出す。走査 (モニタへ出ていく絵。出口の表やディザのあと) の CRC は、8 ビットで割り切れない
// 色があると、ディザの模様といっしょにフレームごとにかわる。読むフレームをずらして、出てきた値をみな出す。
// 線の形 (同期、音) でもかわる 3 つめは、wire の行に
static void crc(const char *what, uint32_t crtc) {
  struct crc_v2 a, b;
  int e = 0, same = 0, n = 0, m = 0;
  uint32_t scan[64], wire[64];
  memset(&a, 0, sizeof a);
  for (int i = 0; i < 60 && same < 3; i++) {
    usleep(40000);
    memset(&b, 0, sizeof b);
    b.crtc = crtc;
    e = io(GET_CRTC_CRC32_V2, &b);
    same = a.c[0].value == b.c[0].value && b.c[0].ok ? same + 1 : 0;
    a = b;
  }
  if (e) { printf("%s: %s\n", what, strerror(-e)); return; }
  for (int i = 0; i < (n > 1 ? 96 : 8); i++) {
    usleep(i % 4 * 17000 + i % 3 * 2000);
    if (io(GET_CRTC_CRC32_V2, &b)) continue;
    n = add(scan, n, 64, b.c[1].value), m = add(wire, m, 64, b.c[2].value);
  }
  printf("%s: %08x%s, scanned out as", what, a.c[0].value, same < 3 ? " (not steady)" : "");
  for (int i = 0; i < n && n <= 8; i++) printf(" %08x", scan[i]);
  if (n > 8) printf(" a new one for each frame (dithered)");
  printf("\nwire %s:", what);
  for (int i = 0; i < m && i < 8; i++) printf(" %08x", wire[i]);
  printf("%s\n", m > 8 ? " ..." : "");
}
static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

// モニタごとの CRTC と plane (primary、overlay、cursor)
struct head { uint32_t conn, crtc, pl[3], blob; struct drm_mode_modeinfo m; int ci; };
static struct head heads[8];
static int nhead;
static void find_heads(void) {
  static struct conn k;
  for (int i = 0; i < nconn && nhead < ncrtc; i++) {
    if (connector(conns[i], &k) || k.c.connection != 1 || !k.c.count_modes) continue;
    struct head *h = &heads[nhead];
    h->conn = conns[i], h->ci = i, h->crtc = crtcs[nhead], h->m = k.m[0];
    for (int j = 0; j < nplane; j++) {
      struct drm_mode_get_plane p = {.plane_id = planes[j]};
      io(DRM_IOCTL_MODE_GETPLANE, &p);
      uint64_t t = prop_val(planes[j], DRM_MODE_OBJECT_PLANE, "type");
      int slot = t == 1 ? 0 : t == 0 ? 1 : 2;
      if (p.possible_crtcs >> nhead & 1 && !h->pl[slot]) h->pl[slot] = planes[j];
    }
    struct drm_mode_create_blob b = {P(&h->m), sizeof h->m};
    want("CREATEPROPBLOB", io(DRM_IOCTL_MODE_CREATEPROPBLOB, &b));
    h->blob = b.blob_id;
    nhead++;
  }
}
static void mode_on(struct head *h) {
  set(h->crtc, DRM_MODE_OBJECT_CRTC, "MODE_ID", h->blob), set(h->crtc, DRM_MODE_OBJECT_CRTC, "ACTIVE", 1);
  set(h->conn, DRM_MODE_OBJECT_CONNECTOR, "CRTC_ID", h->crtc);
}
// ほかの CRTC と connector を切る (前に映していたもの)
static void all_off(void) {
  for (int i = 0; i < nplane; i++) set(planes[i], DRM_MODE_OBJECT_PLANE, "FB_ID", 0), set(planes[i], DRM_MODE_OBJECT_PLANE, "CRTC_ID", 0);
  for (int i = 0; i < nconn; i++) set(conns[i], DRM_MODE_OBJECT_CONNECTOR, "CRTC_ID", 0);
  for (int i = 0; i < ncrtc; i++) set(crtcs[i], DRM_MODE_OBJECT_CRTC, "ACTIVE", 0), set(crtcs[i], DRM_MODE_OBJECT_CRTC, "MODE_ID", 0);
  want("all off", commit(DRM_MODE_ATOMIC_ALLOW_MODESET, 0));
}

static double flips(struct head *h, struct fb *a, struct fb *b, int n, int legacy) {
  struct drm_event_vblank e, first = {0};
  double t0 = 0, off = 0;
  for (int i = 0; i < n; i++) {
    struct fb *f = i & 1 ? a : b;
    int r;
    if (legacy) {
      struct drm_mode_crtc_page_flip p = {h->crtc, f->id, DRM_MODE_PAGE_FLIP_EVENT, 0, i};
      r = io(DRM_IOCTL_MODE_PAGE_FLIP, &p);
    } else {
      set(h->pl[0], DRM_MODE_OBJECT_PLANE, "FB_ID", f->id);
      r = commit(DRM_MODE_PAGE_FLIP_EVENT | DRM_MODE_ATOMIC_NONBLOCK, i);
    }
    if (r) return printf("flip %d: %s\n", i, strerror(-r)), bad++, 0;
    if ((r = event(&e, 1000))) return printf("flip %d event: %s\n", i, strerror(-r)), bad++, 0;
    if (e.base.type != DRM_EVENT_FLIP_COMPLETE || e.user_data != (uint64_t)i || e.crtc_id != h->crtc) printf("flip %d: a wrong event\n", i), bad++;
    // できごとの時刻は、届いたときの CLOCK_MONOTONIC から離れていないこと
    double d = now() - (e.tv_sec + e.tv_usec / 1e6);
    if (d < 0) d = -d;
    if (d > off) off = d;
    if (!i) first = e, t0 = now();
  }
  printf("  flip events: %s, the number moves by %s\n", off < 0.02 ? "on time" : "off the clock", e.sequence - first.sequence == (uint32_t)n - 1 ? "one" : e.sequence == first.sequence ? "none" : "some");
  if (getenv("TIMES")) printf("time: last event at %u.%06u, now %.6f\n", e.tv_sec, e.tv_usec, now());
  return (n - 1) / (now() - t0);
}

static void show(int hold) {
  want("SET_MASTER", io(DRM_IOCTL_SET_MASTER, 0));
  find_heads();
  all_off();
  struct fb bg[8], bg2[8];
  for (int i = 0; i < nhead; i++) {
    struct head *h = &heads[i];
    int w = h->m.hdisplay, hh = h->m.vdisplay;
    bg[i] = fb_new(w, hh, DRM_FORMAT_XRGB8888), bg2[i] = fb_new(w, hh, DRM_FORMAT_XRGB8888);
    paint(&bg[i], i), paint(&bg2[i], i + 1);
    printf("head %d: connector %d, %s@%u\n", i, h->ci, h->m.name, h->m.vrefresh);
    mode_on(h), plane_set(h->pl[0], h->crtc, &bg[i], 0, 0, w, hh, 0, 0, w, hh);
    int r = commit(DRM_MODE_ATOMIC_TEST_ONLY, 0);
    printf("  a modeset without ALLOW_MODESET: %s\n", strerror(-r));
    mode_on(h), plane_set(h->pl[0], h->crtc, &bg[i], 0, 0, w, hh, 0, 0, w, hh);
    want("modeset", commit(DRM_MODE_ATOMIC_ALLOW_MODESET, 0));
    crc("  picture", h->crtc);
    if (hold) continue;
    set(h->pl[0], DRM_MODE_OBJECT_PLANE, "FB_ID", bg2[i].id);
    want("flip", commit(0, 0));
    crc("  flipped", h->crtc);
    // primary を小さく、ずらして
    plane_set(h->pl[0], h->crtc, &bg[i], 64, 32, 640, 480, 200, 100, 640, 480);
    want("small primary", commit(0, 0));
    crc("  small primary", h->crtc);
    // overlay: まん中に穴のある、すける絵を上に
    struct fb ov = fb_new(w, hh, DRM_FORMAT_ARGB8888), cu = fb_new(256, 256, DRM_FORMAT_ARGB8888);
    paint(&ov, 10), paint(&cu, 11);
    plane_set(h->pl[1], h->crtc, &ov, 0, 0, w, hh, 0, 0, w, hh);
    plane_set(h->pl[0], h->crtc, &bg[i], 0, 0, 800, 600, w / 4 + 10, hh / 4 + 10, 800, 600);
    want("overlay", commit(0, 0));
    crc("  overlay with a hole over a small primary", h->crtc);
    plane_set(h->pl[2], h->crtc, &cu, 0, 0, 256, 256, 300, 200, 256, 256);
    want("cursor", commit(0, 0));
    crc("  and a cursor", h->crtc);
    set(h->pl[2], DRM_MODE_OBJECT_PLANE, "CRTC_X", -100), set(h->pl[2], DRM_MODE_OBJECT_PLANE, "CRTC_Y", hh - 80);
    want("cursor move", commit(0, 0));
    crc("  a cursor past the edge", h->crtc);
    plane_set(h->pl[1], h->crtc, 0, 0, 0, 0, 0, 0, 0, 0, 0), plane_set(h->pl[2], h->crtc, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    // 2 倍に
    plane_set(h->pl[0], h->crtc, &bg[i], 0, 0, w / 2, hh / 2, 0, 0, w, hh);
    r = commit(DRM_MODE_ATOMIC_TEST_ONLY, 0);
    printf("  scaling: %s\n", strerror(-r));
    if (!r) {
      plane_set(h->pl[0], h->crtc, &bg[i], 0, 0, w / 2, hh / 2, 0, 0, w, hh);
      plane_set(h->pl[1], h->crtc, 0, 0, 0, 0, 0, 0, 0, 0, 0), plane_set(h->pl[2], h->crtc, 0, 0, 0, 0, 0, 0, 0, 0, 0);
      want("scaled", commit(0, 0));
      crc("  scaled", h->crtc);
    }
    plane_set(h->pl[0], h->crtc, &bg[i], 0, 0, w, hh, 0, 0, w, hh);
    plane_set(h->pl[1], h->crtc, 0, 0, 0, 0, 0, 0, 0, 0, 0), plane_set(h->pl[2], h->crtc, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    want("back", commit(0, 0));
    crc("  back", h->crtc);
    double f = flips(h, &bg[i], &bg2[i], 120, 0), g = flips(h, &bg[i], &bg2[i], 120, 1);
    int ok = f > h->m.vrefresh - 1.5 && f < h->m.vrefresh + 1.5 && g > h->m.vrefresh - 1.5 && g < h->m.vrefresh + 1.5;
    printf("  flips: %s\n", ok ? "one for each vblank" : "not with the monitor");
    if (!ok) printf("time: %.2f and %.2f flips a second\n", f, g);
    // DPMS
    set(h->crtc, DRM_MODE_OBJECT_CRTC, "ACTIVE", 0);
    want("off", commit(DRM_MODE_ATOMIC_ALLOW_MODESET, 0));
    set(h->crtc, DRM_MODE_OBJECT_CRTC, "ACTIVE", 1);
    want("on", commit(DRM_MODE_ATOMIC_ALLOW_MODESET, 0));
    set(h->pl[0], DRM_MODE_OBJECT_PLANE, "FB_ID", bg[i].id);
    want("flip", commit(0, 0));
    crc("  off and on", h->crtc);
    fb_free(&ov), fb_free(&cu);
  }
  for (int i = 0; i < nhead; i++) {
    char s[32];
    snprintf(s, sizeof s, "all at once, head %d", i);
    crc(s, heads[i].crtc);
  }
  fflush(stdout);
  if (hold) sleep(hold);
  for (int i = 0; i < nhead; i++) fb_free(&bg[i]), fb_free(&bg2[i]);
}

// 使っている plane: crtc と、どこに、どの形の framebuffer を
static void planes_now(void) {
  for (int i = 0; i < nplane; i++) {
    struct drm_mode_get_plane p = {.plane_id = planes[i]};
    uint64_t v[8];
    const char *n[8] = {"SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H"};
    if (io(DRM_IOCTL_MODE_GETPLANE, &p) || !p.fb_id) continue;
    for (int j = 0; j < 8; j++) v[j] = prop_val(planes[i], DRM_MODE_OBJECT_PLANE, n[j]);
    struct drm_mode_fb_cmd2 f = {.fb_id = p.fb_id};
    int e = io(DRM_IOCTL_MODE_GETFB2, &f);
    printf("plane %d: type %llu crtc %d src %llu,%llu %llux%llu dst %d,%d %llux%llu", i, (unsigned long long)prop_val(planes[i], DRM_MODE_OBJECT_PLANE, "type"), at(crtcs, ncrtc, p.crtc_id),
           (unsigned long long)v[0] >> 16, (unsigned long long)v[1] >> 16, (unsigned long long)v[2] >> 16, (unsigned long long)v[3] >> 16, (int)v[4], (int)v[5], (unsigned long long)v[6], (unsigned long long)v[7]);
    if (!e) printf(" fb %ux%u %.4s pitch %u modifier %llx", f.width, f.height, (char *)&f.pixel_format, f.pitches[0], (unsigned long long)f.modifier[0]);
    printf("\n");
  }
}

static void watch(double secs) {
  srand(time(0) ^ getpid());
  planes_now();
  double end = now() + secs;
  uint32_t last[8] = {0};
  int n[8] = {0}, reads = 0;
  while (now() < end) {
    for (int i = 0; i < ncrtc; i++) {
      struct drm_mode_crtc c = {.crtc_id = crtcs[i]};
      if (io(DRM_IOCTL_MODE_GETCRTC, &c) || !c.mode_valid) continue;
      struct crc_v2 v = {.crtc = crtcs[i]};
      if (io(GET_CRTC_CRC32_V2, &v) || !v.c[0].ok) continue;
      reads++;
      if (v.c[0].value == last[i] && n[i]) continue;
      last[i] = v.c[0].value;
      printf("crtc %d #%d %.3f: %08x %08x\n", i, n[i]++, now(), last[i], v.c[1].value); // 重ねた絵と、出ていく絵
    }
    // 1 回読むのに 2 フレームかかる。同じ側 (偶数番目だけなど) ばかり見ないように、ときどき 1 フレームずらす
    usleep(2000 + rand() % 2 * 16667);
  }
  planes_now();
  printf("%d reads\n", reads);
}

// plane ごとに: 1 行の説明と、framebuffer の中身そのまま (GPU のならびのまま)
static void shot(const char *file) {
  FILE *o = fopen(file, "w");
  if (!o) { perror(file); bad++; return; }
  for (int i = 0; i < nplane; i++) {
    struct drm_mode_get_plane p = {.plane_id = planes[i]};
    if (io(DRM_IOCTL_MODE_GETPLANE, &p) || !p.fb_id) continue;
    struct drm_mode_fb_cmd2 f = {.fb_id = p.fb_id};
    struct drm_mode_map_dumb m = {0};
    want("GETFB2", io(DRM_IOCTL_MODE_GETFB2, &f));
    m.handle = f.handles[0];
    if (!m.handle || io(DRM_IOCTL_MODE_MAP_DUMB, &m)) { printf("plane %d: cannot map\n", i), bad++; continue; }
    // block linear は、ブロックの高さ (8 行 x 2^n) にそろえてある
    uint32_t block = f.modifier[0] ? 8u << (f.modifier[0] & 15) : 1, rows = (f.height + block - 1) / block * block;
    size_t n = (size_t)f.pitches[0] * rows;
    uint8_t *x = mmap(0, n, PROT_READ, MAP_SHARED, fd, m.offset);
    if (x == MAP_FAILED) { perror("mmap"), bad++; continue; }
    long long v[8];
    const char *name[8] = {"SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H"};
    for (int j = 0; j < 8; j++) v[j] = (long long)prop_val(planes[i], DRM_MODE_OBJECT_PLANE, name[j]) >> (j < 4 ? 16 : 0);
    fprintf(o, "plane %llu crtc %d %.4s %u %u %u %llx %u", (unsigned long long)prop_val(planes[i], DRM_MODE_OBJECT_PLANE, "type"), at(crtcs, ncrtc, p.crtc_id), (char *)&f.pixel_format, f.width, f.height, f.pitches[0], (unsigned long long)f.modifier[0], rows);
    for (int j = 0; j < 8; j++) fprintf(o, " %lld", v[j]);
    fprintf(o, "\n");
    uint8_t *copy = malloc(n);
    memcpy(copy, x, n);
    fwrite(copy, 1, n, o);
    free(copy);
    munmap(x, n);
  }
  fclose(o);
}

int main(int c, char **v) {
  const char *dev = getenv("CARD") ?: "/dev/dri/card0";
  fd = open(dev, O_RDWR | O_CLOEXEC);
  if (fd < 0) return perror(dev), 1;
  char name[64] = "", date[64] = "", desc[64] = "";
  struct drm_version ver = {.name_len = 63, .name = name, .date_len = 63, .date = date, .desc_len = 63, .desc = desc};
  io(DRM_IOCTL_VERSION, &ver);
  printf("%s %d.%d.%d (%s) [%s]\n", name, ver.version_major, ver.version_minor, ver.version_patchlevel, desc, date);
  struct drm_set_client_cap u = {DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1}, a = {DRM_CLIENT_CAP_ATOMIC, 1};
  want("UNIVERSAL_PLANES", io(DRM_IOCTL_SET_CLIENT_CAP, &u));
  want("ATOMIC", io(DRM_IOCTL_SET_CLIENT_CAP, &a));
  resources();
  if (c > 1 && !strcmp(v[1], "show")) show(0);
  else if (c > 2 && !strcmp(v[1], "hold")) show(atoi(v[2]));
  else if (c > 2 && !strcmp(v[1], "watch")) watch(atof(v[2]));
  else if (c > 2 && !strcmp(v[1], "shot")) shot(v[2]);
  else list();
  printf("%d bad\n", bad);
  return bad != 0;
}
