# Package the Windows release of Cavesson:
#   dist/cavesson-<version>-windows-<arch>.zip  (+ a dist/SHA256SUMS line)
#
# Usage (PowerShell, from anywhere in the repo):
#   pwsh scripts/package-windows.ps1
#   pwsh scripts/package-windows.ps1 -Target x86_64-pc-windows-msvc -NoBuild
param(
    [string]$Target = "x86_64-pc-windows-msvc",
    [switch]$NoBuild
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Set-Location $root

function Log($msg) { Write-Host "==> $msg" }

$versionLine = Get-Content "Cargo.toml" | Where-Object { $_ -match '^version\s*=\s*"([^"]+)"' } | Select-Object -First 1
if (-not $versionLine) { throw "cannot read version from Cargo.toml" }
$version = ([regex]'^version\s*=\s*"([^"]+)"').Match($versionLine).Groups[1].Value

$arch = ($Target -split '-')[0]
$name = "cavesson-$version-windows-$arch"
$stage = "dist/$name"

$bins = @(
    @{ Path = "target/$Target/release/cavesson.exe";         Out = "cavesson.exe" }
    @{ Path = "tui/target/$Target/release/cavesson-tui.exe"; Out = "cavesson-tui.exe" }
    @{ Path = "gui/target/$Target/release/cavesson-gui.exe"; Out = "cavesson-gui.exe" }
)

if (-not $NoBuild) {
    Log "building CLI for $Target (release)"
    cargo build --release --locked --target $Target
    if ($LASTEXITCODE -ne 0) { throw "cargo build (CLI) failed" }
    Log "building TUI for $Target (release)"
    cargo build --release --locked --target $Target --manifest-path tui/Cargo.toml
    if ($LASTEXITCODE -ne 0) { throw "cargo build (TUI) failed" }
    Log "building cavesson-gui for $Target (release, FLTK bundled)"
    cargo build --release --locked --target $Target --manifest-path gui/Cargo.toml --features bundled
    if ($LASTEXITCODE -ne 0) { throw "cargo build (GUI) failed" }
}

foreach ($b in $bins) {
    if (-not (Test-Path $b.Path)) { throw "binary not found: $($b.Path) (re-run without -NoBuild)" }
}

Log "staging $stage"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Path $stage | Out-Null
foreach ($b in $bins) { Copy-Item $b.Path (Join-Path $stage $b.Out) }
Copy-Item "gui/icons/icon.ico" (Join-Path $stage "cavesson.ico")
Copy-Item "README.md" (Join-Path $stage "README.md")

$readme = @"
cavesson $version for Windows ($arch)

  cavesson.exe      CLI / REPL  (cavesson.exe chat | run | sessions | config ...)
  cavesson-tui.exe  full-screen terminal UI (runs as: cavesson.exe tui)
  cavesson-gui.exe  desktop GUI (double-click it, or: cavesson-gui.exe [PATH])

Add this folder to PATH to run cavesson from any directory. All three front-ends
share one engine and the same sessions (.agent\state.db).

Notes:
  * run_command executes through PowerShell.
  * A cancelled command is killed with Child::kill; Windows Job Objects (killing
    the whole process tree) are not implemented yet. WSL2 is recommended for
    shell-heavy or sandbox-sensitive work.
"@
Set-Content -Path (Join-Path $stage "README.txt") -Value $readme -Encoding UTF8

Log "packaging dist/$name.zip"
$zip = "dist/$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal
Remove-Item -Recurse -Force $stage

$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
$line = "$hash  $name.zip"
$sums = "dist/SHA256SUMS"
if (Test-Path $sums) {
    $kept = Get-Content $sums | Where-Object { $_ -notmatch [regex]::Escape("  $name.zip") }
    Set-Content -Path $sums -Value (@($kept) + $line)
} else {
    Set-Content -Path $sums -Value $line
}
Get-Content $sums
Log "done: $zip"