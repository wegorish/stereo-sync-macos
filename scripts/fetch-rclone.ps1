# Downloads rclone.exe into src-tauri/binaries/ (binary is gitignored, fetched on build).
$ErrorActionPreference = 'Stop'
$dest = Join-Path $PSScriptRoot '..\src-tauri\binaries'
New-Item -ItemType Directory -Force -Path $dest | Out-Null
$zip = Join-Path $env:TEMP 'rclone-current-windows-amd64.zip'
Write-Host 'Downloading rclone (current, windows-amd64)...'
Invoke-WebRequest 'https://downloads.rclone.org/rclone-current-windows-amd64.zip' -OutFile $zip
$tmp = Join-Path $env:TEMP ('rclone-extract-' + [guid]::NewGuid())
Expand-Archive $zip -DestinationPath $tmp -Force
$exe = Get-ChildItem $tmp -Recurse -Filter 'rclone.exe' | Select-Object -First 1
Copy-Item $exe.FullName (Join-Path $dest 'rclone.exe') -Force
Remove-Item $zip, $tmp -Recurse -Force
Write-Host ("rclone.exe -> " + (Join-Path $dest 'rclone.exe'))
