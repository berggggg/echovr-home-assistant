<#
.SYNOPSIS
    Builds echovr-ha-bridge (release) and the Home Assistant Schema 2 WASM launcher plugin,
    validates the component with wasm-tools, and packages the plugin zip + SHA-256.
#>
param(
    [switch]$SkipBridge,
    [switch]$SkipPlugin
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$ReleaseDir = Join-Path $Root "release"
New-Item -ItemType Directory -Force -Path $ReleaseDir | Out-Null

if (-not $SkipBridge) {
    Write-Host "==> Building echovr-ha-bridge (release)..." -ForegroundColor Cyan
    cargo build --release --manifest-path (Join-Path $Root "bridge\Cargo.toml")
    $BridgeExe = Join-Path $Root "bridge\target\release\echovr-ha-bridge.exe"
    Copy-Item $BridgeExe (Join-Path $ReleaseDir "echovr-ha-bridge.exe") -Force
    $BridgeHash = (Get-FileHash (Join-Path $ReleaseDir "echovr-ha-bridge.exe") -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "    Bridge: release\echovr-ha-bridge.exe (sha256: $BridgeHash)"
}

if (-not $SkipPlugin) {
    Write-Host "==> Building home-assistant WASM plugin..." -ForegroundColor Cyan
    cargo build --release --target wasm32-unknown-unknown --manifest-path (Join-Path $Root "plugin\Cargo.toml") -p home-assistant
    $CoreWasm = Join-Path $Root "plugin\target\wasm32-unknown-unknown\release\home_assistant.wasm"
    $DistDir = Join-Path $Root "plugin\dist"
    $OutWasm = Join-Path $DistDir "plugin.wasm"

    wasm-tools component new $CoreWasm -o $OutWasm
    wasm-tools validate --features component-model $OutWasm

    $Manifest = Get-Content (Join-Path $DistDir "plugin.json") -Raw | ConvertFrom-Json
    $Version = $Manifest.version
    $ZipName = "home-assistant-$Version.zip"
    $ZipPath = Join-Path $ReleaseDir $ZipName
    if (Test-Path $ZipPath) { Remove-Item $ZipPath -Force }

    Compress-Archive -Path (Join-Path $DistDir "plugin.json"), (Join-Path $DistDir "plugin.wasm"), (Join-Path $DistDir "README.md") -DestinationPath $ZipPath -CompressionLevel Optimal

    $ZipSize = (Get-Item $ZipPath).Length
    $ZipHash = (Get-FileHash $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "    Plugin: release\$ZipName ($ZipSize bytes, sha256: $ZipHash)"

    $Catalogue = [ordered]@{
        schema = 1
        plugins = @(
            [ordered]@{
                id = $Manifest.id
                name = $Manifest.name
                summary = $Manifest.summary
                author = $Manifest.author
                version = $Version
                url = "files/$ZipName"
                sha256 = $ZipHash
                size = $ZipSize
                homepage = "https://github.com/berggggg/echovr-home-assistant"
                icon = $Manifest.icon
            }
        )
    }
    $CataloguePath = Join-Path $ReleaseDir "plugins.json"
    ($Catalogue | ConvertTo-Json -Depth 5) | Set-Content -Path $CataloguePath -Encoding UTF8
    Write-Host "    Catalogue: release\plugins.json"
}

Write-Host "==> Done." -ForegroundColor Green
