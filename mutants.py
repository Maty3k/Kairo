# Breaks one Windows-only rule at a time and checks that its test fails.
import subprocess, sys
H = 'crates/kairo-harness/src/'
PROBE, SWEEP, EXE = ['--lib', 'probe_run'], ['--lib', 'sweep_run'], ['--test', 'desktop']
M = [
 # sweep's own
 (H+'sweep_run.rs', 'Err(o) if !stage.moving() => return Err(o),', 'Err(o) if false && !stage.moving() => return Err(o),', SWEEP, "the testbed's end ends the sweep"),
 (H+'sweep_run.rs', 'this => all = all.and(this),', 'Err(o) => return Err(o),\n            Ok(()) => {}', SWEEP, "a failed capture doesn't"),
 (H+'sweep_run.rs', 'let _ = stage.write(report);', '', SWEEP, "harness.json after every capture"),
 (H+'sweep_run.rs', 'let testbed = stage.steadiness(facts.seconds);', 'let testbed = None;', EXE, "each capture reads the testbed's own frames"),
 (H+'sweep_run.rs', 'say(&facts.row());', '', EXE, "a row for each capture"),
 (H+'sweep_run.rs', 'let args = capture.args(monitor, testbed.hwnd, facts.seconds, &trace, extra);', 'let args = Capture { window: false, ..capture }.args(monitor, testbed.hwnd, facts.seconds, &trace, extra);', EXE, "the last capture is the window's"),
 # what probe and sweep share now
 (H+'probe_run.rs', '.wgc_probe(name, args, limit, || testbed.alive())?', '.wgc_probe(name, args, limit, || true)?', PROBE, "the probe stops when the testbed is gone"),
 (H+'probe_run.rs', 'if !moving {', 'if false {', PROBE, "a trace without the testbed is no trace"),
 (H+'probe_run.rs', 'let caps = stage.step(Phase::Caps, |s| caps(s, report));', 'let caps = if traced.is_ok() { stage.step(Phase::Caps, |s| caps(s, report)) } else { Ok(()) };', PROBE, "the capability report comes after a failed trace too"),
 (H+'probe_run.rs', 'fs::create_dir(&paths.folder)', 'fs::create_dir_all(&paths.folder)', PROBE, "a used run id is refused"),
 (H+'probe_run.rs', 'if !path.is_file() {', 'if path.is_dir() {', PROBE, "a missing program is named before anything starts"),
 (H+'probe_run.rs', 'testbed.end_by(start + Duration::from_secs(Phase::Stop.limit_s(0).into()));', 'testbed.end_by(start);', PROBE, "the testbed may end its own log"),
 (H+'run.rs', '    if request.oled {\n', '    if request.oled && request.voice {\n', EXE, "run refuses the OLED"),
 (H+'corpus_run.rs', '    if request.oled {\n', '    if request.oled && request.finishing {\n', EXE, "corpus refuses the OLED"),
 ('crates/kairo-devrun/src/run.rs', '("sweep-", 5),', '("sweep-", 6),', None, "five sweep jobs' logs stay"),
]
missed = []
for path, old, new, which, rule in M:
    text = open(path, encoding='utf-8', newline='').read()
    crlf = '\r\n' in text
    if crlf: old, new = old.replace('\n', '\r\n'), new.replace('\n', '\r\n')
    if text.count(old) != 1:
        print(f'?? {rule}: {text.count(old)} matches', flush=True); missed.append(rule); continue
    open(path, 'w', encoding='utf-8', newline='').write(text.replace(old, new))
    what = ['-p', 'kairo-harness', '--locked', *which] if which else ['-p', 'kairo-devrun', '--locked', 'prunes_all_but']
    r = subprocess.run(['cargo', 'test', *what], capture_output=True, text=True, encoding='utf-8', errors='replace')
    open(path, 'w', encoding='utf-8', newline='').write(text)
    out = r.stdout + r.stderr
    failed = sorted({l.split()[1] for l in out.splitlines() if l.startswith('test ') and l.endswith('FAILED')})
    if 'could not compile' in out:
        print(f'!! {rule}: does not compile\n' + out[-1500:], flush=True); missed.append(rule)
    elif r.returncode == 0:
        print(f'MISSED {rule}', flush=True); missed.append(rule)
    else:
        why = next((l for l in out.splitlines() if l.startswith('  left:')), '') + next((l for l in out.splitlines() if l.startswith(' right:')), '')
        print(f'caught {rule}: {", ".join(failed)} {why[:160]}', flush=True)
print(f'{len(M)} rules broken, {len(missed)} not caught: {missed}')
sys.exit(1 if missed else 0)
