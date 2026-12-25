#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of house_rules.py, and of .gitignore's list of private files.

    python3 tools/ci/test_house_rules.py

EXAMPLES holds, for each rule, lines that it must catch and lines that must pass every rule. Each
name in a rule needs a line that only it catches, so deleting a rule or a name fails a test here.
"""

import contextlib
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

import house_rules
from house_rules import RULES, broken_rules, check_files, compare

ROOT = house_rules.HERE.parent.parent
RUST, TOML, UI = 'crates/x/src/lib.rs', 'crates/x/Cargo.toml', 'apps/ui/src/x.tsx'

EXAMPLES = {
    'OpenProcess': ('''
        let h = OpenProcess(PROCESS_VM_READ, false, pid)?;
        let h = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid)?;
        let h = OpenProcess(PROCESS_ACCESS_RIGHTS(0x1F0FFF), false, pid)?;
        let h = OpenProcess(PROCESS_SET_INFORMATION | PROCESS_TERMINATE, false, pid)?;
        let h = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid)?;
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION.union(more), false, pid)?;
        let h = OpenProcess(access, false, pid)?;
        let open = OpenProcess;
        use windows::Win32::System::Threading::{OpenProcess as open, OpenThread};
    ''', '''
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let h = Threading::OpenProcess(Threading::PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenThread};
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
    '''),
    'OpenThread': ('''
        let thread = OpenThread(THREAD_ALL_ACCESS, false, thread_id)?;
        let thread = OpenThread(THREAD_SUSPEND_RESUME | THREAD_SET_CONTEXT, false, thread_id)?;
    ''', '''
        let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, thread_id) }?;
    '''),
    'CreateToolhelp32Snapshot': ('''
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid)?;
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPALL, pid)?;
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS | TH32CS_SNAPHEAPLIST, pid)?;
        let snap = CreateToolhelp32Snapshot(CREATE_TOOLHELP_SNAPSHOT_FLAGS(8), pid)?;
    ''', '''
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }?;
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }?;
    '''),
    'SetWinEventHook': ('''
        SetWinEventHook(first, last, Some(module), Some(callback), 0, 0, 4);
    ''', '''
        SetWinEventHook(EVENT, EVENT, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    '''),
    'D3DKMT': ('''
        D3DKMTGetSharedPrimaryHandle(&mut screen);
        D3DKMTOutputDuplGetFrameInfo(&mut frame);
        D3DKMTSetProcessSchedulingPriorityClass(game, D3DKMT_SCHEDULINGPRIORITYCLASS_IDLE);
        D3DKMTEscape(&message);
        use windows::Wdk::Graphics::Direct3D::{D3DKMTCloseAdapter, D3DKMTOpenResource2};
    ''', '''
        use windows::Wdk::Graphics::Direct3D::{D3DKMT_OPENADAPTERFROMLUID, D3DKMTOpenAdapterFromLuid};
        let mut info = D3DKMT_QUERYADAPTERINFO { hAdapter: adapter, Type: KMTQAITYPE_WDDM_2_7_CAPS, ..info };
        if unsafe { D3DKMTQueryAdapterInfo(&mut info) }.is_ok() { unsafe { D3DKMTCloseAdapter(&close) }; }
    '''),
    'foreign functions': ('''
        unsafe extern "system" { fn MessageBeep(kind: u32) -> i32; }
        #[link(name = "user32", kind = "raw-dylib")]
        windows_link::link!("user32.dll" "system" fn MessageBeep(kind : u32) -> i32);
        use windows::core::{HRESULT, link as import};
        #[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
        windows_core::imp::define_interface!(IPolicyConfig, IPolicyConfig_Vtbl, 0xf8679f50);
        include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
        #[path = "../../../docs/research/prototypes/wincheck/src/hotkey.rs"] mod hotkey;
        wincheck = { path = "../../docs/research/prototypes/wincheck" }
        [DllImport("user32.dll")] static extern bool MessageBeep(uint kind);
        [LibraryImport("user32.dll")] static partial bool MessageBeep(uint kind);
        NativeLibrary.Load("user32.dll");
    ''', '''
        unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        pub lock: Option<unsafe extern "C" fn(*mut c_void)>,
        #[windows::core::implement(IActivateAudioInterfaceCompletionHandler)]
        #[path = "windows.rs"] mod platform;
        extern crate alloc;
        const SHADER: &str = include_str!("shader.hlsl");
    '''),
    'loading by name': ('''
        let module = LoadLibraryExW(w!("x.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        LoadPackagedLibrary(w!("x.dll"), None)?;
        CoLoadLibrary(w!("x.dll"), true)?;
        let f = GetProcAddress(module, s!("MessageBeep"));
        let library = libloading::Library::new("x.dll")?;
    ''', '''
        let module = unsafe { GetModuleHandleW(None) }?;
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)?;
    '''),
    'machine code': ('''
        core::arch::asm!("int3");
        core::arch::global_asm!("int3");
        core::arch::naked_asm!("int3");
        let f = transmute::<_, extern "system" fn()>(address);
        let f: extern "system" fn() = transmute_copy(&address);
        VirtualProtect(code, len, PAGE_EXECUTE_READWRITE, &mut old)?;
    ''', '''
        let bits = f32::from_bits(sample);
    '''),
    'programs': ('''
        Command::new("curl.exe").arg(url).status()?;
        use std::{io, process::{Child, Command as Program}};
        CreateProcessW(None, Some(line), None, None, false, flags, None, None, &startup, &mut info)?;
        ShellExecuteW(None, w!("open"), &exe, &args, None, SW_HIDE);
        WinExec(s!("notepad.exe"), 0);
        LoadModule(s!("notepad.exe"), block);
        SHCreateProcessAsUserW(&mut info)?;
        Process.Start("notepad.exe");
        var start = new ProcessStartInfo("notepad.exe");
    ''', '''
        Ok(Command::Version) => version(),
        fn run(command: &mut std::process::Command) -> io::Result<ExitStatus> {
        use std::os::windows::process::CommandExt;
        let own = std::process::id();
    '''),
    'other processes': ('''
        let h = CreateRemoteThreadEx(process, None, 0, Some(start), None, 0, None, None)?;
        RtlCreateUserThread(game, null, false, 0, 0, 0, start, arg, &mut thread, null);
        QueueUserAPC(Some(apc), thread, 0);
        QueueUserAPC2(Some(routine), game_thread, 0, QUEUE_USER_APC_FLAGS_SPECIAL_USER_APC);
        SetThreadContext(thread, &context)?;
        Wow64SetThreadContext(thread, &context)?;
        SuspendThread(game_thread);
        WriteProcessMemory(game, address, bytes, len, None)?;
        VirtualAllocEx(game, None, len, MEM_COMMIT, PAGE_READWRITE);
        VirtualAllocExNuma(game, None, len, MEM_COMMIT, PAGE_READWRITE, 0);
        VirtualProtectEx(game, address, len, PAGE_READONLY, &mut old)?;
        let hook = MinHook::create_hook(present as _, detour as _)?;
        NtCreateThreadEx(&mut thread, 0x1FFFFF, null(), process, start, arg, 0, 0, 0, 0, null_mut());
        ZwMapViewOfSection(section, game, &mut base);
        LdrLoadDll(null(), null(), &name, &mut module);
    ''', '''
        let worker = CreateThread(None, 0, Some(start), None, THREAD_CREATION_FLAGS(0), None)?;
        ResumeThread(thread);
        let view = MapViewOfFile(section, FILE_MAP_READ, 0, 0, 0);
    '''),
    'hooks': ('''
        let h = SetWindowsHookExW(WINDOWS_HOOK_ID(13), Some(proc), None, 0)?;
        let h = SetWindowsHookExA(WH_GETMESSAGE, Some(proc), Some(module), game_thread)?;
        CallNextHookEx(None, code, w, l)
        let kind = WH_KEYBOARD_LL;
        let kind = WH_MOUSE_LL;
        let flags = WINEVENT_INCONTEXT;
        registry.set_value(r"Software\\Khronos\\Vulkan\\ImplicitLayers", layer, 0u32)?;
        unsafe extern "system" fn create_instance(info: *const VkLayerInstanceCreateInfo) -> i32 {
    ''', '''
        RegisterHotKey(Some(hwnd), 1, MOD_ALT | MOD_NOREPEAT, u32::from(VK_F8.0))?;
    '''),
    'capture': ('''
        BitBlt(mem_dc, 0, 0, w, h, Some(screen_dc), 0, 0, SRCCOPY)?;
        StretchBlt(mem_dc, 0, 0, w, h, Some(screen_dc), 0, 0, sw, sh, SRCCOPY);
        MaskBlt(mem_dc, 0, 0, w, h, screen_dc, 0, 0, mask, 0, 0, 0)?;
        PlgBlt(mem_dc, &points, screen_dc, 0, 0, w, h, None, 0, 0)?;
        GdiTransparentBlt(mem_dc, 0, 0, w, h, screen_dc, 0, 0, w, h, 0);
        AlphaBlend(mem_dc, 0, 0, w, h, screen_dc, 0, 0, w, h, blend);
        let colour = GetPixel(screen_dc, x, y);
        GetDIBits(dc, bitmap, 0, h, Some(pixels), &mut info, DIB_RGB_COLORS);
        PrintWindow(game_hwnd, dc, PRINT_WINDOW_FLAGS(2))?;
        let flags = PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT);
        SendMessageW(game, WM_PRINT, Some(WPARAM(dc.0 as usize)), Some(LPARAM(PRF_CLIENT as isize)));
        let thumbnail = DwmRegisterThumbnail(own_window, game_window)?;
        DwmGetDxSharedSurface(hwnd, &mut handle);
        MagSetImageScalingCallback(hwnd, Some(callback));
        if device.StateFlags.contains(DISPLAY_DEVICE_MIRRORING_DRIVER) {
        output.GetDisplaySurfaceData1(&surface)?;
        device.GetFrontBufferData(0, &surface)?;
        let session = NvFBCCreateInstance(&mut functions);
        let session = NvIFRCreate(&mut parameters);
        let status = AMFCreateComponentDisplayCapture(&context, None, &mut component);
        let args = ["-f", "gdigrab", "-i", "desktop"];
        let graph = "vsrc_amf=framerate=60";
        let args = ["-f", "dshow", "-i", "video=screen-capture-recorder"];
    ''', '''
        let item = interop.CreateForWindow::<GraphicsCaptureItem>(hwnd)?;
        let duplication = output.DuplicateOutput1(&device, 0, &formats)?;
        let graph = "gfxcapture=hwnd=1"; let other = "ddagrab=output_idx=0";
        DrawTextW(dc, &mut text, &mut rect, DT_LEFT);
    '''),
    'memory': ('''
        ReadProcessMemory(game, address, buffer, len, None)?;
        Toolhelp32ReadProcessMemory(pid, address, buffer, len, None);
        VirtualQueryEx(game, address, &mut info, size);
        GetThreadContext(thread, &mut context)?;
        Heap32ListFirst(snapshot, &mut list)?;
        let process = GetProcessHandleFromHwnd(game_hwnd);
        DuplicateHandle(game, handle, own, &mut copy, PROCESS_ALL_ACCESS.0, false, options)?;
        let access = PROCESS_VM_OPERATION;
        let access = PROCESS_CREATE_THREAD;
        let access = PROCESS_DUP_HANDLE;
    ''', '''
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path, &mut len)?;
        GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size)?;
        SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, state, size)?;
    '''),
    'module lists': ('''
        EnumProcessModules(process, modules, size, &mut needed)?;
        K32EnumProcessModulesEx(game, &mut modules, size, &mut needed, LIST_MODULES_ALL);
        Module32FirstW(snapshot, &mut module)?;
        Module32NextW(snapshot, &mut module)?;
        let flags = TH32CS_SNAPMODULE32;
        let n = GetModuleFileNameExW(Some(process), None, &mut buf);
        let n = K32GetModuleBaseNameW(process, None, &mut buf);
        GetModuleInformation(process, module, &mut info, size)?;
        GetMappedFileNameW(process, address, &mut buf);
        EnumerateLoadedModulesW64(process, Some(callback), None)?;
        SymEnumerateModulesW64(process, Some(callback), None)?;
        SymRefreshModuleList(process)?;
        let script = "$game.MainModule.FileName";
        let script = "(get-process -Id 42).Modules";
    ''', '''
        let n = GetModuleFileNameW(None, &mut buffer);
    '''),
    'debugging': ('''
        DebugActiveProcess(pid)?;
        DebugBreakProcess(game)?;
        WaitForDebugEventEx(&mut event, 100)?;
        ContinueDebugEvent(pid, thread, DBG_CONTINUE)?;
        command.creation_flags(DEBUG_PROCESS.0);
        command.creation_flags(DEBUG_ONLY_THIS_PROCESS.0);
        let name = w!("SeDebugPrivilege");
        let name = SE_DEBUG_NAME;
    ''', '''
        MiniDumpWriteDump(child, child_pid, file, MiniDumpNormal, None, None, None)?;
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    '''),
    'input': ('''
        let sent = SendInput(&inputs, size_of::<INPUT>() as i32);
        keybd_event(0x77, 0, KEYEVENTF_KEYUP, 0);
        mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
        let script = "(New-Object -ComObject WScript.Shell).SendKeys('{F8}')";
        BlockInput(true)?;
        SetCursorPos(x, y)?;
        SetPhysicalCursorPos(x, y)?;
        SetKeyboardState(&state)?;
        AttachThreadInput(own, theirs, true);
        InjectTouchInput(&[touch])?;
        InitializeTouchInjection(1, TOUCH_FEEDBACK_NONE)?;
        InjectSyntheticPointerInput(device, &contacts)?;
        let pen = CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_NONE)?;
        let injector = InputInjector::TryCreate()?;
        let device = RAWINPUTDEVICE { dwFlags: RIDEV_INPUTSINK, ..device };
        let device = RAWINPUTDEVICE { dwFlags: RIDEV_EXINPUTSINK, ..device };
        enigo.key(Key::F9, Direction::Click)?;
        rdev::simulate(&EventType::KeyPress(Key::F9))?;
        let client = vigem_client::Client::connect()?;
        let pad = VJoyInterface::acquire(1)?;
        PostMessageW(Some(game), WM_KEYDOWN, w, l)?;
        PostMessageW(Some(game), if down { WM_SYSKEYDOWN } else { WM_SYSKEYUP }, w, l)?;
        PostThreadMessageW(game_thread, WM_CHAR, w, l)?;
        PostMessageW(Some(HWND_BROADCAST), WM_HOTKEY, w, l)?;
        SendMessageTimeoutW(game, WM_LBUTTONDOWN, w, l, SMTO_NORMAL, 100, None);
        SendNotifyMessageW(game, WM_MOUSEMOVE, w, l)?;
        SendMessageW(game, WM_INPUT, w, l);
        SendMessageW(game, WM_POINTERDOWN, w, l);
        SendMessageW(game, WM_TOUCH, w, l);
    ''', '''
        let down = unsafe { GetAsyncKeyState(i32::from(VK_F8.0)) } < 0;
        unsafe { GetLastInputInfo(&mut info) }.ok()?;
        WM_APP => PostMessageW(Some(own), WM_APP_SAVE, w, l)?, WM_KEYDOWN | WM_SYSKEYDOWN => on_key(w),
        WM_APP => PostMessageW(Some(own), WM_APP_SAVE, w, l)?, WM_KEYDOWN if focused => on_key(w),
        unsafe { PostQuitMessage(0) };
    '''),
    'drivers, services and controllers': ('''
        let manager = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS)?;
        let s = CreateServiceW(m, name, name, access, kind, start, err, path, None, None, None, None, None)?;
        StartServiceCtrlDispatcherW(&table)?;
        let kind = SERVICE_KERNEL_DRIVER;
        DeviceIoControl(device, code, None, 0, None, 0, None, None)?;
        DiInstallDriverW(None, w!("x.inf"), flags, None)?;
        SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&info))?;
        UpdateDriverForPlugAndPlayDevicesW(None, id, inf, flags, None)?;
        run(&["pnputil", "/add-driver", "x.inf", "/install"]);
        run(&["sc.exe", "create", "Kairo", "binPath=", path]);
        HidD_SetOutputReport(playstation_pad, report, 48);
        pad.SendOutputReportAsync(&report)?;
        pad.SendFeatureReportAsync(&report)?;
        pad.SendRawDeviceOutput(&report)?;
        XInputSetState(0, &vibration);
        pad.SetRumbleState(&rumble);
        pad.SetVibration(vibration)?;
        haptics.SendHapticFeedbackWithIntensity(&feedback, 0.5)?;
    ''', '''
        HidP_GetUsages(HidP_Input, page, None, usages, &mut len, data, report)?;
        HidD_GetAttributes(pad, &mut attributes);
        XInputGetState(0, &mut state);
    '''),
    'elevation': ('''
        ShellExecuteW(None, w!("runas"), &exe, &args, None, SW_HIDE);
        let level = ExecutionLevel::RequireAdministrator;
        let level = "highestAvailable";
        AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None)?;
        LogonUserW(name, None, password, LOGON32_LOGON_INTERACTIVE, provider, &mut token)?;
        ImpersonateLoggedOnUser(token)?;
        SetThreadToken(None, Some(token))?;
        CreateProcessAsUserW(Some(token), exe, None, None, None, false, flags, None, None, &s, &mut i)?;
        CreateProcessWithLogonW(name, None, password, flags, exe, None, flags, None, None, &s, &mut i)?;
        CreateProcessWithTokenW(token, flags, exe, None, flags, None, None, &s, &mut i)?;
        let task: IUnknown = CoGetObject(w!("Elevation:Administrator!new:{...}"), None)?;
        run(&["schtasks", "/create", "/tn", "Kairo", "/rl", "HIGHEST"]);
        principal.SetRunLevel(TASK_RUNLEVEL_HIGHEST)?;
        embed_manifest(new_manifest("Kairo").ui_access(true))?;
    ''', '''
        GetTokenInformation(token, TokenElevation, Some(buffer), size, &mut len)?;
        let manifest = "<requestedExecutionLevel level='asInvoker' uiAccess='false'/>";
    '''),
    'sockets': ('''
        use std::net::IpAddr;
        use std::{io, net};
        use tokio::net;
        let s = TcpStream::connect(addr).await?;
        let listener = TcpListener::bind(addr).await?;
        let s = TcpSocket::new_v4()?;
        let s = UdpSocket::bind(addr)?;
        fn connect(to: impl ToSocketAddrs) -> io::Result<Self> {
        let addresses = lookup_host("kairo.example:443").await?;
        let reply = kairo_net::reqwest::get(url).await?;
        let https = hyper::Client::new();
        let reply = ureq::get(url).call()?;
        let reply = isahc::get(url)?;
        let reply = attohttpc::get(url).send()?;
        let (socket, _) = tokio_tungstenite::connect_async(url).await?;
        let s = socket2::Socket::new(Domain::IPV4, Type::STREAM, None);
        let guard = sentry::init(options);
        use windows::Networking::Connectivity::NetworkInformation;
        "Win32_Networking_WinInet",
        WSAStartup(0x0202, &mut data);
        DnsQuery_W(name, DNS_TYPE_A, DNS_QUERY_STANDARD, None, &mut records, None);
        let session = WinHttpOpen(None, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0);
        let inet = InternetOpenW(w!("Kairo"), 0, None, None, 0);
        URLDownloadToFileW(None, url, file, 0, None)?;
        URLOpenBlockingStreamW(None, url, &mut stream, 0, None)?;
        let request: IXMLHTTPRequest2 = CoCreateInstance(&class, None, CLSCTX_ALL)?;
        use windows::Web::Http::HttpClient;
        let socket = StreamSocket::new()?;
        let socket = DatagramSocket::new()?;
        let downloader = BackgroundDownloader::new()?;
        const request = new XMLHttpRequest();
        const socket = new WebSocket(url);
        const events = new EventSource(url);
        const peer = new RTCPeerConnection();
        navigator.sendBeacon(url);
        const reply = await axios.get(url);
        const reply = await fetch(url);
        const reply = await window.fetch(url);
        const reply = await globalThis.fetch(url);
        run(&["curl.exe", "-o", file, url]);
        run(&["wget", url]);
        run(&["bitsadmin", "/transfer", "x", url, file]);
        run(&["certutil", "-urlcache", "-f", url, file]);
        let script = "Invoke-WebRequest $url -OutFile x";
        let script = "invoke-restmethod $url";
        let script = "iwr $url -OutFile x";
        let script = "irm $url";
        let script = "Start-BitsTransfer $url x";
        let script = "$web.DownloadString($url)";
        let script = "$web.DownloadFile($url, 'x')";
        let script = "(New-Object Net.WebClient).OpenRead($url)";
        let script = "(New-Object Net.Sockets.TCPClient).Connect($name, 443)";
        var client = new UdpClient(port);
        var request = WebRequest.Create(url);
        using System.Net.Security;
        let url = "tcp://127.0.0.1:47800";
        let url = "udp://127.0.0.1:47800";
        let url = "rtp://127.0.0.1:47800";
        let url = "rtsp://127.0.0.1:47800";
        let url = "rtmps://live.example/app";
        let url = "srt://127.0.0.1:47800";
        let url = "ftp://kairo.example";
        let url = "wss://kairo.example";
    ''', '''
        use std::os::unix::net::{UnixListener, UnixStream};
        use tokio::net::{UnixListener, UnixStream};
        use tokio::net::unix::pipe;
        use tokio::{net::windows::named_pipe::ClientOptions, sync::mpsc};
        fn fetch(&self, id: ClipId) -> Option<Clip> {
        let clip = self.fetch(id);
        let pipe = CreateNamedPipeW(name, PIPE_ACCESS_DUPLEX, mode, 1, 0, 0, 0, None);
        let home = "https://github.com/Maty3k/Kairo";
    '''),
}

# The same for a Cargo.toml.
MANIFESTS = '''
    reqwest = { workspace = true }
    reqwest.workspace = true
    [dependencies.reqwest]
    http = { package = "reqwest", version = "=0.13.1" }
    tungstenite = "=0.28.0"
    isahc = "=1.7.2"
    curl = "=0.4.49"
    sentry = "=0.46.0"
    socket2 = "=0.6.1"
    attohttpc = "=0.30.0"
'''


def lines(block):
    return [line.strip() for line in block.strip().splitlines()]


def names(text, path=RUST):
    return {name for _, name, _ in broken_rules(path, text)}


class Rules(unittest.TestCase):
    def test_every_rule_catches_its_lines_and_passes_the_others(self):
        self.assertEqual(EXAMPLES.keys(), RULES.keys())
        for name, (bad, good) in EXAMPLES.items():
            for line in lines(bad):
                self.assertIn(name, names(line), line)
            for line in lines(good):
                self.assertEqual(set(), names(line), line)
        for line in lines(MANIFESTS):
            self.assertIn('sockets', names(line, TOML), line)

    def test_every_name_is_needed(self):
        """Without any one of its names or patterns, a rule misses one of its lines."""
        for name, rule in RULES.items():
            for part in rule.names + rule.patterns:
                weaker = house_rules.rule('', ' '.join(n for n in rule.names if n != part),
                                          [p for p in rule.patterns if p != part] or ['(?!)'])
                missed = [line for line in lines(EXAMPLES[name][0]) if not weaker.regex.search(line)]
                self.assertTrue(missed, f'{name}: no line needs {part}')

    # X stands for a line of EXAMPLES, and | for a line break. Here X is in a comment, ...
    COMMENTS = {
        RUST: r'''
            // X
            /// X
            let a = 1; // X
            let a = "\\"; // X
            /* X */
            /* a /* b */ | X | */ let a = 1;
        ''',
        TOML: r'''
            # X
            a = 1 # X
        ''',
        UI: r'''
            // X
        '''}
    # ... and here X is code, whatever looks like a comment in front of it.
    CODE = {
        RUST: r'''
            /* a */ X /* b */
            /* a /* b */ c */ X
            // a | X
            // a \ | X
            let a = "//"; X
            let a = "/*"; X
            let a = "a | //"; X
            let a = "\"//"; X
            let a = "\\"; let b = "//"; X
            let a = r"\"; let b = "//"; X
            let a = r#""//"#; X
            let a = ['"', "//"]; X
            let a = ['\'','"', "//"]; X
            let a = ['\u{7f}','"', "//"]; X
            fn f<'a,'b>(a: &'a str, b: &'b str) {} X
        ''',
        TOML: r'''
            # a | X
            a = { b = "#", X
            a = { b = '#', X
            a = { b = "\\", c = "#", X
        ''',
        UI: r'''
            const a = "//"; X
        '''}

    def test_a_comment_neither_fails_nor_hides(self):
        calls = [(name, line) for name, (bad, _) in EXAMPLES.items() for line in lines(bad)]
        crates = [('sockets', line) for line in lines(MANIFESTS)]
        for path, found in ((RUST, calls), (UI, calls), (TOML, crates)):
            for name, line in found:
                for around in lines(self.COMMENTS[path]):
                    text = around.replace('|', '\n').replace('X', line)
                    self.assertEqual(set(), names(text, path), text)
                for around in lines(self.CODE[path]):
                    text = around.replace('|', '\n').replace('X', line)
                    self.assertIn(name, names(text, path), text)

    def test_a_call_split_over_lines(self):
        self.assertEqual(set(), names('''
            OpenProcess(
                // the least it can ask for
                PROCESS_QUERY_LIMITED_INFORMATION,
                false, pid)'''))
        self.assertEqual([(2, 'OpenProcess', 'OpenProcess')], broken_rules(RUST, '''
            OpenProcess(
                access, // PROCESS_QUERY_LIMITED_INFORMATION,
                false, pid)'''))
        self.assertIn('sockets', names('let s = std::\n    net::lookup();'))
        self.assertIn('foreign functions', names('unsafe extern "C"\n{\n}'))

    def test_a_string_is_code(self):
        self.assertIn('input', names('let f = find(b"SendInput\\0");'))
        self.assertIn('input', names('let script = r#"\n// [Win32]::SendInput(1)\n"#;'))

    def test_the_files_a_rule_spares(self):
        listed = {path: 'Command::new(exe)' for path in RULES['programs'].allowed_in}
        self.assertEqual([], check_files(listed))
        socket = 'let s = TcpStream::connect(addr)?;'
        self.assertEqual([], check_files({**listed, 'crates/kairo-net/src/lib.rs': socket}))
        # The workspace's Cargo.toml may name a version of a network crate; a crate's may not.
        self.assertEqual([], check_files({**listed, 'Cargo.toml': 'reqwest = "=0.13.1"'}))
        self.assertEqual(1, len(check_files({**listed, 'crates/x/Cargo.toml': 'reqwest = "=0.13.1"'})))
        for path in ('crates/kairo-network/src/lib.rs', 'crates/x/crates/kairo-net/src/lib.rs',
                     'apps/ui/src-tauri/src/main.rs'):
            self.assertEqual(1, len(check_files({**listed, path: socket})), path)
        # kairo-net may open sockets, and nothing else.
        self.assertEqual(1, len(check_files({**listed, 'crates/kairo-net/src/lib.rs': 'SendInput()'})))
        # A file that stopped starting programs must leave the list.
        listed[RULES['programs'].allowed_in[0]] = '// Command::new(exe)'
        self.assertIn('no longer needs it', check_files(listed)[0])


class Lists(unittest.TestCase):
    def cargo_says(self, manifest):
        """What cargo reports about a workspace that holds one crate with this Cargo.toml."""
        with tempfile.TemporaryDirectory() as folder:
            write(folder, {
                'a/src/lib.rs': '',
                'a/Cargo.toml': '[package]\nname = "a"\nversion = "0.0.0"\nedition = "2024"\n' + manifest,
                'Cargo.toml': '''
                    [workspace]
                    members = ["a"]
                    resolver = "3"
                    [workspace.dependencies]
                    windows = { version = "=0.62.2", features = ["Win32_System_Com"] }
                '''})
            return house_rules.cargo_says(json.loads(subprocess.run(
                ['cargo', 'metadata', '--no-deps', '--format-version', '1',
                 '--manifest-path', f'{folder}/Cargo.toml'],
                cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout))

    def test_every_feature_counts(self):
        used = self.cargo_says('''
            [features]
            more = ["win?/Win32_System_Services"]
            [dependencies.windows]
            version = "=0.62.2"
            features = ["Win32_Foundation"]
            [build-dependencies]
            windows = { version = "=0.62.2", features = ["Win32_System_Registry"] }
            [target.'cfg(windows)'.dependencies]
            win = { package = "windows", version = "=0.62.2", optional = true, features = ["Web_Http"] }
            [target.'cfg(not(windows))'.dev-dependencies]
            windows = { workspace = true, features = ["Win32_UI_Shell"] }
        ''')
        self.assertEqual({'crates.io': {'windows'},
                          'a': {'Win32_Foundation', 'Win32_System_Registry', 'Web_Http', 'Win32_UI_Shell',
                                'Win32_System_Services', 'Win32_System_Com'}}, used)

    def test_every_crate_counts(self):
        used = self.cargo_says('''
            [dependencies]
            winapi = "1"
            [dev-dependencies]
            minreq = "1"
            [build-dependencies]
            cc = "1"
            [target.'cfg(windows)'.dependencies]
            http = { package = "quinn", version = "1", optional = true }
        ''')
        self.assertEqual({'crates.io': {'winapi', 'minreq', 'cc', 'quinn'}, 'a': set()}, used)

    def test_the_lists_match_both_ways(self):
        lists = {'crates.io': {'windows'}, 'a': {'Win32_Foundation'}}
        self.assertEqual([], compare(lists, {**lists, 'b': set()}))
        for used, error in (
                ({**lists, 'a': {'Win32_Foundation', 'Web_Http'}}, '[a] does not list Web_Http'),
                ({**lists, 'b': {'Web_Http'}}, '[b] does not list Web_Http'),
                ({**lists, 'crates.io': {'windows', 'minreq'}}, '[crates.io] does not list minreq'),
                ({**lists, 'a': set()}, '[a] no longer uses Win32_Foundation'),
                ({'crates.io': {'windows'}}, '[a] no longer uses Win32_Foundation')):
            self.assertEqual([f'house_rules.ini: {error}'], compare(lists, used))

    def test_raw_crates_may_not_be_listed(self):
        for crate in ('windows-sys', 'windows-link', 'windows-targets', 'winapi', 'ntapi', 'libc'):
            lists = {'crates.io': {crate}}
            self.assertIn(f'may never list {crate}', compare(lists, lists)[0])


def write(folder, files):
    for path, text in files.items():
        Path(folder, path).parent.mkdir(parents=True, exist_ok=True)
        Path(folder, path).write_text(text, encoding='utf-8')


class Repository(unittest.TestCase):
    def test_this_repository_passes(self):
        self.assertEqual(0, house_rules.main(ROOT))

    READ = '.c .cc .cjs .cpp .cs .cts .h .hpp .js .jsx .manifest .mjs .mts .rc .rs .toml .ts .tsx'

    def test_a_repository_that_breaks_every_check(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            package = '[package]\nname = "%s"\nversion = "0.0.0"\nedition = "2024"\n'
            write(root, {
                'rust-toolchain.toml': (ROOT / 'rust-toolchain.toml').read_text(encoding='utf-8'),
                'Cargo.toml': '[workspace]\nmembers = ["a", "docs/b"]\nresolver = "3"\n',
                'a/Cargo.toml': package % 'a' + '[dependencies]\nminreq = "1"\n',
                'a/src/lib.rs': '\nSendInput();',
                **{f'a/x{suffix}': 'SendInput();' for suffix in self.READ.split()},
                'docs/b/Cargo.toml': package % 'b',
                'docs/b/src/lib.rs': 'SendInput();',
                'c/Cargo.toml': package % 'c',
                '.gitignore': '*.mp4\n*.wav\n!/a/sound.wav\n',
                'a/sound.wav': '', 'a/clip.mp4': '', 'mic.wav': '', 'deny.toml': 'a = "SendInput"',
                'a/x.md': 'SendInput();', 'a/deleted.rs': 'SendInput();',
                'b/REPLAY.MP4': '', 'b/APP.RC': 'SendInput();'})
            for command in ('init -q -b main', 'config core.ignoreCase false', 'add -f .'):
                subprocess.run(['git', *command.split()], cwd=root, check=True)
            write(root, {'a/src/new.rs': 'SendInput();', 'untracked.mp4': ''})
            (root / 'a/deleted.rs').unlink()
            with contextlib.redirect_stdout(io.StringIO()) as printed:
                self.assertEqual(1, house_rules.main(root))
        said = [line for line in lines(printed.getvalue()) if 'no longer' not in line]
        self.assertEqual([
            'house_rules.ini: [crates.io] does not list minreq',
            'c/Cargo.toml: this crate is outside the workspace, or in a folder that is not checked',
            'docs/b/Cargo.toml: this crate is outside the workspace, or in a folder that is not checked',
            f'a/src/lib.rs:2: SendInput: {RULES["input"].why}',
            f'a/src/new.rs:1: SendInput: {RULES["input"].why}',
            *(f'a/x{suffix}:1: SendInput: {RULES["input"].why}' for suffix in self.READ.split()),
            f'b/APP.RC:1: SendInput: {RULES["input"].why}',
            'a/clip.mp4: a file of this kind must stay private (.gitignore)',
            'b/REPLAY.MP4: a file of this kind must stay private (.gitignore)',
            'mic.wav: a file of this kind must stay private (.gitignore)',
        ], said[:-1])

    # One name for each line of .gitignore.
    PRIVATE = '''
        .idea/workspace.xml .dogfood/notes.md .private/notes.md target/debug/x.d __pycache__/x.pyc
        clip.mp4 clip.m4v clip.mov capture.mkv clip.webm clip.avi mic.wav cue.mp3 mic.m4a mic.aac
        mic.ac3 mic.flac mic.ogg mic.opus mic.pcm x.h264 x.h265 x.hevc x.av1 x.ivf x.yuv x.nv12 x.y4m
        raw.csv stats.jsonl devrun.log testbed.err check.out crash.dmp crash.mdmp trace.etl
        system.evtx net.pcap net.pcapng library.db kairo-report.zip
        ssh.key server.pem kairo.pfx kairo.p12 apple.p8 kairo.snk putty.ppk kairo.cer kairo.crt
        id_rsa id_ecdsa id_ed25519 id_ed25519.pub kairo_pc .env .env.local
        bootstrap-report.json watch.json displays.json monitors.json env.json bench.json harness.json
        harness-displays.json corpus-report.json verify.json verify.txt pre.json ready.json
        expect.json last-build.json next.json m0-1.result.json good.report.json bench-1.decision.json
        good.expect.json amd-diff/key before.json after-driver.json diff-driver.txt logs/run.log
    '''
    PUBLIC = '''
        package.json tsconfig.json tauri.conf.json manifest.json tools/mac/jobs/hello.json
        crates/x/tests/trace.txt src/key.rs src/env.rs icon.png docs/results.md src/logs/mod.rs
        Cargo.lock crates/x/src/target.rs
    '''

    def test_gitignore_knows_the_private_files(self):
        private, public = self.PRIVATE.split(), self.PUBLIC.split()
        ignored = subprocess.run(
            ['git', '-c', 'core.excludesFile=/dev/null', 'check-ignore', '--no-index', '--stdin'],
            cwd=ROOT, input='\n'.join(private + public), stdout=subprocess.PIPE, text=True).stdout
        self.assertEqual(private, ignored.split())


if __name__ == '__main__':
    unittest.main()
