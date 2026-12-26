# SPDX-License-Identifier: GPL-3.0-or-later
#
# tools/pc/bench/tests/harness-compare.tests.ps1 - what pc harness compare has the PC do after its job
# (tools/mac/remote/harness-compare.ps1): the trace session that it stops, and the numbers it gives.
# Project: https://github.com/Maty3k/Kairo
# Design: docs/research/17-loadgen-bench/README.md section 4.13.
#
#   pwsh -NoProfile -File tools/pc/bench/tests/harness-compare.tests.ps1
#
# The script runs as on the PC, with lib.ps1's own functions where they work anywhere, the real
# pm-stats.ps1 and ab-stats.ps1 sent as the Mac sends them, and stand-ins for logman.exe, the \Kairo\Run
# task and the running programs. Fixtures are built in code; synthetic names only (kairo-loadgen.exe).
# It prints one line per case and exits 0 when every case passed, 1 when one failed.
#
# Rules: ASCII only; Windows PowerShell 5.1 syntax (CI parses tools/** there); no Add-Type.

. (Join-Path $PSScriptRoot 'testlib.ps1')

$script:CmpId = 'compare-20261227-201500'
$script:CmpScript = [IO.Path]::GetFullPath((Join-Path $BenchDir (Join-Path '..' (Join-Path '..' (Join-Path 'mac' (Join-Path 'remote' 'harness-compare.ps1'))))))
$script:CmpColumns = @(
    'Application', 'ProcessID', 'SwapChainAddress', 'PresentRuntime', 'SyncInterval', 'PresentFlags',
    'AllowsTearing', 'PresentMode', 'FrameType', 'TimeInQPC', 'MsBetweenSimulationStart', 'MsBetweenPresents',
    'MsBetweenDisplayChange', 'MsInPresentAPI', 'MsRenderPresentLatency', 'MsUntilDisplayed', 'CPUStartQPC',
    'MsBetweenAppStart', 'MsCPUBusy', 'MsCPUWait', 'MsGPULatency', 'MsGPUTime', 'MsGPUBusy', 'MsGPUWait',
    'MsVideoBusy', 'MsAnimationError', 'AnimationTime', 'MsFlipDelay'
)

function Get-CmpBase64([string] $Text) {
    return [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Text))
}

function New-CmpCsv([double] $Ms) {
    # PresentMon's CSV of a game at one frame every $Ms, and one twice as long among a hundred, so the
    # 1% low, the frame time that 99% keep to, is $Ms and the average a little below 1000 / $Ms.
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $lines = [Collections.Generic.List[string]]::new()
    $lines.Add([string]::Join(',', $script:CmpColumns))
    for ($i = 0; $i -lt 200; $i++) {
        $msText = $Ms.ToString('F14', $inv)
        if ($i % 100 -eq 50) { $msText = (2 * $Ms).ToString('F14', $inv) }
        $lines.Add([string]::Join(',', @('kairo-loadgen.exe', '4242', '0x1A2B3C4D5E0', 'DXGI', '0', '512', '1',
                    'Hardware: Independent Flip', 'Application', (1000000 + 80000 * $i).ToString($inv), 'NA', $msText, $msText,
                    '0', '0', '2.5000', '0', '0', '0', '0', '0', '5.0000', '4.9000', '0.1000', '0', 'NA', 'NA', 'NA')))
    }
    return ([string]::Join("`r`n", $lines) + "`r`n")
}

