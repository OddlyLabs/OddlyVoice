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
        if (File.Exists(exe + ".slow")) { System.Threading.Thread.Sleep(2500); return; }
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
    foreach ($case in 'success','crash','digest','backup','busy','slow') {
        $cur = Join-Path $root ($case + '.exe')
        Copy-Item -LiteralPath $old -Destination $cur
        if ($case -eq 'crash' -or $case -eq 'slow') { [IO.File]::WriteAllText($cur + '.' + $case, '') }
        if ($case -eq 'backup') { [IO.File]::WriteAllText($cur + '.old', 'preserve') }
        $proc = New-Object System.Diagnostics.Process
        $proc.StartInfo.FileName = Join-Path $PSHOME 'powershell.exe'
        $proc.StartInfo.UseShellExecute = $false
        $proc.StartInfo.CreateNoWindow = $true
        $proc.StartInfo.Arguments = '-NoProfile -NonInteractive -Command ' + $script
        $vars = $proc.StartInfo.EnvironmentVariables
        $vars['OV_CUR'] = $cur
        $vars['OV_NEW'] = $new
        $vars['OV_BAK'] = $cur + '.old'
        $vars['OV_PID'] = if ($case -eq 'busy') { [string]$PID } else { '2147483647' }
        $vars['OV_SHA256'] = if ($case -eq 'digest') { $oldHash } else { $newHash }
        $null = $proc.Start()
        if (-not $proc.WaitForExit(15000)) { throw "Timeout in $case" }
        $expectedCode = if ($case -eq 'success') { 0 } elseif ($case -eq 'slow') { 2 } else { 1 }
        $expectedHash = if ($case -in 'success','slow') { $newHash } else { $oldHash }
        if ($proc.ExitCode -ne $expectedCode -or (Get-FileHash -LiteralPath $cur).Hash -ne $expectedHash) {
            throw "Unexpected replacement in $case (exit $($proc.ExitCode))"
        }
        if ($case -eq 'backup') {
            if ([IO.File]::ReadAllText($cur + '.old') -ne 'preserve') { throw 'Overwrote backup' }
        } elseif ($case -eq 'slow') {
            if ((Get-FileHash -LiteralPath ($cur + '.old')).Hash -ne $oldHash) { throw 'Lost backup' }
            Start-Sleep -Seconds 3
        } elseif (Test-Path -LiteralPath ($cur + '.old')) { throw "Unexpected backup in $case" }
        if ($case -in 'crash','digest') {
            for ($i = 0; $i -lt 30 -and -not (Test-Path -LiteralPath ($cur + '.restarted')); $i++) { Start-Sleep -Milliseconds 100 }
            if (-not (Test-Path -LiteralPath ($cur + '.restarted'))) { throw 'Old app not restarted' }
        }
        Write-Output "PASS $case"
    }
} finally {
    if ((Test-Path -LiteralPath $root) -and (Resolve-Path -LiteralPath $root).Path -eq $root) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
