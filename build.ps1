$ErrorActionPreference = "Stop"
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
$selfc = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained"
if (Test-Path "$selfc\x86_64-w64-mingw32-gcc.exe") {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = "$selfc\x86_64-w64-mingw32-gcc.exe"
}
Push-Location $PSScriptRoot
try {
    cargo build --release
    Write-Host "`nBuild xong: $PSScriptRoot\target\release\rustwall.exe"
} finally {
    Pop-Location
}