function Invoke-CmpRun([hashtable] $Prelude, [hashtable] $Csvs = @{}, [string] $Task = 'ready', [int] $Recorders = 0, [int] $Query = 0, [int] $Stop = 0) {
    # harness-compare.ps1 on a PC whose logs folder holds the comparison's $Csvs: its end, what it said,
    # what it had logman do, and its document.
    foreach ($name in @('Get-LibraryProblem', 'Open-Shared', 'Open-ReadFile')) {
        . ([scriptblock]::Create((Get-BenchLibFunction $name)))
    }
    $Utf8NoBom = [Text.UTF8Encoding]::new($false)
    $Kairo = @{ Logs = New-BenchTempDir }
    $folder = Join-Path $Kairo.Logs $script:CmpId
    [void][IO.Directory]::CreateDirectory($folder)
    foreach ($name in $Csvs.Keys) { [IO.File]::WriteAllText((Join-Path $folder ($name + '.csv')), $Csvs[$name], $Utf8NoBom) }
    $Pc = @{ Id = $script:CmpId; Game = 'kairo-loadgen.exe' }
    foreach ($name in @('pm-stats', 'ab-stats')) { $Pc[$name] = Get-CmpBase64 ([IO.File]::ReadAllText((Join-Path $BenchDir ($name + '.ps1')))) }
    foreach ($key in @($Prelude.Keys)) { $Pc[$key] = $Prelude[$key] }
    $did = [Collections.Generic.List[string]]::new()
    $said = [Collections.Generic.List[string]]::new()
    $kv = @{}
    function Assert-PcIdle([string] $Verb, [bool] $FullscreenRefuses = $false) { $did.Add('idle') }
    # The owner's account is the PC's; here every file is this account's.
    function Test-OwnerPath([string] $Path) { return $false }
    function Get-Process { param([string] $Name) if ($Recorders -gt 0) { return @(1..$Recorders) } }
    function Get-KairoTask([string] $Name) { return [pscustomobject]@{ State = $Task } }
    function Invoke-Native([string] $Exe, [string[]] $Arguments = @()) {
        $did.Add($Exe + ' ' + ($Arguments -join ' '))
        $code = $Query
        if ($Arguments[0] -ceq 'stop') { $code = $Stop }
        return [pscustomobject]@{ Code = $code; Lines = @(); Text = 'text of a session that is nobody''s business' }
    }
    function Say([string] $Text = '') { $said.Add($Text) }
    function Send-KV([string] $Key, [string] $Value) { $kv[$Key] = $Value }
    function Exit-Pc([int] $Code) { throw ('exit ' + $Code) }
    function Fail([string] $Text, [int] $Code = 1) { $said.Add('error: ' + $Text); throw ('exit ' + $Code) }
    $end = ''
    try { & ([scriptblock]::Create([IO.File]::ReadAllText($script:CmpScript))) } catch { $end = $_.Exception.Message }
    $stats = $null
    if ($kv.ContainsKey('stats')) { $stats = ConvertFrom-Json $Utf8NoBom.GetString([Convert]::FromBase64String($kv['stats'])) }
    return [pscustomobject]@{ End = $end; Did = ($did -join ', '); Said = ($said -join ' / '); Stats = $stats }
}

$script:CmpQuery = 'C:\Windows\System32\logman.exe query KairoBench -ets'
$script:CmpStop = 'C:\Windows\System32\logman.exe stop KairoBench -ets'
$script:CmpSix = @{
    Runs = @('run1a-1', 'run2b-2', 'run3b-1', 'run4a-1', 'run5a-1', 'run6b-1')
    A = @('run1a-1', 'run4a-1', 'run5a-1')
    B = @('run2b-2', 'run3b-1', 'run6b-1')
}

function New-CmpCsvs {
    # Each pair loses another share: 4%, 2% and 6% of its own A run's frame rate, which differ a lot.
    $csvs = @{}
    foreach ($pair in @(@('run1a-1', 'run2b-2', 5.0, 0.04), @('run4a-1', 'run3b-1', 8.0, 0.02), @('run5a-1', 'run6b-1', 10.0, 0.06))) {
        $csvs[$pair[0]] = New-CmpCsv $pair[2]
        $csvs[$pair[1]] = New-CmpCsv ($pair[2] / (1 - $pair[3]))
    }
    return $csvs
}

Test-Case 'H1 six runs: each one''s numbers, and the loss of its pairs in order' {
    $run = Invoke-CmpRun $script:CmpSix (New-CmpCsvs) -Query 1
    Assert-Equal 'exit 0' $run.End 'the end'
    Assert-Equal 1 $run.Stats.kairo_compare_stats 'the version'
    Assert-Equal ($script:CmpSix.Runs -join ',') (@($run.Stats.runs | ForEach-Object { $_.run }) -join ',') 'the runs'
    foreach ($entry in $run.Stats.runs) {
        Assert-Equal $entry.run $entry.stats.tag 'the tag'
        Assert-Equal 200 $entry.stats.frames 'the frames'
        Assert-True ($null -eq $entry.error) ('no error: ' + $entry.error)
    }
    # 200 frames in 202 frame times of 5 ms.
    Assert-Near (200000 / 1010) $run.Stats.runs[0].stats.avg_fps 0.01 'run 1''s average'
    Assert-Near 200 $run.Stats.runs[0].stats.low1_fps 0.01 'run 1''s 1% low'
    # The pairs' mean, 4%. Paired any other way, frame rates this far apart would give a wild one.
    Assert-Near 4.0 $run.Stats.ab.loss_pct 0.01 'the mean loss'
    Assert-Equal 3 $run.Stats.ab.n 'the pairs'
    Assert-Near 4.0 $run.Stats.low1_loss_pct 0.01 'the 1% lows'' loss'
    Assert-Equal 'read the frame times of 6 of 6 runs' $run.Said 'what it said'
}

