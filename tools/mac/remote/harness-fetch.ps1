# SPDX-License-Identifier: GPL-3.0-or-later
# pc harness: fetch, read-only, what a harness job wrote in C:\kairo\logs, as Base64 in @@KV lines
# (research 16 README sections 7.5 and 8.7), so no scp path is involved. Three modes:
#  - File: one file in the logs folder, harness-<name>.json (pc harness displays: it names the
#    owner's monitors and GPU, so the Mac keeps it in .dogfood/ only).
#  - Files: a run folder's reports, from a fixed list, with the job's result (exit code, reason,
#    seconds): a capture's harness-<stamp> folder holds harness.json, verify.json and verify.txt;
#    a corpus run's corpus-<stamp> folder holds harness.json, and corpus-report.json in its
#    corpus folder. A corpus's clips never leave the PC (README section 7.5). A probe run's
#    probe-<stamp> folder holds harness.json, probe.json, caps.json and probe.trace, which is sent
#    as a clip is. A sweep's sweep-<stamp> folder holds harness.json and its captures' traces,
#    01.trace on, which are sent that way too: '*.trace' names them all. A comparison's
#    compare-<stamp> folder holds harness.json; its recordings of frame times stay on the PC
#    (harness-compare.ps1). An engine run's engine-<stamp> folder holds harness.json; its clips, with
#    the owner's microphone in them, stay on the PC until the harness deletes them there.
#  - Clip: a capture's capture.mp4 in 48 KiB blocks, with its size and SHA-256.
# A copy older than the job's start (from C:\kairo\logs\<Id>.result.json) is refused, so a failed
# job never passes off an earlier run's file. Nothing in the logs folder is created, renamed or
# deleted. Refuses while the PC is busy unless --force.
# A fourth mode, Logs: a run's reports and what its programs wrote, for a run that didn't pass and
# for pc logs. The names are a fixed list too, and each file is checked as a report is; one over
# 1 MiB loses its middle, but a trace is always sent whole.

Assert-PcIdle 'harness fetch'

$id = [string]$Pc['Id']
if ($id -cnotmatch $JobIdRegex) { Fail 'the id must match ^[A-Za-z0-9_-]{1,64}$' 2 }
$result = Read-JsonFile (Join-Path $Kairo.Logs ($id + '.result.json'))
# Logs are fetched without a result too: they are all a run leaves when the PC goes down. None can
# be an earlier run's, since the harness makes its folder new and refuses one that exists.
$needsResult = -not $Pc['Logs']
if ($needsResult -and $null -eq $result) { Fail ('the job ' + $id + ' has no result') }
$started = [DateTime]::MinValue
$startedText = [string](Get-Field $result 'started_utc')
$styles = [Globalization.DateTimeStyles]::AdjustToUniversal -bor [Globalization.DateTimeStyles]::AssumeUniversal
if (-not [DateTime]::TryParse($startedText, [Globalization.CultureInfo]::InvariantCulture, $styles, [ref]$started) -and $needsResult) {
    Fail ('the job ' + $id + ' has no start time')
}

function Assert-Fresh([string]$Path, [string]$Name) {
    # The file exists and the job wrote it, not an earlier run.
    if (-not [IO.File]::Exists($Path)) { return $false }
    if ([IO.FileInfo]::new($Path).LastWriteTimeUtc -lt $started) {
        Fail ($Name + ' is older than the job ' + $id + ', which did not write it')
    }
    return $true
}

if ($Pc.ContainsKey('File')) {
    $name = [string]$Pc['File']
    if ($name -cnotmatch '^harness-[a-z0-9-]{1,40}\.json\z') { Fail 'the file must match ^harness-[a-z0-9-]{1,40}\.json$' 2 }
    $path = Join-Path $Kairo.Logs $name
    if (-not (Assert-Fresh $path $name)) { Fail ('the job wrote no ' + $name) }
    try {
        $text = Read-SharedText $path 1048576
    } catch {
        Fail ($name + ' not read: ' + $_.Exception.Message)
    }
    $bytes = $Utf8NoBom.GetBytes($text)
    Send-KV 'out' ([Convert]::ToBase64String($bytes))
    Say ('fetched ' + $name + ' (' + $bytes.Length + ' bytes)')
    Exit-Pc 0
}

