# Proves that a Sprite binary uses the ConPTY placed beside it, and still works
# without it.
#
#   packaging\windows\test-conpty.ps1 -Bench target\debug\sprite-term-bench.exe
#
# Runs the terminal benchmark from a scratch directory, with and without the two
# files, and looks for an OpenConsole.exe started from that directory. The
# timings are not judged: a shared runner is too noisy for that.

param(
    [Parameter(Mandatory = $true)]
    [string]$Bench
)

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$benchPath = (Resolve-Path $Bench).Path
$root = Join-Path $repoRoot "target\conpty-test"
if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }

function Test-Host([string]$name, [bool]$sideload) {
    $directory = Join-Path $root $name
    New-Item -ItemType Directory -Force -Path $directory | Out-Null
    $exe = Join-Path $directory "sprite-term-bench.exe"
    Copy-Item -LiteralPath $benchPath -Destination $exe
    # The benchmark's test child is built beside it.
    Get-ChildItem -Path (Split-Path $benchPath) -Filter "sprite-child.*" -File |
        Where-Object { $_.Extension -in ".exe", ".stamp" } |
        Copy-Item -Destination $directory
    if ($sideload) {
        & (Join-Path $PSScriptRoot "fetch-conpty.ps1") -Destination $directory
    }

    $process = Start-Process -FilePath $exe -WorkingDirectory $directory -PassThru -NoNewWindow `
        -ArgumentList "--samples", "3", "--output", "report.json", "--output-bytes", "65536"
    # Reading the handle now is what makes ExitCode available after the exit.
    $null = $process.Handle
    $hostPath = Join-Path $directory "OpenConsole.exe"
    $sawHost = $false
    $deadline = (Get-Date).AddMinutes(5)
    while (-not $process.HasExited) {
        if ((Get-Date) -gt $deadline) {
            $process.Kill()
            throw "${name}: the benchmark did not finish"
        }
        if (-not $sawHost) {
            $sawHost = [bool](Get-Process -Name OpenConsole -ErrorAction SilentlyContinue |
                Where-Object { $_.Path -ieq $hostPath })
        }
        Start-Sleep -Milliseconds 10
    }
    $process.WaitForExit()
    if ($process.ExitCode -ne 0) { throw "${name}: the benchmark exited $($process.ExitCode)" }
    if ($sawHost -ne $sideload) {
        throw "${name}: expected sideloaded OpenConsole = $sideload, saw $sawHost"
    }
    Write-Host "${name}: ok, OpenConsole = $sawHost"
}

Test-Host "inbox" $false
Test-Host "sideloaded" $true
