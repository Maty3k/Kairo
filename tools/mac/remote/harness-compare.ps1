# SPDX-License-Identifier: GPL-3.0-or-later
# pc harness compare, after its job (research 17 README section 4.13). Two things, neither of which
# creates, changes or deletes a file:
# - The trace session that a stopped job leaves. kairo-devrun ends a job by killing its programs, and
#   PresentMon's session outlives PresentMon (section 4.5, clean-up a). Windows' own logman.exe stops
#   it: only KairoBench, Kairo's own, and only when neither \Kairo\Run nor a PresentMon runs.
# - The numbers, when the Mac names measured runs (Runs): each run's CSV through pm-stats.ps1, and the
#   pairs, A's runs and B's in the same order, through ab-stats.ps1. The Mac sends both scripts' text in
#   the prelude, and they are dot-sourced from memory, as pc amd-diff does with regdiff.ps1. The CSVs,
#   which the owner's account wrote, are read through lib.ps1's Open-ReadFile and stay on the PC.
# The numbers go back as one JSON document, "@@KV stats=<Base64>":
#   {"kairo_compare_stats":1,"runs":[{"run":..,"stats":pm-stats' line or null,"error":..,"warnings":[..]}],
#    "ab":ab-stats' line or null,"low1_loss_pct":..,"error":..}
# Exit codes: 0 done, also when a run's CSV can't be read, which its "error" says; 1 the statistics
# scripts didn't load; 2 bad input; 3 PC busy; 4 busy state unknown.

Assert-PcIdle 'harness compare'

$id = [string]$Pc['Id']
if ($id -cnotmatch '^compare-[0-9]{8}-[0-9]{6}\z') { Fail 'the id must match ^compare-<yyyyMMdd>-<HHmmss>$' 2 }

# --- The trace session ---------------------------------------------------------------------
$session = 'KairoBench'
$logman = Join-Path $env:SystemRoot 'System32\logman.exe'
$recorders = @(Get-Process -Name 'PresentMon-2.6.0-x64' -ErrorAction SilentlyContinue)
if ($recorders.Count -gt 0 -or @('running', 'queued') -contains (Get-KairoTask 'Run').State) {
    Say 'a job or PresentMon is running, so its trace session is left alone'
} elseif ((Invoke-Native $logman @('query', $session, '-ets')).Code -eq 0) {
    $stopped = Invoke-Native $logman @('stop', $session, '-ets')
    if ($stopped.Code -eq 0) {
        Say ('stopped the trace session ' + $session + ', which the job left running')
    } else {
        Say ('warning: the trace session ' + $session + ' is still running, and logman could not stop it (code ' + $stopped.Code + ')')
    }
}

if (-not $Pc['Runs']) { Exit-Pc 0 }

# --- The numbers ---------------------------------------------------------------------------
$CsvLimit = 256MB # 60 s of frames take about 16 KB for each fps
$folder = Join-Path $Kairo.Logs $id
$runs = @($Pc['Runs'] | ForEach-Object { [string]$_ })
foreach ($run in $runs) {
    if ($run -cnotmatch '^run[1-6][ab]-[1-3]\z') { Fail 'a run must match ^run[1-6][ab]-[1-3]$' 2 }
}

function Get-CompareProblem($ErrorRecord) {
    # A caught error as text: the statistics scripts' own message, or for anything else, whose
    # message could quote a path, only its type and line.
    $exception = $ErrorRecord.Exception
    if ($exception.Data.Contains('KairoExit')) { return $exception.Message }
    $line = 0
    if ($null -ne $ErrorRecord.InvocationInfo) { $line = $ErrorRecord.InvocationInfo.ScriptLineNumber }
    # A .NET method's exception arrives wrapped: name the method's own.
    while ($exception -is [Management.Automation.MethodInvocationException] -and $null -ne $exception.InnerException) { $exception = $exception.InnerException }
    return ('not read: ' + $exception.GetType().Name + ' at line ' + $line)
}

function Read-CompareCsv([string]$Path) {
    # The whole file's bytes, through one checked handle.
    $stream = Open-ReadFile $Path
    try {
        if ($stream.Length -gt $CsvLimit) { throw 'the CSV is too large' }
        $bytes = [byte[]]::new($stream.Length)
        $count = 0
        while ($count -lt $bytes.Length) {
            $n = $stream.Read($bytes, $count, $bytes.Length - $count)
            if ($n -le 0) { throw 'the CSV shrank while it was read' }
            $count += $n
        }
        return , $bytes
    } finally {
        $stream.Dispose()
    }
}

# The two scripts' functions, from the text the Mac sent: dot-sourced, so their command lines don't run.
$problem = $null
try {
    . ([scriptblock]::Create($Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc['pm-stats']))))
    . ([scriptblock]::Create($Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc['ab-stats']))))
} catch {
    $problem = Get-CompareProblem $_
}
if ($null -ne $problem) { Fail ('the statistics scripts did not load: ' + $problem) }

$measured = @{}
$entries = [Collections.Generic.List[object]]::new()
foreach ($run in $runs) {
    $entry = [ordered]@{ run = $run; stats = $null; error = $null; warnings = @() }
    try {
        $text = ConvertFrom-PmCsvBytes (Read-CompareCsv (Join-Path $folder ($run + '.csv')))
        $result = Get-PmStats -Text $text -Exe ([string]$Pc['Game']) -Tag $run -Strict
        $entry['stats'] = $result.Stats
        $entry['warnings'] = @($result.Warnings)
        $measured[$run] = $result.Stats
    } catch {
        $entry['error'] = Get-CompareProblem $_
    }
    $entries.Add($entry)
}

$document = [ordered]@{ kairo_compare_stats = 1; runs = $entries.ToArray(); ab = $null; low1_loss_pct = $null; error = $null }
if ($Pc['A'] -and $Pc['B']) {
    # Both sides of every pair, or no loss at all: ab-stats pairs them by their place.
    $sides = @{}
    foreach ($side in 'A', 'B') {
        $sides[$side] = @(foreach ($run in @($Pc[$side])) { if ($measured.ContainsKey([string]$run)) { $measured[[string]$run] } })
    }
    if ($sides['A'].Count -eq @($Pc['A']).Count -and $sides['B'].Count -eq @($Pc['B']).Count) {
        try {
            $result = Get-AbStats -A $sides['A'] -B $sides['B']
            $document['ab'] = $result.Stats
            $document['low1_loss_pct'] = $result.Low1LossPct
        } catch {
            $document['error'] = Get-CompareProblem $_
        }
    } else {
        $document['error'] = 'a run of a pair has no statistics'
    }
}
Send-KV 'stats' ([Convert]::ToBase64String($Utf8NoBom.GetBytes((ConvertTo-Json -InputObject $document -Compress -Depth 8))))
Say ('read the frame times of ' + $measured.Count + ' of ' + $runs.Count + ' runs')
Exit-Pc 0