# A run folder: the job's own id names it.
if ($id -cnotmatch '^(harness|corpus|probe|sweep|compare|engine)-[0-9]{8}-[0-9]{6}\z') { Fail 'a run folder''s id must match ^(harness|corpus|probe|sweep|compare|engine)-<yyyyMMdd>-<HHmmss>$' 2 }
$corpusRun = $id -cmatch '^corpus-'
$probeRun = $id -cmatch '^probe-'
$sweepRun = $id -cmatch '^sweep-'
$compareRun = $id -cmatch '^compare-'
$engineRun = $id -cmatch '^engine-'
$folder = Join-Path $Kairo.Logs $id
Send-KV 'result_exit' ([string](Get-Field $result 'exit_code'))
Send-KV 'result_reason' ([string](Get-Field $result 'reason'))
$ended = [DateTime]::MinValue
if ([DateTime]::TryParse([string](Get-Field $result 'ended_utc'), [Globalization.CultureInfo]::InvariantCulture, $styles, [ref]$ended)) {
    Send-KV 'result_seconds' ([string][Math]::Round(($ended - $started).TotalSeconds, 1))
}

function Send-Whole([string]$Path, [string]$Name, [string]$Key, [long]$Limit) {
    # The whole file in 48 KiB blocks, as Base64 under $Key, then its SHA-256 and its size.
    $stream = Open-ReadFile $Path
    try {
        if ($stream.Length -gt $Limit) { throw ('larger than ' + $Limit + ' bytes') }
        $sha = [Security.Cryptography.SHA256]::Create()
        $buffer = [byte[]]::new(49152)
        $total = 0
        while ($true) {
            $count = 0
            while ($count -lt $buffer.Length) {
                $n = $stream.Read($buffer, $count, $buffer.Length - $count)
                if ($n -le 0) { break }
                $count += $n
            }
            if ($count -le 0) { break }
            $total += $count
            if ($total -gt $Limit) { throw ('grew past ' + $Limit + ' bytes while it was read') }
            [void]$sha.TransformBlock($buffer, 0, $count, $null, 0)
            Send-KV $Key ([Convert]::ToBase64String($buffer, 0, $count))
            if ($count -lt $buffer.Length) { break }
        }
        [void]$sha.TransformFinalBlock([byte[]]::new(0), 0, 0)
        Send-KV ($Key + '_sha256') (([BitConverter]::ToString($sha.Hash)).Replace('-', '').ToLowerInvariant())
        Send-KV ($Key + '_bytes') ([string]$total)
        # A sweep's traces are only counted, so that its table stays in sight on the Mac.
        if (-not $sweepRun) { Say ('fetched ' + $Name + ' (' + $total + ' bytes)') }
    } finally {
        $stream.Dispose()
    }
}

if ($Pc['Clip']) {
    if ($id -cnotmatch '^harness-') { Fail 'only a capture has a clip to fetch' 2 }
    $path = Join-Path $folder 'capture.mp4'
    if (-not (Assert-Fresh $path 'capture.mp4')) { Fail 'the run wrote no capture.mp4' }
    try {
        Send-Whole $path 'capture.mp4' 'clip' 512MB
    } catch {
        Fail ('capture.mp4 not read: ' + $_.Exception.Message)
    }
    Exit-Pc 0
}

function Read-Part($Stream, [long]$From, [int]$Count) {
    # Up to $Count bytes of an open file from $From on, as text.
    [void]$Stream.Seek($From, [IO.SeekOrigin]::Begin)
    $buffer = [byte[]]::new($Count)
    $read = 0
    while ($read -lt $Count) {
        $n = $Stream.Read($buffer, $read, $Count - $read)
        if ($n -le 0) { break }
        $read += $n
    }
    return $Utf8NoBom.GetString($buffer, 0, $read)
}

