# Build a standalone x64 MSVC executable. Do not package Cargo's local checkout/cache paths.
[CmdletBinding()]
param([switch]$WithKompas,[switch]$Test,[switch]$Package)
$ErrorActionPreference='Stop'
if($WithKompas -and $Package){throw 'The published core EXE intentionally has no CAD feature. Build optional CAD without -Package.'}
$target='x86_64-pc-windows-msvc'
$previousFlags=$env:CARGO_ENCODED_RUSTFLAGS
$previousCL=$env:CL; $previousCFLAGS=$env:CFLAGS_x86_64_pc_windows_msvc
$previousPath=$env:Path
$previousJobs=$env:CARGO_BUILD_JOBS
$u=New-Object Text.UTF8Encoding($false)
Push-Location $PSScriptRoot
try {
    $cargoDir=Join-Path $env:USERPROFILE '.cargo\bin'
    if(Test-Path -LiteralPath (Join-Path $cargoDir 'cargo.exe')){$env:Path=$cargoDir+';'+$env:Path}
    $env:CARGO_BUILD_JOBS='4'
    $flags=@('-C','target-feature=+crt-static')
    $pairs=@(@($env:USERPROFILE,'/build/home'),@($env:CARGO_HOME,'/build/cargo'),@($env:RUSTUP_HOME,'/build/rustup'),@($PSScriptRoot,'/build/src'))
    foreach($pair in $pairs){if([string]::IsNullOrWhiteSpace($pair[0])){continue};$p=[IO.Path]::GetFullPath($pair[0]).TrimEnd('\','/');foreach($v in @($p,$p.Replace('\','/'),('\\?\'+$p))){$flags+=('--remap-path-prefix='+$v+'='+$pair[1])}}
    $env:CARGO_ENCODED_RUSTFLAGS=$flags -join [char]31
    # Rust remapping does not affect MSVC's wide __FILE__ in tree-sitter's assertion messages.
    # Keep the assertions. MSVC 19.44+ enables /pathmap in deterministic mode.
    $maps=@('/experimental:deterministic')
    foreach($pair in $pairs){if(![string]::IsNullOrWhiteSpace($pair[0])){$absolute=[IO.Path]::GetFullPath($pair[0]).TrimEnd('\','/');$maps+=('"/pathmap:'+$absolute+'='+$pair[1]+'"')}}
    $env:CL=(@($previousCL)+$maps -join ' ').Trim()
    $env:CFLAGS_x86_64_pc_windows_msvc=($previousCFLAGS+' /experimental:deterministic').Trim()
    $opts=@('--locked','--release','--target',$target)
    if($WithKompas){$opts+=@('--features','kompas')}else{$opts+='--no-default-features'}
    if($Test){& cargo test @opts;if($LASTEXITCODE){throw 'release tests failed'}}
    & cargo build @opts;if($LASTEXITCODE){throw 'release build failed'}
    $exe=Join-Path $PSScriptRoot ('target\'+$target+'\release\OpenNotionBridge-Rust.exe')
    & $exe --self-test;if($LASTEXITCODE){throw 'release EXE self-test failed'}
    $bytes=[IO.File]::ReadAllBytes($exe)
    $ascii=[Text.Encoding]::ASCII.GetString($bytes)
    $wide=[Text.Encoding]::Unicode.GetString($bytes)
    $unaligned=[Text.Encoding]::Unicode.GetString($bytes,1,$bytes.Length-1)
    foreach($value in @($env:USERPROFILE,$PSScriptRoot)){
        if([string]::IsNullOrWhiteSpace($value)){continue}
        foreach($v in @($value,$value.Replace('\','/'))){if($ascii.IndexOf($v,[StringComparison]::OrdinalIgnoreCase) -ge 0 -or $wide.IndexOf($v,[StringComparison]::OrdinalIgnoreCase) -ge 0 -or $unaligned.IndexOf($v,[StringComparison]::OrdinalIgnoreCase) -ge 0){throw 'private build path in executable; not packaging'}}
    }
    $digest=(Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    if($Package){$d=Join-Path $PSScriptRoot 'windows-x64';[void][IO.Directory]::CreateDirectory($d);[IO.File]::Copy($exe,(Join-Path $d 'OpenNotionBridge-Rust.exe'),$true);[IO.File]::WriteAllText((Join-Path $d 'SHA256SUMS.txt'),($digest+'  OpenNotionBridge-Rust.exe'+"`n"),$u)}
    Write-Output ('RELEASE_BYTES='+$bytes.Length)
    Write-Output ('RELEASE_SHA256='+$digest)
} finally {
    Pop-Location
    $env:CARGO_ENCODED_RUSTFLAGS=$previousFlags
    $env:CL=$previousCL; $env:CFLAGS_x86_64_pc_windows_msvc=$previousCFLAGS
    $env:Path=$previousPath
    $env:CARGO_BUILD_JOBS=$previousJobs
}
