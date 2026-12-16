// スレッドで分けた 1 つのアドレス空間で、ファイルの read (ページキャッシュから)、splice、ファイルの写しのページフォルト、
// mmap / munmap を、いくつものスレッドが同時にくりかえして、止まらないか・中身がこわれないかを見る。
// カーネルの大きなロックなしの道どうしが、ページキャッシュのロックとページ表の門 (kernel/src/vm.rs の read_fast と write_enter) で
// 待ちあって、機械ぜんぶが止まったことがある (ゲームの起動のとちゅう)。Linux でも同じに通る。
//   mmrace DIR [秒 (既定 10)]    aios の中で (DIR は ext4。gcc -O2 -static -pthread -o mmrace test/mmrace.c)
// 1 行に ok NAME か FAIL NAME
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define PAGES 256
static int fd;
static atomic_int stop;
static atomic_long bad, done[4];

static int byte_at(long off) { return (off * 7 + off / 4096 * 13) & 0xff; }

static void *reader(void *a)
{
	unsigned s = (unsigned)(long)a;
	char *b = malloc(16384);
	memset(b, 1, 16384);
	while (!stop) {
		long off = rand_r(&s) % (PAGES * 4096 - 16384);
		if (pread(fd, b, 16384, off) != 16384 || (b[0] & 0xff) != byte_at(off) || (b[16383] & 0xff) != byte_at(off + 16383))
			bad++;
		done[0]++;
	}
	return 0;
}

static void *splicer(void *a)
{
	unsigned s = (unsigned)(long)a;
	int p[2];
	char b[4096];
	if (pipe(p))
		abort();
	while (!stop) {
		loff_t off = rand_r(&s) % PAGES * 4096L, at = off;
		if (splice(fd, &at, p[1], 0, 4096, 0) != 4096 || at != off + 4096 || read(p[0], b, 4096) != 4096 || (b[9] & 0xff) != byte_at(off + 9))
			bad++;
		done[1]++;
	}
	return 0;
}

static void *faulter(void *a)
{
	unsigned s = (unsigned)(long)a;
	while (!stop) {
		char *m = mmap(0, PAGES * 4096, PROT_READ, MAP_PRIVATE, fd, 0);
		if (m == MAP_FAILED)
			abort();
		for (int i = 0; i < 64; i++) {
			long off = rand_r(&s) % (PAGES * 4096);
			if ((m[off] & 0xff) != byte_at(off))
				bad++;
		}
		munmap(m, PAGES * 4096);
		done[2]++;
	}
	return 0;
}

static void *mapper(void *a)
{
	(void)a;
	while (!stop) {
		char *m = mmap(0, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
		if (m == MAP_FAILED)
			abort();
		m[0] = 1;
		munmap(m, 8192);
		done[3]++;
	}
	return 0;
}

int main(int argc, char **argv)
{
	int secs = argc > 2 ? atoi(argv[2]) : 10;
	char path[4096], *b = malloc(PAGES * 4096);
	snprintf(path, sizeof path, "%s/mmrace.tmp", argc > 1 ? argv[1] : ".");
	for (long i = 0; i < PAGES * 4096; i++)
		b[i] = byte_at(i);
	fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
	if (fd < 0 || write(fd, b, PAGES * 4096) != PAGES * 4096) {
		printf("FAIL mmrace: no file\n");
		return 1;
	}
	fsync(fd);
	pthread_t t[8];
	void *(*f[8])(void *) = { reader, reader, splicer, faulter, faulter, mapper, mapper, reader };
	for (long i = 0; i < 8; i++)
		pthread_create(&t[i], 0, f[i], (void *)(i + 1));
	sleep(secs);
	stop = 1;
	for (int i = 0; i < 8; i++)
		pthread_join(t[i], 0);
	unlink(path);
	int ok = !bad && done[0] && done[1] && done[2] && done[3];
	printf("%s mmrace: read %ld, splice %ld, map and fault %ld, map %ld, wrong %ld\n", ok ? "ok" : "FAIL", done[0], done[1], done[2], done[3], bad);
	return !ok;
}