# A probe run's trace: at most about 9 MB (600 s at 360 Hz). A sweep's are 60 s each at most.
$Trace = 'probe.trace'
$TraceLimit = 64MB
$TraceName = '^(probe|[0-9]{2})\.trace\z'
$sweepTraces = @()
if ($sweepRun) {
    $sweepTraces = @(Get-ChildItem -LiteralPath $folder -File -ErrorAction SilentlyContinue |
        ForEach-Object { $_.Name } | Where-Object { $_ -cmatch '^[0-9]{2}\.trace\z' } | Sort-Object)
}

if ($Pc['Logs']) {
    # One that isn't there (the run didn't get that far) or can't be read doesn't stop the rest.
    # A long log keeps both ends: FFmpeg names its device and encoder at the start and what went
    # wrong at the end. In between, its fps filter prints each frame at debug level.
    $fetched = 0
    $names = @('harness.json', 'verify.json', 'verify.txt', 'testbed.log', 'ffmpeg.log', 'tone.log', 'testbed.err', 'tone.err', 'verify.err')
    $elsewhere = @{}
    if ($corpusRun) {
        $sessions = @('good-h264_amf.log', 'high-h264_amf.log')
        $names = @('harness.json', 'corpus-report.json', 'build.out', 'build.err', 'check.out', 'check.err', 'ffmpeg.log') + $sessions
        $corpus = Join-Path $folder 'corpus'
        $logs = Join-Path $corpus 'logs'
        $elsewhere['corpus-report.json'] = Join-Path $corpus 'corpus-report.json'
        # The AMF sessions of the good clips, 1080p60's and 1440p60's: their traces are the ones README
        # section 8.5 step 3 wants, and what there is to read when no clip says where to look.
        foreach ($name in $sessions) { $elsewhere[$name] = Join-Path $logs $name }
        # ffmpeg.log is the log that says why, if one does. FFmpeg writes one for each of the build's
        # steps, one step at a time, and kairo-verify writes the manifest last. So without a manifest the
        # build stopped, and the newest log is the failed step's. With one the corpus was judged, and the
        # log is the encoder session's that the report names for the first clip that misbehaved.
        $why = ''
        if ([IO.File]::Exists((Join-Path $corpus 'manifest.json'))) {
            $report = $null
            try { $report = Read-JsonText (Read-SharedText $elsewhere['corpus-report.json'] 1048576) } catch { $report = $null }
            foreach ($clip in @(Get-Field $report 'clips')) {
                if (@(Get-Field $clip 'problems').Count -eq 0) { continue }
                if ([string](Get-Field $clip 'session_log') -cnotmatch '^logs/([A-Za-z0-9_-]{1,80}\.log)\z') { continue }
                $why = $Matches[1]
                break
            }
        } else {
            $last = Get-ChildItem -LiteralPath $logs -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -cmatch '^[A-Za-z0-9_-]{1,80}\.log\z' } | Sort-Object LastWriteTimeUtc | Select-Object -Last 1
            if ($null -ne $last) { $why = $last.Name }
        }
        if ($why.Length -gt 0) { $elsewhere['ffmpeg.log'] = Join-Path $logs $why }
    }
    if ($probeRun) {
        $names = @('harness.json', $Trace, 'probe.json', 'caps.json', 'testbed.log', 'testbed.err', 'probe.err', 'caps.err')
    }
    if ($sweepRun) { $names = @('harness.json') + $sweepTraces + @('testbed.log', 'testbed.err') }
    if ($compareRun) {
        # FFmpeg's log of each run that records the game, repeats included.
        $names = @('harness.json') + @(foreach ($run in '2b', '3b', '6b') { foreach ($try in 1..3) { 'run' + $run + '-' + $try + '.ffmpeg.log' } })
    }
    if ($engineRun) {
        # kairo-verify's report on each clip, and what it wrote to stderr.
        $verified = @(Get-ChildItem -LiteralPath $folder -File -ErrorAction SilentlyContinue |
            ForEach-Object { $_.Name } | Where-Object { $_ -cmatch '^verify-[0-9]{2}\.(json|err)\z' } | Sort-Object)
        $names = @('harness.json', 'engine.err', 'testbed.log', 'testbed.err') + $verified
    }
    foreach ($name in $names) {
        $path = Join-Path $folder $name
        $step = ''
        if ($elsewhere.ContainsKey($name)) {
            $path = $elsewhere[$name]
            if ($name -ceq 'ffmpeg.log') { $step = $why + ', ' }
        }
        if (-not (Assert-Fresh $path $name)) { continue }
        $stream = $null
        try {
            if ($name -cmatch $TraceName) {
                Send-Whole $path $name ($name.Replace('.', '_')) $TraceLimit
                $fetched++
                continue
            }
            $stream = Open-ReadFile $path
            $size = $stream.Length
            $note = 'whole'
            if ($size -le 1048576) {
                $text = Read-Part $stream 0 1048576
            } else {
                $note = 'its first 256 KiB and its last 768 KiB, of ' + $size + ' bytes'
                $text = '# ' + $name + ': ' + $note + "`n" + (Read-Part $stream 0 262144)
                $text += "`n# ... the middle is left out here ...`n" + (Read-Part $stream ($size - 786432) 786432)
            }
        } catch {
            Say ('not read: ' + $name + ' (' + $_.Exception.Message + ')')
            continue
        } finally {
            if ($null -ne $stream) { $stream.Dispose() }
        }
        if ($text.Length -eq 0) { continue }
        $key = $name.Replace('.', '_')
        Send-KV $key ([Convert]::ToBase64String($Utf8NoBom.GetBytes($text)))
        Say ('fetched ' + $name + ' (' + $step + $note + ')')
        $fetched++
    }
    if ($fetched -eq 0) { Say ('no reports or logs in ' + $id) }
    Exit-Pc 0
}