Test-Case 'H2 a run without a CSV has an error that names no path, and there is no loss' {
    $csvs = New-CmpCsvs
    $csvs.Remove('run3b-1')
    $csvs['run6b-1'] = 'Application,ProcessID' + "`r`n"
    $run = Invoke-CmpRun $script:CmpSix $csvs -Query 1
    Assert-Equal 'exit 0' $run.End 'the end'
    Assert-True ($null -eq $run.Stats.ab -and $null -eq $run.Stats.low1_loss_pct) 'no loss'
    Assert-Equal 'a run of a pair has no statistics' $run.Stats.error 'why'
    $third = $run.Stats.runs[2]
    Assert-True ($null -eq $third.stats) 'no numbers for run 3'
    Assert-Match '^internal error: FileNotFoundException at line [0-9]+$' $third.error 'run 3'
    # pm-stats' own message.
    Assert-Match '^missing MsBetweenPresents' $run.Stats.runs[5].error 'run 6'
    Assert-Equal 200 $run.Stats.runs[3].stats.frames 'run 4 still counts'
}

Test-Case 'H3 a job that ended early gives the numbers it has, and no loss' {
    $run = Invoke-CmpRun @{ Runs = @('run1a-1') } (New-CmpCsvs) -Query 1
    Assert-Equal 'exit 0' $run.End 'the end'
    Assert-Equal 1 @($run.Stats.runs).Count 'one run'
    Assert-True ($null -eq $run.Stats.ab -and $null -eq $run.Stats.error) 'no pair, and no error'
}

Test-Case 'H4 a trace session left behind is stopped, and only that one' {
    $run = Invoke-CmpRun @{}
    Assert-Equal 'exit 0' $run.End 'the end'
    Assert-Equal ('idle, ' + $script:CmpQuery + ', ' + $script:CmpStop) $run.Did 'what it did'
    Assert-Equal 'stopped the trace session KairoBench, which the job left running' $run.Said 'what it said'
    Assert-True ($null -eq $run.Stats) 'no numbers were asked for'
    $run = Invoke-CmpRun @{} -Query -2144337918
    Assert-Equal ('idle, ' + $script:CmpQuery) $run.Did 'none is left'
    Assert-Equal '' $run.Said 'nothing to say'
}

Test-Case 'H5 the trace session of a job that still runs is left alone' {
    foreach ($case in @(@{ Task = 'running' }, @{ Task = 'queued' }, @{ Recorders = 1 })) {
        $run = Invoke-CmpRun @{} @case
        Assert-Equal 'exit 0' $run.End 'the end'
        Assert-Equal 'idle' $run.Did 'logman didn''t run'
        Assert-Match 'left alone' $run.Said 'what it said'
    }
}

Test-Case 'H6 a session that can''t be stopped is a warning, and the numbers still come' {
    $run = Invoke-CmpRun $script:CmpSix (New-CmpCsvs) -Stop 5
    Assert-Equal 'exit 0' $run.End 'the end'
    Assert-Match '^warning: the trace session KairoBench is still running.*code 5' $run.Said 'what it said'
    Assert-True ($run.Said -notmatch 'nobody') 'logman''s own text stays out'
    Assert-Equal 3 $run.Stats.ab.n 'the pairs'
}

Test-Case 'H7 names that aren''t a comparison''s are refused before anything is read' {
    foreach ($id in @('', 'harness-20261227-201500', 'compare-20261227-201500\..', 'compare-x')) {
        $run = Invoke-CmpRun @{ Id = $id }
        Assert-Equal 'exit 2' $run.End ('the id ' + $id)
        Assert-Equal 'idle' $run.Did 'nothing was done'
    }
    foreach ($name in @('..\run1a-1', 'run7a-1', 'run1c-1', 'run1a-4', 'run1a-1.csv')) {
        $run = Invoke-CmpRun @{ Runs = @('run1a-1', $name) } (New-CmpCsvs)
        Assert-Equal 'exit 2' $run.End ('the run ' + $name)
        Assert-True ($null -eq $run.Stats) 'no numbers'
    }
}

Test-Case 'H8 a statistics script that doesn''t load fails, and quotes nothing of it' {
    foreach ($name in @('pm-stats', 'ab-stats')) {
        $run = Invoke-CmpRun (@{ Runs = @('run1a-1'); $name = (Get-CmpBase64 'function secret {') }) (New-CmpCsvs)
        Assert-Equal 'exit 1' $run.End $name
        Assert-Match 'did not load: internal error: [A-Za-z]+ at line [0-9]+$' $run.Said $name
        Assert-True ($run.Said -notmatch 'secret') 'its text stays out'
    }
}

Complete-BenchTests
