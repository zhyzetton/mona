# 构建 release 版本并整理发布目录。
#
# 用法（项目根目录）：
#   powershell -ExecutionPolicy Bypass -File scripts/build-release.ps1

$ErrorActionPreference = "Stop"

$root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
Push-Location $root
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release 失败"
    }

    $dist = Join-Path $root "dist"
    New-Item -ItemType Directory -Force -Path $dist | Out-Null

    Copy-Item (Join-Path $root "target\release\mona.exe") (Join-Path $dist "mona.exe") -Force

    Write-Host "发布目录: $dist"
}
finally {
    Pop-Location
}

