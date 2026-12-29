# カーネル (地図、守り、ヒープ、スタック、cgroup)

カーネルのファイルの地図 (kernel/kernel.json) と core と extra のつなぎかた、だれが表を守るか (cell.rs)、切って起こす
砂場 (aios.off=)、ヒープが足りないときの道、カーネルのスタックのガード、cgroup v2。

## カーネルの地図 (kernel/kernel.json)

カーネルのファイルと手当てを、AI が先に読んで見通せるように 4 つに分けた一覧 (1 行に 1 つ)。
動いている aios では `/proc/ai/kernel` (だれでも読める)。

| type | 中身 | 1 行 |
|---|---|---|
| `core` | 起動して /init が動き、シリアルに書けるのに要るもの。いつも小さくしていく | 1 つのファイル: name、src、what (測れるものは bench。切れるものは off: ns と vdso だけで、新しく作れなくする・写さないだけ) |
| `extra` | Linux の口 (syscall、/proc、ioctl、ファイルシステム)、aios の機能。なくてもカーネルは動く | 1 つのファイル: name、src、what (切れるものは off、測れるものは bench) |
| `driver` | extra のうち、装置を動かすもの。class は装置の種類 (bus disk gpu input net rng sound usb)、tested はどこで動かして確かめたか (`real` は本物の機械、`qemu` は QEMU などの仮想機械だけ) | 1 つのファイル: name、class、tested、src、what (切れるものは off) |
| `quirk` | ある機械やプログラムのつごうで入れた手当て (Linux の quirk と同じ考え)。外せる条件 (`until`) がある | 1 つの手当て: name、src (いくつものファイル)、cause、what、until、test、off |

quirk のところには、ソースに札 `[quirk NAME]` をつける。リポジトリの `.aios.json` の `kernel` は、ここから
`aish-pkg sync` が作る (driver を class ごとに tested と、quirk の名前)。いまは core 105 ファイル、extra 94 ファイル、driver 24
ファイル、quirk 3 (x86_64 の部品は x86- ではじまる名前)。まだないドライバは doc/todo.json に書く。QEMU だけだったドライバが
本物の機械で動いたら、tested を `real` にする。driver のファイルは `kernel/src/drivers/CLASS/` に置き、`drivers/mod.rs` に 1 行足す (呼ぶ名前は
`crate::NAME` のまま: main.rs が出す)。装置によらない部分 (usb.rs、block.rs、net.rs、input.rs、drm.rs、sound.rs など) は kernel/src に。
シリアル、時計、割り込み、ファームウェアの画面は、起動に要るので core にある。

### test/kernel-json.py が見ること

`python3 test/kernel-json.py` (CI でも) は、つぎがそろわなければ落ち、おしまいに数を出す:

- kernel/src の .rs が、みなちょうど 1 度ずつ core か extra か driver にある。driver には class と tested があり、
  kernel/src/drivers/CLASS/ にある (ほかのものはそこにない)。ソースの札 `[quirk NAME]` と一覧の quirk の src がそろう
- `.aios.json` の `kernel` が、この一覧から作ったものと同じ (ちがえば `aish-pkg sync`)
- `off` のあるものが kernel/src/parts.rs の `NAMES` と同じで、`enum Part` がその順
- `bench` (速さを測るもの) があるファイル。prof の区間の名前は `part:what` (core は `debug::span`、extra は `prof::span`
  でも) で、part は kernel.json の名前 (/proc/ai/prof が part ごとに足す: doc/perf.md)
- core は extra と driver を名前で呼ばない (`CORE_USES_EXTRA_MAX` は 0)。フックの向こうへ移したものは `BEHIND_HOOKS` に入り口と
  いっしょに書き、core がまた名前で呼べば落ちる
- CPU の命令 (`asm!`、`core::arch`) と、TrapFrame のレジスタの名前は kernel/src/arch の中だけ (下の「CPU の種類ごとのところ (kernel/src/arch)」)
- `static mut` は `STATIC_MUT_MAX` (4: 起動のページ表) まで。PerCpu の割り込みのきまり (下の「だれが守るか (kernel/src/cell.rs)」)
- aios がえらんだちがいの名前と doc/better.json の形 (doc/linux.md の「aios がえらんだちがい」)

### CPU の種類ごとのところ (kernel/src/arch)

CPU の種類で変わるものは `kernel/src/arch/<種類>/` に置き、ほかのファイルは同じ名前で呼ぶ (Linux の arch/ と同じ考え)。
aarch64 と、x86_64 (64 CPU、512 GiB まで。C のテストと sysdiff が通る。のこりは doc/todo.json の `x86`)。どの CPU のものをビルドするかは
`cargo build --target` (既定は aarch64-unknown-none-softfloat、x86_64 は x86_64-unknown-none)。x86_64 は、分岐のぜい弱性の
手当てつきの `bin/kernel-x86.sh` で建てる (core ごと。rust-src が要る)。

| ファイル | 中身 |
|---|---|
| boot、smpboot、efientry、kernel.ld | はじめの CPU とほかの CPU の入口、UEFI の入口、リンクの並び。boot はファームウェアのくれるもの (RSDP、コマンドライン、メモリマップ) も |
| trap、switch、irq、cpu | 例外の入口と TrapFrame、プロセスの切りかえ、割り込みの装置、短い命令 |
| memlayout、paging、mmio、mem.S | 番地の配置、ページ表の段の数と項目と TLB、装置の読み書き、memcpy (mem.S は aarch64 だけ) |
| abi、sysno、regs、sigframe、cpufeat、vdso | ユーザーから見える形: 構造体と open のフラグ、システムコールの番号、ptrace のレジスタ、シグナルの枠、CPU の印、vDSO |
| legacy | 古いシステムコール (open、stat、fork、poll など) を新しいものに。aarch64 にはない |
| serial、rtc、power | シリアルのレジスタ (PL011、16550)、時計 (PL031、CMOS)、電源 (PSCI、ACPI の S5) |
| cpuvuln、hwdebug、pmu | ぜい弱性の手当て、ハードウェアのブレークポイント、性能の数え |
| microcode (x86_64) | CPU のマイクロコードをあたらしくする |
| fw (aarch64)、tables (x86_64) | DTB と ACPI の表の、その CPU だけのところ (GIC と PSCI、IOAPIC と FADT) |

よく使う名前 (`crate::trap`、`crate::irq`、`crate::memlayout` など) は main.rs が `arch` から出す。TrapFrame は
`sysno()`、`args()`、`set_ret()`、`pc()`、`sp()` などで触る。ビルドは CARGO_CFG_TARGET_ARCH のディレクトリの kernel.ld を使う。
入ったあとの流れ (システムコール、フォルト、割り込みの順番と大きなロック) は entry.rs、装置の割り込みの表は irqact.rs で、どの CPU も同じ。

x86_64 のきまり:

- 入口は 2 つ: QEMU の -kernel に ELF をわたす (PVH、32 ビット) と、UEFI (aiboot の x86_64 版 BOOTX64.EFI か、じかに)。どちらも
  2 MiB の境ならどこに置いてもよい (上の番地は 0xffffffff80000000 + 2 MiB にリンク)
- 物理メモリの写しは 0xffff888000000000 から (512 GiB まで)。64 GiB までは 2 MiB のページ、その上は 1 GiB のページで (CPUID の
  pdpe1gb がなければ 64 GiB まで: 「mm: only the first …」と出る)。装置とカーネルのスタックは 0xffffc90000000000 から
- 割り込みの番号はベクタ: IOAPIC の GSI n は 0x30 + n (`irq::from_gsi`)、MSI は 0x90 から。LAPIC は x2APIC か xAPIC
- 2 つめからの CPU は、MADT の LAPIC に INIT と SIPI を送って起こす (smpboot.rs)。同じ CPU を LAPIC と x2APIC の両方に書く BIOS が
  あるので、2 度目は飛ばす (Linux の acpi_parse_x2apic。前は、もう走っている CPU に INIT を送って、起動のとちゅうで止まった)。下の 1 MiB の使えるページに踏み台を写す
- ほかの CPU の TLB を消す命令がないので、割り込みで頼む (`smpboot::shootdown`)。カーネルは割り込みを止めて走り、ユーザーのページは
  物理メモリの写しのほうで触るので、カーネルの中にいる CPU は待たない: ユーザーへ戻る前に自分で消す (trap.rs の `trap_ret`)。
  待つのはユーザーで走っている CPU だけ。頼むのは、32 ページまでなら、そのページだけ (`smpboot::pages`。Linux の flush_tlb_mm_range)。頼みがかさなったときと、
  広いときと、KPTI のときは、みな。外したページ表のページは、みなが消し終わるまで返さない (`retire_table`)
- シリアルの口のない PC では、UEFI のファームウェアの画面 (GOP) に println とコンソールの字を出す (fbcon.rs。x86_64 は 2 MiB のページの
  PAT で WC に写す)。字は ASCII と、けい線・ブロック・点字 (UTF-8)。GPU のドライバ (nvidia-drm、virtio_gpu) が画面を持つまで (simpledrm でだれかが映しているあいだも)。そのあいだ、USB などのキーボードで打った字は
  コンソールに入る (kbd.rs。US の並び。usbhid は modprobe か /etc/modules-load.d で)
- PCI の BAR はファームウェアのものを残す (`arch::PCI_KEEP`。Linux の x86 と同じ)
- 書くのは root のあるディスクだけ、NVMe と SATA は言われなければ起こさない (aios.disks=。doc/hw.md)
- アセンブリにも裸の `ret` と、レジスタやメモリからの `jmp`、`call` を書かない: `jmp __x86_return_thunk` と、r11 に入れて
  `__x86_indirect_thunk_r11` (ぜい弱性の手当て: doc/hw.md)。`python3 test/x86-thunk.py ELF` がカーネルぜんぶを見る
