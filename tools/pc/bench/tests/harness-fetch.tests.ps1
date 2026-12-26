# SPDX-License-Identifier: GPL-3.0-or-later
#
# tools/pc/bench/tests/harness-fetch.tests.ps1 - which FFmpeg logs tools/mac/remote/harness-fetch.ps1
# brings back from a corpus run (research 16 README sections 7.5, 8.5 and 8.7).
# Project: https://github.com/Maty3k/Kairo
#
# Run: pwsh -NoProfile -File tools/pc/bench/tests/harness-fetch.tests.ps1. It exits 1 if a case fails.
# harness-fetch.ps1's Logs mode runs as the PC runs it, on run folders made here, with lib.ps1's
# output, busy check, file opening and exit replaced by stubs. lib.ps1's own JSON and text readers are
# taken from its syntax tree: its top level asks Windows for the account, so it can't be dot-sourced
# elsewhere. Synthetic names and logs only; no PC data.
#
# Rules: ASCII only; Windows PowerShell 5.1 syntax; no Add-Type.

. (Join-Path $PSScriptRoot 'testlib.ps1')

$script:MacDir = [IO.Path]::GetFullPath((Join-Path $BenchDir (Join-Path '..' (Join-Path '..' 'mac'))))
$script:FetchPath = Join-Path $script:MacDir (Join-Path 'remote' 'harness-fetch.ps1')
$script:CorpusId = 'corpus-20261201-120000'

$fetchLib = [Management.Automation.Language.Parser]::ParseFile((Join-Path $script:MacDir (Join-Path 'remote' 'lib.ps1')), [ref]$null, [ref]$null)
$fetchReaders = @('Read-SharedText', 'ConvertFrom-JsonElement', 'Read-JsonText', 'Read-JsonFile', 'Get-Field')
$fetchFound = @($fetchLib.FindAll({ param($Node) $Node -is [Management.Automation.Language.FunctionDefinitionAst] }, $false) | Where-Object { $fetchReaders -ccontains $_.Name })
. ([scriptblock]::Create((@($fetchFound | ForEach-Object { $_.Extent.Text }) -join "`n")))

function Invoke-FetchTestLogs([string] $Id, $Files) {
    # Runs harness-fetch.ps1's Logs mode for the run $Id, whose folder holds $Files (name -> text),
    # each written a minute after the one before it. Returns its exit code, lines and texts by key.
    $root = New-BenchTempDir
    $time = [DateTime]::new(2026, 12, 1, 12, 0, 0, [DateTimeKind]::Utc)
    foreach ($name in $Files.Keys) {
        $path = Join-Path (Join-Path $root $Id) $name
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $path))
        [IO.File]::WriteAllText($path, $Files[$name])
        $time = $time.AddMinutes(1)
        [IO.File]::SetLastWriteTimeUtc($path, $time)
    }
    $Pc = @{ Id = $Id; Logs = $true; Force = $false }
    $Kairo = @{ Logs = $root }
    $JobIdRegex = '^[A-Za-z0-9_-]{1,64}\z'
    $Utf8NoBom = [Text.UTF8Encoding]::new($false)
    $said = [Collections.Generic.List[string]]::new()
    $kv = @{}
    function Say([string] $Text = '') { $said.Add($Text) }
    function Send-KV([string] $Key, [string] $Value) { $kv[$Key] = $Utf8NoBom.GetString([Convert]::FromBase64String($Value)) }
    function Exit-Pc([int] $Code) {
        $exit = [Exception]::new('Exit-Pc')
        $exit.Data['FetchExit'] = $Code
        throw $exit
    }
    function Fail([string] $Text, [int] $Code = 1) {
        Say ('error: ' + $Text)
        Exit-Pc $Code
    }
    function Assert-PcIdle([string] $Verb) { }
    function Open-ReadFile([string] $Path) { return [IO.File]::OpenRead($Path) }
    $code = -1
    try {
        & ([scriptblock]::Create([IO.File]::ReadAllText($script:FetchPath)))
    } catch {
        if (-not $_.Exception.Data.Contains('FetchExit')) { throw }
        $code = [int]$_.Exception.Data['FetchExit']
    }
    $kv.Remove('result_exit')
    $kv.Remove('result_reason')
    return [pscustomobject]@{ Code = $code; Lines = $said.ToArray(); Texts = $kv }
}

function New-FetchTestCorpus($Clips) {
    # A whole corpus's files, its report listing $Clips (JSON). FFmpeg's last step is a mux.
    $files = [ordered]@{}
    $files['harness.json'] = '{}'
    foreach ($log in @('good-h264_amf', 'bframes-h264_amf', 'bars-sparse-h264_amf', 'high-h264_amf', 'mux-bottom-edge')) {
        $files['corpus/logs/' + $log + '.log'] = 'the log of ' + $log
    }
    $files['corpus/manifest.json'] = '{}'
    if ($null -ne $Clips) { $files['corpus/corpus-report.json'] = '{"clips": [' + ($Clips -join ', ') + ']}' }
    return $files
}

function Assert-FetchTestLogs($Run, $Why, [string] $What) {
    # ffmpeg.log is the text $Why ($null: none came back), and both good clips' sessions came too.
    Assert-Equal 0 $Run.Code ($What + ': exit code; said: ' + ($Run.Lines -join ' / '))
    Assert-Equal $Why $Run.Texts['ffmpeg_log'] ($What + ': ffmpeg.log')
    foreach ($log in @('good-h264_amf', 'high-h264_amf')) {
        Assert-Equal ('the log of ' + $log) $Run.Texts[$log + '_log'] ($What + ': ' + $log + '.log')
    }
}

