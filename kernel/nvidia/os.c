// RM (src/nvidia) が OS に求める関数のうち、aikernel が持つもの。型は NVIDIA のヘッダー (os-interface.h と nv.h) が見る。
// ふるまいは Linux 用のつなぎ (kernel-open/nvidia の os-interface.c、nv.c、os-registry.c) と同じに。中身は nvidia.rs の
// 小さな口 (aios.h) で。要るのにまだないものは ABSENT() (呼ばれたら 1 度だけ名前を出す)、aios にはいらないものは none.c
#define NV_DEFINE_REGISTRY_KEY_TABLE
#include "os-interface.h"
#include "nv.h"
#include "nv-reg.h"
#include "nvUnixVersion.h"
#include "aios.h"

// 起動の引数から上書きできるもの (ほかは nv-reg.h の既定のまま)
NvU64 os_page_size = 4096;
NvU64 os_page_mask = ~4095ull;
NvU8 os_page_shift = 12;
NvU64 os_max_page_size = 4096 << 10; // kalloc.rs の MAX_ORDER
NvBool os_cc_enabled, os_cc_sev_snp_enabled, os_cc_sme_enabled, os_cc_snp_vtom_enabled, os_cc_tdx_enabled, os_tdisp_enabled;
NvBool os_dma_buf_enabled, os_imex_channel_is_supported;
nv_cap_t *nvidia_caps_root;

static nv_state_t ctl; // /dev/nvidiactl の分
static NvU32 debug_level = ~0u;

static size_t len(const char *s)
{
    size_t n = 0;
    while (s[n]) n++;
    return n;
}

// ---- 出すもの ----

static struct aios_spin print_lock;
static char print_buf[1024];

static int print(const char *fmt, va_list ap)
{
    NvU64 f = aios_nv_spin(&print_lock);
    int n = aios_nv_vsnprintf(print_buf, sizeof print_buf, fmt, ap);
    aios_nv_log(print_buf, n < (int)sizeof print_buf ? n : sizeof print_buf - 1);
    aios_nv_unspin(&print_lock, f);
    return n;
}

int NV_API_CALL nv_printf(NvU32 level, const char *fmt, ...)
{
    int n = 0;
    if (level >= ((debug_level >> 4) & 3)) {
        va_list ap;
        va_start(ap, fmt);
        n = print(fmt, ap);
        va_end(ap);
    }
    return n;
}

int NV_API_CALL nv_dev_vprintf(struct nv_state_t *nv, NV_LOG_LEVEL level, const char *fmt, va_list ap)
{
    if (nv == NULL || nv == &ctl || level < NV_LOG_LEVEL_NOTICE)
        return 0;
    nv_printf(NV_DBG_ERRORS, "nvidia " NV_PCI_DEV_FMT ": ", NV_PCI_DEV_FMT_ARGS(nv));
    return print(fmt, ap);
}

void NV_API_CALL out_string(const char *s)
{
    aios_nv_log(s, len(s));
}

// Xid の知らせ (Linux では dev_err と trace へ)。文は RM が nv_printf でも出す
NV_STATUS NV_API_CALL nv_log_error(nv_state_t *nv, NvU32 xid, const char *fmt, va_list ap)
{
    return NV_OK;
}

void NV_API_CALL os_dbg_init(void)
{
    NvU32 v;
    if (rm_read_registry_dword(NULL, NULL, "ResmanDebugLevel", &v) == NV_OK && v != ~0u)
        debug_level = v;
}

void NV_API_CALL os_dbg_set_level(NvU32 v)
{
    debug_level = v;
}

void NV_API_CALL os_bug_check(NvU32 code, const char *why)
{
    aios_nv_panic(why);
}

// ---- メモリと文字 ----

NV_STATUS NV_API_CALL os_alloc_mem(void **p, NvU64 size)
{
    if (p == NULL)
        return NV_ERR_INVALID_ARGUMENT;
    *p = aios_nv_alloc(size);
    return *p ? NV_OK : NV_ERR_NO_MEMORY;
}

