# 客户端 WinFsp 挂载冒烟测试（在已挂载盘符或目录挂载点的 Windows 机器上运行）
# 用法：pwsh -NoProfile -File tests\smoke-client.ps1 -DriveLetter S
#   或目录挂载：pwsh -NoProfile -File tests\smoke-client.ps1 -MountDir 'C:\CloudLadder'
param(
    [string]$DriveLetter = 'S',
    [string]$MountDir = ''
)

$ErrorActionPreference = 'Continue'
$isDirMount = -not [string]::IsNullOrWhiteSpace($MountDir)
$root = if ($isDirMount) { $MountDir.TrimEnd('\') } else { "${DriveLetter}:\" }
$base = Join-Path $root 'm1test'
$results = New-Object System.Collections.Generic.List[string]
function Step($name, [scriptblock]$sb) {
    try {
        $r = & $sb
        $script:results.Add("PASS  $name" + $(if ($r) { "  => $r" } else { '' }))
    } catch {
        $script:results.Add("FAIL  $name  => " + $_.Exception.Message)
    }
}

if (Test-Path $base) { Remove-Item $base -Recurse -Force -ErrorAction SilentlyContinue }

Step 'root-list' { (Get-ChildItem $root -Force | ForEach-Object Name) -join ',' }

Step 'mkdir-nested' {
    New-Item -ItemType Directory -Path "$base\a\b\c" -Force | Out-Null
    (Test-Path "$base\a\b\c") -eq $true
}

Step 'write-read-small' {
    Set-Content -Path "$base\a\hello.txt" -Value 'hello winfsp webdav' -NoNewline -Encoding ascii
    (Get-Content -Path "$base\a\hello.txt" -Raw) -eq 'hello winfsp webdav'
}

Step 'create-zero-byte' {
    [IO.File]::WriteAllBytes("$base\a\zero.bin", [byte[]]@())
    (Get-Item "$base\a\zero.bin").Length -eq 0
}

Step 'write-read-2mb-binary' {
    $bytes = New-Object byte[] (2 * 1024 * 1024)
    [System.Random]::new(42).NextBytes($bytes)
    [IO.File]::WriteAllBytes("$base\a\big.bin", $bytes)
    $back = [IO.File]::ReadAllBytes("$base\a\big.bin")
    $h1 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
    $h2 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($back))
    "len=$($back.Length) shaMatch=$($h1 -eq $h2)"
}

Step 'write-read-10mb-chunked' {
    # 超过 8 MiB 阈值：走分块上传会话；读取按 1 MiB 块 Range 懒加载
    $size = 10 * 1024 * 1024
    $bytes = New-Object byte[] $size
    [System.Random]::new(99).NextBytes($bytes)
    [IO.File]::WriteAllBytes("$base\a\big10m.bin", $bytes)
    $back = [IO.File]::ReadAllBytes("$base\a\big10m.bin")
    if ($back.Length -ne $size) { throw "length=$($back.Length)" }
    $h1 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
    $h2 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($back))
    if ($h1 -ne $h2) { throw "sha mismatch" }
    "len=$($back.Length) shaMatch=True"
}

Step 'modify-existing-large-file' {
    # 打开已有大文件后只改中间 64 字节：未修改块应保持原内容
    $p = "$base\a\big10m.bin"
    $orig = [IO.File]::ReadAllBytes($p)
    $offset = 5000000
    $patch = New-Object byte[] 64
    [System.Random]::new(7).NextBytes($patch)
    $fs = [IO.File]::Open($p, 'Open', 'ReadWrite', 'None')
    try {
        $fs.Seek($offset, 'Begin') | Out-Null
        $fs.Write($patch, 0, $patch.Length)
    } finally { $fs.Close() }
    [Array]::Copy($patch, 0, $orig, $offset, $patch.Length)
    $back = [IO.File]::ReadAllBytes($p)
    if ($back.Length -ne $orig.Length) { throw "length=$($back.Length)" }
    $h1 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($orig))
    $h2 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($back))
    if ($h1 -ne $h2) { throw "sha mismatch" }
    "offset=$offset len=$($back.Length) shaMatch=True"
}

