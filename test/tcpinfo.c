// struct tcp_info (getsockopt の TCP_INFO と、NETLINK_SOCK_DIAG の INET_DIAG_INFO: ss -i) が Linux と同じか:
//   つなぐ前、listen (accept を待つ数と backlog)、つないだところ (connect した側と受けた側: 窓、MSS、RTT の見積もり、
//   数え)、小さなデータを行き来させて ACK がそろったところ、FIN を送ったあと (FIN_WAIT2 と CLOSE_WAIT)、IPv6、
//   TCP_MAXSEG、getsockopt の長さ、TCP_CONGESTION と TCP_CC_INFO、UDP、sock_diag の INFO と CONG (TIME_WAIT と UDP には
//   つかない)
// 時刻で決まるもの (RTT、RTO、ato、最後に送った・受けた時刻、ペースの速さ、segment の数え) は、あるか・どのくらいかに
// まるめる。ACK がそろうように、送ったあとは 300 ms 待つ (遅らせた ACK は 40 ms)。1000 バイトより後は窓 (snd_wnd、
// rcv_wnd、rcv_ssthresh、rcv_space、それで決まる MSS) と受ける側の RTT を出さない: Linux は受けた skb の truesize で
// 窓の倍率を決めなおして窓を広げる (aios の窓は sk_rcvbuf の半分のまま)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/netlink.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

// Linux 7.4 の struct tcp_info (280 バイト)
struct ti {
  uint8_t state, ca_state, retransmits, probes, backoff, options, wscale, flags;
  uint32_t rto, ato, snd_mss, rcv_mss;
  uint32_t unacked, sacked, lost, retrans, fackets;
  uint32_t last_data_sent, last_ack_sent, last_data_recv, last_ack_recv;
  uint32_t pmtu, rcv_ssthresh, rtt, rttvar, snd_ssthresh, snd_cwnd, advmss, reordering;
  uint32_t rcv_rtt, rcv_space;
  uint32_t total_retrans;
  uint64_t pacing_rate, max_pacing_rate, bytes_acked, bytes_received;
  uint32_t segs_out, segs_in;
  uint32_t notsent_bytes, min_rtt, data_segs_in, data_segs_out;
  uint64_t delivery_rate;
  uint64_t busy_time, rwnd_limited, sndbuf_limited;
  uint32_t delivered, delivered_ce;
  uint64_t bytes_sent, bytes_retrans;
  uint32_t dsack_dups, reord_seen;
  uint32_t rcv_ooopack;
  uint32_t snd_wnd, rcv_wnd;
  uint32_t rehash;
  uint16_t total_rto, total_rto_recoveries;
  uint32_t total_rto_time;
  uint32_t received_ce;
  uint32_t ecn_bytes[6];
  uint32_t ecn;
};
_Static_assert(sizeof(struct ti) == 280, "tcp_info");

static void ms(int n) {
  struct timespec ts = {n / 1000, (n % 1000) * 1000000L};
  nanosleep(&ts, 0);
}

static const char *us(uint32_t v) {
  return v == 0 ? "0" : v == 0xffffffffu ? "~0" : "+";
}

// RTO: つなぐ前は 1 秒 (TCP_TIMEOUT_INIT)、測ったあとは 200 ms (TCP_RTO_MIN) と RTT から
static const char *rto(uint32_t v) {
  static char b[16];
  if (v == 0) return "0";
  if (v == 1000000) return "1s";
  if (v >= 200000 && v < 400000) return "200ms+";
  snprintf(b, sizeof b, "%u", v);
  return b;
}

// 最後に送った・受けた時刻 (ms 前)
// まだない時刻 (jiffies の 0 から: Linux も aios も起きてから 5 分で 1 まわりして小さくなる) は、つないでいない
// ソケットの tcpi_last_data_sent といまくらべる (起きてからの長さによらない)
static int never_fd = -1;

static uint32_t never_now(void) {
  if (never_fd < 0) never_fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
  struct ti t;
  socklen_t len = sizeof t;
  if (getsockopt(never_fd, IPPROTO_TCP, TCP_INFO, &t, &len) < 0) return 0;
  return t.last_data_sent;
}

static const char *ago(uint32_t v) {
  uint32_t n = never_now();
  if (n - v <= 5000) return "never";
  return v < 30000 ? "now" : "?";
}

