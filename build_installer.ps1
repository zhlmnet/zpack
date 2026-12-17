$ErrorActionPreference = "Stop"

Write-Host "[1/3] Building newrar.exe (Release)..." -ForegroundColor Cyan
cargo build --release --bin newrar

Write-Host "[2/3] Building standalone installer newrar-setup.exe..." -ForegroundColor Cyan
cargo build --release --bin newrar-setup --features installer

New-Item -ItemType Directory -Force -Path dist | Out-Null
$outExe = "dist\NewRAR-Setup-0.2.0.exe"
Copy-Item "target\release\newrar-setup.exe" $outExe -Force

$sizeKB = [math]::Round((Get-Item $outExe).Length / 1KB, 1)
Write-Host "[3/3] Done! Installer created: $outExe ($sizeKB KB)" -ForegroundColor Green

$iscc = Get-Command iscc -ErrorAction SilentlyContinue
if ($iscc) {
    Write-Host "[Optional] Inno Setup detected, also building Inno installer..." -ForegroundColor Cyan
    & $iscc.Source "installer\newrar.iss"
}
