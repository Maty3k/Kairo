# Breaks windows_over on purpose, then the test must fail. Throwaway.
import os, pathlib, re, subprocess, sys
path = pathlib.Path('crates/kairo-harness/src/platform.rs')
good = path.read_text(encoding='utf-8')
walk = re.search(r'^fn walk\(.*?^}\n', good, re.M | re.S).group(0)
NEXT = 'windows::Win32::UI::WindowsAndMessaging::GW_HWNDNEXT'
below = walk.replace('fn walk(', 'fn walk_below(').replace('GW_HWNDPREV', NEXT)
look = '(0..3).find_map(|_| walk(HWND(window as *mut _)))'
assert good.count(look) == 1 and walk.count('GW_HWNDPREV') == 1
cases = {
    'nothing broken': good,
    'windows below count, not those above': good.replace(walk, walk.replace('GW_HWNDPREV', NEXT)),
    'windows below count, too': good.replace(walk, walk + below).replace(
        look, look + '.zip((0..3).find_map(|_| walk_below(HWND(window as *mut _)))).map(|(a, b)| a + b)'),
}
wrong = 0
for name, text in cases.items():
    path.write_text(text, encoding='utf-8', newline='\n')
    done = subprocess.run(['cargo', 'test', '-p', 'kairo-harness', '--lib', '--locked', '--', 'only_shown_windows'],
                          capture_output=True, text=True, encoding='utf-8', errors='replace')
    out = done.stdout + done.stderr
    ran = re.search(r'only_shown_windows\w* \.\.\. (\w+)', out)
    seen = re.search(r'^\[\[.*$', out, re.M)
    want = 'ok' if name == 'nothing broken' else 'FAILED'
    good_end = bool(ran) and ran.group(1) == want
    wrong += not good_end
    print('RESULT', 'as it should be:' if good_end else 'WRONG:', name, '->', ran.group(1) if ran else out[-1500:], seen.group(0) if seen else '', flush=True)
sys.exit(wrong)