void NV_API_CALL os_free_mem(void *p)
{
    aios_nv_free(p);
}

void *NV_API_CALL os_mem_copy(void *d, const void *s, NvU32 n)
{
    return __builtin_memcpy(d, s, n);
}

void *NV_API_CALL os_mem_set(void *d, NvU8 c, NvU32 n)
{
    return __builtin_memset(d, c, n);
}

NvS32 NV_API_CALL os_mem_cmp(const NvU8 *a, const NvU8 *b, NvU32 n)
{
    return __builtin_memcmp(a, b, n);
}

// ユーザーのメモリ: ioctl をつなぐとき (N3) に
NV_STATUS NV_API_CALL os_memcpy_from_user(void *d, const void *s, NvU32 n)
{
    ABSENT();
    return NV_ERR_INVALID_POINTER;
}

NV_STATUS NV_API_CALL os_memcpy_to_user(void *d, const void *s, NvU32 n)
{
    ABSENT();
    return NV_ERR_INVALID_POINTER;
}

char *NV_API_CALL os_string_copy(char *d, const char *s)
{
    return __builtin_memcpy(d, s, len(s) + 1);
}

NvU32 NV_API_CALL os_string_length(const char *s)
{
    return len(s);
}

NvS32 NV_API_CALL os_string_compare(const char *a, const char *b)
{
    while (*a && *a == *b) a++, b++;
    return (NvU8)*a - (NvU8)*b;
}

// Linux の simple_strtoul (頭の空白と符号は見ない)
NvU32 NV_API_CALL os_strtoul(const char *s, char **end, NvU32 base)
{
    NvU64 v = 0;
    if ((base == 0 || base == 16) && s[0] == '0' && (s[1] | 32) == 'x' &&
        ((s[2] >= '0' && s[2] <= '9') || ((s[2] | 32) >= 'a' && (s[2] | 32) <= 'f'))) {
        s += 2;
        base = 16;
    } else if (base == 0) {
        base = s[0] == '0' ? 8 : 10;
    }
    for (;; s++) {
        NvU32 d = *s >= '0' && *s <= '9' ? *s - '0' : (*s | 32) >= 'a' && (*s | 32) <= 'z' ? (*s | 32) - 'a' + 10 : 99;
        if (d >= base) break;
        v = v * base + d;
    }
    if (end) *end = (char *)s;
    return v;
}

NvS32 NV_API_CALL os_snprintf(char *p, NvU32 size, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    int n = aios_nv_vsnprintf(p, size, fmt, ap);
    va_end(ap);
    return n;
}

NvU64 NV_API_CALL os_get_reclaimable_memory_usage(void)
{
    return 0; // 返せるページキャッシュの分。空きの数 (nv_get_num_phys_pages など) をつなぐときに
}

NvU64 NV_API_CALL os_get_max_user_va(void)
{
    return aios_nv_user_top();
}

// ---- 時計と CPU ----

NV_STATUS NV_API_CALL os_get_system_time(NvU32 *s, NvU32 *us)
{
    NvU64 t = aios_nv_epoch_ns();
    *s = t / 1000000000;
    *us = t % 1000000000 / 1000;
    return NV_OK;
}

// Linux では tick ごとに進む粗い時計。aios の時計は読むだけなら軽いので、どちらも細かいもの
NvU64 NV_API_CALL os_get_monotonic_time_ns(void)
{
    return aios_nv_uptime_ns();
}

NvU64 NV_API_CALL os_get_monotonic_time_ns_hr(void)
{
    return aios_nv_uptime_ns();
}

NvU64 NV_API_CALL os_get_monotonic_tick_resolution_ns(void)
{
    return 1;
}

