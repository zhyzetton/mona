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

    # ffprobe 随 exe 一起分发（bin/ffprobe.exe，先运行 scripts/fetch-ffprobe.ps1）。
    $ffprobe = Join-Path $root "bin\ffprobe.exe"
    if (Test-Path $ffprobe) {
        New-Item -ItemType Directory -Force -Path (Join-Path $dist "bin") | Out-Null
        Copy-Item $ffprobe (Join-Path $dist "bin\ffprobe.exe") -Force
        Write-Host "已包含 ffprobe.exe"
    } else {
        Write-Warning "未找到 bin/ffprobe.exe，打包结果需要系统 PATH 中存在 ffprobe"
    }

    Write-Host "发布目录: $dist"
}
finally {
    Pop-Location
}