$script:FetchGood = '{"file": "good-1080p60.mp4", "problems": [], "session_log": "logs/good-h264_amf.log"}'
$script:FetchSparse = '{"file": "bars-sparse.mp4", "problems": ["content.bars_lines did not fail"], "session_log": "logs/bars-sparse-h264_amf.log"}'

# --- Cases ---------------------------------------------------------------------------------------

Test-Case 'lib.ps1 still has the readers taken from it' {
    Assert-Equal $fetchReaders.Count $fetchFound.Count 'functions found'
}

Test-Case 'a build that stopped: ffmpeg.log is the newest log, the failed step''s' {
    $files = [ordered]@{ 'harness.json' = '{}'; 'build.err' = 'error: bframes.mp4'; 'corpus/logs/good-h264_amf.log' = 'the good session'; 'corpus/logs/bframes-h264_amf.log' = 'the failed session' }
    $run = Invoke-FetchTestLogs $script:CorpusId $files
    Assert-Equal 0 $run.Code ('exit code; said: ' + ($run.Lines -join ' / '))
    Assert-Equal 'the failed session' $run.Texts['ffmpeg_log'] 'ffmpeg.log'
    Assert-True ($run.Lines -ccontains 'fetched ffmpeg.log (bframes-h264_amf.log, whole)') ('the step is named: ' + ($run.Lines -join ' / '))
    Assert-Equal 'the good session' $run.Texts['good-h264_amf_log'] 'good-h264_amf.log'
    Assert-Equal 'error: bframes.mp4' $run.Texts['build_err'] 'build.err'
}

Test-Case 'a judged corpus: ffmpeg.log is the session of the first clip that misbehaved, not the last mux' {
    $run = Invoke-FetchTestLogs $script:CorpusId (New-FetchTestCorpus @($script:FetchGood, $script:FetchSparse))
    Assert-FetchTestLogs $run 'the log of bars-sparse-h264_amf' 'one clip misbehaved'
    # The Mac's clip, copied in, has no session here: the next clip that misbehaved has.
    $copied = '{"file": "bframes.mp4", "problems": ["one", "two"], "copied_in": true}'
    $run = Invoke-FetchTestLogs $script:CorpusId (New-FetchTestCorpus @($script:FetchGood, $copied, $script:FetchSparse))
    Assert-FetchTestLogs $run 'the log of bars-sparse-h264_amf' 'a copied-in clip first'
}

Test-Case 'a judged corpus where no clip says where to look: the good clips'' sessions, and no ffmpeg.log' {
    Assert-FetchTestLogs (Invoke-FetchTestLogs $script:CorpusId (New-FetchTestCorpus @($script:FetchGood))) $null 'every clip behaved'
    Assert-FetchTestLogs (Invoke-FetchTestLogs $script:CorpusId (New-FetchTestCorpus $null)) $null 'the check wrote no report'
    $files = New-FetchTestCorpus $null
    $files['corpus/corpus-report.json'] = '{"clips": ['
    Assert-FetchTestLogs (Invoke-FetchTestLogs $script:CorpusId $files) $null 'half a report'
}

Test-Case 'a report can''t name a file outside the corpus''s logs' {
    foreach ($log in @('../../harness.json', 'logs/../../harness.json', 'logs/../manifest.log', 'C:\\Users\\x.log', '/logs/good-h264_amf.log', 'logs/a b.log', '')) {
        $clip = '{"file": "bars.mp4", "problems": ["one"], "session_log": "' + $log + '"}'
        Assert-FetchTestLogs (Invoke-FetchTestLogs $script:CorpusId (New-FetchTestCorpus @($clip))) $null $log
    }
}

Test-Case 'a capture''s ffmpeg.log is its own, as before' {
    $run = Invoke-FetchTestLogs 'harness-20261201-120000' ([ordered]@{ 'harness.json' = '{}'; 'ffmpeg.log' = 'the capture'; 'corpus/logs/good-h264_amf.log' = 'not a capture''s' })
    Assert-Equal 0 $run.Code ('exit code; said: ' + ($run.Lines -join ' / '))
    Assert-Equal 'ffmpeg_log,harness_json' (@($run.Texts.Keys | Sort-Object) -join ',') 'the files'
    Assert-Equal 'the capture' $run.Texts['ffmpeg_log'] 'ffmpeg.log'
}

Test-Case 'pc keeps every file the script sends for a corpus run' {
    $files = New-FetchTestCorpus @($script:FetchGood, $script:FetchSparse)
    foreach ($name in @('build.out', 'build.err', 'check.out', 'check.err')) { $files[$name] = 'text' }
    $run = Invoke-FetchTestLogs $script:CorpusId $files
    Assert-Equal 9 $run.Texts.Count 'files sent'
    $list = [regex]::Match([IO.File]::ReadAllText((Join-Path $script:MacDir 'pc')), 'for name in (harness\.json verify\.json[^;]+);')
    Assert-True $list.Success 'pc''s list of names'
    $kept = @($list.Groups[1].Value -split '[\s\\]+' | ForEach-Object { $_.Replace('.', '_') })
    foreach ($key in $run.Texts.Keys) { Assert-True ($kept -ccontains $key) ('pc keeps ' + $key) }
}

Test-Case 'harness-fetch.ps1 and this file are ASCII' {
    foreach ($file in @($script:FetchPath, $PSCommandPath)) {
        foreach ($byte in [IO.File]::ReadAllBytes($file)) {
            if ($byte -gt 126) { throw ([IO.Path]::GetFileName($file) + ' holds a byte over 126') }
        }
    }
}

Complete-BenchTests
