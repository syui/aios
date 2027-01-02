#!/bin/sh
# カーネルの C のテスト (test/*.c) を aios の中で動かす。CI の VM test で、vm-check.sh のあとに:
#   作る (外で): test/vm-ctests.sh build [CC] [NAME...]   test/bin/NAME に静的なプログラム (既定は gcc。aarch64 の Linux で)
#   動かす (中で): fetch http://10.0.2.2:8000/vm-ctests.sh > /tmp/t.sh && sh /tmp/t.sh run [NAME...]
#                 (test/ を http で見せている VM: test/vm.py start --www test。プログラムは bin/ から取る)
#   NAME をあげれば、それだけを (TESTS にないテストも。aish-vm の ctests が使う)
# どれもしくじった数を終了コードで返す。1 行に ok NAME か FAIL NAME。おしまいに ctests: N failed
# hang.c と watch.c はテストではなく、わざと止まる道具なので入れない
TESTS="privwrite lofirst manysort crumbs fscache fuseheld semcrowd ipccrowd cgcrowd portshare netcrowd manywatch gonelate leaks nsloop fusekill thp hugeswap touchahead lastthread eofzero mapmix closefast tmprace nametake bigsteps coarseclock sentdir lockturn mntcount heldread fiemap bigbox smtpick workingset closewatch togglerace forkmap cutmap extmount quota diskreserve crowd lockcrowd fusepoll sysrq sharedfd wakestorm wakehere iowb memswap badfp readahead bigfalloc longcut memcgcall boxmap rtsched fdroot seals cachestat pagemapscan procsys whiteout robustunlock guard openempty mntparent mntlocked pathtwice mntflags mountmax deeppath filemax kmem kmembox boxports timewait pollmany timermany timersig fair procopts revealing boxlogs nsfd epollherd unixgc devkmsg traceexit linux75 ipcuser nestns sud mdwe oomshare hwbp procvm shmem nullfs accessro rseq crash epwake lowfd ptrace6 execregs deadns deadleader copysleep badtimeout heldclose ptracerdies perfmlock idinvalid nftdeep fullroot renamerace splicelock pidfsxattr fatfull mremapmove bigprot holecow altstack cpuitimer procargs leaderexit exitsig clone3flags pidnslife nsget ptrace5 pollmask fsfull fusewb fslimits memexec sockbugs ptyctl dirmove mvmount partbuf partio devfull pipepacket memcgpeer psi widemap membarrier overcommit tmpfssize netgate cputopo remountro mapcount fusefault usermount initctl stickylink usersleep badargs badhid apparmor appendrace aslr atime audit auditdir auditexec auditpath auditrules bigunmap blksplice caps capsmap capsns chattr chosen chrootlink clone3 closerange closeshared cpuclock cpuid cputime cpuvuln cowrace createrace credthread ctev ctnl cwdperm cwdrace gaterace leaserace dad6 deleg dentsfast dev devpts dirents extdents dnotify drmatomic drmkms drmrender drmsyncobj dumpable efivarfs epoll exec-thread fastmap fasync fasync2 fchroot fhandle flushrace forkcow fpregs frag6 fsrace fstime fsuid fsbugs fsx futex futex2 hrsleep hrtimers kernwrite selfconn timerovr itimerq kcmp futexrace goneopen inet6 inet6net inetsock tcpunhash inotify interpbase ipcns landlock-eexist landlockabi lease listns loginuid madvfree madvise manytasks maywrite mincore mld6 mldrep6 mlock mmapcoh mapclean mmrace mnt mountinfo mremap mseal ndsilence netlink newmount nftables nfteval nfteval6 nftsk nice ns nsfast nvidia-map onlink6 opentreeattr openat2 opencache openfast openrace orphan pagecache pagetables pathcache pciio peerpidfd perf perf2 perf3 perf4 perf5 perf6 perf7 perf8 perf9 perfmux pidfdinfo pidnsinit pidnswait pipefull pipeslots pivotns pivotroot pmtu6 pmu pmucpu rdpmc portparity posrace prctl procfiles procio procknobs procmadv procmaps procmem procpid procstatus procwait ptrace ptrace2 ptrace3 ptrace4 pwfast random rcrace readshort remapfp rdnss6 recverr6 rlimit rlock robust route rtnl6 rtnladdr rtnllink seccomp seccompnotify shm settime setns signalfd sigstatus sigtramp sleeps smallfiles splice statc bigtree diskmix atimes statmount statcache staticpie syncrange sysctl6 sysinfo syslog sysmisc sysvipc temp6 termios2 threadmap timesyncd tlbrace ttou ttyns udpwake uhid umountbusy uname unixrace unixsock uplink userns vdso vgetrandom vmsplice xattr"

