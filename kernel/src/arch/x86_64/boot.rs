// 起きるところ。入口は 2 つ:
//   PVH (QEMU の -kernel に ELF を渡したとき。Xen の HVM direct boot): 32 ビットの保護モードでページ表なし、ebx に
//     hvm_start_info (コマンドライン、メモリマップ、RSDP)。QEMU は ELF の物理アドレス (2 MiB) に置く
//   UEFI: PE/COFF の入口 efi_entry (efi.rs と efientry.rs) から、カーネルを置くところへ写したあとで
// どちらも primary64 (64 ビット、1:1 の写し) に来て、ページ表を作り、上のアドレスの kmain へ跳ぶ (memlayout.rs):
//   PML4[0]    いま走っているところの 1 GiB を 1:1 (memlayout::protect が外す。2 つめからの CPU を起こすあいだだけ、踏み台の
//              1 ページを写す: smpboot.rs)
//   PML4[273]  物理メモリの写し (KBASE): 0 から BOOT_RAM まで 2 MiB ずつ、その先は (CPU にあれば) 1 GiB ずつ。RAM の大きさが
//              わかったら set_ram がなおす
//   PML4[402]  装置 (map_device) と、カーネルのスタック (kstack.rs)
//   PML4[511]  カーネル (KTEXT + 2 MiB から): 置かれたところを 2 MiB ずつ。はじめは書けて走らせられる (手当てがコードを書きかえる
//              ので)。それが済んだら、memlayout::protect がどちらかだけにする
use super::memlayout::{BOOT_RAM, DEV_PDS, KBASE, KTEXT, VMAP_VA, p2v};

