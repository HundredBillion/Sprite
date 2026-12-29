# Fetches Microsoft's redistributable ConPTY and extracts the two x64 files that
# belong beside sprite.exe.
#
#   packaging\windows\fetch-conpty.ps1 -Destination <directory>
#
# portable-pty loads `conpty.dll` from the executable's directory when there is
# one, and that DLL starts the `OpenConsole.exe` next to it. Without them Sprite
# uses the console host built into Windows, which is slower to show typed text
# and drops Kitty graphics.
#
# The package is pinned by version and SHA-256 and cached under
# `target\conpty`, so only the first run needs the network.

param(
    [Parameter(Mandatory = $true)]
    [string]$Destination
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$version = "1.25.261109001"
$sha256 = "3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09"
$id = "microsoft.windows.console.conpty"
$url = "https://api.nuget.org/v3-flatcontainer/$id/$version/$id.$version.nupkg"
$entries = @(
    "runtimes/win-x64/native/conpty.dll",
    "build/native/runtimes/x64/OpenConsole.exe"
)

function Get-PackageHash([string]$path) {
    (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$cache = Join-Path $repoRoot "target\conpty"
$package = Join-Path $cache "$id.$version.nupkg"
New-Item -ItemType Directory -Force -Path $cache, $Destination | Out-Null

if (-not (Test-Path -LiteralPath $package) -or (Get-PackageHash $package) -ne $sha256) {
    $download = "$package.download"
    Write-Host "==> downloading ConPTY $version"
    Invoke-WebRequest -Uri $url -OutFile $download -UseBasicParsing
    $actual = Get-PackageHash $download
    if ($actual -ne $sha256) {
        Remove-Item -LiteralPath $download -Force
        throw "ConPTY SHA-256 mismatch: expected $sha256, got $actual"
    }
    Move-Item -LiteralPath $download -Destination $package -Force
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::OpenRead($package)
try {
    foreach ($name in $entries) {
        $entry = $archive.GetEntry($name)
        if (-not $entry) { throw "ConPTY package has no $name" }
        $target = Join-Path $Destination $entry.Name
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true)
        $signature = Get-AuthenticodeSignature -LiteralPath $target
        if ($signature.Status -ne "Valid" -or
            $signature.SignerCertificate.Subject -notmatch "(^|, )O=Microsoft Corporation(,|$)") {
            throw "$($entry.Name) is not validly signed by Microsoft: $($signature.Status)"
        }
    }
} finally {
    $archive.Dispose()
}
