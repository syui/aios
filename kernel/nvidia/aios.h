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
void aios_nv_yield(void);
void aios_nv_sleep_us(aios_u64 us); // 眠れないところなら回って待つ

void *aios_nv_alloc(aios_u64 size); // 16 バイトにそろえる。取れなければ NULL
void aios_nv_free(void *p);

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

// ---- つなぎのもの ----
int aios_nv_vsnprintf(char *buf, size_t size, const char *fmt, va_list ap); // fmt.c
// まだ書いていないものが呼ばれた: 場所ごとに 1 度だけ、名前を出す
void aios_nv_absent(const char *name, aios_u8 *said);
#define ABSENT() do { static aios_u8 said; aios_nv_absent(__func__, &said); } while (0)

// nvidia.rs が呼ぶもの。start は動かせなければ、しくじったところの名前 (動けば NULL)
const char *aios_nv_version(void);
const char *aios_nv_start(void);
void aios_nv_stop(void);
#endif
