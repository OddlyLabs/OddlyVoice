# 构建 Windows 单文件绿色版 .exe 并生成自更新清单 latest.json
param(
    [string]$DownloadBaseUrl = "https://github.com/OddlyLabs/OddlyVoice/releases/download",
    [string]$Target = "x86_64-pc-windows-msvc",
    [string]$ExpectedTag,
    [switch]$SkipCrtStatic
)

$ErrorActionPreference = "Stop"
$prevPath = $env:PATH
$prevRustFlags = $env:RUSTFLAGS
$root = Split-Path -Parent $PSScriptRoot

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

    $archTag = if ($Target -match 'aarch64') { "win-arm64" } else { "win-x64" }
    $platformKey = if ($Target -match 'aarch64') { "windows-aarch64" } else { "windows-x86_64" }
    $assetName = "OddlyVoice-$version-$archTag.exe"
    $dstExe = Join-Path $dist $assetName
    Copy-Item -Force $srcExe $dstExe

    $hash = (Get-FileHash -Algorithm SHA256 $dstExe).Hash.ToLowerInvariant()
    $size = (Get-Item $dstExe).Length
    $pubDate = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")

    $manifest = [ordered]@{
        version = $version
        notes = "OddlyVoice v$version Windows portable update"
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
    [System.IO.File]::WriteAllText($manifestPath, $manifest, [System.Text.UTF8Encoding]::new($false))

    Write-Host "==> 打包完成："
    Write-Host "    单文件程序: $dstExe ($([math]::Round($size / 1MB, 2)) MB)"
    Write-Host "    SHA-256  : $hash"
    Write-Host "    更新清单  : $manifestPath"
} finally {
    $env:PATH = $prevPath
    if ($null -eq $prevRustFlags) {
        Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    } else {
        $env:RUSTFLAGS = $prevRustFlags
    }
    Pop-Location
}
