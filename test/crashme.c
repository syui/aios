// いろいろな落ちかたをする (test/crash.py が aios の中で動かす): crashme HOW
//   null call0 deep abort div ro gone bus ill thread big (大きなスタックの底で) child (fork した子が)
// どれも outer → middle → inner の中で落ちる。行の番号は test/crash.py が「/* HOW */」で探す
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define NOINLINE __attribute__((noinline, noclone))
static volatile int sink;
static const char *how;
static const char fixed[] = "this text cannot be changed";

NOINLINE int deep(int n) {
    volatile char room[2000];
    room[n % 2000] = n;
    return deep(n + 1) + room[0]; /* deep */
}

NOINLINE void inner(int x) {
    if (!strcmp(how, "null")) *(volatile int *)(long)(x - 1 + 16) = x; /* null */
    if (!strcmp(how, "call0")) ((void (*volatile)(void))0)(); /* call0 */
    if (!strcmp(how, "deep")) sink = deep(x);
    if (!strcmp(how, "abort")) abort(); /* abort */
    // (arm64 の割り算は、0 で割っても落ちない)
    if (!strcmp(how, "div")) {
        volatile int zero = 0;
        sink = x / zero; /* div */
    }
    if (!strcmp(how, "ro")) *(volatile char *)fixed = 'T'; /* ro */
    if (!strcmp(how, "gone")) {
        volatile char *p = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        *p = 1;
        munmap((void *)p, 4096);
        *p = 2; /* gone */
    }
    if (!strcmp(how, "bus")) {
        int fd = open("/tmp/crashme.short", O_RDWR | O_CREAT | O_TRUNC, 0600);
        if (ftruncate(fd, 4096)) perror("ftruncate");
        volatile char *p = mmap(0, 8192, PROT_READ, MAP_SHARED, fd, 0);
        sink = p[4096]; /* bus */
    }
    if (!strcmp(how, "ill")) {
#ifdef __x86_64__
        __asm__ volatile("ud2"); /* ill */
#else
        __asm__ volatile("udf #0"); /* ill */
#endif
    }
    sink++;
}

NOINLINE void middle(int x) {
    volatile char room[300];
    room[x] = 1;
    inner(x);
    sink += room[x];
}

NOINLINE void *outer(void *a) {
    middle(1);
    sink++;
    return a;
}

int main(int c, char **v) {
    how = c > 1 ? v[1] : "null";
    if (!strcmp(how, "thread")) {
        pthread_t t;
        how = "null";
        pthread_create(&t, 0, outer, 0);
        pthread_join(t, 0);
    }
    if (!strcmp(how, "child")) {
        how = "null";
        if (!fork()) outer(0);
        wait(0);
        return 0;
    }
    outer(0);
    return 0;
}
