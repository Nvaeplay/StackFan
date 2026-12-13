# Draws the StackFan icon (three window cards fanned out) and writes
# assets\stackfan.ico with one PNG image per size. Rerun after changing the design.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'assets\stackfan.ico'
$sizes = 16, 20, 24, 32, 40, 48, 64, 256

# Drawn on a 256-unit canvas and scaled, back cards first.
# Card and pivot are placed so the rotated back cards fit the canvas and the
# whole fan is vertically centered.
# Tall cards fill the square like neighboring tray icons do (about 90% wide, 85% tall).
$card = @{ X = 68; Y = 28; W = 120; H = 190; Radius = 18; Bar = 36 }
$pivot = @{ X = 128; Y = 253 }
$cards = @(
    @{ Angle = -16; Body = '#B9C6D8'; Bar = '#5E708C' },
    @{ Angle = 16; Body = '#B9C6D8'; Bar = '#5E708C' },
    @{ Angle = 0; Body = '#F5F8FC'; Bar = '#2F7BEF' }
)
$outline = '#16202C'

function RoundedRect([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $d = 2 * $r
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    $p
}

function Draw([int]$size) {
    $bmp = [System.Drawing.Bitmap]::new($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.PixelOffsetMode = 'HighQuality'
    $g.Clear([System.Drawing.Color]::Transparent)
    $k = $size / 256.0
    $g.ScaleTransform($k, $k)
    # Keep the outline at least about one pixel wide at small sizes.
    $penWidth = [Math]::Max(8.0, 1.1 / $k)
    $pen = [System.Drawing.Pen]::new([System.Drawing.ColorTranslator]::FromHtml($outline), $penWidth)
    $pen.LineJoin = 'Round'

    foreach ($c in $cards) {
        $state = $g.Save()
        $g.TranslateTransform($pivot.X, $pivot.Y)
        $g.RotateTransform($c.Angle)
        $g.TranslateTransform(-$pivot.X, -$pivot.Y)

        $path = RoundedRect $card.X $card.Y $card.W $card.H $card.Radius
        $g.FillPath([System.Drawing.SolidBrush]::new([System.Drawing.ColorTranslator]::FromHtml($c.Body)), $path)
        $g.SetClip($path)
        $g.FillRectangle([System.Drawing.SolidBrush]::new([System.Drawing.ColorTranslator]::FromHtml($c.Bar)), $card.X, $card.Y, $card.W, $card.Bar)
        $g.ResetClip()
        $g.DrawPath($pen, $path)
        $g.Restore($state)
    }
    $g.Dispose()
    $ms = [System.IO.MemoryStream]::new()
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    , $ms.ToArray()
}

$images = foreach ($s in $sizes) { , (Draw $s) }

# ICO file: 6-byte header, 16-byte directory entry per image, then the PNG data.
$ms = [System.IO.MemoryStream]::new()
$w = [System.IO.BinaryWriter]::new($ms)
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $dim = if ($sizes[$i] -ge 256) { 0 } else { $sizes[$i] }
    $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$images[$i].Length); $w.Write([uint32]$offset)
    $offset += $images[$i].Length
}
foreach ($img in $images) { $w.Write($img) }
$w.Flush()

New-Item -ItemType Directory -Force -Path (Split-Path $out) | Out-Null
[System.IO.File]::WriteAllBytes($out, $ms.ToArray())
Write-Host "Wrote $out ($($sizes -join ', ') px)"

# Optional preview strip for eyeballing the design.
if ($args -contains '-Preview') {
    $preview = Join-Path $root 'target\icon-preview.png'
    New-Item -ItemType Directory -Force -Path (Split-Path $preview) | Out-Null
    $strip = [System.Drawing.Bitmap]::new(256 + 64 + 48 + 32 + 24 + 16 + 120, 256)
    $g = [System.Drawing.Graphics]::FromImage($strip)
    $g.Clear([System.Drawing.Color]::FromArgb(255, 32, 32, 32))
    $x = 10
    foreach ($s in 256, 64, 48, 32, 24, 16) {
        $png = [System.Drawing.Image]::FromStream([System.IO.MemoryStream]::new($images[[array]::IndexOf($sizes, $s)]))
        $g.DrawImageUnscaled($png, $x, 128 - [int]($s / 2))
        $x += $s + 20
    }
    $g.Dispose()
    $strip.Save($preview, [System.Drawing.Imaging.ImageFormat]::Png)
    Write-Host "Preview $preview"
}
