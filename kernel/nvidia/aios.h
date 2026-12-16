// aikernel (kernel/src/nvidia.rs) が、NVIDIA の部品とのつなぎ (os.c、kms.c) に出す口と、つなぎが aikernel に出す口。
// 名前はみな aios_nv_ から。どちらの側も、ここと nvidia.rs の extern "C" を同じに
#ifndef AIOS_NV_H
#define AIOS_NV_H
#include <stdarg.h>
#include <stddef.h>

typedef unsigned char aios_u8;
typedef unsigned short aios_u16;
typedef unsigned int aios_u32;
typedef unsigned long long aios_u64;

// ---- aikernel のもの (nvidia.rs) ----
// 眠れるロックと待つところ。中身はみな 0 で始まる (sem の count だけ、はじめの数)
struct aios_sem { int count; aios_u32 waiters; };
struct aios_rw { int state; aios_u32 writers, waiters; };
struct aios_done { aios_u32 done, waiters; };
struct aios_spin { aios_u32 locked; };

void aios_nv_down(struct aios_sem *s);
int aios_nv_try_down(struct aios_sem *s);
void aios_nv_up(struct aios_sem *s);
void aios_nv_read(struct aios_rw *l);
int aios_nv_try_read(struct aios_rw *l);
void aios_nv_unread(struct aios_rw *l);
void aios_nv_write(struct aios_rw *l);
int aios_nv_try_write(struct aios_rw *l);
void aios_nv_unwrite(struct aios_rw *l);
void aios_nv_wait(struct aios_done *d); // シグナルでも戻る
void aios_nv_complete(struct aios_done *d);
aios_u64 aios_nv_spin(struct aios_spin *l); // 割り込みを止めて取る。返すのは前の割り込みの様子
void aios_nv_unspin(struct aios_spin *l, aios_u64 flags);
int aios_nv_may_sleep(void);
int aios_nv_in_isr(void); // GPU の割り込みの中か
void aios_nv_yield(void);
void aios_nv_sleep_us(aios_u64 us); // 眠れないところなら回って待つ
void aios_nv_spin_us(aios_u64 us);  // 眠らない

// あとでする仕事の列。どこからでも入れられ、列ごとに 1 つのスレッドが順にする
enum { AIOS_NV_Q_IRQ, AIOS_NV_Q_FAULT, AIOS_NV_Q_GPU, AIOS_NV_Q_WORK, AIOS_NV_Q_CLOSE };
void aios_nv_queue(aios_u32 q, void (*f)(void *), void *data);
void aios_nv_flush(aios_u32 q); // ここまでに入れたものが終わるまで待つ

// ns たったら 1 度、タイマのスレッドで f(data)。cancel は、呼んでいる途中なら終わるまで待つ
struct aios_timer { void (*f)(void *); void *data; };
void aios_nv_timer_set(struct aios_timer *t, aios_u64 ns);
void aios_nv_timer_cancel(struct aios_timer *t);

void *aios_nv_alloc(aios_u64 size); // 16 バイトにそろえる。取れなければ NULL
void aios_nv_free(void *p);

// 装置にわたす、続いた n ページ (0 にしてある)。番地は物理で、バスの番地も同じ。0 は取れなかった
aios_u64 aios_nv_pages(aios_u64 n);
void aios_nv_put_pages(aios_u64 pa, aios_u64 n);
void *aios_nv_ram(aios_u64 pa); // RAM の番地の、カーネルのふつうの写し
// n ページをつづいた番地に写す (map はばらばらの pa[i]、map_range はつづいた pa から)
enum { AIOS_NV_CACHED, AIOS_NV_COMBINED, AIOS_NV_UNCACHED };
void *aios_nv_map(const aios_u64 *pa, aios_u64 n, aios_u32 mode);
void *aios_nv_map_range(aios_u64 pa, aios_u64 n, aios_u32 mode);
void aios_nv_unmap(void *va, aios_u64 n);

// ファイルをまるごと読む。答えは put_file に返すもの (読めなければ NULL)
void *aios_nv_file(const char *path, const void **p, aios_u32 *len);
void aios_nv_put_file(void *h);

