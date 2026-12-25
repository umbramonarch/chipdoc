param(
    [switch]$VerifyManifest,
    [string]$Arch = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$BinDir = Join-Path $RepoRoot "bin"
$PdfiumVersion = "chromium/8230"

$Manifest = @{
    "win-x64"     = @{ File = "pdfium-win-x64.tgz";     Lib = "pdfium.dll";      RelPath = "bin\pdfium.dll";      Sha256 = "87e9e231c61305fb571cd18e2fa19f9d95a2f3604bd2214a82153da9bfaebdfa" }
    "win-arm64"   = @{ File = "pdfium-win-arm64.tgz";   Lib = "pdfium.dll";      RelPath = "bin\pdfium.dll";      Sha256 = "30d2aa5c8f29a75bb3cb4c722c41231b4c81eb0712125f1fc36a19d08e6d5fe9" }
    "linux-x64"   = @{ File = "pdfium-linux-x64.tgz";   Lib = "libpdfium.so";    RelPath = "lib/libpdfium.so";    Sha256 = "c6574db9540041abed514ec5ab51a764a281b9c36bee764b81397ac39ead63a8" }
    "linux-arm64" = @{ File = "pdfium-linux-arm64.tgz"; Lib = "libpdfium.so";    RelPath = "lib/libpdfium.so";    Sha256 = "2aa7b6864f8640a3d529ccbb9658c57c43a95eb311e0e6eafcf663dd44ae5842" }
    "mac-x64"     = @{ File = "pdfium-mac-x64.tgz";     Lib = "libpdfium.dylib"; RelPath = "lib/libpdfium.dylib"; Sha256 = "2904d29403216a75542c0aa4e3a93854962f46d1ec5cbbc1dac4dd5a4c817a0d" }
    "mac-arm64"   = @{ File = "pdfium-mac-arm64.tgz";   Lib = "libpdfium.dylib"; RelPath = "lib/libpdfium.dylib"; Sha256 = "ff40366e606f1e8fc60a1bc263794f386ec6ce0c891f714d87f2e7c38e324110" }
}

if ($VerifyManifest) {
    foreach ($key in ($Manifest.Keys | Sort-Object)) {
        $entry = $Manifest[$key]
        if ($entry.Sha256 -notmatch "^[0-9a-f]{64}$") {
            throw "Invalid SHA-256 entry for $key"
        }
        Write-Host "[ok] $key ($PdfiumVersion): $($entry.File) sha256=$($entry.Sha256)"
    }
    exit 0
}

function Resolve-PlatformKey([string]$RequestedArch) {
    $cpu = if (-not [string]::IsNullOrWhiteSpace($RequestedArch)) {
        $RequestedArch.ToLowerInvariant()
    } else {
        [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()
    }
    $archSlug = switch ($cpu) {
        "x64"   { "x64" }
        "amd64" { "x64" }
        "arm64" { "arm64" }
        "aarch64" { "arm64" }
        default { throw "Unsupported CPU architecture: $cpu" }
    }
    if ($IsWindows -or $env:OS -eq "Windows_NT") {
        return "win-$archSlug"
    }
    if ($IsMacOS) {
        return "mac-$archSlug"
    }
    return "linux-$archSlug"
}

$PlatformKey = Resolve-PlatformKey $Arch
$Spec = $Manifest[$PlatformKey]
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
$TargetLib = Join-Path $BinDir $Spec.Lib
$StampFile = Join-Path $BinDir "$($Spec.Lib).sha256"

if ((Test-Path $TargetLib) -and (Test-Path $StampFile)) {
    $Recorded = (Get-Content $StampFile -Raw).Trim()
    if ($Recorded -eq $Spec.Sha256) {
        Write-Host "[ok] Verified PDFium library already present at $TargetLib ($PdfiumVersion)"
        exit 0
    }
}

$ArchiveUrl = "https://github.com/bblanchon/pdfium-binaries/releases/download/$PdfiumVersion/$($Spec.File)"
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("chipdoc-pdfium-" + [Guid]::NewGuid().ToString("N"))
$TempTgz = Join-Path $TempDir $Spec.File
$TempExtract = Join-Path $TempDir "extract"
New-Item -ItemType Directory -Force -Path $TempExtract | Out-Null

try {
    Write-Host "Downloading $ArchiveUrl ..."
    curl.exe -fsSL $ArchiveUrl -o $TempTgz
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to download $ArchiveUrl"
    }

    $ActualHash = (Get-FileHash -Path $TempTgz -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $Spec.Sha256) {
        throw "SHA-256 verification failed for $($Spec.File): expected $($Spec.Sha256), got $ActualHash"
    }

    tar -xzf $TempTgz -C $TempExtract
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to extract $TempTgz"
    }

    $ExtractedLib = Join-Path $TempExtract $Spec.RelPath
    if (-not (Test-Path $ExtractedLib)) {
        throw "Missing expected library $ExtractedLib inside archive"
    }

    $TempTarget = "$TargetLib.tmp"
    Copy-Item -Path $ExtractedLib -Destination $TempTarget -Force
    Move-Item -Path $TempTarget -Destination $TargetLib -Force
    [System.IO.File]::WriteAllText($StampFile, "$($Spec.Sha256)`n", (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "[ok] Installed SHA-256 verified $($Spec.Lib) ($PlatformKey, $PdfiumVersion) -> $TargetLib"
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
