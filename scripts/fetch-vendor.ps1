<#
.SYNOPSIS
    Downloads pinned official vendor binaries for Sidestep-GT into ./vendor.
.DESCRIPTION
    Fetches:
      - usque.exe (Diniboy1123/usque MASQUE Cloudflare WARP client)
      - sing-box.exe (SagerNet/sing-box TUN/proxy core)
      - wintun.dll (Official signed Wintun 0.14.1 amd64 DLL, SHA-256 verified)
      - winws.exe, cygwin1.dll, WinDivert.dll, WinDivert64.sys, and fake payload bins (bol-van/zapret-win-bundle)
#>
[CmdletBinding()]
param(
    [switch]$Force
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Root = Split-Path -Parent $PSScriptRoot
$VendorDir = Join-Path $Root "vendor"
$TempDir = Join-Path $env:TEMP ("sidestep-gt-fetch-" + [Guid]::NewGuid().ToString("N"))

New-Item -ItemType Directory -Force -Path $VendorDir | Out-Null
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null

function Get-LatestGitHubAssetUrl {
    param(
        [string]$Repo,
        [string]$Pattern
    )
    $headers = @{ "User-Agent" = "sidestep-gt-fetcher" }
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers $headers
    $asset = $release.assets | Where-Object { $_.name -like $Pattern } | Select-Object -First 1
    if (-not $asset) {
        throw "Could not find asset matching '$Pattern' in $Repo latest release ($($release.tag_name))."
    }
    return @{
        Url = $asset.browser_download_url
        Name = $asset.name
        Tag = $release.tag_name
    }
}

try {
    $wintunDst = Join-Path $VendorDir "wintun.dll"
    if ($Force -or -not (Test-Path $wintunDst)) {
        Write-Host "[1/4] Fetching Wintun 0.14.1..."
        $wintunZip = Join-Path $TempDir "wintun.zip"
        Invoke-WebRequest -Uri "https://www.wintun.net/builds/wintun-0.14.1.zip" -OutFile $wintunZip
        $expectedHash = "07C256185D6EE3652E09FA55C0B673E2624B565E02C4B9091C79CA7D2F24EF51"
        $actualHash = (Get-FileHash -Algorithm SHA256 $wintunZip).Hash
        if ($actualHash -ne $expectedHash) {
            throw "Wintun SHA-256 mismatch! Expected $expectedHash, got $actualHash"
        }
        $wintunEx = Join-Path $TempDir "wintun"
        Expand-Archive -Path $wintunZip -DestinationPath $wintunEx -Force
        Copy-Item (Join-Path $wintunEx "wintun\bin\amd64\wintun.dll") $wintunDst -Force
        Write-Host "  -> wintun.dll ready"
    }

    $usqueDst = Join-Path $VendorDir "usque.exe"
    if ($Force -or -not (Test-Path $usqueDst)) {
        Write-Host "[2/4] Fetching Diniboy1123/usque..."
        $info = Get-LatestGitHubAssetUrl -Repo "Diniboy1123/usque" -Pattern "*windows_amd64*.zip"
        $zipPath = Join-Path $TempDir $info.Name
        Invoke-WebRequest -Uri $info.Url -OutFile $zipPath
        $exDir = Join-Path $TempDir "usque"
        Expand-Archive -Path $zipPath -DestinationPath $exDir -Force
        $exe = Get-ChildItem -Path $exDir -Filter "usque.exe" -Recurse | Select-Object -First 1
        if (-not $exe) { throw "usque.exe not found inside $($info.Name)" }
        Copy-Item $exe.FullName $usqueDst -Force
        Write-Host "  -> usque.exe ($($info.Tag)) ready"
    }

    $singDst = Join-Path $VendorDir "sing-box.exe"
    if ($Force -or -not (Test-Path $singDst)) {
        Write-Host "[3/4] Fetching SagerNet/sing-box..."
        $info = Get-LatestGitHubAssetUrl -Repo "SagerNet/sing-box" -Pattern "sing-box-*-windows-amd64.zip"
        $zipPath = Join-Path $TempDir $info.Name
        Invoke-WebRequest -Uri $info.Url -OutFile $zipPath
        $exDir = Join-Path $TempDir "singbox"
        Expand-Archive -Path $zipPath -DestinationPath $exDir -Force
        $exe = Get-ChildItem -Path $exDir -Filter "sing-box.exe" -Recurse | Select-Object -First 1
        if (-not $exe) { throw "sing-box.exe not found inside $($info.Name)" }
        Copy-Item $exe.FullName $singDst -Force
        Write-Host "  -> sing-box.exe ($($info.Tag)) ready"
    }

    $winwsDst = Join-Path $VendorDir "winws.exe"
    $cygwinDst = Join-Path $VendorDir "cygwin1.dll"
    if ($Force -or -not (Test-Path $winwsDst) -or -not (Test-Path $cygwinDst)) {
        Write-Host "[4/4] Fetching bol-van/zapret-win-bundle files..."
        $rawBase = "https://raw.githubusercontent.com/bol-van/zapret-win-bundle/master"
        $files = @{
            "winws.exe" = "$rawBase/zapret-winws/winws.exe"
            "cygwin1.dll" = "$rawBase/zapret-winws/cygwin1.dll"
            "WinDivert.dll" = "$rawBase/zapret-winws/WinDivert.dll"
            "WinDivert64.sys" = "$rawBase/zapret-winws/WinDivert64.sys"
            "quic_initial_www_google_com.bin" = "$rawBase/zapret-winws/files/quic_initial_www_google_com.bin"
            "tls_clienthello_www_google_com.bin" = "$rawBase/blockcheck/zapret/files/fake/tls_clienthello_www_google_com.bin"
        }
        foreach ($kv in $files.GetEnumerator()) {
            Invoke-WebRequest -Uri $kv.Value -OutFile (Join-Path $VendorDir $kv.Key)
        }
        Write-Host "  -> winws.exe + cygwin1.dll + WinDivert64.sys + fake bins ready"
    }

    Write-Host "`nAll vendor binaries fetched into $VendorDir"
    Get-ChildItem $VendorDir | Format-Table Name, Length
}
finally {
    if (Test-Path $TempDir) {
        Remove-Item -Recurse -Force $TempDir -ErrorAction SilentlyContinue
    }
}
