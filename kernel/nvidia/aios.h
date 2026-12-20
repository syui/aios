// aikernel (kernel/src/drivers/gpu/nvidia.rs) が、NVIDIA の部品とのつなぎ (os.c、kms.c) に出す口と、つなぎが aikernel に出す口。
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
enum { AIOS_NV_Q_IRQ, AIOS_NV_Q_FAULT, AIOS_NV_Q_GPU, AIOS_NV_Q_WORK, AIOS_NV_Q_CLOSE, AIOS_NV_Q_KMS, AIOS_NV_Q_DRM, AIOS_NV_Q_FENCE };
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
void aios_nv_get_page(aios_u64 pa); // 参照を 1 つ足す (返すのは put_pages)
aios_u32 aios_nv_page_refs(aios_u64 pa);
void *aios_nv_ram(aios_u64 pa); // RAM の番地の、カーネルのふつうの写し
// n ページをつづいた番地に写す (map はばらばらの pa[i]、map_range はつづいた pa から)
enum { AIOS_NV_CACHED, AIOS_NV_COMBINED, AIOS_NV_UNCACHED };
void *aios_nv_map(const aios_u64 *pa, aios_u64 n, aios_u32 mode);
void *aios_nv_map_range(aios_u64 pa, aios_u64 n, aios_u32 mode);
void aios_nv_unmap(void *va, aios_u64 n);

// ファイルをまるごと読む。答えは put_file に返すもの (読めなければ NULL)
void *aios_nv_file(const char *path, const void **p, aios_u32 *len);
// ファームウェアの画面: 物理の番地 (0 ならない) と、幅、高さ、1 行のバイト
void aios_nv_screen_hold(int on); // カーネルの字が画面のメモリにさわらないように
void aios_nv_screen(aios_u64 *base, aios_u32 *whp);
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
void aios_nv_pci_clear_master(aios_u64 dev);
aios_u32 aios_nv_irq(aios_u64 dev, void (*f)(void *), void *data); // MSI が来たら f(data)。番号 (0 はない)
void aios_nv_irq_free(aios_u64 dev, aios_u32 irq); // 戻ったら、f はもう動いていない

// いまのプロセスのメモリとの写し (できれば 1)
int aios_nv_copy_in(void *d, aios_u64 s, aios_u64 n);
int aios_nv_copy_out(aios_u64 d, const void *s, aios_u64 n);
// いまのプロセスの、続いた n ページを装置に見せる (できれば 1。p に 1 枚ずつ)。返すのは unpin
int aios_nv_pin(aios_u64 va, aios_u64 n, int write, void **p);
void aios_nv_unpin(void **p, aios_u64 n);
aios_u64 aios_nv_page_pa(void *page);
// いまのプロセスの n ページが装置のメモリの写しなら、その番地 (そうなら 1)
int aios_nv_device_pages(aios_u64 va, aios_u64 n, aios_u64 *pa);
void aios_nv_map_page(void *ctx, aios_u64 pa); // aios_nv_mmap から
// いまのプロセスの fd が /dev/nvidia* なら、aios_nv_open の答え (閉じられないように持つ。返すのは put_fd に owner で)
void *aios_nv_get_fd(int fd);
void aios_nv_put_fd(void *owner);
void *aios_nv_kms_fd(int fd);   // /dev/nvidia-modeset なら、aios_nv_kms_open の答え (持たない)
int aios_nv_is_fd(int fd);      // NVIDIA の装置 (どれでも) か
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
aios_u32 aios_nv_shutdown(void); // 始めた GPU をみな止める (使う人はもういない)。止めた数
// /proc/driver/nvidia の中身を p に (長さを返す): params と version と、gpus/*/information
enum { AIOS_NV_PARAMS, AIOS_NV_VERSION, AIOS_NV_GPU };
aios_u32 aios_nv_proc(aios_u32 what, aios_u32 minor, char *p, aios_u32 n);

// /dev/nvidiactl (minor は 255) と /dev/nvidiaMINOR。負の答えは -errno
void *aios_nv_open(aios_u32 minor, void *owner); // なければ NULL
void aios_nv_close(void *file);
long aios_nv_ioctl(void *file, aios_u32 cmd, aios_u64 arg);
aios_u32 aios_nv_poll(void *file);
void aios_nv_poll_shown(void *file);
// すぐ前の ioctl が決めた n ページの写し。中身は aios_nv_map_page(ctx, 番地) で 1 枚ずつ。*hold は、写しがなくなったら unhold に返す
// (RAM で NULL なら、借りているページ: 呼んだほうが 1 枚ずつ持つ)。答えは AIOS_NV_MAP_* (RAM か、装置のメモリのキャッシュのしかたに、書けるなら WRITE を足す)
int aios_nv_mmap(void *file, aios_u64 n, void *ctx, void **hold);
enum { AIOS_NV_MAP_WRITE = 1, AIOS_NV_MAP_RAM = 0, AIOS_NV_MAP_CACHED = 2, AIOS_NV_MAP_COMBINED = 4, AIOS_NV_MAP_UNCACHED = 6 };
void aios_nv_unhold(void *hold);

// /dev/nvidia-modeset (kms.c)
void *aios_nv_kms_open(void);
void aios_nv_kms_close(void *file);
long aios_nv_kms_ioctl(void *file, aios_u32 cmd, aios_u64 arg);
aios_u32 aios_nv_kms_poll(void *file);

