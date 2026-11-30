$ErrorActionPreference = 'Stop'
$version = 'v1.76.0'
$package = "rclone-$version-windows-amd64"
$dest = Join-Path $PSScriptRoot '..\src-tauri\binaries'
$temp = Join-Path ([System.IO.Path]::GetTempPath()) "stereo-rclone-$([guid]::NewGuid())"
$zip = Join-Path $temp "$package.zip"
$license = Join-Path $temp 'rclone-LICENSE.txt'

New-Item -ItemType Directory -Path $temp | Out-Null
try {
    Invoke-WebRequest "https://downloads.rclone.org/$version/$package.zip" -OutFile $zip
    Invoke-WebRequest "https://raw.githubusercontent.com/rclone/rclone/$version/COPYING" -OutFile $license

    if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne '8b4fd2737ade4e70c057ef4a49deb7cffe94b0fb9d7587c189d149823f21a1dc') {
        throw 'rclone archive checksum mismatch'
    }
    if ((Get-FileHash -LiteralPath $license -Algorithm SHA256).Hash -ne '8cd2e9e750b90a04b7d82dbbca3930c696ae0309d7c10464f90a44f45754cd04') {
        throw 'rclone license checksum mismatch'
    }

    Expand-Archive -LiteralPath $zip -DestinationPath $temp
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    Copy-Item -LiteralPath (Join-Path $temp "$package\rclone.exe"), $license -Destination $dest -Force
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force
}
