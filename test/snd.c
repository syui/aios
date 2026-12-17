// 音の口 (/dev/snd) を、alsa-lib なしで、じかに使う (test/snd.py が動かす)
//   snd DEV HZ MS rw|mmap|pause|small   DEV (例 /dev/snd/pcmC0D0p) で HZ の正弦波を MS ミリ秒鳴らす
// 答えは 1 行 (形、鳴らすのにかかった ms、アンダーランの数)。決まりと違えば FAIL の行を出して 1 で終わる
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <math.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <sound/asound.h>

static int bad;
#define CHECK(x, ...) do { if (!(x)) { printf("FAIL "); printf(__VA_ARGS__); printf(" (%s)\n", strerror(errno)); bad++; } } while (0)

static struct snd_interval *iv(struct snd_pcm_hw_params *p, int k) { return &p->intervals[k - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL]; }

static void any(struct snd_pcm_hw_params *p) {
  memset(p, 0, sizeof *p);
  memset(p->masks, 0xff, sizeof p->masks);
  for (int k = SNDRV_PCM_HW_PARAM_FIRST_INTERVAL; k <= SNDRV_PCM_HW_PARAM_LAST_INTERVAL; k++) iv(p, k)->max = UINT_MAX;
  p->rmask = ~0u;
}

static void mask(struct snd_pcm_hw_params *p, int k, int v) {
  struct snd_mask *m = &p->masks[k - SNDRV_PCM_HW_PARAM_FIRST_MASK];
  memset(m, 0, sizeof *m);
  m->bits[v >> 5] = 1u << (v & 31);
  p->rmask |= 1u << k;
}

static void set(struct snd_pcm_hw_params *p, int k, unsigned v) {
  struct snd_interval *i = iv(p, k);
  memset(i, 0, sizeof *i);
  i->min = i->max = v;
  i->integer = 1;
  p->rmask |= 1u << k;
}

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

