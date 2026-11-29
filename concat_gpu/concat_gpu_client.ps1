#Requires -Version 5.1
# Embedded in the actual Concat Windows EXE. No additional desktop editor.
# Use only the existing SaladCloud Gateway and existing VPS receiver.
param(
    [ValidateSet("Submit","Save","Test","Prepare","Upload","Status","Retry","Cancel","OfflineBundle")][string]$Operation="Submit",
    [string]$ProjectDir,
    [string]$Job,
    [string]$SnapshotID,
    [string]$JobDomain,
    [string]$DisplayName,
    [switch]$BundleOnly,
    [string]$BundlePath,
    [switch]$DefineOnly
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

function SHA-Bytes([byte[]]$bytes) {
    $h=[Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($h.ComputeHash($bytes))).Replace("-","").ToLowerInvariant() }
    finally { $h.Dispose() }
}
function SHA-File([string]$file) {
    return (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
}
function Gateway([string]$raw) {
    $value=$raw.Trim().TrimEnd("/")
    $u=$null
    if (-not [Uri]::TryCreate($value,[UriKind]::Absolute,[ref]$u)) { throw "Invalid Salad HTTPS Gateway URL" }
    if ($u.Scheme -ne "https" -or -not $u.Host.ToLowerInvariant().EndsWith(".salad.cloud") -or $u.UserInfo -or $u.Port -ne 443 -or $u.AbsolutePath -ne "/" -or $u.Query -or $u.Fragment) {
        throw "Use the existing Salad Gateway HTTPS origin only"
    }
    return $value
}
# Friendly labels are metadata only. Queue/snapshot paths keep their validated unique IDs.
function Friendly-Base([string]$value) {
    $safe=([regex]::Replace($value.Trim(),'[\x00-\x1f\x7f-\x9f<>:"/\\|?*]','_')).TrimEnd([char[]]'. ')
    if ($safe.Length -gt 120) {
        $safe=$safe.Substring(0,120)
        if ([char]::IsHighSurrogate($safe[$safe.Length-1])) {$safe=$safe.Substring(0,$safe.Length-1)}
        $safe=$safe.TrimEnd([char[]]'. ')
    }
    if (-not $safe -or $safe -eq '.' -or $safe -eq '..') {$safe='Untitled'}
    $head=($safe -split '\.',2)[0]
    if ($head -match '^(CON|PRN|AUX|NUL|CLOCK\$|CONIN\$|CONOUT\$|COM[1-9\u00b9\u00b2\u00b3]|LPT[1-9\u00b9\u00b2\u00b3])$') {
        if ($safe.Length -ge 120) {$safe=$safe.Substring(0,119);if ([char]::IsHighSurrogate($safe[$safe.Length-1])) {$safe=$safe.Substring(0,$safe.Length-1)}}
        $safe='_'+$safe
    }
    return $safe
}
function Friendly-File([string]$value,[string]$extension) {
    $value=$value.Trim()
    if ($value.EndsWith($extension,[StringComparison]::OrdinalIgnoreCase)) {$value=$value.Substring(0,$value.Length-$extension.Length)}
    return (Friendly-Base $value)+$extension
}
function Friendly-Numbered([string]$value,[int]$number) {
    $safe=Friendly-Base $value
    if ($number -le 1) {return $safe}
    $suffix=" ($number)";$maximum=120-$suffix.Length
    if ($safe.Length -gt $maximum) {
        $safe=$safe.Substring(0,$maximum)
        if ([char]::IsHighSurrogate($safe[$safe.Length-1])) {$safe=$safe.Substring(0,$safe.Length-1)}
    }
    return $safe.TrimEnd([char[]]'. ')+$suffix
}
function Project-Names($project,[string]$fallback) {
    $name=[string]$project.name
    if (-not $name.Trim()) {
        $timeline=@($project.timelines | Where-Object {$_.id -eq $project.activeTimelineId}) | Select-Object -First 1
        if (-not $timeline) {$timeline=@($project.timelines) | Select-Object -First 1}
        $name=[string]$timeline.name
    }
    if (-not $name.Trim()) {$name=$fallback}
    $chosen=[string]$project.outputBasename
    if (-not $chosen.Trim()) {$chosen=$name}
    $base=Friendly-Base $chosen
    return @{project_name=$name;display_name=(Friendly-Base $name);output_basename=$base;
        bundle_filename=(Friendly-File $base '.zip');output_filename=(Friendly-File $base '.mp4')}
}
function Archive-FriendlyName([string]$zip) {
    $archive=[IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $entry=$archive.GetEntry('bundle.json')
        if ($entry) {
            $reader=[IO.StreamReader]::new($entry.Open(),[Text.Encoding]::UTF8)
            try {$metadata=$reader.ReadToEnd() | ConvertFrom-Json} finally {$reader.Dispose()}
            if ($metadata.bundle_filename) {return (Friendly-File ([string]$metadata.bundle_filename) '.zip')}
        }
    } finally {$archive.Dispose()}
    if ($DisplayName) {return (Friendly-File $DisplayName '.zip')}
    return (Friendly-File ([IO.Path]::GetFileNameWithoutExtension($zip)) '.zip')
}

# Reuse only the exact narration window and exact bytes already hashed for the ZIP.
# The sidecar contains no credentials and is never copied as a bundle member.
function Groq-BundleTranscript($project,[string]$dir,$refs) {
    try {
        $request=$project.gpuCaptionRequest
        if ($null -eq $request -or $request.enabled -eq $false -or $null -ne $request.transcript -or $request.version -ne 1 -or -not $request.wordTimestamps) {return $null}
        $cachePath=Join-Path $dir "groq-transcript.json"
        if (-not (Test-Path -LiteralPath $cachePath -PathType Leaf)) {return $null}
        $info=Get-Item -LiteralPath $cachePath
        if ($info.Length -le 0 -or $info.Length -gt 16MB -or ($info.Attributes -band [IO.FileAttributes]::ReparsePoint)) {return $null}
        $cache=Get-Content -LiteralPath $cachePath -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($cache.version -ne 1 -or $cache.model -cne "whisper-large-v3-turbo" -or $cache.sourceClipId -cne $request.sourceClipId -or $cache.sha256 -notmatch '^[a-f0-9]{64}
    $manifest=Join-Path $dir "concat.json"
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { $manifest=Join-Path $dir "wolfcut.json" }
    if ($snapshot) {$manifest=$snapshot}
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { throw "No saved Concat project (concat.json)" }
    $manifestSize=(Get-Item -LiteralPath $manifest).Length
    if ($manifestSize -le 0 -or $manifestSize -gt 128MB) {
        throw "GPU project JSON is $(Format-ByteSize $manifestSize); permitted size is 1 byte to 128 MiB."
    }
    $project=Get-Content -LiteralPath $manifest -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($null -eq $project.media) { throw "Concat document has no media table" }
    $media=@($project.media)
    if ($media.Count -gt 20000) { throw "Too many media records" }
    $lookup=New-Object 'System.Collections.Generic.Dictionary[string,object]' ([StringComparer]::OrdinalIgnoreCase)
    $refs=New-Object 'System.Collections.Generic.List[object]'
    $total=[long]0
    for ($i=0;$i -lt $media.Count;$i++) {
        $raw=[string]$media[$i].path
        if (-not $raw) { continue }
        $candidate=if ([IO.Path]::IsPathRooted($raw)) {$raw} else {Join-Path $dir $raw}
        $source=(Resolve-Path -LiteralPath $candidate -ErrorAction Stop).ProviderPath
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing input media" }
        if (-not $lookup.ContainsKey($source)) {
            $ext=[IO.Path]::GetExtension($source).ToLowerInvariant()
            if ($ext -notmatch '^\.[a-z0-9]{1,12}$') {$ext=""}
            $id=(SHA-Bytes ([Text.Encoding]::UTF8.GetBytes($source))).Substring(0,32)
            $name="media/$id$ext"
            $info=Get-Item -LiteralPath $source
            $total+=[long]$info.Length
            if ($total -gt 4GB) {throw "Project media exceeds 4 GiB Salad limit"}
            $lookup.Add($source,[pscustomobject]@{
                member=$name;source=$source;size=[long]$info.Length;sha256=(SHA-File $source)
            })
        }
        $item=$lookup[$source]
        [void]$refs.Add(@{index=[int]$i;member=$item.member;size=$item.size;sha256=$item.sha256})
    }
    $provided=Groq-BundleTranscript $project $dir $refs
    $manifestOverride=$null
    if ($null -ne $provided) {
        $project.gpuCaptionRequest | Add-Member -NotePropertyName transcript -NotePropertyValue $provided -Force
        $candidateJson=$project | ConvertTo-Json -Depth 100 -Compress
        if ([Text.Encoding]::UTF8.GetByteCount($candidateJson) -le 128MB) {$manifestOverride=$candidateJson}
    }
    $packed=[long]0
    $lastPercent=-1
    $stream=[IO.File]::Open($zip,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write)
    try {
        $archive=[IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Create,$true)
        try {
            $controlData=[ordered]@{version=1;project_file=[IO.Path]::GetFileName($manifest);references=@($refs.ToArray());render_contract=[ordered]@{id="concat-cuda-hybrid-v1";version=2}}
            $names=Project-Names $project ([IO.Path]::GetFileName($dir.TrimEnd([char[]]'\/')))
            foreach ($key in @($names.Keys | Sort-Object)) {$controlData[$key]=$names[$key]}
            $control=$controlData | ConvertTo-Json -Depth 8 -Compress
            $entry=$archive.CreateEntry("bundle.json",[IO.Compression.CompressionLevel]::Optimal)
            $writer=[IO.StreamWriter]::new($entry.Open(),[Text.UTF8Encoding]::new($false))
            try {$writer.Write($control)} finally {$writer.Dispose()}
            if ($null -eq $manifestOverride) {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$manifest,("project/"+[IO.Path]::GetFileName($manifest)),[IO.Compression.CompressionLevel]::Optimal) | Out-Null
            } else {
                $entry=$archive.CreateEntry(("project/"+[IO.Path]::GetFileName($manifest)),[IO.Compression.CompressionLevel]::Optimal)
                $writer=[IO.StreamWriter]::new($entry.Open(),[Text.UTF8Encoding]::new($false))
                try {$writer.Write($manifestOverride)} finally {$writer.Dispose()}
            }
            foreach($f in $lookup.Values) {
                [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$f.source,$f.member,[IO.Compression.CompressionLevel]::NoCompression) | Out-Null
                # Telemetry only: do not change any ZIP entries, compression, or ordering.
                if ($Operation -eq "OfflineBundle") {
                    $packed += [long]$f.size
                    $pct=if ($total -gt 0) {[int][Math]::Min(99,[Math]::Floor(99.0*$packed/$total))} else {99}
                    if ($pct -ne $lastPercent) {
                        Report "Packing media: $(Format-UploadProgress $packed $total)" $pct
                        $lastPercent=$pct
                    }
                }
            }
        } finally {$archive.Dispose()}
    } finally {$stream.Dispose()}
    Report "Packaged $($lookup.Count) media files." $(if ($Operation -eq "OfflineBundle") {99} else {0})
}
function Format-ByteSize([long]$bytes) {
    if ($bytes -lt 0) { $bytes = 0 }
    if ($bytes -ge 1GB) { return ("{0:0.00} GB" -f ($bytes / 1GB)) }
    if ($bytes -ge 1MB) { return ("{0:0.00} MB" -f ($bytes / 1MB)) }
    if ($bytes -ge 1KB) { return ("{0:0.00} KB" -f ($bytes / 1KB)) }
    return ("{0} B" -f $bytes)
}

function Format-UploadProgress([long]$transferred, [long]$total) {
    if ($total -le 0) { return "0 B / 0 B (0%)" }
    $pct = [int][Math]::Min(100, [Math]::Max(0, [Math]::Floor(([double]$transferred / [double]$total) * 100)))
    $tStr = Format-ByteSize $transferred
    $totStr = Format-ByteSize $total
    return "$tStr / $totStr ($pct%)"
}

function Submit-Zip([string]$zip,[string]$job,[string]$domain,$headers) {
    $size=(Get-Item -LiteralPath $zip).Length
    # Surface the real package size even before worker negotiation or hashing.
    $friendlyZip=Archive-FriendlyName $zip
    Report "GPU upload package: $friendlyZip · $(Format-UploadProgress 0 $size)" 0 "" $false "" "" 0 $size
    $sha=SHA-File $zip
    $root="$domain/api/uploads/$job"
    $existing=$null
    try {$existing=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/jobs/$job" -Headers $headers -TimeoutSec 30}
    catch {
        $response=$_.Exception.Response
        if (-not $response -or [int]$response.StatusCode -ne 404) {throw}
    }
    if ($existing) {
        if ($existing.sha256 -ne $sha -or [long]$existing.size -ne $size) {
            throw "Existing worker job does not match the saved snapshot."
        }
        $formatted = Format-UploadProgress $size $size
        Report "Resuming job $job ($($existing.state)). $formatted" 100 "" $false "" "" $size $size
        return
    }
    $manifest=@{size=[long]$size;sha256=$sha;render_mode="cuda-hybrid-v1";bundle_filename=$friendlyZip} | ConvertTo-Json -Compress
    $session=Invoke-RestMethod -MaximumRedirection 0 -Method Post -Uri $root -Headers $headers -ContentType "application/json" -Body $manifest -TimeoutSec 30
    if ($session.render_mode -ne "cuda-hybrid-v1") {throw "This worker does not support the matching CUDA hybrid render mode"}
    $chunkSize=[long]$session.chunk_size
    $count=[int]$session.total_chunks
    if ($chunkSize -lt 1 -or $chunkSize -gt 8388608 -or $count -ne [int][Math]::Ceiling($size/$chunkSize)) {
        throw "Invalid Salad chunk layout"
    }
    $seen=@($session.uploaded)
    $uploadedMap = New-Object 'System.Collections.Generic.HashSet[int]'
    [long]$transferredBytes = 0
    foreach ($idx in $seen) {
        if ($idx -ge 0 -and $idx -lt $count -and $uploadedMap.Add([int]$idx)) {
            $chunkLen = [long][Math]::Min($chunkSize, ($size - [long]$idx * $chunkSize))
            if ($chunkLen -gt 0) { $transferredBytes += $chunkLen }
        }
    }
    $input=[IO.File]::OpenRead($zip)
    try {
        for($i=0;$i -lt $count;$i++) {
            $chunkLen = [long][Math]::Min($chunkSize, ($size - [long]$i * $chunkSize))
            if ($seen -contains $i) {
                if ($uploadedMap.Add([int]$i)) {
                    $transferredBytes += $chunkLen
                }
                $pct = if ($size -gt 0) { [int][Math]::Min(100, [Math]::Max(0, [Math]::Floor(([double]$transferredBytes / [double]$size) * 100))) } else { 100 }
                $formatted = Format-UploadProgress $transferredBytes $size
                Report "Verified upload chunk $($i+1) of $count ($formatted)." $pct "" $false "" "" $transferredBytes $size
                continue
            }
            $length=[int]$chunkLen
            $bytes=New-Object byte[] $length
            [void]$input.Seek(([long]$i*$chunkSize),[IO.SeekOrigin]::Begin)
            $offset=0
            while($offset -lt $length) {
                $n=$input.Read($bytes,$offset,$length-$offset)
                if ($n -le 0) {throw "Unexpected ZIP EOF"}
                $offset+=$n
            }
            $h=@{
                "Salad-Api-Key"=$headers["Salad-Api-Key"];
                "Authorization"=$headers["Authorization"];
                "X-Content-SHA256"=(SHA-Bytes $bytes)
            }
            $ok=$false
            for($attempt=1;$attempt -le 3;$attempt++) {
                try {
                    Invoke-RestMethod -MaximumRedirection 0 -Method Put -Uri "$root/chunks/$i" -Headers $h -ContentType "application/octet-stream" -Body $bytes -TimeoutSec 95 | Out-Null
                    $ok=$true
                    break
                } catch {
                    try {
                        $check=Invoke-RestMethod -MaximumRedirection 0 -Uri $root -Headers $headers -TimeoutSec 30
                        if (@($check.uploaded) -contains $i) {$ok=$true;break}
                    } catch {}
                    if ($attempt -eq 3) {throw}
                    Start-Sleep -Seconds (2*$attempt)
                }
            }
            if (-not $ok) {throw "Upload failed at chunk $i"}
            if ($uploadedMap.Add([int]$i)) {
                $transferredBytes += $chunkLen
            }
            $pct = if ($size -gt 0) { [int][Math]::Min(100, [Math]::Max(0, [Math]::Floor(([double]$transferredBytes / [double]$size) * 100))) } else { 100 }
            $formatted = Format-UploadProgress $transferredBytes $size
            Report "Uploaded chunk $($i+1) of $count ($formatted)." $pct "" $false "" "" $transferredBytes $size
        }
    } finally {$input.Dispose()}
    $done=Invoke-RestMethod -MaximumRedirection 0 -Method Post -Uri "$root/complete" -Headers $headers -TimeoutSec 95
    $formatted = Format-UploadProgress $size $size
    Report "Salad verified the upload ($($done.state)). $formatted" 100 "" $false "" "" $size $size
}
function Report([string]$message,[int]$progress=-1,[string]$location="",[bool]$failed=$false,[string]$phase="",[string]$metrics="",[long]$transferred_bytes=-1,[long]$total_bytes=-1) {
    if ($headers) {
        foreach ($secret in @($headers["Salad-Api-Key"],$headers.Authorization.Substring(7))) {
            if ($secret) {$message=$message.Replace($secret,"[redacted]")}
        }
    }
    $obj=[ordered]@{message=$message;progress=$progress;location=$location;failed=$failed;phase=$phase;metrics=$metrics}
    if ($transferred_bytes -ge 0) { $obj["transferred_bytes"] = $transferred_bytes }
    if ($total_bytes -ge 0) { $obj["total_bytes"] = $total_bytes }
    [Console]::WriteLine(($obj | ConvertTo-Json -Compress))
}

function Format-RenderMetrics($status) {
    # Older workers omit the fields; they must remain compatible.
    if ($null -eq $status.render_time_seconds -or $null -eq $status.average_fps -or
        $null -eq $status.speed_multiplier) {return ""}
    try {
        $seconds=[double]$status.render_time_seconds
        $fps=[double]$status.average_fps
        $speed=[double]$status.speed_multiplier
        if ($seconds -le 0 -or $fps -le 0 -or $speed -le 0 -or
            [double]::IsNaN($seconds) -or [double]::IsInfinity($seconds) -or
            [double]::IsNaN($fps) -or [double]::IsInfinity($fps) -or
            [double]::IsNaN($speed) -or [double]::IsInfinity($speed)) {return ""}
        return ("Render Time: {0:0.00} s | Average FPS: {1:0.00} | Speed: {2:0.00}x" -f $seconds,$fps,$speed)
    } catch {return ""}
}

function Read-Connection([string]$configFile) {
    if (Test-Path -LiteralPath $configFile) {
        return Get-Content -LiteralPath $configFile -Raw -Encoding UTF8 | ConvertFrom-Json
    }
}

function Resolve-Connection($saved,$draft) {
    if ($null -eq $draft) {
        if (!$saved) {throw "Set up Salad in Settings > GPU Config before sending a project."}
        $saved.domain=Gateway $saved.domain
        return $saved
    }
    $domain=Gateway ([string]$draft.domain)
    if ($saved -and $saved.domain -ne $domain -and (!$draft.salad -or !$draft.renderer)) {
        throw "Enter both credentials when changing the Salad access domain."
    }
    if ($draft.renderer -and ([string]$draft.renderer).Trim().Length -lt 32) {
        throw "Renderer API Token must contain at least 32 characters."
    }
    $salad=if ($draft.salad) {
        ConvertFrom-SecureString (ConvertTo-SecureString ([string]$draft.salad).Trim() -AsPlainText -Force)
    } elseif ($saved) {$saved.salad}
    $renderer=if ($draft.renderer) {
        ConvertFrom-SecureString (ConvertTo-SecureString ([string]$draft.renderer).Trim() -AsPlainText -Force)
    } elseif ($saved) {$saved.renderer}
    if (!$salad -or !$renderer) {throw "Enter the Salad API Key and Renderer API Token."}
    [pscustomobject]@{domain=$domain;salad=$salad;renderer=$renderer}
}

function Save-Connection($config,[string]$path) {
    # Windows PowerShell encrypts these two values with user-scoped DPAPI.
    $temporary=$path+"."+[Guid]::NewGuid().ToString("N")+".tmp"
    try {
        [IO.File]::WriteAllText($temporary,($config | ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
        if ([IO.File]::Exists($path)) {[IO.File]::Replace($temporary,$path,$null)}
        else {[IO.File]::Move($temporary,$path)}
    } finally {
        Remove-Item -LiteralPath $temporary -ErrorAction SilentlyContinue
    }
}

function New-ConnectionHeaders($config) {
    $saladPtr=[IntPtr]::Zero
    $rendererPtr=[IntPtr]::Zero
    try {
        $saladPtr=[Runtime.InteropServices.Marshal]::SecureStringToBSTR((ConvertTo-SecureString ([string]$config.salad)))
        $rendererPtr=[Runtime.InteropServices.Marshal]::SecureStringToBSTR((ConvertTo-SecureString ([string]$config.renderer)))
        $saladKey=[Runtime.InteropServices.Marshal]::PtrToStringBSTR($saladPtr)
        $rendererKey=[Runtime.InteropServices.Marshal]::PtrToStringBSTR($rendererPtr)
        if (!$saladKey -or $rendererKey.Length -lt 32) {throw "Invalid saved credentials."}
        @{"Salad-Api-Key"=$saladKey;"Authorization"="Bearer $rendererKey"}
    } catch {
        throw "Saved credentials could not be unlocked. Re-enter both keys in GPU Config."
    } finally {
        if ($saladPtr -ne [IntPtr]::Zero) {[Runtime.InteropServices.Marshal]::ZeroFreeBSTR($saladPtr)}
        if ($rendererPtr -ne [IntPtr]::Zero) {[Runtime.InteropServices.Marshal]::ZeroFreeBSTR($rendererPtr)}
    }
}

function Test-Worker([string]$domain,$headers) {
    $health=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/health/ready" -Headers $headers -TimeoutSec 30
    if (!$health.ok -or $health.cuda_stage1 -ne $true) {
        throw "The worker is not ready for Concat CUDA Stage 1."
    }
    # Readiness can be public. This route also verifies the renderer token.
    $diagnostics=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/diagnostics/gpu" -Headers $headers -TimeoutSec 30
    if ($diagnostics.cuda_stage1 -ne $true -or !$diagnostics.ffmpeg_available -or !$diagnostics.ffprobe_available) {
        throw "The worker lacks the required Concat CUDA tools."
    }
    try {
        $capabilities=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/capabilities" -Headers $headers -TimeoutSec 30
    } catch {
        if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404) {
            throw "The Salad worker uses an older image. Start the matching Concat GPU candidate."
        }
        throw
    }
    if ($capabilities.api_version -ne 1 -or @($capabilities.bundle_versions) -notcontains 1 -or
        @($capabilities.render_modes) -notcontains "cuda-hybrid-v1" -or
        $capabilities.validation_version -ne 1) {
        throw "The Salad worker image does not match this Concat GPU build."
    }
    # The EXE and Salad image negotiate directly; VPS_1 never decides render features.
    if ($null -eq $capabilities.render_contract -or
        $capabilities.render_contract -is [Array] -or
        $capabilities.render_contract.id -isnot [string] -or
        $capabilities.render_contract.id -cne "concat-cuda-hybrid-v1" -or
        ($capabilities.render_contract.version -isnot [int] -and
         $capabilities.render_contract.version -isnot [long]) -or
        $capabilities.render_contract.version -ne 2) {
        throw "Concat EXE / Salad image render contract mismatch. Use a matching GPU image."
    }
    return $capabilities
}


function Validate-WorkerProject([string]$manifest,[string]$domain,$headers,$capabilities) {
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
        throw "GPU project manifest missing; save the project again."
    }
    [long]$size=(Get-Item -LiteralPath $manifest).Length
    [long]$maxBytes=128MB
    if ($null -ne $capabilities.max_project_manifest_bytes) {
        [long]$serverLimit=$capabilities.max_project_manifest_bytes
        if ($serverLimit -le 0) {throw "Salad worker advertises an invalid project manifest limit."}
        $maxBytes=[Math]::Min($maxBytes,$serverLimit)
    }
    Report "Validating GPU project JSON ($(Format-ByteSize $size); maximum $(Format-ByteSize $maxBytes))." 0
    if ($size -le 0) {throw "GPU project JSON is empty. Save the project again."}
    if ($size -gt $maxBytes) {
        throw "GPU project JSON is $(Format-ByteSize $size), above worker limit $(Format-ByteSize $maxBytes). Reduce the project or update the Salad worker image."
    }
    $payload=[IO.File]::ReadAllBytes($manifest)
    try {
        $result=Invoke-RestMethod -MaximumRedirection 0 -Method Post -Uri "$domain/api/validate" -Headers $headers -ContentType "application/json" -Body $payload -TimeoutSec 150
    } catch {
        $response=$_.Exception.Response
        if ($response) {
            switch ([int]$response.StatusCode) {
                400 {throw "Salad worker rejected invalid project JSON ($(Format-ByteSize $size)). Check the saved project file."}
                413 {throw "Salad worker rejected the $(Format-ByteSize $size) project JSON as too large. The running worker image may be outdated."}
                415 {throw "Salad worker expects application/json for project validation."}
            }
        }
        throw
    }
    if ($result.ok -ne $true) {
        $reason=@($result.errors) -join "; "
        if (!$reason) {$reason="Unknown unsupported project feature"}
        throw "GPU project compatibility failed ($(Format-ByteSize $size)): $reason"
    }
    Report "GPU compatibility verified ($(Format-ByteSize $size)) before media upload." 0
}

function Get-Output([string]$domain,[string]$job,$status,$headers,[string]$outputs) {
    if ($job -cnotmatch '^concat-cuda-[a-f0-9]{16}$' -or $status.output_sha256 -cnotmatch '^[a-f0-9]{64}$' -or
        [long]$status.output_size -le 0) {throw "The worker did not provide valid MP4 integrity metadata."}
    New-Item -ItemType Directory -Force -Path $outputs | Out-Null
    $base=[string]$status.output_basename
    if (-not $base) {
        if ($status.output_filename) {$base=[IO.Path]::GetFileNameWithoutExtension([string]$status.output_filename)}
        elseif ($DisplayName) {$base=$DisplayName} else {$base=$job}
    }
    $base=Friendly-Base $base
    $output=$null
    for ($number=1;$number -le 10000;$number++) {
        $candidate=Join-Path $outputs (Friendly-File (Friendly-Numbered $base $number) '.mp4')
        if (-not (Test-Path -LiteralPath $candidate)) {$output=$candidate;break}
        if ((Test-Path -LiteralPath $candidate -PathType Leaf) -and (SHA-File $candidate) -eq $status.output_sha256) {return $candidate}
    }
    if (-not $output) {throw "No unused friendly output filename is available."}
    $partial=$output+"."+[Guid]::NewGuid().ToString("N")+".part"
    try {
        Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -Uri "$domain/api/jobs/$job/output" -Headers $headers -TimeoutSec 900 -OutFile $partial
        if ((Get-Item -LiteralPath $partial).Length -ne [long]$status.output_size -or
            (SHA-File $partial) -ne $status.output_sha256) {throw "Downloaded MP4 failed checksum verification."}
        [IO.File]::Move($partial,$output)
        return $output
    } finally {
        Remove-Item -LiteralPath $partial -ErrorAction SilentlyContinue
    }
}

function Get-Captions([string]$domain,[string]$job,$status,$headers,[string]$outputs) {
    if ($job -cnotmatch '^concat-cuda-[a-f0-9]{16}$') {throw "Invalid caption job identity."}
    $directory=Join-Path $outputs $job
    New-Item -ItemType Directory -Force -Path $directory | Out-Null
    foreach ($extension in @("json","srt","vtt")) {
        $record=$status.caption_artifacts.$extension
        if (!$record -or [long]$record.size -le 0 -or [long]$record.size -gt 16777216 -or
            $record.sha256 -cnotmatch '^[a-f0-9]{64}$') {throw "Invalid caption integrity metadata."}
        $target=Join-Path $directory ("captions."+$extension)
        if (Test-Path -LiteralPath $target) {
            if ((SHA-File $target) -eq $record.sha256) {continue}
            throw "Existing captions differ; move the edited caption file before downloading again."
        }
        $partial=$target+"."+[Guid]::NewGuid().ToString("N")+".part"
        try {
            Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -Uri "$domain/api/jobs/$job/captions/$extension" -Headers $headers -TimeoutSec 120 -OutFile $partial
            if ((Get-Item -LiteralPath $partial).Length -ne [long]$record.size -or (SHA-File $partial) -ne $record.sha256) {
                throw "Caption artifact checksum verification failed."
            }
            [IO.File]::Move($partial,$target)
        } finally {Remove-Item -LiteralPath $partial -ErrorAction SilentlyContinue}
    }
    return (Join-Path $directory "captions.json")
}

function Send-Project([string]$root,[string]$gpuDataDir,[string]$domain,$headers,$capabilities) {
    $projectManifest=Join-Path $root "concat.json"
    if (!(Test-Path -LiteralPath $projectManifest -PathType Leaf)) {$projectManifest=Join-Path $root "wolfcut.json"}
    if (!(Test-Path -LiteralPath $projectManifest -PathType Leaf)) {throw "Save a Concat project before sending it."}
    Validate-WorkerProject $projectManifest $domain $headers $capabilities
    $jobs=Join-Path $gpuDataDir "Jobs"
    New-Item -ItemType Directory -Force -Path $jobs | Out-Null
    $stateFile=Join-Path $gpuDataDir ("upload-"+(SHA-Bytes ([Text.Encoding]::UTF8.GetBytes($root))).Substring(0,24)+".json")
    $fp=SHA-File $projectManifest
    $state=$null
    if (Test-Path -LiteralPath $stateFile) {
        $state=Get-Content -LiteralPath $stateFile -Raw -Encoding UTF8 | ConvertFrom-Json
    }
    if ($state -and $state.fingerprint -eq $fp -and $state.domain -eq $domain -and $state.mode -eq "cuda-hybrid-v1" -and
        $state.job -cmatch '^concat-cuda-[a-f0-9]{16}$' -and
        $state.zip -eq (Join-Path $jobs ($state.job+".zip")) -and (Test-Path -LiteralPath $state.zip -PathType Leaf)) {
        $job=[string]$state.job
        $zip=[string]$state.zip
        Report "Resuming saved project upload $job." 0
    } else {
        $job="concat-cuda-"+[Guid]::NewGuid().ToString("N").Substring(0,16)
        $zip=Join-Path $jobs ($job+".zip")
        Report "Preparing project media for upload." 0
        try {Concat-Bundle $root $zip}
        catch {Remove-Item -LiteralPath $zip -ErrorAction SilentlyContinue;throw}
        @{job=$job;zip=$zip;domain=$domain;fingerprint=$fp;mode="cuda-hybrid-v1"} |
            ConvertTo-Json | Set-Content -LiteralPath $stateFile -Encoding UTF8
    }
    Submit-Zip $zip $job $domain $headers
    $deadline=[DateTime]::UtcNow.AddHours(2)
    $lastState=""
    :poll while ([DateTime]::UtcNow -lt $deadline) {
        $status=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/jobs/$job" -Headers $headers -TimeoutSec 30
        if ($status.state -ne $lastState) {
            Report "Job $job · $($status.state)" 100
            $lastState=$status.state
        }
        switch ($status.state) {
            "captions_ready" {
                $output=Get-Captions $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")
                Report "Captions downloaded and verified. Import this JSON in Text > Captions to edit." 100 $output $false "completed"
                return
            }
            "waiting_for_gpu" {throw ("Waiting for GPU speech recognition: "+[string]$status.error)}
            "cancelled" {throw "GPU caption task cancelled. The source bundle is retained."}
            "delivered" {
                Report "Render delivered and verified." 100 "VPS Cloud Render · $job.mp4"
                break
            }
            {$_ -in "rendered","delivery_failed"} {
                Report "Downloading and verifying the MP4." 100
                try {$output=Get-Output $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")}
                catch {
                    # The worker can move from rendered to delivering before this GET.
                    if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404 -and $_.Exception.Response.ResponseUri.AbsolutePath.EndsWith("/output")) {
                        Start-Sleep -Seconds 2
                        continue poll
                    }
                    throw
                }
                if ($status.state -eq "delivery_failed") {
                    Report ("MP4 downloaded and verified. VPS delivery failed: "+[string]$status.error) 100 $output $true
                } else {Report "Render complete. MP4 downloaded and verified." 100 $output}
                break
            }
            "failed" {
                Remove-Item -LiteralPath $stateFile -ErrorAction SilentlyContinue
                throw ("GPU render failed: "+[string]$status.error)
            }
        }
        if ($status.state -eq "delivered" -or $output) {
            Remove-Item -LiteralPath $zip,$stateFile -ErrorAction SilentlyContinue
            return
        }
        Start-Sleep -Seconds 6
    }
    throw "GPU job timed out. Send the same saved project to resume status checking."
}

function Queue-Status([string]$job,[string]$domain,$headers,[string]$gpuDataDir) {
    $status=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/jobs/$job" -Headers $headers -TimeoutSec 20
    $metrics=Format-RenderMetrics $status
    switch ($status.state) {
        "queued" {Report "Uploaded. Waiting in the worker queue." 100 "" $false "queued" $metrics}
        "running" {
            $detail=if ($status.caption_state) {"GPU captions: "+[string]$status.caption_state} else {"GPU rendering."}
            Report $detail 100 "" $false "rendering" $metrics
        }
        "captions_ready" {
            $output=Get-Captions $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")
            Report "Editable captions verified. Use Text > Captions > Import GPU JSON to review." 100 $output $false "completed" $metrics
        }
        "waiting_for_gpu" {Report ("GPU ASR unavailable: "+[string]$status.error) 100 "" $true "render_failed" $metrics}
        "cancelled" {Report "Worker job cancelled; source retained." 100 "" $true "render_failed" $metrics}
        "delivering" {Report "Delivering the rendered MP4." 100 "" $false "rendering" $metrics}
        "delivered" {Report "Render delivered and verified." 100 "VPS Cloud Render - $job.mp4" $false "completed" $metrics}
        {$_ -in "rendered","delivery_failed"} {
            if ($status.caption_artifacts) {
                $captions=Get-Captions $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")
            }
            Report "Downloading and verifying the MP4." 100
            try {$output=Get-Output $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")}
            catch {
                if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404) {
                    Report "Waiting for the worker to finish delivery." 100 "" $false "rendering" $metrics
                    return
                }
                throw
            }
            if ($status.state -eq "delivery_failed") {
                Report ("MP4 downloaded. Worker delivery failed: "+[string]$status.error) 100 $output $false "completed" $metrics
            } else {Report "MP4 downloaded and verified." 100 $output $false "completed" $metrics}
        }
        "failed" {Report ("GPU render failed: "+[string]$status.error) 100 "" $true "render_failed" $metrics}
        default {throw "The worker returned an unknown render state."}
    }
}

function Invoke-QueueControl([string]$operation,[string]$job,[string]$domain,$headers,[string]$gpuDataDir) {
    if ($operation -notin "Status","Retry","Cancel") {throw "Unsupported queue control operation."}
    if ($operation -in "Retry","Cancel") {
        $endpoint=if ($operation -eq "Retry") {"retry"} else {"cancel"}
        Invoke-RestMethod -Method Post -MaximumRedirection 0 -Uri "$domain/api/jobs/$job/$endpoint" -Headers $headers -TimeoutSec 20 | Out-Null
    }
    if ($operation -eq "Cancel") {
        Report "Worker cancellation requested." -1 "" $false "cancelled"
        return
    }
    Queue-Status $job $domain $headers $gpuDataDir
}

if ($DefineOnly) {return}
if ($BundleOnly) {
    if (!$BundlePath) {throw "Offline bundle test requires -BundlePath"}
    Concat-Bundle (Resolve-Path -LiteralPath $ProjectDir).ProviderPath $BundlePath
    return
}

# Strictly local-only path. This runs before credential resolution, queue state,
# and every worker request. Snapshot naming matches Queue::add (concat.json).
if ($Operation -eq "OfflineBundle") {
    $stage=$null
    $snapshotRoot=$null
    try {
        if (!$ProjectDir -or !$BundlePath) {throw "Select a saved project and a ZIP destination."}
        $root=(Resolve-Path -LiteralPath $ProjectDir).ProviderPath
        $sourceManifest=Join-Path $root "concat.json"
        if (!(Test-Path -LiteralPath $sourceManifest -PathType Leaf)) {
            $sourceManifest=Join-Path $root "wolfcut.json"
        }
        if (!(Test-Path -LiteralPath $sourceManifest -PathType Leaf)) {
            throw "Save a Concat project before preparing its ZIP."
        }
        $target=[IO.Path]::GetFullPath($BundlePath)
        if ([IO.Path]::GetExtension($target) -ine ".zip") {throw "Choose a .zip destination."}
        $parent=[IO.Path]::GetDirectoryName($target)
        if (!(Test-Path -LiteralPath $parent -PathType Container)) {
            throw "ZIP destination folder does not exist."
        }
        if ([IO.File]::Exists($target) -or [IO.Directory]::Exists($target)) {
            throw "ZIP destination already exists. Choose a new filename."
        }
        $snapshotRoot=Join-Path ([IO.Path]::GetTempPath()) ("concat-offline-"+[Guid]::NewGuid().ToString("N"))
        [IO.Directory]::CreateDirectory($snapshotRoot) | Out-Null
        $snapshotManifest=Join-Path $snapshotRoot "concat.json"
        [IO.File]::Copy($sourceManifest,$snapshotManifest)
        $stage=Join-Path $parent ([IO.Path]::GetFileName($target)+"."+
            [Guid]::NewGuid().ToString("N")+".part")
        Report "Preparing local GPU ZIP (offline)..." 0
        Concat-Bundle $root $stage $snapshotManifest
        # Move on the same volume, atomically publishing only a complete ZIP.
        [IO.File]::Move($stage,$target)
        $bytes=(Get-Item -LiteralPath $target).Length
        Report "Offline ZIP ready: $target ($(Format-ByteSize $bytes))" 100 $target $false "offline_ready"
    } catch {
        Report $_.Exception.Message -1 "" $true "offline_failed"
        exit 1
    } finally {
        if ($stage) {Remove-Item -LiteralPath $stage -ErrorAction SilentlyContinue}
        if ($snapshotRoot) {Remove-Item -LiteralPath $snapshotRoot -Recurse -Force -ErrorAction SilentlyContinue}
    }
    return
}

$headers=$null
try {
    if (!$env:LOCALAPPDATA) {throw "Windows did not provide a local application data directory."}
    $gpuDataDir=Join-Path $env:LOCALAPPDATA "Concat\GPU"
    if ($Operation -in "Prepare","Upload","Status","Retry","Cancel") {
        if ($Job -cnotmatch '^concat-cuda-[a-f0-9]{16}$' -or
            $SnapshotID -cnotmatch '^concat-cuda-[a-f0-9]{16}$') {throw "Invalid queue job identifier."}
        $queueDir=Join-Path $gpuDataDir "Queue"
        $zip=Join-Path $queueDir ($SnapshotID+".zip")
        if ($Operation -eq "Prepare") {
            if (!(Test-Path -LiteralPath $zip)) {
                $stage=$zip+"."+[Guid]::NewGuid().ToString("N")+".part"
                $manifest=Join-Path (Join-Path $queueDir $SnapshotID) "concat.json"
                try {
                    Concat-Bundle (Resolve-Path -LiteralPath $ProjectDir).ProviderPath $stage $manifest
                    [IO.File]::Move($stage,$zip)
                } finally {Remove-Item -LiteralPath $stage -ErrorAction SilentlyContinue}
            }
            Report "Project snapshot ready." 0 "" $false "prepared"
            return
        }
    }
    $configFile=Join-Path $gpuDataDir "connection.json"
    $saved=Read-Connection $configFile
    $draft=$null
    if ($Operation -in "Save","Test") {
        $draft=[Console]::In.ReadToEnd() | ConvertFrom-Json
        if (!$draft) {throw "GPU settings were not provided."}
    }
    $config=Resolve-Connection $saved $draft
    $headers=New-ConnectionHeaders $config
    if ($Operation -in "Upload","Status","Retry","Cancel") {
        if ($config.domain -ne $JobDomain) {throw "Restore the saved worker address for this job before resuming."}
        if ($Operation -eq "Cancel") {
            Invoke-QueueControl $Operation $Job $config.domain $headers $gpuDataDir
            return
        }
        if ($Operation -eq "Upload") {
            try {
                # A helper can outlive the editor. Its lease prevents the
                # restarted editor from opening a second upload session.
                $lease=[IO.File]::Open((Join-Path $queueDir "upload.lock"),
                    [IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
            } catch [IO.IOException] {
                Report "The previous upload is still active. Click Start Queue again after it stops." -1 "" $true "offline"
                return
            }
            try {
                Report "Checking the worker before uploading." 0
                $capabilities=Test-Worker $config.domain $headers
                Validate-WorkerProject (Join-Path (Join-Path $queueDir $SnapshotID) "concat.json") $config.domain $headers $capabilities
                Report "Uploading the saved snapshot." 0 "" $false "attempted"
                Submit-Zip $zip $Job $config.domain $headers
                $zipSize = (Get-Item -LiteralPath $zip).Length
                $formatted = Format-UploadProgress $zipSize $zipSize
                Report "Upload verified. Waiting for GPU rendering ($formatted)." 100 "" $false "uploaded" "" $zipSize $zipSize
            } finally {$lease.Dispose()}
        } else {
            Invoke-QueueControl $Operation $Job $config.domain $headers $gpuDataDir
        }
        return
    }
    if ($Operation -eq "Save") {
        New-Item -ItemType Directory -Force -Path $gpuDataDir | Out-Null
        Save-Connection $config $configFile
        Report "GPU settings saved for this Windows user." -1 $config.domain
    } else {
        Report "Checking Salad gateway and renderer authentication."
        $capabilities=Test-Worker $config.domain $headers
        if ($Operation -eq "Test") {Report "Connected. The authenticated CUDA worker is ready."}
        else {Send-Project (Resolve-Path -LiteralPath $ProjectDir).ProviderPath $gpuDataDir $config.domain $headers $capabilities}
    }
} catch {
    $message=$_.Exception.Message
    $phase=""
    if ($Operation -in "Upload","Status" -and $_.Exception -is [Net.WebException] -and
        (!$_.Exception.Response -or [int]$_.Exception.Response.StatusCode -in 502,503,504)) {
        $phase="offline"
    }
    if ($_.Exception.Response) {
        $code=[int]$_.Exception.Response.StatusCode
        $message=switch ($code) {
            {$_ -in 401,403} {"Salad or the renderer rejected authentication. Check both keys in GPU Config."}
            404 {"The worker endpoint was not found. Check the Salad access domain and worker image."}
            429 {"The worker is busy. Try again shortly."}
            503 {"The Salad worker is not ready. Check the container group."}
            default {"The Salad request failed (HTTP $code). Check the worker logs."}
        }
    }
    Report $message -1 "" $true $phase
    exit 1
}
) {return $null}
        if ($request.language -and $request.language -cne $cache.language) {return $null}
        $timeline=@($project.timelines | Where-Object {$_.id -ceq $project.activeTimelineId} | Select-Object -First 1)
        if ($timeline.Count -eq 0) {$timeline=@($project.timelines | Select-Object -First 1)}
        if ($timeline.Count -ne 1) {return $null}
        $clips=@($timeline[0].clips | Where-Object {$_.id -ceq $request.sourceClipId})
        if ($clips.Count -ne 1) {return $null}
        $clip=$clips[0]
        if ($clip.kind -notin @("audio","video") -or $clip.speedCurve) {return $null}
        $speed=if ($null -eq $clip.speed) {1.0} else {[double]$clip.speed}
        if ($null -eq $cache.duration -or $null -eq $cache.speed -or $null -eq $cache.sourceStart -or [double]$cache.duration -ne [double]$clip.duration -or [double]$cache.speed -ne $speed -or [double]$cache.sourceStart -ne [double]$clip.sourceStart -or $cache.audioStream -ne $clip.audioStream) {return $null}
        if ($speed -lt 0.01 -or $speed -gt 100 -or [double]$clip.duration -le 0 -or [double]$clip.duration -gt 14400) {return $null}
        $index=-1
        for ($i=0;$i -lt @($project.media).Count;$i++) {if ($project.media[$i].id -ceq $clip.mediaId) {if ($index -ge 0) {return $null}; $index=$i}}
        if ($index -lt 0) {return $null}
        $reference=@($refs | Where-Object {$_.index -eq $index})
        if ($reference.Count -ne 1 -or $reference[0].sha256 -cne $cache.sha256) {return $null}
        $transcript=$cache.transcript
        if ($transcript.version -ne 1 -or $transcript.cues -isnot [array] -or $transcript.cues.Count -lt 1 -or $transcript.cues.Count -gt 20000) {return $null}
        $limit=[Math]::Round([double]$clip.duration*1000)
        $prev=0
        foreach ($cue in $transcript.cues) {
            if ($cue.startMs -isnot [int] -and $cue.startMs -isnot [long]) {return $null}
            if ($cue.endMs -isnot [int] -and $cue.endMs -isnot [long]) {return $null}
            if ($cue.startMs -lt $prev -or $cue.endMs -le $cue.startMs -or $cue.endMs -gt $limit -or $cue.text -isnot [string] -or -not $cue.text.Trim() -or $cue.text.Length -gt 8192 -or $cue.words -isnot [array] -or $cue.words.Count -lt 1 -or $cue.words.Count -gt 10000) {return $null}
            $wordEnd=$cue.startMs
            foreach ($word in $cue.words) {
                if (($word.startMs -isnot [int] -and $word.startMs -isnot [long]) -or ($word.endMs -isnot [int] -and $word.endMs -isnot [long]) -or $word.startMs -lt $wordEnd -or $word.endMs -le $word.startMs -or $word.endMs -gt $cue.endMs -or $word.text -isnot [string] -or -not $word.text.Trim() -or $word.text.Length -gt 1024) {return $null}
                $wordEnd=$word.endMs
            }
            $prev=$cue.endMs
        }
        return $transcript
    } catch {return $null}
}

function Concat-Bundle([string]$dir,[string]$zip,[string]$snapshot="") {
    $manifest=Join-Path $dir "concat.json"
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { $manifest=Join-Path $dir "wolfcut.json" }
    if ($snapshot) {$manifest=$snapshot}
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { throw "No saved Concat project (concat.json)" }
    $manifestSize=(Get-Item -LiteralPath $manifest).Length
    if ($manifestSize -le 0 -or $manifestSize -gt 128MB) {
        throw "GPU project JSON is $(Format-ByteSize $manifestSize); permitted size is 1 byte to 128 MiB."
    }
    $project=Get-Content -LiteralPath $manifest -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($null -eq $project.media) { throw "Concat document has no media table" }
    $media=@($project.media)
    if ($media.Count -gt 20000) { throw "Too many media records" }
    $lookup=New-Object 'System.Collections.Generic.Dictionary[string,object]' ([StringComparer]::OrdinalIgnoreCase)
    $refs=New-Object 'System.Collections.Generic.List[object]'
    $total=[long]0
    for ($i=0;$i -lt $media.Count;$i++) {
        $raw=[string]$media[$i].path
        if (-not $raw) { continue }
        $candidate=if ([IO.Path]::IsPathRooted($raw)) {$raw} else {Join-Path $dir $raw}
        $source=(Resolve-Path -LiteralPath $candidate -ErrorAction Stop).ProviderPath
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing input media" }
        if (-not $lookup.ContainsKey($source)) {
            $ext=[IO.Path]::GetExtension($source).ToLowerInvariant()
            if ($ext -notmatch '^\.[a-z0-9]{1,12}$') {$ext=""}
            $id=(SHA-Bytes ([Text.Encoding]::UTF8.GetBytes($source))).Substring(0,32)
            $name="media/$id$ext"
            $info=Get-Item -LiteralPath $source
            $total+=[long]$info.Length
            if ($total -gt 4GB) {throw "Project media exceeds 4 GiB Salad limit"}
            $lookup.Add($source,[pscustomobject]@{
                member=$name;source=$source;size=[long]$info.Length;sha256=(SHA-File $source)
            })
        }
        $item=$lookup[$source]
        [void]$refs.Add(@{index=[int]$i;member=$item.member;size=$item.size;sha256=$item.sha256})
    }
    $packed=[long]0
    $lastPercent=-1
    $stream=[IO.File]::Open($zip,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write)
    try {
        $archive=[IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Create,$true)
        try {
            $controlData=[ordered]@{version=1;project_file=[IO.Path]::GetFileName($manifest);references=@($refs.ToArray());render_contract=[ordered]@{id="concat-cuda-hybrid-v1";version=2}}
            $names=Project-Names $project ([IO.Path]::GetFileName($dir.TrimEnd([char[]]'\/')))
            foreach ($key in @($names.Keys | Sort-Object)) {$controlData[$key]=$names[$key]}
            $control=$controlData | ConvertTo-Json -Depth 8 -Compress
            $entry=$archive.CreateEntry("bundle.json",[IO.Compression.CompressionLevel]::Optimal)
            $writer=[IO.StreamWriter]::new($entry.Open(),[Text.UTF8Encoding]::new($false))
            try {$writer.Write($control)} finally {$writer.Dispose()}
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$manifest,("project/"+[IO.Path]::GetFileName($manifest)),[IO.Compression.CompressionLevel]::Optimal) | Out-Null
            foreach($f in $lookup.Values) {
                [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$f.source,$f.member,[IO.Compression.CompressionLevel]::NoCompression) | Out-Null
                # Telemetry only: do not change any ZIP entries, compression, or ordering.
                if ($Operation -eq "OfflineBundle") {
                    $packed += [long]$f.size
                    $pct=if ($total -gt 0) {[int][Math]::Min(99,[Math]::Floor(99.0*$packed/$total))} else {99}
                    if ($pct -ne $lastPercent) {
                        Report "Packing media: $(Format-UploadProgress $packed $total)" $pct
                        $lastPercent=$pct
                    }
                }
            }
        } finally {$archive.Dispose()}
    } finally {$stream.Dispose()}
    Report "Packaged $($lookup.Count) media files." $(if ($Operation -eq "OfflineBundle") {99} else {0})
}
function Format-ByteSize([long]$bytes) {
    if ($bytes -lt 0) { $bytes = 0 }
    if ($bytes -ge 1GB) { return ("{0:0.00} GB" -f ($bytes / 1GB)) }
    if ($bytes -ge 1MB) { return ("{0:0.00} MB" -f ($bytes / 1MB)) }
    if ($bytes -ge 1KB) { return ("{0:0.00} KB" -f ($bytes / 1KB)) }
    return ("{0} B" -f $bytes)
}

function Format-UploadProgress([long]$transferred, [long]$total) {
    if ($total -le 0) { return "0 B / 0 B (0%)" }
    $pct = [int][Math]::Min(100, [Math]::Max(0, [Math]::Floor(([double]$transferred / [double]$total) * 100)))
    $tStr = Format-ByteSize $transferred
    $totStr = Format-ByteSize $total
    return "$tStr / $totStr ($pct%)"
}

function Submit-Zip([string]$zip,[string]$job,[string]$domain,$headers) {
    $size=(Get-Item -LiteralPath $zip).Length
    # Surface the real package size even before worker negotiation or hashing.
    $friendlyZip=Archive-FriendlyName $zip
    Report "GPU upload package: $friendlyZip · $(Format-UploadProgress 0 $size)" 0 "" $false "" "" 0 $size
    $sha=SHA-File $zip
    $root="$domain/api/uploads/$job"
    $existing=$null
    try {$existing=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/jobs/$job" -Headers $headers -TimeoutSec 30}
    catch {
        $response=$_.Exception.Response
        if (-not $response -or [int]$response.StatusCode -ne 404) {throw}
    }
    if ($existing) {
        if ($existing.sha256 -ne $sha -or [long]$existing.size -ne $size) {
            throw "Existing worker job does not match the saved snapshot."
        }
        $formatted = Format-UploadProgress $size $size
        Report "Resuming job $job ($($existing.state)). $formatted" 100 "" $false "" "" $size $size
        return
    }
    $manifest=@{size=[long]$size;sha256=$sha;render_mode="cuda-hybrid-v1";bundle_filename=$friendlyZip} | ConvertTo-Json -Compress
    $session=Invoke-RestMethod -MaximumRedirection 0 -Method Post -Uri $root -Headers $headers -ContentType "application/json" -Body $manifest -TimeoutSec 30
    if ($session.render_mode -ne "cuda-hybrid-v1") {throw "This worker does not support the matching CUDA hybrid render mode"}
    $chunkSize=[long]$session.chunk_size
    $count=[int]$session.total_chunks
    if ($chunkSize -lt 1 -or $chunkSize -gt 8388608 -or $count -ne [int][Math]::Ceiling($size/$chunkSize)) {
        throw "Invalid Salad chunk layout"
    }
    $seen=@($session.uploaded)
    $uploadedMap = New-Object 'System.Collections.Generic.HashSet[int]'
    [long]$transferredBytes = 0
    foreach ($idx in $seen) {
        if ($idx -ge 0 -and $idx -lt $count -and $uploadedMap.Add([int]$idx)) {
            $chunkLen = [long][Math]::Min($chunkSize, ($size - [long]$idx * $chunkSize))
            if ($chunkLen -gt 0) { $transferredBytes += $chunkLen }
        }
    }
    $input=[IO.File]::OpenRead($zip)
    try {
        for($i=0;$i -lt $count;$i++) {
            $chunkLen = [long][Math]::Min($chunkSize, ($size - [long]$i * $chunkSize))
            if ($seen -contains $i) {
                if ($uploadedMap.Add([int]$i)) {
                    $transferredBytes += $chunkLen
                }
                $pct = if ($size -gt 0) { [int][Math]::Min(100, [Math]::Max(0, [Math]::Floor(([double]$transferredBytes / [double]$size) * 100))) } else { 100 }
                $formatted = Format-UploadProgress $transferredBytes $size
                Report "Verified upload chunk $($i+1) of $count ($formatted)." $pct "" $false "" "" $transferredBytes $size
                continue
            }
            $length=[int]$chunkLen
            $bytes=New-Object byte[] $length
            [void]$input.Seek(([long]$i*$chunkSize),[IO.SeekOrigin]::Begin)
            $offset=0
            while($offset -lt $length) {
                $n=$input.Read($bytes,$offset,$length-$offset)
                if ($n -le 0) {throw "Unexpected ZIP EOF"}
                $offset+=$n
            }
            $h=@{
                "Salad-Api-Key"=$headers["Salad-Api-Key"];
                "Authorization"=$headers["Authorization"];
                "X-Content-SHA256"=(SHA-Bytes $bytes)
            }
            $ok=$false
            for($attempt=1;$attempt -le 3;$attempt++) {
                try {
                    Invoke-RestMethod -MaximumRedirection 0 -Method Put -Uri "$root/chunks/$i" -Headers $h -ContentType "application/octet-stream" -Body $bytes -TimeoutSec 95 | Out-Null
                    $ok=$true
                    break
                } catch {
                    try {
                        $check=Invoke-RestMethod -MaximumRedirection 0 -Uri $root -Headers $headers -TimeoutSec 30
                        if (@($check.uploaded) -contains $i) {$ok=$true;break}
                    } catch {}
                    if ($attempt -eq 3) {throw}
                    Start-Sleep -Seconds (2*$attempt)
                }
            }
            if (-not $ok) {throw "Upload failed at chunk $i"}
            if ($uploadedMap.Add([int]$i)) {
                $transferredBytes += $chunkLen
            }
            $pct = if ($size -gt 0) { [int][Math]::Min(100, [Math]::Max(0, [Math]::Floor(([double]$transferredBytes / [double]$size) * 100))) } else { 100 }
            $formatted = Format-UploadProgress $transferredBytes $size
            Report "Uploaded chunk $($i+1) of $count ($formatted)." $pct "" $false "" "" $transferredBytes $size
        }
    } finally {$input.Dispose()}
    $done=Invoke-RestMethod -MaximumRedirection 0 -Method Post -Uri "$root/complete" -Headers $headers -TimeoutSec 95
    $formatted = Format-UploadProgress $size $size
    Report "Salad verified the upload ($($done.state)). $formatted" 100 "" $false "" "" $size $size
}
function Report([string]$message,[int]$progress=-1,[string]$location="",[bool]$failed=$false,[string]$phase="",[string]$metrics="",[long]$transferred_bytes=-1,[long]$total_bytes=-1) {
    if ($headers) {
        foreach ($secret in @($headers["Salad-Api-Key"],$headers.Authorization.Substring(7))) {
            if ($secret) {$message=$message.Replace($secret,"[redacted]")}
        }
    }
    $obj=[ordered]@{message=$message;progress=$progress;location=$location;failed=$failed;phase=$phase;metrics=$metrics}
    if ($transferred_bytes -ge 0) { $obj["transferred_bytes"] = $transferred_bytes }
    if ($total_bytes -ge 0) { $obj["total_bytes"] = $total_bytes }
    [Console]::WriteLine(($obj | ConvertTo-Json -Compress))
}

function Format-RenderMetrics($status) {
    # Older workers omit the fields; they must remain compatible.
    if ($null -eq $status.render_time_seconds -or $null -eq $status.average_fps -or
        $null -eq $status.speed_multiplier) {return ""}
    try {
        $seconds=[double]$status.render_time_seconds
        $fps=[double]$status.average_fps
        $speed=[double]$status.speed_multiplier
        if ($seconds -le 0 -or $fps -le 0 -or $speed -le 0 -or
            [double]::IsNaN($seconds) -or [double]::IsInfinity($seconds) -or
            [double]::IsNaN($fps) -or [double]::IsInfinity($fps) -or
            [double]::IsNaN($speed) -or [double]::IsInfinity($speed)) {return ""}
        return ("Render Time: {0:0.00} s | Average FPS: {1:0.00} | Speed: {2:0.00}x" -f $seconds,$fps,$speed)
    } catch {return ""}
}

function Read-Connection([string]$configFile) {
    if (Test-Path -LiteralPath $configFile) {
        return Get-Content -LiteralPath $configFile -Raw -Encoding UTF8 | ConvertFrom-Json
    }
}

function Resolve-Connection($saved,$draft) {
    if ($null -eq $draft) {
        if (!$saved) {throw "Set up Salad in Settings > GPU Config before sending a project."}
        $saved.domain=Gateway $saved.domain
        return $saved
    }
    $domain=Gateway ([string]$draft.domain)
    if ($saved -and $saved.domain -ne $domain -and (!$draft.salad -or !$draft.renderer)) {
        throw "Enter both credentials when changing the Salad access domain."
    }
    if ($draft.renderer -and ([string]$draft.renderer).Trim().Length -lt 32) {
        throw "Renderer API Token must contain at least 32 characters."
    }
    $salad=if ($draft.salad) {
        ConvertFrom-SecureString (ConvertTo-SecureString ([string]$draft.salad).Trim() -AsPlainText -Force)
    } elseif ($saved) {$saved.salad}
    $renderer=if ($draft.renderer) {
        ConvertFrom-SecureString (ConvertTo-SecureString ([string]$draft.renderer).Trim() -AsPlainText -Force)
    } elseif ($saved) {$saved.renderer}
    if (!$salad -or !$renderer) {throw "Enter the Salad API Key and Renderer API Token."}
    [pscustomobject]@{domain=$domain;salad=$salad;renderer=$renderer}
}

function Save-Connection($config,[string]$path) {
    # Windows PowerShell encrypts these two values with user-scoped DPAPI.
    $temporary=$path+"."+[Guid]::NewGuid().ToString("N")+".tmp"
    try {
        [IO.File]::WriteAllText($temporary,($config | ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
        if ([IO.File]::Exists($path)) {[IO.File]::Replace($temporary,$path,$null)}
        else {[IO.File]::Move($temporary,$path)}
    } finally {
        Remove-Item -LiteralPath $temporary -ErrorAction SilentlyContinue
    }
}

function New-ConnectionHeaders($config) {
    $saladPtr=[IntPtr]::Zero
    $rendererPtr=[IntPtr]::Zero
    try {
        $saladPtr=[Runtime.InteropServices.Marshal]::SecureStringToBSTR((ConvertTo-SecureString ([string]$config.salad)))
        $rendererPtr=[Runtime.InteropServices.Marshal]::SecureStringToBSTR((ConvertTo-SecureString ([string]$config.renderer)))
        $saladKey=[Runtime.InteropServices.Marshal]::PtrToStringBSTR($saladPtr)
        $rendererKey=[Runtime.InteropServices.Marshal]::PtrToStringBSTR($rendererPtr)
        if (!$saladKey -or $rendererKey.Length -lt 32) {throw "Invalid saved credentials."}
        @{"Salad-Api-Key"=$saladKey;"Authorization"="Bearer $rendererKey"}
    } catch {
        throw "Saved credentials could not be unlocked. Re-enter both keys in GPU Config."
    } finally {
        if ($saladPtr -ne [IntPtr]::Zero) {[Runtime.InteropServices.Marshal]::ZeroFreeBSTR($saladPtr)}
        if ($rendererPtr -ne [IntPtr]::Zero) {[Runtime.InteropServices.Marshal]::ZeroFreeBSTR($rendererPtr)}
    }
}

function Test-Worker([string]$domain,$headers) {
    $health=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/health/ready" -Headers $headers -TimeoutSec 30
    if (!$health.ok -or $health.cuda_stage1 -ne $true) {
        throw "The worker is not ready for Concat CUDA Stage 1."
    }
    # Readiness can be public. This route also verifies the renderer token.
    $diagnostics=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/diagnostics/gpu" -Headers $headers -TimeoutSec 30
    if ($diagnostics.cuda_stage1 -ne $true -or !$diagnostics.ffmpeg_available -or !$diagnostics.ffprobe_available) {
        throw "The worker lacks the required Concat CUDA tools."
    }
    try {
        $capabilities=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/capabilities" -Headers $headers -TimeoutSec 30
    } catch {
        if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404) {
            throw "The Salad worker uses an older image. Start the matching Concat GPU candidate."
        }
        throw
    }
    if ($capabilities.api_version -ne 1 -or @($capabilities.bundle_versions) -notcontains 1 -or
        @($capabilities.render_modes) -notcontains "cuda-hybrid-v1" -or
        $capabilities.validation_version -ne 1) {
        throw "The Salad worker image does not match this Concat GPU build."
    }
    # The EXE and Salad image negotiate directly; VPS_1 never decides render features.
    if ($null -eq $capabilities.render_contract -or
        $capabilities.render_contract -is [Array] -or
        $capabilities.render_contract.id -isnot [string] -or
        $capabilities.render_contract.id -cne "concat-cuda-hybrid-v1" -or
        ($capabilities.render_contract.version -isnot [int] -and
         $capabilities.render_contract.version -isnot [long]) -or
        $capabilities.render_contract.version -ne 2) {
        throw "Concat EXE / Salad image render contract mismatch. Use a matching GPU image."
    }
    return $capabilities
}


function Validate-WorkerProject([string]$manifest,[string]$domain,$headers,$capabilities) {
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
        throw "GPU project manifest missing; save the project again."
    }
    [long]$size=(Get-Item -LiteralPath $manifest).Length
    [long]$maxBytes=128MB
    if ($null -ne $capabilities.max_project_manifest_bytes) {
        [long]$serverLimit=$capabilities.max_project_manifest_bytes
        if ($serverLimit -le 0) {throw "Salad worker advertises an invalid project manifest limit."}
        $maxBytes=[Math]::Min($maxBytes,$serverLimit)
    }
    Report "Validating GPU project JSON ($(Format-ByteSize $size); maximum $(Format-ByteSize $maxBytes))." 0
    if ($size -le 0) {throw "GPU project JSON is empty. Save the project again."}
    if ($size -gt $maxBytes) {
        throw "GPU project JSON is $(Format-ByteSize $size), above worker limit $(Format-ByteSize $maxBytes). Reduce the project or update the Salad worker image."
    }
    $payload=[IO.File]::ReadAllBytes($manifest)
    try {
        $result=Invoke-RestMethod -MaximumRedirection 0 -Method Post -Uri "$domain/api/validate" -Headers $headers -ContentType "application/json" -Body $payload -TimeoutSec 150
    } catch {
        $response=$_.Exception.Response
        if ($response) {
            switch ([int]$response.StatusCode) {
                400 {throw "Salad worker rejected invalid project JSON ($(Format-ByteSize $size)). Check the saved project file."}
                413 {throw "Salad worker rejected the $(Format-ByteSize $size) project JSON as too large. The running worker image may be outdated."}
                415 {throw "Salad worker expects application/json for project validation."}
            }
        }
        throw
    }
    if ($result.ok -ne $true) {
        $reason=@($result.errors) -join "; "
        if (!$reason) {$reason="Unknown unsupported project feature"}
        throw "GPU project compatibility failed ($(Format-ByteSize $size)): $reason"
    }
    Report "GPU compatibility verified ($(Format-ByteSize $size)) before media upload." 0
}

function Get-Output([string]$domain,[string]$job,$status,$headers,[string]$outputs) {
    if ($job -cnotmatch '^concat-cuda-[a-f0-9]{16}$' -or $status.output_sha256 -cnotmatch '^[a-f0-9]{64}$' -or
        [long]$status.output_size -le 0) {throw "The worker did not provide valid MP4 integrity metadata."}
    New-Item -ItemType Directory -Force -Path $outputs | Out-Null
    $base=[string]$status.output_basename
    if (-not $base) {
        if ($status.output_filename) {$base=[IO.Path]::GetFileNameWithoutExtension([string]$status.output_filename)}
        elseif ($DisplayName) {$base=$DisplayName} else {$base=$job}
    }
    $base=Friendly-Base $base
    $output=$null
    for ($number=1;$number -le 10000;$number++) {
        $candidate=Join-Path $outputs (Friendly-File (Friendly-Numbered $base $number) '.mp4')
        if (-not (Test-Path -LiteralPath $candidate)) {$output=$candidate;break}
        if ((Test-Path -LiteralPath $candidate -PathType Leaf) -and (SHA-File $candidate) -eq $status.output_sha256) {return $candidate}
    }
    if (-not $output) {throw "No unused friendly output filename is available."}
    $partial=$output+"."+[Guid]::NewGuid().ToString("N")+".part"
    try {
        Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -Uri "$domain/api/jobs/$job/output" -Headers $headers -TimeoutSec 900 -OutFile $partial
        if ((Get-Item -LiteralPath $partial).Length -ne [long]$status.output_size -or
            (SHA-File $partial) -ne $status.output_sha256) {throw "Downloaded MP4 failed checksum verification."}
        [IO.File]::Move($partial,$output)
        return $output
    } finally {
        Remove-Item -LiteralPath $partial -ErrorAction SilentlyContinue
    }
}

function Get-Captions([string]$domain,[string]$job,$status,$headers,[string]$outputs) {
    if ($job -cnotmatch '^concat-cuda-[a-f0-9]{16}$') {throw "Invalid caption job identity."}
    $directory=Join-Path $outputs $job
    New-Item -ItemType Directory -Force -Path $directory | Out-Null
    foreach ($extension in @("json","srt","vtt")) {
        $record=$status.caption_artifacts.$extension
        if (!$record -or [long]$record.size -le 0 -or [long]$record.size -gt 16777216 -or
            $record.sha256 -cnotmatch '^[a-f0-9]{64}$') {throw "Invalid caption integrity metadata."}
        $target=Join-Path $directory ("captions."+$extension)
        if (Test-Path -LiteralPath $target) {
            if ((SHA-File $target) -eq $record.sha256) {continue}
            throw "Existing captions differ; move the edited caption file before downloading again."
        }
        $partial=$target+"."+[Guid]::NewGuid().ToString("N")+".part"
        try {
            Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -Uri "$domain/api/jobs/$job/captions/$extension" -Headers $headers -TimeoutSec 120 -OutFile $partial
            if ((Get-Item -LiteralPath $partial).Length -ne [long]$record.size -or (SHA-File $partial) -ne $record.sha256) {
                throw "Caption artifact checksum verification failed."
            }
            [IO.File]::Move($partial,$target)
        } finally {Remove-Item -LiteralPath $partial -ErrorAction SilentlyContinue}
    }
    return (Join-Path $directory "captions.json")
}

function Send-Project([string]$root,[string]$gpuDataDir,[string]$domain,$headers,$capabilities) {
    $projectManifest=Join-Path $root "concat.json"
    if (!(Test-Path -LiteralPath $projectManifest -PathType Leaf)) {$projectManifest=Join-Path $root "wolfcut.json"}
    if (!(Test-Path -LiteralPath $projectManifest -PathType Leaf)) {throw "Save a Concat project before sending it."}
    Validate-WorkerProject $projectManifest $domain $headers $capabilities
    $jobs=Join-Path $gpuDataDir "Jobs"
    New-Item -ItemType Directory -Force -Path $jobs | Out-Null
    $stateFile=Join-Path $gpuDataDir ("upload-"+(SHA-Bytes ([Text.Encoding]::UTF8.GetBytes($root))).Substring(0,24)+".json")
    $fp=SHA-File $projectManifest
    $state=$null
    if (Test-Path -LiteralPath $stateFile) {
        $state=Get-Content -LiteralPath $stateFile -Raw -Encoding UTF8 | ConvertFrom-Json
    }
    if ($state -and $state.fingerprint -eq $fp -and $state.domain -eq $domain -and $state.mode -eq "cuda-hybrid-v1" -and
        $state.job -cmatch '^concat-cuda-[a-f0-9]{16}$' -and
        $state.zip -eq (Join-Path $jobs ($state.job+".zip")) -and (Test-Path -LiteralPath $state.zip -PathType Leaf)) {
        $job=[string]$state.job
        $zip=[string]$state.zip
        Report "Resuming saved project upload $job." 0
    } else {
        $job="concat-cuda-"+[Guid]::NewGuid().ToString("N").Substring(0,16)
        $zip=Join-Path $jobs ($job+".zip")
        Report "Preparing project media for upload." 0
        try {Concat-Bundle $root $zip}
        catch {Remove-Item -LiteralPath $zip -ErrorAction SilentlyContinue;throw}
        @{job=$job;zip=$zip;domain=$domain;fingerprint=$fp;mode="cuda-hybrid-v1"} |
            ConvertTo-Json | Set-Content -LiteralPath $stateFile -Encoding UTF8
    }
    Submit-Zip $zip $job $domain $headers
    $deadline=[DateTime]::UtcNow.AddHours(2)
    $lastState=""
    :poll while ([DateTime]::UtcNow -lt $deadline) {
        $status=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/jobs/$job" -Headers $headers -TimeoutSec 30
        if ($status.state -ne $lastState) {
            Report "Job $job · $($status.state)" 100
            $lastState=$status.state
        }
        switch ($status.state) {
            "captions_ready" {
                $output=Get-Captions $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")
                Report "Captions downloaded and verified. Import this JSON in Text > Captions to edit." 100 $output $false "completed"
                return
            }
            "waiting_for_gpu" {throw ("Waiting for GPU speech recognition: "+[string]$status.error)}
            "cancelled" {throw "GPU caption task cancelled. The source bundle is retained."}
            "delivered" {
                Report "Render delivered and verified." 100 "VPS Cloud Render · $job.mp4"
                break
            }
            {$_ -in "rendered","delivery_failed"} {
                Report "Downloading and verifying the MP4." 100
                try {$output=Get-Output $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")}
                catch {
                    # The worker can move from rendered to delivering before this GET.
                    if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404 -and $_.Exception.Response.ResponseUri.AbsolutePath.EndsWith("/output")) {
                        Start-Sleep -Seconds 2
                        continue poll
                    }
                    throw
                }
                if ($status.state -eq "delivery_failed") {
                    Report ("MP4 downloaded and verified. VPS delivery failed: "+[string]$status.error) 100 $output $true
                } else {Report "Render complete. MP4 downloaded and verified." 100 $output}
                break
            }
            "failed" {
                Remove-Item -LiteralPath $stateFile -ErrorAction SilentlyContinue
                throw ("GPU render failed: "+[string]$status.error)
            }
        }
        if ($status.state -eq "delivered" -or $output) {
            Remove-Item -LiteralPath $zip,$stateFile -ErrorAction SilentlyContinue
            return
        }
        Start-Sleep -Seconds 6
    }
    throw "GPU job timed out. Send the same saved project to resume status checking."
}

function Queue-Status([string]$job,[string]$domain,$headers,[string]$gpuDataDir) {
    $status=Invoke-RestMethod -MaximumRedirection 0 -Uri "$domain/api/jobs/$job" -Headers $headers -TimeoutSec 20
    $metrics=Format-RenderMetrics $status
    switch ($status.state) {
        "queued" {Report "Uploaded. Waiting in the worker queue." 100 "" $false "queued" $metrics}
        "running" {
            $detail=if ($status.caption_state) {"GPU captions: "+[string]$status.caption_state} else {"GPU rendering."}
            Report $detail 100 "" $false "rendering" $metrics
        }
        "captions_ready" {
            $output=Get-Captions $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")
            Report "Editable captions verified. Use Text > Captions > Import GPU JSON to review." 100 $output $false "completed" $metrics
        }
        "waiting_for_gpu" {Report ("GPU ASR unavailable: "+[string]$status.error) 100 "" $true "render_failed" $metrics}
        "cancelled" {Report "Worker job cancelled; source retained." 100 "" $true "render_failed" $metrics}
        "delivering" {Report "Delivering the rendered MP4." 100 "" $false "rendering" $metrics}
        "delivered" {Report "Render delivered and verified." 100 "VPS Cloud Render - $job.mp4" $false "completed" $metrics}
        {$_ -in "rendered","delivery_failed"} {
            if ($status.caption_artifacts) {
                $captions=Get-Captions $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")
            }
            Report "Downloading and verifying the MP4." 100
            try {$output=Get-Output $domain $job $status $headers (Join-Path $gpuDataDir "Outputs")}
            catch {
                if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404) {
                    Report "Waiting for the worker to finish delivery." 100 "" $false "rendering" $metrics
                    return
                }
                throw
            }
            if ($status.state -eq "delivery_failed") {
                Report ("MP4 downloaded. Worker delivery failed: "+[string]$status.error) 100 $output $false "completed" $metrics
            } else {Report "MP4 downloaded and verified." 100 $output $false "completed" $metrics}
        }
        "failed" {Report ("GPU render failed: "+[string]$status.error) 100 "" $true "render_failed" $metrics}
        default {throw "The worker returned an unknown render state."}
    }
}

function Invoke-QueueControl([string]$operation,[string]$job,[string]$domain,$headers,[string]$gpuDataDir) {
    if ($operation -notin "Status","Retry","Cancel") {throw "Unsupported queue control operation."}
    if ($operation -in "Retry","Cancel") {
        $endpoint=if ($operation -eq "Retry") {"retry"} else {"cancel"}
        Invoke-RestMethod -Method Post -MaximumRedirection 0 -Uri "$domain/api/jobs/$job/$endpoint" -Headers $headers -TimeoutSec 20 | Out-Null
    }
    if ($operation -eq "Cancel") {
        Report "Worker cancellation requested." -1 "" $false "cancelled"
        return
    }
    Queue-Status $job $domain $headers $gpuDataDir
}

if ($DefineOnly) {return}
if ($BundleOnly) {
    if (!$BundlePath) {throw "Offline bundle test requires -BundlePath"}
    Concat-Bundle (Resolve-Path -LiteralPath $ProjectDir).ProviderPath $BundlePath
    return
}

# Strictly local-only path. This runs before credential resolution, queue state,
# and every worker request. Snapshot naming matches Queue::add (concat.json).
if ($Operation -eq "OfflineBundle") {
    $stage=$null
    $snapshotRoot=$null
    try {
        if (!$ProjectDir -or !$BundlePath) {throw "Select a saved project and a ZIP destination."}
        $root=(Resolve-Path -LiteralPath $ProjectDir).ProviderPath
        $sourceManifest=Join-Path $root "concat.json"
        if (!(Test-Path -LiteralPath $sourceManifest -PathType Leaf)) {
            $sourceManifest=Join-Path $root "wolfcut.json"
        }
        if (!(Test-Path -LiteralPath $sourceManifest -PathType Leaf)) {
            throw "Save a Concat project before preparing its ZIP."
        }
        $target=[IO.Path]::GetFullPath($BundlePath)
        if ([IO.Path]::GetExtension($target) -ine ".zip") {throw "Choose a .zip destination."}
        $parent=[IO.Path]::GetDirectoryName($target)
        if (!(Test-Path -LiteralPath $parent -PathType Container)) {
            throw "ZIP destination folder does not exist."
        }
        if ([IO.File]::Exists($target) -or [IO.Directory]::Exists($target)) {
            throw "ZIP destination already exists. Choose a new filename."
        }
        $snapshotRoot=Join-Path ([IO.Path]::GetTempPath()) ("concat-offline-"+[Guid]::NewGuid().ToString("N"))
        [IO.Directory]::CreateDirectory($snapshotRoot) | Out-Null
        $snapshotManifest=Join-Path $snapshotRoot "concat.json"
        [IO.File]::Copy($sourceManifest,$snapshotManifest)
        $stage=Join-Path $parent ([IO.Path]::GetFileName($target)+"."+
            [Guid]::NewGuid().ToString("N")+".part")
        Report "Preparing local GPU ZIP (offline)..." 0
        Concat-Bundle $root $stage $snapshotManifest
        # Move on the same volume, atomically publishing only a complete ZIP.
        [IO.File]::Move($stage,$target)
        $bytes=(Get-Item -LiteralPath $target).Length
        Report "Offline ZIP ready: $target ($(Format-ByteSize $bytes))" 100 $target $false "offline_ready"
    } catch {
        Report $_.Exception.Message -1 "" $true "offline_failed"
        exit 1
    } finally {
        if ($stage) {Remove-Item -LiteralPath $stage -ErrorAction SilentlyContinue}
        if ($snapshotRoot) {Remove-Item -LiteralPath $snapshotRoot -Recurse -Force -ErrorAction SilentlyContinue}
    }
    return
}

$headers=$null
try {
    if (!$env:LOCALAPPDATA) {throw "Windows did not provide a local application data directory."}
    $gpuDataDir=Join-Path $env:LOCALAPPDATA "Concat\GPU"
    if ($Operation -in "Prepare","Upload","Status","Retry","Cancel") {
        if ($Job -cnotmatch '^concat-cuda-[a-f0-9]{16}$' -or
            $SnapshotID -cnotmatch '^concat-cuda-[a-f0-9]{16}$') {throw "Invalid queue job identifier."}
        $queueDir=Join-Path $gpuDataDir "Queue"
        $zip=Join-Path $queueDir ($SnapshotID+".zip")
        if ($Operation -eq "Prepare") {
            if (!(Test-Path -LiteralPath $zip)) {
                $stage=$zip+"."+[Guid]::NewGuid().ToString("N")+".part"
                $manifest=Join-Path (Join-Path $queueDir $SnapshotID) "concat.json"
                try {
                    Concat-Bundle (Resolve-Path -LiteralPath $ProjectDir).ProviderPath $stage $manifest
                    [IO.File]::Move($stage,$zip)
                } finally {Remove-Item -LiteralPath $stage -ErrorAction SilentlyContinue}
            }
            Report "Project snapshot ready." 0 "" $false "prepared"
            return
        }
    }
    $configFile=Join-Path $gpuDataDir "connection.json"
    $saved=Read-Connection $configFile
    $draft=$null
    if ($Operation -in "Save","Test") {
        $draft=[Console]::In.ReadToEnd() | ConvertFrom-Json
        if (!$draft) {throw "GPU settings were not provided."}
    }
    $config=Resolve-Connection $saved $draft
    $headers=New-ConnectionHeaders $config
    if ($Operation -in "Upload","Status","Retry","Cancel") {
        if ($config.domain -ne $JobDomain) {throw "Restore the saved worker address for this job before resuming."}
        if ($Operation -eq "Cancel") {
            Invoke-QueueControl $Operation $Job $config.domain $headers $gpuDataDir
            return
        }
        if ($Operation -eq "Upload") {
            try {
                # A helper can outlive the editor. Its lease prevents the
                # restarted editor from opening a second upload session.
                $lease=[IO.File]::Open((Join-Path $queueDir "upload.lock"),
                    [IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
            } catch [IO.IOException] {
                Report "The previous upload is still active. Click Start Queue again after it stops." -1 "" $true "offline"
                return
            }
            try {
                Report "Checking the worker before uploading." 0
                $capabilities=Test-Worker $config.domain $headers
                Validate-WorkerProject (Join-Path (Join-Path $queueDir $SnapshotID) "concat.json") $config.domain $headers $capabilities
                Report "Uploading the saved snapshot." 0 "" $false "attempted"
                Submit-Zip $zip $Job $config.domain $headers
                $zipSize = (Get-Item -LiteralPath $zip).Length
                $formatted = Format-UploadProgress $zipSize $zipSize
                Report "Upload verified. Waiting for GPU rendering ($formatted)." 100 "" $false "uploaded" "" $zipSize $zipSize
            } finally {$lease.Dispose()}
        } else {
            Invoke-QueueControl $Operation $Job $config.domain $headers $gpuDataDir
        }
        return
    }
    if ($Operation -eq "Save") {
        New-Item -ItemType Directory -Force -Path $gpuDataDir | Out-Null
        Save-Connection $config $configFile
        Report "GPU settings saved for this Windows user." -1 $config.domain
    } else {
        Report "Checking Salad gateway and renderer authentication."
        $capabilities=Test-Worker $config.domain $headers
        if ($Operation -eq "Test") {Report "Connected. The authenticated CUDA worker is ready."}
        else {Send-Project (Resolve-Path -LiteralPath $ProjectDir).ProviderPath $gpuDataDir $config.domain $headers $capabilities}
    }
} catch {
    $message=$_.Exception.Message
    $phase=""
    if ($Operation -in "Upload","Status" -and $_.Exception -is [Net.WebException] -and
        (!$_.Exception.Response -or [int]$_.Exception.Response.StatusCode -in 502,503,504)) {
        $phase="offline"
    }
    if ($_.Exception.Response) {
        $code=[int]$_.Exception.Response.StatusCode
        $message=switch ($code) {
            {$_ -in 401,403} {"Salad or the renderer rejected authentication. Check both keys in GPU Config."}
            404 {"The worker endpoint was not found. Check the Salad access domain and worker image."}
            429 {"The worker is busy. Try again shortly."}
            503 {"The Salad worker is not ready. Check the container group."}
            default {"The Salad request failed (HTTP $code). Check the worker logs."}
        }
    }
    Report $message -1 "" $true $phase
    exit 1
}
