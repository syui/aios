// epoll で眠っているものが、できごとの種類ごとに起きるか。aios の epoll は、パイプ、eventfd、ソケットを「変わったと知らされた
// ときだけ」見る (Linux の ep_poll_callback) ので、知らせ忘れがあると、ここで眠ったままになる。
// 見るもの: 別のスレッドが 5 ms あとに何かをし、epoll_wait が期待のビットで起きる
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static int bad, total;
static void ck(const char *what, long got, long want) {
	total++;
	if (getenv("V")) printf("  %s\n", what);
	if (got != want) {
		bad++;
		printf("  BAD: %s: got %#lx, want %#lx\n", what, got, want);
	}
}

typedef void (*act)(int, int);
struct job { act f; int a, b; };
static void *later(void *p) {
	struct job *j = p;
	usleep(5000);
	j->f(j->a, j->b);
	return 0;
}

static int ep_of(int fd, unsigned ev) {
	int ep = epoll_create1(0);
	struct epoll_event e = {.events = ev, .data.u32 = 7};
	if (epoll_ctl(ep, EPOLL_CTL_ADD, fd, &e)) perror("ctl");
	return ep;
}

// ep で待つ。答えは起きたビット (時間切れは 0)
static long waits(int ep, int ms) {
	struct epoll_event e = {0};
	int n = epoll_wait(ep, &e, 1, ms);
	return n == 1 ? (long)e.events : n < 0 ? -errno : 0;
}

// fd を ev で見張り、いまはだまっているのをたしかめ、f(a, b) のあとのビットを見る
static void on(const char *what, int fd, unsigned ev, act f, int a, int b, unsigned want) {
	int ep = ep_of(fd, ev);
	char s[128];
	snprintf(s, sizeof s, "%s (before)", what);
	ck(s, waits(ep, 0), 0);
	struct job j = {f, a, b};
	pthread_t t;
	pthread_create(&t, 0, later, &j);
	ck(what, waits(ep, 2000), want);
	pthread_join(t, 0);
	close(ep);
}

static void nb(int fd) { fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK); }
static int fill(int fd) {
	static char b[4096];
	int n = 0;
	nb(fd);
	for (ssize_t k; (k = write(fd, b, sizeof b)) > 0;) n += k;
	for (ssize_t k; (k = write(fd, b, 1)) > 0;) n += k;
	return n;
}
static void w1(int fd, int b) { (void)b; if (write(fd, "x", 1) != 1) perror("w1"); }
static void ev1(int fd, int b) { (void)b; eventfd_write(fd, 1); }
static void evr(int fd, int b) { (void)b; eventfd_t v; eventfd_read(fd, &v); }
static void drain(int fd, int b) { static char x[65536]; (void)b; nb(fd); while (read(fd, x, sizeof x) > 0); }
static void cl(int fd, int b) { (void)b; close(fd); }
static void sh(int fd, int how) { shutdown(fd, how); }
static void sent(int fd, int n) { static char x[65536]; if (send(fd, x, n, 0) != n) perror("send"); }
static void oob(int fd, int b) { (void)b; send(fd, "!", 1, MSG_OOB); }
static void rst(int fd, int b) { (void)b; struct linger l = {1, 0}; setsockopt(fd, SOL_SOCKET, SO_LINGER, &l, sizeof l); close(fd); }
static void lowat(int fd, int n) { setsockopt(fd, SOL_SOCKET, SO_RCVLOWAT, &n, sizeof n); }
static struct sockaddr_storage to; static socklen_t tolen;
static void conn(int fd, int b) { (void)b; if (connect(fd, (void *)&to, tolen) && errno != EINPROGRESS) perror("connect"); }
static void one(int fd, int b) { char x[8]; (void)b; if (recv(fd, x, 8, 0) < 0) perror("recv"); }
static void bindto(int fd, int b) { (void)b; struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)}; if (bind(fd, (void *)&a, sizeof a)) perror("bind"); }

static int lsn(int fam, int type) {
	int l = socket(fam, type, 0);
	memset(&to, 0, sizeof to);
	if (fam == AF_UNIX) {
		to.ss_family = AF_UNIX;
		tolen = sizeof(sa_family_t);
		bind(l, (void *)&to, tolen);
	} else {
		struct sockaddr_in *a = (void *)&to;
		a->sin_family = AF_INET;
		a->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
		bind(l, (void *)a, sizeof *a);
	}
	tolen = sizeof to;
	getsockname(l, (void *)&to, &tolen);
	if (type != SOCK_DGRAM && listen(l, 8)) perror("listen");
	return l;
}
static void pairof(int fam, int type, int s[2]) {
	if (fam == AF_UNIX) { socketpair(fam, type, 0, s); return; }
	int l = lsn(fam, type);
	s[0] = socket(fam, type, 0);
	connect(s[0], (void *)&to, tolen);
	s[1] = accept(l, 0, 0);
	close(l);
}

