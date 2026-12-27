/*
 * カーネルは上の 2 GiB (-mcmodel=kernel の届くところ) の KTEXT + 2 MiB にリンクし、物理はどこ (2 MiB にそろえた 4 GiB より
 * 下) でもよい (boot.rs が写す)。ELF の物理アドレス (QEMU の -kernel: PVH) は 2 MiB から。先頭 4 KiB は PE/COFF (EFI) のヘッダー
 */
KTEXT = 0xffffffff80000000;
_image_size = __kernel_end - _start;
/* PE/COFF (boot.rs のヘッダー、efi.rs): ヘッダーの 4 KiB の後ろが .text (と .rodata)、_sdata から .data (と .bss) */
_pe_image_size = __kernel_end - _start;
_pe_text_size = _sdata - _start - 0x1000;
_pe_data_rva = _sdata - _start;
_pe_data_raw = _edata - _sdata;
_pe_data_virt = __kernel_end - _sdata;
_efi_entry_rva = efi_entry - _start;
_start_pa = _start - KTEXT;
ENTRY(_start_pa)

PHDRS
{
    text PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
    note PT_NOTE FLAGS(4);
}

SECTIONS
{
    . = KTEXT + 0x200000;

    .text : AT(ADDR(.text) - KTEXT) {
        KEEP(*(.text.boot))
        /* Zen 3 と 4 の Safe RET (cpuvuln.rs): untrain と safe は、2、8、14、20 ビットめだけがちがう番地に。あいだには
           ライブラリのコードを (1 MiB に入る) */
        . = KTEXT + 0x202000;
        KEEP(*(.rethunk.untrain))
        *libcore-*.rlib:(.text .text.*)
        *liballoc-*.rlib:(.text .text.*)
        *libsmoltcp-*.rlib:(.text .text.*)
        *libcompiler_builtins-*.rlib:(.text .text.*)
        . = srso_alias_untrain_ret | 0x104104;
        KEEP(*(.rethunk.safe))
        *(.text .text.*)
        /* 例外とシステムコールの入口と出口 (trap.rs)。KPTI のとき、ユーザーの表にも写す (pti.rs) ので、ページを分ける */
        . = ALIGN(4096);
        _entry_start = .;
        KEEP(*(.entry.text))
        . = ALIGN(4096);
        _entry_end = .;
    } :text
    .note.pvh : AT(ADDR(.note.pvh) - KTEXT) { KEEP(*(.note.pvh)) } :text :note
    .rodata : AT(ADDR(.rodata) - KTEXT) ALIGN(4096) {
        _srodata = .;
        *(.rodata .rodata.*)
        /* 手当てで書きかえるところ (cpuvuln.rs の patch) */
        . = ALIGN(8);
        _patch_start = .;
        KEEP(*(.patch))
        _patch_end = .;
    } :text
    .data : AT(ADDR(.data) - KTEXT) ALIGN(4096) {
        _sdata = .;
        *(.data .data.*)
        /* 通ったところの数 (cov.rs。ふだんは空) */
        __start___sancov_cntrs = .;
        KEEP(*(__sancov_cntrs))
        __stop___sancov_cntrs = .;
        KEEP(*(__sancov_pcs))
        . = ALIGN(8);
        _got_start = .;
        *(.got .got.*)
        _got_end = .;
        /* ファイル (Image) の終わりを 4 KiB にそろえる (PE の SizeOfRawData) */
        . = ALIGN(4096);
        _edata = .;
    } :data
    .bss : AT(ADDR(.bss) - KTEXT) ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    } :data

    . = ALIGN(16);
    . += 0x10000;
    __stack_top = .;

    . = ALIGN(4096);
    __kernel_end = .;

    /DISCARD/ : { *(.init_array .init_array.*) *(.eh_frame*) }
}
