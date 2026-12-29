#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Checks what a program can check of CLAUDE.md's rules: the Never list, sockets only in
crates/kairo-net, and no private file in git.

    python3 tools/ci/house_rules.py

prints what breaks a rule, and exits 1 if anything does. It needs Python 3.9, git and cargo, and no
network. CI's Linux job runs it on every pull request, together with test_house_rules.py.

How it works, strongest first:
1. house_rules.ini lists what is allowed: the crates from crates.io that ours may use, and the
   features of the `windows` crate that each of ours may turn on. cargo says what they do use.
   A Windows call whose feature is off doesn't compile.
2. RULES pins what four calls may ask for: OpenProcess only PROCESS_QUERY_LIMITED_INFORMATION.
3. RULES names the ways round those lists (declaring a foreign function, loading a DLL, starting
   a program, ...) and the only files that may use them.
4. RULES names the forbidden calls. It names them whether their feature is on or off, because in a
   build of the whole workspace each crate can also use the features that another one turns on.
5. git may not track a file that .gitignore matches: it lists the kinds that must stay private.
deny.toml (cargo-deny, in CI) also bans crates, wherever in the tree of dependencies they turn up.

It reads the files of the types in READ that git tracks or would add, except docs/ (no crate may
use code from there) and deny.toml (it names the banned crates). A comment may name a forbidden
call; a string may not. Outside .rs and .toml files only a whole line that starts with // counts as
a comment.