#define IN EPOLLIN
#define OUT EPOLLOUT
#define HUP EPOLLHUP
#define ERR EPOLLERR
#define RDHUP EPOLLRDHUP
#define ET EPOLLET

static void streams(int fam, int type, const char *n) {
	char w[96];
	int s[2];
#define W(x) (snprintf(w, sizeof w, "%s: %s", n, x), w)
	pairof(fam, type, s);
	on(W("write -> IN"), s[0], IN, w1, s[1], 0, IN);
	drain(s[0], 0);
	on(W("write -> IN (ET)"), s[0], IN | ET, w1, s[1], 0, IN);
	drain(s[0], 0);
	on(W("shutdown(WR) -> IN RDHUP"), s[0], IN | RDHUP, sh, s[1], SHUT_WR, IN | RDHUP);
	close(s[0]); close(s[1]);
	pairof(fam, type, s);
	fill(s[0]);
	on(W("full, drained -> OUT"), s[0], OUT, drain, s[1], 0, OUT);
	fill(s[0]);
	on(W("full, drained -> OUT (ET)"), s[0], OUT | ET, drain, s[1], 0, OUT);
	close(s[0]); close(s[1]);
	pairof(fam, type, s);
	on(W("close -> IN HUP"), s[0], IN, cl, s[1], 0, fam == AF_UNIX ? IN | HUP : IN);
	close(s[0]);
	pairof(fam, type, s);
	on(W("close -> RDHUP"), s[0], RDHUP, cl, s[1], 0, fam == AF_UNIX ? RDHUP | HUP : RDHUP);
	close(s[0]);
	pairof(fam, type, s);
	w1(s[0], 0);
	usleep(1000);
	on(W("close with unread data -> ERR HUP"), s[0], 0, cl, s[1], 0, ERR | HUP);
	close(s[0]);
	pairof(fam, type, s);
	on(W("own shutdown(RDWR) -> HUP"), s[0], 0, sh, s[0], SHUT_RDWR, HUP);
	close(s[0]); close(s[1]);
	int l = lsn(fam, type);
	int c = socket(fam, type | SOCK_NONBLOCK, 0);
	on(W("connect -> accept IN"), l, IN, conn, c, 0, IN);
	int a = accept(l, 0, 0);
	// 別のスレッドが読み書きするあいだ、つないだほうで
	on(W("write to the accepted -> IN"), c, IN, w1, a, 0, IN);
	close(a); close(c); close(l);
}

// つなぐ前から見張る: つながったあとは、相手の印でも起きる
static void before(int fam, int type, const char *n) {
	char w[96];
	int l = lsn(fam, type), c = socket(fam, type | SOCK_NONBLOCK, 0);
	int ep = ep_of(c, IN | RDHUP | ET);
	waits(ep, 0);
	conn(c, 0);
	int a = accept(l, 0, 0);
	waits(ep, 0);
	struct job j = {w1, a, 0};
	pthread_t t;
	pthread_create(&t, 0, later, &j);
	ck(W("watched before connect: IN"), waits(ep, 2000), IN);
	pthread_join(t, 0);
	drain(c, 0);
	j = (struct job){cl, a, 0};
	pthread_create(&t, 0, later, &j);
	ck(W("watched before connect: close"), waits(ep, 2000) & (IN | RDHUP), IN | RDHUP);
	pthread_join(t, 0);
	close(c); close(l); close(ep);
}

