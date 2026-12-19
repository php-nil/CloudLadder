<#
.SYNOPSIS
  隔离验证通云梯安装程序：安装（图标/卸载程序/快捷方式/卸载注册项）→ 卸载 → 再安装 → 清除配置卸载。

.DESCRIPTION
  不触碰真实安装（C:\Program Files\CloudLadder）、真实桌面/开始菜单和真实卸载注册项：
  通过测试环境变量（CLD_INSTALL_DIR / CLD_DESKTOP_DIR / CLD_START_MENU_DIR / CLD_UNINSTALL_KEY /
  CLD_NO_LAUNCH）把全部产物重定向到临时目录与测试注册表子键，结束后清理。

.EXAMPLE
  pwsh -NoProfile -File tests\test-installer.ps1
#>
$ErrorActionPreference = 'Stop'

$root = Join-Path $env:TEMP 'cld-installer-test'
if (Test-Path $root) { Remove-Item $root -Recurse -Force }
$installDir = Join-Path $root 'install'
$desktopDir = Join-Path $root 'desktop'
$startMenuDir = Join-Path $root 'startmenu'
$localAppData = Join-Path $root 'localappdata'
$setup = Join-Path $PSScriptRoot '..\dist\CloudLadder-Setup.exe'
$setup = (Resolve-Path $setup).Path
$testKey = 'SOFTWARE\CloudLadderInstallerTest\Uninstall'

New-Item -ItemType Directory -Force -Path $desktopDir, $startMenuDir, $localAppData | Out-Null

$env:CLD_INSTALL_DIR = $installDir
$env:CLD_DESKTOP_DIR = $desktopDir
$env:CLD_START_MENU_DIR = $startMenuDir
$env:CLD_UNINSTALL_KEY = $testKey
$env:CLD_NO_LAUNCH = '1'
$env:LOCALAPPDATA = $localAppData

$script:pass = 0
$script:fail = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
  if ($ok) { $script:pass++; Write-Host ("  PASS  {0}" -f $name) }
  else { $script:fail++; Write-Host ("  FAIL  {0}  {1}" -f $name, $detail) }
}

function Read-Shortcut([string]$lnk) {
  $ws = New-Object -ComObject WScript.Shell
  return $ws.CreateShortcut($lnk)
}

function Get-TestUninstallKey {
  try { return Get-ItemProperty -Path ("Registry::HKEY_LOCAL_MACHINE\{0}" -f $testKey) -ErrorAction Stop } catch { return $null }
}

function Remove-TestKey {
  if (Test-Path ("Registry::HKEY_LOCAL_MACHINE\SOFTWARE\CloudLadderInstallerTest")) {
    Remove-Item ("Registry::HKEY_LOCAL_MACHINE\SOFTWARE\CloudLadderInstallerTest") -Recurse -Force
  }
}

