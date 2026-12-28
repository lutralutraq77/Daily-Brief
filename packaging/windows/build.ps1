# Builds the Windows release into dist\windows\DailyBrief\. Needs Rust.
#   powershell -ExecutionPolicy Bypass -File packaging\windows\build.ps1

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$app = Join-Path $root 'dist\windows\DailyBrief'

Push-Location $root
try {
    cargo build --release --locked --features windowless
    if ($LASTEXITCODE -ne 0) { throw "cargo exited $LASTEXITCODE" }

    # Copied over the top: the program keeps its data in this folder too.
    New-Item -ItemType Directory -Path $app -Force | Out-Null
    Copy-Item target\release\dailybrief.exe (Join-Path $app 'DailyBrief.exe') -Force
    Copy-Item target\release\dailybriefw.exe (Join-Path $app 'DailyBriefw.exe') -Force
    Copy-Item config.example.json, README.md, packaging\windows\READ-ME-FIRST.txt $app -Force
    Get-ChildItem $app -File | ForEach-Object { "  {0,-22} {1,8:N0} KB" -f $_.Name, ($_.Length / 1KB) }
} finally {
    Pop-Location
}
