param([string]$File, [string]$Printer, [string]$OutFile = '')
# Printon një PDF në printerin e zgjedhur pa Acrobat/lexues të jashtëm:
# Windows.Data.Pdf (WinRT, pjesë e Windows 10/11) e vizaton faqen si imazh 300 dpi,
# System.Drawing.Printing e dërgon te printeri me madhësinë e letrës së PDF-së (A4/A5).
# Kodet e daljes: 0 ok, 3 printeri s'u gjet, 4 printer vetëm-tekst, 5 PDF s'u lexua, 6 printimi dështoi.
$ErrorActionPreference = 'Stop'
try {
  $p = Get-CimInstance Win32_Printer | Where-Object { $_.Name -eq $Printer } | Select-Object -First 1
  if (-not $p) { [Console]::Error.WriteLine("NOPRINTER"); exit 3 }
  if ("$($p.DriverName)" -match 'Generic\s*/\s*Text Only') { [Console]::Error.WriteLine("TEXTONLY|$($p.DriverName)"); exit 4 }
} catch { [Console]::Error.WriteLine("NOPRINTER|$($_.Exception.Message)"); exit 3 }

try {
  Add-Type -AssemblyName System.Drawing
  Add-Type -AssemblyName System.Runtime.WindowsRuntime
  $null = [Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
  $null = [Windows.Data.Pdf.PdfDocument, Windows.Data.Pdf, ContentType = WindowsRuntime]
  $null = [Windows.Storage.Streams.InMemoryRandomAccessStream, Windows.Storage.Streams, ContentType = WindowsRuntime]
  $ext = [System.WindowsRuntimeSystemExtensions].GetMethods()
  $asTaskOp = $ext | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' } | Select-Object -First 1
  $asTaskAct = $ext | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction' } | Select-Object -First 1
  function Wait-Op($op, [Type]$t) { $task = $asTaskOp.MakeGenericMethod($t).Invoke($null, @($op)); [void]$task.Wait(30000); $task.Result }
  function Wait-Act($op) { $task = $asTaskAct.Invoke($null, @($op)); [void]$task.Wait(30000) }

  $sf = Wait-Op ([Windows.Storage.StorageFile]::GetFileFromPathAsync($File)) ([Windows.Storage.StorageFile])
  $doc = Wait-Op ([Windows.Data.Pdf.PdfDocument]::LoadFromFileAsync($sf)) ([Windows.Data.Pdf.PdfDocument])
  $images = New-Object System.Collections.Generic.List[System.Drawing.Image]
  $sizes = New-Object System.Collections.Generic.List[object]
  for ($i = 0; $i -lt $doc.PageCount; $i++) {
    $page = $doc.GetPage([uint32]$i)
    $ms = New-Object Windows.Storage.Streams.InMemoryRandomAccessStream
    $opt = New-Object Windows.Data.Pdf.PdfPageRenderOptions
    $opt.DestinationWidth = [uint32][Math]::Round($page.Size.Width * 300 / 96)
    $opt.DestinationHeight = [uint32][Math]::Round($page.Size.Height * 300 / 96)
    Wait-Act ($page.RenderToStreamAsync($ms, $opt))
    $ms.Seek(0)
    $net = [System.IO.WindowsRuntimeStreamExtensions]::AsStream($ms)
    $buf = New-Object System.IO.MemoryStream
    $net.CopyTo($buf); $buf.Position = 0
    $images.Add([System.Drawing.Image]::FromStream($buf))
    # madhësia e faqes në 1/100 inç (njësia e System.Drawing.Printing)
    $sizes.Add(@([int][Math]::Round($page.Size.Width * 100 / 96), [int][Math]::Round($page.Size.Height * 100 / 96)))
  }
  if ($images.Count -eq 0) { throw "PDF pa faqe" }
} catch { [Console]::Error.WriteLine("PDF|$($_.Exception.Message)"); exit 5 }

try {
  $pd = New-Object System.Drawing.Printing.PrintDocument
  $pd.PrinterSettings.PrinterName = $Printer
  if (-not $pd.PrinterSettings.IsValid) { [Console]::Error.WriteLine("NOPRINTER"); exit 3 }
  if ($OutFile) { $pd.PrinterSettings.PrintToFile = $true; $pd.PrinterSettings.PrintFileName = $OutFile }
  $pd.DocumentName = [IO.Path]::GetFileNameWithoutExtension($File)
  $pd.PrintController = New-Object System.Drawing.Printing.StandardPrintController
  $w = $sizes[0][0]; $h = $sizes[0][1]
  $landscape = $w -gt $h
  $short = [Math]::Min($w, $h); $long = [Math]::Max($w, $h)
  # Letra e printerit më e afërt me faqen e PDF-së (toleranca ~5 mm), p.sh. A5 → A5, A4 → A4.
  $best = $null; $bestDiff = 9999
  foreach ($ps in $pd.PrinterSettings.PaperSizes) {
    $pw = [Math]::Min($ps.Width, $ps.Height); $ph = [Math]::Max($ps.Width, $ps.Height)
    $diff = [Math]::Abs($pw - $short) + [Math]::Abs($ph - $long)
    if ($diff -lt $bestDiff) { $best = $ps; $bestDiff = $diff }
  }
  if ($best -and $bestDiff -le 40) { $pd.DefaultPageSettings.PaperSize = $best }
  $pd.DefaultPageSettings.Landscape = $landscape
  $pd.DefaultPageSettings.Margins = New-Object System.Drawing.Printing.Margins(0, 0, 0, 0)
  $script:idx = 0
  $pd.add_PrintPage({
    param($sender, $e)
    $img = $images[$script:idx]
    $g = $e.Graphics
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    # Grafika fillon te margjina fizike e printerit; e kthejmë te cepi i letrës.
    $g.TranslateTransform(-$e.PageSettings.HardMarginX, -$e.PageSettings.HardMarginY)
    $b = $e.PageBounds
    $scale = [Math]::Min($b.Width / $img.Width, $b.Height / $img.Height)
    $dw = $img.Width * $scale; $dh = $img.Height * $scale
    $g.DrawImage($img, [single](($b.Width - $dw) / 2), [single]0, [single]$dw, [single]$dh)
    $script:idx++
    $e.HasMorePages = ($script:idx -lt $images.Count)
  })
  $pd.Print()
  exit 0
} catch { [Console]::Error.WriteLine("PRINT|$($_.Exception.Message)"); exit 6 }