static const char *rate(uint64_t v) {
  return v == 0 ? "0" : v == ~0ull ? "inf" : "+";
}

// 窓を出さない (1000 バイトより後)
static int brief;

static const char *num(uint32_t v) {
  static char b[4][16];
  static int i;
  if (brief) return "-";
  i = (i + 1) % 4;
  snprintf(b[i], sizeof b[i], "%u", v);
  return b[i];
}

static void pr(const char *what, struct ti *t) {
  printf("%s: st=%u ca=%u rx=%u pr=%u bo=%u opt=%u ws=%u/%u tfo=%u rto=%s ato=%s mss=%s rmss=%u un=%u sa=%u lost=%u re=%u fa=%u\n",
         what, t->state, t->ca_state, t->retransmits, t->probes, t->backoff, t->options, t->wscale & 15, t->wscale >> 4,
         (t->flags >> 1) & 3, rto(t->rto), t->ato == 0 ? "0" : t->ato >= 40000 && t->ato <= 200000 ? "40ms+" : "?", num(t->snd_mss),
         t->rcv_mss, t->unacked, t->sacked, t->lost, t->retrans, t->fackets);
  printf("  sent=%s ack=%s recv=%s pmtu=%u rssth=%s rtt=%s/%s ssth=%u cwnd=%u advmss=%u reord=%u rrtt=%s rspace=%s tret=%u\n",
         ago(t->last_data_sent), ago(t->last_ack_recv), ago(t->last_data_recv), t->pmtu, num(t->rcv_ssthresh), us(t->rtt),
         t->state == 10 ? us(t->rttvar) : t->rttvar == 250000 ? "250000" : us(t->rttvar), t->snd_ssthresh, t->snd_cwnd, t->advmss,
         t->reordering, brief ? "-" : us(t->rcv_rtt), num(t->rcv_space), t->total_retrans);
  printf("  pace=%s/%s bytes_acked=%llu bytes_received=%llu notsent=%u minrtt=%s dsin=%u drate=%s deliv=%u dce=%u sent=%llu\n",
         rate(t->pacing_rate), rate(t->max_pacing_rate), (unsigned long long)t->bytes_acked, (unsigned long long)t->bytes_received,
         t->notsent_bytes, us(t->min_rtt), t->data_segs_in, rate(t->delivery_rate), t->delivered, t->delivered_ce,
         (unsigned long long)(t->bytes_sent - t->bytes_retrans));
  printf("  dsack=%u reord=%u ooo=%u snd_wnd=%s rcv_wnd=%s rehash=%u rto_n=%u/%u/%u ce=%u ecn=%u/%u/%u/%u/%u/%u mode=%#x\n",
         t->dsack_dups, t->reord_seen, t->rcv_ooopack, num(t->snd_wnd), num(t->rcv_wnd), t->rehash, t->total_rto, t->total_rto_recoveries,
         t->total_rto_time, t->received_ce, t->ecn_bytes[0], t->ecn_bytes[1], t->ecn_bytes[2], t->ecn_bytes[3], t->ecn_bytes[4],
         t->ecn_bytes[5], t->ecn);
  // segment の数え: 遅らせた ACK でかわるので、データの数より少なくないかだけ
  if (t->segs_out < t->data_segs_out || t->segs_in < t->data_segs_in) printf("  segs: out %u < %u or in %u < %u\n", t->segs_out,
                                                                             t->data_segs_out, t->segs_in, t->data_segs_in);
}

static void show(const char *what, int fd) {
  struct ti t;
  memset(&t, 0xee, sizeof t);
  socklen_t len = sizeof t;
  if (getsockopt(fd, IPPROTO_TCP, TCP_INFO, &t, &len) < 0) {
    printf("%s: %s\n", what, strerror(errno));
    return;
  }
  if (len != sizeof t) printf("%s: len %u\n", what, len);
  pr(what, &t);
}

static char buf[4096];

static void put(int fd, int n) {
  if (write(fd, buf, n) != n) printf("write %d: %s\n", n, strerror(errno));
}

static void get(int fd, int n) {
  int got = 0;
  while (got < n) {
    int k = read(fd, buf, n - got);
    if (k <= 0) {
      printf("read: %d %s\n", k, strerror(errno));
      return;
    }
    got += k;
  }
}