NV_STATUS NV_API_CALL os_delay(NvU32 ms)
{
    aios_nv_sleep_us(ms * 1000ull);
    return NV_OK;
}

// 短いもの: 眠らずに回る (Linux の udelay)
NV_STATUS NV_API_CALL os_delay_us(NvU32 us)
{
    NvU64 end = aios_nv_uptime_ns() + us * 1000ull;
    while (aios_nv_uptime_ns() < end)
        __builtin_ia32_pause();
    return NV_OK;
}

NvU64 NV_API_CALL os_get_cpu_frequency(void)
{
    return aios_nv_counter_hz();
}

NvU32 NV_API_CALL os_get_cpu_count(void)
{
    return aios_nv_cpus();
}

NvU32 NV_API_CALL os_get_cpu_number(void)
{
    return aios_nv_cpu();
}

NV_STATUS NV_API_CALL os_get_random_bytes(NvU8 *p, NvU16 n)
{
    aios_nv_random(p, n);
    return NV_OK;
}

void NV_API_CALL os_flush_cpu_write_combine_buffer(void)
{
    __asm__ volatile("sfence" ::: "memory");
}

NvU8 NV_API_CALL os_io_read_byte(NvU32 a) { NvU8 v; __asm__ volatile("inb %w1, %0" : "=a"(v) : "Nd"(a)); return v; }
NvU16 NV_API_CALL os_io_read_word(NvU32 a) { NvU16 v; __asm__ volatile("inw %w1, %0" : "=a"(v) : "Nd"(a)); return v; }
NvU32 NV_API_CALL os_io_read_dword(NvU32 a) { NvU32 v; __asm__ volatile("inl %w1, %0" : "=a"(v) : "Nd"(a)); return v; }
void NV_API_CALL os_io_write_byte(NvU32 a, NvU8 v) { __asm__ volatile("outb %0, %w1" :: "a"(v), "Nd"(a)); }
void NV_API_CALL os_io_write_word(NvU32 a, NvU16 v) { __asm__ volatile("outw %0, %w1" :: "a"(v), "Nd"(a)); }
void NV_API_CALL os_io_write_dword(NvU32 a, NvU32 v) { __asm__ volatile("outl %0, %w1" :: "a"(v), "Nd"(a)); }

// ---- ロックと待つところ ----

static NV_STATUS alloc_zero(void **p, NvU64 n)
{
    NV_STATUS s = os_alloc_mem(p, n);
    if (s == NV_OK) __builtin_memset(*p, 0, n);
    return s;
}

NvBool NV_API_CALL os_semaphore_may_sleep(void)
{
    return aios_nv_may_sleep();
}

NvBool NV_API_CALL os_is_isr(void)
{
    return NV_FALSE; // 割り込みをつなぐとき (N2) に
}

void *NV_API_CALL os_alloc_semaphore(NvU32 n)
{
    struct aios_sem *s;
    if (alloc_zero((void **)&s, sizeof *s) != NV_OK)
        return NULL;
    s->count = n;
    return s;
}

void NV_API_CALL os_free_semaphore(void *s)
{
    os_free_mem(s);
}

