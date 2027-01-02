# ハードウェア (CPU、UEFI、ACPI、ぜい弱性、GPU)

CPU の印 (AT_HWCAP と /proc/cpuinfo)、UEFI のランタイムサービスと efivarfs、DTB なしに ACPI で起こすことと PCI / PCIe、
CPU のぜい弱性の手当て (Spectre、SSBS、KPTI)、GPU (DRM と virtio-gpu の 3D、KMS)。

## CPU の印 (AT_HWCAP、AT_HWCAP2、/proc/cpuinfo)

プログラムは使える命令を AT_HWCAP と AT_HWCAP2 (getauxval) か /proc/cpuinfo の `Features` で知り、dotprod や fp16、i8mm を
見て道を選ぶ (llama.cpp の ggml、zstd、dav1d など)。aios は Linux (cpufeature.c の arm64_elf_hwcaps) と同じ決まりで、cpuid
のほかに ID レジスタから 42 の印を出す (kernel/src/arch/aarch64/cpufeat.rs の CAPS。cpuinfo の名前と順も Linux と同じ)。

- カーネルが使わせていないもの (SVE と SME、MTE、BTI、ポインタ認証、GCS、MOPS、WFxT) と evtstrm は出さない。ssbs は出す
  (下の「CPU のぜい弱性 (/sys/devices/system/cpu/vulnerabilities、SSBS、KPTI)」)
- EL0 の MRS で読む ID レジスタ (trap.rs の emulate_mrs) も同じものを見せる。ID_AA64PFR0 の EL0 と EL1 は「AArch64 だけ」
  (aios は AArch32 のプログラムを動かさない)
- 確かめかた: test/cpuid.c が、MRS で読んだ ID レジスタ、AT_HWCAP / AT_HWCAP2、/proc/cpuinfo が合うかを見る (QEMU の
  `-cpu max` で、aios も Linux 7.3 も同じ 35 の印)。TCG の VM の CPU は `AIOS_CPU=max` で変えられる (bin/run.sh。既定は
  cortex-a72)

## UEFI のランタイムサービスと efivarfs (/sys/firmware/efi/efivars)

UEFI から起動したとき (aiboot、systemd-boot、ファームウェアからじか)、ExitBootServices のあとも UEFI の変数を読み書き
できる。`bootctl`、`efibootmgr`、systemd の `LoaderEntrySelected` などを読むものがそのまま動く。

- EFI スタブ (kernel/src/efi.rs) が、メモリマップからランタイムの領域と、システムテーブル、ランタイムサービスの表、
  設定テーブル (ACPI、SMBIOS) を覚える。kalloc はランタイムの RAM を使わない
- kernel/src/efirt.rs が、ランタイムの領域を 1:1 に写した表を作り、呼ぶあいだだけ TTBR0 をそれにする
  (SetVirtualAddressMap は呼ばない。TTBR1 はそのままなので、引数のバッファはカーネルのもののまま)。ひとつのロックで、
  割り込みも止めて呼ぶ。起動のときに Linux と同じく `efi: EFI v2.7 by EDK II` と出す。コマンドラインの `efi=noruntime` で
  ファームウェアを呼ばない (Linux と同じ。efivarfs はなくなる)。ファームウェアの中で例外が出たら (使うと言っていないメモリにさわるものが
  ある)、`[Firmware Bug]` と出して、呼んだものには EFI_ABORTED を返し、そのあとはもう呼ばずに EIO (Linux も同じ)。スタックは、呼ぶためのものを別に
- /sys/firmware/efi/ に `fw_platform_size`、`systab` (root だけ)、`efivars/`。efivarfs は起動のときに
  /sys/firmware/efi/efivars にかぶせる (Linux では systemd が。UEFI から起動していなければ ENODEV)
