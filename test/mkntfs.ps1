# test/badntfs.py の像を作る: Windows で、小さな VHD (固定の大きさ: 生の像と、終わりの 512 バイト) を NTFS でフォーマットして、
# いろいろなファイルを入れ、Windows から見た名前、大きさ、sha256、日時の表を書く。管理者の PowerShell で
#   .\mkntfs.ps1 OUT.vhd OUT.tsv [-MB 100] [-Unit 4096] [-LargeRecord] [-Many 260] [-Big 200003] [-Text 500001]
# test/ntfs.img.xz は、これを python3 test/badntfs.py --pack OUT.vhd test/ntfs.img.xz で (作った機械の番号を消して) 固めたもの
param([Parameter(Mandatory)]$Vhd, [Parameter(Mandatory)]$Tsv, $MB = 100, $Unit = 4096, [switch]$LargeRecord, $Many = 260, $Big = 200003, $Text = 500001)
$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'
if (Test-Path $Vhd) { throw "$Vhd is there" }
$Root = "$Vhd.mnt"; [void][IO.Directory]::CreateDirectory($Root)
Set-Content -Encoding ASCII "$Vhd.txt" "create vdisk file=`"$Vhd`" maximum=$MB type=fixed"
diskpart /s "$Vhd.txt" | Out-Null; Remove-Item "$Vhd.txt"
$Disk = Mount-DiskImage -ImagePath $Vhd -StorageType VHD -Access ReadWrite -NoDriveLetter -PassThru | Get-DiskImage | Get-Disk
if ($Disk.BusType -notmatch 'Virtual') { throw 'not the virtual disk' }
Initialize-Disk -Number $Disk.Number -PartitionStyle GPT
[void](New-Partition -DiskNumber $Disk.Number -UseMaximumSize)
$Part = Get-Partition -DiskNumber $Disk.Number | ? Type -eq Basic
$Format = @{ FileSystem = 'NTFS'; NewFileSystemLabel = 'BADNTFS'; AllocationUnitSize = $Unit; Confirm = $false }
if ($LargeRecord) { $Format.UseLargeFRS = $true }
[void]($Part | Format-Volume @Format)
Add-PartitionAccessPath -DiskNumber $Disk.Number -PartitionNumber $Part.PartitionNumber -AccessPath $Root
fsutil 8dot3name set $Root 0 | Out-Null

$Base = New-Object byte[] 32768; (New-Object Random 77).NextBytes($Base)
# 同じでたらめをくり返し、4096 バイトごとに種と番号を: NTFS の圧縮 (4096 バイトまでしかもどらない) は効かず、xz は効く
function Noise($n, $seed) {
    $b = New-Object byte[] $n
    for ($o = 0; $o -lt $n; $o += 32768) { [Array]::Copy($Base, 0, $b, $o, [Math]::Min(32768, $n - $o)) }
    for ($o = 0; $o + 8 -lt $n; $o += 4096) { $b[$o] = $seed; $b[$o + 1] = ($o -shr 12) -band 255; $b[$o + 2] = $o -shr 20 }
    , $b
}
function Words($n) {
    $s = New-Object Text.StringBuilder
    for ($i = 0; $s.Length -lt $n; $i++) { [void]$s.Append("line $i of a file that packs well, "); if ($i % 7 -eq 0) { [void]$s.Append([char](65 + $i % 26), 40) } }
    , [Text.Encoding]::ASCII.GetBytes($s.ToString().Substring(0, $n))
}
function Put($name, $bytes) { [IO.File]::WriteAllBytes("$Root\$name", $bytes) }
function Folder($name) { [void][IO.Directory]::CreateDirectory("$Root\$name") }

Put 'empty' (New-Object byte[] 0)
Put 'hello.txt' ([Text.Encoding]::ASCII.GetBytes("hello ntfs`n"))
$Kana = -join [char[]](0x65E5, 0x672C, 0x8A9E, 0x306E, 0x540D, 0x524D)
Put "$Kana.txt" (Words 700)
Put "emoji $([char]::ConvertFromUtf32(0x1F600)).txt" (Words 100)
Put 'big.bin' (Noise $Big 1); Put 'edge4096' (Noise 4096 2); Put 'edge4097' (Noise 4097 3); Put 'pieces.bin' (Noise 1310720 5)
Folder 'Program Files Long Name'; Put 'Program Files Long Name\in.txt' (Words 50)
# 木が深くなる数の名前と、深いディレクトリ
Folder 'many'; foreach ($i in 1..$Many) { Put "many\file number $('{0:d5}' -f $i).txt" ([Text.Encoding]::ASCII.GetBytes("n$i")) }
$Deep = 'deep'; foreach ($i in 1..30) { $Deep += "\d$i" }; Folder $Deep; Put "$Deep\bottom.txt" (Words 5000)
# 圧縮 (4 KiB より大きいクラスタではできない): そのまま、詰めた、0 だけ、のまとまりがまざったものも
if ($Unit -le 4096) {
    Folder 'packed'; compact /c "$Root\packed" | Out-Null
    Put 'packed\text.txt' (Words $Text); Put 'packed\random.bin' (Noise 300000 6); Put 'packed\small.txt' (Words 300); Put 'packed\zero.bin' (New-Object byte[] 1000000)
    Put 'packed\mixed.bin' ([byte[]]((Noise 65536 7) + (Words 65536) + (New-Object byte[] 65536) + (Words 40000) + (Noise 30000 8)))
}
# すきま: 3 GB の中の 3 か所だけ。中身とすきまがかわるがわる (場所の並びが長くなる)
function Sparse($name, $at, $n) {
    [IO.File]::Create("$Root\$name").Close(); fsutil sparse setflag "$Root\$name" | Out-Null
    $b = Noise 10000 9; $f = [IO.File]::OpenWrite("$Root\$name")
    foreach ($o in $at) { [void]$f.Seek($o, 0); $f.Write($b, 0, $n); $f.Flush($true) }
    $f.Close()
}
Sparse 'sparse.bin' (0, 100000000, 3000000000) 10000
Sparse 'stripes.bin' (0..159 | % { [int64]$_ * 131079 }) 100
# はじめだけ書いた: のこりは、とってあるだけで書いていない (valid より先)
$f = [IO.File]::Create("$Root\unwritten.bin"); $f.SetLength(3000000); $f.Write((Noise 5000 10), 0, 5000); $f.Close()
# リンク、名前つきの中身、印、大文字と小文字、compact /exe
[void](New-Item -ItemType HardLink -Path "$Root\hard2" -Target "$Root\hello.txt")
Set-Content -Path "$Root\hello.txt" -Stream other -Value 'a second stream'
Push-Location $Root
cmd /c mklink 'rel.lnk' 'Program Files Long Name\in.txt' | Out-Null; cmd /c mklink /d 'dir.lnk' 'deep\d1' | Out-Null
cmd /c mklink 'abs.lnk' 'C:\Windows\win.ini' | Out-Null; cmd /c mklink /j 'deep\d1\junction' 'C:\many' | Out-Null
Pop-Location
Put 'readonly.txt' (Words 60); attrib +r "$Root\readonly.txt"; Put 'hidden.txt' (Words 60); attrib +h "$Root\hidden.txt"
Folder 'cased'; fsutil file setCaseSensitiveInfo "$Root\cased" enable | Out-Null
Put 'cased\Name.txt' (Words 11); Put 'cased\name.txt' (Words 22); Put 'cased\NAME.TXT' (Words 33)
Put 'wof.txt' (Words 200000); compact /c /exe:xpress4k "$Root\wof.txt" | Out-Null
[IO.File]::SetLastWriteTimeUtc("$Root\hello.txt", [DateTime]::new(2024, 2, 29, 12, 34, 56, 789, 'Utc'))

