# Run in Windows PowerShell 5.1. All executables are inert fixtures in a fresh directory.
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ('ov update ' + [Guid]::NewGuid().ToString('N'))
$script = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'apply-update.ps1'))
$script = $script.Replace('WaitForExit(30000)', 'WaitForExit(150)').Replace('$i -lt 120', '$i -lt 4')
$fixture = @'
using System;
using System.IO;
using System.Reflection;
public class Fixture {
    public static void Main() {
        var exe = Assembly.GetExecutingAssembly().Location;
        var token = Environment.GetEnvironmentVariable("OV_READY_TOKEN");
        if (String.IsNullOrEmpty(token)) { File.WriteAllText(exe + ".restarted", "old"); return; }
        if (File.Exists(exe + ".crash")) return;
        if (File.Exists(exe + ".slow")) {
            File.WriteAllText(exe + ".slow", System.Diagnostics.Process.GetCurrentProcess().Id.ToString());
            System.Threading.Thread.Sleep(2500);
            return;
        }
        File.WriteAllText(Path.ChangeExtension(exe, "ready-" + token), "ok");
    }
}
'@
try {
    $null = New-Item -ItemType Directory -Path $root
    $old = Join-Path $root 'old.exe'
    $new = Join-Path $root 'new.exe'
    Add-Type -TypeDefinition $fixture -OutputAssembly $old -OutputType ConsoleApplication
    Add-Type -TypeDefinition ($fixture.Replace('class Fixture', 'class Updated')) -OutputAssembly $new -OutputType ConsoleApplication
    $oldHash = (Get-FileHash -LiteralPath $old).Hash
    $newHash = (Get-FileHash -LiteralPath $new).Hash
    foreach ($case in 'success','crash','digest','busy','slow','backup','backup-crash','backup-digest','backup-busy','backup-slow','backup-locked') {
        $cur = Join-Path $root ($case + '.exe')
        $bak = $cur + '.old'
        $hasPriorBackup = $case.StartsWith('backup')
        $crash = $case.EndsWith('crash')
        $digestMismatch = $case.EndsWith('digest')
        $busy = $case.EndsWith('busy')
        $slow = $case.EndsWith('slow')
        $locked = $case -eq 'backup-locked'
        Copy-Item -LiteralPath $old -Destination $cur
        if ($crash) { [IO.File]::WriteAllText($cur + '.crash', '') }
        if ($slow) { [IO.File]::WriteAllText($cur + '.slow', '') }
        if ($hasPriorBackup) { [IO.File]::WriteAllText($bak, 'preserve') }
        $proc = New-Object System.Diagnostics.Process
        $proc.StartInfo.FileName = Join-Path $PSHOME 'powershell.exe'
        $proc.StartInfo.UseShellExecute = $false
        $proc.StartInfo.CreateNoWindow = $true
        $proc.StartInfo.Arguments = '-NoProfile -NonInteractive -Command ' + $script
        $vars = $proc.StartInfo.EnvironmentVariables
        $vars['OV_CUR'] = $cur
        $vars['OV_NEW'] = $new
        $vars['OV_BAK'] = $bak
        $vars['OV_PID'] = if ($busy) { [string]$PID } else { '2147483647' }
        $vars['OV_SHA256'] = if ($digestMismatch) { $oldHash } else { $newHash }
        $lock = if ($locked) { [IO.File]::Open($bak, 'Open', 'Read', 'None') }
        try {
            $null = $proc.Start()
            if (-not $proc.WaitForExit(15000)) { throw "Timeout in $case" }
        } finally {
            if ($lock) { $lock.Dispose() }
        }
        $success = $case -in 'success','backup'
        $expectedCode = if ($success) { 0 } elseif ($slow) { 2 } else { 1 }
        $expectedHash = if ($success -or $slow) { $newHash } else { $oldHash }
        if ($proc.ExitCode -ne $expectedCode -or (Get-FileHash -LiteralPath $cur).Hash -ne $expectedHash) {
            throw "Unexpected replacement in $case (exit $($proc.ExitCode))"
        }
        $archives = [IO.Directory]::GetFiles($root, [IO.Path]::GetFileName($bak) + '.previous-*')
        $archived = $hasPriorBackup -and -not ($digestMismatch -or $busy -or $locked)
        if ($archived) {
            if ($archives.Length -ne 1 -or [IO.File]::ReadAllText($archives[0]) -ne 'preserve') {
                throw "Previous backup was not preserved in $case"
            }
        } elseif ($archives.Length -ne 0) {
            throw "Unexpected archived backup in $case"
        }
        if ($hasPriorBackup -and -not $archived) {
            if ([IO.File]::ReadAllText($bak) -ne 'preserve') { throw "Overwrote backup in $case" }
        } elseif ($slow) {
            if ((Get-FileHash -LiteralPath $bak).Hash -ne $oldHash) { throw 'Lost backup' }
        } elseif (Test-Path -LiteralPath $bak) { throw "Unexpected backup in $case" }
        if ($slow) {
            $child = Get-Process -Id ([int][IO.File]::ReadAllText($cur + '.slow')) -ErrorAction SilentlyContinue
            if ($child -and -not $child.WaitForExit(5000)) { throw "Slow app did not exit in $case" }
        }
        if ($crash -or $digestMismatch -or $locked) {
            for ($i = 0; $i -lt 30 -and -not (Test-Path -LiteralPath ($cur + '.restarted')); $i++) { Start-Sleep -Milliseconds 100 }
            if (-not (Test-Path -LiteralPath ($cur + '.restarted'))) { throw "Old app not restarted in $case" }
        }
        Write-Output "PASS $case"
    }
} finally {
    if ((Test-Path -LiteralPath $root) -and (Resolve-Path -LiteralPath $root).Path -eq $root) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