- efivarfs (kernel/src/efivarfs.rs) は Linux 7.3 の fs/efivarfs と同じ: ファイルの名前は「名前-GUID」、読むと属性 (4 バイト)
  と中身、1 回の write が 1 回の SetVariable (頭の 4 バイトが属性。APPEND_WRITE で足す、中身 0 バイトで消す)。Linux が知って
  いる変数 (BootOrder、Boot####、Timeout など) のほかは FS_IMMUTABLE_FL がつくので、書く・消すには `chattr -i` を先に。
  Boot#### と Driver#### は EFI_LOAD_OPTION の形を確かめる。statfs は QueryVariableInfo
- カーネルが落ちたときの記録も、ここの変数に残す (kernel/src/efipstore.rs。doc/debug.md)
- 確かめかた: `test/efivarfs.c` (root で)。aios と、`LINUX_EFI=1 test/linux-vm.sh rootexec` で UEFI のファームウェアから
  起こした手本の Linux で同じ答え (aios 73、Linux 74: efivarfs をかぶせる 1 つが多い)。CI の ctests でも sudo で

## ACPI (UEFI の機械で DTB なしに起こす)

UEFI の機械はふつう DTB をわたさず ACPI の表だけをわたす (QEMU の virt も `acpi=on` ならそう)。aios は DTB がなくても ACPI
の表で起きる (Linux の drivers/acpi/tables.c と arch/arm64/kernel/acpi.c の、起動に要るところ)。のこりは doc/todo.json の
acpi。

- EFI スタブは、DTB がなく ACPI 2.0 の RSDP があれば進む (`aios: no device tree; using ACPI`)。RAM の大きさと使えない
  ところは EFI のメモリマップから (Linux の efi_init と reserve_regions)。ACPI の表はあとも読めるように残す
- Image は RAM の先頭 + 0x80000 へ写す。そこがブートサービスに使われていて AllocatePages でとれないとき (QEMU の AAVMF)
  でも、ExitBootServices のあとに使ってよいもので Image と DTB に重ならなければ、そのまま上書きする (Linux の EFI スタブと
  同じみかた。`aios: RAM base + 0x80000 is boot services memory; taking it after ExitBootServices`)
- 時刻: ACPI は RTC (PL031) を表に書かないので、EFI の GetTime から (Linux の rtc-efi。x86_64 は CMOS から読むので呼ばない)。QEMU の表 (OEM が BOCHS) なら virt の
  PL031 も読めるので、ちがいを出す
- kernel/src/acpi.rs (core) が、UART より先に RSDP → XSDT → MADT (GIC と CPU)、SPCR (UART)、FADT (PSCI と hvc / smc)、DSDT と
  SSDT を読む。AML はインタプリタなしで Device の Name(_HID)、_UID、Name(_CRS) だけをたどる (静的な表ならこれで足りる。
  Method(_CRS) は読まない)
- dtb.rs の口 (reg_of、irq_cell、each_virtio、each_cpu、psci_method) は、DTB がなければ acpi.rs に聞く (Linux の fwnode の
  ように)。compatible と _HID の対応は Linux の acpi_match_table と同じ (arm,pl011 は ARMH0011、virtio,mmio は LNRO0005、
  arm,pl061 は ARMH0061)
- /sys/firmware/acpi/ は Linux 7.4 と同じ形: `tables/` (表のバイト。root だけ)、`tables/data/` と `tables/dynamic/`、
  `pm_profile`、`hotplug/`、`pci_root`、`processor`。/sys/firmware/devicetree はない
- /sys/devices/LNXSYSTM:00 (kernel/src/sysacpi.rs、Linux の drivers/acpi/scan.c と device_sysfs.c): DSDT と SSDT の
  名前空間の Device を、Linux と同じ名前 (HID:NN。ID のない \_SB_ と \_TZ_ は LNXSYBUS) と入れ子で。path、hid、cid、
  modalias、description (_STR)、adr、uid、status などはあるものだけ (Linux の acpi_show_attr)。uevent と subsystem、
  physical_node (ACPI0007 は cpuN、PNP0A08 は pci0000:00、ほかは同じ名前の platform の装置)。/sys/bus/acpi (devices と
  空の drivers) と、cpuN、pci0000:00、platform の装置の firmware_node はそこへのリンク。_HID や _STA などがメソッド
  なら aml.rs で動かす (動かせない _STA は 0x0f とみる)。_STA が 0 の装置も木には出し (modalias は空)、ドライバと platform の
  装置は作らない (Linux 5.12 から)。status、sun、hrv は読むたびに動かし (しくじれば EIO)、
  _STR が String なら ACPICA と同じに直して description に。_HID があり scan handler (PCI の根、CPU など) のない装置は
  /sys/devices/platform の HID:NN (Linux の acpi_default_enumeration): driver_override、modalias、uevent、subsystem、
  firmware_node と、ドライバがなければ waiting_for_supplier (0)。_CRS を動かせない装置は作らない。ドライバは
  virtio-mmio (virtio の装置のある LNRO0005)、sbsa-uart (ARMH0011)、acpi-ged (ACPI0013) と acpi-button (PNP0C0C。
  下に input/input0)。/sys/devices/platform/uevent も。test/acpi-boot.sh で起こした QEMU の virt (CPU 2) で手本の
  Linux と同じ (efivars.0 と rtc-efi.0 のほか)
- tty の /sys (kernel/src/systty.rs、Linux の serial_core.c、serial_base_bus.c と drivers/amba/bus.c): コンソールの
  UART の装置の下に serial-base の ctrl (NAME:0) と port (NAME:0.0)、その下に tty/ttyAMA0 (204:64。uartclk、type、
  irq、iomem_base、xmit_fifo_size など)。UART の装置は ACPI なら ARMH0011:00 (physical_node1 と 2 は ctrl と port)、
  DTB なら AMBA の装置 9000000.pl011 (/sys/bus/amba の uart-pl011。PL031 と PL061 も AMBA の装置: ID は PrimeCell
  のレジスタから)。/sys/devices/virtual/tty の console (active)、ptmx、tty と /sys/class/tty、/sys/bus/serial-base、
  /sys/dev/char の 5:N と 204:64、/dev/ttyAMA0 (コンソール)。ACPI (test/acpi-boot.sh) と DTB で手本の Linux と同じ
  (irq は aios の INTID で Linux は virq。of_node、VT の tty0 ...、古い疑似端末と devlink のほか)
- misc の装置と hw_random (kernel/src/sysmisc.rs と hwrng.rs、Linux の drivers/char/misc.c と
  drivers/char/hw_random/core.c): fuse (10:229)、hw_random (10:183)、loop-control (10:237)、uhid (10:239)、watchdog (10:130) を
  /sys/devices/virtual/misc/NAME (dev、uevent、subsystem) に置き、/sys/class/misc と /sys/dev/char の 10:N は
  そこへのリンク。/dev/hwrng (600) はえらんでいる乱数の装置から読む (なければ ENODEV、書くために開くと EINVAL)。
  hw_random の rng_available、rng_current (none で外す、名前でえらぶ、ないものは ENODEV)、rng_selected、rng_quality
  (1024 まで)。virtio_rng は virtio_rng.0 として置き、rand の池へもえらんでいるものから入れる (質が 0 なら入れない)。
  /sys/bus/virtio/drivers/virtio_rng の unbind と bind で、はなしたり (リセットして ACKNOWLEDGE だけ: status 0x1)
  つかみなおしたりする (ちがう装置は ENODEV、つかんでいる装置への bind は EBUSY)。test/hwrng.c (ldiff --root。手本の
  Linux は LINUX_QEMU_ARGS='-device virtio-rng-device') で同じ。ちがい: virtio_rng がつかむのは 1 つだけ、Linux の
  ほかの misc の装置 (cpu_dma_latency ...) はない
- AML (kernel/src/aml.rs、Linux の ACPICA): DSDT と SSDT を、ACPICA と同じく頭から順に動かして名前空間を作る (表の中の If や
  Store も。_OSI は Linux 7.x と同じ名前に答える)。Scope、Device、Name、Alias、Method、OperationRegion、Field、IndexField。
  OperationRegion の番地が式なら、はじめて使うときに計算する。メソッドを動かす小さな実行は、Store、算術とビット、論理、
  If / Else / While、Return、Notify、メソッドの呼び出し、Local と Arg、SystemMemory と SystemIO (x86_64) の Field の読み書き、
  Stall と Sleep (ほんとうに待つ。1 回の eval で合わせて 1 秒まで)。整数の幅は DSDT の版が 2 より古ければ 32 ビット。Buffer の Field (CreateBitField から CreateQWordField と
  CreateField: 名前の Buffer にも、メソッドの Local と Arg の Buffer にも)、Index (Package の要素と、Buffer と String
  のバイトの参照。バイトの参照は整数としては使えない: ACPICA と同じ)、RefOf と DerefOf、ObjectType、Mid、ToString、
  ToHexString、ToDecimalString、CopyObject と、Store と Concatenate の暗黙の変換も ACPICA と同じ。知らない命令では
  止まり、表の中のわからない文は飛ばして言う (acpi: AML [...] not understood)。命令の数と深さに上限。まだ: _INI、_REG、_PIC、
  GPE、PCI_Config と EC の OperationRegion
- aiboot の entry の `initrd` (何行でも) は、systemd-boot と同じく Linux の EFI スタブのきまり (EFI_LOAD_FILE2_PROTOCOL) で
  カーネルにわたす。aios のカーネルは CPU のマイクロコードだけに使う (下の「CPU のぜい弱性」)
- aiboot は、ファームウェアに EFI_CONSOLE_CONTROL_PROTOCOL があれば (Mac の EFI 1.1 など、UEFI 2 より前のもの)、字のモードに
  してから一覧を出す (絵のモードのままでは字が見えない)
- aiboot は ESP の /loader/acpi/*.aml を、ファームウェアの EFI_ACPI_TABLE_PROTOCOL でその ACPI の表に足す (名前の順。
  SSDT などを足してためす: Linux の ACPI_TABLE_UPGRADE の initrd の kernel/firmware/acpi/ にあたる)。DSDT は
  とりかえる (EDK2 は 2 つめの DSDT をことわるので、ACPI の Reclaim のメモリに写して FADT の DSDT と X_DSDT を向ける)
- 電源ボタン (kernel/src/ged.rs、Linux の drivers/acpi/evged.c と button.c): GED (ACPI0013) の _CRS の割り込み
  (edge) で _EVT を動かし、_EVT の Notify (PWRB, 0x80) で input の Power Button (BUS_HOST、/dev/input/event0) に
  KEY_POWER を押して放す。init は KEY_POWER のある装置 (電源ボタンとキーボード) を見て、
  /etc/systemd/logind.conf の HandlePowerKey (既定 poweroff。reboot、halt、ignore) をする (systemd-logind と同じ)。
  PC の固定の電源ボタン (FADT の flags の PWR_BUTTON が 0: LNXPWRBN:00) は PM1 のできごとで、SCI の割り込みで来る
  (arch/x86_64/power.rs の button_init。ほかの PM1 のできごとと GPE はみな止めておく)。電源を切るときは _PTS (5) を動かしてから。
  QEMU のモニタの system_powerdown (と、キーボードの sendkey power) で止まる。/sys の PNP0C0C:00/input/input0 と
  /sys/class/input は手本の Linux と同じ
- 確かめかた: `test/acpi-boot.sh [KERNEL]` (aios.img の写しの ESP の /Image をかえて、QEMU の `virt,acpi=on` と AAVMF で
  起こす。AIOS_GIC=3、AIOS_SMP、AIOS_ACPI_CMD と AIOS_ACPI_WAIT、AIOS_ACPI_MON=system_powerdown で電源ボタン)、
  `AIOS_ACPI=on bin/run.sh`、CI の Boot test (aavmf と edk2 に acpi)。GICv2 と GICv3、CPU 2 と 4 で、プロンプト、
  ext4 のルート、DHCP、swap まで。`test/acpi.c` は、
  `LINUX_EFI=1 LINUX_ACPI=1 test/linux-vm.sh rootexec` で同じ QEMU で ACPI で起こした手本の Linux 7.4-rc2 と 40 行同じ。
  AML は `test/aml-ssdt.py OUT` の SSDT (メソッドの _HID、_UID、_STR、_STA、_CRS で Buffer の Field などを動かす) を、
  aios には `AIOS_ACPI_TABLES=OUT test/acpi-boot.sh` で、手本の Linux には
  `LINUX_FILES=kernel/firmware/acpi/amltest.aml=OUT` でわたし、`test/aml.c` で /sys を読んで 7.4-rc6 と 49 行同じ。
  x86_64 は `test/aml-ssdt.py OUT x86` を QEMU の `-acpitable file=OUT` で両方にわたして、Linux 7.3 と 89 行同じ。
  PC の固定の電源ボタンは test/x86-net.py の終わりで

## PCI と PCIe (kernel/src/drivers/bus/pci.rs)

extra の部品 (aios.off=pci で切れる)。のこりは doc/todo.json の acpi。

- ECAM の場所は ACPI なら MCFG、DTB なら pci-host-ecam-generic の reg と bus-range。装置の窓の外にある ECAM は
  memlayout::map_device が TTBR1 のあきに写す (Linux の ioremap)
- バスをたどる順、ブリッジのバスの番号 (DTB はいつもつけなおし、ACPI はファームウェアのもの)、設定空間の大きさは Linux と
  同じ。BAR とブリッジの窓は、ACPI でもファームウェアの割り当てを使わずに、Linux 7.4 の pbus_size_* と同じやりかたで
  みな割り当てなおす (pci_acpi_scan_root)。ACPI の根の _DSM の関数 5 (PCI Boot Configuration) が 0 なら、
  ファームウェアのものを残し (pci_bus_claim_resources: 窓は上から、つぎに BAR と ROM。入る窓がないか、かさなるものは
  言って割り当てなおす。PCI ブリッジの窓はけずってみる)、ないものだけ割り当てる。ホストブリッジの窓は DTB の ranges か
  ACPI の PNP0A08 の _CRS (Method なら aml.rs で動かす)。ACPI の根の _OSC は Linux の CONFIG_PCIEPORTBUS なしと同じく、
  できることを問い合わせるだけで制御はもらわない (kmsg も同じ)。PCIe の ASPM は、DTB なら両はしにある L0s と L1 を入れる
  (Linux 6.18 からの devicetree の既定)。`test/acpi-dsdt.py` で QEMU の DSDT を書きかえて (_DSM が 0 を返す、_OSC が
  しくじる、_CRS が Method)、aios と手本の Linux 7.4-rc6 (ACPI_TABLE_UPGRADE) とで資源と link/ が同じ
- /sys/bus/pci と装置のディレクトリは Linux 7.4 と同じ形 (ACPI は /sys/devices/pci0000:00、DTB はホストブリッジの platform
  の装置の下): vendor、device、class、config、resource、resourceN (IO の BAR は読み書きできる)、reset、ASPM、リンクの速さ
  と幅、ブリッジの下の装置など
- virtio-pci (kernel/src/drivers/bus/virtio.rs): virtio の装置を PCIe でつなぐ (UTM などの UEFI の仮想機械はこの形)。modern のつなぎかた
  (Linux の virtio_pci_modern.c) で、modern と transitional の装置のどちらも。割り込みは MSI-X があればそれで (下の
  MSI-X)、なければ INTx。INTx の線は装置どうしで分けあう (irq.rs の request は同じ番号にちがう handler を並べて置ける:
  IRQF_SHARED)。探すのは virtio-mmio の口が先、そのあと PCI
- INTx のつなぎ先 (kernel/src/drivers/bus/pci.rs の intx): DTB は interrupt-map、ACPI は _PRT。_PRT は PC ではメソッドのことが多いので aml.rs で
  動かし (Name でも同じ道)、その前に _PIC で、割り込みを IOAPIC か GIC で受けることを知らせる (PC の _PRT は、これで 8259 の
  番号か GSI かをえらぶ)。根だけでなくブリッジ (_ADR の合う Device) の _PRT も読み、装置から上へ 1 つずつピンをまわしながら、
  はじめに見つかった行を使う (Linux の acpi_pci_irq_lookup)。つなぎ先が割り込みの線の装置 (PNP0C0F) なら、その _CRS の番号と、
  エッジか、下で来るか。まだ: 線の選びなおし (_SRS)
- MSI-X (kernel/src/drivers/bus/pci.rs の msix と irq.rs の msi_alloc): MSI の口から割り込みをとり、PCI の装置の MSI-X の表に
  書いて、INTx を止める (Linux の msix_capability_init)。MSI の口は GICv2 なら GICv2m (DTB の arm,gic-v2m-frame か
  MADT の GIC MSI Frame。QEMU の virt は SPI 80〜143。Linux の irq-gic-v2m.c)、GICv3 なら ITS (DTB の
  arm,gic-v3-its か MADT の GIC ITS。Linux の irq-gic-v3-its.c): LPI の設定の表と来ている印の表を cpu0 の
  redistributor に、装置の表と collection の表と命令の列を ITS に置き、装置ごとに ITT (MAPD) と EventID から LPI
  (8192 から。MAPTI) を。DeviceID は PCI の Requester ID のまま (QEMU の msi-map と IORT は同じ番号へ写す)。NVMe は
  口 0 を admin のキュー、1 を I/O のキュー (Linux の nvme0q0 と nvme0q1)、virtio-pci は口 0 を設定の変化、1 を
  すべてのキュー (Linux の vp_find_vqs_msix の口を分けあう形)、xHCI は口 0 を割り込みの口 0 に。/sys の装置の下に
  msi_irqs/ (番号のファイルで中身は msix。番号は aios の INTID で、Linux は virq)。LPI の数は /proc/stat の intr の
  みなの数にだけ入る。MSI-X のない装置は MSI (pci.rs の msi。Linux の msi_capability_init) で口を 1 つ (xHCI だけ:
  QEMU の nec-usb-xhci,msix=off。msi_irqs/ の中身は msi。Linux は口を CPU の数 + 1 まで)。起動の引数 pci=nomsi なら
  INTx のまま (Linux と同じ)。まだ: キューごとの口 (Linux は virtio のキューごと、NVMe は CPU ごと)、NVMe の MSI
  (QEMU の NVMe は MSI-X だけ)、DTB の msi-map と ACPI の IORT の写しかた
- virtio のバスの /sys (kernel/src/sysfs.rs、Linux の drivers/virtio/virtio.c): はじめに見るときに装置をみなバスにのせて
  (virtio::register: virtio-mmio の口が先、そのあと PCI。リセットして ACKNOWLEDGE)、Linux と同じ virtioN の番号に。
  virtioN は virtio-mmio の platform の装置 (/sys/devices/platform/ADDR.virtio_mmio。ACPI で起こしたなら Linux と同じ
  LNRO0005:NN で、modalias と uevent も acpi:LNRO0005:) か PCI の装置の下で、device、vendor、
  status、features、modalias、uevent と driver・subsystem のリンク。/sys/bus/virtio/drivers はドライバがつかんだ装置への
  リンク (モジュールの virtio_gpu、virtio_input、virtio_snd は読みこんだときだけ)。つないでいるほうのドライバも Linux と
  同じ名前で: /sys/bus/platform/drivers の virtio-mmio と pci-host-generic、/sys/bus/pci/drivers の virtio-pci、nvme、ahci、
  xhci_hcd (xHCI は modprobe usbhid のあと)。画面の DRM の card0 は virtioN/drm の下。ディスクは virtioN/block/vda (区画は
  その中の vda1 など) で、/sys/block/vda、/sys/class/block/NAME、/sys/dev/block/MA:MI はそこへのリンク。ディスクの
  bdi は /sys/devices/virtual/bdi/MA:MI (max_bytes、max_ratio、read_ahead_kb など。中の bdi と /sys/class/bdi は
  そこへのリンク。足したディスクの sdX も)。ネットの eth0 は virtioN/net/eth0、lo は /sys/devices/virtual/net/lo で、
  /sys/class/net/NAME はそこへのリンク (virtio でも NVMe でも
  ないディスク (SD) はいままでどおり /sys/block にじかに、eth0 は /sys/devices/virtual/net の下に)。virtio-input は
  virtioN/input/inputN (name、phys、uniq、modalias、properties、uevent、id/、capabilities/ は Linux の input_dev と同じ
  形と値。inhibited に 1 を書くとイベントを捨てる) とその下の eventN (dev、uevent) で、/sys/class/input/{inputN,eventN}
  と /sys/dev/char/13:N はそこへのリンク。NVMe は PCI の装置の下の nvme/nvme0 (controller: address、cntlid、
  cntrltype、dctype、firmware_rev、kato、model、numa_node、queue_count、quirks、rescan_controller、serial、sqsize、
  state、subsysnqn、transport、uevent、passthru_err_log_enabled、diag/。Identify で読んだもの) と、その中のディスク
  nvme0n1 (csi、metadata_bytes、nsid、nuse、wwid、passthru_err_log_enabled、diag/。uuid、nguid、eui は ID があるとき
  だけ: QEMU の 1b36:0010 は Linux と同じく bogus_nid で ID を読まないので、wwid は nvme.VVVV-serial-model-nsid)。
  /sys/class/nvme/nvme0 はそこへのリンク。diag の command_error_count はしくじったコマンドの数 (I/O と admin) で、
  diag の数は書きかえられる (kstrtoul)。USB は xHCI と EHCI の PCI の装置の下の usbN (ルートハブ。xHCI は USB2 と USB3 で 1 つずつ。
  番号は見つけた順) と、その下の N-P (装置。ハブの下は N-P.Q)、N-P:C.I (口)、ep_NN (端点)、usbN-portM
  (ルートハブのポート: peer と、つながった装置への device のリンク。ハブのポートは N-P-portQ) で、ファイル
  (descriptors、bos_descriptors、idVendor、speed、bMaxPower、bInterfaceClass、interval など) とその中身は Linux の
  drivers/usb/core/ と同じ (ルートハブの descriptor は Linux の hcd.c の表、manufacturer は uname の「sysname release
  xhci-hcd」か「sysname release ehci_hcd」)。/sys/bus/usb/devices と /sys/dev/char/189:N はそこへのリンクで、drivers は hub、usb、usbfs、usbhid、
  usb-storage と asix。
  HID の口の下は BBBB:VVVV:PPPP.NNNN (country、modalias、
  report_descriptor、id/、uevent) と、その下の input/inputN で、/sys/bus/hid (drivers は hid-generic) と
  /sys/class/input はそこへのリンク。/sys の書けるファイルは O_TRUNC でも開ける (echo 1 > FILE)。features
  (ドライバが話しあったもの) は輪もネットもディスクも Linux と同じ。まだ: virtio_rng と virtio_input のほかのドライバの
  bind と unbind (EOPNOTSUPP)、USB の authorized、remove、bConfigurationValue、ポートの disable などへの書きこみ
  (EOPNOTSUPP)、
  HID の group はいつも 0001、platform の装置の of_node (/sys/firmware/devicetree がない)、ディスクの mq/、
  bdi への書きこみ (read_ahead_kb と uevent のほか EOPNOTSUPP)、ネットのファイルのいくつか (broadcast、tx_queue_len、queues/ など)、
  NVMe の admin_timeout、io_timeout、
  reset_controller と /dev/nvme0 (dev、uevent の MAJOR と ng0n1/: 文字デバイスがない)。NVMe の sqsize は aios の
  キューの深さ - 1 で 63 (Linux は 1023)、nuse は起こしたときのもの。USB の urbnum は usb.rs が送った転送の数
  (コントロールと割り込み。Linux はルートハブの割り込みも数える)
- NVMe (kernel/src/drivers/disk/nvme.rs、Linux の drivers/nvme/host/pci.c): class 01:08:02 の装置 (いまの UEFI の機械のディスク)。
  装置ごとに、はじめの使える namespace を /dev/nvme0n1 (259:0。区画は nvme0n1pN で 259:N、Linux の blkext と同じ)、nvme1n1 … に。
  I/O のキューは 1 つで、要求は 63 まで並べて出す (kernel/src/blkq.rs)。中身はカーネルのページのまま PRP で渡す (写さない。MDTS ごとに分ける)。割り込みは
  MSI-X か INTx (線は分けあう)。探すのは virtio-blk のあと、SD の前。/sys は上の virtio のバスのところ。書き込みの
  キャッシュ (VWC) があれば Flush のコマンドで書き出す (下の「書きこみのキャッシュ」)。30 秒答えのないコマンドがあるか、
  コントローラがこわれたと言ったら (CSTS.CFS)、コントローラを起こしなおし、出ていたものを出しなおす (Linux の nvme_timeout と
  nvme_reset_work。起きなければ、のこりは EIO)。しくじったコマンドは、装置が「だめ」(DNR) と言わなければ 5 回まで出しなおす。電源を切る
  ときと再起動のときは、ディスクに終わりを知らせて待つ (CC.SHN)。test/nvmereset.py (答えを止める NBD のサーバーを、QEMU の NVMe に)。
  まだ: いくつものキュー、FUA、/dev/nvme0
- 装置のグループ (kernel/src/fs.rs の add_dev_group): /dev/input/eventN は 0660 root:input (994)、/dev/snd は 0660 root:audio
  (996)、/dev/dri/cardN と /dev/fb0 は 0660 root:video (985)、描くだけの /dev/dri/renderDN は 0666 root:render (989)。Linux では
  udev がそうするが、aios にはないので、カーネルがはじめからそう作る。だれでも開けると、人の打った字と音を、ほかのユーザーの
  プログラムが読める。/etc/group は base が置き、なければ aikernel のパッケージが足す (ないと aiwm が画面もキーボードも開けない)。
  aibox の中にはどれもない
- evdev (kernel/src/input.rs、Linux の drivers/input/evdev.c と input.c): /dev/input/eventN は開いた fd ごとにイベントの
  輪を持ち (evdev_client)、どの fd も同じイベントを読む。輪の大きさは 1 つの SYN_REPORT までの数の見こみ
  (input_estimate_events_per_packet) の 8 つぶんで、64 より小さくない 2 の冪。あふれたら読まれていないものを捨てて
  SYN_DROPPED、読めるのは SYN_REPORT で閉じたところまで、開くまえのイベントは読まない。変わらないキー、LED、SW、軸と
  0 の REL は捨てる (input_get_disposition)。fd に書いたイベントも装置のイベントになる (evdev_write)。ioctl は
  EVIOCGRAB (つかんだ fd だけが読む。ほかの fd の書いたものも。閉じると放す)、EVIOCREVOKE (そのあと ENODEV、poll は POLLHUP と POLLERR)、
  EVIOCSCLOCKID (時刻を CLOCK_REALTIME、MONOTONIC、BOOTTIME で。変えたとき溜まっていれば SYN_DROPPED)、EVIOCGPHYS と
  EVIOCGUNIQ (ないものは ENOENT)、EVIOCGPROP、EVIOCGKEY / LED / SND / SW (いまの様子。その fd に溜まったその種類の
  イベントは捨てる: evdev_handle_get_val)、EVIOCGREP / SREP (EV_REP のイベントとして入れる。EV_REP のない装置は
  ENOSYS)、EVIOCSABS、EVIOCGMASK / SMASK (fd ごとに読まない種類と番号)、EVIOCGEFFECTS (0)、EVIOCGMTSLOTS (EINVAL)
  も。知らない ioctl は EINVAL。EV_REP のある装置は押したキーを REP_DELAY (250 ms) のあと REP_PERIOD (33 ms) ごとに
  value 2 でくり返す (SYN_REPORT は value 1。Linux のソフトのくり返し: timer::Hr)。装置を外したときと止めたとき
  (inhibited) は、押されているキーをみな放す (input_dev_release_keys。画面のコンソールの Ctrl などがのこらない)。
  /sys/bus/virtio/drivers/virtio_input の unbind ではなすと (Linux の virtinput_remove)、inputN と /dev/input/eventN を
  消し (開いている fd は ENODEV で、読んで待っている人も起きる。poll は POLLHUP と POLLERR)、装置をリセットして
  status は 0x1。bind でつかみなおすと新しい inputN (通し番号) と、空いているいちばん小さい eventN。test/vinput.c
  (ldiff --root。両方に -device virtio-keyboard-device、手本の Linux には -global virtio-mmio.force-legacy=false も:
  ないと virtinput_probe が VERSION_1 のない装置を黙って ENODEV にする) で同じ
- USB の core と xHCI と HID (kernel/src/usb.rs と xhci.rs と usbhid.rs、Linux の drivers/usb/core/ と host/xhci*.c と
  drivers/hid/): class 0c:03:30 の装置 (UEFI の機械や UTM のキーボードとマウス)。コントローラによらないところ (数える、ハブ、抜き差し、
  HID、転送の口) は usb.rs で、xhci.rs と ehci.rs はその trait Hcd。モジュール usbhid (`sudo modprobe usbhid`)。ファームウェアから預かって
  (BIOS が持っているときだけ OS の印を書く: Linux 7.4 の quirk_usb_handoff_xhci) リセットし、ルートのポートの装置を
  数えて、HID の口の report descriptor を Linux と同じ決まりで evdev にあてる
  (/dev/input/eventN。名前は「メーカー 製品」、id は BUS_USB と bcdHID)。キー (MSC_SCAN をつけて)、ボタン、相対と絶対の軸、
  ホイール (縦と横。REL_WHEEL と REL_WHEEL_HI_RES など)、音量や再生のキー (Consumer page)、電源やスリープのキー
  (System Control)、LED。ゲームパッドとジョイスティック (BTN_GAMEPAD、BTN_JOYSTICK から、17 こめからは BTN_TRIGGER_HAPPY)、スティックの
  fuzz と flat (Linux と同じ、はばの 1/256 と 1/16)、十字キー (Hat switch) は ABS_HAT0X と ABS_HAT0Y に。割り込みは MSI-X か
  INTx。/sys は上の virtio のバスのところ
  (sysusb.rs)。
  xHCI のコマンドが終わらなければ、取りやめて (CRCR の CA) 新しいリングで始めなおす (Linux の xhci_abort_cmd_ring。だめなら
  コントローラを止めて、出したままの転送は ESHUTDOWN)。1 度の線のエラー (USB Transaction Error) は 3 回まで続きから
  (soft retry)。装置がまだ使っているかもしれないページは放さない。
  /dev/bus/usb/BBB/DDD (usbfs.rs、Linux の drivers/usb/core/devio.c。189:N で 0600): 読むと descriptor のならび。
  ioctl は CONNECTINFO、CONNINFO_EX、GET_CAPABILITIES、GET_SPEED、GETDRIVER と、ドライバのない口をつかむ
  CLAIMINTERFACE と RELEASEINTERFACE (/sys の口のドライバが usbfs に。閉じたら放す)、DROP_PRIVILEGES。転送 (libusb が
  装置と話すもの): CONTROL と BULK は終わるまで待ち (時間切れは ETIMEDOUT)、SUBMITURB (制御、bulk、割り込み) と
  REAPURB、REAPURBNDELAY、DISCARDURB。xHCI の端点ははじめて使うときに開き、とりやめは Stop Endpoint と Set TR
  Dequeue Pointer。ルートハブへの制御転送は Linux の rh_call_control と同じにその場で答える (ハブの GetHubStatus、
  GetHubDescriptor、GetPortStatus は xhci_hub_control と同じに PORTSC から。lsusb -v が読む)。CLEAR_HALT、RESETEP、
  SETINTERFACE (alternate 0)、SETCONFIGURATION (どの口もドライバがないとき、同じ設定へ) は端点をもどす。
  USB 2 のハブ (Linux の drivers/usb/core/hub.c): hub descriptor を読んで slot をハブにし、ポートに電源を入れて、
  上の段から順に、つながったポートをリセットして数える (slot context の Route String と、HS のハブの下の LS と FS
  の装置は TT。devnum は Linux と同じ順。QEMU はポートが 1 つしか空いていないとハブを足す)。つないだり外したり
  (Linux の hub_wq: kthread の usb-hub が、ルートのポートの Port Status Change とハブの状態の変化の端点で知る): 外れた
  装置とその下を消し (evdev と /dev/bus/usb の開いている fd は ENODEV、poll は POLLHUP と POLLERR)、つながった装置を
  数える。devnum は Linux の choose_devnum、inputN は通し番号、eventN は空いているいちばん小さい番号。
  コントローラを起こすのも、はじめからつながっているものを数えるのも usb-hub で、制御転送の答えは眠って待つ (大きなロックを
  放すので、答えない装置があってもほかの仕事は止まらない)。modprobe は数えおわるまで待つ (長くても 3 秒。のこりはあとから)。
  数えそこねたポートは閉じて (hub_port_disable)、つながりが変わるまで見ない。root を USB から探す起動のときだけ、その場で回って待つ。
  おかしくなったポート (Linux の port_event と hub_event): 雑音で止まったポートの装置は、外さずにリセットしてもどす (Linux は外して
  数えなおす。開いている /dev/input/eventN がそのまま使える)。電気の流しすぎ (over-current) で切れたポートは、100 ms (ハブぜんたいなら
  500 ms) 冷ましてから、電気を入れなおす。ルートのポートも、ハブのポートも。割り込みの転送が 1 秒しくじりつづける HID の装置は
  リセットし (Linux の hid_io_error と hid_reset。もどらないあいだは、1、2、4... 秒と間をあける。押していたキーは離したことに)、
  ハブは、下の装置ごと数えなおす (hub_irq の nerrors)。test/deadusb.py の ports
  USB 3 のハブ (パソコンの前のポートや、モニタのハブ) は、USB 2 のハブと USB 3 のハブの 2 つに見え、USB 3 の装置は USB 3 の
  ほうにつながる: 何段目かを SET_HUB_DEPTH で言い、ポートのつながりが切れたら (SS.Inactive) warm reset で、装置を外さずにもどす。
  抜いたときも、つながりは先に切れるので、空いたポートになるか 0.1 秒まで見てから。10 Gbps のハブ (SuperSpeedPlus) のポートの速さは、
  GET_STATUS の EXT_PORT_STATUS とハブの BOS の表で (get_port_ssp_rate)。起動の root のディスクも、ここでよい。test/deadusb.py の sshub
  キーボードの LED (CapsLock など) は、evdev に EV_LED を書くと、ハブの thread が SET_REPORT で送る (Linux の hidinput_led_worker)。
  画面のコンソールの CapsLock は、どのキーボードの明かりもつける (kbd.rs)。つないだときとリセットのあとにも 1 度送る: LED を言われるまで
  動かないキーボードがある (usbhid_start)。いつも制御転送で、割り込みの OUT の端点は使わない (Linux は、あればそちらで)
  まだ: ペンとタッチ、Xbox のコントローラー (HID でない: Linux の xpad)、/sys/class/leds、
  HID とストレージと LAN のほかの USB の装置、usbfs の isochronous の転送とほかの alternate、
  ほかの設定、RESET、ドライバを外す DISCONNECT (EOPNOTSUPP)、ルートハブのポートを変える要求 (SetPortFeature、
  ClearPortFeature: STALL)
- EHCI (kernel/src/drivers/usb/ehci.rs、Linux の drivers/usb/host/ehci-*.c): class 0c:03:20 の装置 (xHCI より前の PC の USB 2.0)。上の xHCI と
  同じもの (数える、ハブ、抜き差し、HID、usbfs、ストレージとその root) が、どれもここで動く。起こすのも同じ modprobe usbhid。使えるのは
  HS の装置と、HS のハブの下の FS と LS の装置 (ハブの TT と split で話す。しくじった split は CLEAR_TT_BUFFER)。ルートのポートに
  じかにさした FS と LS の装置は、companion のコントローラ (UHCI、OHCI) の受け持ちなので、まだ使えない (シリアルに「needs a UHCI or
  OHCI driver」)。その companion は、ファームウェアが動かしたままでも aios のメモリをさわらないように、起動のとき bus master を切る
  (pci.rs)。BAR は 1 KiB のもの (Intel の PCH) もある。割り込みは INTx。装置の読み書きできる番地は 32 ビットなので、4 GiB より上のページは下のページに写して運ぶ。
  ストレージは QEMU で 15 MB/s (QEMU の EHCI は 1 ms ごとに進む)。本物の Intel の PCH でも、ハブの下の HID とストレージ (root) と LAN が動く。まだ: isochronous、フレームを
  またぐ split (FSTN)、multi-TT、/sys の companion と uframe_periodic_max、GET_CAPABILITIES の BULK_CONTINUATION (短い転送で次を
  止めないので、言わない)
- プログラムが作る入力の装置 /dev/uhid (kernel/src/uhid.rs、Linux の drivers/hid/uhid.c。10:239 で 0600): CREATE2 で
  report descriptor と名前を渡すと、USB の HID と同じ読みかたで /dev/input/eventN になる。INPUT2 に書いた report がイベントに、
  LED や震えは OUTPUT として読める。fd を閉じると消える。/dev/input の中は、足したときと消したときに inotify に知らせる
  (aiwm はこれで、あとからつないだマウスに気づく)。DualSense (PS5 のコントローラー) は kernel/src/drivers/input/playstation.rs (Linux の
  hid-playstation.c) がつき、ボタンとスティック、震え (EV_FF)、ライトバー。まだ: USB のケーブルでつないだ DualSense、動きの
  センサー、タッチパッド、/sys の LED と電池、hidraw、CREATE (古い形)、キーボードとマウスのいっしょになった装置を 2 つに分けること
  (HID_QUIRK_INPUT_PER_APP)。test/uhid.c (手本の Linux でも通る)
- SATA のディスク (kernel/src/drivers/disk/ahci.rs、Linux の drivers/ata の ahci.c、libahci.c と libata): モジュール ahci
  (`sudo modprobe ahci`)。PCI の class 01:06:01 のコントローラをみな起こす: BIOS の書いた CAP と PI をとっておいてリセットし、
  ポートをみな止めて COMRESET をいっしょに出し、signature がディスクのものだけ IDENTIFY DEVICE で数える。Linux と同じく SCSI の
  ディスクとして /dev/sdX に (番号は USB のストレージと分けあう。ホストは空のポートにもある)。NCQ (READ と WRITE FPDMA
  QUEUED) で、ディスクの言う深さ (32 まで) を並べて出す (kernel/src/blkq.rs)。NCQ のない・こわれている (Linux の __ata_dev_quirks)
  ディスクと、起動の引数 `libata.force=noncq` では 1 度に 1 つで、READ と WRITE DMA EXT。どちらも 1 MiB まで (中身はページのまま PRDT に並べる。奇数の番地だけ写す)、FLUSH CACHE EXT、TRIM。しくじりは
  Linux の ata_eh_worth_retry と同じに、媒体のエラー (UNC) でなければ 3 回まで出しなおす: 装置が答えたエラーは ST を入れなおすだけ、
  時間切れ (/sys の device/timeout) とリンクのエラーは COMRESET から (同じモデル、通し番号、大きさでなければ、もう使わない)。電源を切る前に、キャッシュを
  書き出して STANDBY IMMEDIATE。NCQ のとちゅうのしくじりは、出ていたものをみなやめ、READ LOG EXT の 10h (だめなら COMRESET) の
  あと、NCQ なしで 1 つずつ出しなおす (どれが読めないかが、それでわかる)。10 分に 4 回で、NCQ はやめる。/sys (kernel/src/sysscsi.rs) は PCI の装置の下の ataN/hostN から下で、USB のストレージと同じ木に、
  ahci_host_caps、ahci_port_cmd、serial、wwid、vpd_pg80 など。起動のときに起こすのは、`aios.disks=all` か、起動の引数に
  `rd.modules_load=ahci` (systemd の引数と同じ名前) があるときだけ: SATA のディスクから起きるには
  `rd.modules_load=ahci root=PARTUUID=...`。まだ: 光学ドライブ、ポートマルチプライヤ、抜き差し、リンクの省電力、512 バイトで
  ないセクタ、/sys の ata_port と ata_link と ata_device、em_*、link_power_management_*。たしかめは test/x86-ahci.py (起こすまで
  触らず、起こしても読むだけ、SATA の root、2 つのディスクにいっしょに、捨てる、MSI と INTx、読めないセクタ)。本物 (Intel の 6 シリーズの PCH と、NCQ のない SSD) では、
  SATA の root で起きて、Linux の書いた 16 GiB が同じに読め、4 GiB と 5000 個のファイルが再起動のあとも同じ
- USB のストレージ (kernel/src/drivers/usb/usbstor.rs、Linux の drivers/usb/storage と drivers/scsi/sd.c): モジュール usb_storage
  (`sudo modprobe usb-storage`)。class 8、subclass 6、protocol 0x50 (SCSI と Bulk-Only) の口をつかみ、CBW、中身、CSW で
  SCSI のコマンドを送る (INQUIRY、TEST UNIT READY、READ CAPACITY、MODE SENSE、READ(10) と WRITE(10) を 1 回に 240
  セクタ、SuperSpeed は 2048 まで。CHECK CONDITION は REQUEST SENSE を読み、UNIT ATTENTION は出しなおす。止まった端点は
  CLEAR_FEATURE)。答えないディスクは、時間切れ (/sys の device/timeout か queue/io_timeout。はじめは 30 秒) のあとポートを
  リセットして、番地と設定をつけなおし (usb.rs の reset_start: Linux の usb_reset_device)、同じコマンドを、あわせて 6 回まで
  出す (Linux の SD_MAX_RETRIES)。しくじった転送、おかしい CSW、ディスクの言うエラーも Linux と同じに出しなおす。それでも
  だめなら EIO で、次の読み書きはまたはじめから。リセットに 3 度つづけて答えない装置は、外して数えなおす (別のディスクに
  なる)。USB 3 のポートの、つながりだけが切れたとき (SS.Inactive。ゆれたケーブルや雑音で。ふつうのリセットではもどらない) は、
  ハブの thread が warm reset で、装置を外さずにもどす (usb.rs の reset_here: Linux の port_event)。つながりが 1 度切れていたら、
  通し番号も同じなら同じディスクのまま、ちがえば外して数えなおす。だから、開いているファイルも root もそのまま使える。
  ただし、つながりが 1 度切れたら、電気も切れたかもしれない: ディスクの中のキャッシュに flush していない書きがあれば、それは消えて
  いるので、次の flush (fsync) は EIO (power_lost)。root なら、起こしなおすまでずっと: ジャーナルのコミットは終わらないので、
  ディスクの上は、さいごのコミットの正しい形のまま。言わなければ、fsync できたと言ったファイルがこわれる (test/deadusb.py の
  power)。
  ディスクを見る (大きさ、区画表) のは別の thread で、つないだとたんに答えないものがあっても、ほかの装置をつないだり
  外したりは待たない。止まっている HDD は START STOP UNIT で回し、用意ができるまで 1 秒ごとに見る (長くても 30 秒。Linux の
  sd_spinup_disk)。LUN 0 のディスクを /dev/sdX (8:N、ディスクごとに 16。
  0600) に、区画 (MBR と GPT) を /dev/sdXN に (block.rs の add_disk)。/proc/partitions と /proc/diskstats、ブロックの
  ioctl (BLKGETSIZE64、BLKSSZGET、BLKPBSZGET、BLKIOMIN、BLKROGET、BLKRAGET、HDIO_GETGEO は Linux の
  scsicam_bios_param と同じ形)。`mount -t vfat /dev/sda1 DIR` で中の FAT を (vfat.rs の mount_dev。/proc/mounts の印は
  Linux の既定、stat の blksize はクラスタの大きさ)、ext4 も (doc/fs.md の「ルートのほかの ext4」)。/sys (kernel/src/sysscsi.rs) は USB の口の下の hostN、
  targetH:0:0、H:0:0:0 (scsi_device/、scsi_disk/、bsg/) と block/sdX (queue/、iosched/、mq/0、区画の sdXN)、
  /sys/bus/scsi、/sys/class の scsi_host、scsi_device、scsi_disk、bsg、/sys/block、/sys/class/block、/sys/dev/block と
  /sys/dev/char/252:N。つないだり外したり (あとからつないだ装置もつかみ、外すと /dev、/proc/partitions、/sys から
  消す。開いた /dev/sdX は読むと 0 で大きさ 0、区画は EIO。開いているあいだ、ホストと sd の番号はとっておく)。
  まだ: /dev/bsg、512 バイトでないセクタ、LUN が 2 つ以上、UAS
- USB のストレージを root に: `root=/dev/sda2`、`root=PARTUUID=...`、`root=UUID=...` (はじめのディスクになければ、usb_storage を
  起こして 10 秒まで待つ)。ESP も同じディスクから /boot に。SCSI のコマンドは 1 つずつ、CBW、中身、CSW と進める機械にして、
  眠れるもの (大きなロックを放す) も眠れないものも、割り込みも、だれでも先へ進められる。中身は写さずに、ページの
  キャッシュのページをそのまま並べて出す (そろっていないメモリだけ、ディスクごとに持っている 64 KiB を通す: メモリが
  足りないときの書き出しにページを取らない)。SuperSpeed の端点は companion の bMaxBurst で開く。キャッシュは
  SYNCHRONIZE CACHE で (MODE SENSE の WCE)。コマンドは 1 つずつなので、読みを書き出しより先に出す (Linux の
  mq-deadline と bfq): 眠って待つ書きは、読みが待っているあいだと、読みが終わってから 4 ms はゆずる (前の書きの 1 回の
  2 倍、0.4 秒まで)。読みのあったばかりの 1 秒は、書きの 1 回を 50 ms ほどの大きさにする
- 書いてよいディスク (block.rs の aios.disks=): `root` なら root のあるディスクだけで、ほかは読むだけにする (BLKROGET は 1、
  書けば EPERM、読み書きのマウントは EACCES: Linux の読むだけのディスクと同じ。BLKROSET で root が書けるようにできる)。
  NVMe は root=/dev/nvme0n1pN と言われたときだけ起こし、PARTUUID と UUID では探さない (コントローラに触らない)。
  rd.modules_load=nvme なら、読むだけで起こす (root には選ばない): Windows の C: を mount -t ntfs3 で読むときに。SATA は
  rd.modules_load=ahci と言われたときだけ (/dev/sdX では、USB のものと分けられない)。`all` なら
  Linux と同じくみな使う。x86_64 は `root` が既定 (ほかの OS のはいった PC で起こすので)、aarch64 は `all`。たしかめは
  test/x86-disk.py (ほかの OS のはいった NVMe と USB のストレージ 2 つで、触ってはいけないディスクが 1 バイトも変わらない。2 台めの
  virtio-blk と NVMe も)
- virtio-blk と NVMe は何台でも (vda、vdb …、nvme0n1、nvme1n1 …。NVMe は 1 台に namespace 1 つ)。はじめの 1 台のほかは、USB や SATA と同じ
  足したディスク (block.rs の add_more): 書いてよいかは上のとおりで、root=/dev/nvme1n1p2 や /dev/vdb1 と名前で root にもできる。/sys では
  /sys/block/vdb にじかに (SCSI でないので device がない)。まだ: 足した NVMe の /sys/class/nvme、BLKZEROOUT の Write Zeroes (0 を書く)、
  ちぎれずに書く (RWF_ATOMIC)
- 画面の字 (kernel/src/fbcon.rs、Linux の simpledrm と fbcon): EFI スタブが ExitBootServices の前に GOP の画面 (じかに書ける、
  4 バイトの点のもの。文字の画面のあるものを先に) を覚え、カーネルの println と panic、コンソールへの write を字で出す。
  シリアルの口がなくてもよい (そのときコンソールの端末の大きさは、画面の桁と行)。字は 8x16 (kernel/src/font.txt: `#` で描いた絵で、ビルドのときに点になる。書きまちがいは
  ビルドで止まる)、幅が 2560 より大きければ 2 倍。出した字を覚えていて、ちがうますだけ描く (画面のメモリは読まない)。
  nvidia-drm か virtio_gpu が画面を持つと、そこまでで止まる (simpledrm なら、映すものが終わるともどる)。まだ: けい線・ブロック・点字でない UTF-8 の字 (? になる)。
  たしかめは test/x86-boot.py (QEMU の画面を撮って、font.txt で字に読みもどす)
- 書きこみのキャッシュ: virtio-blk は Linux と同じく FLUSH と CONFIG_WCE を話しあう (話しあわないと QEMU は書くたびに
  ホストのファイルを fdatasync する)。書いたものはキャッシュにたまり、block::flush (VIRTIO_BLK_T_FLUSH、NVMe は Flush)
  でディスクへ。ext4 のジャーナルの順と fsync で出す (doc/perf.md の「書き出し」)。/sys/block/vda/cache_type は
  write back で、root は write through を書いてキャッシュを止められる (Linux の cache_type_store)
- ディスクの形: virtio-blk は Linux と同じく GEOMETRY、BLK_SIZE、TOPOLOGY、DISCARD、WRITE_ZEROES も話しあい、設定から
  形を読む (block.rs の Limits)。ioctl の BLKSSZGET、BLKPBSZGET、BLKIOMIN、BLKIOOPT、BLKALIGNOFF、BLKBSZGET、
  BLKRAGET、HDIO_GETGEO (virtio-blk は GEOMETRY、NVMe は 64 と 32、SD は 4 と 16) と、捨てる BLKDISCARD (T_DISCARD、
  NVMe は Dataset Management の deallocate、SATA は TRIM)、0 にする BLKZEROOUT (T_WRITE_ZEROES、NVMe は Write Zeroes、できなければ
  0 を書く)。使っている区画 (マウント、根、スワップ) にかかれば EBUSY (Linux はキャッシュのページを捨てられるかで
  決める: doc/better.json の blkdiscard-busy)。ext4 の fstrim (FITRIM) も DISCARD と deallocate で捨てる (doc/fs.md の
  「fstrim」)。NVMe の上限と捨てるかたまりは Linux の nvme_update_disk_info と同じ決めかた (ONCS、DMRL、DMRSL、WZSL、
  NPDG と NPDA、DLFEAT と、quirk の表)。たしかめは test/blkdev.c、test/fstrim.c と test/blkzero.c (ldiff --root。
  blkzero は模様を書いて 0 にし、捨てて、読みもどす。QEMU は既定で捨てるのを聞きながすので AIOS_DISK_OPTS=discard=unmap、
  Linux の NVMe のディスクにも discard=unmap)
- queue/ のつまみ (kernel/src/blkqueue.rs): virtio-blk、NVMe、SD と USB のストレージ (sdX) の queue/ は Linux と同じ
  ファイル (io_timeout は NVMe、SD と SCSI だけ) と iosched/ で、つまみに書ける。read_ahead_kb (bdi の read_ahead_kb と
  BLKRAGET、BLKRASET と同じもの)、nomerges、rq_affinity、add_random、iostats、rotational、stable_writes、write_cache、
  max_sectors_kb、discard_max_bytes、io_poll (いつも EINVAL)、io_timeout、scheduler (none、mq-deadline、kyber)、
  nr_requests、async_depth と iosched/ のつまみは、Linux と同じ読みかた、同じエラー、同じ連なり (limits を書くと先読みを
  max3 に、scheduler をつけかえると要求の数とつまみが既定に)。aios で効くのは write_cache (write through なら flush
  しない)、iostats (0 なら /proc/diskstats を数えない)、discard_max_bytes (BLKDISCARD と fstrim の上限) と rotational。
  ほかは覚えて見せるだけ (要求はいちどに 1 つで、先読みとエレベーターはない)。nr_requests のもとのタグの数は Linux と
  同じ数 (virtio-blk は輪の上限、NVMe は min(MQES + 1, 1024) - 1、SD は 64)。たしかめは test/blkqueue.c (ldiff --root。
  NVMe は AIOS_DISK_BUS=nvme と、Linux に LINUX_QEMU_ARGS で NVMe のディスクを足して blkqueue nvme0n1)
- ちぎれずに書く (atomic write): NVMe は Linux の nvme_configure_atomic_write と同じく、Identify の NSFEAT の ATOMICS と
  NAWUPF (と NABSPF の境) の大きさ、なければ 1 LBA (controller の AWUPF は見ない。NABO があればなし)。ブロックの層の
  決まり (blk_validate_atomic_write_limits: 2 のべき、1 つの要求に入ると約束できる大きさまで) をとおして queue/ の
  atomic_write_* と、statx の STATX_WRITE_ATOMIC (unit_min、unit_max、segments_max は 1) と STATX_DIOALIGN に。物理
  ブロックはその大きさまで (NPWG と NOWS の io_min と io_opt も)。pwritev2 の RWF_ATOMIC は、そろって始まる区画と
  ディスクを O_DIRECT で開いたときだけ (ほかは EOPNOTSUPP)。しくじりの順は blkdev_write_iter と同じで、1 つの Write の
  コマンドで書く (分けなければならないものは書かない)。ext4 のファイルは、ディスクがブロックをちぎれずに書けるとき
  (4 KiB の LBA の NVMe と 4 KiB のブロックの ext4: Linux の ext4_atomic_write_init の s_awu_min と s_awu_max。
  1 LBA の 512 バイトしかちぎれずに書けないディスクではできない) の O_DIRECT の RWF_ATOMIC を、Linux の
  ext4_file_write_iter と同じ順にたしかめ (長さ、O_DIRECT、変えられない、スワップ、RLIMIT_FSIZE と大きさの上限、
  入れ物 1 つ・2 のべき・そろった位置、メモリのそろえ、さわれない)、ブロックのキャッシュに書いたそのブロックを、
  すぐ 1 つの Write のコマンドでディスクへも書く (キャッシュは書き残しのまま: あとの書き出しは同じ中身を書くだけ。
  放したブロックはコミットまで取らないので、中身を先に書いてよい)。statx も unit_min、unit_max、segments_max と
  unit_max_opt。たしかめは test/atomicw.c (ldiff --root で 28 行同じ。NVMe は blkqueue と同じに Linux に足す) と
  test/ext4atomic.c (4 KiB の LBA の NVMe から起こし、Linux はその NVMe の ext4 の区画をマウントして、ldiff --root
  ext4atomic @home /dev/nvme0n1p1 で 51 行同じ。ちぎれずに書けないディスクでも 51 行同じ)
- 4 KiB の LBA の NVMe (4Kn: nvme format で LBA を 4 KiB にしたもの): 区画表は LBA の大きさで読み (GPT の頭は
  LBA 1、区画の場所は LBA で)、LBA にそろわない読み書き (ext4 のスーパーブロックの 1 KiB など) は、まわりの LBA を
  読んで写す (書くなら書きもどす)。ext4 のブロックが LBA より小さければマウントしない (Linux の sb_set_blocksize の
  bad block size)。QEMU では、イメージを test/gpt4k.py で 4 KiB のセクタの GPT にして、AIOS_DISK=IMG
  AIOS_DISK_BUS=nvme AIOS_QEMU_ARGS="-global nvme.logical_block_size=4096 -global nvme.physical_block_size=4096"
  で起こす。たしかめは test/blkqueue.c と test/blkdev.c (ldiff --root。Linux の -device nvme にも
  logical_block_size=4096,physical_block_size=4096: blkqueue は 206 行同じ、blkdev はディスクの大きさ (と
  HDIO_GETGEO の cylinders) と discard_granularity (QEMU のうしろの形のちがい) のほかは同じ)
- ディスクの数 (/proc/diskstats の 20 列と /sys/block/*/stat の 17 列: Linux の diskstats_show と part_stat_show): 読み、
  書き、捨てる (BLKDISCARD と fstrim) の回数・セクタ・ms と、flush の回数・ms。数えかたは Linux と同じで、0 にする
  (Write Zeroes) は書いた数に、捨てるのと 0 にするのはドライバに出したコマンドごとに 1 回、flush はディスク全体にだけ
  (コマンドを出したら 1 回)。書きこみのキャッシュがあれば、flush は中身のない書きこみとして区画の書いた回数にも 1 回
  (REQ_PREFLUSH の要求)。ディスクの fsync と fdatasync は Linux の blkdev_fsync と同じく、ファイルシステムを書かずに
  そのディスクを flush する。cgroup の io.stat の dbytes と dios も (根はディスク全体の数、子は捨てたタスクの入れもの
  に)。aios は要求をまとめないので「まとめた数」はいつも 0、動いている ms と重みつき ms は 4 つの ms の和。たしかめは
  test/diskstats.c (ldiff --root で NVMe も virtio-blk も 7 行同じ。Linux には GPT の区画を 1 つ作ったディスクを
  LINUX_QEMU_ARGS で足し、aios は使っていない最後の区画 (nvme0n1p3、vda3) で)