case $1 in
build)
  cc=${2:-gcc}
  [ $# -gt 2 ] && shift 2 && TESTS="$*"
  cd "$(dirname "$0")" && mkdir -p bin || exit 2
  for t in $TESTS; do
    # .c より新しいものは作りなおさない (CI は作りたてのリポジトリなので、みな作る)
    [ "bin/$t" -nt "$t.c" ] && continue
    f="-static -pthread" l=-lm
    # staticpie (static-PIE の再配置) は libc なしで、始まりのコードも自分で。aarch64 の atomic は libgcc の関数にしない
    if [ "$t" = staticpie ]; then
      f="-static-pie -fPIE -nostdlib -ffreestanding -fno-stack-protector -fno-builtin" l=
      case $($cc -dumpmachine) in aarch64*) f="$f -mno-outline-atomics" ;; esac
    fi
    # aslr は PIE も見る
    [ "$t" = aslr ] && f="-static-pie -fPIE -pthread"
    # interpbase は自分をインタプリタにするので、libc なしで再配置のいらないものに。セグメントは 64 KiB にそろえる
    if [ "$t" = interpbase ]; then
      f="-static-pie -fPIE -nostdlib -ffreestanding -fno-stack-protector -fno-builtin -Wl,-z,max-page-size=0x10000" l=
      case $($cc -dumpmachine) in aarch64*) f="$f -mno-outline-atomics" ;; esac
    fi
    $cc -O2 $f -o "bin/$t" "$t.c" $l || { echo "vm-ctests: cannot build $t" >&2; exit 2; }
  done
  # test/crash.sh が落とすもの (行の番号も見るので -g)
  $cc -g -O1 -static -pthread -o bin/crashme crashme.c || exit 2
  ;;
