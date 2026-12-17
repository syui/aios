// いま鳴っている音を録る口 (/dev/snd/pcmC0D31c。kernel/src/sndmon.rs) を、alsa-lib なしで使う (test/snd.py が動かす)
//   sndmon rec DEV MS HZ1 HZ2 rw|mmap|slow|raw   MS ミリ秒録って、HZ1 と HZ2 の大きさ (0〜1) と、波のとびの数を言う
//                                                slow はためてから読む。raw は S16 のまま標準出力へ
//   sndmon play DEV HZ MS s16|s32|float RATE CH  その形で鳴らす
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

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void put(struct snd_pcm_hw_params *p, int k, unsigned v) {
  if (k <= SNDRV_PCM_HW_PARAM_LAST_MASK) {
    memset(&p->masks[k], 0, sizeof p->masks[k]);
    p->masks[k].bits[v >> 5] = 1u << (v & 31);
  } else {
    struct snd_interval *i = &p->intervals[k - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL];
    memset(i, 0, sizeof *i);
    i->min = i->max = v;
    i->integer = 1;
  }
  p->rmask |= 1u << k;
}

static int shape(const char *dev, int mm, int fmt, int rate, int ch, int period, int buffer, int start) {
  int fd = open(dev, O_RDWR | O_CLOEXEC);
  if (fd < 0) { printf("FAIL open %s (%s)\n", dev, strerror(errno)); exit(1); }
  struct snd_pcm_hw_params p;
  memset(&p, 0, sizeof p);
  memset(p.masks, 0xff, sizeof p.masks);
  for (int k = 0; k <= SNDRV_PCM_HW_PARAM_LAST_INTERVAL - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL; k++) p.intervals[k].max = UINT_MAX;
  p.rmask = ~0u;
  put(&p, SNDRV_PCM_HW_PARAM_ACCESS, mm ? SNDRV_PCM_ACCESS_MMAP_INTERLEAVED : SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  put(&p, SNDRV_PCM_HW_PARAM_FORMAT, fmt);
  put(&p, SNDRV_PCM_HW_PARAM_CHANNELS, ch);
  put(&p, SNDRV_PCM_HW_PARAM_RATE, rate);
  put(&p, SNDRV_PCM_HW_PARAM_PERIOD_SIZE, period);
  put(&p, SNDRV_PCM_HW_PARAM_BUFFER_SIZE, buffer);
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &p), "hw_params");
  struct snd_pcm_sw_params s = { .tstamp_mode = SNDRV_PCM_TSTAMP_ENABLE, .period_step = 1, .avail_min = period, .start_threshold = start, .stop_threshold = buffer, .proto = SNDRV_PCM_VERSION, .tstamp_type = SNDRV_PCM_TSTAMP_TYPE_MONOTONIC };
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SW_PARAMS, &s), "sw_params");
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_PREPARE), "prepare");
  return fd;
}

static double level(short *x, long n, double hz) {
  double c = 0, s = 0;
  for (long i = 0; i < n; i++) c += x[2 * i] * cos(2 * M_PI * hz * i / 48000), s += x[2 * i] * sin(2 * M_PI * hz * i / 48000);
  return 2 * hypot(c, s) / n / 32768;
}