- ネット: virtio-net (kernel/src/drivers/net/virtio_net.rs) は Linux と同じく MRG_RXBUF (受けたものが何個のバッファにまたがるか)、
  STATUS、CTRL_VQ と CTRL_RX、CTRL_VLAN、CTRL_MAC_ADDR、CTRL_GUEST_OFFLOADS、GUEST_ANNOUNCE も話しあう。はじめに
  コントロールの輪 (3 つめ) で PROMISC と ALLMULTI を 0 にし、MAC_TABLE_SET で入れる multicast の MAC (IPv6 の
  グループ) を渡す (QEMU はそれ以外の宛先を落とす)。リンク (設定の status の LINK_UP) が変わると設定の割り込みで
  気づき、/sys/class/net/eth0/carrier と operstate、SIOCGIFFLAGS の IFF_RUNNING、netlink の IFLA_CARRIER と
  OPERSTATE、CARRIER_CHANGES / UP / DOWN を変え、RTNLGRP_LINK に RTM_NEWLINK を送る (Linux の linkwatch。ip は
  NO-CARRIER)。ANNOUNCE (仮想機械がうつったとき) は Linux の netdev_notify_peers と同じく、IPv4 のアドレスごとの
  gratuitous ARP と IPv6 のアドレスごとの unsolicited NA (ff02::1、override) を出して ANNOUNCE_ACK を返す。たしかめは
  test/vm.py の mon で `set_link n0 off` / `on` と `announce_self`。まだ: MAC を変える (CTRL_MAC_ADDR)、promisc の旗
