param(
    [string]$OutputPath = (Join-Path $PSScriptRoot '..\test_media\bbb_h264_2160p_8s.mp4')
)

$ErrorActionPreference = 'Stop'
$samplePath = [System.IO.Path]::GetFullPath($OutputPath)
if (Test-Path -LiteralPath $samplePath) {
    throw "Sample already exists: $samplePath"
}

# Two complete 4-second DASH fragments plus their initialization segment.
# Big Buck Bunny: (c) 2008 Blender Foundation / www.bigbuckbunny.org, CC BY 3.0.
# Source manifest: https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps.mpd
$sampleBase = 'https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps_3840x2160_12000k'
$expectedSizes = @(707, 2290965, 7207392)
$sampleDirectory = [System.IO.Path]::GetDirectoryName($samplePath)
$downloadDirectory = Join-Path $sampleDirectory ('4k-download-' + [Guid]::NewGuid().ToString('N'))
$downloadStream = $null

try {
    New-Item -ItemType Directory -Path $downloadDirectory -Force | Out-Null
    $combinedPath = Join-Path $downloadDirectory 'sample.mp4'
    $downloadStream = [System.IO.File]::Create($combinedPath)
    for ($segmentIndex = 0; $segmentIndex -lt $expectedSizes.Count; $segmentIndex++) {
        $fragmentPath = Join-Path $downloadDirectory "$segmentIndex.m4v"
        $fragmentUrl = "$sampleBase/bbb_30fps_3840x2160_12000k_$segmentIndex.m4v"
        & curl.exe --fail --location --silent --show-error --connect-timeout 15 --max-time 300 --max-filesize 8388608 --output $fragmentPath $fragmentUrl
        if ($LASTEXITCODE -ne 0) {
            throw "Fragment $segmentIndex failed to download (curl exit $LASTEXITCODE)."
        }
        if ((Get-Item -LiteralPath $fragmentPath).Length -ne $expectedSizes[$segmentIndex]) {
            throw "Fragment $segmentIndex has an unexpected size; the download is incomplete or the source changed."
        }
        $fragmentStream = [System.IO.File]::OpenRead($fragmentPath)
        try { $fragmentStream.CopyTo($downloadStream) }
        finally { $fragmentStream.Dispose() }
    }
    $downloadStream.Dispose()
    $downloadStream = $null
    $sampleHash = (Get-FileHash -LiteralPath $combinedPath -Algorithm SHA256).Hash
    if ($sampleHash -ne 'BDA553189F18F32009FB5B5D7D1E6D3DD4C4E702B061A0F79CA1482463BB6969') {
        throw 'The sample checksum does not match; the source changed or a fragment is corrupt.'
    }
    Move-Item -LiteralPath $combinedPath -Destination $samplePath
    Write-Output "Downloaded 3840x2160 H.264, 8 seconds / 240 frames, 9,499,064 bytes: $samplePath"
} finally {
    if ($null -ne $downloadStream) { $downloadStream.Dispose() }
    if (Test-Path -LiteralPath $downloadDirectory) {
        Remove-Item -LiteralPath $downloadDirectory -Recurse -Force
    }
}
