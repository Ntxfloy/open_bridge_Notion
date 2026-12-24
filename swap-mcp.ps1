# Swap staged OpenNotionBridge-Rust.new.exe into place and restart the MCP bridge.
$ErrorActionPreference = 'Stop'
$rel = Join-Path $PSScriptRoot 'target\x86_64-pc-windows-msvc\release'
$cur = Join-Path $rel 'OpenNotionBridge-Rust.exe'
$new = Join-Path $rel 'OpenNotionBridge-Rust.new.exe'
$bak = Join-Path $rel 'OpenNotionBridge-Rust.old.exe'

if (-not (Test-Path -LiteralPath $new)) {
    throw "Staged binary not found: $new"
}

Write-Host "Stopping running OpenNotionBridge-Rust..."
Get-Process -Name 'OpenNotionBridge-Rust' -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 600

if (Test-Path -LiteralPath $cur) {
    Copy-Item -LiteralPath $cur -Destination $bak -Force
}
Move-Item -LiteralPath $new -Destination $cur -Force

Write-Host "Verifying self-test on updated binary..."
& $cur --self-test
if ($LASTEXITCODE -ne 0) {
    Write-Warning "Self-test failed! Restoring backup..."
    if (Test-Path -LiteralPath $bak) {
        Copy-Item -LiteralPath $bak -Destination $cur -Force
    }
    throw "Swap aborted due to failed self-test."
}

Write-Host "Starting updated OpenNotionBridge-Rust.exe..."
Start-Process -FilePath $cur -WorkingDirectory $PSScriptRoot
Write-Host "Done. Updated MCP with 60 tools (including 11 ClickUp subagent tools) is running."