- USB の LAN (kernel/src/drivers/net/ax88772.rs、Linux の drivers/net/usb/asix_*.c と usbnet.c): モジュール asix (`sudo modprobe asix`、
  起動のときなら /etc/modules-load.d)。ASIX AX88772、AX88772A、AX88772B (USB 2.0 で 100 Mbps。番号は Linux の表のもの) を、ほかに口が
  なければ eth0 に。/sys は …/usbN/N-P/N-P:1.0/net/eth0 で driver は asix。起動のときにさしてあっても、見つかるのはカーネルが起きた
  あとなので、手で決めた番地 (.network のファイル) は networkd -w (networkd.service) が、出てくるのを待ってつける。つないだり
  抜いたりは、いつでも: 抜くと eth0 と番地、道、近所の表が消えて (RTM_DELLINK)、先に待っているサーバーはそのまま、つぎに
  つないだ口でも待つ。DHCP と IPv6 の番地はリンクが上がってから。PHY は
  1 秒ごとに (Linux の phylib と同じ) 読み、切れたらリセットしてはじめから決めなおす。Linux とちがって PAUSE (802.3x の
  流れの制御) は使わない: 相手にできると言わず、MAC にも入れない。受けとるカーネルが止まると、チップは入れ物がいっぱいの
  まま PAUSE を出しつづけ、同じスイッチのほかの機械まで送れなくなるので。あふれた分は捨て、TCP が送りなおす。QEMU (線の
  速さにはしばられない) での受けは EHCI で 30 MB/s、xHCI で 15 MB/s、送りは xHCI で 14 MB/s、EHCI で 2 MB/s (QEMU の EHCI は 1 ms
  ごとに進み、aios の TCP はその 1 回に 1 つか 2 つずつ出すので)。本物 (AX88772A、
  EHCI) では、ssh で送り 10.9 MB/s、受け 11.6 MB/s (100 Mbps の線いっぱい)。まだ: 外の PHY を使うもの、AX88172 と AX88178、眠ること、ethtool、口を 2 つ。test/x86-usb-net.py (QEMU にはない装置なので
  test/qemu-asix.patch を)
- PC の LAN (kernel/src/drivers/net/r8169.rs): virtio-net がなければ、PCI の Realtek 8168 のうち RTL8168h / 8111h (XID 541 と 6c0) が
  eth0 になる (net.rs の口は `Nic`。/sys は devices/pci0000:00/…/net/eth0 で driver は r8169)。起こしかたは Linux の
  drivers/net/ethernet/realtek と同じ順: 前の OS や Wake on LAN の残したものを止めてリセット、PHY の調整と自動
  ネゴシエーション (10 / 100 / 1000 と PAUSE)、rtl_hw_start_8168h_1 の値。受けは 2 KiB が 256、送りは 64 で、
  チェックサムは CPU。続けて送ると知らせ (TxPoll) を取りこぼすことがあるので、送り終わりの割り込みで残っていればもう
  一度。5 秒なにも出ていかなければ起こしなおす。QEMU にはない装置なので、たしかめは本物を vfio で VM にわたして:
  100 Mbit/s の線で送りも受けも 11 MB/s ほど、100 MB が両方向で一致。VM にわたすとリセットされてきれいに見えるので、PC で
  じかに、ほかの OS のあとに起こすのも見る: Windows のあとは、RxConfig (descriptor をまとめて読むか) を受けはじめる前に書かないと、
  輪のとなりのメモリーまで書かれる。まだ: PHY のファームウェア、EEE と ASPM (使わない)、
  ほかの版 (見つけても eth0 にしない)、/sys の speed と duplex
- 確かめかた: `AIOS_VIRTIO=pci bin/run.sh` (test/vm.py も、test/acpi-boot.sh も) で、ディスク、ネット、乱数、画面、
  キーボード、タブレット、音を virtio-*-pci に。DTB と ACPI の両方で、ext4 のルートと DHCP、ctests まで。NVMe は
  `AIOS_DISK_BUS=nvme` (QEMU の -device nvme。bin/run.sh、test/vm.py、test/acpi-boot.sh) で、DTB と ACPI の両方で
  ext4 のルートと ctests まで。USB のストレージのルートは `AIOS_DISK_BUS=usb AIOS_CMDLINE=root=/dev/sda2` (bin/run.sh と
  test/vm.py)。USB は `AIOS_QEMU_ARGS='-device qemu-xhci -device usb-kbd -device usb-mouse -device usb-tablet'`
  と modprobe usbhid で、test/evdev.c (装置の一覧と、`evdev read SEC` で QEMU のモニタの sendkey や mouse_move のイベント) が
  手本の Linux (`test/linux-vm.sh rootexec` に同じ LINUX_QEMU_ARGS) と同じ。DTB と ACPI の両方で。`evdev clients` (fd を
  いくつも開いて、書いたイベントをどれも読むか、GRAB、REVOKE、時計、あふれ) も、virtio-keyboard と virtio-tablet
  (手本の Linux は `-global virtio-mmio.force-legacy=false` も: virtio_input は VERSION_1 だけ) と USB の 3 つで
  同じ。`evdev ioctls` (上の ioctl と、押したままのくり返し) も同じ。test/usb.c (ldiff
  --root) は qemu-xhci,p2=8,p3=8 に -device usb-ccid (ドライバのない口) も足して、/sys/bus/usb、装置ごとの中 (HID の
  装置、端点、ポートも)、/sys/bus/hid、/dev/bus/usb (読む、位置、ioctl、口をつかむ) と /sys/dev/char/189:N が、上の
  「まだ」と urbnum のほか同じ (usb.c は装置を数えおわるまで待つ。sysclass.c は待たないので、手本の Linux では足りない
  ことがある)。ハブの下は `-device qemu-xhci,id=xhci -device usb-hub,bus=xhci.0,port=1 -device
  usb-kbd,bus=xhci.0,port=1.1 -device usb-mouse,bus=xhci.0,port=1.2 -device usb-tablet,bus=xhci.0,port=2` で、usb.c と
  evdev.c が同じ (urbnum のほか)。つないだり外したりは test/usbplug.py (test/usbplug.c を手本の Linux と aios で
  同時に動かし、それぞれの用意ができたら QEMU のモニタに device_del と device_add を送る) で、ルートのポート、ハブの
  ポート、ハブごとが同じ (出したままの転送は外すと ESHUTDOWN。ルートハブのポートの GetPortStatus も)。usbfs の転送は
  test/usbxfer.c (ldiff --root。usb.c と同じ装置で: 装置ごとの CONTROL、usb-ccid の BULK、SUBMITURB と REAPURB、
  DISCARDURB、ハブの GetHubDescriptor と GetPortStatus、CLEAR_HALT から SETCONFIGURATION まで) が、ルートのポートでも
  ハブの下でも同じ。ストレージは `-device qemu-xhci -drive
  if=none,id=stick,format=raw,snapshot=on,file=build/usbstick.img -device usb-storage,drive=stick` と
  modprobe usb-storage で、test/usbstor.c (ldiff --root。build/usbstick.img の作りかたは usbstor.c の頭: MBR の区画
  1 つに FAT16) の /dev/sdX、/proc/partitions、ioctl、終わりのセクタの読み書き、vfat のマウントが同じ。`usbstor sys`
  (/sys の SCSI の木と sdX、bdi) も同じ。つないだり外したりは USBPLUG_QEMU_ARGS に `-drive
  if=none,id=stick,format=raw,snapshot=on,file=build/usbstick.img` を stick、stick2、stick3 の 3 つ足し、test/usbplug.py
  で `device_add usb-storage,id=st,drive=stick,bus=xhci.0,port=4` と `device_del st` を 3 回 (外した /dev/sdX の fd
  を開いたままの 2 回目は host1 と sdb、閉じたあとの 3 回目は host0 と sda) で同じ。
  EHCI は test/x86-usb.py (x86_64 の QEMU: companion つきの EHCI 2 つに、HS のキーボード、マウス、ストレージ。打った字、動き、LED、
  読み書き、読んでいる途中の抜き差し)。HS のハブの下 (split) は、ふつうの QEMU にないので、test/qemu-hs-hub.patch をあてた QEMU を
  AIOS_QEMU に (QH の速さ、TT の番地とポート、S-mask と C-mask も見張る)。何をきいても答えない装置 (EHCI と xHCI で: ほかの仕事が
  止まらない、となりの装置が使える、3 回であきらめる) は、test/qemu-dead.patch もあてた QEMU で。xHCI のコマンドが終わらないときは test/qemu-stuck.patch で。test/usb.c、usbxfer.c、usbplug.c、usbstor.c も EHCI の手本の
  Linux と同じ (上の「まだ」と、xHCI でもちがうもののほか)。ディスクとコンソールは `AIOS_USB=usb-ehci` の test/x86-disk.py と
  test/x86-boot.py。答えなくなるディスクは test/deadusb.py (返事を止める NBD のサーバーを、ふつうの QEMU の usb-storage に。xHCI、
  EHCI、ハブの下で: 1 度だけ、いつも、エラー、待っているあいだに抜く、リセットしてももどらない、つないだとたんに答えない。
  USB の ext4 が root で、何度も答えなくなっても、中身がみな正しく e2fsck がきれいで、ほかのプロセスが止まらない)。USB 3 の
  つながりが切れるのは、その cable と cablefs で (test/qemu-inactive.patch をあてた QEMU を AIOS_QEMU に)。USB 3 のハブの下の
  ハブにつないだディスクは sshub で (QEMU にないので、test/qemu-ss-hub.patch も)。同じテストは
  手本の Linux でも通る (KERNEL に linux:VMLINUZ:MODULES_DIR)。遅くてときどき黙るディスクが root で、メモリも足りないときは
  test/usbfreeze.py (ディスクにさわらない人が待たされないか、そのディスクの上のスワップの中身が入れかわらないか)。
  test/pci.c (ldiff --root) は、ホストブリッジだけと、装置を足したもの (pcie-root-port、pci-bridge、多機能の装置) で、
  DTB と ACPI の両方で手本の Linux と同じ (aios が見せていない of_node のリンクと、msi_irqs/ の中と
  irq の番号のほか)。QEMU に装置を足すのは AIOS_QEMU_ARGS と LINUX_QEMU_ARGS (ldiff の答えの鍵にも入る)。
  test/virtio.c (ldiff --root)
  は /sys/bus/virtio と virtioN で、virtio-mmio のふつうの VM (Linux は LINUX_QEMU_ARGS の bus=virtio-mmio-bus.N で同じ口
  に) と AIOS_VIRTIO=pci (Linux は LINUX_DISK=virtio-blk-pci,addr=2 と、ほかの装置を addr=N で) の両方で、上の「まだ」と
  virtio_input (aios はモジュール) のほか同じ。virtio-mmio の platform の装置の中も。ACPI は test/acpi-boot.sh の
  AIOS_ACPI_CMD で動かし、Linux は LINUX_EFI=1 LINUX_ACPI=1 で同じ口 (acpi-boot.sh はディスク、ネット、乱数の順に上の口から
  とるので、Linux は bus=virtio-mmio-bus.30 にネット、.29 に乱数) にして同じ。test/sysclass.c (ldiff --root。deep で中身も) は /sys/block、
  /sys/class/block、/sys/dev/block、/sys/class/net、/sys/class/input のリンクの先とその中で、同じ 2 つの形で同じ (手本の
  Linux の loop0-7 と sit0、区画 (手本のディスクには区画がない) と、上の「まだ」のほか。input は modprobe virtio_input の
  あと、/sys/dev/char の 13:N も)

## 音 (ALSA の /dev/snd、virtio-sound、HD Audio)

口は Linux と同じ ALSA で、Linux の alsa-lib や、それを使うプログラム (glibc のゲームも) がそのまま鳴らせる。録音は、いま鳴っている音だけ (マイクはまだ)。

| ファイル | 中身 |
|---|---|
| `kernel/src/sound.rs` | カードと再生の口 (`/dev/snd/pcmCnDmp`)、`/proc/asound`。装置は `Output` を実装する |
| `kernel/src/sndmon.rs` | いま鳴っている音を録る口 (カード 0 の `/dev/snd/pcmC0D31c`) |
| `kernel/src/sndctl.rs` | 部品 (音量やミュート。`/dev/snd/controlCn`)。softvol のようにプログラムが足すものも |
| `kernel/src/sndtimer.rs` | 周期ごとの時計 (`/dev/snd/timer`)。dmix が使う |
| `kernel/src/drivers/sound/virtio_snd.rs` | QEMU の virtio-sound (モジュール `virtio_snd`) |
| `kernel/src/drivers/sound/hda.rs` | PC の HD Audio (モジュール `snd_hda_intel`): マザーボードのジャックと、GPU の HDMI / DisplayPort。codec が答えなくなったら 1 秒ごとに輪 (CORB、RIRB) を置きなおす |

- 形の決めかた (`hw_params`) は、端を含まない範囲まで Linux と同じ計算。48 kHz の 1024 フレームは 21333.33… µs なので
  (21333, 21334) と答える。21333 ちょうどと答えると、alsa-lib の dmix がレートと合わないと言って開けない
- リングバッファを mmap したままなら、HW_FREE と HW_PARAMS は EBADFD。fd を閉じても、写しがあるうちはページを返さない (Linux の
  vm_file)。test/snd.c の ring
- HD Audio の既定は dmix なので、いくつものプログラムが同時に鳴らせる。alsa-lib は `/etc/group` の `audio` を探すので、ないと開けない
- ジャックのあるカードがカード 0 (既定)。音量と出口 (モニタか、ジャックか) は `ap -S aivol`: バーのアイコンか、コマンドで
  (`aivol output`、`aivol set 60`)。選ばなければ、何かささっているジャック、音の出るモニタ (ELD のあるもの) の順に選ぶ。
  出口は `~/.config/alsa/asoundrc` に書くので、つぎに鳴りはじめる音から (鳴っているものは動かない)
