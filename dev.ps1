# Sets the GStreamer location for this PowerShell process only, then runs a task.
# (ASCII only on purpose: Windows PowerShell 5.1 misreads UTF-8 files without BOM.)
#   .\dev.ps1            -> start the app in dev mode (npm run dev)
#   .\dev.ps1 build      -> build the app only (npm run build)
#   .\dev.ps1 installer  -> build the installer that ships GStreamer inside
param([string]$Task = "dev")

$candidates = @(
    $env:GSTREAMER_1_0_ROOT_MSVC_X86_64,
    "$env:LOCALAPPDATA\Programs\gstreamer\1.0\msvc_x86_64",
    "C:\Program Files\gstreamer\1.0\msvc_x86_64",
    "C:\gstreamer\1.0\msvc_x86_64"
)
$root = $candidates | Where-Object { $_ -and (Test-Path "$_\bin\gstreamer-1.0-0.dll") } | Select-Object -First 1
if (-not $root) {
    Write-Error "GStreamer not found. Install it with: winget install gstreamerproject.gstreamer"
    exit 1
}
$root = $root.TrimEnd('\')

# PATH: lets the app find the GStreamer DLLs at run time.
# PKG_CONFIG*: lets the Rust build find the GStreamer libraries.
$env:PATH = "$root\bin;$env:PATH"
$env:PKG_CONFIG = "$root\bin\pkg-config.exe"
$env:PKG_CONFIG_PATH = "$root\lib\pkgconfig"

Set-Location $PSScriptRoot
if ($Task -eq "installer") {
    # 1. build the app, 2. collect the GStreamer files it needs, 3. build the installer with them inside.
    npm run build
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    & "$PSScriptRoot\tools\bundle_gstreamer.ps1"
    npx tauri build --config src-tauri/tauri.bundle.conf.json
    exit $LASTEXITCODE
}
npm run $Task
