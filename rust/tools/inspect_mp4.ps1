param(
    [Parameter(Mandatory = $true, Position = 0)]
    [ValidateNotNullOrEmpty()]
    [string] $Mp4Path,

    [Parameter()]
    [string] $FfprobePath,

    # Decodes video frames to inspect presentation timestamps; optional for large clips.
    [switch] $Cadence
)

$ErrorActionPreference = 'Stop'

$clip = (Resolve-Path -LiteralPath $Mp4Path).Path
if ([IO.Path]::GetExtension($clip) -ine '.mp4') {
    throw "Expected an MP4 file: $clip"
}

if ([string]::IsNullOrWhiteSpace($FfprobePath)) {
    $candidates = @(
        (Join-Path $PSScriptRoot '..\target\release\ffprobe.exe'),
        (Join-Path $PSScriptRoot '..\target\debug\ffprobe.exe')
    )
    $command = Get-Command ffprobe.exe -ErrorAction SilentlyContinue
    if ($command) { $candidates += $command.Source }
    $probe = $candidates | ForEach-Object { [IO.Path]::GetFullPath($_) } | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $probe) {
        throw 'ffprobe.exe was not found. Build clippings first or pass -FfprobePath.'
    }
} else {
    $probe = (Resolve-Path -LiteralPath $FfprobePath).Path
}

$arguments = @(
    '-v', 'error',
    '-show_entries', 'format=duration,size,bit_rate:stream=index,codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate,nb_frames,duration,time_base,codec_time_base,sample_rate,channels,channel_layout',
    '-of', 'json',
    $clip
)
$jsonLines = & $probe @arguments
if ($LASTEXITCODE -ne 0) {
    throw "ffprobe failed with exit code $LASTEXITCODE for '$clip'."
}
$data = ($jsonLines -join [Environment]::NewLine) | ConvertFrom-Json
$video = @($data.streams | Where-Object { $_.codec_type -eq 'video' })
$audio = @($data.streams | Where-Object { $_.codec_type -eq 'audio' })
$formatSize = if ($data.format.size) { [long] $data.format.size } else { (Get-Item -LiteralPath $clip).Length }

$cadenceResult = $null
if ($Cadence -and $video.Count -gt 0 -and $video[0].time_base) {
    $parts = $video[0].time_base.Split('/')
    $tickSeconds = [double]::Parse($parts[0], [Globalization.CultureInfo]::InvariantCulture) /
        [double]::Parse($parts[1], [Globalization.CultureInfo]::InvariantCulture)
    $count = 0L; $first = $null; $previous = $null
    $minDelta = [long]::MaxValue; $maxDelta = 0L; $nonIncreasing = 0L
    & $probe -v error -select_streams v:0 -show_frames -show_entries 'frame=best_effort_timestamp' -of 'csv=p=0' $clip |
        ForEach-Object {
            if ($_ -match '^(-?\d+)(?:,|$)') {
                $pts = [long] $Matches[1]
                if ($null -eq $first) { $first = $pts }
                if ($null -ne $previous) {
                    $delta = $pts - $previous
                    if ($delta -le 0) { $nonIncreasing++ }
                    $minDelta = [Math]::Min($minDelta, $delta)
                    $maxDelta = [Math]::Max($maxDelta, $delta)
                }
                $previous = $pts
                $count++
            }
        }
    if ($LASTEXITCODE -ne 0) { throw "ffprobe frame scan failed for '$clip'." }
    $span = if ($count -gt 1) { ($previous - $first) * $tickSeconds } else { 0 }
    $cadenceResult = [PSCustomObject]@{
        TimestampedFrames = $count
        PresentationSpanSeconds = [Math]::Round($span, 6)
        IntervalsPerSecond = if ($span -gt 0) { [Math]::Round(($count - 1) / $span, 3) } else { $null }
        MinIntervalMs = if ($count -gt 1) { [Math]::Round($minDelta * $tickSeconds * 1000, 4) } else { $null }
        MaxIntervalMs = if ($count -gt 1) { [Math]::Round($maxDelta * $tickSeconds * 1000, 4) } else { $null }
        NonIncreasingTimestamps = $nonIncreasing
        VariableIntervals = ($count -gt 2 -and ($maxDelta - $minDelta) -gt 1)
    }
}

[PSCustomObject]@{
    File             = $clip
    DurationSeconds  = if ($data.format.duration) { [Math]::Round([double]::Parse($data.format.duration, [Globalization.CultureInfo]::InvariantCulture), 3) } else { $null }
    FileSizeBytes    = $formatSize
    VideoStreamCount = $video.Count
    Video            = @($video | ForEach-Object {
        [PSCustomObject]@{
            Index      = $_.index
            Codec      = $_.codec_name
            Resolution = if ($_.width -and $_.height) { "$($_.width)x$($_.height)" } else { $null }
            AverageFPS = $_.avg_frame_rate
            NominalFPS = $_.r_frame_rate
            FrameCount = $_.nb_frames
            StreamDuration = $_.duration
            StreamTimeBase = $_.time_base
            CodecTimeBase = $_.codec_time_base
        }
    })
    AudioStreamCount = $audio.Count
    AudioPresent     = ($audio.Count -gt 0)
    TimestampCadence = $cadenceResult
    Audio            = @($audio | ForEach-Object {
        [PSCustomObject]@{
            Index         = $_.index
            Codec         = $_.codec_name
            SampleRateHz  = $_.sample_rate
            Channels      = $_.channels
            ChannelLayout = $_.channel_layout
        }
    })
} | ConvertTo-Json -Depth 5