# 启动安装/卸载程序并收集输出，失败时打印 stderr 便于定位（静默模式错误走 stderr）
function Invoke-SetupExe([string]$Exe, [string[]]$ArgList, [string]$Tag) {
  $outLog = Join-Path $root "$Tag-out.log"
  $errLog = Join-Path $root "$Tag-err.log"
  $p = Start-Process -FilePath $Exe -ArgumentList $ArgList -Wait -PassThru `
        -WindowStyle Hidden -RedirectStandardOutput $outLog -RedirectStandardError $errLog
  if ($p.ExitCode -ne 0) {
    Write-Host "--- $Tag stdout ---"
    Get-Content $outLog -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "  $_" }
    Write-Host "--- $Tag stderr ---"
    Get-Content $errLog -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "  $_" }
  }
  return $p
}

try {
  Write-Host "== 1) 安装（静默） =="
  $p = Invoke-SetupExe $setup @('--silent') 'setup'
  Check '安装程序退出码 0' ($p.ExitCode -eq 0) "exit=$($p.ExitCode)"

  $client = Join-Path $installDir 'cld.exe'
  $uninstaller = Join-Path $installDir 'Uninstall.exe'
  Check '已写入 cld.exe' (Test-Path $client)
  Check '已写入 Uninstall.exe（卸载程序）' (Test-Path $uninstaller)
  $clientSize = (Get-Item $client).Length
  Check 'cld.exe 大小合理（>1MB）' ($clientSize -gt 1MB) "size=$clientSize"
  $icoPath = (Resolve-Path (Join-Path $PSScriptRoot '..\assets\brand\app.ico')).Path
  $icoBlob = [IO.File]::ReadAllBytes($icoPath)
  $exeText = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($client))
  $count = [BitConverter]::ToUInt16($icoBlob, 4)
  $found = 0
  for ($i = 0; $i -lt $count; $i++) {
    $entry = 6 + 16 * $i
    $size = [BitConverter]::ToUInt32($icoBlob, $entry + 8)
    $off = [BitConverter]::ToUInt32($icoBlob, $entry + 12)
    $probe = [Text.Encoding]::Latin1.GetString($icoBlob, $off, [Math]::Min(32, $size))
    if ($exeText.Contains($probe)) { $found++ }
  }
  Check ("cld.exe 已嵌入 Logo 图标资源（{0}/{1} 尺寸）" -f $found, $count) ($found -eq $count)

  $desktopLnk = Join-Path $desktopDir '通云梯.lnk'
  Check '桌面快捷方式 通云梯.lnk 已创建' (Test-Path $desktopLnk)
  if (Test-Path $desktopLnk) {
    $sc = Read-Shortcut $desktopLnk
    Check '桌面快捷方式目标 = cld.exe --setup' ($sc.TargetPath -eq $client -and $sc.Arguments -eq '--setup') "target=$($sc.TargetPath) args=$($sc.Arguments)"
    Check '桌面快捷方式图标 = cld.exe,0' ($sc.IconLocation -eq "$client,0") "icon=$($sc.IconLocation)"
    Check '桌面快捷方式说明包含控制台用途' ($sc.Description -match '控制台')
  }

  $smFolder = Join-Path $startMenuDir '通云梯'
  $smMain = Join-Path $smFolder '通云梯.lnk'
  $smUninstall = Join-Path $smFolder '卸载 通云梯.lnk'
  Check '开始菜单快捷方式 通云梯.lnk 已创建' (Test-Path $smMain)
  Check '开始菜单快捷方式 卸载 通云梯.lnk 已创建' (Test-Path $smUninstall)
  if (Test-Path $smMain) {
    $sc = Read-Shortcut $smMain
    Check '开始菜单主快捷方式目标 = cld.exe --setup' ($sc.TargetPath -eq $client -and $sc.Arguments -eq '--setup')
  }
  if (Test-Path $smUninstall) {
    $sc = Read-Shortcut $smUninstall
    Check '开始菜单卸载快捷方式目标 = Uninstall.exe' ($sc.TargetPath -eq $uninstaller)
  }

  $uk = Get-TestUninstallKey
  Check '已注册卸载项（HKLM Uninstall）' ($null -ne $uk)
  if ($uk) {
    Check '卸载项 DisplayName = 通云梯 (CloudLadder)' ($uk.DisplayName -eq '通云梯 (CloudLadder)') "got=$($uk.DisplayName)"
    Check '卸载项 UninstallString 指向 Uninstall.exe' ($uk.UninstallString -eq "`"$uninstaller`"") "got=$($uk.UninstallString)"
    Check '卸载项 DisplayIcon = cld.exe,0' ($uk.DisplayIcon -eq "$client,0") "got=$($uk.DisplayIcon)"
    Check '卸载项 QuietUninstallString 含 --uninstall --yes' ($uk.QuietUninstallString -eq "`"$uninstaller`" --uninstall --yes") "got=$($uk.QuietUninstallString)"
    Check '卸载项 NoModify/NoRepair = 1' ($uk.NoModify -eq 1 -and $uk.NoRepair -eq 1)
    Check '卸载项 EstimatedSize > 0' ($uk.EstimatedSize -gt 0) "got=$($uk.EstimatedSize)"
  }

  Write-Host "== 2) 卸载（保留配置：Uninstall.exe --uninstall --yes） =="
  $cfgDir = Join-Path $localAppData 'cld'
  New-Item -ItemType Directory -Force -Path $cfgDir | Out-Null
  Set-Content -Path (Join-Path $cfgDir 'config.json') -Value '{"server":"http://example"}' -Encoding UTF8
  Set-Content -Path (Join-Path $cfgDir 'client.log') -Value 'log' -Encoding UTF8

  $p = Invoke-SetupExe $uninstaller @('--uninstall','--yes') 'uninstall-keep'
  Check '卸载程序退出码 0' ($p.ExitCode -eq 0) "exit=$($p.ExitCode)"
  Start-Sleep -Seconds 4
  Check '桌面快捷方式已删除' (-not (Test-Path $desktopLnk))
  Check '开始菜单目录已删除' (-not (Test-Path $smFolder))
  Check '卸载注册项已删除' ($null -eq (Get-TestUninstallKey))
  Check '安装目录已删除（延迟清理）' (-not (Test-Path $installDir))
  Check '账号配置与日志按选择保留' ((Test-Path (Join-Path $cfgDir 'config.json')) -and (Test-Path (Join-Path $cfgDir 'client.log')))

  Write-Host "== 3) 重新安装后带 --purge-config 卸载 =="
  $p = Invoke-SetupExe $setup @('--silent') 'setup2'
  Check '重新安装退出码 0' ($p.ExitCode -eq 0)
  Check '重新安装后 cld.exe 与 Uninstall.exe 就位' ((Test-Path $client) -and (Test-Path $uninstaller))
  $p = Invoke-SetupExe $uninstaller @('--uninstall','--yes','--purge-config') 'uninstall-purge'
  Check '卸载（清除配置）退出码 0' ($p.ExitCode -eq 0)
  Start-Sleep -Seconds 4
  Check '安装目录已删除' (-not (Test-Path $installDir))
  Check '账号配置与日志已清除' (-not (Test-Path $cfgDir))
}
finally {
  Remove-TestKey
  if (Test-Path $root) { Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue }
  foreach ($n in 'CLD_INSTALL_DIR','CLD_DESKTOP_DIR','CLD_START_MENU_DIR','CLD_UNINSTALL_KEY','CLD_NO_LAUNCH') {
    Remove-Item ("Env:{0}" -f $n) -ErrorAction SilentlyContinue
  }
}

Write-Host ("`n结果：{0} 项通过，{1} 项失败" -f $script:pass, $script:fail)
if ($script:fail -gt 0) { exit 1 }