Step 'create-empty-dir' {
    New-Item -ItemType Directory -Path "$base\empty" | Out-Null
    (Get-ChildItem "$base\empty" -Force | Measure-Object).Count -eq 0
}

Step 'rename-file' {
    Rename-Item "$base\a\hello.txt" 'renamed.txt'
    (Test-Path "$base\a\renamed.txt") -and -not (Test-Path "$base\a\hello.txt")
}

Step 'rename-dir' {
    Rename-Item "$base\a\b" 'b2'
    (Test-Path "$base\a\b2\c") -and -not (Test-Path "$base\a\b")
}

Step 'move-file-across-dir' {
    Move-Item "$base\a\renamed.txt" "$base\a\b2\c\moved.txt"
    (Get-Content "$base\a\b2\c\moved.txt" -Raw) -eq 'hello winfsp webdav'
}

Step 'copy-from-local-to-drive' {
    $src = Join-Path $env:TEMP 'm1-local-src.txt'
    [IO.File]::WriteAllText($src, ('abc123' * 1000))
    Copy-Item $src "$base\a\copied.txt"
    (Get-FileHash $src).Hash -eq (Get-FileHash "$base\a\copied.txt").Hash
}

Step 'copy-from-drive-to-local' {
    $dst = Join-Path $env:TEMP 'm1-local-dst.txt'
    Copy-Item "$base\a\big.bin" $dst
    (Get-FileHash "$base\a\big.bin").Hash -eq (Get-FileHash $dst).Hash
}

Step 'case-insensitive-open' {
    (Get-Content "$base\A\B2\C\MOVED.TXT" -Raw) -eq 'hello winfsp webdav'
}

Step 'office-like-open-write-close-rename' {
    $p = "$base\a\office.tmp"
    $fs = [IO.File]::Create($p)
    $data = [Text.Encoding]::UTF8.GetBytes('v1 office content')
    $fs.Write($data, 0, $data.Length)
    $fs.Close()
    # 二次以写模式打开（截断）+ 写入，模拟 Office 保存
    $fs = [IO.File]::Open($p, 'Create', 'ReadWrite', 'None')
    $data2 = [Text.Encoding]::UTF8.GetBytes('v2 word document body ' + ('z' * 50000))
    $fs.Write($data2, 0, $data2.Length)
    $fs.Close()
    Move-Item $p "$base\a\office.docx" -Force
    (Get-Item "$base\a\office.docx").Length -eq $data2.Length
}

Step 'overwrite-existing-via-stream' {
    [IO.File]::WriteAllText("$base\a\office.docx", 'after overwrite 123')
    (Get-Content "$base\a\office.docx" -Raw) -eq 'after overwrite 123'
}

Step 'unicode-and-space-name' {
    $name = "中文 文件 测试.txt"
    [IO.File]::WriteAllText("$base\a\$name", 'unicode ok')
    (Get-Content -LiteralPath "$base\a\$name" -Raw) -eq 'unicode ok'
}

Step 'delete-file' {
    Remove-Item "$base\a\copied.txt"
    -not (Test-Path "$base\a\copied.txt")
}

Step 'delete-empty-dir' {
    Remove-Item "$base\empty"
    -not (Test-Path "$base\empty")
}

Step 'delete-nonempty-dir-recursive' {
    Remove-Item "$base\a" -Recurse -Force
    -not (Test-Path "$base\a")
}

Step 'delete-root-test-dir' {
    Remove-Item $base -Recurse -Force
    -not (Test-Path $base)
}

Step 'volume-info' {
    if ($isDirMount) {
        $v = Get-PSDrive -Name ($MountDir.Substring(0,1))
        "used=$($v.Used) free=$($v.Free) (host-volume)"
    } else {
        $v = Get-PSDrive $DriveLetter
        "used=$($v.Used) free=$($v.Free)"
    }
}

Step 'volume-name' {
    if ($isDirMount) {
        "dir-mount（目录挂载，卷信息归属宿主卷，跳过盘符查询）"
    } else {
        $vol = Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='${DriveLetter}:'"
        "label=[$($vol.VolumeName)] fs=[$($vol.FileSystem)]"
    }
}

$results | ForEach-Object { Write-Output $_ }
if ($results | Where-Object { $_ -like 'FAIL*' }) { exit 1 }
