param(
    [Parameter(Mandatory)][string]$ReleaseDirectory,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][string]$CorrespondingSourceArchive,
    [string]$Iscc = 'ISCC.exe'
)
$ErrorActionPreference = 'Stop'
$manifestPath = Join-Path $PSScriptRoot 'ffmpeg-runtime-manifest.json'
$projectLicense = Join-Path $PSScriptRoot '..\..\LICENSE'
if (!(Test-Path -LiteralPath $projectLicense -PathType Leaf)) {
    throw 'The clippings MIT license is required for distribution.'
}
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
if ($manifest.schema_version -ne 1) { throw 'Unsupported runtime manifest.' }
if ($manifest.corresponding_source_sha256 -notmatch '^[0-9A-Fa-f]{64}$') {
    throw 'Corresponding source has not been pinned and reviewed.'
}
if (!(Test-Path -LiteralPath $CorrespondingSourceArchive -PathType Leaf)) {
    throw 'The matching corresponding-source archive is required.'
}
if ((Get-FileHash -LiteralPath $CorrespondingSourceArchive -Algorithm SHA256).Hash -ne $manifest.corresponding_source_sha256) {
    throw 'Corresponding-source archive hash mismatch.'
}
if (Test-Path -LiteralPath $OutputDirectory) { throw 'Output directory must be new.' }
if (!(Test-Path -LiteralPath $Iscc -PathType Leaf)) { throw 'Inno Setup 6 compiler not found.' }
$files = @('clippings.exe')
foreach ($entry in $manifest.runtime) {
    $source = Join-Path $ReleaseDirectory $entry.name
    if (!(Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing runtime: $source" }
    if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ne $entry.sha256) {
        throw "Runtime hash mismatch: $($entry.name)"
    }
    $files += $entry.name
}
if (!(Test-Path -LiteralPath (Join-Path $ReleaseDirectory 'clippings.exe') -PathType Leaf)) {
    throw 'Missing clippings.exe.'
}
$payload = Join-Path $OutputDirectory 'payload'
$downloads = Join-Path $OutputDirectory 'downloads'
$docs = Join-Path $payload 'clippings-1.0-docs'
New-Item -ItemType Directory -Path $docs,$downloads -Force | Out-Null
foreach ($name in $files) {
    $source = Join-Path $ReleaseDirectory $name
    Copy-Item -LiteralPath $source -Destination $payload
    if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath (Join-Path $payload $name)).Hash) {
        throw "Copy hash mismatch: $name"
    }
}
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'notices') -Destination $docs -Recurse
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'THIRD-PARTY-NOTICES.md'),$manifestPath -Destination $docs
Copy-Item -LiteralPath $projectLicense -Destination (Join-Path $docs 'CLIPPINGS-LICENSE.txt')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'FFMPEG-REPLACEMENT.txt') -Destination $docs
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'PORTABLE-README.txt') -Destination $docs
Copy-Item -LiteralPath $CorrespondingSourceArchive -Destination (Join-Path $docs 'FFmpeg-corresponding-source.zip')
Copy-Item -LiteralPath $CorrespondingSourceArchive -Destination (Join-Path $downloads 'clippings-1.0.1-ffmpeg-corresponding-source.zip')
& $Iscc "/DPayloadDir=$payload" "/DOutputDir=$downloads" (Join-Path $PSScriptRoot 'clippings.iss')
if ($LASTEXITCODE) { throw "Installer compilation failed: $LASTEXITCODE" }
$portable = Join-Path $OutputDirectory 'clippings-1.0.1-portable'
Copy-Item -LiteralPath $payload -Destination $portable -Recurse
Set-Content -Encoding ascii (Join-Path $portable 'portable.mode') 'portable'
Compress-Archive -Path $portable -DestinationPath (Join-Path $downloads 'clippings-1.0.1-portable.zip') -CompressionLevel Optimal
Get-ChildItem $downloads -File | ForEach-Object {
    $hash = Get-FileHash $_.FullName -Algorithm SHA256
    "$($hash.Hash)  $($_.Name)"
} | Set-Content -Encoding ascii (Join-Path $downloads 'SHA256SUMS.txt')
