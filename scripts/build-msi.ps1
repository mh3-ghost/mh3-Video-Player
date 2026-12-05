param(
    [string]$WixBinPath = $env:WIX3_BIN,
    [string]$OutputDirectory
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$releaseDirectory = Join-Path $root 'target\release'
$installerDirectory = Join-Path $root 'target\installer'

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = $installerDirectory
} else {
    $OutputDirectory = [System.IO.Path]::GetFullPath($OutputDirectory)
}

if ([string]::IsNullOrWhiteSpace($WixBinPath)) {
    $WixBinPath = @(
        (Join-Path ${env:ProgramFiles(x86)} 'WiX Toolset v3.14\bin'),
        (Join-Path $env:ProgramFiles 'WiX Toolset v3.14\bin'),
        (Join-Path $root 'target\wix314\bin')
    ) | Where-Object { Test-Path (Join-Path $_ 'candle.exe') } | Select-Object -First 1
}

if ([string]::IsNullOrWhiteSpace($WixBinPath)) {
    $WixVersion = '3.14.1'
    $WixDownload = "https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip"
    $WixDirectory = Join-Path $root 'target\wix314'
    $WixArchive = Join-Path $WixDirectory 'wix314-binaries.zip'
    Write-Output "WiX Toolset $WixVersion was not found; downloading it into $WixDirectory"
    New-Item -ItemType Directory -Path $WixDirectory -Force | Out-Null
    Invoke-WebRequest -Uri $WixDownload -OutFile $WixArchive -UseBasicParsing
    Expand-Archive -LiteralPath $WixArchive -DestinationPath (Join-Path $WixDirectory 'bin') -Force
    $WixBinPath = Join-Path $WixDirectory 'bin'
}

$candle = Join-Path $WixBinPath 'candle.exe'
$light = Join-Path $WixBinPath 'light.exe'
if (-not (Test-Path -LiteralPath $candle -PathType Leaf) -or -not (Test-Path -LiteralPath $light -PathType Leaf)) {
    throw "WiX binaries were not found under: $WixBinPath"
}

$cargoToml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
$versionMatch = [regex]::Match($cargoToml, '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"')
if (-not $versionMatch.Success) {
    throw 'Cargo.toml must define a three-part numeric package version.'
}
$version = $versionMatch.Groups[1].Value

Push-Location $root
try {
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "Release build failed with exit code $LASTEXITCODE." }
} finally {
    Pop-Location
}

$executable = Join-Path $releaseDirectory 'mh3-video-player.exe'
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    throw "Release executable is missing: $executable"
}

# The FFmpeg DLLs link against the C++ runtime, which a fresh Windows may lack.
foreach ($runtimeDll in @('vcruntime140.dll', 'vcruntime140_1.dll')) {
    $staged = Join-Path $releaseDirectory $runtimeDll
    if (Test-Path -LiteralPath $staged -PathType Leaf) { continue }
    $systemCopy = Join-Path $env:SystemRoot ('System32\' + $runtimeDll)
    if (-not (Test-Path -LiteralPath $systemCopy -PathType Leaf)) {
        throw "Visual C++ runtime DLL is missing: $runtimeDll"
    }
    Copy-Item -LiteralPath $systemCopy -Destination $staged
}

$releaseDlls = @(Get-ChildItem -LiteralPath $releaseDirectory -Filter '*.dll' -File)
if ($releaseDlls.Count -eq 0) {
    throw "FFmpeg DLLs are missing from: $releaseDirectory"
}

$vcpkgRoot = if ([string]::IsNullOrWhiteSpace($env:VCPKG_ROOT)) { 'C:\vcpkg' } else { $env:VCPKG_ROOT }
$ffmpegCopyright = Join-Path $vcpkgRoot 'installed\x64-windows\share\ffmpeg\copyright'
if (-not (Test-Path -LiteralPath $ffmpegCopyright -PathType Leaf)) {
    throw "FFmpeg license notice is missing: $ffmpegCopyright"
}

New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$buildDirectory = Join-Path ([System.IO.Path]::GetTempPath()) ('mh3-video-player-msi-' + [Guid]::NewGuid().ToString('N'))
$payloadDirectory = Join-Path $buildDirectory 'payload'
$objectFile = Join-Path $buildDirectory 'player.wixobj'
$sourceFile = Join-Path $root 'installer\player.wxs'
$msiFile = Join-Path $OutputDirectory "mh3-video-player-$version-windows-x64.msi"

New-Item -ItemType Directory -Path $payloadDirectory -Force | Out-Null
try {
    Copy-Item -LiteralPath $executable -Destination $payloadDirectory
    Copy-Item -LiteralPath $releaseDlls.FullName -Destination $payloadDirectory
    Copy-Item -LiteralPath (Join-Path $root 'assets\mh3-video-player-icon.ico') -Destination $payloadDirectory
    Copy-Item -LiteralPath (Join-Path $root 'README.md'), (Join-Path $root 'LICENSE') -Destination $payloadDirectory
    Copy-Item -LiteralPath $ffmpegCopyright -Destination (Join-Path $payloadDirectory 'FFMPEG-LICENSES.txt')

    $candleArguments = @(
        '-nologo',
        '-arch', 'x64',
        "-dProductVersion=$version",
        "-dPayloadDir=$payloadDirectory",
        '-out', $objectFile,
        $sourceFile
    )
    & $candle @candleArguments
    if ($LASTEXITCODE -ne 0) { throw "WiX compilation failed with exit code $LASTEXITCODE." }

    & $light -nologo -out $msiFile $objectFile
    if ($LASTEXITCODE -ne 0) { throw "MSI linking failed with exit code $LASTEXITCODE." }
} finally {
    if (Test-Path -LiteralPath $buildDirectory) {
        Remove-Item -LiteralPath $buildDirectory -Recurse -Force
    }
}

Write-Output "Created per-user MSI: $msiFile"
