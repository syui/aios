// ほかの仕事が、どれだけ止められたか: 1 ms 眠るのを SECONDS 秒くり返して、いちばん長くかかったもの (ms) を書く
//   usbgap SECONDS        test/x86-usb.py の dead で使う (答えない USB の装置を数えているあいだ)
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

int main(int argc, char **argv) {
  double end = now() + atof(argc > 1 ? argv[1] : "1") * 1e3, worst = 0;
  while (now() < end) {
    double t = now();
    struct timespec ms = {0, 1000000};
    nanosleep(&ms, 0);
    if (now() - t > worst) worst = now() - t;
  }
  printf("%.0f\n", worst);
  return 0;
}