run)
  [ $# -gt 1 ] && shift && TESTS="$*"
  dir=/tmp/ctests
  mkdir -p "$dir" && cd "$dir" || exit 2
  fail=0 seen=0 slow=
  for t in $TESTS; do
    # 前のテストで落ちたものの記録 (aios crash) を、aiosd はあとから書く。空きのブロックや inode を数えるテスト (fullroot、fsfull、
    # orphan など) がそれを自分のもれと見ないように、いちばん新しいものが残るまで待つ (10 秒まで。同じものは 2 度待たない)
    n=$(ls /proc/ai/crash 2>/dev/null | grep '^[0-9]*$' | sort -n | tail -n 1)
    if [ "${n:-0}" -gt $seen ] && systemctl is-active aiosd > /dev/null 2>&1; then
      seen=$n i=0
      until grep -qs "\"seq\":$n[,}]" /var/log/crash/*.json || [ $i -ge 50 ]; do sleep 0.2; i=$((i + 1)); done
    fi
    if ! fetch "http://10.0.2.2:8000/bin/$t" -o "$t" >/dev/null 2>&1 || ! chmod +x "$t"; then
      echo "FAIL $t: cannot fetch"
      fail=$((fail + 1))
      continue
    fi
    # landlock-eexist は砂場の中で (書けない / と /home に、もうあるものを作ろうとする)
    # pathcache は tmpfs (/tmp) と ext4 (ホーム) で
    case $t in
    landlock-eexist) cmd="aibox -- ./$t" ;;
    pathcache) cmd="./$t /tmp $HOME" ;;
    # dirmove (名前を変えられた cwd など) と mvmount (マウントと rename。マウントするので root で) は ext4 (ホーム) と tmpfs で
    dirmove) cmd="./$t $HOME /tmp" ;;
    mvmount) cmd="sudo -n ./$t $HOME /tmp" ;;
    # sentdir (送っている途中などのディレクトリの名前を変える。bind もするので root で) は ext4 (ホーム) で
    sentdir) cmd="sudo -n ./$t $HOME" ;;
    # nsfd、mntparent、mntlocked、pathtwice、mntflags、mountmax、deeppath は namespace を作ってマウントするので root で。filemax は
    # fs.file-max を書くので root で
    nsfd | mntparent | mntlocked | pathtwice | mntflags | mountmax | deeppath | filemax | kmembox | procopts | revealing | boxlogs | timewait) cmd="sudo -n ./$t" ;;
    # sockbugs は root で (ping と raw のソケット)。eth0 は自分のファイルを落として
    sockbugs) cmd="sudo -n ./$t 10.0.2.2 8000 /bin/$t" ;;
    # mremapmove (mremap で動かす) は ext4 (ホーム) のファイルで。procargs は uid も変えるので root で
    mremapmove) cmd="./$t $HOME" ;;
    procargs) cmd="sudo -n ./$t $HOME" ;;
    # fsfull は ext4 (ホーム) をいっぱいにするので、root で、ひとりで
    fsfull) cmd="sudo -n ./$t $HOME" ;;
    # diskreserve も (ふつうの人と箱の人が使えなくなるまで)
    diskreserve) cmd="sudo -n ./$t $HOME" ;;
    # extmount (ルートのほかの ext4 / ext3 / ext2) は、ext4 (ホーム) に像を作って loop でマウントするので root で
    extmount) cmd="sudo -n ./$t $HOME" ;;
    # quota (project の割りあて) は ext4 (ホーム) で、root で
    quota) cmd="sudo -n ./$t $HOME" ;;
    # fatfull は FAT の像を loop でマウントするので root で
    fatfull) cmd="sudo -n ./$t $HOME" ;;
    # privwrite (私有の写しに write が映るか) は ext4 (ホーム) と tmpfs、それに 1 KiB のブロックの ext4 と FAT の像を loop でマウントして (root で)
    privwrite) cmd="sudo -n ./$t -i $HOME $HOME /tmp" ;;
    # bigbox は /proc/self/pagemap のページの番号を見るので root で
    bigbox) cmd="sudo -n ./$t" ;;
    # fusewb、fusepoll、whiteout は自分で FUSE のサーバーになってマウントするので root で
    fusewb | fusepoll | whiteout | fdroot) cmd="sudo -n ./$t" ;;
    # unixgc (送られている途中のソケットの片づけと、数の限り) は root で
    unixgc) cmd="sudo -n ./$t" ;;
    # fslimits (大きさの上限、穴だらけのファイル、FIFO、深い tmpfs、/dev/fuse) は root で
    fslimits) cmd="sudo -n ./$t $HOME" ;;
    # fsbugs は ext4 (ホーム) と tmpfs (/tmp) で (手本の Linux のまちがいのファイルのもの: aios はみな ok)
    fsbugs) cmd="./$t $HOME /tmp" ;;
    # overcommit は /proc/sys/vm/overcommit_* も書いて、もとに戻すので root で
    overcommit) cmd="sudo -n ./$t" ;;
    # copysleep の raw のソケットは root だけ
    copysleep) cmd="sudo -n ./$t" ;;
    # blksplice は loop のディスクを作るので root で
    blksplice) cmd="sudo -n ./$t" ;;
    # 書いているファイルがあれば読むだけにしない (tmpfs で)
    remountro) cmd="sudo -n ./$t" ;;
    tmpfssize) cmd="sudo -n ./$t" ;;
    # memcgpeer (上限に当たった入れものが、ほかを止めない) は cgroup を作るので root で、ext4 (ホーム) で
    memcgpeer | workingset | psi | memcgcall | boxmap | sharedfd) cmd="sudo -n ./$t $HOME" ;;
    # ディスクから読む量を見るので、ext4 で
    readahead | bigfalloc | longcut) cmd="./$t $HOME" ;;
    # memswap (cgroup ごとのスワップ) は ext4 (ホーム) のファイルを swapon するので root で
    memswap | bigsteps) cmd="sudo -n ./$t $HOME" ;;
    # iowb は cgroup を作って io.max を書くので root で、ext4 (ホーム) に
    iowb) cmd="sudo -n ./$t $HOME" ;;
    # badfp は /proc/ai/ctl でヒープの調べものを入れるので root で
    badfp) cmd="sudo -n ./$t" ;;
    # sysrq は /proc/sysrq-trigger に書くので root で
    sysrq) cmd="sudo -n ./$t" ;;
    # pipeslots は ext4 (ホーム) のファイルから sendfile する
    pipeslots) cmd="./$t $HOME/.pipeslots" ;;
    # fsx は ext4 (ホーム) と tmpfs (/tmp) で、ふつうと frag
    fsx) cmd="./$t --suite $HOME /tmp" ;;
    # chosen (aios がえらんだちがい) は ext4 と tmpfs で、root で (memcg-exact-charge が cgroup2 をマウントする)
    chosen) cmd="sudo -n ./$t $HOME /tmp" ;;
    # aslr は root で (sysctl と、setuid やファイルの capability のプログラム。ext4 で)
    aslr) cmd="sudo -n ./$t $HOME" ;;
    # timesyncd は時計を変えて、もどす
    timesyncd) cmd="sudo -n ./$t" ;;
    # fstime (ファイルの時刻の細かさ) も ext4 と tmpfs で、root で (キャッシュを捨てて読みなおす)
    fstime) cmd="sudo -n ./$t $HOME /tmp" ;;
    # coarseclock (粗い時計とファイルの時刻) も ext4 と tmpfs で
    coarseclock) cmd="./$t $HOME /tmp" ;;
    # mapclean (写しで書いたページを、書き出したあとまた書くまで書かないか) は ext4 (ホーム) で、root で (キャッシュを
    # 捨てて読みなおす)
    mapclean) cmd="sudo -n ./$t $HOME" ;;
    # mmapcoh (ファイルのページは 1 枚)、rlock (ファイルのロック) も ext4 と tmpfs で
    # pwfast (大きなロックなしの pwrite)、opencache (閉じたファイルの棚)、createrace (大きなロックなしの作る・消す)、
    # orphan (消したファイルが片づくか)、posrace (位置を使う read をいくつものスレッドとプロセスで) も
    # readshort (ディスクから読んでいるあいだに書かれても、read が短く返らないか) は ext4 (ホーム) で
    readshort) cmd="./$t -m 16 $HOME" ;;
    mmapcoh | rlock | pwfast | opencache | createrace | orphan | posrace) cmd="./$t $HOME /tmp" ;;
    # rcrace (大きなロックなしの munmap と open / close が同じ inode の Rc の数をさわらない) は 10 秒、tmpfs で
    rcrace) cmd="./$t 10 /tmp" ;;
    # appendrace (大きなロックなしの書きたし: 同じファイルと自分のファイルに書きたし、読む子がこわれを探す) は 5 秒ずつ、
    # ext4 (ホーム) と tmpfs (/tmp) で
    appendrace) cmd="./$t 5 $HOME /tmp" ;;
    # eofzero (書きたしと、終わりのページを写す人) も ext4 と tmpfs で
    eofzero) cmd="./$t $HOME 3" ;;
    mapmix) cmd="./$t $HOME" ;;
    # renamerace (rename が ext4 の inode の数の表を見るのと、大きなロックなしの close をいっしょに) は 10 秒、ext4 (ホーム) で
    renamerace) cmd="./$t 10 $HOME" ;;
    # nsfast (大きなロックなしの道が、namespace と seccomp の中でまちがえないか) は ext4 (ホーム) で
    nsfast) cmd="./$t $HOME" ;;
    # smallfiles (小さいファイルの置き場所: 書きこみの回数) は ext4 (ホーム) で
    smallfiles) cmd="./$t $HOME" ;;
    # mountinfo (マウントの番号と st_dev のそろい方) も ext4 (ホーム) と tmpfs (/tmp) で
    mountinfo) cmd="./$t $HOME /tmp" ;;
    # statc (大きなロックなしの stat) は ext4 (ホーム) と tmpfs (/tmp) で。root でも (見る人をほかの人にして)
    statc) cmd="./$t $HOME /tmp" ;;
    # bigtree (深いパスと、スレッドで分けた表の open / close / getdents64) は ext4 (ホーム) で。root でも (マウントと statfs)
    bigtree) cmd="./$t $HOME" ;;
    # diskmix (並んだ読み書き) は 3 秒。atimes (読んだ時刻の書き出し) は root で、ext4 に
    diskmix) cmd="./$t -s 3 /var/tmp/diskmix.img"; dd if=/dev/zero of=/var/tmp/diskmix.img bs=1M count=32 2>/dev/null ;;
    atimes) cmd="sudo -n ./$t /var/tmp" ;;
    # mmrace (スレッドで分けた表の read と splice とフォルトと mmap) は ext4 (ホーム) のファイルで 10 秒
    mmrace) cmd="./$t $HOME 10" ;;
    # goneopen (見張っていたファイルが、消えたのにまだ開いているあいだの、大きなロックなしの open) は ext4 (ホーム) で。
    # カーネルが、ロックなしで触ったと言っていないことも (/proc/kmsg を読むので root で)
    goneopen) cmd="sudo -n ./$t $HOME" ;;
    # flushrace (fsync と sync が眠って書くあいだの読み書き) は ext4 (ホーム) で 8 秒
    flushrace) cmd="./$t -t 8 $HOME/.flushrace" ;;
    # openfast と openrace (棚にないファイルの大きなロックなしの open) は ext4 (ホーム) で。openrace は 5 秒、tmpfs (/tmp) でも
    openfast) cmd="./$t $HOME" ;;
    # procio (/proc/PID/io の write_bytes と cancelled_write_bytes) は ext4 (ホーム) で
    procio) cmd="./$t $HOME" ;;
    openrace) cmd="./$t $HOME 5" ;;
    # closefast (書いて閉じる、小さいファイルを消すのも大きなロックなし) は ext4 と tmpfs で
    closefast) cmd="./$t $HOME 6" ;;
    # closewatch (リースと見張りを置くのと、大きなロックなしの close) も ext4 (ホーム) で。カーネルのログも見るので root で
    closewatch) cmd="sudo -n ./$t $HOME 5" ;;
    # forkmap (fork と、写しているファイルの fsync / 穴あけ / 切りつめ) は ext4 で
    forkmap) cmd="./$t $HOME" ;;
    # cutmap (たくさん写しているファイルの穴あけと切りつめ) も。まちがっていれば 1 度めで見える。KVM のない QEMU では 1 回 1.5 秒
    cutmap) cmd="./$t $HOME 8" ;;
    # heldread (キャッシュを捨てつづける人のとなりで、作る・書く・消す) も ext4 で、root で (drop_caches)
    heldread) cmd="sudo -n ./$t $HOME 5" ;;
    # hugeswap (大きなページをスワップへ出し入れ) も
    hugeswap) cmd="sudo -n ./$t $HOME 5 3 48 256" ;;
    # lastthread (消したファイルの写しを、最後のスレッドが手放す) も
    lastthread) cmd="sudo -n ./$t $HOME" ;;
    # fiemap も ext4 で、root で (FIBMAP と、装置から読むの)
    fiemap) cmd="sudo -n ./$t $HOME" ;;
    # togglerace (大きなロックなしの道と、それを止める印を付けたり外したりする人) も
    togglerace) cmd="sudo -n ./$t $HOME 8" ;;
    # tmprace (中身と名前の競争: 切りつめと読み書き、書きたし、名前を変える、並べる) は、ext4 (ホーム) と tmpfs で 1 秒ずつ
    tmprace) cmd="./$t $HOME /tmp" ;;
    # nametake (名前を調べてから変えるまでに、ほかの人がその名前を取りなおす) は、ext4 (ホーム) と tmpfs で
    nametake) cmd="sudo -n ./$t $HOME /tmp" ;;
    # リースと、大きなロックなしの open がぶつかるとき (6 つの組を 1 秒ずつ)
    leaserace) cmd="./$t $HOME 1" ;;
    # cwdrace (fd の表をスレッドで分けたときの大きなロックなしの open と stat、chdir と dup2 といっしょに) も ext4 で 3 秒
    cwdrace) cmd="./$t $HOME 3" ;;
    # gaterace (その open と fstat と close、ほかのプロセスの chdir が、ロックの輪で止まらないか) も ext4 で 3 秒
    gaterace) cmd="./$t $HOME 3" ;;
    # fhandle (name_to_handle_at と open_by_handle_at) も ext4 (ホーム) と tmpfs (/tmp) で
    fhandle) cmd="./$t $HOME /tmp" ;;
    # remapfp (remap_file_pages) も ext4 (ホーム) と tmpfs (/tmp) で
    remapfp) cmd="./$t $HOME /tmp" ;;
    # chattr (ext4 の印と file_getattr) も ext4 (ホーム) と tmpfs (/tmp) で、root で (CAP_LINUX_IMMUTABLE)
    chattr) cmd="sudo -n ./$t $HOME /tmp" ;;
    # caps (capability の 5 つの組とファイルの capability) は ext4 (ホーム) で、root で
    caps) cmd="sudo -n ./$t $HOME" ;;
    capsns) cmd="./$t $HOME" ;;
    # pciio (PCI の IO の BAR の resourceN) は root で
    pciio) cmd="sudo -n ./$t" ;;
    # capsmap (root が多くの uid を写したユーザーの namespace の setuid、ファイルの capability、chown) も ext4 で、root で
    capsmap) cmd="sudo -n ./$t $HOME" ;;
    # atime も ext4 (ホーム) と tmpfs (/tmp) で、root で (utimensat で決め、noatime などの tmpfs をマウントする)
    atime) cmd="sudo -n ./$t $HOME /tmp" ;;
    # cwdperm (cwd からの相対パスは cwd から先だけの許可で) も ext4 (ホーム) と tmpfs (/tmp) で、root で (nobody になる)
    cwdperm) cmd="sudo -n ./$t $HOME /tmp" ;;
    # ptrace も root で (nobody で init に ATTACH して EPERM を見る)
    ptrace | ptrace2) cmd="sudo -n ./$t" ;;
    # xattr (拡張属性) は ext4 (ホーム) で (手本の Linux の tmpfs には xattr がない)
    xattr) cmd="./$t $HOME" ;;
    # efivarfs は root で (UEFI の変数を作る・消す・chattr。UEFI から起動していなければ何もしない)
    efivarfs) cmd="sudo -n ./$t" ;;
    # fusefault と usersleep (FUSE のページやポインタで眠っているあいだに、ほかのスレッドが外す・もう一度入る)、usermount (特権の
    # ない人のマウント)、initctl (init の口)、stickylink (/tmp のリンク)、badhid (こわれた HID の descriptor) は root で
    leaks | nsloop | fusefault | fuseheld | fusekill | usermount | initctl | stickylink | badhid) cmd="sudo -n ./$t" ;;
    # crumbs は root で、ext4 (ホーム) に 300 MB のファイルを (メモリをこま切れにして、ページキャッシュを捨てる)
    crumbs) cmd="sudo -n ./$t $HOME" ;;
    # fscache は root で、ext4 (ホーム) に、ページキャッシュの表に入りきらない大きさのファイルを
    fscache) cmd="sudo -n ./$t $HOME" ;;
    # usersleep は、属性の ioctl と xattr も見るので ext4 (ホーム) で
    usersleep) cmd="sudo -n ./$t $HOME" ;;
    # uhid: /dev/uhid は root だけ
    uhid) cmd="sudo -n ./$t" ;;
    # nftables も root で (nft のパッケージがなければ何もしない。出すだけのテスト: 手本の Linux とくらべるのは外で)
    nftables | nftdeep | heldclose) cmd="sudo -n ./$t" ;;
    # nfteval も root で (hostfwd のポートがないので、外を一回りするものとホストのポートは 0: しない)
    nfteval) cmd="sudo -n ./$t /opt/c/bin/nft 0 0 0" ;;
    nfteval6) cmd="sudo -n ./$t" ;;
    # inet6net も root で (raw の ICMPv6。eth0 に SLAAC のアドレスができなければしくじり)
    inet6net) cmd="sudo -n ./$t" ;;
    # rtnl6 も root で (ip -6 addr / route を足して消す)
    rtnl6) cmd="sudo -n ./$t" ;;
    # dad6 も root で (ip -6 addr を足して DAD を見て消す)
    dad6) cmd="sudo -n ./$t" ;;
    # onlink6 も root で (ip -6 route add ... dev eth0 を足して消す)
    onlink6) cmd="sudo -n ./$t" ;;
    # kernwrite は /proc/sys と /sys と cgroup に書く (もとにもどす) ので root で
    kernwrite) cmd="sudo -n ./$t" ;;
    # sysctl6 も root で (/proc/sys/net/ipv6/conf を書いて、もとにもどす)
    sysctl6) cmd="sudo -n ./$t" ;;
    # rdnss6 も root で (raw の ICMPv6 で RS を送る)
    rdnss6) cmd="sudo -n ./$t" ;;
    # pivotroot と pivotns も root で (新しいマウントの namespace で tmpfs を重ねて pivot_root)。newmount (新しい mount の API) と
    # umountbusy (使っているマウントの umount)、opentreeattr、statmount、listns、chroot の chrootlink と fchroot も
    pivotroot | pivotns | newmount | umountbusy | mntcount | opentreeattr | statmount | listns | chrootlink | fchroot) cmd="sudo -n ./$t" ;;
    # pidfsxattr も root で (trusted.* の拡張属性)
    pidfsxattr) cmd="sudo -n ./$t" ;;
    # splicelock (1 つのパイプから何人かで splice) は ext4 (ホーム) と tmpfs で
    splicelock) cmd="./$t $HOME /tmp" ;;
    # pmtu6 も root で (raw の ICMPv6 で packet too big を作る)
    pmtu6) cmd="sudo -n ./$t" ;;
    # mldrep6 も root で (nftables の counter で MLD の報告を数える。nft がなければ skipped)
    mldrep6) cmd="sudo -n ./$t" ;;
    # frag6 も root で (raw の ICMPv6 で packet too big を作る)
    frag6) cmd="sudo -n ./$t" ;;
    # nftsk も root で (nft の決まりと、uid を変えた子)
    nftsk) cmd="sudo -n ./$t" ;;
    # ctnl も root で (conntrack-tools と nftables のパッケージがいる。なければ skipped)
    ctnl) cmd="sudo -n ./$t" ;;
    # ctev も root で (conntrack -E。conntrack-tools と nftables のパッケージがいる)
    ctev) cmd="sudo -n ./$t" ;;
    # audit も root で (AUDIT_SET で auditd になる。uid を変えた子)
    audit | auditdir | auditexec | auditpath | auditrules | dumpable | fsuid | loginuid) cmd="sudo -n ./$t" ;;
    # temp6 も root で (use_tempaddr を書き、raw の ICMPv6 で RS を送る)
    temp6) cmd="sudo -n ./$t" ;;
    # rtnladdr も root で (ip addr を足して消す)
    rtnladdr) cmd="sudo -n ./$t" ;;
    # ndsilence も root で (raw の ICMP。近所さがしの失敗を 6 秒見る)
    ndsilence) cmd="sudo -n ./$t" ;;
    # linux75 と openempty (マウント)、rtsched (実時間)、oomshare (cgroup の memory)、sud (kernel.syscall_user_dispatch を書く)、ipcuser と nestns (uid を写す) も root で
    linux75 | openempty | rtsched | oomshare | sud | ipcuser | nestns) cmd="sudo -n ./$t" ;;
    # manysort は ext4 (ホーム) で。root でも (65536 個の setgroups)
    manysort) cmd="sudo -n ./$t $HOME" ;;
    # cgcrowd も root で (cgroup を 4000 作る)
    cgcrowd) cmd="sudo -n ./$t" ;;
    # devkmsg も root で (カーネルのログに書く。/proc/sys/kernel の printk_devkmsg と dmesg_restrict)
    devkmsg) cmd="sudo -n ./$t" ;;
    # deleg は ext4 (ホーム) で (ロックなしの作る・消すの道もとめる)
    deleg) cmd="./$t $HOME" ;;
    # cachestat も ext4 (ホーム) で (tmpfs は /tmp で)
    cachestat) cmd="./$t $HOME" ;;
    # perf7 も root で (CPU ごとのイベント: paranoid が 0 より上なら CAP_PERFMON)。perf9 も (perf_event_max_sample_rate を書く)
    perf7 | perf9 | pmucpu | rdpmc) cmd="sudo -n ./$t" ;;
    *) cmd="./$t" ;;
    esac
    # pathcache は root でも (マウントと、ほかの人から引いたとき。ext4 はほかの人も通れる /var/tmp で)
    root=
    [ "$t" = pathcache ] && [ "$(id -u)" != 0 ] && root="sudo -n ./$t /tmp /var/tmp"
    [ "$t" = statc ] && [ "$(id -u)" != 0 ] && root="sudo -n ./$t /var/tmp /tmp"
    [ "$t" = bigtree ] && [ "$(id -u)" != 0 ] && root="sudo -n ./$t /var/tmp"
    # tmpfs でも
    [ "$t" = openrace ] && root="./$t /tmp 3"
    [ "$t" = eofzero ] && root="./$t /tmp 3"
    [ "$t" = closefast ] && root="./$t /tmp 3"
    [ "$t" = mapmix ] && root="./$t /tmp"
    [ "$t" = togglerace ] && root="./$t /tmp 5"
    # procsys の fs.pipe-max-size と vm.memfd_noexec は root で (書いて、もとに戻す)
    [ "$t" = procsys ] && [ "$(id -u)" != 0 ] && root="sudo -n ./$t"
    # rseq は、番地 0 への頼みだけ root で
    [ "$t" = rseq ] && root="sudo -n ./$t null"
    # 時間切れ (300 秒) のまぎわに、まだ動いているそのテストのスレッドの様子 (/proc/ai/threads: 状態、システムコール、
    # 待っているもの) を残す。まれにしか止まらないものも、止まったときのわけが見える
    rm -f "$t.hang" "$t.dog"
    ( sleep 290 & echo $! > "$t.dog"; wait $! && grep "\"name\":\"$t\"" /proc/ai/threads > "$t.hang" 2>/dev/null ) &
    # (sudo のものは、timeout も root で: root になったものは、ほかの人には殺せない)
    case $cmd in "sudo -n "*) cmd="sudo -n timeout 300 ${cmd#sudo -n }" ;; *) cmd="timeout 300 $cmd" ;; esac
    began=$(date +%s)
    if $cmd > "$t.out" 2>&1 && { [ -z "$root" ] || sudo -n timeout 300 ${root#sudo -n } >> "$t.out" 2>&1; }; then
      echo "ok $t"
      # 通っても見せたいもの
      grep '^#! ' "$t.out" | sed 's/^/  /'
    else
      echo "FAIL $t (status $?):"
      # 終わりの 15 行と、それより前の FAIL の行と、思ったものとちがう行 (<- want)
      head -n -15 "$t.out" | grep -e FAIL -e '<- want' | head -20 | sed 's/^/  /'
      tail -15 "$t.out" | sed 's/^/  /'
      [ -s "$t.hang" ] && head -40 "$t.hang" | sed 's/^/  hang: /'
      fail=$((fail + 1))
    fi
    kill "$(cat "$t.dog" 2>/dev/null)" 2>/dev/null
    took=$(($(date +%s) - began))
    [ $took -lt 10 ] || slow="$slow $t $took"
  done
  # 10 秒より長くかかったもの (名前 秒): CI の時間切れに近づいたときに、どれをみじかくするか
  [ -z "$slow" ] || echo "slow:$slow"
  echo "ctests: $fail failed"
  [ "$fail" = 0 ]
  ;;
*)
  echo "usage: test/vm-ctests.sh build [CC] | run" >&2
  exit 2
  ;;
esac