- たしかめ: `python3 test/x86-boot.py SH` (PVH と UEFI の両方で sh を動かす) と、
  `python3 test/x86-vm.py build` (x86_64 の Linux で) と `run` (test/*.c と sysdiff。sysdiff の答えは CPU の種類によらない)。
  /dev/kvm があれば KVM で。CI の unix.yml の x86_64 も同じものを動かす

### NVIDIA の GPU のドライバ (kernel/nvidia、x86_64 だけ)

NVIDIA のオープンなカーネルモジュール (620.85.02) の、OS によらない 2 つの部品 (GPU の本体の RM と、画面の NVKMS) を、
カーネルにつなぐ。自分で書きなおさないのは、RM が GPU の中の GSP のファームウェアと 1 つの組だから。`nvidia-smi` と
Vulkan が Linux と同じに動き、GPU につないだモニタに aiwm と GPU で描く窓が出る (のこりは doc/todo.json の `nvidia`)。

| もの | 中身 |
|---|---|
| build.sh | NVIDIA のソースをコミットで決めて取ってきて (このリポジトリには置かない)、clang で建て、つなぎとあわせて build/nvidia/nvidia.o に |
| bar1-reuse.patch | NVIDIA のソースで直すところ。BAR1 の写しをやめても、その種類の空の表が残る。鍵が番地なので、同じ番地をすぐ使いまわさないアロケータでは、Vulkan のプログラムを 1 回動かすごとに 1 KB ほどふえる |
| semsurf-size.patch | NVIDIA のソースで直すところ。semaphore surface をどれだけ写したかを聞けるように (ioctl の `index` を、写した大きさとくらべる) |
| no-snoop.patch | NVIDIA のソースで直すところ。RM は PCIe の No Snoop を自分で入れなおす (VM に渡された GPU のときだけは切る)。いつも切らせる |
| os.c、kms.c | RM と NVKMS が OS に求める関数。NVIDIA のヘッダーでコンパイルするので、型がちがえば建たない |
| drm.c と src/drivers/gpu/nvdrm.rs | /dev/dri (Linux の nvidia-drm)。NVKMS の、カーネルの中の人むけの口 (KAPI) を呼ぶ C のつなぎと、drm.rs と kms.rs (doc/hw.md) の NVIDIA のドライバ |
| none.c | ない機能の関数 (仮想マシン、NVLink、Tegra など) の決まった答え |
| fmt.c | printf の書式 (RM のログと名前)。test/nvidia-fmt.c が libc とくらべる |
| aios.h と src/drivers/gpu/nvidia.rs | つなぎが aikernel に求める少しの口 (ロック、メモリと写し、仕事の列、タイマ、割り込み、ファイル、時計、PCI) と、/dev/nvidia* |
| src/arch/x86_64/vmap.rs | あとから写して外せる番地の窓 (4 GiB)。WC の写しと、ばらばらのページをつづけて見せるのに。外したところは、64 MiB か 1024 か所たまるごとに、全部の CPU の TLB を消してまた使う |

- 入れるのは頼んだときだけ: `kernel/nvidia/build.sh` のあと、`AIOS_NVIDIA=$PWD/build/nvidia/nvidia.o` をつけて `bin/kernel-x86.sh`
  (cfg の `aios_nvidia`)。つけなければ、カーネルは何も変わらない
- GPU があれば、起動のときに `nvidia` のスレッドが始める (2 から 3 秒。ほとんどは GSP の起動)。だれも開いていなくても、電源を切るか
  起こしなおすまで止めない。
  起こしはじめる前に `/sys/bus/pci/drivers/nvidia` に GPU のリンクを置き、起きなければ外す (Linux の really_probe と同じ)。
  起動のときの aiwm は、このリンクがあって `/dev/dri/card0` がまだなら待つ (aiwm.service の `ConditionPathExistsGlob` も)
  `aios.nvidia=off` なら触らない。ファームウェアは、ルートの `/lib/firmware/nvidia/620.85.02/` の `gsp_*.bin` と `ucodes_*.bin`
  (RM と同じ版のもの。このリポジトリにはない)
- **起こすあいだと止めるあいだ、カーネルの字は画面のメモリにさわらない** (`os_disable_console_access`。Linux は console_lock、
  aikernel は fbcon.rs の `hold`: 字は覚えておいて、終わったら描く)。起動のときの画面は BAR1 にあり、GSP が BAR1 を用意する途中にそこを
  通して書くと、BAR1 がこわれたままになる。しるしは `GPPut < WATCHDOG_GPFIFO_ENTRIES`、`Failed to initialize DMA`、`RC watchdog: GPU is
  probably locked` で、nvidia-smi は動くのに、描くものは何も動かない。字が重ならなければ起きないので、ときどきだけに見える (起こすあいだ
  字を書きつづけると、`hold` なしでは 2 回中 2 回、ありでは 4 回中 0 回)
- 電源を切る前と起こしなおす前に、GPU を止める (nvidia.rs の `stop`。Linux の nv_pci_shutdown の順: 画面の装置を返し、RM に止めさせ、
  割り込みと bus master を切る。0.2 から 0.8 秒、10 秒で止まらなければあきらめる)。止められるのは、だれも開いていないときだけなので、
  init は先にプロセスをみな終わらせる (systemd-shutdown と同じ: SIGTERM、端末のあるものには SIGHUP も、5 秒で SIGKILL)。
  ほかから reboot(2) を呼んだときは、3 秒待ってもだれかが開いていれば、止めずに進む
- RM と NVKMS は大きなロックを放して走る (`smp::unlocked`)。眠るとき、起こすとき、ユーザーのメモリにさわるときだけ、つなぎが持つ。
  RM のスピンロックの中で起こすのは、放してから (大きなロックを待つ CPU と待ちあわないように)
- 割り込みは、カーネルのほかのところと同じに止めたまま走る。RM は長く走るので、大きなロックもスピンロックも持たないところ
  (スピンロックを放したとき、回って待つとき) でだけ、たまっているものを受ける (`window`)。GPU の割り込み (MSI) は大きなロックを
  持って RM の上の半分 (`rm_isr`) を呼び、あとの半分は列のスレッドで
- IOMMU は使わず、物理の番地がそのままバスの番地。RAM はどれもふつうに (WB で) 写し、PCIe の No Snoop を切って、GPU の DMA が
  いつも CPU のキャッシュを見るようにする (RM が「キャッシュしない」と言うものも)。VM に渡した GPU では、IOMMU がいつも見せる
  ので、切れていなくても分からない。実機で、入ったままなら RM がメモリのためしでしくじる (RmInitAdapter の 0x25:0x40)
- `/dev/nvidia*` の mmap は、すぐ前の ioctl が決めたもの。写しがあるあいだ、RM が返してもページは空かない。RM が読むだけと
  決めたものは mprotect でも書けない。閉じたあとの片づけは `nvidia-close` のスレッドで、次に開く人はそれを待つ。
  片づけのあいだの tgid と euid は、開いた人のもの (RM は、client を作った人でなければ写しを外させない)
- GPU のメモリとレジスタ (BAR) の mmap は、ページの表に「装置のメモリ」の印 (`PTE_DEVICE`) をつけて写す (Linux の VM_PFNMAP)。
  参照も RSS も数えず、キャッシュのしかた (WC、UC) は mprotect でも変わらない。はじめに触れたときに領域をみな写す。システム
  コールにわたすと EFAULT
- ユーザーのページを GPU に見せるとき (Linux の pin_user_pages) は、その数をページごとに覚える (vm.rs の `PINS`)。コピーオンライトは
  見せている数を引いて数えるので、持ち主が 1 人なら写さずに同じページへ書く。fork は、見せているページだけ、その場で子のほうに
  写す (親と GPU は同じページのまま)。書きもどす先のあるファイルの共有の写しに、GPU が書くのは断る
- 画面の部品 (NVKMS) の `/dev/nvidia-modeset` は ioctl と poll。できごとの知らせとタイマは `nvidia-modeset` のスレッドから
- ユーザーの側のライブラリが読むもの: `/proc/driver/nvidia` の params、version、gpus/*/information (Linux の nv-procfs.c と同じ形)、
  `/sys/module/nvidia/initstate` と `nvidia_modeset`、`/dev/char/195:N` のリンク
- `/dev/dri` の GEM は、GPU のメモリ 1 つ。Vulkan は RM で作ったメモリを `IMPORT_NVKMS_MEMORY` で GEM にし、dma-buf でほかの
  プロセスへ渡す。受けたほうは `EXPORT_NVKMS_MEMORY` で RM のメモリにもどす。CPU からは BAR1 (WC) の mmap で見える。
  `GET_DEV_INFO` の `mig_device` は、MIG でなければ 0 (ちがうと Vulkan は「この GPU は Wayland に出せない」と言う)
- モニタの出口 (head) が crtc で、primary、overlay (いつも primary の上)、cursor の plane を 1 つずつ持つ。拡大と回転はない。
  モードは NVKMS が EDID から決めたもの。番号は Linux の nvidia-drm ともちがう (Linux も作った順でかわる)
- 描き終わりを待つもの: Vulkan の timeline は semaphore surface (64 ビットの数がならぶ GPU のメモリ)。`SEMSURF_FENCE_CREATE` は
  「ある値になったら」を fence (sync_file か syncobj の点) に、`SEMSURF_FENCE_WAIT` は fence が終わったら値を進める。値の
  知らせは RM の割り込みから来る。plane の IN_FENCE は、GPU が映す前に見る印 (display semaphore) にして、CPU は待たない
- KAPI は眠るので、みな大きなロックを放して呼ぶ (kms.rs の `Kms` は眠れるロックが守る)。映し終わりの知らせと GEM の片づけは、
  列のスレッド (`nvidia-drm` と `nvidia-fence`) で
- モニタへ送った絵のたしかめ: `GET_CRTC_CRC32_V2` で、GPU が数えた CRC を 3 つ聞ける (test/nvidia-kms.c の show と watch)。
  同じ絵なら Linux でも aikernel でも同じ数なので、モニタを見なくても「Linux と同じ絵」と言える。**1 つめだけでは足りない**:
  1. plane を重ねた絵。モニタに真っ黒が出ていても、ここは正しいことがある (出口の倍率 `olutFpNormScale` を 0 で渡したとき)
  2. 走査: 出口の表とディザのあとの、モニタへ出ていく絵。8 ビットで割り切れない色 (半分すけたところ) があると、ディザの模様で
     フレームごとにかわる (4 つの模様のくり返しになるモニタも、毎回ちがうモニタもある)。くり返すものは、読むフレームを
     ずらして全部集めると同じになる
  3. 線の上の形。HDMI では音のデータでもかわる (Linux でも、音の装置を起こさなければ aikernel と同じ数)
- `NvKmsKapiHeadModeSetConfig` は、0 で埋めただけでは「そのまま」にならないものがある: `olutFpNormScale` (0 は真っ黒) と
  `colorFormat` (0 は RGB にきめること。おまかせは 3)
- まだないものを RM が呼ぶと、名前を 1 度だけログに出して
  しくじる (`ABSENT`)
- 起動の引数 `aios.nvidia=test` は、GPU なしで、4 つのスレッドでロックを、それから写し、列とタイマ、ファイルをたしかめ、RM と NVKMS を
  始めて終え、のこったメモリとスタックの深さを出す。QEMU の `-device edu` があれば、割り込みと DMA (切ったあとに来ないことも)、
  ファームウェアの画面があれば (uefi)、`hold` のあいだ画面のメモリが変わらないことも。
  `nvidia.NVreg_RmMsg=:` で RM のログがみな出る (NVreg_ の名前は Linux の nvidia.ko と同じ)
- たしかめ: AIOS_NVIDIA をつけて test/x86-boot.py と test/x86-vm.py (mmap とページを見せるところは test/nvidia-map.c が、
  `aios.nvidia=test` の置く `/dev/nvidia-test` と edu の BAR で)。GPU は、IOMMU のある機械で test/nvidia-gpu.sh (GPU を VM に渡して
  nvidia-smi と、画面なしの Vulkan (test/nvidia-draw と vulkaninfo) を動かし、Linux の答えと比べ、200 回動かしてカーネルに何も残らないかを
  見る。モニタがつないであれば、test/nvidia-kms.c の絵と、aiwm の窓で回る vkcube の絵も、CRC で Linux と比べる)。
  test/nvidia-shot.py は、いま出ている plane を重ねて PNG にする
- Unreal Engine のゲーム (Vulkan の SM6、1920x1080、CEF の画面つき) が aiwm の窓で動き、同じ箱を Linux で動かしたのと同じ
  17.3 fps (どちらも GPU が 98 %)
- NVIDIA の Vulkan は、画面を使わなくても EGL を始める。`libEGL.so.1` (libglvnd)、`libEGL_nvidia.so.0`、`libnvidia-eglcore` と
  `/usr/share/glvnd/egl_vendor.d/10_nvidia.json` がないと、Linux でも `vkCreateInstance` が ERROR_INCOMPATIBLE_DRIVER (-9) になる
- Vulkan の窓 (Wayland) には、`libwayland-client.so.0` と `libnvidia-allocator.so.1` もいる
- Linux では、起動のときの画面 (UEFI の GOP) が GPU の上にあれば、NVKMS がそれを映しなおす (`nv_get_screen_info`)。aikernel は
  まだ「ない」と答え、コンソールも映さないので、モニタは aiwm などが映すまで点かない。点いていないモニタには、眠って線を切る (見えなくなる) ものがある

### core と extra のつなぎかた

extra が要るときは、core に入り口 (フック、登録の表、FileOps のような操作の表) を作り、main.rs (か、その extra が起きる
とき) でつなぐ。Linux で持ち主のところにある値やつなぎは、aios でも持ち主に置く。

| もの | core にあるもの | extra とつなぐところ |
|---|---|---|
| しくじったわけ | why.rs (EINVAL を返すところはみな `why::inval()`)、入り口 done と fast_missing | whylog (/proc/ai/why)。main.rs の register_log |
| LSM | security.rs のフック (Linux の security.c) | main.rs が Linux の CONFIG_LSM の順 (landlock、AppArmor) でつなぐ。aios.off= で切ったものもつないだまま、切ったかは LSM がフックの中で見る。lsm_* のシステムコールは lsm_syscalls.rs |
| seccomp と audit | security.rs の別の入り口 (seccomp_permit_syscall、audit_syscall_entry、audit_getname など)。LSM ではない (Linux も) | register_seccomp、register_audit |
| LSM の持ちもの | Cred の label・label_ctx・sandbox、OpenFile の label・lsm_deny (中立の名前の欄) | 中はその LSM だけが知る |
| namespace | ns.rs (Linux と同じく core。pid、uid、ホスト名の読みかえと mount) | LSM は作るときだけ見る (security::namespace_init) |
| /proc/sys の値 | 持ち主が持つ (fs.suid_dumpable は exec.rs、kernel.sched_* は proc.rs、vm.min_free_kbytes は kalloc.rs、vm.max_map_count と vm.mmap_min_addr と vm.dirty_expire_centisecs と vm.dirty_writeback_centisecs は vm.rs、vm.overcommit_* は commit.rs、fs.protected_* は vfs.rs) | fs.inotify.* は inotify.rs。sysctl.rs は名前と置き場を結ぶ表だけ |
| UEFI | dtb の set_cmdline と kalloc の reserve (どちらも UEFI を知らない) | EFI スタブ (efi.rs) が覚えたコマンドラインとランタイムサービスの RAM を main.rs が渡す |
| vDSO、cpuvuln | Linux の arm64 と同じく core (vDSO は exec が写し、signal が戻る入口に使う。off はある) | |
| 調べもの | debug.rs の入り口 (trace_switch、span、should_failslab など: Linux の trace_*() と should_fail*())。止まっていれば TRACE_ON・PROF_ON・FAIL_ON を 1 回見るだけ。/proc/ai の JSON の文字列 (esc) も | register_trace・register_prof・register_fail。印は /proc/ai/ctl で立てる |
| 見せるだけのもの | 数えるのは core | 見せ方は procfs、aiproc、sysfs、lockstat |
| 割り込み | trap.rs は表を引くだけ (名前を知っているのはタイマ、IPI、uart) | 装置が起こすときに irq::request (Linux の request_irq) |
| tick ごとの仕事 | timer.rs は置いた順に呼ぶ | timer::every (CPU の時計の期限、来なかったディスクの割り込み、5 tick ごとの smoltcp の poll と TCP の再送) |
| メモリの回収 | vm.rs (reclaim、balance: Linux の vmscan.c) | スワップ (swap.rs) は vm::Swap の向こう (register_swap)、ext4 のブロックのキャッシュは vm::register_shrinker |
| ext4 のロック、/proc/bkl の数 | smp.rs (眠るときに手放すので大きなロックのとなり) | 中の分け方は extfs.rs。数えるのは装置やソケット |
| ファイルシステム | vfs::mount_nodev (知らない種類は ENODEV)、block::mount_root (ディスクのルートと boot の区画) | main.rs が vfs::register_filesystem (proc、sysfs、securityfs、efivarfs) |
| /dev のノード | fs::add_dev (Linux の devtmpfs。/dev ができる前なら覚えておく) | 装置を見つけたもの (block の区画、gpu・sound・input) |
| システムコール | syscall.rs の表 (Linux の COND_SYSCALL: 置いていなければ ENOSYS) | syscall::register (epoll、eventfd、timerfd、signalfd、inotify、socket、module など) |
| 開いたもの | ファイル、パイプ、端末、/dev/null、pidfd のほかは file::Kind::Ops (FileOps: Linux の file_operations)。取りだすのは Kind::ops | epoll、eventfd、timerfd、signalfd、inotify、装置、ソケットが FileOps を書く。/dev の番号は register_chrdev (画面 29、input 13、音 116) と register_blkdev |
| AF_UNIX の gc とロックなしの読み書き | file.rs の closed と release_deferred (Linux の fput から release) | register_release_deferred、register_fast_rw_sock (unix.rs) |
| ファイルの出来事 | vfs::notify (Linux の fsnotify) | inotify と fanotify (vfs::notify::register と register_fan) |
| 名前のないものを開く (quirk tty-root-fdlink) | /dev/stdin や /proc/self/fd/N | sysfile::register_fd_link (procfs.rs) |
| ロックなしの作る・消す・開く・stat | fastdir::FastFs の入り口 (Linux の RCU-walk が i_op を呼ぶところ) | extfs.rs (番号から、マウントしている ext4 を) |

LSM のフックの順と見るときも Linux と同じ: landlock が先、はじめの Err が勝つ。O_CREAT は作る前に security::path_mknod、
開くのは作ったあとに security::file_open (開けなくても作ったものは残る)。link と rename でディレクトリをまたぐのは、
MAKE_* や REMOVE_* がなければ EACCES、REFER がないか移したものの権利が先でふえる (Linux の no_more_access) なら EXDEV
(test/llorder.c)。大きなロックなしの道が seccomp と landlock の有無を見るのは Proc::cred_work (Linux の TIF_SECCOMP と同じ
atomic な印: TSYNC がほかのスレッドの cred を書くのと競らない)。

membarrier(2) (membarrier.rs) も大きなロックなしで答える: 頼んだ CPU が、相手に印 (命令の読みなおし、rseq のやりなおし) を書いてから番号を取り、同じページ表を載せているほかの CPU に割り込みを
送って、みながその番号までバリアを通るのを待つ。相手がどこにいても答えられるように、割り込みの入り口 (大きなロックを待つ前) と、
大きなロックを待って回っているところと、membarrier を待っているところの 3 か所で答える。眠っている CPU は飛ばす (起きるときに
バリアを通る)。test/membarrier.c は Linux の答えとくらべ、走っているスレッドに割り込みが届くことを時間で見る (何もせずに 0 を返す
membarrier でも、順番のテストはまず落ちないので)。

同じ頼みで、ほかの CPU をその 3 か所に止めておくこともできる (membarrier::stopped。Linux の stop_machine): 大きなロックなしの道が
門を通らずに読むもの (分けていない fd の表の cwd と、開いたファイルのパス) を書きかえるとき (vfs::renamed)。

### だれが守るか (kernel/src/cell.rs)

`static mut` には Rust のコンパイラが何も言わないので、大きなロック (BKL) を外した道 (syscall::fast、ロックなしの
フォールト、ロックなしの作る・消す) がうっかり触っても気づけない。そこで、だれが守るかを型に書く:

| 入れもの | 守り手 | 中を出すとき |
|---|---|---|
| `Bkl<T>` | 大きなロック | 呼んだ CPU が BKL を持っているかを見る。持っていなければ、呼んだ場所 (ファイル:行) を 1 度 kmsg に出し、`/proc/bkl` に `unlocked FILE:LINE 回数` で数える (機械は止めない) |
| `Once<T>` | 1 度だけ入れる | 入ったあとは、どの CPU もロックなしで読む (ルートの ext4 など) |
| `Early<T>` | 起動のとき (ほかの CPU を起こす前) だけ書く | 読むのはロックなし (DTB の写し、UART・割り込みの番地、RAM の上限、ディスクの区画、vDSO のページ)。ほかの CPU が動いてから書けば、呼んだ場所を知らせる |
| `PerCpu<T>` | CPU ごとに 1 つ | 自分の CPU の分だけを、割り込みを止めて (ヒープの置き場、まとめて作った乱数、いまのスレッド、スケジューラの文脈)。割り込みが止まっているかは触るたびには見ない (QEMU では DAIF を読むのが重い)。かわりに `test/kernel-json.py` が、割り込みを開けるのはスケジューラが眠るところと SpinLock の戻しだけであることを見る |
| `Raw<T>` | 番地を渡した先のきまり | Rust からは参照を作らず、番地だけ (ヒープの区画、カーネルのスタックとその写しの表、あふれ用のスタック、プロセスの表) |
| `SpinLock<T>` | 自分のロック | kmsg の輪、パスの覚えの版の表、ヒープの「どこで取ったか」の表 |

いまは Bkl 140、Once 8、Early 49、PerCpu 5、Raw 7 で、のこりは atomic。`static mut` は 1 つだけ (boot.rs のアセンブリが
持つページ表 `boot_l1_hi`。extern の中なので型を変えられない)。`test/vm-check.sh` の `bkl-unlocked` と CI の VM test は
`/proc/bkl` に unlocked があれば落ちる。`echo "bkl selftest" > /proc/ai/ctl` は BKL をいったん放して `Bkl` を触り、見はりが
気づくかを確かめる (`bkl: selftest ok`)。Linux は、どのデータをどのロックが守るかをコメントに書き、lockdep は実行時に
ロックの順を見るだけ。aios は型に書くので、守り手のない道は、動かせば分かる。

## カーネルの砂場 (aios.off= と aish の box)

`off` のあるもの (extra と quirk と、core の ns と vdso) は、起動の引数 `aios.off=NAME,NAME` で切って、それがないカーネルの
ように起こせる (kernel/src/parts.rs。システムコールはそれを入れずに作った Linux と同じ ENOSYS、装置は起こさない、quirk は
手当てをしない。切るとどうなるかはそれぞれの `off`)。起動のときに `parts: off NAME ...` と出る。いま切れるものは 18。

- aish の `box` (aish-vm): 切って VM (`-snapshot`) を起こし、CI と同じテスト (vm-check と vm-ctests) を動かして、何も切らない
  ときにはない FAIL を出す (`each` で 1 つずつ全部: どのテストがどれを要るか、quirk がまだ要るか)。手では `vm` の start に `off`
- 動かしたまま: 使うたびに見るもの (epoll、inotify、landlock、module、ns、seccomp、swap、timerfd、vdso と quirk) は
  `/proc/ai/ctl` に `part NAME off` / `part NAME on` (aish の `part`。いまの様子は `/proc/ai/parts`)。起動のときに起こす装置
  (net、virtio_rng、bcm2835_rng) と aiproc 自身はできない

## ヒープが足りないとき (足す、捨てる、ENOMEM、予備と oom)

カーネルのヒープ (kernel/src/heap.rs。空きの管理は TLSF) は、起動のときに bss の 32 MiB と RAM の 1/32 (2 GiB で
64 MiB)。取れないときは順に:

1. **足す**: まだだれも使っていない続いたページを区画として足す (8 MiB ずつ、RAM の 1/4 まで)
2. **捨てる**: だれも写していないページキャッシュを捨て、まとまった空きでもう一度足しにいく
3. **耐えるところ** (`heap::fallible` の区間: read / write / splice の入れ物、exec の引数) には null を返し、ユーザーには ENOMEM
4. **耐えないところ** (`Vec::push` など) には **予備** (2 MiB) から渡し、次のシステムコールの入り口で kernel/src/oom.rs が、
   ヒープをいちばん多く取ったまま持っているプロセス (init のほか) を SIGKILL で終わらせる (alloc の中では、表を変えている途中かも
   しれないので殺せない)。終わるまで、ほかのものは入り口で 10 ms ずつ待つ。空きが戻れば `heap: back to normal`。予備もなければ panic
   (使っている量と割れぐあいを出す)

だれが持っているかは **札** で分かる: ブロックのヘッダの 2 語目 (前は空いていた) に、取ったときに走っていたものの箱 (memcg の番号)、uid、
プロセスの番号を書いておく (`heap::run_as`)。箱の中のものだけ、取るときと返すときに箱へ数える (memory.max。下の「memory」)。ほかは書く
だけで、足りなくなったときにヒープを 2 度歩いてさがす (`heap::hoard`。100 万ブロックで 10 ms ほど)。ソケットのメッセージやメモリの領域のように、カーネルの中にだけたまるものは rss に出ないので、rss で選ぶと、
ためたものより先に、ふつうに使っているものが殺された。そのプロセスがもういないか、同じ uid のみなで少しずつためていれば、その (箱, uid) の
組でいちばん大きいものを。inotify のできごとは、起こした人でなく、読まずにいる人の札で取る (`heap::as_tag`)。割り込みの中とカーネルの
スレッド、みなで使う覚え (パスの覚え、ext4 の表: `heap::common`。大きさの上限はそれぞれが持つ) は札なし。走っているあいだに箱へ
移されたり uid を変えたりしたら、その CPU の札もその場で変える (`heap::renamed`)。

予備 (2 MiB) に入らない大きなかたまりは、しくじれる形でだけ取る (`heap::room_in`、`heap::may`): ソケットの列は ENOBUFS、fork で写す領域と
fd の表は ENOMEM、レコードロックは ENOLCK。

取れなくなる前にも足す (`heap::crowded`): ヒープの 3/4 をこえて使っていたら、ページキャッシュの表とパスの覚えは入れるのを
やめるが、RAM の 1/8 より多く空いていれば、その前に大きさの 1/8 ずつ足す (上限は同じ)。前はいまの大きさとだけくらべたので、
tmpfs に大きな木があると、RAM が空いていてもページキャッシュを捨てつづけた (vm-check の ai-heap-crowded)。

特権のない人が長く持てるものには、数か量の上限がある: 開いたもの (fs.file-max: RAM の 10 KiB に 1 つ。こえると ENFILE。CAP_SYS_ADMIN は
こえてよい。file::room。数は CPU ごとに数えて 32 こずつ合計へ: `fs.file-nr`)、長いパス (home::may_hold)、マウント (vfs::room)、パスの覚え
(数とバイトの両方。ヒープの 1/16: vfs::paths_full)。1 人ごと (ns::Count。namespace の数と同じ表) には、inotify とその見張り
(fs.inotify.max_user_instances と max_user_watches)、epoll の登録 (fs.epoll.max_user_watches)、パイプのページ (fs.pipe-user-pages-soft
をこえると新しいパイプは 2 ページ、-hard で ENFILE: aios がえらんだちがい pipe-hard)、プロセスごとに POSIX のタイマー (RLIMIT_SIGPENDING)。
どれも、こえた呼び出しがエラーになるだけで、oom も予備も使わない。test/filemax.c、test/deeppath.c、test/mountmax.c、test/kmem.c。

プロセスが終わってものこるもの (tmpfs の名前、SysV のメッセージとセマフォ) は、ヒープの上限の 3/4 まで (`heap::keep`。こえると tmpfs は
ENOSPC、SysV は ENOMEM)。のこりの 1/4 は、持ち主を終わらせれば返るものだけになるので、足りなくなっても殺せば空く。

OOM で殺したものがページを返しおわるまで (vm::RELEASING が 0 でないあいだ) は、次を選ばない (Linux の oom_evaluate_task の
MMF_OOM_SKIP と同じ。test/oomfault は Linux と同じ ok)。

- 様子: `/proc/ai/mem` の `heap` (`grown`、`reclaims`、`reserve_used`、`emergencies`、`oom_kills`、箱が自分の上限をこえた `memcg_oom_kills`) と `tmpfs` の `inodes`。いちばん多く持っているプロセスは、`ctl` に `heap most` (答えは kmsg。ヒープをみな歩くので、大きなプログラムがいると 100 ms ほど、だれもヒープから取れない。だから `/proc/ai/heap` を読んだだけではしない)
- 続いた空きがないとき: RAM が空いていても、長く動かすとこま切れになり、数 MB の並びが取れない。128 KiB より大きなもののために、起動のときに
  RAM の 1/512 (64 MiB まで) を取りおき (`ASIDE`)、ふつうの道でも遅い道でも取れなければ、そこから渡す (だれも終わらせない。kmsg に
  `heap: no run of pages for N bytes`、`/proc/ai/heap` の `aside`)。ページキャッシュを捨てる道は、捨てるものの一覧を大きくしない
  (`shrink_cache_look` は 64 枚ずつ): 前は 1 度に数 MB の一覧を作り、メモリを空けるところで panic した。test/crumbs.c
- わざと起こす: `fail ... heap` と `fail ... oom` (vm-check の ai-heap-enomem と ai-oom)、`ctl` の `heap hog N` (N MiB を
  取って持つ。`heap hog 0` で返す: ai-heap-grow)

小さいもの (ヘッダこみ 512 バイトまで) と、ちょうど 1、2、4 KiB のもの (読み書きの入れ物。大きさごとに 4 こまで) は、CPU ごとの置き場 (heap.rs の PCPU: Linux の slab の CPU ごとの freelist) から
取って返す。CPU ごと・16 バイトきざみの大きさごとに 16 こまで持ち、ヒープのロックも TLSF も通らない (lockbench の heap
alloc+free は 144 ns。TLSF を通ると 310 ns)。カーネルの中は IRQ を止めて走り、alloc の中でほかへ切りかわらないので、
ロックなしで触れる。置き場にあるものは `/proc/ai/heap` の `cached`。heap trace と `fail` のあいだは置き場を通らない。

足すのに要る続いたページは、物理ページのアロケータ (kernel/src/kalloc.rs) の buddy (Linux の mm/page_alloc.c) から:

- 空きは 2^k ページ (4 KiB から 4 MiB) のかたまりで持ち、返ってきたら、となりの同じ大きさのかたまりとまとめなおす。1 枚
  ずつ返ったものは少し (1 MiB) 置いておく (Linux の per-cpu のリスト)
- かたまりの印は空いているページの中ではなく、RAM のおしまいの表 (ページあたり 8 バイト。Linux の mem_map) に書くので、
  起動のときに空いているページに触らない (VM のホストは触ったところにだけメモリを用意する)。起動のときのヒープの区画は、
  buddy を作る前にカーネルのすぐうしろから切り出す (Linux の memblock)
- `ctl` の `page cycle` は空きをみな取ってから返し、`page check` は空きの決まり (境目にそろう、重ならない、まとめ残しが
  ない、数があう、参照の数が 0) を確かめる (vm-check の ai-page-buddy)。大きさごとの数は `/proc/buddyinfo` と
  `/proc/ai/mem` の `ram.blocks` (aish の `mem`)

## カーネルのスタック (ガードのページ)

スレッドごとのカーネルのスタック (16 KiB) は、そのまま (通常のメモリの写しの中) では使わず、TTBR1 の L1 の 1 つ
(memlayout.rs の KSTACK_L1。装置の置き場の後ろに 1 つあけて) に 32 KiB ごとに写し、あいだの 16 KiB は写さない
(ガード: Linux の CONFIG_VMAP_STACK)。前は 16 KiB ずつすきまなしに並んでいて、あふれると、ひとつ前の
スロットのスタックの上の TrapFrame をだまってこわした (cgroup1.rs の Cg が大きくなったとき、ほかのプロセスの sudo の
戻り値がこわれて見つかった)。

- 表 (proc.rs の NPROC: 32768) の i 番のスレッドのスタックの番地は決まっていて、そこに続いた 4 ページを、はじめて使うときに
  写す (kstack.rs)。終わったスレッドのものは写したまま次に渡し、余りが 320 こになったら 256 こまで外して返す。Proc (6 KiB ほど) も
  はじめて使うときにヒープから取るが、こちらは返さない (空いたスロットを、番号から引いて見てよいように)。前はどちらも bss に 512 こ分
  (11 MiB) 置いていて、UEFI の起動で置ける大きさ (BSS まで 64 MiB) のため、数を増やせなかった
- 外した番地は、どの CPU の TLB からも前の写しが消えてから、また使う。aarch64 は tlbi で待つ。x86_64 は、ほかの CPU に「ユーザーへ
  戻る前に消す」ように頼んでおき (smpboot.rs の flush_kstacks。スタックの写しには G をつけない)、みなが済ませるまで、その番地を
  使わない
- 写しは 4 KiB のページで、実行しない (PXN と UXN)。KPTI のときは nG。v2p は写しの番地を、写したページの物理アドレスに
  もどす (DMA の入れものがスタックにあっても。だから続いた 4 ページ)
- スタックは 32 KiB にそろうので、中の sp は 14 ビットめが 0、下へあふれてガードに入ると 1。EL1 から入るベクタ
  (trap.rs の VENTRY_EL1) は、TrapFrame を置く前に、レジスタをこわさずに 14 ビットめを見る (Linux の kernel_ventry と
  同じ足し引き)。1 なら sp が写しの L1 の中かを見る (起動とスケジューラの CPU ごとのスタックはそこになく、あふれでは
  ない)。あふれなら CPU ごとのあふれ用のスタック (16 KiB) に移り、Linux の handle_bad_stack と同じく
  `Insufficient stack space to handle exception!`、ESR、FAR、スタックのはんい、CPU と PID と名前、pc / lr / sp を出して
  `kernel stack overflow` で panic する (バックトレースは写しの中のフレームもたどる)。あふれたスタックはもう使えず、
  大きなロックも持ったままなので、そのプロセスだけを止めることはしない (Linux も panic)
- わざと起こす: `/proc/ai/ctl` に `stack exhaust` (root だけ。Linux の lkdtm の EXHAUST_STACK: 1 KiB のフレームで 64 段)。
  VM が止まるので CI には入れず、手で `kpti=1` のときとそうでないときに確かめた (`Task stack` に、あふれたスタック)
- 起動 (64 KiB) とスケジューラ (smp.rs、16 KiB) の CPU ごとのスタックにはまだガードがない
- 1 つで 4 KiB をこえる関数は test/framesize.py (CI) が見つける (Linux の CONFIG_FRAME_WARN のかわり)。大きな配列を持つ
  構造体を値で渡すと、写しが関数ごとにのる: 配列は Box か Vec に (入力の装置の input::Bits)

## cgroup v2

Linux の kernel/cgroup/ の cgroup v2 と、controller の pids、cpu、memory、io (io.stat、io.max、io.weight、io.latency、io.cost、
io.prio.class)。systemd、runc / crun、aibox が
使う。cgroup.rs (extra) が木とファイルシステムを持ち、core はプロセスのいる番号だけ (Proc の cgroup: ディレクトリの ino と
同じで Linux の cgroup_id。pidfd の CGROUPID もこれ)。memory の数は memcg.rs (extra)。手本の test/linux.config には
CGROUPS、PSI、CGROUP_PIDS、CGROUP_SCHED、FAIR_GROUP_SCHED、CFS_BANDWIDTH、MEMCG、BLK_DEV_THROTTLING、BLK_CGROUP_IOCOST、
BLK_CGROUP_IOLATENCY、BLK_CGROUP_IOPRIO を足した (ふつうの配布の Linux も入れる)。
v1 (mount -t cgroup) は名前つきの木と、v2 で使っていない cpu、blkio、pids を移した木 (cgroup1.rs: 下の「v1 の木」)。io の重みや
latency の効き目は、まだ書いた値を持つだけ (下の「memory と io」)。

### 木とファイル

- 木: 根は 1。fork とスレッドは親のところ、clone3 の CLONE_INTO_CGROUP ならそこ。cgroup.procs に pid を書いて移す。移すには
  もとと行き先の共通の祖先の cgroup.procs に書けること (Linux の cgroup_procs_write_permission。chown して任せたところの
  中では、ふつうの人も動かせる)
- mount -t cgroup2 は分けあう 1 つ。ファイルは Linux の cgroup_base_files と同じ名前と許し。mkdir と rmdir で作る・消す
  (cgroup.max.depth と cgroup.max.descendants)。オプションは nsdelegate、pids_localevents、memory_localevents、
  memory_recursiveprot、memory_hugetlb_accounting
- 中身: cgroup.stat、cgroup.events (populated と frozen)、cgroup.type、cpu.stat (いるプロセスと、そこで片づけたものの
  走った時間: proc.rs の CG_DEAD)、cgroup.kill (1 で中と子孫のプロセスみなに SIGKILL)
- cgroup.freeze: 1 で中と子孫のスレッドを凍らせる (proc.rs の set_freezing と、シグナルの道の freeze_while_frozen: Linux の
  do_freezer_trap)。ふつうのシグナルは、とけるまで受けとらない。SIGKILL と、ハンドラのない既定で終わるシグナルは凍って
  いても終わらせる。凍った cgroup で生まれた子と、そこへ移ったものも凍る。止まったもの (SIGSTOP)、ptrace で止まったもの、
  vfork の子を待つ親 (SIGKILL でだけ起きる眠り: ps の D) も凍ったと数える (Linux の cgroup_enter_frozen)。止まったまま
  SIGCONT が来ても、つづけずに凍る。cgroup が frozen になるのは、凍らせていて、子孫の cgroup がみな凍り、中のスレッドが
  みな凍ったとき (Linux 7.4-rc7 の cgroup_frozen_state: 中が空の子を凍らせても、親は凍らせるまで frozen 0)
- 見えかた: /proc/PID/cgroup ("0::パス"。cgroup2 をはじめてかぶせるまでは空)、/proc/cgroups (v1 にもあるものだけ: cpu、
  blkio、pids)、/proc/filesystems、/sys/fs/cgroup、/sys/kernel/cgroup/delegate と features
- cgroup の namespace (ns.rs の CLONE_NEWCGROUP): 根は作ったときにいた cgroup。nsdelegate なら、namespace の根の任せて
  よいもの (procs、threads、subtree_control) のほかは中から書けない、外の cgroup へは移せない

### controller と threaded

根の cgroup.controllers は "cpu io memory pids"。親の cgroup.subtree_control に "+NAME" / "-NAME" を書くと子に controller の
ファイルができる・消える (Linux の cgroup_subtree_control_write の順にエラーを見る。消えたファイルの fd は ENODEV)。

threaded の controller (aios では cpu と pids) のために、スレッドを subtree の中にばらばらに置ける (Linux の
cgroup_enable_threaded ほか)。cgroup.type は domain、threaded、domain threaded (thread root)、domain invalid の 4 つ
(cgroup の dom: Linux の dom_cgrp)。cgroup.type に "threaded" を書いて threaded にする (domain には戻せない)。cgroup.threads
で移せるのは同じ domain の中だけ。domain の cgroup.procs は threaded の子孫にいるプロセスも見せ、threaded の cgroup.procs は
読めない。domain の controller (memory、io) は、threaded の cgroup では使えず、タスクのいる cgroup で + すると EBUSY (no
internal process)。

### pids

Linux の kernel/cgroup/pids.c。fork bomb を止める (systemd の TasksMax など)。

- pids.max、pids.current、pids.peak、pids.events、pids.events.local。pids.current はその cgroup と子孫のタスク (スレッドも 1 つ。
  Linux の pids_release までのもの: proc.rs の pids_counted)。とっておかず、読むたびに数える
- fork とスレッドを作るとき (proc.rs の clone が cgroup.rs の can_fork を呼ぶ: register_fork_hook)、子の入る cgroup から根の
  手前までに pids.max をこえるところがあれば EAGAIN (Linux の pids_try_charge)。はじめてしくじった入れもので kmsg へ
  "cgroup: fork rejected by pids controller in /パス"。移すときは上限を見ない (peak は Linux の pids_can_attach のとおり)
- pids_localevents でかぶせると、pids.events と pids.events.local はどちらも、その入れもので fork にしくじった数

### cpu

Linux の kernel/sched/core.c の cpu_files と fair.c の CFS_BANDWIDTH (systemd の CPUWeight / CPUQuota、runc の --cpus)。

- cpu.weight (1〜10000。中では Linux の shares)、cpu.weight.nice、cpu.idle (1 で重み 3)、cpu.max ("quota period" µs)、
  cpu.max.burst。cpu.stat に nr_periods、nr_throttled、throttled_usec、nr_bursts、burst_usec、cpu.stat.local に throttled_usec
- 入れものごとに sched.rs の組を作り、重みはその組のもの (doc/syscall.md の「だれをつぎに走らせるか」)。どこかに cpu.max が
  あるときだけ、走った ns を cgroup.rs の cpu_spend が入れものと祖先につける (register_cpu_hooks)。止めるのは組ごと
- 上限は Linux と同じく 5 ms ずつ借り、借りられなければ止める。期間の終わり (cpu0 の tick) に quota を足して、止めていたものを
  起こす。ちがい: Linux は CPU ごとの cfs_rq で借りる。aios は 1 つにまとめ、切りかえと 10 ms の tick で借りる。上限 20% で
  使った時間は Linux 19%、aios 20%。cpu.weight 300 と 100 の比は Linux 2.9 倍、aios 3.05 倍

### memory と io

Linux の mm/memcontrol.c と mm/page_counter.c (systemd の MemoryMax / MemoryHigh、runc の --memory)。io は block/blk-cgroup.c の
io.stat と block/blk-throttle.c の io.max (systemd の IOReadBandwidthMax / IOWriteIOPSMax、runc の --device-read-bps)、
blk-iocost.c の io.weight と io.cost.qos と io.cost.model (systemd の IOWeight、runc の --blkio-weight)、blk-iolatency.c の
io.latency (systemd の IODeviceLatencyTargetSec)、blk-ioprio.c の io.prio.class。

- ファイル: memory.current、peak、min、low、high、max、events、events.local、stat、oom.group、reclaim と memory.swap.current、
  high、max、peak、events。根には memory.stat、memory.reclaim、io.stat、io.cost.qos、io.cost.model、io.prio.class。書きかたは
  Linux の page_counter_memparse
- 数える (memcg.rs): ページ (kalloc の番号) ごとに持ち主の入れものと種類を持ち (Linux の folio の memcg_data)、kalloc::free が
  外す。数えるのは無名のページ、ユーザーのページ表、tmpfs、ext4 のキャッシュのページ (ディスクから読んだか、書くために作った
  タスクの入れものに: Linux の filemap_add_folio。プロセスが終わっても残る)、カーネルのスタック (16 KiB: 新しいタスクが入る
  入れものでなく、作ったタスクの入れものに。終わると外す: Linux の memcg_charge_kernel_stack)、パイプの中身のページ、カーネルの
  ヒープ (memory.stat の slab。Linux の kmem: ソケットとそのメッセージ、inotify と epoll の登録、メモリの領域、fd の表、tmpfs の
  名前など)。ヒープは箱の札のブロックのバイトを足し引きし、4 KiB をまたぐごとに 1 ページ (Linux の obj_cgroup)。取っている途中では
  やめられないので上限を見ずに足し、high か max をこえたら、ユーザーへ戻る前に回収し、だめなら箱の中で OOM。1/8 より多くがヒープなら、
  それをためているものを選ぶ。64 KiB より大きいひとかたまりと、終わってものこるもの (tmpfs の名前、SysV のメッセージ) は、先に見て
  エラーに (`memcg::full`)。箱を消してものこったブロック (番号の表は 1024 こまで) は、まとめて親のものにする (`heap::adopt`)。
  test/kmembox.c。
  charge は 1 ページずつ (aios がえらんだちがい (memcg-exact-charge): Linux は CPU ごとに 64 ページまとめて先にとっておく)。
  移っても charge はもとのまま (Linux の v2 と同じ)
- 回収 (vm.rs の reclaim_memcg: Linux の try_to_free_mem_cgroup_pages のファイルのページ): その入れものと子孫が charge した、
  だれも写していないページをページキャッシュの表と ext4 のキャッシュ (memcg の shrinker) から捨て (入れものごとの列
  (pagelist.rs。Linux の lruvec) を古いものからすこしだけ見る: 機械ぜんぶのキャッシュはめぐらない)、
  足りなければ入れものの中のプロセスの表から、しばらく触れていないファイルのページの写しを外し、もうだれも写していなければ、
  そのページをその場で捨てる (vm.rs の drop_unmapped_pages。穴の 0 のページも。フォルトの中なら、自分の表からも: test/boxmap.c)。
  外すのも、その入れものにつけたページだけ (よその入れものにつけた、自分のプログラムのページは残す: test/sharedfd.c)。
  空かなければ、列をだんだん深く、おわりはみな見る。まだディスクにないページは書き出してから。
  スワップがあって memory.swap.max に空きがあれば、入れものの中のプロセスの無名のページもスワップへ出す。くりかえすあいまに、
  大きなロックをゆずる (proc::give_way。Linux の cond_resched): 上限に当たりつづける入れものが、ほかを止めない (test/memcgpeer.c)
- スワップ (Linux の __mem_cgroup_try_charge_swap): 無名のページをスワップへ出すとき、そのページの持ち主の入れもの (と祖先) の
  memory.swap.current に 1 スロットを足す。memory.swap.max をこえるなら出さずに、swap.events の max と fail を数える (空きが
  ないまま回収しようとしたときも)。スロットが空く (読みもどして写しがなくなる、プロセスが終わる) と外す。memory.stat の
  pswpin と pswpout も数える。memory.swap.peak は reset を書いた口ごと
- memory.max: こえる charge は、まず回収して (16 回やりなおす)、それでもだめなら中のプロセスを OOM で殺す (Linux の
  mem_cgroup_out_of_memory: badness のいちばん大きいもの)。memory.oom.group なら、いちばん上の oom.group の中のみな。
  ext4 のページは ext4 の中では回収できないので上限を見ずに charge し、ユーザーへ戻る前に同じように回収する。長い呼び出しは、
  とちゅうのゆずるところ (proc::give_way) でも払い、大きな read と write は、はじめる前に空けてから、入れものの 1/16 ずつ
  (memcg::free_room): 1 回で 64 MiB を扱っても、上限をこえて持たない (test/memcgcall.c)。memory.max を下げたときも、回収して
  から殺す
- memory.high: こえたら、ユーザーへ戻る前に回収し (Linux の reclaim_high)、それでもこえていれば calculate_high_delay のとおり
  (こえた割合の 2 乗、2 秒まで) 待たせる。memory.high を下げたときも回収する
- memory.reclaim: のこりの 1/4 ずつ回収し、空かないことが 16 回をこえたら EAGAIN (Linux の user_proactive_reclaim。根は
  ページキャッシュを捨てる。swappiness=0 ならファイルのページだけ)。memory.stat は Linux と同じ 54 の言葉で、pgscan と pgsteal は direct と proactive を数える。
  数えないものは 0
- io.stat (blkcg.rs): 読み書きしたタスクの入れもの (Proc の iocg) と祖先に、ディスクごとの rbytes、wbytes、
  rios、wios を足す (block.rs の charge: バイトは bio ごと、回数は分けたあとの要求ごと)。読み書きしたか io.max を書いたディスクだけ行を出す
  (Linux の blkg)。+memory もある入れもののタスクがファイルに書いたものは、書き出すときでなく、きれいなブロックを汚したときに、
  書いた人の入れものに (blkcg::dirtied。Linux の cgroup writeback と同じく、書き出すのがだれでも)。write、書きなおし、
  MAP_SHARED の写し (はじめて書くフォルト) のどれも 1 度だけで、書き出し (blkcg::paid) では数えない。+memory がなければ
  書き出した人のもので、書き出しのスレッドのものは根に (Linux も同じ)。test/iowb.c。aios は O_DIRECT もページキャッシュを通る。
  loop の上のファイルシステムのものは、もとのファイルのあるディスクに 1 度だけ (Linux の loop も、書かせた人の cgroup で、もとのファイルに
  書く。/sys/block/loopN はまだないので、loop の行はない)。ディスクを外せば、その行も上限も消える
- io.max: "MAJ:MIN rbps= wbps= riops= wiops=" (Linux の tg_set_limit の書きかたとエラー: 0 は ERANGE、ない・分けた
  ディスクは ENODEV)。ディスクごとで、データのディスクにも (test/datadisk.py の limit)。読み書きするたびに上限ごとの「次に出せる時刻」を進め (使わなかったぶんは 100 ms まで: Linux の
  DFL_THROTL_SLICE)、いちばん遅いものまで、ユーザーへ戻るときにタスクを眠らせる (SIGKILL だけで起きる)。親の上限は
  子孫にもかかる。write の前にも、入れものがもう 100 ms より多く先まで使っていれば待つ (blkcg::pace: 1 度の大きな write が
  たくさん汚さない)。待つのは何も持っていないところなので、ほかの人は待たない。ちがい: Linux は bio をためておいて出す
  (同期の読み書きなら、どちらもそのぶんシステムコールが長い)。ふつうの write は、Linux では書き出しが遅くなり、汚れたものが
  たまってから書く人が待つ。aios では書く人がすぐ待つので、上限のある箱の書きのこしがたまらない (書き出す前に消したファイルも
  数に入る)
- io.weight (子だけ): "default N" (はじめは 100)。":" のないものは既定 (sscanf "default %u" か "%u": 1..10000)、
  "MAJ:MIN N" はディスクの重み ("MAJ:MIN default" で消す)。ディスクのものは、そのディスクの iocost ができる (io.cost.qos か
  io.cost.model に書く) までは EOPNOTSUPP (Linux の blkg_conf_prep)。io.latency (子だけ): "MAJ:MIN target=µs" (max と 0 で
  消す。Linux の iolatency_set_limit の " " で切った key=val)。ディスクが合えば、値がまちがっていても io.stat に行ができる
- io.cost.qos と io.cost.model (根だけ): はじめは空で、ディスクを書くと iocost ができる (のこりがまちがっていても)。既定は
  Linux の autop: virtio-blk は回るディスク (Linux の virtio-blk は rotational: /sys/block/vda/queue/rotational も 1) の
  AUTOP_HDD、SD は AUTOP_SSD_DFL。qos は enable、ctrl、rpct、rlat、wpct、wlat、min、max (cgroup_parse_float の小数 2
  けた、min と max は 1..10000 に寄せる、min > max は EINVAL)、model は ctrl、model=linear と 7 つの係数 (lib/parser.c の
  match_token: base 0 の数)。値を書けば ctrl=user、ctrl=auto で autop にもどす (書いた順に)。enable=1 のあいだ io.stat に
  cost.vrate (根) と cost.usage (blkcg.rs が読み書きのたびに係数から重さを足す: Linux の calc_vtime_cost。根は子孫の和)
- io.prio.class (根にも、v1 の blkio.prio.class にも): no-change、promote-to-rt、restrict-to-be、idle、none-to-rt
  (sysfs_match_string: 終わりの改行 1 つはよい)
- まだ: iocost と io.latency を、root のあるディスクのほかにも (書けば EOPNOTSUPP)、重みで分けること、io.latency の待たせ、vrate を動かすこと (cost.vrate はいつも 100.00)、io.prio.class で読み書きの
  優先度を変えること。書いた値を持って見せるだけ

### ファイルの知らせ (cgroup.events)

systemd は cgroup.events を inotify (IN_MODIFY) か poll の POLLPRI で見張り、中が空になったことや凍ったことを知る。Linux の
cgroup のファイルは kernfs なので、そのしくみ (kernfs_notify と kernfs_generic_poll) に合わせた: ファイルごとの知らせの数と、
開いた口が位置 0 から読んだときの数がちがえば、poll は POLLPRI と POLLERR も (開いたばかりの口は読むまで PRI)。知らせるのは
populated か frozen が変わった cgroup とその祖先 (proc.rs の fork、exit、freeze_while_frozen が cgroup.rs の changed を呼ぶ:
register_cgroup_changed)、pids.events。inotify はそのファイルと cgroup のディレクトリへ IN_MODIFY (Linux は 20 ms に 1 度に
まとめることがあるが、aios はそのたびに)。ちがい: sysfs のファイルは開いたばかりでも PRI にならない。

### 待ちの目もり (PSI: /proc/pressure と cgroup の *.pressure)

Linux の kernel/sched/psi.c と同じもの (kernel/src/psi.rs)。「遅い、固まる」ときに、CPU とディスクとメモリの、どれを待っているのかを
見る:

```
cat /proc/pressure/io
some avg10=62.40 avg60=20.11 avg300=4.70 total=14220133   だれかが待たされていた時間の割合 (%) と、ぜんぶの µs
full avg10=58.02 avg60=18.90 avg300=4.41 total=13011902   だれも進めなかった分
```

- 数えるもの: 走れるのに CPU が空かないもの (cpu)、ディスクの読み書きと、その順番と、書きすぎて待たされるもの (io: proc.rs の
  as_io の中の眠り)、メモリの回収・スワップの読み書き・memory.high と memory.max で待つもの (memory: proc.rs の memstall)。
  ようすが変わるたびに (settle)、機械ぜんたいと、いる cgroup と、その祖先に足す
- 式は Linux の説明のとおり: threads = min(仕事のあるもの, CPU の数)、some = min(待つもの / threads, 1)、
  full = (threads - 進んでいるもの) / threads。Linux は CPU ごとに数えて、あとから均してこれに近づける。aios は順番の列が 1 つで、
  状態が変わるのは大きなロックの中だけなので、はじめから式のとおり
- しらせ: ファイルを開いて `some 150000 1000000` (1 秒の窓で 150 ms) と書き、poll の POLLPRI で待つ (earlyoom や systemd-oomd の
  ようなものが使う)。窓ごとに 1 度まで。CAP_SYS_RESOURCE のない人は、窓は 2 秒の倍数だけ。閉じると終わる
- cgroup.pressure に 0 を書くと、その cgroup の io.pressure などが消え、数えるのをやめる
- 捨てたばかりのファイルのページを、くり返し読みなおしている (使っているものが入りきらない) とき、それを待つのは memory にも数える
  (下の「捨てたページの影」)
- 割り込みの irq.pressure はない (IRQ_TIME_ACCOUNTING のない Linux と同じ)

test/psi.c は、CONFIG_PSI を入れた Linux 7.4 と、みな同じ行。

### 捨てたページの影 (workingset)

Linux の mm/workingset.c と同じもの (kernel/src/workingset.rs)。メモリが足りなくて ext4 のブロックを捨てるとき、その番号と、それまでに
捨てた数を、小さな表に書いておく。また読むとき:

- あいだに捨てた数が、RAM (いる入れものの上限のほうが小さければ、それ) に入る枚数より少なければ「さっき捨てたもの」。もうすこし
  メモリがあれば、捨てずにすんだ
- さっき捨てて読みなおしたものを、また捨てて、また読みなおすなら、使っているものが入りきっていない: そのときディスクを待つのは
  メモリのせいなので、memory の待ちに数える
- 数は /proc/vmstat と memory.stat の workingset_refault_file (読みなおした)、activate (さっきのもの)、restore (2 度目からのもの)。
  cachestat の nr_evicted と nr_recently_evicted も。言われて捨てたもの (drop_caches、POSIX_FADV_DONTNEED) は影をのこさない
- 表は 8 バイトを RAM の 4 ページに 1 つ (64 KiB から 8 MiB)。ぶつかれば新しいほうがのこる。Linux はページキャッシュの木の中に書く
- えらんだちがい (workingset-room): Linux (active / inactive の列) は active のページの数とくらべる。くり返し頭から読むだけのファイルは
  active にならないので、RAM にすこし入りきらないときも「さっき」にならない。aios は入る枚数とくらべる (lru_gen の、世代で見るのに近い)

test/workingset.c (Linux 7.4 と同じ行)。

### v1 の木

Linux の kernel/cgroup/cgroup-v1.c の v1 の階層: controller のない名前つきの木 (`mount -t cgroup -o none,name=NAME`。
systemd の name=systemd や古いコンテナの道具が、プロセスの組の印に使う) と、controller の木 (`-o pids`、`-o cpu`、
`-o memory`: 古い docker や cgroupfs の道具。`-o blkio` と、v1 にだけある `-o cpu,cpuacct` も)。cgroup1.rs (extra) が木を持ち、core はプロセスのいる番号だけ (Proc の cg1: 根でない木ごとの
cgroup。fork とスレッドで受けつぐ)。

- マウント: none,name=NAME で新しい木、name=NAME だけはある木 (なければ EINVAL)。名前は [A-Za-z0-9._-] で 63 字まで。
  オプションのまちがいは Linux の cgroup1_parse_param と check_cgroupfs_options の順に EINVAL (none と controller を
  いっしょには EINVAL)。同じ controller の組 (と名前) ならある木、名前が同じで組がちがえば EBUSY。木の番号は 1 から
  (v2 は 0。しくじった新しい木も番号を使う)、木ごとに 1 つのファイルシステム (同じところに同じ木をもう一度は EBUSY)。
  mountinfo は rw,cpu,pids,name=NAME の順 (release_agent= と clone_children も)、statfs は CGROUP_SUPER_MAGIC
- controller を移す (Linux の rebind_subsystems): v2 の子がその controller を使っている (入れものを持つ cgroup がある。
  memory は消えかけの入れものも) か、ほかの v1 の木にあれば EBUSY。移すと v2 の cgroup.controllers と cgroup.stat から
  消え、+NAME は ENOENT。木を消すと v2 へ戻る。/proc/cgroups はその木の番号と cgroup の数 (memory の行は MEMCG_V1 から)
- controller の中身は cgroup.rs が v2 と同じ入れもので持つ (v1 の cgroup ごとの影: cgroup.rs の V1MAP)。タスクの場所は、
  移した controller ならその木の cgroup。pids: pids.max、pids.current、pids.peak、pids.events (ここで fork にしくじった
  数: Linux の v1 の pids.events)。根にはない。cpu: cpu.shares (2 から 262144)、cpu.idle、cpu.cfs_period_us、
  cpu.cfs_quota_us (負は上限なし)、cpu.cfs_burst_us、cpu.stat (nr_periods、nr_throttled、throttled_time、nr_bursts、
  burst_time: ns)、cpu.stat.local (throttled_time)。根にもあり、根に書くと EINVAL。上限の比 (quota / period) は、上限の
  ある祖先より大きくできない (EINVAL: Linux の tg_cfs_schedulable_down の cgroup1 のとき)
- blkio (Linux の throtl_legacy_files と blkcg_legacy_files。数と上限は blkcg.rs の v1 の入れもの): blkio.throttle の
  read_bps_device、write_bps_device、read_iops_device、write_iops_device ("MAJ:MIN 値"。0 は上限なし、iops は UINT_MAX
  まで、値が読めなければ EINVAL、ディスクの番号は io.max と同じ。根にもある)。上限は自分のものだけ (Linux の v1 は平ら:
  親の上限は子に効かない)。io_service_bytes と io_serviced (Read、Write、Sync、Async、Discard、Total の行と Total) と
  _recursive (子孫の和)、blkio.reset_stats、blkio.prio.class (Linux の ioprio_files: v2 の io.prio.class と同じ)。数えるのは、どこかでディスクの上限を書いてから (Linux の blk_throtl_init の
  あと)。aios の読み書きはみな Sync (Linux も読みと fsync の書き出しは REQ_SYNC。Async は書き出しのスレッドのもので根に)。
  ファイルに書いたものは、v2 と同じく、汚したときに書いた人の入れものへ (Linux の v1 は、fsync しないものを根に数えて、上限をかけない)
- cpuacct (Linux の kernel/sched/cpuacct.c。v2 にはない: cgroup.controllers に出ず、+cpuacct は EINVAL。いつでも v1 へ
  移せる): cpuacct.usage、usage_user、usage_sys (ns)、usage_percpu (_user、_sys: CPU ごとに空白で)、usage_all ("cpu user
  system" と CPU ごとの行)、stat (user と system: USER_HZ。走った時間に合わせ、前に見せたものより減らさない: Linux の
  cputime_adjust)。走った時間は、スケジューラが切りかえるたびに (proc.rs から cgroup.rs の cpuacct_charge へ) いる cgroup と
  祖先に CPU ごとに足す (Linux の update_curr の cpuacct_charge: 移ったあとの時間は移った先に)。usage に書けるのは 0 だけ
  (自分の数を 0 に。親はそのまま、stat も減らない)。根の数はシステムぜんたい (/proc/stat と同じ。0 を書いても変わらない)
- memory (Linux の mm/memcontrol-v1.c の mem_cgroup_legacy_files と memsw_files。手本の MEMCG_V1): 入れものは v2 と同じ
  memcg.rs のもの (根は持たない: 根の数はシステムぜんたい)。usage_in_bytes、max_usage_in_bytes (書くと今の数から)、
  limit_in_bytes、failcnt (書くと 0)、soft_limit_in_bytes (書いても変わらない)、stat、force_empty (中を回収)、
  use_hierarchy (1 だけ)、swappiness (200 まで。子は作るときに親のもの、根は vm.swappiness)、move_charge_at_immigrate
  (0 だけ)、oom_control、pressure_level (読むと EINVAL)、kmem.* (ページ表とスタック。上限は書いても変わらない)、
  kmem.tcp.* (上限は覚えるだけ)、memsw.* (memory とスワップ)、cgroup.event_control (下に)。
  上限は memparse で "-1" が max、
  ページに切り捨て、根は EINVAL。memory は memsw をこえられず、memsw は memory より小さくできない (EINVAL)。使っている
  より小さくすると回収し、空かなければ EBUSY。charge は memsw の上限を memory より先に見て (memcg.rs の try_charge)、
  当たったほうの failcnt を数える (memsw に当たったらスワップへ追い出さない)。swappiness が 0 なら回収で無名のページを
  追い出さない。oom_control の oom_kill_disable (子は作るときに親のもの) なら OOM で殺さずに、空くか上限を上げるか 0 に
  されるか SIGKILL まで、フォルトの中で待たせる (under_oom が 1)。stat は v1 の形 (cache、rss、shmem、... swap、pgpgin、
  pgpgout、pgfault、pgmajfault、LRU の 5 つ、hierarchical_memory_limit、hierarchical_memsw_limit と total_ のついた
  子孫もの。total_ でないものはその入れものだけ)。
  cgroup.event_control に "EFD CFD ARGS" を書くと eventfd に知らせる (Linux の memcg_write_event_control: 前後の空白を
  のぞき simple_strtoul。形がちがえば EINVAL、開いていない fd は EBADF、eventfd でない・v1 の cgroup のファイルでない・
  知らせのない名前・ほかの cgroup のものは EINVAL)。memory.usage_in_bytes と memory.memsw.usage_in_bytes は ARGS の
  しきい値 (memparse、-1 は max) を上へも下へもこえたときに 1 つ (祖先のものも。memcg.rs が入れものごとのしきい値の窓を
  出たら印をつけ、ユーザーから大きなロックの道へ入ったところで知らせる: Linux は charge のその場で)。memory.oom_control
  は OOM になった入れものとその子孫に (親にはない。oom_kill_disable で待っているところに足せばすぐ)。
  memory.pressure_level は "low|medium|critical[,default|hierarchy|local]": 回収で見たページと空けたページを 512 ページ
  ためて level を出し (空かない回収は critical: Linux の vmpressure_prio)、祖先へは hierarchy のものだけ (default は
  下で知らせたら知らせない、local は知らせない)。rmdir するとみな 1 つ知らせて消える。閉じた eventfd のものは消える。
  根のしきい値は、根の数がシステムぜんたいなので、ユーザーのページの出入り 128 ごとに見る (Linux の memcg1_check_events:
  根のページを外すのは数えないので、根で下へこえたのは次に足したときに知らせる)
- ファイル: cgroup.clone_children、cgroup.procs、notify_on_release、tasks (根には cgroup.sane_behavior と release_agent も)。
  cgroup.procs と tasks は小さい順で同じものは 1 つ。書いて移す (0 は自分、ESRCH、EINVAL、euid が root か相手の uid か
  suid でなければ EACCES)。mkdir の子は notify_on_release と clone_children を受けつぐ。rmdir は中にタスクか子があれば EBUSY
- /proc/PID/cgroup は新しい木から "番号:cpu,pids,name=NAME:パス" を、v2 の 0:: の前に (procfs が cgroup1.rs と cgroup.rs
  のものを)
- 外す: どこにもマウントがなくなったとき、子の cgroup がなければ木を消す (Linux の cgroup_kill_sb)。あれば残り、名前で
  かぶせなおせる
- ちがい: release_agent は覚えて見せるだけで、空になっても動かさない (usermode helper がない)。v1 のパスは cgroup の
  namespace を見ない。Linux は rmdir した cgroup と外した木をうしろで消すので、すぐに外すと木が残ることがある (aios は
  すぐ消す。テストは少し待って Linux も消えるようにした)

### たしかめ

みな root で `test/ldiff.sh --root NAME`。同じ VM でくりかえしても同じ。

| NAME | Linux と同じ行 |
|---|---|
| cgroup (proc、mount、mkdir、procs、kill、freeze、clone3、ns、pidfd、perm) | 293 |
| pids (root、files、fork、migrate、control、local) | 224 |
| cgevents (populated、epoll と select、frozen、fork と exit、pids.events) | 140 |
| cgfreeze (止まったもの、ptrace、vfork の親、凍らせていない親の cgroup と /proc の State。7.4-rc7 で) | 38 |
| threaded | 197 |
| cpucg (時間はおおまかな幅で。手本が 1 CPU でも LINUX_SMP=4 でも) | 228 |
| memcg (root、files、parse、charge、tmpfs、oom、high、threaded。数はおおまかな幅で) | 368 |
| cgroup1 (v1 の名前つきの木: opts、mount、mkdir、files、again、perm、umount) | 132 |
| cg1ctl (v1 の controller の木: bind、pids、cpu。時間はおおまかな幅で) | 163 |
| cg1blkio @home (v1 の blkio: files、conf、stat、throttle。数と時間はおおまかな幅で) | 102 |
| cg1acct (v1 の cpuacct: bind、files、usage、reset、move。時間はおおまかな幅で) | 127 |
| cg1mem (v1 の memory: bind、files、write、charge、limit、stat、end。数はおおまかな幅で) | 257 |
| cg1evt @home (v1 の cgroup.event_control: parse、threshold、oom、pressure、rmdir、root) | 185 |
| memfile @home (ページキャッシュ: cache、reclaim、max、high、mmap、write。数はおおまかな幅で) | 60 |
| memstack (カーネルのスタック: thread、fork、move、clone3) | 39 |
| memswap @home (スワップ: swap.current、swap.max、swap.events、swap.peak、swappiness=0、majflt、sysinfo。数はおおまかな幅で) | 50 |
| iocg @home (io: stat、max、throttle。数と時間はおおまかな幅で) | 75 |
| iocost @home (io.weight、io.latency、io.cost.qos、io.cost.model、io.prio.class: files、weight、qos、model、latency、prio) | 166 |

手本は Linux 7.4-rc6 (mainline)。