static int rec(char **v) {
  long total = 48 * atol(v[3]), at = 0, over = 0;
  int mm = !strcmp(v[6], "mmap"), slow = !strcmp(v[6], "slow"), raw = !strcmp(v[6], "raw");
  int fd = shape(v[2], mm, SNDRV_PCM_FORMAT_S16_LE, 48000, 2, 1024, 16384, 1);
  struct snd_xferi w = { 0, &at, 1 };
  errno = 0;
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_WRITEI_FRAMES, &w) < 0 && errno == EINVAL, "writei on a capture device");
  short *x = malloc(total * 4), *ring = mm ? mmap(0, 16384 * 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, SNDRV_PCM_MMAP_OFFSET_DATA) : 0;
  CHECK(!mm || ring != MAP_FAILED, "mmap");
  double t0 = now();
  if (mm) CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_START), "start");
  while (at < total && !bad) {
    if (mm) {
      struct pollfd q = { fd, POLLIN, 0 };
      CHECK(poll(&q, 1, 1000) == 1 && q.revents == POLLIN, "poll %x", q.revents);
      struct snd_pcm_sync_ptr y = { .flags = SNDRV_PCM_SYNC_PTR_HWSYNC | SNDRV_PCM_SYNC_PTR_APPL | SNDRV_PCM_SYNC_PTR_AVAIL_MIN };
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SYNC_PTR, &y), "sync_ptr");
      long n = y.s.status.hw_ptr - at;
      CHECK(n >= 1024, "woken with %ld frames", n);
      if (n > total - at) n = total - at;
      for (long i = 0; i < n; i++) memcpy(x + 2 * (at + i), ring + (at + i) % 16384 * 2, 4);
      y.flags = 0;
      y.c.control.appl_ptr = at += n;
      y.c.control.avail_min = 1024;
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_SYNC_PTR, &y), "sync_ptr appl");
      continue;
    }
    if (slow && !over) usleep(600000);
    struct snd_xferi r = { 0, x + 2 * at, total - at < 1024 ? total - at : 1024 };
    if (ioctl(fd, SNDRV_PCM_IOCTL_READI_FRAMES, &r) < 0) {
      if (errno != EPIPE || !slow) { CHECK(0, "readi"); break; }
      over++;
      CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_PREPARE), "prepare after overrun");
      continue;
    }
    at += r.result;
  }
  double took = now() - t0;
  if (raw) return fwrite(x, 4, total, stdout) != total;
  long first = 0, jumps = 0, last = -1;
  while (first < total && abs(x[2 * first]) < 30) first++;
  double k = 2 * cos(2 * M_PI * atof(v[4]) / 48000);
  for (long i = first + 1; i < total - 1; i++)
    if (fabs(x[2 * i - 2] + x[2 * i + 2] - k * x[2 * i]) > 200 && i / 480 != last) jumps++, last = i / 480;
  long m = first + 9600 + 4800 < total ? first + 9600 : 0;
  printf("%s %s: %ld frames in %.0f ms, sound at %ld ms, %s Hz %.3f, %s Hz %.3f, right %.3f, %ld jumps, %ld overruns\n", bad ? "FAIL" : "ok", v[6], at, took, first / 48, v[4], level(x + 2 * m, 4800, atof(v[4])), v[5], level(x + 2 * m, 4800, atof(v[5])), level(x + 2 * m + 1, 4800, atof(v[4])), jumps, over);
  return bad != 0;
}

static int play(char **v) {
  int f = v[5][0] == 'f' ? SNDRV_PCM_FORMAT_FLOAT_LE : v[5][1] == '3' ? SNDRV_PCM_FORMAT_S32_LE : SNDRV_PCM_FORMAT_S16_LE, rate = atoi(v[6]), ch = atoi(v[7]);
  int fd = shape(v[2], 0, f, rate, ch, 1024, 8192, 8192), size = f == SNDRV_PCM_FORMAT_S16_LE ? 2 : 4;
  long total = rate * atol(v[4]) / 1000;
  char buf[1024 * 8];
  for (long at = 0; at < total && !bad; at += 1024) {
    for (int i = 0; i < 1024 * ch; i++) {
      double s = 0.5 * sin(2 * M_PI * atof(v[3]) * (at + i / ch) / rate);
      if (f == SNDRV_PCM_FORMAT_FLOAT_LE) ((float *)buf)[i] = s;
      else if (size == 4) ((int *)buf)[i] = s * 2147483647;
      else ((short *)buf)[i] = s * 32767;
    }
    struct snd_xferi x = { 0, buf, 1024 };
    CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_WRITEI_FRAMES, &x), "writei");
  }
  CHECK(!ioctl(fd, SNDRV_PCM_IOCTL_DRAIN), "drain");
  return bad != 0;
}

int main(int c, char **v) {
  return c == 7 && !strcmp(v[1], "rec") ? rec(v) : c == 8 && !strcmp(v[1], "play") ? play(v) : 2;
}