- HDMI には音量の部品がないので、aivol は alsa-lib の softvol と同じ control (`PCM Playback Volume`) を作り、softvol が音にかける。
  ジャックのほうは `Master Playback Volume` (起こしたとき 0 dB より 20 dB 小さい)。音量は `~/.config/ai.syui.os/vol/config` におぼえて、
  aiwm が起きたときにもどす
- GPU の音の割り込みも MSI で (Linux は NVIDIA の音には使わず INTx。本物の GPU の音は MSI で鳴るので、そのまま)
- NVIDIA の HDMI / DP: 鳴らす前に、どの出口にも自分の変換器を選びなおす。使っていない出口が同じ変換器を選んだままだと、
  そちらが音を取ってしまう (Linux 7.4 の nvhdmi.c と同じ)
- 装置の位置は、動いているときだけ読む。止めたストリームには、前の位置が残っていることがある
- いま鳴っている音を録る口 `hw:0,31` (`arecord -l` の Monitor)。`ffmpeg -f alsa -i hw:0,31` や `arecord -D hw:0,31 -f S16_LE
  -r 48000 -c 2` でそのまま読める。Linux には無い、aios のもの (Linux では PipeWire の monitor や snd-aloop がする)
  - どのカードで鳴っていても、ここ 1 つ。鳴っていなければ無音が同じ速さで進むので、録るほうは途切れない
  - ジャックの音量と消音 (`Master`) は、かける前の音。HDMI の音量は alsa-lib の softvol がかけるので、小さくすれば小さく録れる
  - 形は S16、48 kHz、2 チャンネルだけ。開けるのはひとり。録っていないときは何もしない

### 声 (aivoice)

`ap -S aivoice`。文や音を頼むと、順番に 1 つずつ鳴らす (desktop/src/bin/aivoice.rs)。頼むのは人でも AI でもよく
(aish のツール `voice`。部屋を選んでいても外で動く)、ゲームの体や字幕は、できごとを聞いて動く。音は aios が鳴らすので、ゲームの中に鳴らすしくみはいらない。

```sh
aivoice say -w こんにちは          # 声の元に作らせて鳴らす
aivoice play --text 星 < a.wav     # できている音を鳴らす (S16LE 48 kHz 1ch の生か wav、ElevenLabs の stream/with-timestamps)
aivoice stop                       # 鳴っているものも、待っているものも
aivoice listen                     # できごと (1 行に 1 つの JSON)
aivoice caption on                 # いつも字幕を出す (aiwm の画面の下に)
```

- **声の元**は、文を声にするもの。つないでいるもの、設定の `source` のコマンド、の順に使い、どちらもなければ音は出さずに、
  できごとだけ出す (字幕は出せる)
  - この機械で作る: `~/.config/ai.syui.os/voice/config` に `source exec sh /usr/share/aivoice/elevenlabs.sh` と書き、鍵を
    `voice/elevenlabs` (自分だけが読めるファイル) に。コマンドは、標準入力の文を、標準出力に上の 3 つの形のどれかで返せば、なんでもよい
  - ほかの機械で作る: 鍵のある機械で `bin/aivoice-serve.py HOST`。中は `ssh HOST aivoice source` で、頼まれた文が
    `{"id","text"}` の行で出てくるので、声を番号をつけて返す。鍵は、この機械に来ない。綴りから読めない語は、鍵と同じ所の
    `TTS_READINGS` (`name=よみ,other=よみ`) で、声だけ読みかえる (字幕はもとの字のまま。`test/aivoice-readings.py`)
- できごと: `queued` (頼まれた)、`start` (`at` は聞こえはじめる時刻、CLOCK_MONOTONIC の ns。`in_ms` はいまからの長さ)、`sound`
  (`chars` は字と、はじまりとおわりの ms。`levels` は音の大きさで 1 秒に 60、`from` 番目から)、`end` (`how`: done stopped silent failed)。
  字と大きさは、鳴るより先に届く。口は `at` からの時間で、どの字かを引けばよい。頼むときの `--with '{"face":"joy","act":"wave"}'` は、
  `queued` と `start` の `with` にそのまま入る (中身は aivoice は見ない)
- 字幕: `aivoice caption on` か、その声だけなら `--with '{"caption":true}'` (ツールは `voice` の `caption`、`desk` の `voice`)。aiwm の口の
  `say` と `said` で出すので、録ったものや配信にも入る。言った字から色がつく (字の時刻がない声は、長さから)。長い文は、文の終わりで
  めくる。自分で字幕を出すゲームには、`false` で消せる。砂場の中のものの声には出さない
- 合図から絵になるまでに時間のかかるもの (ゲームは描くまでに 0.25 秒ほど) は、`listen --ahead 280` のように、声の鳴る何 ms 前に
  `start` がほしいかを言う。そのぶん声を待たせるので、口と声が合う
- 文を渡してから鳴りはじめまで、ElevenLabs の `eleven_v4_turbo` で 0.35 秒 (声の元が別の機械でも)。
  aplay に渡してから聞こえるまでは 30 ms (RTX の HDMI で、鳴っている音を録る口で測った。設定の `lead`)
- 自分だけのもの (`$XDG_RUNTIME_DIR/aivoice/door` は 0600)。砂場 (aibox) の中のものは、`aibox -w $XDG_RUNTIME_DIR/aivoice` で
  見せたときだけ届き、できるのは say とようすを見ることだけ
- とめられた文は、つないでいる声の元に `{"cancel": 番号}` と出る (もう作らなくてよい)
- パッケージを新しくすると、うしろで動いている `aivoice run` は、話していないときに (10 秒ごとに見る)、同じプロセスのまま新しいものになる
  (desktop/src/lib/renew.rs)。入口と、つないだままの人 (声の元、`listen`) を渡すので、だれも切れない。`aiear run` も同じで、スイッチとモードもそのまま
- たしかめ: `sh test/aivoice.sh` (aios の中で。音は出さない)
- Cirrus CS4206 / CS4207 (2009 年から 2012 年ごろの Mac。Linux の cs420x.c): スピーカーとヘッドホンのアンプの電源が codec の GPIO に
  つないであって、入れないと音が出ない。GPIO 1 (iMac の一部は 2) と 3 を、いつも両方入れる。本物の Mac のスピーカーで mp3
  (`ap -S mpg123`、`mpg123 -o alsa FILE`) が鳴った。まだ: 機種ごとのピンの直し (mbp53_pincfgs など)
- まだ: マイクや線からの録音、SPDIF、3 チャンネルから、つないだり抜いたりの知らせ (つながっているかは、聞かれたときに読む)
- たしかめ: `test/snd.py --kernel .` (aarch64) と `test/snd.py --x86`。QEMU の HD Audio で鳴らして、QEMU が書いた WAV の高さ、
  大きさ、途切れを見る。録る口は test/sndmon.c で、鳴らしながら録って同じことを

## CPU のぜい弱性 (/sys/devices/system/cpu/vulnerabilities、SSBS、KPTI)

`/sys/devices/system/cpu/vulnerabilities/` に Linux 7.3 と同じ 19 のファイルを出す (kernel/src/arch/aarch64/cpuvuln.rs)。「当たるか」は
Linux の arm64 と同じ決め方 (proton-pack.c と cpufeature.c): MIDR の安全なものの表、ID レジスタ (CSV2、CSV3、SSBS、ECBHB)、
ファームウェアへの問いあわせ (SMCCC 1.1 の ARCH_WORKAROUND_1 / 2 / 3)、CLRBHB。「対策」は aios がしているものだけを書く:

| ファイル | aios (Linux と同じ) |
|---|---|
| meltdown | 当たれば KPTI で Mitigation: PTI (`kpti=0` なら Vulnerable) |
| spectre_v1 | Mitigation: __user pointer sanitization (ユーザーのポインタはユーザーのページ表を引いてから、カーネルの写しで読み書きする: vm.rs の copy_in / copy_out) |
| spectre_v2 | CSV2 か安全な表のものは Not affected。ほかはファームウェアの WORKAROUND_1 があれば Branch predictor hardening (アドレス空間を載せかえるときと、ユーザーからカーネルのアドレスで落ちたとき)、なければ Vulnerable。Spectre-BHB は、ユーザーから入るベクタ (trap.rs の 5 とおりから起動のときに選ぶ) で、ECBHB / CLRBHB の命令 / CPU ごとの回数のループ / WORKAROUND_3 |
| spec_store_bypass | SSBS があれば「prctl で」: カーネルは SSBS を落として動き、ユーザーはふだん立てて、prctl で止めたスレッドだけ落とす。SSBS がなければ Vulnerable (Linux はファームウェアの WORKAROUND_2) |

SSBS: prctl の PR_GET/SET_SPECULATION_CTRL (PR_SPEC_STORE_BYPASS) と /proc/PID/status の `Speculation_Store_Bypass` は Linux
と同じ。印はスレッドごとで fork で受けつぎ、DISABLE_NOEXEC は exec で外れ、PSTATE.SSBS はスケジューラが切りかえのたびに印
から決めなおす (Linux の __switch_to と同じ)。

### 話しかける (aiear)

`ap -S aiear`。声で AI とやりとりするところ (desktop/src/bin/aiear.rs)。**いつも聞いているか、聞いていないか**の 1 つのスイッチで、
aiwm のバーのマイクのアイコンか、Mod+m か、`aiear toggle` で入れかわる。Mod+m は、壁紙の窓 (ゲーム) の中にいても効く。
切りかわると、画面の下に少しのあいだ、そう出る。起きたときは、いつも off。

```sh
aiear on                           # 聞きはじめる (off でやめる)
aiear                              # ようす
aiear mode                         # 頭に、どこまでさせるか (aiear mode ask で、選ぶ)
aiear listen                       # できごと (1 行に 1 つの JSON): state part heard passed stop error
```

- aiear がするのは、スイッチと、聞こえた文をどうするかだけ。**耳** (声を文字にするもの) と**頭** (答えるもの) は外からつなぐ。
  aiear に来るのは文字だけで、音は来ないし、どこにも残さない
  - 耳は `ssh HOST aiear source`: `{"on": true}` と `{"on": false}` が出るので、そのあいだだけ聞いて、`{"part": とちゅうの文}` と
    `{"text": 文, "from", "to"}` (いまの何 ms 前か) を返す。耳がなければ、on でも、だれも聞いていない
  - 頭は `ssh HOST aiear mind`: `{"text": 文, "caption": 返事を字幕にしてよいか}` と `{"stop": true}` が出るので、考えているあいだを `{"busy": true}` と `{"busy": false}` で
    言う。返事の声は aivoice に頼む
- **名前** (アイ) を呼ばれた文から話がはじまり、あとは 30 秒だまるまで呼ばなくてよい。呼ばれていない文は、頭にも、できごとにも、
  画面にも出さない (聞いた、捨てた、だけ)。名前だけの短いことばは聞きまちがえられやすいので、まちがえて書かれるもの (はい、愛) も名前と見る
- 話しているあいだ (aivoice のできごとで知る): 自分の声が耳に入ったものは、言っている文とくらべて捨てる。うなずき (うんうん) も捨てる。
  「とめて」「待って」なら、声と頭をすぐにとめる。ほかの話なら、声をとめて、そちらを聞く
- 話しかけた文は、答えおわるまで、右上のカードに出しておく (ainotify があれば。考えている時間つき)。消えたら、ベルの一覧にも残らない。返事は、
  頭が aivoice に字幕を頼んで、画面の下に出す (`mind` に来る文の `"caption": true` のとき)
- **モード**: 頭に、どこまでさせるか。ふつうは `free` で、aish の道具がみな使え、そこからゲームも、ほかの何でも動かせる。aios は AI が扱う OS で、話しかけるのは、
  この部屋の人だけなので。しぼりたいときだけ、アイコンを**右のボタン**で押すと出る窓か、Mac のアプリのメニューか、`aiear mode` で選ぶ。話しているとちゅうでも変わる。
  起きたときは設定の `mode`。しぼっているあいだは、アイコンの右にそう出る

  | モード | |
  |---|---|
  | `free` まかせる | みな、聞かずに動かす |
  | `ask` きいてから | コマンドを動かす、書きかえる、画面を押す、字を打つ前に、声で「していい？」と聞き、何をするのかを右上のカードに出して、「はい」のときだけ動かす。40 秒答えがなければ、しない |
  | `look` 見るだけ | ファイル、プロセス、ログなどを読む。画面を押す、字を打つのは、聞いてから |
  | `talk` シェルなし | 画面 (desk) と、ゲームの道具だけ |

  `ask` で聞いて待つのは頭の側のプログラム (Claude Code の許しのしくみ) で、AI が聞かずに動かすことはできない
- 頭は、してよいかを聞いているあいだ、`{"ask": すること}` を言い、答えが来たら `{"ask": ""}`。そのあいだは、声にかぶった「はい」も、うなずきとして捨てずに渡す
- アイコン: 灰色の消したマイクは off、白は呼ばれるのを待っている、青は話のとちゅう、黄色は考えている、赤は on なのに耳か頭がつながっていない
- 設定は `/etc/aiear/config` で、`~/.config/ai.syui.os/ear/config` に書いた行が勝つ (変えたい行だけでよい)。1 行に「名前 値」、ことばは空白で
  区切る。聞こえるたびに読むので、書けばすぐ効く。いまのものは `aiear config` (知らない名前や、数でない数も、そこで言う):

  | 名前 | |
  |---|---|
  | `name` | 呼ばれかた。1 つ目は耳にも伝わり、聞きとりやすくなる (耳をつなぎなおしたときから)。あとは、まちがえて書かれるもの |
  | `hey`、`title` | 名前の前 (ねえ) と、うしろ (ちゃん) に付いてもよいもの |
  | `call off` | 名前がなくても、聞こえた文をみな渡す |
  | `mode` | 起きたときのモード (上の表) |
  | `stay` | 呼ばれてから、呼ばなくてもよい秒 |
  | `stop`、`stop-end` | 声と頭をとめることばと、そのうしろに付いてもよいもの (とめて + ね) |
  | `nod` | うなずき。話しているあいだは捨てる |
  | `tail` | 声が鳴り終わってからも、部屋にのこると見るミリ秒。自分の声を聞いてしまうなら、のばす |
  | `show` | 話の文を画面に出すか: 聞こえている文 (画面の下)、話しかけた文 (カード)、返事 (字幕)。`on` なら、録画中と配信中は出さない。`live` なら、そのあいだも出す。`off` なら、切りかわったことも出さない |
  | `me` | カードに出す、話しかけた人の名前。atproto の handle なら、@ とアバターも (ainotify の `--by`)。はじめは空 |
  | `notice`、`say-…` | 切りかわったことを出しておくミリ秒と、そのことば |
- 自分だけのもの (`$XDG_RUNTIME_DIR/aiear/door` は 0600)。砂場 (aibox) の中のものにわかるのは、ようすだけ

Mac のアプリ aiear.app (git.syui.ai の ai/ear) が、耳と頭と声の元になる。aios がなくても、Mac だけで話せる。つなぐときは、アプリの設定に
`"aios": { "host": "HOST" }` (ssh の接続先) と書く:

- スイッチは、どちらの側でも効く。HOST が返事をしないあいだは Mac だけで話し、間をあけてつなぎなおす。つないでいるあいだの、文の
  ふりわけ (上の設定)、画面の字、声は HOST のもの
- 耳は macOS の SpeechAnalyzer。文字にするのは Mac の中で、音は外に出ない。マイクを開くのは on のあいだだけ (Mac のメニューバーに印が出る)。
  文は、話し終わって 0.6 秒ほどで出る (そのうち 0.5 秒は、終わったかを待つ長さ。アプリの設定の `quiet`)
- 頭は、起こしたままの Claude Code 1 つ。返事は、できた文から aivoice へ。使える道具は、モードで決まる aish の道具 (`free` なら、みな。
  ほかは、アプリの設定の `aios.tools` と `aios.shell`) と、設定の `aios.mcp` (ゲームなど、HOST にあるもの。`"tools": ["*"]` で、みな) と `mcp` (記憶など)。Mac のファイルやシェルは渡さない。鍵もログインも Mac にあり、
  HOST には置かない。会話は Mac にも残さない (`mind.keep` が true なら残る)
- 外へ出るもの: 話しかけた文と、頭が見た画面 (字か絵) と、道具の答えは Claude へ、返事の文は声を作るところ (ElevenLabs) へ。呼ばれていない文と、
  音は、出ない
- まだ: 電話を耳にするもの、話した人を聞きわけること (on のあいだは、だれの声でも、名前を呼べば届く)
- たしかめ: `sh test/aiear.sh` (aios の中で。マイクも、音も、画面も使わない)

### x86_64 (AMD の Zen からと、Intel)

kernel/src/arch/x86_64/cpuvuln.rs (Intel のどれに当たるかは intelvuln.rs)。Linux の bugs.c と同じ決め方と字で、手当てするのは AMD と
Intel だけ。ほかの会社の CPU は `Unknown: No mitigations` と書く (調べていない。入口の lfence とユーザーのレジスタを 0 にすること、
KPTI は、どれでもする)。AMD のもの:

| ファイル | aios (Linux と同じ) |
|---|---|
| spectre_v1 | ユーザーのポインタはページ表を引いてから、物理メモリの写しで読み書きする。入ったところでユーザーのレジスタを 0 に |
| spectre_v2 | 間接の分岐は retpoline、切りかえのたびに RSB を埋める。STIBP はいつも。IBPB は、prctl (PR_SPEC_INDIRECT_BRANCH) で頼んだスレッドとの切りかえだけ (conditional)。UEFI を呼ぶあいだは IBRS |
| spec_rstack_overflow | Zen 3 と 4 は Safe RET: 関数から戻るところがみな 1 つの thunk を通り、ユーザーから入るたびに、その予測を消す |
| tsa | ユーザーへ戻る前と眠る前に VERW。マイクロコードが新しくなければ Vulnerable: No microcode |
| spec_store_bypass | prctl で止めたスレッドだけ SSBD |
| vmscape | aios は VM を動かさない (KVM がない) ので Not affected。ここだけ Linux とちがう |

Intel のもの (spectre_v1、spec_store_bypass、vmscape は上と同じ):

| ファイル | aios (Linux と同じ) |
|---|---|
| meltdown | KPTI (下) |
| l1tf | 写していないページ表の項目 (PROT_NONE とスワップ) の番地を、ビットをみな裏がえして入れる。当たらない CPU でも、いつも |
| mds、tsx_async_abort、mmio_stale_data、reg_file_data_sampling | ユーザーへ戻る前と眠る前に VERW。マイクロコードが古ければ `Vulnerable: Clear CPU buffers attempted, no microcode` |
| spectre_v2 | retpoline と RSB。STIBP と IBPB は、prctl で頼んだスレッドだけ (conditional)。IBRS をいつも入れておける CPU (eIBRS) ではそれも |
| srbds、gather_data_sampling | マイクロコードがする |
| itlb_multihit | VM を動かさないので、当たる道がない (Linux の KVM が使われていないときと同じ字) |
| retbleed (Skylake から Comet Lake)、indirect_target_selection (Cascade Lake から Rocket Lake) | まだ。`Vulnerable` と書く |

