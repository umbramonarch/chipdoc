[CmdletBinding()]
param(
    [Parameter(Mandatory = $false)]
    [ValidateSet("bench", "flamegraph", "timings")]
    [string]$Mode = "bench",

    [Parameter(Mandatory = $false)]
    [string]$OutputDir = "target/profiling"
)

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot
try {
    if (-not (Test-Path $OutputDir)) {
        New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
    }

    switch ($Mode) {
        "bench" {
            $LogFile = Join-Path $OutputDir "pipeline_bench.txt"
            Write-Host "==> Running chipdoc-core pipeline benchmarks..."
            cargo bench -p chipdoc-core -- --nocapture | Tee-Object -FilePath $LogFile
            if ($LASTEXITCODE -ne 0) {
                throw "cargo bench failed with exit code $LASTEXITCODE"
            }
            Write-Host "==> Benchmark report written to $LogFile"
        }
        "flamegraph" {
            $SvgFile = Join-Path $OutputDir "flamegraph.svg"
            Write-Host "==> Generating CPU flamegraph to $SvgFile..."
            cargo flamegraph -p chipdoc-core --bench pipeline_bench -o $SvgFile
            if ($LASTEXITCODE -ne 0) {
                throw "cargo flamegraph failed with exit code $LASTEXITCODE"
            }
            Write-Host "==> Flamegraph written to $SvgFile"
        }
        "timings" {
            Write-Host "==> Running release build with Cargo compilation timing profiling..."
            cargo build --release --timings
            if ($LASTEXITCODE -ne 0) {
                throw "cargo build --timings failed with exit code $LASTEXITCODE"
            }
            $TimingsDir = Join-Path "target" "cargo-timings"
            if (Test-Path $TimingsDir) {
                Copy-Item -Path (Join-Path $TimingsDir "*") -Destination $OutputDir -Force
                Write-Host "==> Cargo compilation timing reports copied to $OutputDir"
            }
        }
    }
}
finally {
    Pop-Location
}
