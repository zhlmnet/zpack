$ErrorActionPreference = "Stop"

Write-Host "[1/3] Building zpack.exe (Release)..." -ForegroundColor Cyan
cargo build --release --bin zpack
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[2/3] Building standalone installer zpack-setup.exe..." -ForegroundColor Cyan
cargo build --release --bin zpack-setup --features installer
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force -Path dist | Out-Null
$outExe = "dist\ZPack-Setup-0.2.0.exe"
Copy-Item "target\release\zpack-setup.exe" $outExe -Force

$sizeKB = [math]::Round((Get-Item $outExe).Length / 1KB, 1)
Write-Host "[3/3] Done! Installer created: $outExe ($sizeKB KB)" -ForegroundColor Green

$iscc = Get-Command iscc -ErrorAction SilentlyContinue
if ($iscc) {
    Write-Host "[Optional] Inno Setup detected, also building Inno installer..." -ForegroundColor Cyan
    & $iscc.Source "installer\zpack.iss"
}
