<#
.SYNOPSIS
    Uploads the packaged plugin zip and plugins.json catalogue to your Echo VR Launcher
    SFTP dev folder in a single batch session (files/ first, then plugins.json).
#>
param(
    [Parameter(Mandatory)]
    [string]$SftpTarget,
    [int]$Port = 2999
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$ReleaseDir = Join-Path $Root "release"
$CataloguePath = Join-Path $ReleaseDir "plugins.json"

if (-not (Test-Path $CataloguePath)) {
    throw "release\plugins.json not found. Run .\build.ps1 first."
}

$Catalogue = Get-Content $CataloguePath -Raw | ConvertFrom-Json
$Entry = $Catalogue.plugins[0]
$ZipName = Split-Path -Leaf $Entry.url
$ZipPath = Join-Path $ReleaseDir $ZipName

if (-not (Test-Path $ZipPath)) {
    throw "Plugin zip $ZipPath not found."
}

# Use forward slashes for OpenSSH sftp batch paths on Windows.
$ZipFwd = $ZipPath -replace '\\', '/'
$CatFwd = $CataloguePath -replace '\\', '/'

$BatchFile = Join-Path $env:TEMP "echovr-ha-sftp-batch.txt"
@"
put "$ZipFwd" files/$ZipName
put "$CatFwd" plugins.json
ls -la files
"@ | Set-Content -Path $BatchFile -Encoding ASCII

try {
    Write-Host "==> Uploading $ZipName and plugins.json to $SftpTarget (port $Port)..." -ForegroundColor Cyan
    sftp -b $BatchFile -P $Port $SftpTarget
    if ($LASTEXITCODE -ne 0) {
        throw "sftp exited with code $LASTEXITCODE"
    }
    Write-Host "==> Upload complete! Press Refresh on the launcher's Plugins page." -ForegroundColor Green
} finally {
    Remove-Item $BatchFile -ErrorAction SilentlyContinue
}