# Windows から見た中身: 種類、大きさ、sha256、1970 年からの 100 ns、名前
$List = New-Object Collections.Generic.List[string]; $Todo = New-Object Collections.Generic.Stack[string]; $Todo.Push($Root)
while ($Todo.Count) {
    foreach ($i in (New-Object IO.DirectoryInfo $Todo.Pop()).EnumerateFileSystemInfos()) {
        $name = $i.FullName.Substring($Root.Length + 1).Replace('\', '/')
        if ($name -match '^(System Volume Information|\$RECYCLE)') { continue }
        # 一覧の日時は古いことがあるので、ファイルに聞く
        $time = [IO.File]::GetLastWriteTimeUtc($i.FullName).Ticks - 621355968000000000
        if ($i.Attributes -band [IO.FileAttributes]::ReparsePoint) { $List.Add("l`t0`t-`t-`t$name"); continue }
        if ($i -is [IO.DirectoryInfo]) { $List.Add("d`t0`t-`t$time`t$name"); $Todo.Push($i.FullName); continue }
        $sum = 'big'
        if ($i.Length -lt 1GB) {
            $f = [IO.File]::OpenRead($i.FullName)
            $sum = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($f)).Replace('-', '').ToLower(); $f.Close()
        }
        $List.Add("f`t$($i.Length)`t$sum`t$time`t$name")
    }
}
[IO.File]::WriteAllLines($Tsv, $List)
Remove-PartitionAccessPath -DiskNumber $Disk.Number -PartitionNumber $Part.PartitionNumber -AccessPath $Root
[void](Dismount-DiskImage -ImagePath $Vhd); [IO.Directory]::Delete($Root)
"${Vhd}: $($List.Count) names"