What it can't see:
- other files, such as PowerShell (tools/pc/bench/tests/scans.tests.ps1 checks some of the rules
  there), shell scripts, HTML, CSS, JSON (npm's packages too), shaders, workflows and installers;
- what a crate on the list does inside, or a program Kairo starts: FFmpeg can open a URL;
- what a call is aimed at: whose window it changes, clicks in or sends a message to, or whether the
  file it writes to is a controller;
- a name, message or number that is put together or passed on in a variable, and a bare number
  where Windows has a name: PostMessageW(window, 0x100, ...) presses a key;
- a private file under another name or of another kind, such as a screenshot;
- what Kairo logs, what a web page loads other than through these calls, and whether a release is
  packed.
It catches a slip. It doesn't stop someone who means to get round it.
"""

import configparser
import json
import re
import subprocess
import sys
from collections import namedtuple
from pathlib import Path

HERE = Path(__file__).resolve().parent
READ = ('.rs', '.toml', '.cs', '.c', '.cc', '.cpp', '.h', '.hpp', '.rc', '.manifest',
        '.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs')
SKIP = ('docs/', 'deny.toml')
# These hand out Windows' or the C library's functions whatever house_rules.ini says.
RAW_CRATES = {'windows-sys', 'windows-link', 'windows-targets', 'winapi', 'ntapi', 'libc'}

Rule = namedtuple('Rule', 'why names patterns allowed_in regex')


def rule(why, names='', patterns=(), allowed_in=()):
    """`names` are found as whole words, also with Windows' prefixes K32, Gdi and Wow64 and its
    endings Ex, Numa, A, W and digits. `patterns` are regular expressions, for what isn't one
    word. `allowed_in` holds the files, and the folders/, that the rule spares."""
    names, patterns = names.split(), list(patterns)
    words = [r'\b(?:K32|Gdi|Wow64)?(?:%s)(?:Ex|Numa|A|W|\d)*\b' % '|'.join(names)] if names else []
    return Rule(why, names, patterns, tuple(allowed_in), re.compile('|'.join(words + patterns)))


def only_with(call, first):
    """A pattern for any mention of `call` other than a call with this first argument."""
    return r'\b%s\b(?!\s*\(\s*(?:\w+\s*::\s*)*(?:%s)\s*,)' % (call, first)


RULES = {
    # Calls that may ask for one thing only. An import may name them, but not rename them.
    'OpenProcess': rule(
        'Never 3: only as OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, ...)',
        patterns=[only_with('OpenProcess', 'PROCESS_QUERY_LIMITED_INFORMATION')]),
    'OpenThread': rule(
        'Never 3: only as OpenThread(THREAD_SUSPEND_RESUME, ...), to start our own child',
        patterns=[only_with('OpenThread', 'THREAD_SUSPEND_RESUME')]),
    'CreateToolhelp32Snapshot': rule(
        'Never 3: only with TH32CS_SNAPPROCESS or TH32CS_SNAPTHREAD, one at a time',
        patterns=[only_with('CreateToolhelp32Snapshot', 'TH32CS_SNAPPROCESS|TH32CS_SNAPTHREAD')]),
    'SetWinEventHook': rule(
        'Never 1: only with WINEVENT_OUTOFCONTEXT',
        patterns=[r'\bSetWinEventHook\b(?!\s*\([^;]*\bWINEVENT_OUTOFCONTEXT\b)']),

    # Ways round house_rules.ini.
    'foreign functions': rule(
        'declares functions, or brings in code, that these checks do not cover',
        'DllImport LibraryImport NativeLibrary',
        [r'\bextern\s*(?:[^\s{};]+\s*)?\{',    # extern "system" { ... }, not a callback's extern fn
         r'\blink\s*\(\s*\w+\s*=(?!=)',        # #[link(name = "user32", kind = "raw-dylib")]
         r'\blink\s*!', r'\blink\s+as\b',      # windows::core::link!, also under another name
         r'\binterface\s*\(\s*"', r'\bdefine_interface\s*!',  # a COM interface, written by hand
         r'\binclude\s*!', r'\bpath\s*=\s*"[^"]*\.\./docs/']),  # #[path = "../docs/x.rs"]
    'loading by name': rule(
        'loads a library, or looks up a function while running',
        'LoadLibrary LoadPackagedLibrary CoLoadLibrary GetProcAddress libloading'),
    'machine code': rule(
        'inline assembly, executable memory, or a cast that can make a function out of an address',
        r'transmute transmute_copy PAGE_EXECUTE\w*', [r'\b(?:global_|naked_)?asm\s*!']),
    'programs': rule(
        'starts a program, from a file that this rule does not list',
        'CreateProcess ShellExecute WinExec LoadModule SHCreateProcessAsUser ProcessStartInfo',
        [r'\bCommand\s*::\s*new\b', r'\bCommand\s+as\b', r'\bProcess\.Start\b'],
        allowed_in=[
            'crates/kairo-cli/tests/engine.rs',         # kairo-cli, the mock engine and cargo
            'crates/kairo-devrun/src/run.rs',           # the job
            'crates/kairo-devrun/src/spawn.rs',         # kairo-hello and the watcher
            'crates/kairo-devrun/tests/desktop/main.rs',  # kairo-devrun, itself and powercfg
            'crates/kairo-engine/tests/desktop.rs',     # Kairo's programs, PowerShell and cargo
            'crates/kairo-engine/tests/probe.rs',       # kairo-engine
            'crates/kairo-harness/src/compare_run.rs',  # PresentMon, FFmpeg, the beeps
            'crates/kairo-harness/src/corpus_run.rs',   # kairo-verify, and PowerShell in a test
            'crates/kairo-harness/src/engine_run.rs',   # kairo-engine, kairo-cli, kairo-verify
            'crates/kairo-harness/src/probe_run.rs',    # kairo-wgc-probe, and taskkill in a test
            'crates/kairo-harness/src/run.rs',          # the tone, FFmpeg, kairo-verify
            'crates/kairo-harness/src/testbed_run.rs',  # the testbed
            'crates/kairo-harness/tests/desktop.rs',    # kairo-harness
            'crates/kairo-verify/src/cli.rs',           # FFmpeg, here and below: dev-tools, tests
            'crates/kairo-verify/src/content_tests.rs',
            'crates/kairo-verify/src/corpus/build.rs',
            'crates/kairo-verify/src/corpus/ffprobe.rs',
            'crates/kairo-verify/src/decode/cli.rs',
            'crates/kairo-verify/src/synth.rs',
        ]),

    # What CLAUDE.md forbids.
    'other processes': rule(
        'Never 1: changes another process, or is an undocumented call that can',
        r'CreateRemoteThread RtlCreateUserThread QueueUserAPC SetThreadContext SuspendThread'
        r' WriteProcessMemory VirtualAllocEx VirtualProtectEx MinHook'
        r' (?:Nt|Zw|Ldr)[A-Z]\w*'),  # Windows' undocumented calls
    'hooks': rule(
        'Never 1: a hook, or a Vulkan layer, which Vulkan loads into every game',
        r'SetWindowsHook CallNextHook WH_KEYBOARD_LL WH_MOUSE_LL WINEVENT_INCONTEXT'
        r' ImplicitLayers VkLayer\w*'),
    'capture': rule(
        'Never 2: capture other than Windows.Graphics.Capture or Desktop Duplication',
        r'BitBlt StretchBlt MaskBlt PlgBlt TransparentBlt AlphaBlend GetPixel GetDIBits'  # GDI
        r' PrintWindow PW_RENDERFULLCONTENT WM_PRINT'                 # a window draws itself for us
        r' DwmRegisterThumbnail Dwm\w*SharedSurface'                  # the desktop's compositor
        r' Mag[A-Z]\w* DISPLAY_DEVICE_MIRRORING_DRIVER'               # magnifier, mirror drivers
        r' GetDisplaySurfaceData GetFrontBufferData'                  # older DirectX
        r' NvFBC\w* NvIFR\w* AMF\w*DisplayCapture'                   # NVIDIA's and AMD's own
        r' gdigrab vsrc_amf screen-capture-recorder'),                # FFmpeg's inputs
    'memory': rule(
        "Never 3: another process's memory, or a handle that can reach it",
        r'ReadProcessMemory Toolhelp32ReadProcessMemory VirtualQueryEx GetThreadContext Heap32\w*'
        r' GetProcessHandleFromHwnd PROCESS_ALL_ACCESS PROCESS_VM_\w+ PROCESS_CREATE_THREAD'
        r' PROCESS_DUP_HANDLE'),
    'module lists': rule(
        'Never 3: lists the modules of a process',
        r'EnumProcessModules Module32First Module32Next TH32CS_SNAPMODULE GetModuleFileNameEx'
        r' GetModuleBaseName GetModuleInformation GetMappedFileName EnumerateLoadedModules'
        r' SymEnumerateModules SymRefreshModuleList MainModule (?i:Get-Process)'),
    'debugging': rule(
        'Never 3: debugs another process',
        'DebugActiveProcess DebugBreakProcess WaitForDebugEvent ContinueDebugEvent DEBUG_PROCESS'
        ' DEBUG_ONLY_THIS_PROCESS SeDebugPrivilege SE_DEBUG_NAME'),
    # Background Raw Input and Xbox rumble are planned for v1.1 (docs/PLAN.md, M13), not before. CI
    # can't tell an Xbox controller from a PlayStation one, which Kairo may never write to.
    'input': rule(
        'Never 4: makes input, or reads it in the background',
        r'SendInput keybd_event mouse_event SendKeys BlockInput SetCursorPos SetPhysicalCursorPos'
        r' SetKeyboardState AttachThreadInput InjectTouchInput InitializeTouchInjection'
        r' InjectSyntheticPointerInput CreateSyntheticPointerDevice InputInjector'
        r' RIDEV_INPUTSINK RIDEV_EXINPUTSINK enigo rdev (?i:vigem|vjoy)\w*',
        # PostMessageW(window, WM_KEYDOWN, ...), but not a WM_KEYDOWN => that follows another call.
        [r'\b(?:Post|Send)\w*Message\w*\s*\([^;=]*?'
         r'\bWM_(?:SYS)?(?:KEY|CHAR|HOTKEY|[LRMX]BUTTON|MOUSE|INPUT|POINTER|TOUCH)\w*\b'
         r'(?!\s*(?:=>|\||if\b))']),
    'drivers, services and controllers': rule(
        'Never 4: a driver, a service, or a write to a controller',
        r'OpenSCManager CreateService StartService\w* SERVICE_KERNEL_DRIVER DeviceIoControl'
        r' DiInstall\w+ SetupDiCallClassInstaller UpdateDriverForPlugAndPlayDevices pnputil'
        r' HidD_Set\w+ SendOutputReport\w* SendFeatureReport\w* SendRawDeviceOutput'
        r' XInputSetState SetRumbleState SetVibration SendHapticFeedback\w*',
        [r'"sc(?:\.exe)?"']),
    'elevation': rule(
        'Never 4: elevation, or another account',
        r'(?i:runas|requireAdministrator|highestAvailable) AdjustTokenPrivileges LogonUser'
        r' ImpersonateLoggedOnUser SetThreadToken CreateProcessAsUser CreateProcessWithLogon'
        r' CreateProcessWithToken CoGetObject'
        r' MkParseDisplayName BindMoniker CoGetInstanceFrom(?:File|IStorage)',  # its relatives
        [r'(?i:(?:/rl|run_?level)[\W_]+highest)',  # a scheduled task with the highest privileges
         r'(?i:ui_?access)\W+true']),               # input to and from elevated programs

    # The workspace's own Cargo.toml only names versions: a crate uses one in its own Cargo.toml.
    'sockets': rule(
        'network code outside crates/kairo-net',
        r'TcpStream TcpListener TcpSocket UdpSocket ToSocketAddrs lookup_host'  # Rust, its crates
        r' reqwest hyper ureq isahc attohttpc (?:\w+_)?tungstenite socket2 sentry'
        r' (?:\w+_)?Networking(?:_\w+)? WSA[A-Z]\w* DnsQuery\w* WinHttp\w* Internet[A-Z]\w*'
        r' URLDownload\w* URLOpen\w* \w*XMLHTTP\w* HttpClient StreamSocket DatagramSocket'
        r' BackgroundDownloader'                                                # and Windows
        r' XMLHttpRequest WebSocket EventSource RTCPeerConnection sendBeacon axios'  # a web page
        r' curl wget bitsadmin certutil (?i:Invoke-RestMethod|iwr|irm)'
        r' (?i:Start-BitsTransfer|DownloadString|DownloadFile|WebClient|WebRequest)'
        r' (?i:TcpClient|UdpClient)',                           # programs, PowerShell and .NET
        # std::net and tokio::net, but not tokio's named pipes and Unix sockets, which stay local.
        [r'\b(?:std|tokio)\s*::\s*(?:\{[^;]*?\b)?net\b(?!\s*::\s*\{?\s*(?:windows|unix|Unix))',
         r'(?<!fn )(?<![\w.:])fetch\s*\(', r'\b(?:window|globalThis)\.fetch\b', r'\bSystem\.Net\b',
         r'\b(?:tcp|udp|rtp|rtsp|rtmps?|srt|ftp|wss?)://'],
        allowed_in=['crates/kairo-net/', 'Cargo.toml']),
}

IMPORT = re.compile(r'\buse\s[^;()]*;')
PINNED = re.compile(
    r'\b(?:OpenProcess|OpenThread|CreateToolhelp32Snapshot|SetWinEventHook)\b(?!\s+as\b)')

# What to look for to tell comments from code: a comment, or else a string or a character, because
# what looks like the start of a comment inside those isn't one.
TOKENS = {
    '.rs': re.compile(r'''
        (?P<comment> //[^\n]* | /\* )
        | \b[bc]?r(?P<hashes>\#*)" .*? "(?P=hashes)   # r#"..."#
        | "(?: \\. | [^"\\] )*"                       # "..."
        | '(?: \\.[^']* | [^\\'\n] )'                 # 'a' or '\n', and not the lifetime 'a
        ''', re.X | re.S),
    '.toml': re.compile(r'''
        (?P<comment> \#[^\n]* ) | "(?: \\. | [^"\\\n] )*" | '[^'\n]*'
        ''', re.X),
}
WHOLE_LINE = re.compile(r'(?P<comment>^[ \t]*//[^\n]*)', re.M)
BLOCK_MARK = re.compile(r'/\*|\*/')


def without_comments(path, text):
    """`text` with spaces in place of its comments, so that everything else stays where it was."""
    tokens = TOKENS.get(Path(path).suffix, WHOLE_LINE)
    code, at = [], 0
    while token := tokens.search(text, at):
        start, end = token.span()
        if token['comment'] == '/*':  # look for its end: block comments nest in Rust
            depth = 1
            while depth and (mark := BLOCK_MARK.search(text, end)):
                depth += 1 if mark[0] == '/*' else -1
                end = mark.end()
        blank = re.sub(r'\S', ' ', text[start:end])
        code += [text[at:start], blank if token['comment'] else text[start:end]]
        at = end
    return ''.join(code) + text[at:]


def broken_rules(path, text):
    """What breaks a rule in one file: (line number, the rule's name, the words that break it)."""
    code = without_comments(path, text)
    code = IMPORT.sub(lambda found: PINNED.sub('', found[0]), code)
    return sorted((code.count('\n', 0, found.start()) + 1, name, ' '.join(found[0].split()))
                  for name, rule in RULES.items() for found in rule.regex.finditer(code))


def check_files(texts):
    """Applies RULES to {path: text}. A file that a rule spares without need is an error too."""
    errors, spared = [], set()
    for path, text in texts.items():
        for line, name, words in broken_rules(path, text):
            if path.startswith(RULES[name].allowed_in):
                spared.add((name, path))
            else:
                errors.append(f'{path}:{line}: {words}: {RULES[name].why}')
    errors += [f'house_rules.py: the rule {name!r} lists {path}, which no longer needs it'
               for name, rule in RULES.items() for path in rule.allowed_in
               if path.endswith('.rs') and (name, path) not in spared]
    return errors


def read_lists(path=HERE / 'house_rules.ini'):
    """house_rules.ini as {section: names}."""
    lists = configparser.ConfigParser(allow_no_value=True, delimiters='=', interpolation=None)
    lists.optionxform = str  # keep capitals
    lists.read_string(path.read_text(encoding='utf-8'))
    return {section: set(lists[section]) for section in lists.sections()}


def cargo_says(metadata):
    """What house_rules.ini lists, out of `cargo metadata --no-deps`: {section: names}."""
    used = {'crates.io': set()}
    for package in metadata['packages']:
        features = used[package['name']] = set()
        for needed in package['dependencies']:  # of every kind (dev, build) and for every target
            if needed['source']:  # one of our own crates has none
                used['crates.io'].add(needed['name'])
            if needed['name'] == 'windows':
                features.update(needed['features'])
                # A [features] table can turn some on too: "windows/Win32_..." or "windows?/...".
                ours = re.compile(re.escape(needed['rename'] or 'windows') + r'\??/(.+)')
                features.update(ours.fullmatch(entry)[1] for entries in package['features'].values()
                                for entry in entries if ours.fullmatch(entry))
    return used


def compare(listed, used):
    """Every section of house_rules.ini has to match what cargo says, both ways."""
    errors = [f'house_rules.ini: [crates.io] may never list {crate}: it goes round the other lists'
              for crate in sorted(RAW_CRATES & listed.get('crates.io', set()))]
    for section in sorted(listed.keys() | used.keys()):
        here, there = listed.get(section, set()), used.get(section, set())
        errors += [f'house_rules.ini: [{section}] does not list {name}'
                   for name in sorted(there - here)]
        errors += [f'house_rules.ini: [{section}] no longer uses {name}'
                   for name in sorted(here - there)]
    return errors


def git_files(root, *which):
    # CLIP.MP4 is a clip too: on Linux, as in CI, git would tell capitals apart.
    listed = subprocess.run(['git', '-c', 'core.ignoreCase=true', 'ls-files', '-z', *which],
                            cwd=root, check=True, stdout=subprocess.PIPE).stdout.decode()
    return sorted(set(listed.split('\0')) - {''})


def private_files(root):
    return git_files(root, '--cached', '--ignored', '--exclude-per-directory=.gitignore')


def main(root):
    paths = [path for path in git_files(root, '--cached', '--others', '--exclude-standard')
             if path.lower().endswith(READ) and not path.startswith(SKIP)
             and (root / path).is_file()]
    metadata = json.loads(subprocess.run(
        ['cargo', 'metadata', '--no-deps', '--format-version', '1'],
        cwd=root, check=True, stdout=subprocess.PIPE).stdout)
    crates = {str(Path(package['manifest_path']).relative_to(root)) for package in metadata['packages']}
    read = {path for path in paths if path.endswith('/Cargo.toml')}

    errors = compare(read_lists(), cargo_says(metadata))
    errors += [f'{path}: this crate is outside the workspace, or in a folder that is not checked'
               for path in sorted(crates ^ read)]
    errors += check_files({path: (root / path).read_text(encoding='utf-8') for path in paths})
    errors += [f'{path}: a file of this kind must stay private (.gitignore)'
               for path in private_files(root)]
    for error in errors:
        print(error)
    print(f'House rules: {len(errors) or "none"} broken ({len(paths)} files, {len(crates)} crates)')
    return 1 if errors else 0


if __name__ == '__main__':
    sys.exit(main(HERE.parent.parent))
