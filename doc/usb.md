# aios を USB に入れる (x86_64 の PC)

Mac か Linux で `bin/mkusb.py` を 1 回動かすと、公開しているパッケージ (ai/repo) だけから、UEFI の PC で起動する USB ができる。
PC の中のディスクには触らない: カーネルは、root のあるディスクのほかは読むだけで、NVMe と SATA は起こしもしない (doc/hw.md)。

## 作る

```sh
brew install e2fsprogs mtools zstd                 # Linux は e2fsprogs mtools zstd curl
git clone https://git.syui.ai/ai/os aios && cd aios
bin/mkusb.py -l                                    # 書けるものと、書かないもの (そのわけ)
bin/mkusb.py -w -k ~/.ssh/KEY.pub /dev/disk9       # 「書けるもの」に出た名前
```

- 書くのは、**空の USB メモリ** (2〜65 GB。既定の組は 4 GB から) だけ。中のディスク、外付けの SSD と HDD、何か入っている USB メモリは断る (外す方法はない)。
  使っていた USB メモリなら、先に自分で消す。Mac はディスクユーティリティで、その USB メモリ (「表示 → すべてのデバイスを表示」で、
  いちばん上の行) を exFAT、GUID パーティションマップに「消去」。Linux は `sudo wipefs -a` で、区画とディスクの両方
- イメージができたら、もう一度見せて、同じ名前を打つまで書かない。確かめたあとに抜き差しすると、同じ名前でも気づいて止まる
- `-w` は、Windows も入っている PC で使うとき (PC の時計がローカル時刻)。`-k` は ssh で入る公開鍵 (`ssh-keygen -t mldsa44-ed25519`)。
  どちらもなくてよい。`-p "..."` で入れるパッケージをえらぶ (2 GB の USB メモリには `-p "aikernel aiboot openssh curl-static less"`)
- `-m asix` で、USB の LAN のアダプタ (AX88772) を起動のときから使う。`-o efi=noruntime` は、2012 年ごろまでの EFI 1.1 の PC で
- 書くのは使うところだけ (およそ 490 MB) で、書いたものを読みなおしてくらべる。root はディスクの大きさいっぱい
- できあいのものでよければ、リリース `latest` の `aios-x86_64.img.zst` (広げると 4 GB。いちばん小さい組で、鍵はない)
- `-s 8G FILE` なら、ディスクのかわりに新しいファイルに作る (65 GB より大きい USB メモリに、ほかの道具で書くときや、VM で)

## 起動する

1. PC のファームウェアの設定で Secure Boot を切る (aiboot は署名していない)
2. USB を挿して電源を入れ、すぐにキーを何度か押して、起動するものを選ぶ画面を出す (ASRock と MSI は F11、ASUS は F8、ほかは F12 が
   多い)。USB を選ぶ。選ばなければ、いつもの OS。**起こしなおす (reboot) たびに、もう一度選ぶ**
3. ネットは有線で、DHCP (Wi-Fi はまだない)。ユーザーは ai で、パスワードなしでログインした形になる。root は `sudo`
4. `-k` で鍵を入れたなら、`ip addr` で番号を見て、ほかのコンピュータから `ssh -i ~/.ssh/KEY ai@番号`

画面は、はじめは文字だけ。デスクトップ (aiwm) が出るのは、NVIDIA の GPU (RTX 20 番台から) に `nvidia` を入れて起こしなおしてから:

```sh
sudo ap -Syu nvidia
sudo reboot
```

ゲームの壁紙まで入れるなら、`sudo ap -Syu nvidia airse` (16 GB の USB で足りる) と、`~/.config/ai.syui.os/wm/config` に:

```
include /etc/aiwm/config
for_window [app_id="airse"] wallpaper enable
exec airse
```

`exec` が動くのは aiwm が起きるときなので、書いたら `sudo reboot`。

新しくするのは `sudo ap -Syu`。airse は 5 GB をみな取りなおし、動いているあいだは古いデータの場所も空かないので、先に止める:

```
sudo ap -Scc                                    # 取ってきたファイルの置き場を空に (/var/cache/aipkg。なくてもよい)
df -h /                                         # 空きが 4 GB はいる
sudo kill $(pidof airse-Linux-Shipping)
sudo ap -Syu
sudo reboot
```

カーネル (aikernel) も上がったら、再起動で 1 回だけ試し、起きなければひとりで前のカーネルに戻る (`aios health` が知らせる。doc/tools.md の
「パッケージで上げたとき」)。

空きが足りなければ、`sudo ap -R airse airse-data airse-data-s1 airse-data-s2` で外してから `sudo ap -Syu airse` (ログインと設定は `~/.config`
にあるので、消えない)。

USB メモリは、速いものを (古いものは、起動も `ap` も何倍もかかり、読めないところがあることも)。`sudo timeout 2 cat /proc/kmsg | grep
usb-storage` に `read of sector ... failed` が出るなら、そのメモリは傷んでいるので使わない。

## しくみ

GPT の 2 つの区画: ESP (512 MiB、FAT32。aiboot とカーネルの Image) と、root (ext4)。`/boot/loader/entries/aios.conf` の
`root=PARTUUID=` は、作るたびに新しい GUID なので、ほかのディスクの Linux をまちがえて root にしない。持ち主と setuid は、パッケージの
tar に書いてあるとおりに debugfs で直す (作る人は root でなくてよい。sudo はディスクに書くときだけ)。

たしかめ: `test/mkusb.py` (QEMU の UEFI の PC に USB のストレージとしてつないで起こす。`--install` なら、新しいカーネルを試して戻る
ところ。doc/tools.md の「改造」)、`test/mkusb-disks.py` (空の USB メモリのほかは断るか。
ディスクには触らない)
