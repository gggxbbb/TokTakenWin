param([string]$MakeNsis)
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
$version = (Get-Content -Raw package.json | ConvertFrom-Json).version
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw '需要正式版本号' }
if ((Get-Content -Raw src-tauri/tauri.conf.json | ConvertFrom-Json).version -ne $version) {
    throw 'Tauri 与前端版本不一致'
}
if (!$MakeNsis) {
    $base = Join-Path $PWD '.work/nsis'
    $MakeNsis = Join-Path $base 'nsis-3.13/Bin/makensis.exe'
    $zip = Join-Path $base 'nsis-3.13.zip'
    New-Item -ItemType Directory -Force -Path $base | Out-Null
    $digest = 'BA63DFFC4410EE89193E1CB5A41989991BD77C61068DA17E3156D136B7B0B3D8'
    if (Test-Path -LiteralPath $zip) {
        if ((Get-FileHash -LiteralPath $zip).Hash -ne $digest) { throw '本地 NSIS 3.13 工具包完整性验证失败' }
    } else {
        $download = Join-Path $base ([IO.Path]::GetRandomFileName())
        try {
            Invoke-WebRequest 'https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.13/nsis-3.13.zip' -OutFile $download
            if ((Get-FileHash -LiteralPath $download).Hash -ne $digest) { throw 'NSIS 3.13 工具包完整性验证失败' }
            Move-Item -LiteralPath $download -Destination $zip
        } finally {
            if (Test-Path -LiteralPath $download) { Remove-Item -LiteralPath $download }
        }
    }
    Expand-Archive -LiteralPath $zip -DestinationPath $base -Force
}
$native = Get-Item -LiteralPath 'src-tauri/target/release/TokTakenWin.exe'
if ($native.VersionInfo.FileVersion -ne $version) { throw 'Rust 可执行文件版本不一致' }
& $MakeNsis /WX /V3 "/DVERSION=$version" installer/TokTakenWin.nsi
if ($LASTEXITCODE) { throw '生成安装包失败' }
