# Collects the GStreamer files that Rucoder needs into src-tauri\gstreamer-dist,
# so the installer can ship them and users do not have to install GStreamer.
#
#   root\      DLLs that must sit next to rucoder.exe (GStreamer core, GLib, codecs, VC++ runtime)
#   plugins\   GStreamer plugins (only the ones Rucoder uses; no GPL plugins such as x264)
#   gio\       TLS support for rtmps/https
#
# Run this before building the installer:
#   powershell -ExecutionPolicy Bypass -File tools\bundle_gstreamer.ps1
# (ASCII only on purpose: Windows PowerShell 5.1 misreads UTF-8 files without BOM.)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$candidates = @(
    $env:GSTREAMER_1_0_ROOT_MSVC_X86_64,
    "$env:LOCALAPPDATA\Programs\gstreamer\1.0\msvc_x86_64",
    "C:\Program Files\gstreamer\1.0\msvc_x86_64",
    "C:\gstreamer\1.0\msvc_x86_64"
)
$gst = $candidates | Where-Object { $_ -and (Test-Path "$_\bin\gstreamer-1.0-0.dll") } | Select-Object -First 1
if (-not $gst) { throw "GStreamer not found. Install it with: winget install gstreamerproject.gstreamer" }
$gst = $gst.TrimEnd('\')
$env:PATH = "$gst\bin;$env:PATH"

# dumpbin (from Visual Studio) lists which DLLs a file needs.
$dumpbin = Get-ChildItem "C:\Program Files\Microsoft Visual Studio" -Recurse -Filter dumpbin.exe -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match 'Hostx64\\x64' } | Select-Object -First 1
if (-not $dumpbin) { throw "dumpbin.exe not found. Install the Visual Studio C++ tools." }

# Every GStreamer element Rucoder uses. The plugin file for each one is looked up below.
$elements = @(
    # core
    'queue', 'tee', 'filesrc', 'filesink', 'fakesink', 'identity', 'capsfilter', 'appsink', 'appsrc', 'typefind',
    # screen capture, cameras, video processing
    'd3d11screencapturesrc', 'mfvideosrc', 'videotestsrc', 'videoconvert', 'videoscale', 'videorate', 'compositor', 'jpegenc',
    # H.264 / H.265 encoders (no x264 or x265: they are GPL) and parsers
    'nvh264enc', 'mfh264enc', 'openh264enc', 'h264parse',
    'nvh265enc', 'mfh265enc', 'h265parse',
    # audio capture and processing
    'wasapi2src', 'audiotestsrc', 'audioconvert', 'audioresample', 'audiomixer', 'volume', 'level', 'aacparse', 'avenc_aac', 'mfaacenc',
    # audio-only recording: MP3 (LAME, LGPL), WAV, FLAC, Opus in Ogg
    'lamemp3enc', 'mpegaudioparse', 'wavenc', 'flacenc', 'flacparse', 'opusenc', 'opusparse', 'oggmux',
    # files and streaming
    'mp4mux', 'qtdemux', 'matroskamux', 'matroskademux', 'flvmux', 'rtmp2sink',
    # decoding for the editor
    'decodebin', 'uridecodebin', 'avdec_h264', 'avdec_aac', 'd3d11h264dec', 'avdec_h265', 'd3d11h265dec'
)
$plugins = New-Object System.Collections.Generic.HashSet[string]
foreach ($element in $elements) {
    $line = gst-inspect-1.0 $element 2>$null | Select-String -Pattern '^\s*Filename\s+(.+)$' | Select-Object -First 1
    if (-not $line) { Write-Warning "element not found, skipped: $element"; continue }
    [void]$plugins.Add($line.Matches[0].Groups[1].Value.Trim())
}
# Needed to recognise file types; it has no element of its own to look up.
[void]$plugins.Add("$gst\lib\gstreamer-1.0\gsttypefindfunctions.dll")
# Intel (Quick Sync) and AMD (AMF) GPU encoders. Their elements only appear on PCs with that GPU,
# so they cannot be looked up by element name here; add the plugin files directly.
foreach ($extra in @('gstqsv.dll', 'gstamfcodec.dll')) {
    $path = "$gst\lib\gstreamer-1.0\$extra"
    if (Test-Path $path) { [void]$plugins.Add($path) } else { Write-Warning "plugin not found, skipped: $extra" }
}
$blocked = $plugins | Where-Object { $_ -match 'x264|x265|gstugly' }
if ($blocked) { throw "A GPL plugin would be bundled: $blocked" }

# Starting points for the dependency search.
$exe = "$root\src-tauri\target\release\rucoder.exe"
$scanner = "$gst\libexec\gstreamer-1.0\gst-plugin-scanner.exe"
$gio = Get-ChildItem "$gst\lib\gio\modules" -Filter gioopenssl.dll
$start = @($plugins) + @($scanner) + @($gio.FullName)
if (Test-Path $exe) { $start += $exe } else { Write-Warning "rucoder.exe not built yet; using the core libraries only" }
$start += @('gstreamer-1.0-0.dll', 'gstbase-1.0-0.dll', 'gstapp-1.0-0.dll', 'gstpbutils-1.0-0.dll', 'glib-2.0-0.dll', 'gobject-2.0-0.dll', 'gio-2.0-0.dll') |
    ForEach-Object { "$gst\bin\$_" }

# Follow dependencies until nothing new turns up. Only DLLs from GStreamer's bin folder
# (and the VC++ runtime) are bundled; Windows' own DLLs are already on every PC.
$runtime = @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll')
$needed = New-Object System.Collections.Generic.HashSet[string]
$queue = New-Object System.Collections.Generic.Queue[string]
$start | ForEach-Object { $queue.Enqueue($_) }
while ($queue.Count -gt 0) {
    $file = $queue.Dequeue()
    $names = & $dumpbin.FullName /nologo /dependents $file 2>$null |
        Where-Object { $_ -match '^\s+\S+\.dll\s*$' } | ForEach-Object { $_.Trim().ToLower() }
    foreach ($name in $names) {
        $path = if (Test-Path "$gst\bin\$name") { "$gst\bin\$name" }
                elseif ($runtime -contains $name) { "$env:WINDIR\System32\$name" }
                else { $null }
        if ($path -and $needed.Add($path.ToLower())) { $queue.Enqueue($path) }
    }
}

# Copy everything into a fresh folder.
$dist = "$root\src-tauri\gstreamer-dist"
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
New-Item -ItemType Directory -Force "$dist\root", "$dist\plugins", "$dist\gio" | Out-Null
$needed | ForEach-Object { Copy-Item $_ "$dist\root" }
Copy-Item $scanner "$dist\root"
$plugins | ForEach-Object { Copy-Item $_ "$dist\plugins" }
Copy-Item $gio.FullName "$dist\gio"

$size = { param($folder) [Math]::Round((Get-ChildItem $folder -File | Measure-Object Length -Sum).Sum / 1MB, 1) }
"plugins: $(@(Get-ChildItem "$dist\plugins").Count) files, $(& $size "$dist\plugins") MB"
"libraries next to the exe: $(@(Get-ChildItem "$dist\root").Count) files, $(& $size "$dist\root") MB"
"output: $dist"
