param([string]$File, [string]$Printer, [string]$OutFile = '', [int]$Dots = 576)
# Printon një PDF në printerin e zgjedhur pa Acrobat/lexues të jashtëm:
# Windows.Data.Pdf (WinRT, pjesë e Windows 10/11) e vizaton faqen si imazh 300 dpi,
# System.Drawing.Printing e dërgon te printeri me madhësinë e letrës së PDF-së (A4/A5).
# Printerët "Generic / Text Only" (termikë 80/58 mm) marrin faqen si imazh ESC/POS (GS v 0) me RAW,
# gjerësia $Dots (576 = 80 mm, 384 = 58 mm), pastaj prerje e letrës.
# Kodet e daljes: 0 ok, 3 printeri s'u gjet, 5 PDF s'u lexua, 6 printimi dështoi.
$ErrorActionPreference = 'Stop'
try {
  $p = Get-CimInstance Win32_Printer | Where-Object { $_.Name -eq $Printer } | Select-Object -First 1
  if (-not $p) { [Console]::Error.WriteLine("NOPRINTER"); exit 3 }
  $textOnly = ("$($p.DriverName)" -match 'Generic\s*/\s*Text Only')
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
    if ($textOnly) {
      $opt.DestinationWidth = [uint32]$Dots
      $opt.DestinationHeight = [uint32][Math]::Round($page.Size.Height * $Dots / $page.Size.Width)
    } else {
      $opt.DestinationWidth = [uint32][Math]::Round($page.Size.Width * 300 / 96)
      $opt.DestinationHeight = [uint32][Math]::Round($page.Size.Height * 300 / 96)
    }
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

if ($textOnly) {
  try {
    Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System; using System.Drawing; using System.Drawing.Imaging; using System.IO; using System.Runtime.InteropServices;
public static class MjekuEscPos {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public class DOCINFO { public string pDocName; public string pOutputFile; public string pDataType; }
  [DllImport("winspool.drv", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool OpenPrinter(string n, out IntPtr h, IntPtr d);
  [DllImport("winspool.drv", SetLastError = true)] static extern bool ClosePrinter(IntPtr h);
  [DllImport("winspool.drv", CharSet = CharSet.Unicode, SetLastError = true)] static extern int StartDocPrinter(IntPtr h, int level, [In] DOCINFO di);
  [DllImport("winspool.drv", SetLastError = true)] static extern bool EndDocPrinter(IntPtr h);
  [DllImport("winspool.drv", SetLastError = true)] static extern bool StartPagePrinter(IntPtr h);
  [DllImport("winspool.drv", SetLastError = true)] static extern bool EndPagePrinter(IntPtr h);
  [DllImport("winspool.drv", SetLastError = true)] static extern bool WritePrinter(IntPtr h, byte[] b, int n, out int w);
  public static void Append(MemoryStream ms, Image img, int dots) {
    // Gjerësia fikse e kokës termike (576/384 pika), pavarësisht DPI-së së Windows-it.
    int tw = dots, th = Math.Max(1, (int)Math.Round((double)img.Height * dots / img.Width));
    using (var bmp = new Bitmap(tw, th, PixelFormat.Format32bppArgb)) {
      using (var g = Graphics.FromImage(bmp)) { g.Clear(Color.White); g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic; g.DrawImage(img, 0, 0, tw, th); }
      int w = bmp.Width, h = bmp.Height, bw = (w + 7) / 8;
      var data = bmp.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
      var px = new byte[data.Stride * h]; Marshal.Copy(data.Scan0, px, 0, px.Length); bmp.UnlockBits(data);
      var bits = new byte[bw * h]; int last = -1;
      for (int y = 0; y < h; y++) for (int x = 0; x < w; x++) {
        int i = y * data.Stride + x * 4; int lum = (px[i + 2] * 299 + px[i + 1] * 587 + px[i] * 114) / 1000;
        if (lum < 170) { bits[y * bw + x / 8] |= (byte)(0x80 >> (x % 8)); last = y; }
      }
      int rows = Math.Max(1, last + 1); // pa rreshtat e bardhë në fund: kursen letër
      for (int y0 = 0; y0 < rows; y0 += 255) {
        int hh = Math.Min(255, rows - y0);
        ms.Write(new byte[] { 0x1D, 0x76, 0x30, 0x00, (byte)(bw & 0xFF), (byte)(bw >> 8), (byte)(hh & 0xFF), (byte)(hh >> 8) }, 0, 8);
        ms.Write(bits, y0 * bw, hh * bw);
      }
    }
  }
  public static void Send(string printer, string doc, byte[] bytes) {
    IntPtr h; if (!OpenPrinter(printer, out h, IntPtr.Zero)) throw new Exception("OpenPrinter " + Marshal.GetLastWin32Error());
    try {
      if (StartDocPrinter(h, 1, new DOCINFO { pDocName = doc, pDataType = "RAW" }) == 0) throw new Exception("StartDocPrinter " + Marshal.GetLastWin32Error());
      StartPagePrinter(h); int wr; bool ok = WritePrinter(h, bytes, bytes.Length, out wr); EndPagePrinter(h); EndDocPrinter(h);
      if (!ok || wr != bytes.Length) throw new Exception("WritePrinter " + Marshal.GetLastWin32Error());
    } finally { ClosePrinter(h); }
  }
}
'@
    $ms = New-Object System.IO.MemoryStream
    $ms.Write([byte[]](0x1B, 0x40), 0, 2)            # ESC @ (reset)
    foreach ($img in $images) { [MjekuEscPos]::Append($ms, $img, $Dots) }
    $ms.Write([byte[]](0x0A, 0x0A, 0x0A, 0x0A, 0x1D, 0x56, 0x42, 0x00), 0, 8)  # avanco + prerje
    if ($OutFile) { [IO.File]::WriteAllBytes($OutFile, $ms.ToArray()); exit 0 }
    [MjekuEscPos]::Send($Printer, [IO.Path]::GetFileNameWithoutExtension($File), $ms.ToArray())
    exit 0
  } catch { [Console]::Error.WriteLine("PRINT|$($_.Exception.Message)"); exit 6 }
}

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
