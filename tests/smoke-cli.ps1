#requires -Version 7.0
<#
通云梯 CLI 客户端（clients/cli，cld-cli）真实 HTTP 端到端冒烟。

覆盖：登录/设备令牌、文件增删改查、小文件上传、分块上传与跨进程续传、
历史版本与恢复、回收站恢复/覆盖冲突/彻底删除、共享链接（提取码/撤销）、
用量、设备令牌创建/吊销、变更日志、sync pull 全量与增量（put/delete/mkdir/move、
--full --delete、--dry-run）、退出吊销令牌。

用法（在仓库根目录执行，需先构建 dist/cld-server.exe 与 dist/cld-cli.exe）：
  pwsh -NoProfile -File tests/smoke-cli.ps1
  pwsh -NoProfile -File tests/smoke-cli.ps1 -ServerExe path/to/cld-server.exe -CliExe path/to/cld-cli.exe
#>
param(
    [string]$ServerExe = '',
    [string]$CliExe = ''
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$RepoRoot = Split-Path -Parent $PSScriptRoot
if (-not $ServerExe) { $ServerExe = Join-Path $RepoRoot 'dist/cld-server.exe' }
if (-not $CliExe) { $CliExe = Join-Path $RepoRoot 'dist/cld-cli.exe' }
$ServerExe = [System.IO.Path]::GetFullPath($ServerExe)
$CliExe = [System.IO.Path]::GetFullPath($CliExe)
if (-not (Test-Path $ServerExe)) { throw "找不到服务端可执行文件：$ServerExe（先执行 bash scripts/build.sh 或构建 server）" }
if (-not (Test-Path $CliExe)) { throw "找不到 CLI 可执行文件：$CliExe（先执行 bash scripts/build.sh 或构建 clients/cli）" }

$script:checks = 0
function Assert-True {
    param([bool]$Condition, [string]$Name)
    if (-not $Condition) { throw "断言失败：$Name" }
    $script:checks++
    Write-Host "  [OK] $Name"
}

# 隔离环境：临时目录、配置目录、空闲端口
$TmpRoot = Join-Path $RepoRoot 'tmpshare'
New-Item -ItemType Directory -Force -Path $TmpRoot | Out-Null
$WorkDir = Join-Path $TmpRoot ("cli-smoke-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$ShareDir = Join-Path $WorkDir 'share'
$DataDir = Join-Path $WorkDir 'cld-data'
$DbFile = Join-Path $WorkDir 'server.sqlite'
$LogFile = Join-Path $WorkDir 'server.log'
$CfgDir = Join-Path $WorkDir 'cfg'
$LocalDir = Join-Path $WorkDir 'local'
New-Item -ItemType Directory -Force -Path $ShareDir, $DataDir, $CfgDir, $LocalDir | Out-Null

$listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
$listener.Start()
$Port = $listener.LocalEndpoint.Port
$listener.Stop()
$Base = "http://127.0.0.1:$Port"
$ApiBase = "$Base/.cld/api"

$savedEnv = @{}
foreach ($name in @('CLD_CLI_CONFIG_DIR', 'CLD_SERVER', 'CLD_TOKEN', 'CLD_USERNAME', 'CLD_PASSWORD')) {
    $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name)
}
$env:CLD_CLI_CONFIG_DIR = $CfgDir
foreach ($name in @('CLD_SERVER', 'CLD_TOKEN', 'CLD_USERNAME', 'CLD_PASSWORD')) {
    [Environment]::SetEnvironmentVariable($name, $null)
}

$proc = $null

function Run-Cli {
    param([string[]]$CliArgs, [switch]$AllowFail)
    $lines = & $CliExe @CliArgs 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    $text = ($lines -join "`n")
    if (-not $AllowFail -and $code -ne 0) {
        throw "CLI 失败（exit $code）：cld-cli $($CliArgs -join ' ')`n$text"
    }
    [pscustomobject]@{ Code = $code; Output = $text }
}

function Api-Request {
    param([string]$Method, [string]$Path, $Body = $null, [hashtable]$Headers = @{})
    $params = @{
        Method = $Method
        Uri = "$ApiBase$Path"
        Headers = $Headers
        SkipHttpErrorCheck = $true
        TimeoutSec = 15
    }
    if ($null -ne $Body) {
        $params.ContentType = 'application/json'
        $params.Body = ($Body | ConvertTo-Json -Depth 10 -Compress)
    }
    $resp = Invoke-WebRequest @params
    $json = $null
    if ($resp.Content) {
        try { $json = $resp.Content | ConvertFrom-Json } catch { }
    }
    [pscustomobject]@{ Status = [int]$resp.StatusCode; Json = $json; Content = $resp.Content }
}

function New-TestFile {
    param([string]$Path, [string]$Text)
    [System.IO.File]::WriteAllText($Path, $Text, [System.Text.UTF8Encoding]::new($false))
}

function New-BinaryFile {
    param([string]$Path, [int]$Seed, [int]$Size)
    $bytes = [byte[]]::new($Size)
    for ($i = 0; $i -lt $Size; $i++) { $bytes[$i] = [byte](($i * 37 + $Seed) % 256) }
    [System.IO.File]::WriteAllBytes($Path, $bytes)
}

try {
    Write-Host "== 启动服务端（端口 $Port）=="
    $proc = Start-Process -FilePath $ServerExe `
        -ArgumentList @($ShareDir, '-b', '127.0.0.1', '-p', "$Port", '--admin-password', 'admin123', '--db', $DbFile, '--log-file', $LogFile, '--data-dir', $DataDir) `
        -WorkingDirectory $WorkDir -PassThru -WindowStyle Hidden
    $ready = $false
    for ($i = 0; $i -lt 75; $i++) {
        if ($proc.HasExited) { break }
        try {
            $h = Invoke-RestMethod -Uri "$Base/.cld/health" -TimeoutSec 1
            if ($h.status -eq 'OK') { $ready = $true; break }
        } catch { }
        Start-Sleep -Milliseconds 200
    }
    if (-not $ready) {
        $logText = if (Test-Path $LogFile) { Get-Content $LogFile -Raw } else { '(无日志)' }
        throw "服务端未就绪（端口 $Port）`n$logText"
    }
    Assert-True $true '服务端启动且健康检查通过'

    # ---------------- 登录 / 设备令牌 ----------------
    Write-Host "== 登录与身份 =="
    $r = Run-Cli -CliArgs @('login', $Base, '--username', 'admin', '--password', 'admin123', '--device-name', 'smoke-cli')
    Assert-True ($r.Output -match '已登录') 'login 成功'
    $cfgPath = Join-Path $CfgDir 'config.json'
    Assert-True (Test-Path $cfgPath) '生成 config.json'
    $cfg = Get-Content $cfgPath -Raw | ConvertFrom-Json
    Assert-True ($cfg.token.StartsWith('cld_')) '保存的是设备令牌（cld_ 前缀）'
    Assert-True ($cfg.device_id.Length -gt 0 -and $cfg.username -eq 'admin') '配置含 device_id 与用户名'
    Assert-True (-not ($cfg.PSObject.Properties.Name -contains 'password')) '配置不保存密码'

    $r = Run-Cli -CliArgs @('login', $Base, '--username', 'admin', '--password', 'wrong-password') -AllowFail
    Assert-True ($r.Code -ne 0 -and $r.Output -match '用户名或密码错误') '错误密码登录失败'

    $r = Run-Cli -CliArgs @('--json', 'whoami')
    $me = $r.Output | ConvertFrom-Json
    Assert-True ($me.username -eq 'admin' -and $me.is_admin -eq $true) 'whoami 返回管理员身份'

    $token = $cfg.token
    $authHeaders = @{ Authorization = "Bearer $token" }

    # ---------------- 文件基础操作 ----------------
    Write-Host "== 文件基础操作 =="
    $r = Run-Cli -CliArgs @('mkdir', '/cli-test')
    Assert-True ($r.Output -match '/cli-test') 'mkdir 成功'
    $r = Run-Cli -CliArgs @('mkdir', '/cli-test') -AllowFail
    Assert-True ($r.Code -ne 0 -and $r.Output -match '已存在') '重复 mkdir 报冲突'
    $r = Run-Cli -CliArgs @('--json', 'ls', '/')
    $rootListing = $r.Output | ConvertFrom-Json
    Assert-True (@($rootListing.items | Where-Object { $_.name -eq 'cli-test' }).Count -eq 1) 'ls 根目录看到 cli-test'

    $smallLocal = Join-Path $LocalDir 'small.txt'
    $smallText = "hello 通云梯 cli`n"
    New-TestFile $smallLocal $smallText
    $r = Run-Cli -CliArgs @('put', $smallLocal, '/cli-test/small.txt')
    Assert-True ($r.Output -match '上传完成') '小文件 put 成功'
    $r = Run-Cli -CliArgs @('--json', 'ls', '/cli-test')
    $listing = $r.Output | ConvertFrom-Json
    $item = @($listing.items | Where-Object { $_.name -eq 'small.txt' })
    Assert-True ($item.Count -eq 1 -and $item[0].size -eq [System.Text.Encoding]::UTF8.GetByteCount($smallText)) 'ls 反映小文件大小'

    $smallOut = Join-Path $LocalDir 'small.out'
    $r = Run-Cli -CliArgs @('get', '/cli-test/small.txt', $smallOut)
    Assert-True ($r.Output -match '已下载' -and (Get-Content $smallOut -Raw) -eq $smallText) 'get 下载内容一致'
    $r = Run-Cli -CliArgs @('get', '/cli-test/small.txt', '-')
    Assert-True ($r.Output -eq $smallText.TrimEnd("`r", "`n")) 'get 到标准输出内容一致'

    # put 到已存在目录时自动拼文件名
    $small2 = Join-Path $LocalDir 'small2.txt'
    New-TestFile $small2 'second'
    $r = Run-Cli -CliArgs @('put', $small2, '/cli-test')
    Assert-True ($r.Output -match '/cli-test/small2\.txt') 'put 到目录自动拼接文件名'

    $r = Run-Cli -CliArgs @('mv', '/cli-test/small2.txt', '/cli-test/renamed.txt')
    Assert-True ($r.Output -match 'renamed\.txt') 'mv 重命名成功'
    $r = Run-Cli -CliArgs @('--json', 'ls', '/cli-test')
    $names = @(($r.Output | ConvertFrom-Json).items | ForEach-Object { $_.name })
    Assert-True (($names -contains 'renamed.txt') -and -not ($names -contains 'small2.txt')) 'mv 后目录列表更新'

    # ---------------- 历史版本 ----------------
    Write-Host "== 历史版本 =="
    New-TestFile $smallLocal "hello version 2`n"
    $r = Run-Cli -CliArgs @('put', $smallLocal, '/cli-test/small.txt')
    $r = Run-Cli -CliArgs @('--json', 'versions', 'list', '/cli-test/small.txt')
    $versions = $r.Output | ConvertFrom-Json
    Assert-True ($versions.total -ge 1 -and @($versions.items | Where-Object { $_.version -eq 1 }).Count -eq 1) '覆盖写入产生历史版本 v1'
    $r = Run-Cli -CliArgs @('versions', 'restore', '/cli-test/small.txt', '1')
    Assert-True ($r.Output -match '已恢复') 'versions restore 成功'
    $restored = Join-Path $LocalDir 'restored.txt'
    $null = Run-Cli -CliArgs @('get', '/cli-test/small.txt', $restored)
    Assert-True ((Get-Content $restored -Raw) -eq $smallText) '恢复后内容回到 v1'
    $r = Run-Cli -CliArgs @('--json', 'versions', 'list', '/cli-test/small.txt')
    Assert-True (($r.Output | ConvertFrom-Json).total -ge 2) '恢复前内容保留为新版本'

    # ---------------- 分块上传与续传 ----------------
    Write-Host "== 分块上传与续传 =="
    $bigLocal = Join-Path $LocalDir 'big.bin'
    New-BinaryFile $bigLocal 11 300000
    $bigHash = (Get-FileHash $bigLocal -Algorithm SHA256).Hash
    $r = Run-Cli -CliArgs @('put', $bigLocal, '/cli-test/big.bin', '--chunk-size', '64k')
    Assert-True ($r.Output -match '分 5 片') '分块上传 300000 字节 / 64KiB = 5 片'
    $bigOut = Join-Path $LocalDir 'big.out'
    $null = Run-Cli -CliArgs @('get', '/cli-test/big.bin', $bigOut)
    Assert-True ((Get-FileHash $bigOut -Algorithm SHA256).Hash -eq $bigHash) '分块上传后下载内容 SHA256 一致'

    # 续传：先用 API 预建会话并上传前 2 片，再用 CLI --resume 完成剩余分片
    $big2Local = Join-Path $LocalDir 'big2.bin'
    New-BinaryFile $big2Local 29 300000
    $big2Hash = (Get-FileHash $big2Local -Algorithm SHA256).Hash
    $big2Bytes = [System.IO.File]::ReadAllBytes($big2Local)
    $sessionResp = Api-Request -Method Post -Path '/uploads' -Headers $authHeaders -Body @{
        path = '/cli-test/big2.bin'; total_size = 300000; chunk_size = 65536
    }
    Assert-True ($sessionResp.Status -eq 200 -and $sessionResp.Json.code -eq 0) '预建分块上传会话成功'
    $uploadId = $sessionResp.Json.data.id
    Assert-True ($sessionResp.Json.data.chunk_count -eq 5) '预建会话共 5 片'
    foreach ($idx in 0, 1) {
        $offset = $idx * 65536
        $chunk = [byte[]]::new(65536)
        [Array]::Copy($big2Bytes, $offset, $chunk, 0, 65536)
        $resp = Invoke-WebRequest -Method Put -Uri "$ApiBase/uploads/$uploadId/chunks/$idx" `
            -Headers $authHeaders -ContentType 'application/octet-stream' -Body $chunk -SkipHttpErrorCheck
        Assert-True ([int]$resp.StatusCode -eq 200) "预先上传分片 $idx 成功"
    }
    $r = Run-Cli -CliArgs @('put', $big2Local, '/cli-test/big2.bin', '--chunk-size', '64k', '--resume')
    Assert-True (($r.Output -match '续传') -and ($r.Output -match '跳过已上传 2 片')) 'CLI 按 --resume 续传并跳过已上传 2 片'
    $big2Out = Join-Path $LocalDir 'big2.out'
    $null = Run-Cli -CliArgs @('get', '/cli-test/big2.bin', $big2Out)
    Assert-True ((Get-FileHash $big2Out -Algorithm SHA256).Hash -eq $big2Hash) '续传完成后文件 SHA256 一致'
    $r = Run-Cli -CliArgs @('--json', 'uploads', 'list')
    Assert-True (@(($r.Output | ConvertFrom-Json).items | Where-Object { $_.id -eq $uploadId }).Count -eq 0) '完成后会话不再出现在未完成列表'

    # ---------------- 回收站 ----------------
    Write-Host "== 回收站 =="
    $r = Run-Cli -CliArgs @('rm', '/cli-test/small.txt')
    Assert-True ($r.Output -match '回收站') 'rm 移入回收站'
    $r = Run-Cli -CliArgs @('--json', 'recycle', 'list')
    $trash = $r.Output | ConvertFrom-Json
    $trashItem = @($trash.items | Where-Object { $_.orig_path -eq '/cli-test/small.txt' })
    Assert-True ($trashItem.Count -eq 1) '回收站列表包含被删文件'
    $trashId = $trashItem[0].id
    New-TestFile $small2 'conflict file'
    $null = Run-Cli -CliArgs @('put', $small2, '/cli-test/small.txt')
    $r = Run-Cli -CliArgs @('recycle', 'restore', $trashId) -AllowFail
    Assert-True ($r.Code -ne 0 -and $r.Output -match '已存在') '原位置有同名文件时恢复冲突（409）'
    $r = Run-Cli -CliArgs @('recycle', 'restore', $trashId, '--overwrite')
    Assert-True ($r.Output -match '已从回收站恢复') '--overwrite 覆盖恢复成功'
    $checkBack = Join-Path $LocalDir 'check-back.txt'
    $null = Run-Cli -CliArgs @('get', '/cli-test/small.txt', $checkBack)
    Assert-True ((Get-Content $checkBack -Raw) -eq $smallText) '覆盖恢复后内容为回收站中的旧内容'

    $null = Run-Cli -CliArgs @('rm', '/cli-test/small.txt')
    $r = Run-Cli -CliArgs @('--json', 'recycle', 'list')
    $trashItem2 = @((($r.Output | ConvertFrom-Json).items) | Where-Object { $_.orig_path -eq '/cli-test/small.txt' })
    Assert-True ($trashItem2.Count -ge 1) '再次删除后回收站有新条目'
    $r = Run-Cli -CliArgs @('recycle', 'purge', $trashItem2[0].id)
    Assert-True ($r.Output -match '彻底删除') 'recycle purge 成功'
    $r = Run-Cli -CliArgs @('--json', 'recycle', 'list')
    Assert-True (@((($r.Output | ConvertFrom-Json).items) | Where-Object { $_.id -eq $trashItem2[0].id }).Count -eq 0) '彻底删除后条目消失'

    # ---------------- 共享链接 ----------------
    Write-Host "== 共享链接 =="
    $shareLocal = Join-Path $LocalDir 'share.txt'
    New-TestFile $shareLocal 'share-body'
    $null = Run-Cli -CliArgs @('put', $shareLocal, '/cli-test/share.txt')
    $r = Run-Cli -CliArgs @('--json', 'share', 'create', '/cli-test/share.txt', '--perm', 'ro', '--password', 's3cret', '--expires-days', '1', '--max-downloads', '3')
    $share = $r.Output | ConvertFrom-Json
    Assert-True ($share.token.Length -gt 10 -and $share.perm -eq 'ro' -and $share.has_password -eq $true) 'share create 返回只读带提取码链接'
    Assert-True ($share.url.StartsWith('/.cld/share/')) 'share url 为公开共享路径'
    $publicUrl = "$Base$($share.url)"
    $resp = Invoke-WebRequest -Uri $publicUrl -SkipHttpErrorCheck
    Assert-True ([int]$resp.StatusCode -eq 401) '无提取码访问共享链接返回 401'
    $resp = Invoke-WebRequest -Uri $publicUrl -Headers @{ 'X-Share-Password' = 's3cret' } -SkipHttpErrorCheck
    Assert-True ([int]$resp.StatusCode -eq 200 -and $resp.Content -eq 'share-body') '带正确提取码可下载共享内容'
    $r = Run-Cli -CliArgs @('--json', 'share', 'list')
    Assert-True (@((($r.Output | ConvertFrom-Json).items) | Where-Object { $_.token -eq $share.token }).Count -eq 1) 'share list 包含新建链接'
    $r = Run-Cli -CliArgs @('share', 'revoke', $share.token)
    Assert-True ($r.Output -match '已撤销') 'share revoke 成功'
    $resp = Invoke-WebRequest -Uri $publicUrl -Headers @{ 'X-Share-Password' = 's3cret' } -SkipHttpErrorCheck
    Assert-True ([int]$resp.StatusCode -eq 404) '撤销后共享链接返回 404'

    # ---------------- 用量 / 设备 / 变更 ----------------
    Write-Host "== 用量 / 设备 / 变更日志 =="
    $quota = Api-Request -Method Post -Path '/admin/quotas' -Headers $authHeaders -Body @{ scope = 'path'; target = '/cli-test'; limit = '10m' }
    Assert-True ($quota.Status -eq 200 -and $quota.Json.code -eq 0) '设置目录配额（10m）'
    $quotaId = $quota.Json.data.id
    $r = Run-Cli -CliArgs @('--json', 'usage')
    $usage = $r.Output | ConvertFrom-Json
    Assert-True ($usage.username -eq 'admin' -and $usage.owned_bytes -gt 0 -and @($usage.quotas).Count -ge 1) 'usage 返回用量与适用配额'
    $r = Run-Cli -CliArgs @('usage')
    Assert-True ($r.Output -match '配额') 'usage 人类可读输出含配额'
    $null = Api-Request -Method Delete -Path "/admin/quotas/$quotaId" -Headers $authHeaders

    $r = Run-Cli -CliArgs @('--json', 'devices', 'create', '--name', 'temp-device')
    $dev = $r.Output | ConvertFrom-Json
    Assert-True ($dev.token.StartsWith('cld_') -and $dev.device.name -eq 'temp-device') 'devices create 返回一次性令牌'
    $r = Run-Cli -CliArgs @('--json', 'devices', 'list')
    $devList = $r.Output | ConvertFrom-Json
    Assert-True (@($devList.items | Where-Object { $_.name -eq 'smoke-cli' -and $_.active -eq $true }).Count -eq 1) 'devices list 含当前登录设备'
    $r = Run-Cli -CliArgs @('devices', 'revoke', $dev.device.id)
    Assert-True ($r.Output -match '已吊销') 'devices revoke 成功'
    $resp = Api-Request -Method Get -Path '/me' -Headers @{ Authorization = "Bearer $($dev.token)" }
    Assert-True ($resp.Status -eq 401) '被吊销的设备令牌访问 API 返回 401'

    $r = Run-Cli -CliArgs @('changes', '--limit', '5')
    Assert-True ($r.Output -match 'next_cursor=\d+') 'changes 命令输出了游标'
    $r = Run-Cli -CliArgs @('--json', 'changes', '--limit', '5')
    $chg = $r.Output | ConvertFrom-Json
    Assert-True (@($chg.items).Count -ge 1 -and $chg.next_cursor -gt 0) 'changes 返回 items 与 next_cursor'

    # ---------------- sync pull ----------------
    Write-Host "== sync pull 全量与增量 =="
    $null = Run-Cli -CliArgs @('mkdir', '/cli-sync')
    $null = Run-Cli -CliArgs @('mkdir', '/cli-sync/sub')
    $fA = Join-Path $LocalDir 'a.txt'; New-TestFile $fA 'alpha-v1'
    $fB = Join-Path $LocalDir 'b.txt'; New-TestFile $fB 'beta-v1'
    $null = Run-Cli -CliArgs @('put', $fA, '/cli-sync/a.txt')
    $null = Run-Cli -CliArgs @('put', $fB, '/cli-sync/sub/b.txt')

    $SyncLocal = Join-Path $LocalDir 'sync'
    $r = Run-Cli -CliArgs @('sync', 'pull', '--remote', '/cli-sync', '--local', $SyncLocal)
    Assert-True ($r.Output -match '同步完成') '首次 sync pull 全量完成'
    Assert-True ((Get-Content (Join-Path $SyncLocal 'a.txt') -Raw) -eq 'alpha-v1') '全量同步 a.txt 内容正确'
    Assert-True ((Get-Content (Join-Path $SyncLocal 'sub/b.txt') -Raw) -eq 'beta-v1') '全量同步子目录 b.txt 内容正确'
    $statePath = Join-Path $SyncLocal '.cld-sync.json'
    Assert-True (Test-Path $statePath) '生成 .cld-sync.json'
    $st = Get-Content $statePath -Raw | ConvertFrom-Json
    Assert-True ($st.remote -eq '/cli-sync' -and $st.cursor -gt 0) '同步状态记录远端根与游标'

    # 远端增量变更：覆盖 a.txt、新建目录和文件、移动文件、删除 sub/b.txt
    New-TestFile $fA 'alpha-v2'
    $null = Run-Cli -CliArgs @('put', $fA, '/cli-sync/a.txt')
    $null = Run-Cli -CliArgs @('mkdir', '/cli-sync/empty-dir')
    $null = Run-Cli -CliArgs @('mkdir', '/cli-sync/sub2')
    New-TestFile $fB 'gamma-v1'
    $null = Run-Cli -CliArgs @('put', $fB, '/cli-sync/sub2/c.txt')
    $null = Run-Cli -CliArgs @('mv', '/cli-sync/sub/b.txt', '/cli-sync/sub2/moved.txt')
    $null = Run-Cli -CliArgs @('rm', '/cli-sync/sub2/c.txt')

    $r = Run-Cli -CliArgs @('sync', 'pull', '--remote', '/cli-sync', '--local', $SyncLocal)
    Assert-True ($r.Output -match '同步完成') '增量 sync pull 完成'
    Assert-True ((Get-Content (Join-Path $SyncLocal 'a.txt') -Raw) -eq 'alpha-v2') '增量：覆盖文件已更新'
    Assert-True (-not (Test-Path (Join-Path $SyncLocal 'sub/b.txt'))) '增量：移动后源文件从本地移除'
    Assert-True ((Get-Content (Join-Path $SyncLocal 'sub2/moved.txt') -Raw) -eq 'beta-v1') '增量：移动后的文件内容正确'
    Assert-True (-not (Test-Path (Join-Path $SyncLocal 'sub2/c.txt'))) '增量：新增后被删除的文件不在本地'
    Assert-True (Test-Path (Join-Path $SyncLocal 'empty-dir') -PathType Container) '增量：新建空目录已创建'
    $st = Get-Content $statePath -Raw | ConvertFrom-Json
    $prevCursor = $st.cursor
    Assert-True (@($st.files.PSObject.Properties.Name) -contains 'sub2/moved.txt') '同步状态记录移动后的文件键'

    # --dry-run：新增远端文件后只预演，不落地、不推进游标
    $fE = Join-Path $LocalDir 'e.txt'; New-TestFile $fE 'epsilon'
    $null = Run-Cli -CliArgs @('put', $fE, '/cli-sync/e.txt')
    $r = Run-Cli -CliArgs @('sync', 'pull', '--remote', '/cli-sync', '--local', $SyncLocal, '--dry-run')
    Assert-True ($r.Output -match '预演') 'dry-run 输出预演标记'
    Assert-True (-not (Test-Path (Join-Path $SyncLocal 'e.txt'))) 'dry-run 不下载文件'
    $st = Get-Content $statePath -Raw | ConvertFrom-Json
    Assert-True ($st.cursor -eq $prevCursor) 'dry-run 不推进游标'
    $r = Run-Cli -CliArgs @('sync', 'pull', '--remote', '/cli-sync', '--local', $SyncLocal)
    Assert-True ((Get-Content (Join-Path $SyncLocal 'e.txt') -Raw) -eq 'epsilon') '随后正常增量同步补下载 e.txt'

    # --full --delete：删除服务端已不存在的已跟踪文件，保留未跟踪本地文件
    New-TestFile (Join-Path $SyncLocal 'untracked.txt') 'keep-me'
    $null = Run-Cli -CliArgs @('rm', '/cli-sync/e.txt')
    $r = Run-Cli -CliArgs @('sync', 'pull', '--remote', '/cli-sync', '--local', $SyncLocal, '--full', '--delete')
    Assert-True (-not (Test-Path (Join-Path $SyncLocal 'e.txt'))) '--full --delete 清理本地已跟踪但服务端已删的文件'
    Assert-True (Test-Path (Join-Path $SyncLocal 'untracked.txt')) '--full --delete 不触碰未跟踪本地文件'
    $r = Run-Cli -CliArgs @('--json', 'sync', 'pull', '--remote', '/cli-sync', '--local', $SyncLocal, '--full', '--delete')
    $syncJson = $r.Output | ConvertFrom-Json
    Assert-True ($syncJson.mode -eq 'full' -and $syncJson.downloaded -eq 0 -and $syncJson.deleted -eq 0) '重复 full 同步跳过未变文件'

    # ---------------- 退出 ----------------
    Write-Host "== 退出并吊销设备令牌 =="
    $r = Run-Cli -CliArgs @('--json', 'logout')
    $lo = $r.Output | ConvertFrom-Json
    Assert-True ($lo.logged_out -eq $true -and $lo.device_revoked -eq $true) 'logout 吊销当前设备令牌'
    Assert-True (-not (Test-Path $cfgPath)) 'logout 删除本地配置'
    $resp = Api-Request -Method Get -Path '/me' -Headers $authHeaders
    Assert-True ($resp.Status -eq 401) '退出后的设备令牌访问 API 返回 401'
    $r = Run-Cli -CliArgs @('whoami') -AllowFail
    Assert-True ($r.Code -ne 0 -and $r.Output -match '尚未') '未登录时 whoami 明确报错'

    Write-Host ""
    Write-Host "CLI 冒烟通过：$($script:checks) 项"
} finally {
    if ($proc -and -not $proc.HasExited) {
        Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        try { Wait-Process -Id $proc.Id -Timeout 5 -ErrorAction SilentlyContinue } catch { }
    }
    foreach ($name in $savedEnv.Keys) {
        $val = $savedEnv[$name]
        if ($null -eq $val) {
            [Environment]::SetEnvironmentVariable($name, $null)
        } else {
            [Environment]::SetEnvironmentVariable($name, $val)
        }
    }
    Start-Sleep -Milliseconds 200
    if (Test-Path $WorkDir) {
        Remove-Item -Recurse -Force $WorkDir -ErrorAction SilentlyContinue
    }
}
