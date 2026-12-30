param([string]$KeyPath)
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
$version = (Get-Content -Raw package.json | ConvertFrom-Json).version
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw '需要正式版本号' }
$file = "TokTakenWin-$version-x64-setup.exe"
$dir = Resolve-Path -LiteralPath 'src-tauri/target/release'
$installer = Join-Path $dir $file
$keyArgs = @()
if ($KeyPath) {
    $keyArgs = @('--private-key-path', (Resolve-Path -LiteralPath $KeyPath).Path)
} elseif (!$env:TAURI_SIGNING_PRIVATE_KEY) {
    throw '缺少更新签名私钥'
}
$password = [string]$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
& node node_modules/@tauri-apps/cli/tauri.js signer sign @keyArgs --password $password $installer | Out-Null
if ($LASTEXITCODE) { throw '安装包签名失败' }
$signature = (Get-Content -Raw -LiteralPath "$installer.sig").Trim()
if (!$signature) { throw '安装包签名为空' }
$manifest = [ordered]@{
    version = $version
    notes = (Get-Content -Raw -LiteralPath 'RELEASE.md').Trim()
    pub_date = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = @{
        'windows-x86_64' = @{
            url = "https://github.com/gggxbbb/TokTakenWin/releases/download/v$version/$file"
            signature = $signature
        }
    }
}
$manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $dir 'latest.json') -Encoding utf8NoBOM
Get-FileHash -LiteralPath $installer | Select-Object Algorithm,Hash