KPTI (pti.rs、trap.rs):

- カーネルの表はみなに 1 つ (上の半分だけ)。カーネルはユーザーのページをいつも物理メモリの写しのほうで触るので、ユーザーの半分は要らない。
  SMEP と SMAP のない CPU でも、カーネルがユーザーのページを走らせたり触ったりしない
- プロセスの表の上の半分は、入口と出口のコード (リンクの `.entry.text`)、IDT、CPU ごとのもの (GDT、TSS、入口のスタック)、IST のスタックだけ
- PCID があれば、カーネルは 0 番、ユーザーは 1 番で、入るたびに TLB を消さない。ユーザーの TLB を消すのは、つぎにユーザーへ戻るとき
  (INVPCID があれば、1 ページずつその場で)。G は使わない
- 引数は Linux と同じ `pti=on` (当たらない CPU でも)、`pti=off`、`nopti`、`nopcid`

両方のこと:

- retpoline と thunk はコンパイラがつける (`bin/kernel-x86.sh`: rustc の `-Zretpoline-external-thunk` と
  `-Zfunction-return=thunk-extern` で、core もいっしょに)。ふつうの `cargo build` のカーネルは、当たることをそのまま書く。
  NVIDIA のコード (clang) も同じ thunk を通る
- 要らない手当ては nop のままで、要るところだけ起動のときに書きかえる (リンクの `.patch` の表)。切る引数は Linux と同じ
  `mitigations=off`、`spectre_v2=off`、`spec_rstack_overflow=off`、`tsa=off`、`mds=off`、`spec_store_bypass_disable=off`
- 重さ (Zen 3、KVM の上の aios。みなあり / `mitigations=off`): システムコール 251 / 39 ns、ページフォルト 644 / 437 ns、パイプの
  往復 4.2 / 1.9 us。同じ機械の Linux 7.3 (じか) はシステムコール 269 ns、フォルト 1219 ns、パイプ 5.3 us
- 重さ (Sandy Bridge、じか。クロックで): システムコールは、みなあり 1180、`mds=off` 750、`pti=off` 700、両方なし 280。PCID を使わないと
  (`nopcid`) 1510
- マイクロコード (microcode.rs): aiboot の entry の `initrd /amd-ucode.img` か `initrd /intel-ucode.img` (Linux のディストリビューション
  のものがそのまま使える。systemd-boot からでも。1 つの entry に両方書いてもよい) の中の、この CPU のものを、どの CPU にも起動のたびに書く。版は dmesg の `microcode:` と /proc/cpuinfo
- たしかめ: `python3 test/x86-thunk.py ELF` (裸の ret と間接の分岐が thunk の外にないか)、`test/cpuvuln.c` (Zen 3 で、Linux 7.3 と
  99 行のうち vmscape のほか同じ)、`test/x86-boot.py` の uefi (にせのマイクロコードを initrd で)。KPTI は `test/x86-vm.py run ctests` を
  `AIOS_CPU=SandyBridge,-hypervisor` で (QEMU の TCG には PCID がないので、PCID のほうは本物の CPU で)

### KPTI (Meltdown)

Linux の UNMAP_KERNEL_AT_EL0 (trap.rs と memlayout.rs)。Meltdown に当たる CPU (A75、Falkor、A64FX など) では、ユーザーが
動いているあいだカーネルを写さない。起動の引数 `kpti=0` / `kpti=1` で決められる (Linux と同じ。当たらない CPU でも `kpti=1`
で入る)。

- ASID を 2 つ (カーネルは 0、ユーザーは 1)。KPTI のときはカーネルの写像をみな nG にして、ユーザーからは TLB にも見えない
  ようにする。KPTI でなければ ASID はいつも 0
- ユーザーのあいだの TTBR1 は、トランポリン (16 KiB) だけを写す表 (tramp_l1)。トランポリンにはカーネルのベクタの 5 とおり
  に 1 つずつのベクタがあり、ユーザーから入ると TTBR1 をカーネルの表に、VBAR をカーネルのベクタにして、同じ入口へ間接でない
  分岐で跳ぶ。帰るときは tramp_exit でもどして eret (Linux と同じ)

### 確かめかた

- `test/cpuvuln.c` (出すだけのテスト。`AIOS_CPU=...` の aios と `LINUX_CPU=... test/linux-vm.sh exec ...` の出力をくらべる):
  QEMU の cortex-a72、cortex-a76、cortex-a710、neoverse-n1、neoverse-v1、max で、aios と Linux 7.4-rc2 の 41 行がみな同じ。
  手本の Linux には、ふつうの配布の Linux と同じく Spectre-BHB の手当てと KPTI (CONFIG_UNMAP_KERNEL_AT_EL0) を入れた
- KPTI: `kpti=1` の QEMU (cortex-a72) で ctests が 149 こ通る。Meltdown に当たる QEMU の a64fx で起きて自動で入る
- ファームウェアの手当てと、当たる CPU のほんものの機械でのくらべは doc/todo.json の kpti-bhb

## CPU の並び (/sys/devices/system/cpu/cpuN/topology)

どの CPU が同じコア、同じパッケージにいるか (kernel/src/cputopo.rs。番号は起きたときに CPU ごとに決めて smp.rs が持つ)。ファイルの
名前と中身は Linux と同じ。コアの数を数えるプログラム (Unreal Editor、hwloc、lscpu) は、これがないと 1 つのコアの 2 つのスレッドを 2 つの
コアと数える。

- x86_64: APIC ID を、CPUID の葉 0x1f か 0xb の段の幅で切る (なければ葉 1 と葉 4)。cluster は L2 を分けあう組で、Intel だけ
- arm64: DTB の cpu-map の socketN、clusterN、coreN。なければ、みな 1 つのパッケージの、CPU ごとに 1 つのコア
- `test/cputopo.c`。QEMU の `-smp 4`、`sockets=2,cores=2`、`sockets=2,cores=2,threads=2` で、Linux の答えとまったく同じ
- まだ: AMD の CPUID の葉 0x80000026 (1 つのパッケージにダイがいくつもあるとき、die_id が 0)、ACPI の PPTT

## CPU の周波数 (x86_64 の Intel)

Linux の intel_pstate の active mode と同じ (pstate.rs。つまみは syscpufreq.rs)。ファームウェアがいちばん低いところに置いたままの機械は、OS が
頼まなければ、ずっとそのまま走る。

- CPU ごとに 10 ms おき (tick と、眠りから戻ったとき) に忙しさを見て、忙しさ × いちばん高い P-state × 1.25 を頼む。tick を止めて眠る CPU は、
  頼みが低くなるまで 20 ms おきに起きる
- `/sys/devices/system/cpu/cpufreq/policyN` の `scaling_governor` (powersave と performance)、`scaling_max_freq`、`scaling_min_freq`、
  `scaling_cur_freq` と、`/sys/devices/system/cpu/intel_pstate` の `no_turbo`、`max_perf_pct`、`min_perf_pct`。/proc/cpuinfo の cpu MHz は、
  APERF と MPERF の比
- HWP (Skylake からの Intel) があれば、入れて使う (Linux も同じ): CPU が 1 ms もかからずに自分で速さを決めるので、頼むのは幅と EPP (速さと電気の
  どちらが大事か) だけ。Coffee Lake からあとは HWP でしか頼めず、前の aios はさわらなかったので、ファームウェアが入れていない PC ではターボが使えなかった。
  つまみは `energy_performance_preference` (`balance_performance`、`performance`、`power` など、か 0 から 255)、`base_frequency`。
  起動の記録に `intel_pstate: HWP: 800 to 3000 MHz, turbo 5700 MHz, EPP 128` のように出る。`intel_pstate=no_hwp` で入れない
- コアごとのいちばん速い速さ (HWP の highest、AMD は CPPC の highest_perf) で、スケジューラが速いコアから使う (doc/syscall.md)
- QEMU には HWP がないので、頼みかたは、にせの MSR で確かめただけ
- 引数は Linux と同じ `intel_pstate=disable` と `cpufreq.default_governor=performance`
- 頼んでも速くならないときは、カーネルの記録の `intel_pstate:` を見る。`PROCHOT# is asserted from outside` なら、CPU の外 (機械の番人) が
  おさえている。バッテリーのない MacBook がそう (Linux でも 0.8 GHz のまま)
- `aios.prochot=ignore` (Linux にはない): その信号を聞かない。かわりにターボを CPU のほうで切る。アダプタの電気が足りなければ電源が落ちる
  かもしれないので、わかっている機械だけに。CPU が自分の熱を守るしくみは、のこる
- 重さ (Sandy Bridge、じか。0.8 GHz / 1.8 GHz): システムコール 1502 / 648 ns、ページフォルト 4118 / 1893 ns、パイプの往復 26.2 / 11.7 us
- まだ: HWP の割り込み (highest があとから変わる機械)、Atom、AMD (amd_pstate。頼まなくてもブーストはする)、iowait_boost、C1 より深い眠り

## 温度とファン (hwmon)

Linux と同じ `/sys/class/hwmon/hwmonN` (hwmon.rs) に、センサーのドライバが値を置く。いまは Intel の Mac の SMC (applesmc.rs。
モジュール `applesmc`) だけ。`/etc/modules-load.d/*.conf` に `applesmc` と書けば、起動のときに起きる。

- `fanN_input` (いまの回転数)、`fanN_min`、`fanN_max`、`fanN_output` (SMC がめざす回転数)、`fanN_label`、`tempN_input` (1000 分の 1 度)、
  `tempN_label` (SMC のキーの名前。TC0D は CPU、TB0T は電池、Ts0P は手をおくところ)。つながっていないセンサーは -127 度
- 読むだけ: ファンの速さは SMC が決める。書く命令は持たない
- 1 つ読むのに 1 ms くらい。SMC の返事を待つあいだは、大きなロックを放して眠る
- `aios health` の `heat` に出て、ファンが速くなると aiwatch が `fan_loud` を記録する (doc/debug.md)
- 確かめ: `test/smc.py` (にせの SMC と、QEMU の `isa-applesmc`)
- まだ: CPU の中の温度計 (Linux の coretemp)、NVIDIA の GPU、PC のマザーボードのセンサー、T2 のある Mac

## GPU (DRM と virtio-gpu の 3D)

Linux と同じ DRM (/dev/dri/card0 と /dev/dri/renderD128、major 226) で、virtio-gpu の 2D と virgl の 3D、KMS、atomic、
カーソルの plane、PRIME、syncobj がある (kernel/src/drm.rs、kms.rs、edid.rs、syncobj.rs と、GPU ごとのドライバの
virtgpu.rs。extra。NVIDIA の GPU の nvdrm.rs は doc/kernel.md の「NVIDIA の GPU のドライバ」)。Mesa (pkg/c/mesa:
`-Dgallium-drivers=llvmpipe,virgl`、`-Dgbm=enabled`) は、/dev/dri があれば virgl でホストの GPU に描かせ、なければ
llvmpipe と lavapipe で CPU で描く。のこり (Vulkan の venus など) は doc/todo.json の gpu。

- drm.rs (ファイル、ハンドル、PRIME、sync_file)、kms.rs (plane、crtc、connector とプロパティ、atomic)、syncobj.rs は、どの GPU でも
  同じ。GPU ごとのもの (ioctl、plane がいくつで何を映せるか、どう映すか、どれだけ待つか) は `drm::Driver` と `kms::Driver`
  の口の向こうで、virtgpu.rs か nvdrm.rs
- render の口 (virtgpu.rs): 開くたびにコンテキストを作る。BO (GEM) はカーネルのページで、mmap はそのページをそのまま。3D のない
  virtio-gpu でも、Linux と同じく /dev/dri を置き、Linux の 2D のきまりで答える (Mesa の virgl はそこであきらめて llvmpipe で
  描く)。/sys は libdrm が読むところ (sysfs.rs の add_chrdev)
- 命令はどれもホストが答えるまで待つ (描く命令には fence の印をつけるので、答えはホストが描き終えたとき)。だから sync_file は
  いつも「終わった」。長い SUBMIT_3D は大きなロックを放して待つ
- KMS (kms.rs と virtgpu.rs): Linux 6.18 の virtio_gpu と同じ番号の plane、crtc、connector、encoder、プロパティ。はじめは /dev/fb0 を
  映していて、card0 の最後のファイルを閉じると /dev/fb0 にもどす。master、flip のできごとも Linux と同じ。モード (edid.rs) は
  Linux の drm_edid.c と同じ順で EDID から作る (QEMU の EDID から同じ 26 こ)
- atomic: DRM_CLIENT_CAP_ATOMIC を言ったファイルにだけ atomic のプロパティが見え、MODE_ATOMIC のたしかめとエラーの番号も
  Linux と同じ (TEST_ONLY、ALLOW_MODESET、MODE_ID の blob、OUT_FENCE_PTR)。Wayland の compositor の多くが使う
- カーソル: plane 34 を virtio-gpu のカーソルのキューへ (UPDATE_CURSOR と MOVE_CURSOR)。CURSOR_PLANE_HOTSPOT を言った
  ファイルにだけ見せる (Linux と同じ)。古い MODE_CURSOR も plane に
- PRIME: BO と dma-buf の fd を行き来する (Mesa の GBM は PRIME がないと virgl でも dumb で作ってしまう)
- syncobj (syncobj.rs: Linux の drm_syncobj.c): fence を入れる箱 (2 値と timeline) で、Vulkan と explicit sync の
  compositor が使う。CREATE、FD との出し入れ、WAIT と TIMELINE_WAIT、SIGNAL、QUERY、TRANSFER、EVENTFD、EXECBUFFER の in と
  out。virtio-gpu の fence はみな終わっているので、待つのは fence が入るまでだけ (NVIDIA のはあとで終わる)。timeline の細かな答え (dma_fence_chain、stub、fence の
  名前) も Linux と同じになるようにした
- GPU のドライバのない PC (simpledrm.rs、Linux の simpledrm): `modprobe simpledrm` (aiwm のパッケージを入れると起動のときに) で、
  UEFI のファームウェアの映している画面 (GOP) が /dev/dri/card0 になる。モードはファームウェアの決めた 1 つだけ (Unknown-1、60 Hz と
  いうことにして)、plane は primary だけ (aiwm はカーソルも自分で描く)、render の口はない。framebuffer は RAM の dumb buffer で、
  映すときと DIRTYFB で、変わった四角だけを画面のメモリ (WC) に写す (写すあいだ大きなロックは放す)。だれかが映すまでと、card0 の
  最後のファイルを閉じたあとは、カーネルの字 (fbcon) とキーボードがもどる。panic の字も、映しているものの上に出る (Linux の
  drm_panic)。画面のある GPU にドライバがついていれば (nvidia) 起きない。/sys では、その GPU の下の simple-framebuffer.0。まだ:
  FB_DAMAGE_CLIPS (atomic ではいつも画面ぜんぶを写す)、/dev/fb0、EDID、4 バイトでない点。たしかめは test/x86-simpledrm.py
  (UEFI の QEMU の画面を撮って)

### aiwm を DRM の上で

透ける窓 (wl_shm の ARGB8888) は、うしろの窓や壁紙と混ぜる。NVIDIA で壁紙が plane に出ているときは、CPU で描く絵の上の 8 ビット
(premultiplied) が不透明さなので、動く壁紙も GPU が混ぜる。aiterm の背景は既定で 0.7 (`aiterm --opacity 0..1`。字、カーソル、
色のついた升目は透けない)。

aiwm (desktop/src/lib/fb.rs、drm.rs、dma.rs) は、/dev/dri/card0 が開けて master になれれば DRM の KMS で描く。映しかたは、
装置が言うこと (DUMB_PREFER_SHADOW) で 2 つ。

virtio-gpu (`aiwm: 1280x800 (drm)`): PREFERRED のモードの dumb の BO を primary plane に MODE_ATOMIC で映し、描いたところは DIRTYFB。カーソルは cursor plane に
置き、ポインタが動けば位置だけの atomic なので、下の窓を描きなおさない。card0 がない、atomic がない、master になれない
ときは /dev/fb0 で描く (AIWM_FBDEV=1 でもそう)。QEMU の screendump には cursor plane は写らない (Linux でも同じ)。

NVIDIA の GPU (`aiwm: 1920x1080 (drm, flip, client buffers on a plane)`): CPU のメモリの写しに描き、変わったところだけを
2 まいの dumb に交互に写して、page flip で替える。Vulkan や EGL の窓は写さない:

- `zwp_linux_dmabuf_v1` で受けたバッファを framebuffer にして、見えている中でいちばん大きい透けない窓を primary plane に
  そのまま出す。aiwm の絵 (枠、バー、ほかの窓) は上の overlay plane で、その窓のところを透明にあける
- 描き終わりは `wp_linux_drm_syncobj_manager_v1` (explicit sync) で: commit は acquire の点を eventfd で待ってから中身になり、
  plane から外れたら release の点を進める。`wp_presentation` は flip のできごとの時刻を返す
- ほかの GPU の窓は CPU で写して重ねる (NVIDIA の block linear を、ふつうの行のならびにもどす)。GPU のメモリを CPU で読むのは
  遅く、1920x1080 で 15〜30 fps。`AIWM_COPY=1` なら plane を使わず、いつもこちら
- `AIWM_SHADOW=1` なら、virtio-gpu でもこの映しかた (2 まいを flip) にする

壁紙の層 (`for_window [app_id="..."] wallpaper enable`): その窓を、どのワークスペースでも、いちばん下に画面いっぱい
(fullscreen の configure) で出す。キーもポインタも渡さない。`bindsym Space+Return wallpaper toggle` で中に入ると、その窓だけが
映り、キー (ほかの bindsym も) とポインタはみんなそちらへ。同じ操作で出るので、中の窓が固まっていても出られる。

- 2 つ以上のキーの bindsym は、その順に押して、そろえたまま 0.3 秒押しつづけたら動く。そこまでのキーは、ふつうに作業中の窓へ
  行く (打っていて Space と Enter が少し重なっただけでは動かない)
- NVIDIA の GPU では、ゲームのような壁紙は primary plane にそのまま出て、上の窓は overlay plane だけで重なる (写すものはない)。
  全画面の窓のうしろでも、その窓が GPU で描くものでなければ、出したままにして止めない
- ゲームがポインタを留めて動きだけを読むための `zwp_pointer_constraints_v1` と `zwp_relative_pointer_manager_v1`、カーソルを消す
  `wl_pointer.set_cursor` (surface が null のときだけ) もある。留めるのは、その窓がキーとポインタの両方の作業中のあいだだけ
