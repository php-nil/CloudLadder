#requires -Version 7.0
<#
通云梯客户端挂载端到端冒烟编排（供 CI 与本地复用）。

流程：启动隔离服务端 -> 以隔离 LOCALAPPDATA 启动 cld.exe ->
POST /local/api/config 配置账号并自动挂载 -> 等待挂载就绪 ->
跑 tests/smoke-client.ps1（23 项）-> 跑 tests/ui/ui_proxy_test.mjs
（本地代理免登录 Web UI，需 Chrome/Edge）-> 卸载并清理进程。

用法（在仓库根目录执行，需已构建 dist/cld-server.exe 与 dist/cld.exe）：
  pwsh -NoProfile -File tests/ci-mount-smoke.ps1
  pwsh -NoProfile -File tests/ci-mount-smoke.ps1 -SkipUiProxy   # 无浏览器环境
#>
param(
    [string]$ServerExe = '',
    [string]$ClientExe = '',
    [int]$ServerPort = 5099,
    [int]$LocalPort = 8678,
    [string[]]$DriveCandidates = @('Q', 'R', 'S', 'T', 'U', 'V'),
    [string]$MountDir = '',
    [switch]$SkipUiProxy
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$RepoRoot = Split-Path -Parent $PSScriptRoot
if (-not $ServerExe) { $ServerExe = Join-Path $RepoRoot 'dist/cld-server.exe' }
if (-not $ClientExe) { $ClientExe = Join-Path $RepoRoot 'dist/cld.exe' }
$ServerExe = [System.IO.Path]::GetFullPath($ServerExe)
$ClientExe = [System.IO.Path]::GetFullPath($ClientExe)
foreach ($exe in @($ServerExe, $ClientExe)) {
    if (-not (Test-Path $exe)) { throw "找不到可执行文件：$exe（先执行 bash scripts/build.sh）" }
}

# 选一个空闲盘符（指定 -MountDir 时改用目录挂载点）
$useDirMount = -not [string]::IsNullOrWhiteSpace($MountDir)
$DriveLetter = ''
if (-not $useDirMount) {
    $usedDrives = (Get-PSDrive -PSProvider FileSystem).Name | ForEach-Object { $_.ToUpperInvariant() }
    $DriveLetter = ($DriveCandidates | Where-Object { $_.ToUpperInvariant() -notin $usedDrives } | Select-Object -First 1)
    if (-not $DriveLetter) { throw "候选盘符全部被占用：$($DriveCandidates -join ',')" }
    Write-Host "使用盘符 ${DriveLetter}:"
} else {
    $MountDir = [System.IO.Path]::GetFullPath($MountDir)
    Write-Host "使用目录挂载点 $MountDir"
}

# 隔离工作目录（tmpshare，gitignore）
$WorkDir = Join-Path $RepoRoot ("tmpshare/mount-smoke-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$ShareDir = Join-Path $WorkDir 'share'
$LaDir = Join-Path $WorkDir 'la'
New-Item -ItemType Directory -Force -Path $ShareDir, $LaDir | Out-Null

$Base = "http://127.0.0.1:$ServerPort"
$Local = "http://127.0.0.1:$LocalPort"
$serverProc = $null
$clientProc = $null
$script:ok = $false
$savedLa = $env:LOCALAPPDATA
$savedNoBrowser = $env:CLD_NO_BROWSER

function Get-Status {
    Invoke-RestMethod -Uri "$Local/local/api/status" -TimeoutSec 5
}

function Stop-ProcTree {
    param([System.Diagnostics.Process]$Proc)
    if ($Proc -and -not $Proc.HasExited) {
        try { Stop-Process -Id $Proc.Id -Force -ErrorAction SilentlyContinue } catch {}
    }
}

try {
    # 1. 启动服务端（db/data 与共享目录分离）
    $dbFile = Join-Path $WorkDir 'server.sqlite'
    $serverProc = Start-Process -FilePath $ServerExe `
        -ArgumentList @("`"$ShareDir`"", '-b', '127.0.0.1', '-p', "$ServerPort", '--db', "`"$dbFile`"", '--admin-password', 'admin123') `
        -PassThru -WindowStyle Hidden
    Write-Host "服务端已启动（pid=$($serverProc.Id)，$Base）"

    # 2. 启动客户端（隔离 LOCALAPPDATA，避免污染本机配置；不自动开浏览器）
    $env:LOCALAPPDATA = $LaDir
    $env:CLD_NO_BROWSER = '1'
    $clientProc = Start-Process -FilePath $ClientExe -PassThru -WindowStyle Hidden
    Write-Host "客户端已启动（pid=$($clientProc.Id)，$Local）"

    # 3. 等待本地控制台就绪
    $deadline = (Get-Date).AddSeconds(60)
    while ($true) {
        try { $null = Get-Status; break } catch {}
        if ((Get-Date) -gt $deadline) { throw "等待客户端本地控制台超时（$Local）" }
        Start-Sleep -Milliseconds 500
    }
    Write-Host "本地控制台就绪"

    # 4. 配置账号（会触发自动挂载）
    $resp = Invoke-RestMethod -Method Post -Uri "$Local/local/api/config" -ContentType 'application/json' -Body (@{
        server        = $Base
        username      = 'admin'
        password      = 'admin123'
        mount_enabled = $true
        drive         = if ($useDirMount) { '' } else { "$DriveLetter`:" }
        mount_dir     = if ($useDirMount) { $MountDir } else { '' }
    } | ConvertTo-Json) -TimeoutSec 30
    if (-not $resp.ok) { throw "配置客户端失败：$($resp.msg)" }
    Write-Host "客户端配置已保存：$($resp.msg)"

    # 5. 等待挂载就绪
    $deadline = (Get-Date).AddSeconds(120)
    while ($true) {
        $st = Get-Status
        if ($st.mounted) { break }
        if (-not $st.winfsp) { throw "WinFsp 未安装或不可用" }
        if ((Get-Date) -gt $deadline) {
            throw "等待挂载超时（target=$($st.mount_target)，mount_error=$($st.mount_error)）"
        }
        Start-Sleep -Seconds 1
    }
    Write-Host "挂载就绪：$($st.mount_target)"

    # 6. 挂载盘 23 项读写冒烟（子进程运行以获取退出码）
    if ($useDirMount) {
        & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'smoke-client.ps1') -MountDir $MountDir
    } else {
        & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'smoke-client.ps1') -DriveLetter $DriveLetter
    }
    if ($LASTEXITCODE -ne 0) { throw "smoke-client.ps1 存在失败项（exit $LASTEXITCODE）" }

    # 7. 本地代理免登录 Web UI 冒烟（需要 Chrome/Edge）
    if (-not $SkipUiProxy) {
        $chromeFound = $env:CHROME_BIN -and (Test-Path $env:CHROME_BIN)
        if (-not $chromeFound) {
            foreach ($p in @(
                'C:/Program Files/Google/Chrome/Application/chrome.exe',
                'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'
            )) { if (Test-Path $p) { $chromeFound = $true; break } }
        }
        if ($chromeFound) {
            & node (Join-Path $PSScriptRoot 'ui/ui_proxy_test.mjs')
            if ($LASTEXITCODE -ne 0) { throw "ui_proxy_test.mjs 失败（exit $LASTEXITCODE）" }
        } else {
            Write-Host "未检测到 Chrome/Edge，跳过 ui_proxy_test.mjs"
        }
    }

    if ($useDirMount) {
        Write-Host "=== 客户端挂载冒烟通过（目录 $MountDir）==="
    } else {
        Write-Host "=== 客户端挂载冒烟通过（盘符 ${DriveLetter}:）==="
    }
    $script:ok = $true
    exit 0
}
finally {
    try { $null = Invoke-RestMethod -Method Post -Uri "$Local/local/api/unmount" -TimeoutSec 5 } catch {}
    Stop-ProcTree $clientProc
    Stop-ProcTree $serverProc
    $env:LOCALAPPDATA = $savedLa
    if ($null -eq $savedNoBrowser) { Remove-Item Env:CLD_NO_BROWSER -ErrorAction SilentlyContinue } else { $env:CLD_NO_BROWSER = $savedNoBrowser }
    # 卸载缓冲后清理工作目录（失败时保留现场，供截图/日志上传排查）
    Start-Sleep -Seconds 2
    if ($script:ok) {
        Remove-Item -Recurse -Force $WorkDir -ErrorAction SilentlyContinue
    }
}
