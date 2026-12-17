# aios を USB に入れる (x86_64 の PC)

Mac か Linux で `bin/mkusb.py` を 1 回動かすと、公開しているパッケージ (ai/repo) だけから、UEFI の PC で起動する USB ができる。
PC の中のディスクには触らない: カーネルは、root のあるディスクのほかは読むだけで、NVMe は起こしもしない (doc/hw.md)。

## 作る

```sh
brew install e2fsprogs mtools zstd                 # Linux は e2fsprogs mtools zstd curl
git clone https://git.syui.ai/ai/os aios && cd aios
bin/mkusb.py -l                                    # 書ける USB のディスクの一覧
bin/mkusb.py -w -k ~/.ssh/KEY.pub /dev/disk9       # 一覧で見た名前。中身は全部消える
```

- 名前と大きさと、入っているものを見せて、同じ名前を打つまで書かない。USB のほかのディスクは選べない
- `-w` は、Windows も入っている PC で使うとき (PC の時計がローカル時刻)。`-k` は ssh で入る公開鍵 (`ssh-keygen -t mldsa44-ed25519`)。
  どちらもなくてよい。`-p "..."` で入れるパッケージをえらぶ
- 書くのは使うところだけ (およそ 490 MB) で、書いたものを読みなおしてくらべる。root はディスクの大きさいっぱい
- `-s 8G FILE` なら、ディスクのかわりにファイルに作る (ほかの道具で書くときや、VM で)

## 起動する

1. PC のファームウェアの設定で Secure Boot を切る (aiboot は署名していない)
2. USB を挿して電源を入れ、起動するものを選ぶ画面 (F8、F11、F12 など、PC による) で USB を選ぶ。選ばなければ、いつもの OS
3. ネットは有線で、DHCP (Wi-Fi はまだない)。ユーザーは ai で、パスワードなしでログインした形になる。root は `sudo`

画面は、はじめは文字だけ。デスクトップ (aiwm) が出るのは、NVIDIA の GPU (RTX 20 番台から) に `nvidia` を入れて起こしなおしてから:

```sh
sudo ap -Syu nvidia
sudo reboot
```

ゲームの壁紙まで入れるなら、`sudo ap -Syu nvidia airse` (16 GB の USB で足りる) と、`~/.config/aiwm/config` に:

```
include /etc/aiwm/config
for_window [app_id="airse"] wallpaper enable
exec airse
```

## しくみ

GPT の 2 つの区画: ESP (512 MiB、FAT32。aiboot とカーネルの Image) と、root (ext4)。`/boot/loader/entries/aios.conf` の
`root=PARTUUID=` は、作るたびに新しい GUID なので、ほかのディスクの Linux をまちがえて root にしない。持ち主と setuid は、パッケージの
tar に書いてあるとおりに debugfs で直す (作る人は root でなくてよい。sudo はディスクに書くときだけ)。

たしかめ: `test/mkusb.py` (QEMU の UEFI の PC に USB のストレージとしてつないで起こす)