core::arch::global_asm!(
    r#"
.section .text.boot, "ax"
.code64
.global _start
_start:
    .ascii  "MZ"                    // PE/COFF の印
    .skip   14
    .quad   _image_size             // image_size (bss まで。arm64 の Image と同じところ: efi.rs が読む)
    .skip   36
    .long   pe_header - _start      // 0x3c: PE ヘッダーの場所
pe_header:
    .ascii  "PE\0\0"
    .short  0x8664                  // Machine: x86-64
    .short  2                       // NumberOfSections
    .long   0, 0, 0                 // TimeDateStamp, PointerToSymbolTable, NumberOfSymbols
    .short  opt_end - opt_header    // SizeOfOptionalHeader
    .short  0x206                   // EXECUTABLE_IMAGE | LINE_NUMS_STRIPPED | DEBUG_STRIPPED
opt_header:
    .short  0x20b                   // PE32+
    .byte   0x02, 0x14              // リンカの版
    .long   _pe_text_size           // SizeOfCode
    .long   _pe_data_raw            // SizeOfInitializedData
    .long   0                       // SizeOfUninitializedData
    .long   _efi_entry_rva          // AddressOfEntryPoint
    .long   0x1000                  // BaseOfCode
    .quad   0                       // ImageBase
    .long   0x1000                  // SectionAlignment
    .long   0x1000                  // FileAlignment
    .short  0, 0, 0, 0, 0, 0        // OS / Image / Subsystem の版
    .long   0                       // Win32VersionValue
    .long   _pe_image_size          // SizeOfImage
    .long   0x1000                  // SizeOfHeaders
    .long   0                       // CheckSum
    .short  10                      // Subsystem: EFI アプリ
    .short  0                       // DllCharacteristics
    .quad   0, 0, 0, 0              // Stack / Heap の Reserve, Commit
    .long   0                       // LoaderFlags
    .long   6                       // NumberOfRvaAndSizes
    .quad   0, 0, 0, 0, 0, 0        // データディレクトリ (再配置はなく、どこに置かれてもよい)
opt_end:
    .ascii  ".text\0\0\0"
    .long   _pe_text_size           // VirtualSize
    .long   0x1000                  // VirtualAddress
    .long   _pe_text_size           // SizeOfRawData
    .long   0x1000                  // PointerToRawData
    .long   0, 0                    // PointerToRelocations, PointerToLinenumbers
    .short  0, 0
    .long   0x60000020              // code | execute | read
    .ascii  ".data\0\0\0"
    .long   _pe_data_virt           // VirtualSize (bss とスタックまで)
    .long   _pe_data_rva            // VirtualAddress
    .long   _pe_data_raw            // SizeOfRawData
    .long   _pe_data_rva            // PointerToRawData
    .long   0, 0
    .short  0, 0
    .long   0xc0000040              // initialized data | read | write

    .balign 4096
// PVH の入口 (32 ビット)。ELF の物理アドレスのままに置かれているので、番地はリンクしたものから引いて出す
.code32
pvh_start:
    cli
    cld
    movl    %ebx, %esi              // hvm_start_info
    // 1:1 の 1 GiB (primary64 がもう一度同じものを書く)
    movl    $(boot_pd_id - {ktext}), %edi
    movl    $0x83, %eax             // P | RW | PS
    xorl    %ecx, %ecx
1:  movl    %eax, (%edi, %ecx, 8)
    movl    $0, 4(%edi, %ecx, 8)
    addl    $0x200000, %eax
    incl    %ecx
    cmpl    $512, %ecx
    jb      1b
    movl    $(boot_pd_id - {ktext} + 3), boot_pdpt_id - {ktext}
    movl    $0, boot_pdpt_id - {ktext} + 4
    movl    $(boot_pdpt_id - {ktext} + 3), boot_pml4 - {ktext}
    movl    $0, boot_pml4 - {ktext} + 4
    movl    $(boot_pml4 - {ktext}), %eax
    movl    %eax, %cr3
    movl    %cr4, %eax
    orl     $0x20, %eax             // PAE
    movl    %eax, %cr4
    movl    $0xc0000080, %ecx       // EFER
    rdmsr
    orl     $0x100, %eax            // LME
    wrmsr
    movl    %cr0, %eax
    orl     $0x80000001, %eax       // PG | PE
    movl    %eax, %cr0
    lgdt    boot_gdt_ptr - {ktext}
    ljmp    $0x10, $(2f - {ktext})
.code64
2:  movl    %esi, %edi
    leaq    _start(%rip), %rsi
    jmp     primary64

// rdi = hvm_start_info (PVH でなければ 0)、rsi = カーネルを置いたところ (物理、2 MiB にそろえたもの)。いま走っているのが
// そことはかぎらない (UEFI は、写したもとで走ったまま)。64 ビット、1:1 の写し、割り込みは止めてある
.global primary64
primary64:
    cli
    cld
    movq    %rdi, %r12
    movq    %rsi, %r13
    leaq    _start(%rip), %r15
    movq    %r13, %r14
    subq    %r15, %r14              // 置いたところ - いま走っているところ

    // bss を消す (ページ表もここにある)。PVH はいま使っている表が bss の中なので、表のあるところ (頭) は消さない:
    // QEMU が ELF の bss を 0 にしている
    testq   %r12, %r12
    jnz     1f
    leaq    __bss_start(%rip), %rdi
    leaq    __bss_end(%rip), %rcx
    subq    %rdi, %rcx
    addq    %r14, %rdi
    xorl    %eax, %eax
    shrq    $3, %rcx
    rep     stosq
1:
    // 1:1: いま走っているところの 1 GiB
    leaq    boot_pd_id(%rip), %rbx
    addq    %r14, %rbx
    movq    %r15, %rax
    shrq    $30, %rax
    movq    %rax, %rdx
    shlq    $30, %rdx
    orq     $0x83, %rdx
    xorl    %ecx, %ecx
2:  movq    %rdx, (%rbx, %rcx, 8)
    addq    $0x200000, %rdx
    incl    %ecx
    cmpl    $512, %ecx
    jb      2b
    leaq    boot_pdpt_id(%rip), %rsi
    addq    %r14, %rsi
    leaq    3(%rbx), %rdx
    movq    %rdx, (%rsi, %rax, 8)
    leaq    boot_pml4(%rip), %r11
    addq    %r14, %r11
    leaq    3(%rsi), %rdx
    movq    %rdx, (%r11)

    // カーネル: KTEXT + 2 MiB から (P RW A D PS G)
    leaq    boot_pd_hi(%rip), %rbx
    addq    %r14, %rbx
    leaq    _start(%rip), %rax
    leaq    __kernel_end(%rip), %rcx
    subq    %rax, %rcx
    addq    $0x1fffff, %rcx
    shrq    $21, %rcx
    movq    %r13, %rdx
    orq     $0x1e3, %rdx
    leaq    8(%rbx), %rdi
3:  movq    %rdx, (%rdi)
    addq    $8, %rdi
    addq    $0x200000, %rdx
    decq    %rcx
    jnz     3b
    leaq    boot_pdpt_hi(%rip), %rsi
    addq    %r14, %rsi
    leaq    3(%rbx), %rdx
    movq    %rdx, 510*8(%rsi)
    leaq    3(%rsi), %rdx
    movq    %rdx, 511*8(%r11)

    // 物理メモリの写し: 2 MiB ずつ (P RW A D PS G NX)
    leaq    boot_pd_ram(%rip), %rbx
    addq    %r14, %rbx
    movabsq $0x80000000000001e3, %rdx
    xorl    %ecx, %ecx
4:  movq    %rdx, (%rbx, %rcx, 8)
    addq    $0x200000, %rdx
    incl    %ecx
    cmpl    $({ram_gib} * 512), %ecx
    jb      4b
    leaq    boot_pdpt_ram(%rip), %rsi
    addq    %r14, %rsi
    leaq    3(%rbx), %rdx
    xorl    %ecx, %ecx
5:  movq    %rdx, (%rsi, %rcx, 8)
    addq    $4096, %rdx
    incl    %ecx
    cmpl    $({ram_gib}), %ecx
    jb      5b
    // その先を 1 GiB ずつ (pdpe1gb があれば): UEFI は、上のほうに ACPI の表や initrd を置くことがある
    movl    $0x80000000, %eax
    cpuid
    cmpl    $0x80000001, %eax
    jb      9f
    movl    $0x80000001, %eax
    cpuid
    btl     $26, %edx
    jnc     9f
    movabsq $(0x80000000000001e3 + ({ram_gib} << 30)), %rdx
    movl    $({ram_gib}), %ecx
4:  movq    %rdx, (%rsi, %rcx, 8)
    addq    $0x40000000, %rdx
    incl    %ecx
    cmpl    $512, %ecx
    jb      4b
9:
    leaq    3(%rsi), %rdx
    movq    %rdx, {ram_slot}*8(%r11)

    // 装置の窓 (空の PD) と、カーネルのスタック (memlayout::set_kstack_dirs が PDPT に足す)
    leaq    boot_pd_dev(%rip), %rbx
    addq    %r14, %rbx
    leaq    boot_pdpt_vmap(%rip), %rsi
    addq    %r14, %rsi
    leaq    3(%rbx), %rdx
    xorl    %ecx, %ecx
6:  movq    %rdx, (%rsi, %rcx, 8)
    addq    $4096, %rdx
    incl    %ecx
    cmpl    $({dev_pds}), %ecx
    jb      6b
    leaq    3(%rsi), %rdx
    movq    %rdx, {vmap_slot}*8(%r11)

    // NX を使えるように (EFER.NXE)。SYSCALL (SCE) も
    movl    $0xc0000080, %ecx
    rdmsr
    orl     $0x801, %eax
    wrmsr
    movq    %r11, %cr3
    movabsq $7f, %rax
    jmpq    *%rax
7:  // ここから上のアドレス
    movq    $__stack_top, %rsp
    xorl    %ebp, %ebp
    movq    %r12, boot_info(%rip)
    movq    %r13, boot_image_pa(%rip)
    call    kmain
8:  hlt
    jmp     8b

.section .note.pvh, "a", @note
    .balign 4
    .long   4, 8, 18                // "Xen" の XEN_ELFNOTE_PHYS32_ENTRY
    .ascii  "Xen\0"
    .quad   pvh_start - {ktext}

.section .data
.balign 8
// PVH の 64 ビットへ移るあいだだけの GDT (trap.rs が CPU ごとのものを置く)
boot_gdt:
    .quad   0
    .quad   0
    .quad   0x00af9b000000ffff      // 0x10: カーネルのコード
    .quad   0x00cf93000000ffff      // 0x18: データ
boot_gdt_ptr:
    .short  31
    .quad   boot_gdt - {ktext}
.balign 8
.global boot_info
boot_info:
    .quad   0
.global boot_image_pa
boot_image_pa:
    .quad   0
// DTB はない (dtb.rs が読む)
.global boot_dtb
boot_dtb:
    .quad   0

.section .bss
.balign 4096
.global boot_pml4
boot_pml4:
    .skip   4096
.global boot_pdpt_id
boot_pdpt_id:
    .skip   4096
.global boot_pd_id
boot_pd_id:
    .skip   4096
boot_pdpt_hi:
    .skip   4096
.global boot_pd_hi
boot_pd_hi:
    .skip   4096
.global boot_pdpt_ram
boot_pdpt_ram:
    .skip   4096
.global boot_pdpt_vmap
boot_pdpt_vmap:
    .skip   4096
.global boot_pd_dev
boot_pd_dev:
    .skip   4096 * {dev_pds}
.global boot_pd_ram
boot_pd_ram:
    .skip   4096 * {ram_gib}
"#,
    ktext = const KTEXT as i64,
    ram_gib = const BOOT_RAM >> 30,
    ram_slot = const (KBASE >> 39) & 511,
    vmap_slot = const (VMAP_VA >> 39) & 511,
    dev_pds = const DEV_PDS,
    options(att_syntax)
);

