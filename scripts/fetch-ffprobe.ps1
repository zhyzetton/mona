# 下载静态 ffprobe 到应用 bin 目录。
#
# 用法（在项目根目录执行）：
#   powershell -ExecutionPolicy Bypass -File scripts/fetch-ffprobe.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/fetch-ffprobe.ps1 -Destination "$env:APPDATA\mona\bin"
#
# 默认下载 BtbN 的 win64 静态构建（约 100MB 压缩包），只解压出 ffprobe.exe。
# 发布时把 bin/ffprobe.exe 与 mona.exe 一起分发即可；仓库不提交该二进制。

param(
    [string]$Destination = (Join-Path $PSScriptRoot "..\bin"),
    [string]$Url = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip"
)

$ErrorActionPreference = "Stop"

$destination = [System.IO.Path]::GetFullPath($Destination)
New-Item -ItemType Directory -Force -Path $destination | Out-Null

$target = Join-Path $destination "ffprobe.exe"
if (Test-Path $target) {
    Write-Host "ffprobe.exe 已存在: $target"
    exit 0
}

$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("mona-ffprobe-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tempRoot | Out-Null
$archive = Join-Path $tempRoot "ffmpeg.zip"
$extract = Join-Path $tempRoot "extract"

try {
    Write-Host "下载 $Url"
    Invoke-WebRequest -Uri $Url -OutFile $archive

    Write-Host "解压…"
    Expand-Archive -Path $archive -DestinationPath $extract -Force

    $ffprobe = Get-ChildItem -Path $extract -Recurse -Filter "ffprobe.exe" | Select-Object -First 1
    if (-not $ffprobe) {
        throw "压缩包中没有找到 ffprobe.exe"
    }

    Copy-Item $ffprobe.FullName $target -Force
    Write-Host "已安装: $target"
}
finally {
    Remove-Item -Recurse -Force $tempRoot -ErrorAction SilentlyContinue
}
