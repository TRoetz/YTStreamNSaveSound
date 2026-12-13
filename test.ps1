# test.ps1 - record "JORDAN x SIANGYOO" ( https://youtu.be/n_ykkvjyqpU )
# Plays the audio to the default output device AND saves it to "<title>.wav".
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File test.ps1
#
# Stop the recording with Ctrl+C.

$ErrorActionPreference = "Stop"

$root = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
$ytss = Join-Path $root "target\release\ytss.exe"
$url  = "https://youtu.be/n_ykkvjyqpU"

# Guard: never run two recordings at once (double playback + same output file).
$existing = Get-Process ytss -ErrorAction SilentlyContinue
if ($existing) {
    $procIds = ($existing | ForEach-Object { $_.Id }) -join ", "
    Write-Host "ytss is already recording (PID $procIds). Stop it first, then re-run:" -ForegroundColor Yellow
    Write-Host "  Stop-Process -Id $procIds"
    exit 1
}

if (-not (Test-Path $ytss)) {
    Write-Host "ytss.exe not found - building (release)..."
    cargo build --release --manifest-path (Join-Path $root "Cargo.toml")
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}

Set-Location $root
Write-Host "Recording $url"
Write-Host "  -> plays to default device, saves 'JORDAN x SIANGYOO.wav' in $root (Ctrl+C to stop)"
& $ytss watch $url --cookies-from-browser firefox
exit $LASTEXITCODE