/// hvm_start_info (Xen の arch-x86/hvm/start_info.h) の印
const PVH_MAGIC: u32 = 0x336e_c578;

fn info() -> Option<usize> {
    unsafe extern "C" {
        static boot_info: u64;
    }
    let pa = unsafe { core::ptr::read_volatile(&raw const boot_info) } as usize;
    (pa != 0 && rd(pa, 0) as u32 == PVH_MAGIC).then_some(pa)
}

fn rd(pa: usize, off: usize) -> u64 {
    unsafe { core::ptr::read_unaligned(p2v(pa + off) as *const u64) }
}

/// ACPI の RSDP (PVH の start_info か、UEFI の設定テーブルのもの (efi、なければ 0)。どちらもなければ、BIOS の置く 0xe0000 からの 128 KiB を 16 バイトずつ
/// 探す: Linux の acpi_find_root_pointer)
pub fn rsdp(efi: u64) -> u64 {
    let given = info().map_or(efi, |i| rd(i, 32));
    if given != 0 {
        return given;
    }
    let found = (0xe0000..0x10_0000).step_by(16).find(|&pa| rd(pa, 0) == u64::from_le_bytes(*b"RSD PTR "));
    found.map_or(0, |pa| pa as u64)
}

/// コマンドライン (PVH の start_info か、UEFI の LoadOptions のもの (efi))
pub fn cmdline(efi: Option<&'static str>) -> Option<&'static str> {
    let Some(i) = info() else { return efi };
    let pa = rd(i, 24) as usize;
    if pa == 0 {
        return None;
    }
    let b = unsafe { core::slice::from_raw_parts(p2v(pa) as *const u8, 2048) };
    let n = b.iter().position(|&c| c == 0)?;
    core::str::from_utf8(&b[..n]).ok().map(str::trim).filter(|s| !s.is_empty())
}

/// UEFI でないファームウェアのメモリマップ (PVH) を save (efi::save_memory) へ。kmain のはじめに 1 度 (kalloc より前に)
pub fn memory_map(save: impl FnOnce(usize, &dyn Fn(usize) -> (u32, u64, u64))) {
    let Some(i) = info() else { return };
    // version 1 から: メモリマップ (番地 u64、大きさ u64、種類 u32、空き u32)。種類は E820 のもの
    let (map, n) = (rd(i, 40) as usize, rd(i, 48) as u32 as usize);
    if rd(i, 4) as u32 == 0 || map == 0 {
        return;
    }
    save(n, &|k| {
        let e = map + k * 24;
        let ty = match rd(e, 16) as u32 {
            1 => 7,  // RAM
            3 => 9,  // ACPI の表
            4 => 10, // ACPI NVS
            _ => 0,
        };
        (ty, rd(e, 0), rd(e, 0) + rd(e, 8))
    });
}