void aios_nv_log(const char *p, size_t n); // 行の途中でもよい (1 行たまるごとに出す)
void aios_nv_panic(const char *why) __attribute__((noreturn));

aios_u64 aios_nv_uptime_ns(void);
aios_u64 aios_nv_epoch_ns(void);
aios_u64 aios_nv_counter_hz(void);
aios_u32 aios_nv_cpus(void);
aios_u32 aios_nv_cpu(void);
void aios_nv_random(void *p, size_t n);
aios_u32 aios_nv_tid(void); // プロセスの中でなければ 0
aios_u32 aios_nv_pid(void);
aios_u32 aios_nv_euid(void);
int aios_nv_is_kthread(void);
int aios_nv_capable(aios_u32 cap);
void aios_nv_comm(char *p, size_t n);
aios_u64 aios_nv_user_top(void);
const char *aios_nv_release(void); // uname -r
int aios_nv_arg(const char *key, char *p, size_t n); // 起動の引数 key=VALUE。なければ 0
aios_u64 aios_nv_rsdp(void); // UEFI のくれた ACPI の RSDP の番地 (UEFI からでなければ 0)
int aios_nv_efi(void);

// PCI の装置 (0 はない)。size は 1、2、4
aios_u64 aios_nv_pci_find(aios_u32 domain, aios_u32 bus, aios_u32 slot, aios_u32 func);
aios_u32 aios_nv_pci_read(aios_u64 dev, aios_u32 off, aios_u32 size);
void aios_nv_pci_write(aios_u64 dev, aios_u32 off, aios_u32 size, aios_u32 v);
struct aios_pci { aios_u32 vendor, device, subvendor, subdevice, class, bus, slot, func; aios_u64 bar[6], size[6]; };
void aios_nv_pci_info(aios_u64 dev, struct aios_pci *p); // bar と size はメモリのものだけ (ほかは 0)
void aios_nv_pci_enable(aios_u64 dev);
aios_u32 aios_nv_irq(aios_u64 dev, void (*f)(void *), void *data); // MSI が来たら f(data)。番号 (0 はない)

// いまのプロセスのメモリとの写し (できれば 1)
int aios_nv_copy_in(void *d, aios_u64 s, aios_u64 n);
int aios_nv_copy_out(aios_u64 d, const void *s, aios_u64 n);
// いまのプロセスの fd が /dev/nvidia* なら、aios_nv_open の答え (閉じられないように持つ。返すのは put_fd に owner で)
void *aios_nv_get_fd(int fd);
void aios_nv_put_fd(void *owner);
int aios_nv_has_fd(aios_u32 minor); // いまのプロセスが /dev/nvidiaMINOR を開いているか
void aios_nv_poll_wake(void *file); // どこからでも

// ---- つなぎのもの ----
int aios_nv_vsnprintf(char *buf, size_t size, const char *fmt, va_list ap); // fmt.c
// まだ書いていないものが呼ばれた: 場所ごとに 1 度だけ、名前を出す
void aios_nv_absent(const char *name, aios_u8 *said);
#define ABSENT() do { static aios_u8 said; aios_nv_absent(__func__, &said); } while (0)

// nvidia.rs が呼ぶもの。start は動かせなければ、しくじったところの名前 (動けば NULL)
const char *aios_nv_version(void);
const char *aios_nv_start(void);
void aios_nv_stop(void);
const char *aios_nv_probe(aios_u64 dev, aios_u32 *minor); // start のあとで、GPU を 1 つ始める

// /dev/nvidiactl (minor は 255) と /dev/nvidiaMINOR。負の答えは -errno
void *aios_nv_open(aios_u32 minor, void *owner); // なければ NULL
void aios_nv_close(void *file);
long aios_nv_ioctl(void *file, aios_u32 cmd, aios_u64 arg);
aios_u32 aios_nv_poll(void *file);
// すぐ前の ioctl が決めた写し。pa は n ページの番地で、*hold を unhold に返すまで変わらない。答えは書けるか (1 か 0)
int aios_nv_mmap(void *file, aios_u64 n, const aios_u64 **pa, void **hold);
void aios_nv_unhold(void *hold);
#endif