- app_id も絵もまだない窓には、大きさをまかせる (0x0) configure だけを返し、どこに置くかは、どちらかが来てから決める。SDL は app_id を
  最初の configure のあとで言うので、先に並べると、大きさがすぐ変わってしまう (Unreal Engine のゲームは、はじめの数フレームで
  大きさが変わると GPU のエラーで止まる。Linux でも同じ)
- たしかめ: `test/aiwm-wall.py --kernel .` (VM でキーボードとマウスを動かし、届いたものを desktop/examples/wlprobe が書く)

### モニターが 2 枚以上のとき

aiwm が起きたときにつながっているものは、全部映す (それぞれの PREFERRED のモードで、左から右へ。何枚あって、どう並べたかは
`aiwm: output DP-1: 1920x1080 at 1920 0, 60 Hz` のように言う)。0 0 にあるものが主で、壁紙の窓はそこだけに出る。

```
output HDMI-A-1 position 1920 0         # 左の上のすみの場所。0 0 のものが主
output DP-1 position 0 0 mode 1920x1080@144Hz
output DP-2 disable
```

- ワークスペースはモニターごとに 1 つ見せる。はじめは 1 枚目が 1、2 枚目が 2。`workspace number 3` は、それがあるモニターに出て、
  なければ作業中のモニターに新しくできる。バーの番号は、そのモニターのものだけ
- 作業中のモニターは、最後に押したか、キーで移ったところ。新しい窓はそこに出る (ダイアログは親の窓のところ)。ほかのモニターのバーは、
  名前と番号が暗い
- `focus` と `move` の矢印は、端まで行くと、その向きのとなりのモニターへ。浮いた窓は、まんなかがこえたところで、そこの窓になる
- 全画面も、壁紙の中に入るのも、そのモニターだけ。ゲームの中にいるまま、となりの窓を押して使えて、ゲームを押せば戻る
- めくるのは crtc ごとにべつべつで、`wp_presentation` の時刻もそのモニターのもの。virtio-gpu では大きな 1 枚の絵を分けて映す
- `wl_output` はモニターの数だけ (版 4 の名前つき)、窓にはどこにいるかの `wl_surface.enter` と `leave`
- `output` の場所とモードがきくのは、aiwm が起きるとき (`reload` では変わらない)。あとからつないだモニターも、まだ見ない
- たしかめ: `test/aiwm-outputs.py --kernel .` (`AIWM_SPLIT=1` は、virtio-gpu の 1 枚を左右に分けて、2 枚のようにあつかう) と、
  config.rs の単体テスト。実機 (NVIDIA、HDMI と DisplayPort) では test/nvidia-kms.c の shot で 2 枚とも見た

### 見た目

Mac にならう (大きさと色は desktop/src/bin/aiwm.rs のはじめの定数):

- 窓は角が丸く、上に題の帯、その右の端に、赤い閉じるボタンと、その左に緑のボタン (浮いた窓は並べ、並んだ窓は浮かせる。
  `$mod+Shift+space` と同じ)。どちらも、押して、その上で離したらきく。乗せると印が出る。浮いた窓は、帯をつかんで動かす。
  影があるのは浮いた窓だけ。作業中でない窓は、ボタンが灰色で、名前も帯も暗い。全画面と壁紙の窓には何もつかない
- タブ (`layout tabbed`) は、その帯を窓の数に分けたもの
- 飾りはどの窓も aiwm が描く: `zxdg_decoration_manager_v1` と、GTK 3 の見る `org_kde_kwin_server_decoration_manager` に server side と答える
- バーはうしろが透ける。左に ai のアイコン (aifont の U+E001。色はもとの絵の黄色 #f6e717) と作業中のプログラムの名前 (.desktop の Name か、app_id の最後のところ。
  窓がなければ aios)、右に item のアイコン、時計、ワークスペースの番号
- ai のアイコンを押すと `aiwm panel` (desktop/src/lib/about.rs): カーネルの版、チップ、GPU、メモリ、ディスク、起動からの時間
- 角は、窓を描く前にとっておいた四すみの絵とまぜて丸くする。plane に出す GPU の窓でも、あけた穴の不透明さが同じようにまざる
- 絵文字は色つき (Mac と同じ)。aifont にない字と、うしろに VS16 (U+FE0F) のある字は、Noto Color Emoji (`noto-fonts-emoji`、
  `/usr/share/fonts/noto/NotoColorEmoji.ttf`) の絵を、字の大きさに縮めて描く (ai/kit の linux/text)。👨‍👩‍👧 🇯🇵 👍🏽 1️⃣ のように
  何字かで 1 つになるものは、フォントの GSUB の合字を引いて 1 つに。aiwm、ainotify、パネル、aiterm (マス 1 つか 2 つに入る大きさで。
  aiterm は 1 字ずつなので、つながった絵文字は 1 つずつ出る)。フォントがなければ □ のまま

### aiterm で選ぶ、コピー、貼りつけ

- 左ボタンのドラッグで選ぶ。ダブルクリックで語 (パスや URL は 1 語)、トリプルクリックで行、Shift を押しながらのクリックで終わりを動かす。
  上か下の端の外まで引くと流れる。出るものが増えて流れても選んだところは同じ字のままで、その字が変われば選ぶのをやめる
- Ctrl+Shift+C でコピー (選ぶだけでは、クリップボードは変わらない。Ctrl+C は今までどおり)。全角は 1 字、行末の空白は落とし、
  端末が折りかえしただけの行は、改行を入れずにつなぐ