NV_STATUS NV_API_CALL os_acquire_semaphore(void *s)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_INVALID_REQUEST;
    aios_nv_down(s);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_release_semaphore(void *s)
{
    aios_nv_up(s);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_alloc_mutex(void **m)
{
    *m = os_alloc_semaphore(1);
    return *m ? NV_OK : NV_ERR_NO_MEMORY;
}

void NV_API_CALL os_free_mutex(void *m)
{
    os_free_mem(m);
}

NV_STATUS NV_API_CALL os_acquire_mutex(void *m)
{
    return os_acquire_semaphore(m);
}

void NV_API_CALL os_release_mutex(void *m)
{
    aios_nv_up(m);
}

void *NV_API_CALL os_alloc_rwlock(void)
{
    void *l;
    return alloc_zero(&l, sizeof(struct aios_rw)) == NV_OK ? l : NULL;
}

void NV_API_CALL os_free_rwlock(void *l)
{
    os_free_mem(l);
}

NV_STATUS NV_API_CALL os_acquire_rwlock_read(void *l)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_INVALID_REQUEST;
    aios_nv_read(l);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_acquire_rwlock_write(void *l)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_INVALID_REQUEST;
    aios_nv_write(l);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_cond_acquire_rwlock_read(void *l)
{
    return aios_nv_try_read(l) ? NV_OK : NV_ERR_TIMEOUT_RETRY;
}

NV_STATUS NV_API_CALL os_cond_acquire_rwlock_write(void *l)
{
    return aios_nv_try_write(l) ? NV_OK : NV_ERR_TIMEOUT_RETRY;
}

void NV_API_CALL os_release_rwlock_read(void *l)
{
    aios_nv_unread(l);
}

void NV_API_CALL os_release_rwlock_write(void *l)
{
    aios_nv_unwrite(l);
}

NV_STATUS NV_API_CALL os_alloc_spinlock(void **l)
{
    return alloc_zero(l, sizeof(struct aios_spin));
}

void NV_API_CALL os_free_spinlock(void *l)
{
    os_free_mem(l);
}

NvU64 NV_API_CALL os_acquire_spinlock(void *l)
{
    return aios_nv_spin(l);
}

void NV_API_CALL os_release_spinlock(void *l, NvU64 flags)
{
    aios_nv_unspin(l, flags);
}

NV_STATUS NV_API_CALL os_alloc_wait_queue(os_wait_queue **q)
{
    return alloc_zero((void **)q, sizeof(struct aios_done));
}

void NV_API_CALL os_free_wait_queue(os_wait_queue *q)
{
    os_free_mem(q);
}

void NV_API_CALL os_wait_interruptible(os_wait_queue *q)
{
    aios_nv_wait((struct aios_done *)q);
}

void NV_API_CALL os_wake_up(os_wait_queue *q)
{
    aios_nv_complete((struct aios_done *)q);
}

NV_STATUS NV_API_CALL os_schedule(void)
{
    if (!aios_nv_may_sleep())
        return NV_ERR_ILLEGAL_ACTION;
    aios_nv_yield();
    return NV_OK;
}

// ---- 呼んだプロセス ----

NvU32 NV_API_CALL os_get_current_process(void)
{
    return aios_nv_pid();
}

NvU32 NV_API_CALL os_get_current_process_flags(void)
{
    return aios_nv_is_kthread() ? OS_CURRENT_PROCESS_FLAG_KERNEL_THREAD : OS_CURRENT_PROCESS_FLAG_NONE;
}

void NV_API_CALL os_get_current_process_name(char *p, NvU32 n)
{
    aios_nv_comm(p, n);
}

NV_STATUS NV_API_CALL os_get_current_thread(NvU64 *t)
{
    *t = aios_nv_tid();
    return NV_OK;
}

NV_STATUS NV_API_CALL os_get_euid(NvU32 *u)
{
    *u = aios_nv_euid();
    return NV_OK;
}

NvBool NV_API_CALL os_is_administrator(void)
{
    return aios_nv_capable(21); // CAP_SYS_ADMIN
}

NvBool NV_API_CALL os_check_access(RsAccessRight right)
{
    switch (right) {
    case RS_ACCESS_PERFMON: return aios_nv_capable(38); // CAP_PERFMON
    case RS_ACCESS_NICE: return aios_nv_capable(23);    // CAP_SYS_NICE
    default: return NV_FALSE;
    }
}

// pid の名前空間: いちばん外の番号をそのまま持つ (中の番号に直すのは、ユーザーのプログラムが使うようになってから)
void *NV_API_CALL os_get_pid_info(void)
{
    return (void *)(NvU64)aios_nv_pid();
}

void NV_API_CALL os_put_pid_info(void *p)
{
}

NV_STATUS NV_API_CALL os_find_ns_pid(void *p, NvU32 *pid)
{
    if (p == NULL || pid == NULL)
        return NV_ERR_INVALID_ARGUMENT;
    *pid = (NvU64)p;
    return NV_OK;
}

NvBool NV_API_CALL os_is_init_ns(void)
{
    return NV_TRUE;
}

NV_STATUS NV_API_CALL os_get_version_info(os_version_info *v)
{
    const char *s = aios_nv_release();
    char *e;
    v->os_build_version_str = s;
    v->os_build_date_plus_str = "aios";
    v->os_major_version = os_strtoul(s, &e, 10);
    v->os_minor_version = *e == '.' ? os_strtoul(e + 1, &e, 10) : 0;
    v->os_build_number = *e == '.' ? os_strtoul(e + 1, &e, 10) : 0;
    return NV_OK;
}

NV_STATUS NV_API_CALL os_device_vm_present(void)
{
    return NV_ERR_NOT_SUPPORTED;
}

// ---- 設定 (Linux のモジュールの引数) ----

// nv-reg.h の既定を RM の registry に入れ、起動の引数 nvidia.NVreg_RegistryDwords=名前=値;… と nvidia.NVreg_RmMsg=… を
// (Linux でモジュールが組みこみのときと同じ名前)
NV_STATUS NV_API_CALL os_registry_init(void)
{
    static char v[512];
    if (aios_nv_arg("nvidia.NVreg_RmMsg", v, sizeof v))
        rm_write_registry_string(NULL, NULL, "RmMsg", v, len(v));
    if (aios_nv_arg("nvidia.NVreg_RegistryDwords", v, sizeof v))
        rm_parse_option_string(NULL, v);
    for (nv_parm_t *e = nv_parms; e->name; e++)
        rm_write_registry_dword(NULL, NULL, e->name, *e->data);
    return NV_OK;
}

// ---- PCI、ACPI、UEFI、ファームウェア ----

void *NV_API_CALL os_pci_init_handle(NvU32 domain, NvU8 bus, NvU8 slot, NvU8 func, NvU16 *vendor, NvU16 *device)
{
    NvU64 d = aios_nv_pci_find(domain, bus, slot, func);
    if (d) {
        if (vendor) *vendor = aios_nv_pci_read(d, 0, 2);
        if (device) *device = aios_nv_pci_read(d, 2, 2);
    }
    return (void *)d;
}

#define CFG_MAX 4096

NV_STATUS NV_API_CALL os_pci_read_byte(void *h, NvU32 off, NvU8 *v)
{
    *v = off < CFG_MAX ? aios_nv_pci_read((NvU64)h, off, 1) : 0xff;
    return off < CFG_MAX ? NV_OK : NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_pci_read_word(void *h, NvU32 off, NvU16 *v)
{
    *v = off < CFG_MAX ? aios_nv_pci_read((NvU64)h, off, 2) : 0xffff;
    return off < CFG_MAX ? NV_OK : NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_pci_read_dword(void *h, NvU32 off, NvU32 *v)
{
    *v = off < CFG_MAX ? aios_nv_pci_read((NvU64)h, off, 4) : 0xffffffff;
    return off < CFG_MAX ? NV_OK : NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_pci_write_word(void *h, NvU32 off, NvU16 v)
{
    if (off >= CFG_MAX)
        return NV_ERR_NOT_SUPPORTED;
    aios_nv_pci_write((NvU64)h, off, 2, v);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_pci_write_dword(void *h, NvU32 off, NvU32 v)
{
    if (off >= CFG_MAX)
        return NV_ERR_NOT_SUPPORTED;
    aios_nv_pci_write((NvU64)h, off, 4, v);
    return NV_OK;
}

NV_STATUS NV_API_CALL os_enable_pci_req_atomics(void *h, enum os_pci_req_atomics_type t)
{
    return NV_ERR_NOT_SUPPORTED;
}

NvBool NV_API_CALL os_is_efi_enabled(void)
{
    return aios_nv_efi();
}

NV_STATUS NV_API_CALL os_get_acpi_rsdp_from_uefi(NvU32 *pa)
{
    NvU64 v = aios_nv_rsdp();
    if (pa == NULL)
        return NV_ERR_INVALID_STATE;
    *pa = v >> 32 ? 0 : v;
    return *pa ? NV_OK : NV_ERR_OPERATING_SYSTEM;
}

// 机の PC の板では、どの装置にも NVIF や WMMX はない (ノート PC の画面の切りかえのもの)
void NV_API_CALL nv_acpi_methods_init(NvU32 *present)
{
    if (present) *present = 0;
}

void NV_API_CALL nv_acpi_methods_uninit(void)
{
}

NV_STATUS NV_API_CALL nv_acpi_dsm_method(nv_state_t *nv, NvU8 *guid, NvU32 rev, NvBool nvpcf, NvU32 fn, void *args, NvU16 nargs, NvU32 *status, void *out, NvU16 *nout)
{
    return NV_ERR_NOT_SUPPORTED;
}

// GSP のファームウェア (/lib/firmware/nvidia/VERSION/gsp_ga10x.bin など): N2
const void *NV_API_CALL nv_get_firmware(nv_state_t *nv, nv_firmware_type_t type, nv_firmware_chip_family_t family, const void **buf, NvU32 *size)
{
    ABSENT();
    return NULL;
}

void NV_API_CALL nv_put_firmware(const void *h)
{
}

void NV_API_CALL nv_get_screen_info(nv_state_t *nv, NvU64 *pa, NvU32 *w, NvU32 *h, NvU32 *depth, NvU32 *pitch, NvU64 *size)
{
    ABSENT(); // UEFI の GOP の画面: N2
    *pa = *size = 0;
    *w = *h = *depth = *pitch = 0;
}

void NV_API_CALL nv_get_updated_emu_seg(NvU32 *start, NvU32 *end)
{
}

// ---- 装置のメモリの写し: N2 ----

void *NV_API_CALL os_map_kernel_space(NvU64 pa, NvU64 size, NvU32 mode)
{
    ABSENT();
    return NULL;
}

void NV_API_CALL os_unmap_kernel_space(void *p, NvU64 size)
{
    ABSENT();
}

void *NV_API_CALL os_map_device_paddr_range_protected(NvU64 pa, NvU64 size)
{
    return NULL;
}

void *NV_API_CALL nv_alloc_kernel_mapping(nv_state_t *nv, void *alloc, NvU64 page, NvU32 off, NvU64 size, void **priv)
{
    ABSENT();
    return NULL;
}

void NV_API_CALL nv_free_kernel_mapping(nv_state_t *nv, void *alloc, void *p, void *priv)
{
    ABSENT();
}

NV_STATUS NV_API_CALL nv_alloc_user_mapping(nv_state_t *nv, void *alloc, NvU64 page, NvU32 off, NvU64 size, NvU32 prot, NvU64 *va, void **priv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

void NV_API_CALL nv_free_user_mapping(nv_state_t *nv, void *alloc, NvU64 va, void *priv)
{
    ABSENT();
}

NV_STATUS NV_API_CALL os_lookup_user_io_memory(void *va, NvU64 pages, NvU64 **pte)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

nv_alloc_mapping_list_node_t **NV_API_CALL nv_acquire_file_va(nv_file_private_t *f, NvBool write)
{
    ABSENT();
    return NULL;
}

void NV_API_CALL nv_release_file_va(nv_file_private_t *f, NvBool write)
{
    ABSENT();
}

void NV_API_CALL nv_acquire_mmap_lock(nv_state_t *nv)
{
    ABSENT();
}

void NV_API_CALL nv_release_mmap_lock(nv_state_t *nv)
{
    ABSENT();
}

NvBool NV_API_CALL nv_get_all_mappings_revoked_locked(nv_state_t *nv)
{
    ABSENT();
    return NV_FALSE;
}

void NV_API_CALL nv_set_safe_to_mmap_locked(nv_state_t *nv, NvBool safe)
{
    ABSENT();
}

NV_STATUS NV_API_CALL nv_revoke_gpu_mappings(nv_state_t *nv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

// ---- DMA のページ: N2 ----

NV_STATUS NV_API_CALL nv_alloc_pages(nv_state_t *nv, NvU32 n, NvU64 page, NvBool contig, NvU32 cache, NvBool zero, NvBool unenc, NvS32 node, NvU64 *pte, void **priv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL nv_free_pages(nv_state_t *nv, NvU32 n, NvBool contig, NvU32 cache, void *priv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_alloc_pages_node(NvS32 node, NvU32 size, NvU32 flags, NvU64 *pa)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_get_page(NvU64 pa)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_put_page(NvU64 pa)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NvU32 NV_API_CALL os_get_page_refcount(NvU64 pa)
{
    ABSENT();
    return 0;
}

NvU32 NV_API_CALL os_count_tail_pages(NvU64 pa)
{
    return 1;
}

NV_STATUS NV_API_CALL os_lock_user_pages(void *va, NvU64 n, void **pages, NvU32 flags)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL os_unlock_user_pages(NvU64 n, void *pages, NvU32 flags)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL nv_dma_map_alloc(nv_dma_device_t *d, NvU64 n, NvU64 *pte, NvBool contig, NvBool encrypted, void **priv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL nv_dma_unmap_alloc(nv_dma_device_t *d, NvU64 n, NvU64 *pte, void **priv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

void NV_API_CALL nv_dma_release_dma_buf(nv_dma_buf_t *b)
{
    ABSENT();
}

NvBool NV_API_CALL nv_requires_dma_remap(nv_state_t *nv)
{
    return NV_FALSE; // IOMMU は使わない: 物理の番地がそのままバスの番地
}

void NV_API_CALL nv_set_dma_address_size(nv_state_t *nv, NvU32 bits)
{
    nv->dma_mask = bits >= 64 ? ~0ull : (1ull << bits) - 1;
}

NV_STATUS NV_API_CALL nv_register_user_pages(nv_state_t *nv, NvU64 n, NvU64 *pa, void *import, void **priv, NvBool unenc)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

void NV_API_CALL nv_unregister_user_pages(nv_state_t *nv, NvU64 n, void **import, void **priv)
{
    ABSENT();
}

NV_STATUS NV_API_CALL nv_register_phys_pages(nv_state_t *nv, NvU64 *pa, NvU64 n, NvU32 cache, void **priv)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

void NV_API_CALL nv_unregister_phys_pages(nv_state_t *nv, void *priv)
{
    ABSENT();
}

NV_STATUS NV_API_CALL nv_get_num_phys_pages(void *alloc, NvU32 *n)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

NV_STATUS NV_API_CALL nv_get_phys_pages(void *alloc, void *pages, NvU32 *n)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

// ---- 割り込みのあとの仕事とタイマー: N2 ----

NV_STATUS NV_API_CALL os_queue_work_item(struct os_work_queue *q, void *data)
{
    ABSENT();
    return NV_ERR_NOT_READY;
}

NV_STATUS NV_API_CALL os_flush_work_queue(struct os_work_queue *q, NvBool unload)
{
    return NV_OK; // 列はいつも空
}

NvBool NV_API_CALL os_is_queue_flush_ongoing(struct os_work_queue *q)
{
    return NV_FALSE;
}

void NV_API_CALL nv_create_nano_timer(nv_state_t *nv, void *ev, nv_nano_timer_t **t)
{
    ABSENT();
    *t = NULL;
}

void NV_API_CALL nv_start_nano_timer(nv_state_t *nv, nv_nano_timer_t *t, NvU64 ns)
{
    ABSENT();
}

void NV_API_CALL nv_cancel_nano_timer(nv_state_t *nv, nv_nano_timer_t *t)
{
}

void NV_API_CALL nv_destroy_nano_timer(nv_state_t *nv, nv_nano_timer_t *t)
{
}

NvS32 NV_API_CALL nv_start_rc_timer(nv_state_t *nv)
{
    ABSENT();
    return -1;
}

NvS32 NV_API_CALL nv_stop_rc_timer(nv_state_t *nv)
{
    return nv->rc_timer_enabled ? 0 : -1;
}

nv_soc_irq_type_t NV_API_CALL nv_get_current_irq_type(nv_state_t *nv)
{
    return NV_SOC_IRQ_INVALID_TYPE;
}

// ---- /dev/nvidia* を開いたものと、装置の一覧: N2 と N3 ----

nv_state_t *NV_API_CALL nv_get_ctl_state(void)
{
    return &ctl;
}

nv_state_t *NV_API_CALL nv_get_adapter_state(NvU32 domain, NvU8 bus, NvU8 slot)
{
    return NULL; // GPU はまだ持たない
}

NvU32 NV_API_CALL nv_get_dev_minor(nv_state_t *nv)
{
    return nv == &ctl ? 255 : 0;
}

NvBool NV_API_CALL nv_match_gpu_os_info(nv_state_t *nv, void *info)
{
    ABSENT();
    return NV_FALSE;
}

NvBool NV_API_CALL nv_is_gpu_accessible(nv_state_t *nv)
{
    ABSENT();
    return NV_FALSE;
}

nv_file_private_t *NV_API_CALL nv_get_file_private(NvS32 fd, void **priv)
{
    ABSENT();
    return NULL;
}

void NV_API_CALL nv_put_file_private(void *priv)
{
    ABSENT();
}

nv_state_t *NV_API_CALL nv_get_state_ptr_from_nvfp(nv_file_private_t *f)
{
    ABSENT();
    return NULL;
}

void NV_API_CALL nv_inc_alloc_refcount(void *alloc)
{
    ABSENT();
}

void NV_API_CALL nv_dec_alloc_refcount(nv_state_t *nv, void *alloc)
{
    ABSENT();
}

void NV_API_CALL nv_post_event(nv_event_t *ev, NvHandle h, NvU32 index, NvU32 info32, NvU16 info16, NvBool valid)
{
    ABSENT();
}

NvS32 NV_API_CALL nv_get_event(nv_file_private_t *f, nv_event_t *ev, NvU32 *pending)
{
    ABSENT();
    return NV_ERR_GENERIC;
}

NV_STATUS NV_API_CALL os_read_file(void *h, NvU8 *p, NvU64 n, NvU64 off)
{
    ABSENT();
    return NV_ERR_NOT_SUPPORTED;
}

void NV_API_CALL os_close_file(void *h)
{
    ABSENT();
}

// ---- nvidia.rs が呼ぶもの ----

const char *aios_nv_kms_start(void);
void aios_nv_kms_stop(void);

const char *aios_nv_version(void)
{
    return NV_VERSION_STRING;
}

// Linux の nvidia.ko と nvidia-modeset.ko を入れたときの順に (GPU を探す前まで)
const char *aios_nv_start(void)
{
    ctl.os_state = &ctl;
    ctl.flags = NV_FLAG_CONTROL;
    if (!rm_init_rm(NULL))
        return "rm_init_rm";
    const char *bad = aios_nv_kms_start();
    if (bad)
        rm_shutdown_rm(NULL);
    return bad;
}

void aios_nv_stop(void)
{
    aios_nv_kms_stop();
    rm_shutdown_rm(NULL);
}