$allowed = @('harness.json', 'verify.json', 'verify.txt')
$inCorpus = @()
if ($corpusRun) {
    # kairo-verify judges the corpus in the corpus folder it built.
    $allowed = @('harness.json', 'corpus-report.json')
    $inCorpus = @('corpus-report.json')
}
if ($probeRun) { $allowed = @('harness.json', $Trace, 'probe.json', 'caps.json') }
$wanted = @($Pc['Files'])
if ($sweepRun) {
    $allowed = @('harness.json') + $sweepTraces
    $wanted = @($wanted | ForEach-Object { if ($_ -ceq '*.trace') { $sweepTraces } else { $_ } })
}
if ($compareRun -or $engineRun) { $allowed = @('harness.json') }
$fetched = 0
foreach ($name in $wanted) {
    if ($allowed -cnotcontains [string]$name) { Fail ('not a file this run folder holds: ' + $name) 2 }
    $path = Join-Path $folder $name
    if ($inCorpus -ccontains [string]$name) { $path = Join-Path (Join-Path $folder 'corpus') $name }
    if (-not (Assert-Fresh $path $name)) {
        Say ('missing: ' + $name)
        continue
    }
    try {
        if ($name -cmatch $TraceName) {
            Send-Whole $path $name ($name.Replace('.', '_')) $TraceLimit
            $fetched++
            continue
        }
        $text = Read-SharedText $path 1048576
    } catch {
        Say ('not read: ' + $name + ' (' + $_.Exception.Message + ')')
        continue
    }
    $key = $name.Replace('.', '_')
    Send-KV $key ([Convert]::ToBase64String($Utf8NoBom.GetBytes($text)))
    $fetched++
}
Say ('fetched ' + $fetched + ' of ' + $wanted.Count + ' files from ' + $id)
Exit-Pc 0
