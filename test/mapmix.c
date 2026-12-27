// mapmix.h を、引数のディレクトリで (なければ、いまのところで)
#define _GNU_SOURCE
#include "mapmix.h"

int main(int argc, char **argv) {
  int bad = 0;
  for (int i = argc > 1 ? 1 : 0; i < argc; i++)
    for (unsigned seed = 1; seed <= 20; seed++) bad += mapmix(argc > 1 ? argv[i] : ".", seed, 400);
  printf("mapmix: %d failed\n", bad);
  return bad != 0;
}
