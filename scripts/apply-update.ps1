# Embedded in the Windows client. Paths and the verified digest come from the parent.
$ErrorActionPreference = 'Stop'
$targetPid = [int]$env:OV_PID
$cur = $env:OV_CUR
$new = $env:OV_NEW
$bak = $env:OV_BAK
$dir = [IO.Path]::GetDirectoryName($cur)
$token = [Guid]::NewGuid().ToString('N')
$sib = $cur + '.new-' + $token
$marker = [IO.Path]::ChangeExtension($cur, 'ready-' + $token)

$old = Get-Process -Id $targetPid -ErrorAction SilentlyContinue
if ($old -and -not $old.WaitForExit(30000)) { exit 1 }

$replacementAttempted = $false
try {
    [IO.File]::Copy($new, $sib, $false)
    if ((Get-FileHash -LiteralPath $sib -Algorithm SHA256).Hash -ne $env:OV_SHA256) {
        throw 'Staged update checksum mismatch'
    }
    if (Test-Path -LiteralPath $bak) {
        # Keep the prior backup separate from the rollback for this replacement.
        [IO.File]::Move($bak, ($bak + '.previous-' + $token))
    }
    for ($attempt = 1; ; $attempt++) {
        try {
            $replacementAttempted = $true
            [IO.File]::Replace($sib, $cur, $bak)
            break
        } catch {
            if ($attempt -ge 20 -or (Test-Path -LiteralPath $bak)) { throw }
            Start-Sleep -Milliseconds 300
        }
    }
} catch {
    Remove-Item -LiteralPath $sib -Force -ErrorAction SilentlyContinue
    if ((Test-Path -LiteralPath $cur) -and (-not $replacementAttempted -or -not (Test-Path -LiteralPath $bak))) {
        Start-Process -FilePath $cur -WorkingDirectory $dir -WindowStyle Hidden
    }
    exit 1
}

$env:OV_READY_TOKEN = $token
$child = $null
try {
    $child = Start-Process -FilePath $cur -WorkingDirectory $dir -WindowStyle Hidden -PassThru
} catch {
    # Failure to start is handled by the same single rollback as early exit.
} finally {
    Remove-Item Env:OV_READY_TOKEN -ErrorAction SilentlyContinue
}
if ($child) {
    for ($i = 0; $i -lt 120; $i++) {
        if ((Test-Path -LiteralPath $marker) -or $child.WaitForExit(250)) { break }
    }
    if (Test-Path -LiteralPath $marker) {
        Remove-Item -LiteralPath $marker, $bak -Force
        exit 0
    }
    # A slow but live process still owns the executable. Preserve the backup.
    if (-not $child.HasExited) { exit 2 }
}
[IO.File]::Replace($bak, $cur, $sib)
Remove-Item -LiteralPath $sib -Force -ErrorAction SilentlyContinue
Start-Process -FilePath $cur -WorkingDirectory $dir -WindowStyle Hidden
exit 1