int main(void) {
	signal(SIGPIPE, SIG_IGN);
	setvbuf(stdout, 0, _IONBF, 0);
	alarm(40);
	int p[2], s[2];
	// パイプ
	pipe(p);
	on("pipe: write -> IN", p[0], IN, w1, p[1], 0, IN);
	drain(p[0], 0);
	fill(p[1]);
	on("pipe: full, drained -> OUT", p[1], OUT, drain, p[0], 0, OUT);
	on("pipe: writer closed -> HUP", p[0], IN, cl, p[1], 0, HUP);
	close(p[0]);
	pipe(p);
	on("pipe: reader closed -> ERR", p[1], 0, cl, p[0], 0, ERR);
	close(p[1]);
	// eventfd
	int e = eventfd(0, EFD_NONBLOCK);
	on("eventfd: write -> IN", e, IN, ev1, e, 0, IN);
	evr(e, 0);
	on("eventfd: write -> IN (ET)", e, IN | ET, ev1, e, 0, IN);
	evr(e, 0);
	eventfd_write(e, 0xfffffffffffffffeul);
	on("eventfd: full, read -> OUT", e, OUT, evr, e, 0, OUT);
	close(e);
	// 流れ
	streams(AF_UNIX, SOCK_STREAM, "unix");
	streams(AF_UNIX, SOCK_SEQPACKET, "seqpacket");
	streams(AF_INET, SOCK_STREAM, "tcp");
	before(AF_UNIX, SOCK_STREAM, "unix");
	before(AF_UNIX, SOCK_SEQPACKET, "seqpacket");
	before(AF_INET, SOCK_STREAM, "tcp");
	// TCP だけのもの
	pairof(AF_INET, SOCK_STREAM, s);
	on("tcp: MSG_OOB -> PRI", s[0], EPOLLPRI, oob, s[1], 0, EPOLLPRI);
	on("tcp: RST -> ERR HUP", s[0], IN, rst, s[1], 0, IN | ERR | HUP);
	close(s[0]);
	pairof(AF_INET, SOCK_STREAM, s);
	lowat(s[0], 100);
	on("tcp: SO_RCVLOWAT 100, 200 bytes -> IN", s[0], IN, sent, s[1], 200, IN);
	drain(s[0], 0);
	sent(s[1], 50);
	usleep(2000);
	on("tcp: SO_RCVLOWAT 100 -> 10 -> IN", s[0], IN, lowat, s[0], 10, IN);
	close(s[0]); close(s[1]);
	int c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
	int l = lsn(AF_INET, SOCK_STREAM);
	int ep = ep_of(c, OUT | ET);
	ck("tcp: fresh socket", waits(ep, 0), OUT | HUP);
	struct job j = {conn, c, 0};
	pthread_t t;
	pthread_create(&t, 0, later, &j);
	ck("tcp: fresh socket, connect -> OUT", waits(ep, 2000), OUT);
	pthread_join(t, 0);
	close(c); close(l); close(ep);
	// だれも listen していないところへ
	l = lsn(AF_INET, SOCK_STREAM);
	close(l);
	c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
	ep = ep_of(c, IN | ET);
	waits(ep, 0);
	j = (struct job){conn, c, 0};
	pthread_create(&t, 0, later, &j);
	ck("tcp: refused -> IN ERR HUP", waits(ep, 2000), IN | ERR | HUP);
	pthread_join(t, 0);
	close(c); close(ep);
	// 待つのをやめる
	l = lsn(AF_INET, SOCK_STREAM);
	on("tcp: listen, shutdown(RD) -> HUP", l, IN, sh, l, SHUT_RD, HUP);
	close(l);
	// UDP
	l = lsn(AF_INET, SOCK_DGRAM);
	c = socket(AF_INET, SOCK_DGRAM, 0);
	conn(c, 0);
	on("udp: send -> IN", l, IN, w1, c, 0, IN);
	drain(l, 0);
	on("udp: shutdown(RD) -> IN RDHUP", c, IN | RDHUP, sh, c, SHUT_RD, IN | RDHUP);
	close(l);
	close(c);
	c = socket(AF_INET, SOCK_DGRAM, 0);
	ep = ep_of(c, IN);
	conn(c, 0);
	j = (struct job){w1, c, 0};
	pthread_create(&t, 0, later, &j);
	ck("udp: port unreachable -> ERR", waits(ep, 2000), ERR);
	pthread_join(t, 0);
	close(c); close(ep);
	c = socket(AF_INET, SOCK_DGRAM, 0);
	ep = ep_of(c, IN);
	bindto(c, 0);
	tolen = sizeof to;
	getsockname(c, (void *)&to, &tolen);
	int d = socket(AF_INET, SOCK_DGRAM, 0);
	conn(d, 0);
	j = (struct job){w1, d, 0};
	pthread_create(&t, 0, later, &j);
	ck("udp: watched before bind -> IN", waits(ep, 2000), IN);
	pthread_join(t, 0);
	close(c); close(d); close(ep);
	// AF_UNIX の dgram: 相手の行列がいっぱいなら書けない。読まれたら書ける
	l = lsn(AF_UNIX, SOCK_DGRAM);
	c = socket(AF_UNIX, SOCK_DGRAM, 0);
	ep = ep_of(c, OUT | ET);
	conn(c, 0);
	nb(c);
	while (send(c, "x", 1, 0) == 1);
	while (waits(ep, 0) > 0);
	j = (struct job){drain, l, 0};
	pthread_create(&t, 0, later, &j);
	ck("dgram: the peer's queue has room -> OUT", waits(ep, 2000), OUT);
	pthread_join(t, 0);
	on("dgram: send -> IN", l, IN, w1, c, 0, IN);
	close(c); close(l); close(ep);
	socketpair(AF_UNIX, SOCK_DGRAM, 0, s);
	on("dgram pair: send -> IN", s[0], IN, w1, s[1], 0, IN);
	one(s[0], 0);
	close(s[0]); close(s[1]);
	// ONESHOT: 知らせたら、MOD まで黙る
	pipe(p);
	ep = ep_of(p[0], IN | EPOLLONESHOT);
	w1(p[1], 0);
	ck("oneshot: first", waits(ep, 100), IN);
	w1(p[1], 0);
	ck("oneshot: quiet", waits(ep, 20), 0);
	struct epoll_event ev = {.events = IN | EPOLLONESHOT};
	epoll_ctl(ep, EPOLL_CTL_MOD, p[0], &ev);
	ck("oneshot: armed again", waits(ep, 100), IN);
	drain(p[0], 0);
	epoll_ctl(ep, EPOLL_CTL_MOD, p[0], &ev);
	j = (struct job){w1, p[1], 0};
	pthread_create(&t, 0, later, &j);
	ck("oneshot: armed, then written", waits(ep, 2000), IN);
	pthread_join(t, 0);
	drain(p[0], 0);
	close(ep);
	// ET: 読まないうちは、また書かれるまで黙る
	ep = ep_of(p[0], IN | ET);
	w1(p[1], 0);
	ck("et: first", waits(ep, 100), IN);
	ck("et: quiet", waits(ep, 20), 0);
	j = (struct job){w1, p[1], 0};
	pthread_create(&t, 0, later, &j);
	ck("et: written again", waits(ep, 2000), IN);
	pthread_join(t, 0);
	drain(p[0], 0);
	// 入れ子の epoll、epoll の fd の poll、2 つの epoll
	int up = ep_of(ep, IN), up2 = ep_of(up, IN), ep2 = ep_of(p[0], IN);
	ck("nested: quiet", waits(up2, 0), 0);
	j = (struct job){w1, p[1], 0};
	pthread_create(&t, 0, later, &j);
	ck("nested: two levels", waits(up2, 2000), IN);
	pthread_join(t, 0);
	ck("second epoll", waits(ep2, 0), IN);
	ck("nested: the inner one", waits(ep, 0), IN);
	drain(p[0], 0);
	ck("nested: quiet again", waits(up2, 0), 0);
	pthread_create(&t, 0, later, &j);
	struct pollfd pf = {.fd = ep, .events = POLLIN};
	ck("poll on an epoll", poll(&pf, 1, 2000) == 1 ? pf.revents : 0, POLLIN);
	pthread_join(t, 0);
	drain(p[0], 0);
	while (waits(ep, 0) > 0);
	// 眠っているあいだに足す
	int q[2];
	pipe(q);
	struct epoll_event qe = {.events = IN, .data.u32 = 9};
	w1(q[1], 0);
	if (fork() == 0) {
		usleep(5000);
		epoll_ctl(ep, EPOLL_CTL_ADD, q[0], &qe);
		_exit(0);
	}
	ck("added while asleep", waits(ep, 2000), IN);
	epoll_ctl(ep, EPOLL_CTL_DEL, q[0], 0);
	ck("deleted", waits(ep, 20), 0);
	// 閉じた fd の番号を、べつのものが使う
	close(q[0]); close(q[1]);
	pipe(q);
	epoll_ctl(ep, EPOLL_CTL_ADD, q[0], &qe);
	w1(q[1], 0);
	int old = q[0];
	close(q[0]);
	ck("closed while ready", waits(ep, 20), 0);
	int r[2];
	pipe(r);
	dup2(r[0], old);
	ck("the number, used again: EPOLL_CTL_ADD", epoll_ctl(ep, EPOLL_CTL_ADD, old, &qe), 0);
	j = (struct job){w1, r[1], 0};
	pthread_create(&t, 0, later, &j);
	ck("the number, used again", waits(ep, 2000), IN);
	pthread_join(t, 0);
	// 1 回に 1 つずつ受けとると、順にまわる (Linux の ready list)
	int many[8][2];
	ep = epoll_create1(0);
	for (int i = 0; i < 8; i++) {
		pipe(many[i]);
		struct epoll_event x = {.events = IN, .data.u32 = i};
		epoll_ctl(ep, EPOLL_CTL_ADD, many[i][0], &x);
	}
	for (int i = 7; i >= 0; i--) w1(many[i][1], 0);
	long got = 0;
	for (int i = 0; i < 8; i++) {
		struct epoll_event x = {0};
		epoll_wait(ep, &x, 1, 100);
		got = got * 10 + x.data.u32;
	}
	ck("round robin, in the order they were written", got, 76543210);
	printf("epwake: %d checks, %d bad\n", total, bad);
	return bad != 0;
}
