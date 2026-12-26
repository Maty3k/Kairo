# SPDX-License-Identifier: GPL-3.0-or-later
# pc run: hand one job to \Kairo\Run, which runs "kairo-devrun.exe run --job C:\kairo\jobs\next.json"
# in the owner's session (interactive, unelevated). Then wait for C:\kairo\logs\<id>.result.json
# and print it with the job's output. Refuses while the PC is busy unless --force.
# Exit code: 0 ok, 1 the job failed or could not run, 2 bad job, 3/4 refused, 5 still running
# when the wait ended, 6 kairo-devrun stopped the job or didn't start it (time limit, owner input, a
# game, another program's fullscreen window).

Assert-PcIdle 'run' ([bool]$Pc['FullscreenRefuses'])

# For a run that encodes (pc harness capture, corpus, compare and engine): which programs already use a video engine,
# such as AMD's Instant Replay, sampled for 3 s now that the PC is free (research 17 section 5.3).
# The Mac sends the text of tools/pc/bench/encoder-usage.ps1 in the prelude; it is dot-sourced from
# memory, so its command line stays off. Its JSON names programs, so it goes to the Mac's .dogfood/
# and nothing of it is printed here. A failure is recorded in its place and never stops the job.
if ($Pc.ContainsKey('EncoderUsageB64')) {
    try {
        . ([scriptblock]::Create($Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc['EncoderUsageB64']))))
        $encoderUse = (Get-EncoderUsage -Seconds 3).Json
    } catch {
        $encoderUse = ConvertTo-Json -Compress -InputObject ([ordered]@{ kairo_encoder_usage = 1; error = (Get-LibraryProblem $_ 1).Message })
    }
    Send-KV 'encoder_use' ([Convert]::ToBase64String($Utf8NoBom.GetBytes($encoderUse)))
}

$jobText = $Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc['JobB64']))
$run = Start-KairoJob $jobText
$job = $run.Job
# When the job was handed over: pc harness capture looks for display-driver resets from then.
Send-KV 'started' $run.Started.ToString("yyyy-MM-dd'T'HH:mm:ss.fff'Z'", [Globalization.CultureInfo]::InvariantCulture)
$abortText = 'no'
if ($job.AbortOnInput) { $abortText = 'yes' }
Say ('started job ' + $job.Id + ': ' + $job.Program + ' (window ' + $job.Window + ', priority ' + $job.Priority + ', at most ' + $job.MaxSeconds + ' s, stops on owner input: ' + $abortText + ')')

$waitSeconds = $job.MaxSeconds + 30
if ($Pc.ContainsKey('Wait')) { $waitSeconds = [int]$Pc['Wait'] }
if ($waitSeconds -le 0) {
    Say ('not waiting; read the result later with: tools/mac/pc logs ' + $job.Id)
    Exit-Pc 0
}
$result = (Wait-KairoJob $run $waitSeconds).Result

$tail = 200
if ($Pc['Tail']) { $tail = [int]$Pc['Tail'] }
if ($null -eq $result) {
    $info = Get-KairoTask 'Run'
    if ($info.State -eq 'running') {
        Say ('job ' + $job.Id + ' is still running after ' + $waitSeconds + ' s; read the result later with: tools/mac/pc logs ' + $job.Id)
        Exit-Pc 5
    }
    Say ('error: \Kairo\Run ended without writing ' + $run.ResultFile + ' (task last run ' + $info.LastRun + ', last result ' + $info.LastResult + ').')
    Say 'The task only runs while the owner is signed in (interactive logon). kairo-devrun''s own log:'
    Show-Tail (Join-Path $Kairo.Logs 'devrun.log') 20
    Show-Tail $run.ErrFile $tail -Since $run.Started
    Exit-Pc 1
}

Say 'result:'
try {
    Say-Indented (Read-SharedText $run.ResultFile).Trim()
} catch {
    Say ('  (not read: ' + $_.Exception.Message + ')')
}
Show-Tail $run.OutFile $tail -Since $run.Started
Show-Tail $run.ErrFile $tail -Since $run.Started
Show-Tail $run.OwnLog 40 -Since $run.Started
$exitCode = Get-Field $result 'exit_code'
$reason = [string](Get-Field $result 'reason')
# The job's own result, for a caller that reports it after later calls (pc harness capture).
Send-KV 'job_exit' ([string]$exitCode)
Send-KV 'job_reason' $reason
if ((Get-Field $result 'aborted') -eq $true) {
    $what = ' was stopped by kairo-devrun ('
    if ($null -eq $exitCode) { $what = ' was not started by kairo-devrun (' }
    Say ('job ' + $job.Id + $what + $reason + ')')
    Exit-Pc 6
}
if ($reason -and ($reason -cne 'exited')) {
    Say ('job ' + $job.Id + ' did not run normally (' + $reason + ')')
    if ($reason -ceq 'invalid_job') {
        # Test-KairoJob passed it, so the two sides know different fields.
        Say 'The kairo-devrun on the PC is most likely older than this job: pc sync, pc build and pc deploy, then try again.'
    }
    Exit-Pc 1
}
if ($exitCode -ne 0) {
    Say ('job ' + $job.Id + ' exited with code ' + $exitCode)
    Exit-Pc 1
}
Say ('job ' + $job.Id + ' finished OK')
Exit-Pc 0
