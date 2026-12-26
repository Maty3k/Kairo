$ErrorActionPreference = 'Continue'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class W {
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L, T, Rt, B; }
  [StructLayout(LayoutKind.Sequential)] public struct MI { public int cb; public R m; public R w; public uint f; }
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern IntPtr MonitorFromWindow(IntPtr h, uint f);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern bool GetMonitorInfoW(IntPtr m, ref MI i);
  [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetWindowLongPtrW(IntPtr h, int i);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  public delegate bool P(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(P p, IntPtr l);
  public static List<IntPtr> All() { var a = new List<IntPtr>(); EnumWindows((h, l) => { if (IsWindowVisible(h)) a.Add(h); return true; }, IntPtr.Zero); return a; }
  public static string Facts(IntPtr h) {
    if (h == IntPtr.Zero) return "no window in front";
    uint p; GetWindowThreadProcessId(h, out p); R r; GetWindowRect(h, out r);
    var i = new MI(); i.cb = Marshal.SizeOf(typeof(MI)); GetMonitorInfoW(MonitorFromWindow(h, 0), ref i);
    var c = new StringBuilder(64); GetClassNameW(h, c, 64);
    long st = GetWindowLongPtrW(h, -16).ToInt64(); bool cap = (st & 0xC00000) == 0xC00000; bool z = IsZoomed(h);
    bool covers = r.L <= i.m.L && r.T <= i.m.T && r.Rt >= i.m.Rt && r.B >= i.m.B;
    string cs = c.ToString(); bool shell = cs == "Progman" || cs == "WorkerW" || cs == "Shell_TrayWnd" || cs == "Shell_SecondaryTrayWnd";
    string n = "?"; try { n = System.Diagnostics.Process.GetProcessById((int)p).ProcessName; } catch {}
    return String.Format("{0} class={1} rect=({2},{3},{4},{5}) monitor=({6},{7},{8},{9}) zoomed={10} caption={11} FULLSCREEN={12}", n, cs, r.L, r.T, r.Rt, r.B, i.m.L, i.m.T, i.m.Rt, i.m.B, z, cap, !shell && !(z && cap) && covers);
  }
}
'@
function Look($what) { "LOOK ${what}: " + [W]::Facts([W]::GetForegroundWindow()) }
Look 'in front'
[W]::All() | ForEach-Object { '   visible: ' + [W]::Facts($_) }
