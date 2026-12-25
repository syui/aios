// open、dup、pipe、accept などが、いつも空いているいちばん小さい fd をえらぶか (POSIX)。aios は「ここより下は埋まっている」
// ところ (proc::Files の low) からさがすので、空けるほうがそれを下げ忘れると、大きい番号になる。ひかえ (used) とくらべながら、
// でたらめに開いて閉じる
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define N 400
static char used[N + 64];
static int bad, step;
static unsigned long long seed = 88172645463325252ull;
static unsigned rnd(unsigned n) {
	seed ^= seed << 13, seed ^= seed >> 7, seed ^= seed << 17;
	return (seed >> 20) % n;
}
static int low(int min) {
	while (used[min]) min++;
	return min;
}
static void got(const char *what, int fd, int want) {
	if (fd != want && bad++ < 20) printf("  BAD: step %d: %s gave %d, want %d (%s)\n", step, what, fd, want, strerror(errno));
	if (fd >= 0) used[fd] = 1;
}
static char path[] = "/tmp/lowfd.XXXXXX";

static void one(void) {
	int a = low(3), b, p[2];
	if (a > N - 8) {
		syscall(SYS_close_range, N / 2, N, 0);
		memset(used + N / 2, 0, N / 2 + 1);
		return;
	}
	switch (rnd(14)) {
	case 0: got("open", open(path, O_RDONLY), a); break;
	case 1: got("open O_CLOEXEC", open(path, O_RDONLY | O_CLOEXEC), a); break;
	case 2: got("dup", dup(0), a); break;
	case 3: got("eventfd", eventfd(0, 0), a); break;
	case 4:
		b = low(a + 1);
		if (pipe(p)) p[0] = p[1] = -1;
		got("pipe[0]", p[0], a), got("pipe[1]", p[1], b);
		break;
	case 5:
		b = low(a + 1);
		if (socketpair(AF_UNIX, SOCK_STREAM, 0, p)) p[0] = p[1] = -1;
		got("socketpair[0]", p[0], a), got("socketpair[1]", p[1], b);
		break;
	case 6: b = 3 + rnd(N / 2), got("F_DUPFD", fcntl(0, F_DUPFD, b), low(b)); break;
	case 7: b = 3 + rnd(N / 2), got("dup2", dup2(0, b), b); break;
	case 8: got("open O_CREAT", open(path, O_RDWR | O_CREAT, 0600), a); break;
	case 9:
		b = 3 + rnd(N / 2), a = b + rnd(6);
		syscall(SYS_close_range, b, a, 0);
		memset(used + b, 0, a - b + 1);
		break;
	default:
		b = 3 + rnd(N / 2);
		if (close(b) != (used[b] ? 0 : -1)) bad++, printf("  BAD: step %d: close %d\n", step, b);
		used[b] = 0;
	}
}

static void *opener(void *x) {
	for (int i = 0; i < 3000; i++) {
		int f = open(path, O_RDONLY);
		if (f < 0) bad++;
		else close(f);
	}
	return x;
}

int main(void) {
	int f = mkstemp(path), st;
	if (f < 0) return perror("mkstemp"), 1;
	close(f);
	syscall(SYS_close_range, 3, ~0u, 0);
	used[0] = used[1] = used[2] = 1;
	for (step = 0; step < 20000; step++) {
		one();
		// 子は写した表で
		if (step % 4000 == 3999) {
			int pid = fork();
			if (pid == 0) {
				bad = 0;
				for (int i = 0; i < 2000; i++) step++, one();
				_exit(bad != 0);
			}
			waitpid(pid, &st, 0);
			if (st) bad++, printf("  BAD: child\n");
		}
	}
	// 表を分けて、4 つのスレッドで開いて閉じたあとも、いちばん小さいところから
	pthread_t t[4];
	syscall(SYS_close_range, 3, ~0u, 0);
	memset(used + 3, 0, sizeof used - 3);
	for (int i = 0; i < 4; i++) pthread_create(&t[i], 0, opener, 0);
	for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
	for (step = 0; step < 50; step++) {
		int a = low(3);
		got("open after the threads", open(path, O_RDONLY), a);
	}
	unlink(path);
	printf("lowfd: %d bad\n", bad);
	return bad != 0;
}
