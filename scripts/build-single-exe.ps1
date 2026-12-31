# 构建 Windows 单文件便携版 .exe、可选标准安装包（Inno Setup）、自更新清单 latest.json、SHA256SUMS.txt 与发布说明
param(
    [string]$DownloadBaseUrl = "https://github.com/OddlyLabs/OddlyVoice/releases/download",
    [string]$RepoSlug = "OddlyLabs/OddlyVoice",
    [string]$Target = "x86_64-pc-windows-msvc",
    [string]$ExpectedTag,
    [string]$Notes,
    [switch]$BuildInstaller,
    [switch]$SkipCrtStatic
)

$ErrorActionPreference = "Stop"
$prevPath = $env:PATH
$prevRustFlags = $env:RUSTFLAGS
$root = Split-Path -Parent $PSScriptRoot

function Resolve-IsccPath {
    $cmd = Get-Command iscc -ErrorAction SilentlyContinue
    if ($cmd) {
        return $cmd.Source
    }
    foreach ($candidate in @(
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )) {
        if (Test-Path $candidate) {
            return $candidate
        }
    }
    return $null
}

Push-Location $root
try {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

    $metaJson = cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata 失败 (exit code $LASTEXITCODE)"
    }
    $meta = $metaJson | ConvertFrom-Json
    $appPkg = $meta.packages | Where-Object { $_.name -eq "oddly-voice" } | Select-Object -First 1
    if (-not $appPkg) {
        throw "无法在 cargo metadata 中找到 oddly-voice 包"
    }
    $version = $appPkg.version
    if ($ExpectedTag -and $ExpectedTag -cne "v$version") {
        throw "发布标签 $ExpectedTag 与应用版本 v$version 不一致"
    }
    $targetDir = $meta.target_directory
    $baseUrl = $DownloadBaseUrl.TrimEnd('/')

    if (-not $SkipCrtStatic) {
        if ([string]::IsNullOrWhiteSpace($env:RUSTFLAGS)) {
            $env:RUSTFLAGS = "-C target-feature=+crt-static"
        } elseif ($env:RUSTFLAGS -notmatch '\+crt-static') {
            $env:RUSTFLAGS = "$env:RUSTFLAGS -C target-feature=+crt-static"
        }
    }

    Write-Host "==> 正在构建 OddlyVoice v$version ($Target) Windows 单文件 release .exe ..."
    cargo build --locked -p oddly-voice --release --target $Target
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build 失败 (exit code $LASTEXITCODE)"
    }

    $dist = Join-Path $root "dist"
    New-Item -ItemType Directory -Force -Path $dist | Out-Null

    $srcExe = Join-Path $targetDir "$Target\release\oddly-voice.exe"
    if (-not (Test-Path $srcExe)) {
        throw "未找到构建产物: $srcExe"
    }

    $isArm64 = $Target -match 'aarch64'
    $archTag = if ($isArm64) { "win-arm64" } else { "win-x64" }
    $platformKey = if ($isArm64) { "windows-aarch64" } else { "windows-x86_64" }
    $assetName = "OddlyVoice-$version-$archTag.exe"
    $dstExe = Join-Path $dist $assetName
    Copy-Item -Force $srcExe $dstExe

    $hash = (Get-FileHash -Algorithm SHA256 $dstExe).Hash.ToLowerInvariant()
    $size = (Get-Item $dstExe).Length
    $pubDate = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    $releaseNotes = if ([string]::IsNullOrWhiteSpace($Notes)) {
        "OddlyVoice v$version Windows update"
    } else {
        $Notes
    }

    $checksumLines = [System.Collections.Generic.List[string]]::new()
    $checksumLines.Add("$hash  $assetName")

    $setupName = $null
    $setupExe = $null
    $setupHash = $null
    $setupSize = $null
    if ($BuildInstaller) {
        $iscc = Resolve-IsccPath
        if (-not $iscc) {
            throw "未找到 Inno Setup 编译器 (ISCC.exe)，无法构建 Windows 安装包"
        }
        $issScript = Join-Path $PSScriptRoot "windows-installer.iss"
        if (-not (Test-Path $issScript)) {
            throw "未找到安装脚本: $issScript"
        }
        $iconPath = Join-Path $root "assets\icons\app.ico"
        $setupBaseName = "OddlyVoice-$version-$archTag-setup"
        $numericVersion = if ($version -match '^(\d+)\.(\d+)\.(\d+)') {
            "$($Matches[1]).$($Matches[2]).$($Matches[3]).0"
        } else {
            "0.0.0.0"
        }
        $innoArch = if ($isArm64) { "arm64" } else { "x64" }

        Write-Host "==> 正在使用 Inno Setup 构建 Windows 安装包 ($setupBaseName.exe) ..."
        & $iscc `
            "/DAppVersion=$version" `
            "/DAppNumericVersion=$numericVersion" `
            "/DAppExePath=$dstExe" `
            "/DAppIconPath=$iconPath" `
            "/DOutputDir=$dist" `
            "/DOutputBaseFilename=$setupBaseName" `
            "/DArchAllowed=$innoArch" `
            "/DArchInstall64=$innoArch" `
            $issScript
        if ($LASTEXITCODE -ne 0) {
            throw "Inno Setup 打包失败 (exit code $LASTEXITCODE)"
        }

        $setupName = "$setupBaseName.exe"
        $setupExe = Join-Path $dist $setupName
        if (-not (Test-Path $setupExe)) {
            throw "未找到安装包产物: $setupExe"
        }
        $setupHash = (Get-FileHash -Algorithm SHA256 $setupExe).Hash.ToLowerInvariant()
        $setupSize = (Get-Item $setupExe).Length
        $checksumLines.Add("$setupHash  $setupName")
    }

    $manifest = [ordered]@{
        version = $version
        notes = $releaseNotes
        pub_date = $pubDate
        platforms = [ordered]@{
            $platformKey = [ordered]@{
                url = "$baseUrl/v$version/$assetName"
                sha256 = $hash
                size = $size
            }
        }
    } | ConvertTo-Json -Depth 4

    $manifestPath = Join-Path $dist "latest.json"
    [System.IO.File]::WriteAllText($manifestPath, "$manifest`n", [System.Text.UTF8Encoding]::new($false))

    $sumsPath = Join-Path $dist "SHA256SUMS.txt"
    [System.IO.File]::WriteAllText($sumsPath, (($checksumLines -join "`n") + "`n"), [System.Text.UTF8Encoding]::new($false))

    $portableMb = [math]::Round($size / 1MB, 2)
    $releaseUrlBase = "$baseUrl/v$version"
    $mdLines = [System.Collections.Generic.List[string]]::new()
    if ($version -eq '0.1.12') {
        $mdLines.Add("## v0.1.12 更新说明")
        $mdLines.Add("")
        $mdLines.Add("- 统一设置页和关于窗口的样式，改善窄窗口下的历史记录布局，帮助页可直接跳转到相关设置。")
        $mdLines.Add("- 渠道对比会显示录音、处理和失败状态，标出定稿改动，并在至少两路有有效耗时时标记最快结果。")
        $mdLines.Add("- 听写历史新增活动图，每日成功上屏条数仅保存在本机，可停用记录或清空数据。")
        $mdLines.Add("- LLM 融合定稿可设置等待来源数，失败后可重试，并可为主模型不存在的情况配置备用模型。")
        $mdLines.Add("")
        $mdLines.Add("**从 v0.1.8 或更早版本升级**的用户请手动安装新版或替换便携版。v0.1.9 起更新清单使用新的签名密钥。")
        $mdLines.Add("")
    } elseif ($version -eq '0.1.11') {
        $mdLines.Add("## v0.1.11 更新说明")
        $mdLines.Add("")
        $mdLines.Add("- LLM 融合定稿支持获取、搜索并选择模型，可继续手动填写模型名称。")
        $mdLines.Add("- 多渠道自动上屏可独立控制，新增二次编辑优选，并改进本地定稿。")
        $mdLines.Add("- 支持从 ZIP 压缩包批量导入插件清单，更新助手会保留已有回滚备份。")
        $mdLines.Add("")
        $mdLines.Add("**从 v0.1.8 或更早版本升级**的用户请手动安装新版或替换便携版。v0.1.9 起更新清单使用新的签名密钥。")
        $mdLines.Add("")
    } elseif ($version -eq '0.1.10') {
        $mdLines.Add("## v0.1.10 更新说明")
        $mdLines.Add("")
        $mdLines.Add("- 新增听写耗时统计，可在「设置 → 版本与更新」开启。")
        $mdLines.Add("- 多渠道录音默认使用紧凑候选胶囊，可在「设置 → 外观与主题」调整。")
        $mdLines.Add("- 改进本机语音服务的连接错误提示和 Windows 系统语音识别的音频处理。")
        $mdLines.Add("")
        $mdLines.Add("**从 v0.1.8 或更早版本升级**的用户请手动安装新版或替换便携版。v0.1.9 起更新清单使用新的签名密钥。")
        $mdLines.Add("")
    } elseif ($version -eq '0.1.9') {
        $mdLines.Add("## v0.1.9 更新说明")
        $mdLines.Add("")
        $mdLines.Add("- 改进麦克风采集与尾帧处理，避免连续录音时混入上一段音频。")
        $mdLines.Add("- 修复组合键交叠、暂停监听或改绑后松键处理异常的问题。")
        $mdLines.Add("- 改进 Windows 输入焦点与光标定位，支持通过 --export-licenses 导出许可声明。")
        $mdLines.Add("")
        $mdLines.Add("**从 v0.1.8 或更早版本升级**的用户请手动安装新版或替换便携版。v0.1.9 起更新清单使用新的签名密钥，旧版无法验证新签名。完成本次手动升级后，可继续使用应用内更新。")
        $mdLines.Add("")
    }
    $mdLines.Add("## Windows 下载选择（Windows 10 / 11 $archTag）")
    $mdLines.Add("")
    $mdLines.Add("| 版本类型 | 文件 | 大小 | 适用场景 |")
    $mdLines.Add("| --- | --- | ---: | --- |")
    if ($setupExe) {
        $setupMb = [math]::Round($setupSize / 1MB, 2)
        $mdLines.Add("| **标准安装版（推荐）** | [$setupName]($releaseUrlBase/$setupName) | $setupMb MB | 免管理员权限安装至当前用户目录，默认创建桌面与开始菜单快捷方式（支持一键定位固定到开始屏幕），可选静默开机自启，支持完整卸载与应用内自动更新 |")
    }
    $mdLines.Add("| **绿色便携版** | [$assetName]($releaseUrlBase/$assetName) | $portableMb MB | 单文件免安装，双击即可运行；内置「桌面快捷方式 / 开始菜单入口 / 固定到开始菜单」一键管理与应用内自动更新 |")
    $mdLines.Add("")
    $mdLines.Add("### 使用说明")
    $mdLines.Add("- **应用内自动更新**：已安装版与便携版用户均可在「设置 → 版本与更新」或托盘菜单中一键更新。开机自启默认隐藏主窗口并常驻系统托盘。")
    $mdLines.Add("- **插件扩展**：本仓库不包含第三方插件，用户可通过「设置 → 语音引擎 / 插件」从第三方渠道导入 OVPP v1 插件；开发者可参考 [插件开发规范](https://github.com/$RepoSlug/blob/master/docs/PLUGIN_DEVELOPMENT.md)。")
    $mdLines.Add("- **SmartScreen 提示**：开源版本暂未购买商业代码签名证书，首次运行如遇 Windows Defender 提示，请核对下方 SHA-256 后点击「更多信息 → 仍要运行」。")
    $mdLines.Add("")
    $mdLines.Add("### SHA-256 校验值")
    $mdLines.Add('```text')
    foreach ($line in $checksumLines) {
        $mdLines.Add($line)
    }
    $mdLines.Add('```')

    $notesPath = Join-Path $dist "release-notes.md"
    [System.IO.File]::WriteAllText($notesPath, (($mdLines -join "`n") + "`n"), [System.Text.UTF8Encoding]::new($false))

    Write-Host "==> 打包完成："
    Write-Host "    便携版程序: $dstExe ($portableMb MB)"
    Write-Host "    便携版 SHA: $hash"
    if ($setupExe) {
        Write-Host "    安装版程序: $setupExe ($([math]::Round($setupSize / 1MB, 2)) MB)"
        Write-Host "    安装版 SHA: $setupHash"
    }
    Write-Host "    更新清单  : $manifestPath"
    Write-Host "    校验汇总  : $sumsPath"
    Write-Host "    发布说明  : $notesPath"
} finally {
    $env:PATH = $prevPath
    if ($null -eq $prevRustFlags) {
        Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    } else {
        $env:RUSTFLAGS = $prevRustFlags
    }
    Pop-Location
}
