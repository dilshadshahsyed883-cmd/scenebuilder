# SPDX-License-Identifier: AGPL-3.0-or-later
$ErrorActionPreference="Stop"
$client=Join-Path $PSScriptRoot "..\src\concat_gpu_client.ps1"
. $client -DefineOnly
$temp=Join-Path ([IO.Path]::GetTempPath()) ("concat-groq-zip-"+[Guid]::NewGuid().ToString("N"))
[IO.Directory]::CreateDirectory($temp)|Out-Null
try {
    $audio=Join-Path $temp "voice.wav"
    [IO.File]::WriteAllText($audio,"original narration bytes")
    $manifest=Join-Path $temp "concat.json"
    $sidecar=Join-Path $temp "groq-transcript.json"
    $doc=@{version=1;activeTimelineId="tl";media=@(@{id="m1";path="voice.wav";kind="audio"});timelines=@(@{id="tl";clips=@(@{id="a1";kind="audio";mediaId="m1";start=0;sourceStart=0;duration=2;speed=1})});gpuCaptionRequest=@{version=1;model="small";sourceClipId="a1";preset="classic";wordTimestamps=$true;renderAfter=$true}}
    $cache=@{version=1;model="whisper-large-v3-turbo";sourceClipId="a1";sha256=(SHA-File $audio);sourceStart=0;duration=2;speed=1;audioStream=$null;language="en";transcript=@{version=1;timing="provided-word-timestamps";cues=@(@{startMs=0;endMs=500;text="Hello";words=@(@{text="Hello";startMs=0;endMs=500})})}}
    $doc|ConvertTo-Json -Depth 20|Set-Content -LiteralPath $manifest -Encoding UTF8
    $cache|ConvertTo-Json -Depth 20|Set-Content -LiteralPath $sidecar -Encoding UTF8
    $before=SHA-File $manifest
    function Read-BundledManifest($zip) {
        $archive=[IO.Compression.ZipFile]::OpenRead($zip)
        try {
            if ($archive.GetEntry("project/groq-transcript.json")) {throw "Sidecar leaked as bundle member"}
            $reader=[IO.StreamReader]::new($archive.GetEntry("project/concat.json").Open())
            try {return ($reader.ReadToEnd()|ConvertFrom-Json)} finally {$reader.Dispose()}
        } finally {$archive.Dispose()}
    }
    $zip=Join-Path $temp "valid.zip"
    Concat-Bundle $temp $zip
    $bundled=Read-BundledManifest $zip
    if ($bundled.gpuCaptionRequest.transcript.cues[0].words[0].text -cne "Hello" -or $bundled.gpuCaptionRequest.model -cne "small") {throw "Valid Groq transcript not reused"}
    if ((SHA-File $manifest) -cne $before) {throw "Saved project changed"}
    [IO.File]::AppendAllText($audio,"changed")
    $zip=Join-Path $temp "stale.zip"
    Concat-Bundle $temp $zip
    if ($null -ne (Read-BundledManifest $zip).gpuCaptionRequest.transcript) {throw "Stale audio hash reused"}
    $cache.sha256=SHA-File $audio
    $cache.duration=1
    $cache|ConvertTo-Json -Depth 20|Set-Content -LiteralPath $sidecar -Encoding UTF8
    $zip=Join-Path $temp "trim.zip"
    Concat-Bundle $temp $zip
    if ($null -ne (Read-BundledManifest $zip).gpuCaptionRequest.transcript) {throw "Stale trim reused"}
    $cache.duration=2
    $cache.transcript.cues[0].words[0].endMs=9999
    $cache|ConvertTo-Json -Depth 20|Set-Content -LiteralPath $sidecar -Encoding UTF8
    $zip=Join-Path $temp "invalid.zip"
    Concat-Bundle $temp $zip
    if ($null -ne (Read-BundledManifest $zip).gpuCaptionRequest.transcript) {throw "Invalid timestamps reused"}
    Write-Host "PASS: Groq ZIP reuse, stale source/trim and malformed timing fallback, saved manifest unchanged"
} finally {Remove-Item -LiteralPath $temp -Recurse -Force}