int main(int c, char **v) {
  if (c < 5) return 2;
  const char *mode = v[4];
  double hz = atof(v[2]);
  long ms = atol(v[3]);
  int mm = !strcmp(mode, "mmap"), rate = 48000;
  int fd = open(v[1], O_RDWR | O_CLOEXEC);
  if (fd < 0) { printf("FAIL open %s (%s)\n", v[1], strerror(errno)); return 1; }

  struct snd_pcm_hw_params p;
  any(&p);
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_HW_REFINE, &p), "refine any");
  CHECK(p.rmask == 0 && p.cmask != 0, "rmask %x cmask %x", p.rmask, p.cmask);
  mask(&p, SNDRV_PCM_HW_PARAM_ACCESS, mm ? SNDRV_PCM_ACCESS_MMAP_INTERLEAVED : SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  mask(&p, SNDRV_PCM_HW_PARAM_FORMAT, SNDRV_PCM_FORMAT_S16_LE);
  set(&p, SNDRV_PCM_HW_PARAM_CHANNELS, 2);
  set(&p, SNDRV_PCM_HW_PARAM_RATE, rate);
  set(&p, SNDRV_PCM_HW_PARAM_PERIOD_SIZE, 1024);
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_HW_REFINE, &p), "refine");
  // 1024 フレームは 21333.33… µs: 端を含まない (21333, 21334)
  struct snd_interval *t = iv(&p, SNDRV_PCM_HW_PARAM_PERIOD_TIME);
  CHECK(t->min == 21333 && t->max == 21334 && t->openmin && t->openmax && !t->integer, "period time %u %u open %u %u", t->min, t->max, t->openmin, t->openmax);
  set(&p, SNDRV_PCM_HW_PARAM_BUFFER_SIZE, 8192);
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &p), "hw_params");
  CHECK(iv(&p, SNDRV_PCM_HW_PARAM_PERIODS)->min == 8, "periods %u", iv(&p, SNDRV_PCM_HW_PARAM_PERIODS)->min);

  struct snd_pcm_sw_params s = { .tstamp_mode = SNDRV_PCM_TSTAMP_ENABLE, .period_step = 1, .avail_min = 1024, .start_threshold = 8192, .stop_threshold = 8192, .proto = SNDRV_PCM_VERSION, .tstamp_type = SNDRV_PCM_TSTAMP_TYPE_MONOTONIC };
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SW_PARAMS, &s), "sw_params");
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_PREPARE), "prepare");
  // 音がないうちは始められない
  errno = 0;
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_START) < 0 && errno == EPIPE, "start without sound");

  short *ring = mm ? mmap(0, 8192 * 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, SNDRV_PCM_MMAP_OFFSET_DATA) : 0;
  CHECK(!mm || ring != MAP_FAILED, "mmap");
  long total = rate * ms / 1000, at = 0, xruns = 0, paused = 0;
  short buf[1024 * 2];
  double t0 = now(), hold = 0;
  while (at < total && !bad) {
    long n = total - at < 1024 ? total - at : 1024;
    for (long i = 0; i < n; i++) buf[2 * i] = buf[2 * i + 1] = 16000 * sin(2 * M_PI * hz * (at + i) / rate);
    if (mm) {
      struct snd_pcm_sync_ptr y = { .flags = SNDRV_PCM_SYNC_PTR_HWSYNC | SNDRV_PCM_SYNC_PTR_APPL | SNDRV_PCM_SYNC_PTR_AVAIL_MIN };
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SYNC_PTR, &y), "sync_ptr");
      if (y.s.status.hw_ptr + 8192 - at < n) {
        struct pollfd q = { fd, POLLOUT, 0 };
        CHECK(poll(&q, 1, 1000) == 1, "poll");
        continue;
      }
      for (long i = 0; i < n; i++) memcpy(ring + (at + i) % 8192 * 2, buf + 2 * i, 4);
      y.flags = 0;
      y.c.control.appl_ptr = at + n;
      y.c.control.avail_min = 1024;
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SYNC_PTR, &y), "sync_ptr appl");
      if (y.s.status.state == SNDRV_PCM_STATE_PREPARED && at + n == 8192) CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_START), "start");
    } else {
      struct snd_xferi x = { 0, buf, n };
      if (ioctl(fd, SNDRV_PCM_IOCTL_WRITEI_FRAMES, &x) < 0) {
        if (errno != EPIPE) { CHECK(0, "writei"); break; }
        xruns++;
        CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_PREPARE), "prepare after xrun");
        continue;
      }
      CHECK(x.result == n, "writei %ld of %ld", (long)x.result, n);
    }
    at += n;
    if (!strcmp(mode, "pause") && !paused && at > total / 2) {
      struct snd_pcm_sync_ptr a = { .flags = SNDRV_PCM_SYNC_PTR_HWSYNC | SNDRV_PCM_SYNC_PTR_APPL | SNDRV_PCM_SYNC_PTR_AVAIL_MIN }, b = a;
      double h0 = now();
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_PAUSE, 1), "pause");
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SYNC_PTR, &a) && a.s.status.state == SNDRV_PCM_STATE_PAUSED, "state %d", a.s.status.state);
      usleep(300000);
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SYNC_PTR, &b) && a.s.status.hw_ptr == b.s.status.hw_ptr, "moved while paused: %lu %lu", (long)a.s.status.hw_ptr, (long)b.s.status.hw_ptr);
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_PAUSE, 0), "resume");
      hold = now() - h0;
      paused = 1;
    }
  }
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_DRAIN), "drain");
  double took = now() - t0 - hold;
  // 鳴らしおわるまで返らず、止まったままにもならない
  CHECK(took > ms * 0.93 && took < ms * 1.1 + 60, "took %.0f ms", took);
  CHECK(!xruns, "%ld underruns", xruns);
  printf("%s %s %ld ms in %.0f ms, %ld underruns\n", bad ? "FAIL" : "ok", mode, ms, took, xruns);
  return bad != 0;
}
