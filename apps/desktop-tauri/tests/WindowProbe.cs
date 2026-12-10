using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class I1WindowProbe {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; public int Width { get { return Right - Left; } } public int Height { get { return Bottom - Top; } } }
    [StructLayout(LayoutKind.Sequential)] struct Point { public int X, Y; public Point(int x, int y) { X=x; Y=y; } }
    sealed class UnsafeTargetException : Exception { public UnsafeTargetException() : base("unsafe-target") { } }
    static bool inputStopped;
    delegate bool EnumCallback(IntPtr window, IntPtr data);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumCallback callback, IntPtr data);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr window, StringBuilder text, int count);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    public static void Initialize() { SetProcessDpiAwarenessContext(new IntPtr(-4)); }
    public static IntPtr Find(int pid, bool captions) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr window, IntPtr data) {
            uint owner; GetWindowThreadProcessId(window, out owner);
            if (owner != pid) return true;
            var title = new StringBuilder(256); GetWindowText(window, title, title.Capacity);
            if (title.ToString() == (captions ? "言川 · 实时字幕" : "言川 · 会议转写")) { found = window; return false; }
            return true;
        }, IntPtr.Zero);
        if (found == IntPtr.Zero) throw new Exception("Expected application window was not found");
        return found;
    }
    static Rect Bounds(IntPtr window) { Rect r; if (!GetWindowRect(window, out r)) throw new Exception("GetWindowRect failed"); return r; }
    static void UnsafeTarget() { inputStopped=true; throw new UnsafeTargetException(); }
    static void RequireForeground(int processId) {
        if (inputStopped) throw new UnsafeTargetException();
        uint owner; var foreground=GetForegroundWindow();
        GetWindowThreadProcessId(foreground,out owner);
        if (foreground==IntPtr.Zero || owner!=(uint)processId) UnsafeTarget();
    }
    static void RequireSafeTarget(IntPtr window, int processId, int x, int y) {
        RequireForeground(processId);
        var target=GetAncestor(WindowFromPoint(new Point(x,y)),2); // GA_ROOT
        uint owner; GetWindowThreadProcessId(target,out owner);
        if (target==IntPtr.Zero || target!=window || owner!=(uint)processId) UnsafeTarget();
    }
    static void Click(IntPtr window, int processId, int x, int y, bool twice) {
        RequireSafeTarget(window,processId,x,y);
        if (!SetCursorPos(x,y)) UnsafeTarget();
        Thread.Sleep(80);
        for (int i=0; i<(twice?2:1); i++) {
            RequireSafeTarget(window,processId,x,y);
            try { mouse_event(2,0,0,0,UIntPtr.Zero); }
            finally { mouse_event(4,0,0,0,UIntPtr.Zero); }
            Thread.Sleep(80);
        }
        Thread.Sleep(250);
    }
    static void Drag(IntPtr window, int processId, int x, int y, int dx, int dy) {
        RequireSafeTarget(window,processId,x,y);
        if (!SetCursorPos(x,y)) UnsafeTarget();
        Thread.Sleep(80);
        RequireSafeTarget(window,processId,x,y);
        try {
            mouse_event(2,0,0,0,UIntPtr.Zero); Thread.Sleep(120);
            for(int i=1;i<=8;i++) {
                RequireForeground(processId);
                if (!SetCursorPos(x+dx*i/8,y+dy*i/8)) UnsafeTarget();
                Thread.Sleep(35);
            }
        } finally { mouse_event(4,0,0,0,UIntPtr.Zero); }
        Thread.Sleep(200);
    }
    static void RestoreBounds(IntPtr window, Rect r) { ShowWindow(window,9); SetWindowPos(window,IntPtr.Zero,r.Left,r.Top,r.Width,r.Height,0x14); Thread.Sleep(150); }
    public static Dictionary<string,bool> MainChecks(IntPtr window, int processId) {
        SetForegroundWindow(window); ShowWindow(window,9); Thread.Sleep(150);
        var initial=Bounds(window); var scale=GetDpiForWindow(window)/96.0;
        var results=new Dictionary<string,bool>();
        var currentCheck="titlebar_double_click_maximize";
        try {
            Click(window,processId,initial.Left+(int)(190*scale), initial.Top+(int)(24*scale),true);
            results["titlebar_double_click_maximize"]=IsZoomed(window);
            currentCheck="titlebar_double_click_restore";
            var max=Bounds(window); Click(window,processId,max.Left+(int)(190*scale), max.Top+(int)(24*scale),true);
            results["titlebar_double_click_restore"]=!IsZoomed(window);
            RestoreBounds(window,initial);
            var r=Bounds(window);
            currentCheck="titlebar_minimize";
            Click(window,processId,r.Right-(int)(115*scale),r.Top+(int)(16*scale),false);
            results["titlebar_minimize"]=IsIconic(window);
            RestoreBounds(window,initial); SetForegroundWindow(window);
            // Leave room for all outward edge drags, including a maximized-size initial window.
            SetWindowPos(window,IntPtr.Zero,initial.Left+48,initial.Top+48,Math.Max((int)(1040*scale),initial.Width-96),Math.Max((int)(640*scale),initial.Height-96),0x14);
            Thread.Sleep(200); var test=Bounds(window);
            foreach(var edge in new[]{"North","NorthEast","East","SouthEast","South","SouthWest","West","NorthWest"}) {
                RestoreBounds(window,test); r=Bounds(window);
                bool west=edge.Contains("West"),east=edge.Contains("East"),north=edge.Contains("North"),south=edge.Contains("South");
                int x=west?r.Left+2:east?r.Right-2:r.Left+r.Width/2;
                int y=north?r.Top+2:south?r.Bottom-2:r.Top+r.Height/2;
                currentCheck="edge_"+edge;
                Drag(window,processId,x,y,west?-32:east?32:0,north?-32:south?32:0);
                var changed=Bounds(window);
                results["edge_"+edge]=(!west&&!east||Math.Abs(changed.Width-r.Width)>10)&&(!north&&!south||Math.Abs(changed.Height-r.Height)>10);
            }
            RestoreBounds(window,initial);
            currentCheck="titlebar_drag";
            r=Bounds(window); Drag(window,processId,r.Left+(int)(190*scale),r.Top+(int)(24*scale),20,20);
            var moved=Bounds(window); results["titlebar_drag"]=Math.Abs(moved.Left-r.Left)>10&&Math.Abs(moved.Top-r.Top)>10;
            RestoreBounds(window,initial);
        } catch (UnsafeTargetException) {
            results[currentCheck]=false;
            results["unsafe-target"]=false;
        }
        return results;
    }
    public static Dictionary<string,bool> CaptionChecks(IntPtr window, int processId) {
        SetForegroundWindow(window); var scale=GetDpiForWindow(window)/96.0; var r=Bounds(window);
        var results=new Dictionary<string,bool>();
        var currentCheck="caption_expanded_600";
        try {
            results["caption_normal_290"]=Math.Abs(r.Height-290*scale)<=3;
            Click(window,processId,r.Right-(int)(38*scale),r.Bottom-(int)(32*scale),false); Thread.Sleep(300);
            var expanded=Bounds(window); results["caption_expanded_600"]=Math.Abs(expanded.Height-600*scale)<=3;
            currentCheck="caption_collapsed_290";
            Click(window,processId,expanded.Right-(int)(38*scale),expanded.Bottom-(int)(32*scale),false); Thread.Sleep(300);
            r=Bounds(window); results["caption_collapsed_290"]=Math.Abs(r.Height-290*scale)<=3;
            currentCheck="caption_resize_handle";
            Drag(window,processId,r.Right-4,r.Bottom-4,40,40); var resized=Bounds(window);
            results["caption_resize_handle"]=resized.Width-r.Width>10&&resized.Height-r.Height>10;
            RestoreBounds(window,r);
            currentCheck="caption_close_hides";
            Click(window,processId,r.Right-(int)(38*scale),r.Top+(int)(20*scale),false);
            results["caption_close_hides"]=!IsWindowVisible(window);
        } catch (UnsafeTargetException) {
            results[currentCheck]=false;
            results["unsafe-target"]=false;
        }
        return results;
    }
}
