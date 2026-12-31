param(
    [string]$Tag = $env:GITHUB_REF_NAME,
    [string]$ManifestPath = (Join-Path $PSScriptRoot '..\Cargo.toml')
)

$ErrorActionPreference = 'Stop'
$manifest = (Resolve-Path -LiteralPath $ManifestPath).Path
$metadataJson = & cargo metadata --manifest-path $manifest --format-version 1 --no-deps --locked --offline
if ($LASTEXITCODE -ne 0) {
    throw "Reading the Cargo package version failed with exit code $LASTEXITCODE."
}
$metadata = ($metadataJson -join [Environment]::NewLine) | ConvertFrom-Json
$packages = @($metadata.packages | Where-Object {
    [System.IO.Path]::GetFullPath($_.manifest_path) -eq $manifest
})
if ($packages.Count -ne 1) {
    throw "Expected one package declared by $manifest."
}

$version = [string]$packages[0].version
$expectedTag = "v$version"
if (-not [string]::Equals($Tag, $expectedTag, [StringComparison]::Ordinal)) {
    throw "Release tag '$Tag' must exactly match Cargo package version '$expectedTag'."
}

# Keep stdout limited to the version so the workflow can use it in asset names.
Write-Output $version