// ---- sock_diag: ポートで 1 つずつ (dump して sport か dport の合うもの) ----

struct sockid {
  uint16_t sport, dport;
  uint32_t src[4], dst[4];
  uint32_t ifindex;
  uint32_t cookie[2];
};
struct req_v2 {
  uint8_t family, protocol, ext, pad;
  uint32_t states;
  struct sockid id;
};
struct diag_msg {
  uint8_t family, state, timer, retrans;
  struct sockid id;
  uint32_t expires, rqueue, wqueue, uid, inode;
};
enum { INET_DIAG_INFO = 2, INET_DIAG_CONG = 4 };

static int nl;

// family と protocol と state の一覧から、ポート port にいるものと、そこへ peer (connect したもののポート) から
// つないだものを出す (前に動かしたときの TIME_WAIT は出さない)
static int peer;

static int lport(int fd) {
  struct sockaddr_in6 a;
  socklen_t l = sizeof a;
  if (getsockname(fd, (void *)&a, &l) < 0) return -1;
  return ntohs(a.sin6_port);
}

static void diag(const char *what, int family, int proto, uint32_t states, int port, uint8_t ext) {
  struct {
    struct nlmsghdr h;
    struct req_v2 r;
  } q = {{sizeof q, 20, NLM_F_REQUEST | NLM_F_DUMP, 1, 0}, {family, proto, ext, 0, states, {}}};
  if (send(nl, &q, sizeof q, 0) < 0) {
    printf("%s: send %s\n", what, strerror(errno));
    return;
  }
  static char rb[65536];
  struct {
    int dport, state, info, cong;
    char cname[16];
    struct ti t;
  } got[16];
  int n = 0;
  for (;;) {
    int k = recv(nl, rb, sizeof rb, 0);
    if (k <= 0) break;
    int done = 0;
    for (struct nlmsghdr *h = (void *)rb; NLMSG_OK(h, k); h = NLMSG_NEXT(h, k)) {
      if (h->nlmsg_type == NLMSG_DONE || h->nlmsg_type == NLMSG_ERROR) {
        done = 1;
        break;
      }
      struct diag_msg *m = NLMSG_DATA(h);
      int sp = ntohs(m->id.sport), dp = ntohs(m->id.dport);
      if (sp != port && (dp != port || sp != peer)) continue;
      if (n == 16) continue;
      memset(&got[n], 0, sizeof got[n]);
      got[n].dport = sp == port ? 0 : sp;
      got[n].state = m->state;
      int alen = h->nlmsg_len - NLMSG_LENGTH(sizeof *m);
      for (struct nlattr *a = (void *)(m + 1); alen >= (int)sizeof *a && a->nla_len >= sizeof *a && a->nla_len <= alen;
           alen -= NLA_ALIGN(a->nla_len), a = (void *)((char *)a + NLA_ALIGN(a->nla_len))) {
        int plen = a->nla_len - NLA_HDRLEN;
        void *p = (char *)a + NLA_HDRLEN;
        if (a->nla_type == INET_DIAG_INFO) {
          got[n].info = plen;
          memcpy(&got[n].t, p, plen < (int)sizeof(struct ti) ? plen : (int)sizeof(struct ti));
        } else if (a->nla_type == INET_DIAG_CONG) {
          got[n].cong = plen;
          memcpy(got[n].cname, p, plen < 15 ? plen : 15);
        }
      }
      n++;
    }
    if (done) break;
  }
  // 受けた側 (dport が port) を先に、それから port にいるもの (状態の順)
  for (int pass = 0; pass < 2; pass++)
    for (int i = 0; i < n; i++) {
      if ((got[i].dport == 0) != (pass == 1)) continue;
      char name[64];
      snprintf(name, sizeof name, "%s %s st=%d", what, got[i].dport ? "peer" : "here", got[i].state);
      printf("%s: info %d cong %d %s\n", name, got[i].info, got[i].cong, got[i].cname);
      if (got[i].info) pr(name, &got[i].t);
    }
}