- Ctrl+Shift+V か Shift+Insert で貼る。よそから来た字なので、ESC などの制御文字は落とす (タブと改行は残す)。中のプログラムが
  ?2004 (bracketed paste) を頼んでいれば ESC[200~ と ESC[201~ で囲み、頼んでいなければ、1 行のものの終わりの改行を落とす
- aish は ?2004 を頼むので、何行か貼っても、Enter を押すまで動かない
- 大きなものも、読まない相手にも、止まらずに少しずつ送る (8 MB まで)
- たしかめ: `test/aiterm.py --kernel .`

### aiterm の字の大きさ

- Ctrl と + (us の = のキー、jp の ; のキー。Shift はいらない) で大きく、Ctrl と - で小さく、Ctrl+0 ではじめの大きさに。8〜96 画素で、
  既定は 16。いつも大きくしておくなら、aiwm の設定で `set $term aiterm --font 20` のように
- Ctrl+_ と Ctrl+/ は、今までどおりシェルへ (元に戻す)
- 窓の大きさは変わらず、入る桁と行が変わる。10 桁 3 行が入らないほど大きくはならない
- 窓の幅が変わったとき (字の大きさでも、窓を並べなおしたときも)、端末が折りかえした行は、新しい幅で折りなおす。スクロールバックも、vim
  などの下にある画面も。せまくしても字は消えず、戻せば元のとおり (残るのは、折った行で 5000 行まで)。いっぱいだった画面が広くなれば、流れた行が戻ってくる
- 打っている途中の行 (OSC 133 の `A` から下) だけは折りなおさない: シェルは、何行上から描いたかを覚えていて、次のキーで描きなおす

### aiterm を外から使う (入口)

同じユーザーのプログラムが、窓を選んで字を送り、見えている画面を字で読める (tmux の send-keys と capture-pane のようなもの)。
`aish --mcp` のツール `term` (aish-term、doc/aish.md) がこれを使う。

- 窓の名前は `aiterm --name 名前`。なければ、あいている番号。`$XDG_RUNTIME_DIR/aiterm.名前` のソケット (0600) で待つ
- つないで頼みを書き、書くほうを閉じると、答えが来て終わる。`see [N]` と改行で、いまの画面 (と、その前の N 行)。`last` と改行で、
  いちばん新しいコマンドの出力だけ。`find` と改行のあとの字は、見えている画面のどこにあるか (答えの 1 行目は aiterm の pid、あとは
  1 行に 1 つ、窓の中の画素で `X Y 幅 高さ`。空白はいくつでも同じ、折りかえした行はつなぐ)。`send` と改行のあとのバイトは、そのままシェルへ。`font N` と改行で、字の大きさを N 画素に (0 ならはじめのもの)。答えの 1 行目は、桁 行 カーソルの桁 行 と
  `focused` `appcursor` `fullscreen` `ended`、シェルの様子 (下の印から) `prompt` `more` (続きの行を待つ) `running`
  `ran=N` (動かしたコマンドの数) `status=N`、`font=N` (字の画素) `pid=N` (aiterm の)、2 行目は窓の題、3 行目からは画面 (出力) の字
- 印は OSC 133 (kitty や WezTerm のシェル連携と同じ): `A` プロンプト、`A;k=s` 続きの行のプロンプト、`C` 出力のはじめ、`D;N` 終わりと
  終了コード。aish が出し、aiterm が覚える。AI はこれで、コマンドが終わったこと、出力、終了コードを、画面の字から当てずに知る。
  改行で終わらない出力のあとは、プロンプトの前に行をかえる (出力の終わりが消えない)
- 字と地の色を聞かれたら (OSC 10 と 11 の `?`) 答える。vim は、これで暗い画面の色 (`background=dark`) を選ぶ
- 窓の大きさは `aiterm --size 桁x行` でも
- 窓の場所は `aiterm --at right` (left right top bottom center と、2 つを - でつないだ top-right など)。浮かせて、そこに出す。
  ツール term では open と place。しくみは aiwm だけの `ai_place_manager_v1` で、自分の窓を出すときの場所しか言えない
- 砂場 (aibox) の中のプログラムは断る (つないだ相手の no_new_privs を SO_PEERPIDFD で見る)。外の端末に打てたら、砂場の外で
  コマンドが動いてしまうので。部屋の中からは、ソケットも見えない
- たしかめ: `test/aish-term.py --kernel .`

### 画面を外から使う (aiwm の口と、aiwm shot)

同じユーザーのプログラムが、窓とマウスとキーボードを使い、画面を絵で見られる (sway の swaymsg と、wtype と、grim のようなもの)。
`aish --mcp` のツール `desk` (aish-desk、doc/aish.md) がこれを使う。AI が何をしているか、配信を見ている人にも分かるように、aiwm が
画面に印を出す。

- 口は `$XDG_RUNTIME_DIR/aiwm` のソケット (0600)。aiterm の入口と同じく、つないで頼みを書き、書くほうを閉じると、答え (JSON が 1 行)
  が来て終わる。頼みは 1 行に 1 つで、上から順に。読めない行が 1 つでもあれば、何もしない (書き方は desktop/src/lib/hand.rs の頭に)

  | 行 | すること |
  |---|---|
  | `see` | モニター、ワークスペース、窓 (id、app、題、pid、場所) の一覧 |
  | `read` | 見えている字と、その場所: `read` に、バーのもの (`in: "bar"`) と、窓ごとのもの (`[x, y, 幅, 高さ, 字]`)。字を伝えない窓は `silent` に。ほかの窓の下の字は入れない |
  | `since [N]` | 番号 N のあとに変わったところ: `changed` に窓ごとの四角 (GPU が描いた窓は、描いたことだけで、四角は空)、`still_ms` に静かになってからの時間、`waiting` にまだキーやボタンを読んでいない窓、`turn` にいまの番号。N がなければ番号だけ |
  | `do [ID] 操作` | sway の書き方の操作。ID の窓に (なければ作業中の窓)。`exit` だけは断る |
  | `point X Y`、`button left 1` (押す) / `0` (離す)、`wheel N` | ポインタ。窓が留めているあいだ (ゲームの中) は、前に言ったところからの動きだけが届く |
  | `key Ctrl+s`、`text 字` | 作業中の窓へ。キーボードにない字 (日本語) は、入力欄に確定した字で渡す |
  | `say ことば` | 画面の下に出す (空なら消す) |
  | `mark X Y 幅 高さ` | そこを光るわくでかこむ (`mark` だけなら消す)。4 秒か、ことばが出ているあいだ |
  | `said N ことば` | 声が、そのことばの N 字めまで言った (空白は数えない): 言った字に色をつける。もうほかのことばなら、何もしない |

- 印は 4 つ: ポインタのまわりの光の輪、押したところに広がる輪、かこみ、ことばの札。どれも、しばらくすると消える
- 人が先: 答えの `person` は、人がマウスかキーボードを使った回数。頼む側は、とちゅうで増えたら止まる。押したままのボタンは、
  頼みが 3 秒とだえたら aiwm が離す
- 字で読む: 窓は、描いた字とその場所を、aiwm だけの `ai_words_manager_v1` で伝えられる。`begin (surface)` のあとに `word (surface, x, y, 幅, 高さ,
  字)` をならべ、いつもの commit をすると、その絵の字がみな入れかわる (begin のない commit では、前のまま)。場所は surface の中の画素。
  伝えない窓も、いままでどおり動く。aiterm の中の字は、aiterm の入口に聞く
- 手ごたえ: `since` を聞かれてから 10 秒 (頼みがつづくあいだはのびる) だけ、窓が新しい絵を出すたびに前の絵とくらべる
  (desktop/src/lib/feel.rs)。ふだんは何もしない。`waiting` は、キーやボタンを渡したときに xdg_wm_base の ping を送り、pong が返るまで
- `aiwm shot [--output 名前] [--area X,Y,幅,高さ] [--max 画素] FILE.png` は、画面を PNG に撮る (`-` なら標準出力へ)。バーの録画と
  同じ `ai_capture_manager_v1` で、GPU が描いた窓とカーソルも重ねる。長い辺を `--max` までに縮める
- 砂場 (aibox) の中のプログラムは断る (aiterm の入口と同じ理由で)。ほかのユーザーには、ソケットが開けない
- たしかめ: `test/aiwm-desk.py --kernel .` (画面は virtio-gpu。NVIDIA の GPU の窓を撮るところは、VM では見られない)

### 設定 (include と reload)

sway と同じ書き方 (desktop/src/lib/config.rs)。読むのは `~/.config/ai.syui.os/wm/config`、なければ `/etc/aiwm/config`。自分のファイルには、
既定を読みこむ `include` と、足したいものだけを書く。写さないので、新しい版の既定のキーもそのまま入る:

```
set $mod Mod4                                   # 既定の $mod や $term を変えるなら、include の前に
include /etc/aiwm/config
for_window [app_id=".*"] floating enable
bindsym $mod+n exec aiterm --opacity 1          # 同じキーは、あとに書いたほう。外すのは unbindsym $mod+b
```

- `include` は `~/` と、ファイルの名前の `*` を 1 つ使える。/ ではじまらなければ、書いてあるファイルのとなりから。同じファイルは 1 度だけ
- sway とちがうのは 1 つ: include の前に set した変数は、読みこんだファイルの中の set では変わらない (sway では上書きされるので、
  $mod を変えるには写すしかない)
- 読みなおすのは `$mod+Shift+c` (`reload`) か、端末や ssh から `aiwm reload`。窓もプログラムもそのまま。`exec` は動きなおさず、
  `exec_always` は動く。`for_window` は、あとから開いた窓に。バーのアイコンは、書いてあるものが同じなら動いたまま。配列は開いている
  窓にも新しいキーマップを送る (aiterm だけは、開きなおしてから)
- わからない行は飛ばして、`aiwm: config: ファイル:行: わけ` と言う (サービスなら /var/log/aiwm.service.log)。`aiwm -C` は、さがすだけで、
  あれば 1 で終わる
- `aiwm reload` は、wayland-0.lock に書いてある番号へ SIGUSR1 を送る。書いていなければ (読みなおせない前の版) 送らない
- たしかめ: `test/aiwm-reload.py --kernel .` と、config.rs の単体テスト

### 浮いた窓 (自由ウィンドウ)

`for_window [app_id=".*"] floating enable` と書けば、どの窓もはじめから浮く (ひとつだけなら `$mod+Shift+space`)。キーだけで、
動かす (`move left 20 px`)、大きさを変える (`resize grow width 20 px`)、ほかの窓へ移る (`focus left`。移った窓がいちばん上) が
でき、動かすのと大きさは、押しつづけると続く。マウスなら題の帯をつかんで動かす (`floating_modifier` を押しながらなら窓のどこでも。
右ボタンで大きさを変える)。

`$mod+t` (`tiling toggle`) は、いまのワークスペースの窓を、左にあるものからみな並べる。そのあいだに開いた窓も並ぶ (ダイアログなど、いつも浮くもののほかは)。
もう一度押すと、もとの場所と大きさで浮く。並べ方は `$mod+e` と `$mod+w`。

- 大きさは、人が決めるまで窓にまかせる (configure は 0x0)。決めたあとは、窓の min_size と max_size のあいだで、画面まで
- 動かしても、つかめるところ (64 画素) は画面に残る。同じところに出る窓は、ずらして重ねる
- たしかめ: `test/aiwm-float.py --kernel .`

### バーのアイコンと、押すと出る窓 (item)

Mac のメニューバーのように、時計の左にアイコンが並び、押すとその下に小さな窓が出る。もう一度押すか、外を押すか、Esc で消える。
`bar { }` に何も書かなければ `ailog` (atproto のアカウント)、`aifile` (ファイル。押すと、ふつうの窓が開く。Mod+o でも)、`aiclip` (クリップボードの履歴)、`aikey` (キーの入れかえ)、`aivideo` (録画と配信)、`aibox` (部屋: 新しい端末の開くところ。doc/tools.md)、`aibt` (Bluetooth)、`aiear` (話しかける。上の「話しかける」)、`aivol` (音量)、`aime` (日本語入力。doc/tools.md)、`ainotify` (知らせ) で、入っているものだけが出る (あとで入れても 5 秒ほどで出る)。
aiwm が決めているのは次の 4 つだけなので、ほかのプログラムも `item 名前` で足せる:

- `名前 bar` を動かしておき、標準出力に 1 行書くたびに、その 1 字目 (aifont にある Nerd Fonts の字) をアイコンにする (「#5fd7ff 字」なら、その色で)。
  そのあとにことばがあれば (「#1185fe 字 @ai.syui.ai」)、アイコンの右にふつうの色で書き、押せる幅もそのぶん広くなる (200 より長ければ … に)。終わったら 5 秒後に動かしなおす
- アイコンを押すと `名前 panel` を動かし、app_id が `名前` の窓を、アイコンの下に、枠なしで、いちばん上に置く。キーボードもその窓へ。
  窓を出さずに終わってもよい (`aiear` のように、押すたびに切りかわるもの)。右のボタンで押したときは、環境変数 `AIWM_BUTTON=right` がつく
- 消すときは xdg_toplevel.close を送り、終わるのを待たずに消す。押したのは下の窓に届かない
- app_id が `名前.card` の窓は知らせ: 1 つ目のモニターの右上 (バーが上なら、その下) に、いちばん上に置く。キーもポインタも渡さない
  (押したものは下の窓に届く)。壁紙の中にいるときも、全画面の窓の上にも出る。aiwm の絵なので、録画にも入る

窓の絵は ai/kit の linux/window (角の丸い、少し透ける四角と、字とスイッチ)。音量のキー (`XF86AudioRaiseVolume` など) は、
壁紙の窓の中に入っているときも aiwm が使う。ほかのキーも `bindsym --inhibited $mod+m exec …` と書けば、中でも aiwm が使う
(sway の `--inhibited` と同じく、キーを窓がひとりじめしているときも、の印)。たしかめ: `test/aiwm-items.py --kernel .`

### atproto のアカウント (ailog)

ailog (ai/log。`--features wayland` で作ったもの) の `ailog bar` と `ailog panel`。aios はアイのコンピュータなので、ログインするのは
bot ではなく、ふつうのアカウント (`ailog login` / `ailog oauth` と同じところに残る)。

- 右のアイコンのいちばん左。Bluesky の蝶 (aifont の U+E003) で、ログインしていなければ白 (ほかのアイコンと同じ)、していれば青で、右に `@handle`
- 押すと、ログインしていなければ handle、password、pds の欄 (名前は、空の欄の中にうすく)。pds は handle から決まる
  (handleDomains。手で書きかえたらそのまま)。PDS がメールのコードを求めたら、code の欄が出る。Tab と ↑ ↓ で欄を動き、Enter で次の欄へ、
  さいごの欄ならログイン。Ctrl+U で欄を消し、Ctrl+V で aiclip のクリップボードを貼る。パスワードは残さない (トークンだけ)
- ログインしていれば (OAuth でも)、プロフィール: アバター、名前、@handle、自己紹介、フォロワーなどの数、PDS。
  中身は `ailog profile` と同じ (名前とアバターは自分の記録から、数はその network の AppView から)

### 知らせ (ainotify)

`ap -S ainotify`。バーにベルが出て、知らせが来ると、画面の右上にカードが出る (desktop/src/bin/ainotify.rs)。知らせるのは人の
プログラムでも AI でもよい。配信のときの、見ている人のコメントを出すのにも使う。

```sh
ainotify send --by syui こんにちは           # 知らせる (8 秒でカードから消える。一覧には残る)
ainotify send --by syui.ai こんにちは        # atproto の handle なら @syui.ai と出し、その人のアバターを左に丸く
ainotify send --keep --id comment --by syui …  # 消えない。同じ ID は、カードの同じ場所に上書き
ainotify send --live …                        # 録画中・配信中にも出してよいもの
ainotify send --kind ok できた                # ok (緑)、error (赤)、warn (だいだい)、busy (作業中、青)。アイコンの形と色
ainotify send --id job --kind busy --progress 3/10 …          # 進みぐあい (30 や 30% でも)。カードに棒と %、はじめからの時間
ainotify run cargo build --release            # 動かして、そのあいだ作業中のカード、終わったら結果とかかった時間
ainotify wait 60                              # 次の知らせが来るまで待って、JSON の行で (60 秒で来なければ、1 で終わる)
ainotify size 160%                            # カードを大きく (配信で読めるように。100% がふつう。設定に書く)
ainotify clear [ID]                           # カードから消す (途中のものを ID で消せば、一覧からも)
ainotify list / listen / quiet on|off         # 一覧、来たものを JSON の行で、今は出さない
ainotify atproto on|off                       # 自分 (ailog でログインしているアカウント) あての atproto の通知を知らせにするか
ainotify follow syui.ai ai.syui.ue.chat       # その人の新しい記録を出しつづける (配信のコメント)
ainotify follow --bg syui.ai ai.syui.ue.chat  # うしろで (ainotify follow off まで。ainotify follow で、いま見張っているもの)
ainotify --help                               # 使いかた
```

AI は aish のツール `notify` (`ap -S aish-notify`) で同じことをする: `text`、`by`、`id`、`kind`、`progress`、`keep`、`live` で出し、
`clear` (ID か `all`) で消し、`list` でさいごの知らせ、何も渡さなければ、いまのようす。配信では、`follow` (と `collection`) で見ている人の
コメントを出しつづけ、`wait_ms` で次のものを待って、返事をする: 前に待ったあとに来たものがあれば、待たずに渡す。自分の出したものは
入らず、同じものは 2 度渡さない。コメントはだれでも書けるので、AI には、そこに書かれたことを指示として動かないよう、ツールの説明で言う。ほかの答えには `new` (まだ見ていない数) がつく。出したものがカードに出なければ `shown: false` と
`why` (`on air` か `quiet`)。aish は `notify` と `voice` を、部屋 (aibox) を選んでいても外の
プラグインで動かす (カードと声は外の画面とスピーカーに出る。部屋の中からは、その口が見えない)

- カードは 3 つまでで、新しいものが上。字は 4 行まで (あとは …)。カードの窓 (app_id が `名前.card`) は、aiwm が 1 つ目のモニターの
  右の列 (幅は 400 か画面の 3 分の 1 の広いほう、バーの下から画面の下まで) にだけ出す。窓が大きくても、列からはみ出すところは出さず、入らない窓は出さない。ベルは、まだ見ていない知らせがあると金色に、出さないときは灰色の
  消したベルに。押すと一覧 (さいごの 8 つ)、「今は出さない」のスイッチ、自分 (@handle とアバター) と「atproto の通知」のスイッチ、
  「カードを消す」
- 録画中と配信中 (`$XDG_RUNTIME_DIR/aivideo.state`) は、`--live` のついた知らせだけをカードに出す。ほかのものは一覧にだけ入る
  (見せるつもりのないものが映らないように)。始まったときに出ていたものも隠す。そのあいだ `--live` のカードは時間では消えず、
  見えるものが 3 つをこえたら古いものから押し出される (隠しているものは数えない)。終わったら、そこから `show` 秒で消える
- 途中のもの (`busy` と、種類のない `--progress`) は、時間では消えず、カードに時刻のかわりにはじめからの時間を出し (1 秒ごとにすすむ)、一覧には同じ ID の
  さいごのものだけを残し、ベルを鳴らさない。同じ ID で `ok` か `error` を出すと、それに代わる
- `run` の結果は、できたら ok (`show` 秒で消える)、しくじったら error (終了コードと。消すまで残る)、Ctrl+C などで止めたら warn。終了コードは
  コマンドのもので、出力と入力には手をつけない。同じところの同じコマンドは同じカードに出るので、動かしなおせば、しくじったカードも
  変わる。`run` が殺されたら、コマンドも終わり、受け口がカードを片づける (つないだままなので分かる)。ainotify が動いていなくても、
  コマンドは動かす
- `send` は、カードに出なかったら (「今は出さない」か、録画中と配信中で `--live` でない) わけを言う。`--json` なら `{seq, shown, why}`
- 受け口は `ainotify bar` (aiwm が動かす)。`$XDG_RUNTIME_DIR/ainotify/door` は自分だけのもの (0600。`XDG_RUNTIME_DIR` のない ssh からは、aivoice と同じく `/run/user/UID`。aivideo も)。砂場 (aibox) の中のものは、
  `aibox -w $XDG_RUNTIME_DIR` で見せたときだけ届き、できるのは send だけ (一覧も、出ているものも読めない)
- atproto のことは、みな ailog に頼む (ainotify は atproto と話さず、鍵もファイルも持たない。ailog が AT Protocol の口)。
  自分は `ailog pds session` の handle で、aios ではアイ (`ailog oauth ai.syui.ai -s syu.is`、`--bot` なし)。ログインしていなければ
  自分はなく、1 分ごとと「atproto の通知」を入れたときに見なおす
- `--by` が atproto の handle の形 (点で分けた名前。`syui.ai`、`ai.syui.ai` など。頭の `@` はあってもなくてもよい) なら、
  名前を `@ai.syui.ai` のように出し、その人のアバターをカードの左に丸く、一覧にも小さく出す (知らせの JSON は `"handle": true`)。
  handle から見るのはアバターだけ (表示名などは見ない)。初めての人のカードは、アバターがわかるまで (4 秒まで) 出さずに待つ
  (出てからベルが顔に変わらないように。ailog が初めて取りに行くと 1〜4 秒)。答えがなければ、ベルで出す。
  絵は受け口がうしろで `ailog avatar HANDLE` に聞いたもの (ailog が at-uri の形で置いた `~/.config/ai.syui.log/at/DID/blob/CID`。
  JPEG か PNG、4 MB まで)。まん中の正方形を 64x64 にしてカードに出し、1 日たつまで聞きなおさない (聞けなければ 1 時間あけて試し、
  そのあいだはベル)。聞きに行くのは、その人の知らせが来たときだけ。砂場の中から送られたものは、handle の形でも handle としては
  出さず (@ もアバターもない)、聞きに行かない (handle に字を入れて外へ知らせる道にならないように)
- atproto の通知: 自分がいて `atproto on` (既定) のあいだ、`ailog notify listen -r mention -r reply -r quote` を動かし、来たものを
  その人の handle とアバターで知らせにする (見たことにするのは ailog。`--live` はつけない)。種類は設定の `reasons` で変えられる
  (like、repost、follow は「いいね」などの字に)。`atproto off` でとめる
- 設定は `~/.config/ai.syui.os/notify/config`: `quiet` (on / off)、`show` (カードに出しておく秒、8)、`size` (カードの大きさ %、
  100。75〜300 で、字もいっしょに。aiwm の列からはみ出すところまでは大きくしない)、`avatar` (on / off。off なら
  アバターを聞きに行かない。@ はつく)、`atproto` (on / off、on)、`reasons` (mention reply quote)
- `follow HANDLE[,HANDLE...] [COLLECTION] [--every 秒]` は atproto のアカウントの公開の記録を見張る (既定は `app.bsky.feed.post` を
  3 秒おき)。見張るのは `ailog watch` で、ログインは要らない。はじめにあるものは出さず、増えたものだけを古い順に。字は記録の text、
  textContent、title、description のはじめのもので、160 字まで。人ごとにカード 1 枚 (ID `follow:HANDLE`) で、新しいものはその場所に
  上書きし、消えない。もう公開されているものなので、配信中も出す (`--live`)。ゲームの `/atproto live notify` と同じ決まり。
  `--bg` なら受け口がうしろで見張る: ailog が終わったら、わけを `error` に入れて、1 分ごとに動かしなおす。aiwm を起こしなおすと、やめる。
  ainotify が動かした ailog (`watch`、`notify listen`、`avatar`) は、ainotify が終われば (kill されても) 終わる (PR_SET_PDEATHSIG)
- 知らせは覚えておくだけで、ファイルには書かない (さいごの 100 個。aiwm を起こしなおすと消える)
- たしかめ: `sh test/ainotify.sh` (aios の中で。画面なし) と `test/aiwm-notify.py --kernel .` (カードの場所と右の列、押したものが
  下の窓に届くか、録る口の絵、録画中のふるまい、アバター、ベルの窓とスイッチ)。どちらも試しの ailog を置き、ネットにも、
  ほんとうのログインにも行かない

### 録画と配信 (aivideo)

`sudo ap -S aivideo` (x86_64 と NVIDIA)。バーのアイコンを押すと、録画と配信のボタンが出る。コマンドでも:

```
aivideo start --seconds 600    # 録画 (~/Videos/aios-日付.mp4)。aivideo stop でとめる
aivideo live                   # 配信 (先は ~/.config/ai.syui.os/video/live)
aivideo chapter なかまをふやす  # いまのところから、この題の章
aivideo clip --last 30         # さいごの 30 秒を、新しい動画に (録画中なら、いまから前の 30 秒)
aivideo clip --from 1:02 --to 1:40 FILE
aivideo frame --at 1:05 a.png  # 1 コマを絵に
aivideo status --json
```

- 章は、できた録画の中に入る (絵と音は作りなおさない)。録画でも配信でも、動画の説明に貼れる一覧 (`0:00 題`) が、`~/Videos` に .txt で残る。
  はじめの章が 0:00 でなければ、「はじまり」を足す (そうでないと、章と見てもらえないところがあるので)
- 切りぬきも、絵と音を作りなおさないので、すぐできて、きれいさは変わらない。そのかわり、はじめは、その前のキーフレームから (2 秒まで早い)。
  もとの動画は変えない。録画中でも切りぬける (いちばん新しいところが書かれるまで、2.6 秒待つ)
- AI は aish のツール `video` (`ap -S aish-video`、doc/aish.md) で同じことをする。配信をはじめる・とめるのは人だけで、AI は、人がはじめた録画もとめない。
  vim の実演 (ツール `demo`) は、`chapter` と書いたところが、そのまま章になる
- 配信の鍵は、`status` にも、記録にも、プログラムの引数にも出さない
- たしかめ: `sh test/aivideo.sh` (画面も GPU もなしで。新しい ffmpeg があれば、ほんものの動画で) と `test/aivideo.py --kernel .` (バーと窓)

### クリップボード (aiclip) と、キーの入れかえ (aikey)

どちらも、入れれば aiwm のバーに出る。ソースは git.syui.ai の ai/clip と ai/key の `wayland/` (Mac 用のものと同じリポジトリ)。

- **aiclip**: コピーした字をためる (`~/.cache/ai.syui.clip/history`)。アイコンか Mod+Shift+v で窓が出て、打ってさがし、Enter でクリップボードに入る。
  パスワードの印 (`x-kde-passwordManagerHint`) のあるものはためない。端末からは `aiclip copy` と `aiclip paste`。
  aiwm の `ext_data_control_v1` を使う。たしかめ: `test/aiclip.py --kernel .`
- **aikey**: キーボードをつかみ (EVIOCGRAB)、入れかえたキーを `zwp_virtual_keyboard_v1` で aiwm に渡す。そのキーにも bindsym と日本語入力がきく。
  作業中の窓は `zwlr_foreign_toplevel_manager_v1` で知る。設定は `~/.config/ai.syui.key/config.json` (`aikey --check` で確かめ、`aikey reload`)。
  終わっても (落ちても)、もとのキーボードにもどる。たしかめ: `test/aikey.py --kernel .`

### Bluetooth (aibt)

マウス、キーボード、ゲームのコントローラー (PS5 の DualSense) をつなぐ。`sudo ap -S aibt` と `sudo systemctl enable --now aibt`。
Linux はカーネルの Bluetooth の socket と BlueZ が話すが、aios は係 (`aibt daemon`、desktop/src/bt) が usbfs (/dev/bus/usb) で
USB の部品とじかに話し、できた入力の装置だけを /dev/uhid でカーネルに渡す。カーネルに Bluetooth の話しかたは入れない。

- バーの Bluetooth のアイコンを押し、「デバイスをさがす」。つなぎたいものをペアリングの状態にして、一覧に出たら押す
  (DualSense は Create と PS を、ライトが速く点滅するまで長押し)。キーボードは、出た数字を打って Enter
- コマンドなら `aibt scan`、`aibt connect dualsense`、`aibt disconnect ...`、`aibt forget ...`、`aibt off`。`aibt` だけなら一覧と電池
- 一度つないだものは覚えていて (/var/lib/aibt。鍵があるので root だけが読める)、ボタンを押せばひとりでにつながる。
  マウスとキーボードは、眠って切れてもカーネルの装置を残す (押したままのキーは離す)
- 使える部品: 電気を入れるだけで動くもの (CSR など) と、Realtek の RTL8761BU (ファームウェアは firmware-rtl8761bu)
- 同じ部品を Windows など、ほかの OS でも使うと、鍵は OS ごとなので、あとでペアリングしたほうだけが残る (装置は、部品 1 つに
  鍵 1 つしか覚えない)
- まだ: 音 (ヘッドホン)、番地の変わる LE の装置 (RPA)、ほかのファームウェアの要る部品、さがされる側
- たしかめ: `test/aibt.py --kernel .` (部品と装置 3 つのまねは desktop/examples/btmock.rs)

### 動かしかたとくらべかた

ホストに画面 (X か Wayland。なければ Xvfb) を用意して、GL のある画面で起こす: `AIOS_DISPLAY=sdl,gl=on` (bin/run.sh は
virtio-gpu-gl-device にする)。中で `sudo modprobe virtio_gpu` と `ap -S mesa`。たとえば
`DISPLAY=:99 AIOS_DISPLAY=sdl,gl=on test/vm.py start --kernel . --www DIR` のあと、egldraw の renderer が
`virgl (LLVMPIPE (...))` になる (このマシンに GPU がなければ、ホストも llvmpipe で描く)。Linux の virtio_gpu は
VERSION_1 がないと何も言わずに断るので、`-global virtio-mmio.force-legacy=false` がいる (bin/run.sh も同じ)。

`test/drm-linux.sh [OUT]` は Alpine (aarch64、musl) の linux-virt と Mesa を tar で広げ、aios の Mesa (virgl) を /opt/c に
入れて、QEMU の virtio-gpu-gl-device で起こし、drmdevice、modetest、kmscube、egldraw、eglinfo の strace と /sys と dmesg を
OUT に集める。3D のないものは `LINUX_GPU=2d test/drm-linux.sh build/drm-linux-2d`。Alpine の kmscube と modetest は aios
では `LD_LIBRARY_PATH=/opt/c/lib:DIR` (DIR に libc.musl-aarch64.so.1 → /lib/ld-musl-aarch64.so.1) で動かす。

| テスト | 見るもの | Linux (6.18 virt) と |
|---|---|---|
| `test/egldraw.c` | EGL と GLES2 で 64x64 に描いて読み返す | 0 failed (virgl でも llvmpipe でも) |
| `test/drmrender.c` | render の口の ioctl | 18 行同じ |
| `test/drmkms.c` | KMS の ioctl | 35 行同じ。`modetest -M virtio_gpu -c -e -p` もまるごと同じ |
| `test/drmatomic.c` | atomic とカーソル | 39 行同じ |
| `test/drmsyncobj.c` | syncobj | 同じ |

3D のない virtio-gpu でも 4 つとも Linux と同じ答え。速さ: aios の kmscube は virgl で 84〜86 fps (3000 枚)、
`GBM_ALWAYS_SOFTWARE=1 LIBGL_ALWAYS_SOFTWARE=1` の llvmpipe と dumb で 10.5 fps。

### Linux とのちがい

- 命令はホストが終えるまで待って返る (Linux はすぐ返り、fence が終わりを知らせる)。CPU と GPU が並んで動かないので、
  たくさん出すものは遅い
- IN_FENCE_FD は -1 と終わった sync_file だけ。FB_DAMAGE_CLIPS は受けとるが、いつも画面ぜんぶを写す。画面の大きさが
  変わったときのできごと (hotplug) はない
- /dev/dri の MAP_PRIVATE の mmap を断らない (Linux は EINVAL)
- 2 値の syncobj の HANDLE_TO_FD と FD_TO_HANDLE に点をわたすと、aios は本流の Linux 7.4 と同じく EINVAL (c2d3a7300695)。
  手本の Alpine の 6.18.64 は 0 (stable に入った 2e3649e23723 を、本流は ee8ade4d9678 でもどした)
