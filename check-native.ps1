# Developer only. Users of windows-x64/OpenNotionBridge-Rust.exe do not need Cargo or Python.
[CmdletBinding()]
param([string]$Target = 'x86_64-pc-windows-msvc')
$ErrorActionPreference = 'Stop'
$env:CARGO_BUILD_JOBS = '4'
$installed = Join-Path $env:USERPROFILE '.cargo\bin'
if (Test-Path -LiteralPath (Join-Path $installed 'cargo.exe')) { $env:Path = $installed + ';' + $env:Path }
function CargoStep([string[]]$Arguments) {
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) { throw ('cargo ' + ($Arguments -join ' ') + ' failed') }
}
Push-Location $PSScriptRoot
try {
    CargoStep @('fmt','--all','--','--check')
    CargoStep @('clippy','--locked','--all-targets','--no-default-features','--target',$Target,'--','-D','warnings')
    CargoStep @('clippy','--locked','--all-targets','--all-features','--target',$Target,'--','-D','warnings')
    CargoStep @('test','--locked','--release','--no-default-features','--target',$Target)
    CargoStep @('test','--locked','--features','kompas','--target',$Target)
    CargoStep @('build','--locked','--release','--no-default-features','--target',$Target)
    $exe = Join-Path $PSScriptRoot ('target\' + $Target + '\release\OpenNotionBridge-Rust.exe')
    & $exe --self-test
    if ($LASTEXITCODE -ne 0) { throw 'release EXE self-test failed' }
    Get-FileHash -Algorithm SHA256 -LiteralPath $exe
} finally { Pop-Location }