// /dev/dri (drm.c)。形は nvdrm.rs と同じに
enum { AIOS_DRM_LAYERS = 8, AIOS_DRM_OPAQUE = 3 };
// blend は透けかた (pixel blend mode と alpha) を決められるか、rotate はできる向き (NvKmsRRParamsToCapBit のビット)
struct aios_drm_caps {
    aios_u32 gpu, heads, size[4]; // framebuffer のいちばん小さい幅と高さ、いちばん大きい幅と高さ
    aios_u32 cursor, cursor_blend, pitch, vidmem, kind, sems;
    aios_u64 cursor_formats, sem_stride, sem_max;
    aios_u32 layers[4];
    struct { aios_u64 formats; aios_u32 blend, rotate; } layer[AIOS_DRM_LAYERS];
};
// connector と encoder は DRM_MODE_CONNECTOR_* と DRM_MODE_ENCODER_*
struct aios_drm_display { aios_u32 handle, heads, index, connector, encoder; char path[64]; };
struct aios_drm_monitor { aios_u32 connected, vrr, width, height, edid; };
struct aios_drm_mode { aios_u32 clock, hz, h[5], v[4], flags; char name[32]; };
struct aios_drm_layer {
    void *surface; // なければ消す
    aios_u32 src[4];
    int dst[4];
    aios_u32 rotate, blend, alpha, space, full, yuv, tear, touched;
    int sem; // 待つ印の番号 (負はなし)
    aios_u32 pad;
};
struct aios_drm_head {
    aios_u32 active, vrr, displays, display[4], pad;
    struct aios_drm_mode mode;
    struct aios_drm_layer cursor, layer[AIOS_DRM_LAYERS];
};
struct aios_drm_surface { void *mem[3]; aios_u32 offset[3], pitch[3], w, h, format, explicit; aios_u64 modifier; };
enum { AIOS_DRM_FLIP, AIOS_DRM_DISPLAY };
void aios_nv_drm_event(void *data, aios_u32 what, aios_u32 v); // aikernel のもの: crtc v が映しかわった、出口 v が変わった
void *aios_nv_drm_start(aios_u32 bdf, void *data, struct aios_drm_caps *c);
int aios_nv_drm_listen(void *d);
void aios_nv_drm_stop(void *d);
int aios_nv_drm_own(void *d, int on);
int aios_nv_drm_crc(void *d, aios_u32 head, aios_u32 *v); // 3 組の (値, あるか)
aios_u32 aios_nv_drm_format(aios_u32 i);
aios_u32 aios_nv_drm_displays(void *d, aios_u32 *h, aios_u32 n);
int aios_nv_drm_display(void *d, aios_u32 h, struct aios_drm_display *o);
int aios_nv_drm_detect(void *d, aios_u32 h, struct aios_drm_monitor *m, aios_u8 *edid);
int aios_nv_drm_mode(void *d, aios_u32 h, aios_u32 i, struct aios_drm_mode *m);
int aios_nv_drm_mode_ok(void *d, aios_u32 h, const struct aios_drm_mode *m);
enum { AIOS_DRM_TILED = 1, AIOS_DRM_OFFSCREEN = 2, AIOS_DRM_UNCACHED = 4, AIOS_DRM_VIDMEM = 8 };
void *aios_nv_drm_alloc(void *d, aios_u64 size, aios_u32 flags, aios_u8 *compressible);
void *aios_nv_drm_import(void *d, aios_u64 size, aios_u64 p, aios_u64 n);
int aios_nv_drm_export(void *d, void *m, aios_u64 p, aios_u64 n);
void aios_nv_drm_free(void *d, void *m);
int aios_nv_drm_is_vidmem(void *m);
aios_u64 aios_nv_drm_map(void *d, void *m);
void aios_nv_drm_unmap(void *d, void *m, aios_u64 pa);
int aios_nv_drm_pages(void *d, void *m, void *ctx);
void *aios_nv_drm_surface(void *d, const struct aios_drm_surface *s);
void aios_nv_drm_free_surface(void *d, void *s);
int aios_nv_drm_commit(void *d, aios_u32 heads, const struct aios_drm_head *n, const struct aios_drm_head *o, int commit);
int aios_nv_drm_display_sem(void *d, aios_u32 i, int op);
void *aios_nv_drm_sem_import(void *d, aios_u64 p, aios_u64 n, void **map, void **max, aios_u64 *size);
void aios_nv_drm_sem_free(void *d, void *s);
enum { AIOS_DRM_SEM_BAD, AIOS_DRM_SEM_WAITING, AIOS_DRM_SEM_DONE };
int aios_nv_drm_sem_wait(void *d, void *s, void (*f)(void *), void *data, aios_u64 index, aios_u64 wait, aios_u64 next, void **h);
int aios_nv_drm_sem_unwait(void *d, void *s, aios_u64 index, aios_u64 wait, void *h);

// kms.c が os.c に頼むもの: 動いている GPU を info に並べて数を返す、使う・使い終わる (あれば 1)
aios_u32 aios_nv_gpu_list(void *info);
int aios_nv_gpu_use(aios_u32 id, int on, int reset_aware);
#endif
