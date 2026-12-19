# 从 assets/icon.png 生成多尺寸 assets/icon.ico（窗口、任务栏与 exe 图标）。
#
# 用法（任意目录）：
#   powershell -ExecutionPolicy Bypass -File scripts/make-icon.ps1

param(
    [string]$InputPath = (Join-Path $PSScriptRoot "..\assets\icon.png"),
    [string]$OutputPath = (Join-Path $PSScriptRoot "..\assets\icon.ico"),
    [int[]]$Sizes = @(16, 24, 32, 48, 64, 128, 256)
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$icon = [System.Drawing.Image]::FromFile([System.IO.Path]::GetFullPath($InputPath))
try {
    $images = foreach ($size in $Sizes) {
        $bitmap = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        try {
            $graphics.Clear([System.Drawing.Color]::Transparent)
            $graphics.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceOver
            $graphics.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
            $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $graphics.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            # TileFlipXY 避免缩放时把透明边缘糊进图标轮廓。
            $attributes = New-Object System.Drawing.Imaging.ImageAttributes
            $attributes.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY)
            $graphics.DrawImage(
                $icon,
                (New-Object System.Drawing.Rectangle(0, 0, $size, $size)),
                0, 0, $icon.Width, $icon.Height,
                [System.Drawing.GraphicsUnit]::Pixel,
                $attributes)
        }
        finally {
            $graphics.Dispose()
        }

        $stream = New-Object System.IO.MemoryStream
        try {
            $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
            [PSCustomObject]@{ Size = $size; Data = $stream.ToArray() }
        }
        finally {
            $stream.Dispose()
            $bitmap.Dispose()
        }
    }
}
finally {
    $icon.Dispose()
}

$output = [System.IO.Path]::GetFullPath($OutputPath)
$writer = New-Object System.IO.BinaryWriter([System.IO.File]::Create($output))
try {
    # ICONDIR：保留字 0、类型 1（图标）、图像数量。
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$images.Count)

    $offset = 6 + 16 * $images.Count
    foreach ($image in $images) {
        # ICONDIRENTRY：宽高各 1 字节，256 写成 0。
        $dimension = if ($image.Size -ge 256) { 0 } else { $image.Size }
        $writer.Write([byte]$dimension)
        $writer.Write([byte]$dimension)
        $writer.Write([byte]0)          # 调色板数量
        $writer.Write([byte]0)          # 保留字
        $writer.Write([uint16]1)        # 色彩平面
        $writer.Write([uint16]32)       # 位深
        $writer.Write([uint32]$image.Data.Length)
        $writer.Write([uint32]$offset)
        $offset += $image.Data.Length
    }

    foreach ($image in $images) {
        $writer.Write($image.Data)
    }
}
finally {
    $writer.Dispose()
}

Write-Host "已生成 $output（$($images.Count) 个尺寸：$($Sizes -join ', ')）"