#define P 47400

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  memset(buf, 'x', sizeof buf);
  int one = 1;
  nl = socket(AF_NETLINK, SOCK_RAW, 4);
  if (nl < 0) printf("netlink: %s\n", strerror(errno));

  int l = socket(AF_INET, SOCK_STREAM, 0);
  show("fresh", l);
  struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(P), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (bind(l, (void *)&a, sizeof a) || listen(l, 4)) printf("listen: %s\n", strerror(errno));
  show("listen", l);
  int c = socket(AF_INET, SOCK_STREAM, 0);
  if (connect(c, (void *)&a, sizeof a)) printf("connect: %s\n", strerror(errno));
  ms(300);
  show("listen+1", l);
  show("c", c);
  int s = accept(l, 0, 0);
  show("s", s);

  // 小さなデータ (MSS の窓のうち 1 つの segment)
  put(c, 100);
  ms(300);
  show("c sent 100", c);
  show("s unread 100", s);
  get(s, 100);
  show("s read 100", s);
  brief = 1;
  put(s, 1000);
  ms(300);
  show("s sent 1000", s);
  get(c, 1000);
  show("c read 1000", c);
  // MSS より小さい 600 (受けた側の rcv_mss が 600 に)
  put(c, 600);
  ms(300);
  get(s, 600);
  show("s read 600", s);
  // 読まないまま (TCP_INFO は行列を見ない) と、TCP_NODELAY の小さな書き
  setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
  for (int i = 0; i < 3; i++) {
    put(c, 10);
    ms(300);
  }
  show("c 3x10", c);
  show("s 3x10 unread", s);
  peer = lport(c);
  diag("diag v4", AF_INET, IPPROTO_TCP, ~0u, P, 1 << (INET_DIAG_INFO - 1) | 1 << (INET_DIAG_CONG - 1));
  diag("diag v4 cong", AF_INET, IPPROTO_TCP, ~0u, P, 1 << (INET_DIAG_CONG - 1));
  diag("diag v4 none", AF_INET, IPPROTO_TCP, ~0u, P, 0);
  get(s, 30);
  shutdown(c, SHUT_WR);
  ms(300);
  show("c fin_wait2", c);
  show("s close_wait", s);
  close(s);
  ms(300);
  show("c time_wait", c);
  close(c);
  diag("diag tw", AF_INET, IPPROTO_TCP, ~0u, P, 1 << (INET_DIAG_INFO - 1) | 1 << (INET_DIAG_CONG - 1));

  // getsockopt の長さ
  int x = socket(AF_INET, SOCK_STREAM, 0);
  struct ti t;
  int lens[] = {0, 1, 8, 100, 279, 280, 281, 4096, -1};
  for (unsigned i = 0; i < sizeof lens / sizeof *lens; i++) {
    socklen_t len = lens[i];
    char big[4096];
    memset(big, 0xee, sizeof big);
    int r = getsockopt(x, IPPROTO_TCP, TCP_INFO, big, &len);
    printf("len %d: %d %s -> %d first=%d", lens[i], r, r < 0 ? strerror(errno) : "ok", (int)len, (unsigned char)big[0]);
    if (r == 0 && lens[i] > 0 && lens[i] < 4096) printf(" after=%#x", (unsigned char)big[len]);
    printf("\n");
  }
  (void)t;

  // TCP_CONGESTION と TCP_CC_INFO
  char cc[32];
  int cl_lens[] = {16, 32, 3, 0};
  for (unsigned i = 0; i < sizeof cl_lens / sizeof *cl_lens; i++) {
    socklen_t cl = cl_lens[i];
    memset(cc, 'z', sizeof cc);
    int r = getsockopt(x, IPPROTO_TCP, TCP_CONGESTION, cc, &cl);
    printf("cong len %d: %d -> %u [", cl_lens[i], r, cl);
    for (unsigned k = 0; k < cl && k < 32; k++) putchar(cc[k] ? cc[k] : '.');
    printf("]\n");
  }
  const char *names[] = {"reno", "cubic", "bbr", "", "nosuch", "reno\0junk", "cubicx"};
  int nlen[] = {4, 5, 3, 0, 6, 9, 5};
  for (unsigned i = 0; i < sizeof names / sizeof *names; i++) {
    int r = setsockopt(x, IPPROTO_TCP, TCP_CONGESTION, names[i], nlen[i]);
    socklen_t cl = 16;
    memset(cc, 0, sizeof cc);
    getsockopt(x, IPPROTO_TCP, TCP_CONGESTION, cc, &cl);
    printf("set cong %s/%d: %d %s now %s\n", names[i], nlen[i], r, r < 0 ? strerror(errno) : "ok", cc);
  }
  socklen_t cl = 64;
  char cci[64];
  int r = getsockopt(x, IPPROTO_TCP, TCP_CC_INFO, cci, &cl);
  printf("cc_info: %d -> %u\n", r, cl);
  // reno のまま listen してつなぐ: 受けた側は listen しているものの写し、diag の CONG も
  setsockopt(x, IPPROTO_TCP, TCP_CONGESTION, "reno", 4);
  a.sin_port = htons(P + 1);
  setsockopt(x, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (bind(x, (void *)&a, sizeof a) || listen(x, 4)) printf("listen reno: %s\n", strerror(errno));
  int c2 = socket(AF_INET, SOCK_STREAM, 0);
  if (connect(c2, (void *)&a, sizeof a)) printf("connect reno: %s\n", strerror(errno));
  int s2 = accept(x, 0, 0);
  ms(300);
  peer = lport(c2);
  diag("diag reno", AF_INET, IPPROTO_TCP, ~0u, P + 1, 1 << (INET_DIAG_CONG - 1));
  cl = 16;
  memset(cc, 0, sizeof cc);
  getsockopt(s2, IPPROTO_TCP, TCP_CONGESTION, cc, &cl);
  printf("child cong: %s\n", cc);
  close(c2);
  close(s2);
  close(x);

  // TCP_MAXSEG を決めてから
  int ml = socket(AF_INET, SOCK_STREAM, 0);
  int mss = 1000;
  a.sin_port = htons(P + 2);
  setsockopt(ml, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (bind(ml, (void *)&a, sizeof a) || listen(ml, 4)) printf("listen mss: %s\n", strerror(errno));
  int mc = socket(AF_INET, SOCK_STREAM, 0);
  setsockopt(mc, IPPROTO_TCP, TCP_MAXSEG, &mss, sizeof mss);
  if (connect(mc, (void *)&a, sizeof a)) printf("connect mss: %s\n", strerror(errno));
  int ms_ = accept(ml, 0, 0);
  ms(300);
  brief = 0;
  show("maxseg c", mc);
  show("maxseg s", ms_);
  brief = 1;
  put(mc, 2500);
  ms(300);
  get(ms_, 2500);
  show("maxseg c sent 2500", mc);
  show("maxseg s read 2500", ms_);
  close(mc);
  close(ms_);
  close(ml);

  // IPv6
  int l6 = socket(AF_INET6, SOCK_STREAM, 0);
  struct sockaddr_in6 a6 = {.sin6_family = AF_INET6, .sin6_port = htons(P + 3), .sin6_addr = IN6ADDR_LOOPBACK_INIT};
  setsockopt(l6, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  if (bind(l6, (void *)&a6, sizeof a6) || listen(l6, 4)) printf("listen6: %s\n", strerror(errno));
  int c6 = socket(AF_INET6, SOCK_STREAM, 0);
  if (connect(c6, (void *)&a6, sizeof a6)) printf("connect6: %s\n", strerror(errno));
  int s6 = accept(l6, 0, 0);
  brief = 0;
  ms(300);
  show("c6", c6);
  show("s6", s6);
  put(c6, 100);
  ms(300);
  get(s6, 100);
  show("c6 sent 100", c6);
  show("s6 read 100", s6);
  peer = lport(c6);
  diag("diag v6", AF_INET6, IPPROTO_TCP, ~0u, P + 3, 1 << (INET_DIAG_INFO - 1) | 1 << (INET_DIAG_CONG - 1));
  close(c6);
  close(s6);
  close(l6);

  // UDP: TCP_INFO はない、diag にも INFO と CONG はつかない
  int u = socket(AF_INET, SOCK_DGRAM, 0);
  show("udp", u);
  a.sin_port = htons(P + 4);
  bind(u, (void *)&a, sizeof a);
  diag("diag udp", AF_INET, IPPROTO_UDP, ~0u, P + 4, 1 << (INET_DIAG_INFO - 1) | 1 << (INET_DIAG_CONG - 1));
  return 0;
}
