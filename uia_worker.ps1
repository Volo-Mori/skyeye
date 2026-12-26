# Ultra-fast compiled C# Windows UI Automation (UIA) worker for SkyEye v4.
# - Compiled C# loop (5-10x faster than PowerShell foreach over COM objects)
# - True zero-mouse InvokePattern / ExpandCollapsePattern / SelectionItemPattern / ValuePattern
# - Built-in EnumWindows (list_windows) & title-substring hwnd lookup for background targeting
# - Compact JSON lines over stdin/stdout

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes

$csCode = @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows;
using System.Windows.Automation;

public class FastUIA {
    [DllImport("user32.dll")]
    public static extern IntPtr GetForegroundWindow();

    private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);
    [DllImport("user32.dll")]
    private static extern int GetWindowTextLength(IntPtr hWnd);
    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    private static readonly Condition QueryCond;
    private static readonly CacheRequest FastCache;

    static FastUIA() {
        var types = new ControlType[] {
            ControlType.Button, ControlType.MenuItem, ControlType.TabItem,
            ControlType.ListItem, ControlType.TreeItem, ControlType.Hyperlink,
            ControlType.Edit, ControlType.ComboBox, ControlType.CheckBox,
            ControlType.RadioButton, ControlType.SplitButton, ControlType.DataItem
        };
        var orList = new Condition[types.Length];
        for (int i = 0; i < types.Length; i++) {
            orList[i] = new PropertyCondition(AutomationElement.ControlTypeProperty, types[i]);
        }
        QueryCond = new AndCondition(
            new OrCondition(orList),
            new PropertyCondition(AutomationElement.IsOffscreenProperty, false),
            new PropertyCondition(AutomationElement.IsEnabledProperty, true)
        );

        // Batch-fetch element properties in ONE cross-process COM call per element
        FastCache = new CacheRequest();
        FastCache.Add(AutomationElement.NameProperty);
        FastCache.Add(AutomationElement.ControlTypeProperty);
        FastCache.Add(AutomationElement.BoundingRectangleProperty);
        FastCache.Add(AutomationElement.IsPasswordProperty);
        FastCache.TreeScope = TreeScope.Element;
    }

    private static string Esc(string s) {
        if (string.IsNullOrEmpty(s)) return "";
        return s.Replace("\\", "\\\\").Replace("\"", "\\\"").Replace("\r", " ").Replace("\n", " ");
    }

    public static string ListWindowsJson() {
        var sb = new StringBuilder(2048);
        sb.Append("{\"ok\":true,\"windows\":[");
        int count = 0;
        EnumWindows((hWnd, lParam) => {
            if (!IsWindowVisible(hWnd)) return true;
            int len = GetWindowTextLength(hWnd);
            if (len <= 0) return true;
            var tsb = new StringBuilder(len + 1);
            GetWindowText(hWnd, tsb, tsb.Capacity);
            string title = tsb.ToString();
            if (string.IsNullOrWhiteSpace(title)) return true;
            uint pid;
            GetWindowThreadProcessId(hWnd, out pid);
            if (count > 0) sb.Append(',');
            count++;
            sb.Append("{\"hwnd\":").Append(hWnd.ToInt64())
              .Append(",\"pid\":").Append(pid)
              .Append(",\"title\":\"").Append(Esc(title)).Append("\"}");
            return true;
        }, IntPtr.Zero);
        sb.Append("],\"count\":").Append(count).Append('}');
        return sb.ToString();
    }

    public static IntPtr FindHwndByTitle(string titleSub) {
        if (string.IsNullOrWhiteSpace(titleSub)) return IntPtr.Zero;
        string needle = titleSub.ToLowerInvariant();
        IntPtr match = IntPtr.Zero;
        EnumWindows((hWnd, lParam) => {
            if (!IsWindowVisible(hWnd)) return true;
            int len = GetWindowTextLength(hWnd);
            if (len <= 0) return true;
            var tsb = new StringBuilder(len + 1);
            GetWindowText(hWnd, tsb, tsb.Capacity);
            string title = tsb.ToString().ToLowerInvariant();
            if (title.Contains(needle)) {
                match = hWnd;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return match;
    }

    public static AutomationElement GetRoot(long hwnd, string windowTitle) {
        if (hwnd > 0) {
            try { return AutomationElement.FromHandle(new IntPtr(hwnd)); } catch {}
        }
        if (!string.IsNullOrWhiteSpace(windowTitle)) {
            IntPtr found = FindHwndByTitle(windowTitle);
            if (found != IntPtr.Zero) {
                try { return AutomationElement.FromHandle(found); } catch {}
            }
        }
        IntPtr fg = GetForegroundWindow();
        if (fg != IntPtr.Zero) {
            try { return AutomationElement.FromHandle(fg); } catch {}
        }
        return AutomationElement.RootElement;
    }

    public static string TreeJson(long hwnd, string windowTitle, int maxItems) {
        try {
            var root = GetRoot(hwnd, windowTitle);
            string title = "";
            try { title = root.Current.Name ?? ""; } catch {}

            AutomationElementCollection found;
            using (FastCache.Activate()) {
                found = root.FindAll(TreeScope.Descendants, QueryCond);
            }
            var sb = new StringBuilder(2048);
            sb.Append("{\"ok\":true,\"window\":\"").Append(Esc(title)).Append("\",\"items\":[");
            int count = 0;
            for (int i = 0; i < found.Count && count < maxItems; i++) {
                try {
                    var el = found[i];
                    var cur = el.Cached;
                    string name = cur.Name;
                    if (string.IsNullOrWhiteSpace(name)) continue;
                    Rect r = cur.BoundingRectangle;
                    if (r.IsEmpty || r.Width < 4 || r.Height < 4) continue;
                    int cx = (int)Math.Round(r.Left + r.Width * 0.5);
                    int cy = (int)Math.Round(r.Top + r.Height * 0.5);
                    string t = cur.ControlType.ProgrammaticName;
                    if (t.StartsWith("ControlType.")) t = t.Substring(12);
                    bool isPw = cur.IsPassword;
                    if (count > 0) sb.Append(',');
                    count++;
                    sb.Append("{\"id\":").Append(count)
                      .Append(",\"type\":\"").Append(Esc(t))
                      .Append("\",\"name\":\"").Append(Esc(name))
                      .Append("\",\"x\":").Append(cx)
                      .Append(",\"y\":").Append(cy)
                      .Append(",\"w\":").Append((int)Math.Round(r.Width))
                      .Append(",\"h\":").Append((int)Math.Round(r.Height));
                    if (isPw) sb.Append(",\"password\":true");
                    sb.Append('}');
                } catch {}
            }
            sb.Append("],\"count\":").Append(count).Append('}');
            return sb.ToString();
        } catch (Exception ex) {
            return "{\"ok\":false,\"error\":\"" + Esc(ex.Message) + "\"}";
        }
    }

    private static AutomationElement FindEl(long hwnd, string windowTitle, string target, bool exact, string typeFilter, out string winTitle, out string matchedName, out int cx, out int cy) {
        winTitle = ""; matchedName = ""; cx = 0; cy = 0;
        var root = GetRoot(hwnd, windowTitle);
        try { winTitle = root.Current.Name ?? ""; } catch {}
        AutomationElementCollection found;
        using (FastCache.Activate()) {
            found = root.FindAll(TreeScope.Descendants, QueryCond);
        }
        string needle = target.ToLowerInvariant();
        string tf = string.IsNullOrWhiteSpace(typeFilter) ? "" : typeFilter.ToLowerInvariant();
        AutomationElement best = null;
        string bestName = "";
        int bx = 0, by = 0;

        for (int i = 0; i < found.Count; i++) {
            try {
                var el = found[i];
                var cur = el.Cached;
                string name = cur.Name;
                if (string.IsNullOrWhiteSpace(name)) continue;
                if (tf.Length > 0) {
                    string ct = cur.ControlType.ProgrammaticName;
                    if (ct.StartsWith("ControlType.")) ct = ct.Substring(12);
                    if (ct.ToLowerInvariant() != tf) continue;
                }
                Rect r = cur.BoundingRectangle;
                if (r.IsEmpty || r.Width < 4 || r.Height < 4) continue;
                string low = name.ToLowerInvariant();
                if (low == needle) {
                    matchedName = name;
                    cx = (int)Math.Round(r.Left + r.Width * 0.5);
                    cy = (int)Math.Round(r.Top + r.Height * 0.5);
                    return el;
                }
                if (!exact && best == null && low.Contains(needle)) {
                    best = el;
                    bestName = name;
                    bx = (int)Math.Round(r.Left + r.Width * 0.5);
                    by = (int)Math.Round(r.Top + r.Height * 0.5);
                }
            } catch {}
        }
        if (best != null) {
            matchedName = bestName; cx = bx; cy = by;
            return best;
        }
        return null;
    }

    public static string FindJson(long hwnd, string windowTitle, string target, bool exact, string typeFilter) {
        try {
            string win, name; int cx, cy;
            var el = FindEl(hwnd, windowTitle, target, exact, typeFilter, out win, out name, out cx, out cy);
            if (el == null) {
                return "{\"ok\":false,\"window\":\"" + Esc(win) + "\",\"error\":\"not found: " + Esc(target) + "\"}";
            }
            return "{\"ok\":true,\"window\":\"" + Esc(win) + "\",\"match\":{\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}}";
        } catch (Exception ex) {
            return "{\"ok\":false,\"error\":\"" + Esc(ex.Message) + "\"}";
        }
    }

    public static string InvokeJson(long hwnd, string windowTitle, string target, bool exact, string typeFilter) {
        try {
            string win, name; int cx, cy;
            var el = FindEl(hwnd, windowTitle, target, exact, typeFilter, out win, out name, out cx, out cy);
            if (el == null) {
                return "{\"ok\":false,\"found\":false,\"window\":\"" + Esc(win) + "\",\"error\":\"not found: " + Esc(target) + "\"}";
            }
            object pat;
            if (el.TryGetCurrentPattern(InvokePattern.Pattern, out pat)) {
                ((InvokePattern)pat).Invoke();
                return "{\"ok\":true,\"found\":true,\"invoked\":true,\"method\":\"Invoke\",\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
            }
            if (el.TryGetCurrentPattern(ExpandCollapsePattern.Pattern, out pat)) {
                ((ExpandCollapsePattern)pat).Expand();
                return "{\"ok\":true,\"found\":true,\"invoked\":true,\"method\":\"Expand\",\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
            }
            if (el.TryGetCurrentPattern(SelectionItemPattern.Pattern, out pat)) {
                ((SelectionItemPattern)pat).Select();
                return "{\"ok\":true,\"found\":true,\"invoked\":true,\"method\":\"Select\",\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
            }
            return "{\"ok\":true,\"found\":true,\"invoked\":false,\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
        } catch (Exception ex) {
            return "{\"ok\":false,\"found\":false,\"error\":\"" + Esc(ex.Message) + "\"}";
        }
    }

    public static string SetValueJson(long hwnd, string windowTitle, string target, string value, bool exact, string typeFilter) {
        try {
            string win, name; int cx, cy;
            var el = FindEl(hwnd, windowTitle, target, exact, typeFilter, out win, out name, out cx, out cy);
            if (el == null) {
                return "{\"ok\":false,\"found\":false,\"error\":\"not found: " + Esc(target) + "\"}";
            }
            object pat;
            if (el.TryGetCurrentPattern(ValuePattern.Pattern, out pat)) {
                ((ValuePattern)pat).SetValue(value);
                return "{\"ok\":true,\"found\":true,\"set\":true,\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
            }
            return "{\"ok\":true,\"found\":true,\"set\":false,\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
        } catch (Exception ex) {
            return "{\"ok\":false,\"found\":false,\"error\":\"" + Esc(ex.Message) + "\"}";
        }
    }
}
"@

Add-Type -TypeDefinition $csCode -ReferencedAssemblies UIAutomationClient, UIAutomationTypes, WindowsBase

$null = [FastUIA]::GetForegroundWindow()

Write-Output '{"ok":true,"ready":true,"engine":"csharp-v4"}'
[Console]::Out.Flush()

while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    $line = $line.Trim()
    if (-not $line) { continue }
    try {
        $req = $line | ConvertFrom-Json
        $cmd = [string]$req.cmd
        if ($cmd -eq "quit") {
            Write-Output '{"ok":true,"quitting":true}'
            [Console]::Out.Flush()
            break
        } elseif ($cmd -eq "windows") {
            Write-Output ([FastUIA]::ListWindowsJson())
            [Console]::Out.Flush()
        } elseif ($cmd -eq "tree") {
            $hwnd = if ($req.hwnd) { [long]$req.hwnd } else { 0 }
            $win = if ($req.window) { [string]$req.window } else { "" }
            $max = if ($req.max) { [int]$req.max } else { 120 }
            Write-Output ([FastUIA]::TreeJson($hwnd, $win, $max))
            [Console]::Out.Flush()
        } elseif ($cmd -eq "find") {
            $hwnd = if ($req.hwnd) { [long]$req.hwnd } else { 0 }
            $win = if ($req.window) { [string]$req.window } else { "" }
            $exact = if ($req.exact) { [bool]$req.exact } else { $false }
            $tf = if ($req.type) { [string]$req.type } else { "" }
            Write-Output ([FastUIA]::FindJson($hwnd, $win, [string]$req.name, $exact, $tf))
            [Console]::Out.Flush()
        } elseif ($cmd -eq "invoke") {
            $hwnd = if ($req.hwnd) { [long]$req.hwnd } else { 0 }
            $win = if ($req.window) { [string]$req.window } else { "" }
            $exact = if ($req.exact) { [bool]$req.exact } else { $false }
            $tf = if ($req.type) { [string]$req.type } else { "" }
            Write-Output ([FastUIA]::InvokeJson($hwnd, $win, [string]$req.name, $exact, $tf))
            [Console]::Out.Flush()
        } elseif ($cmd -eq "set_value") {
            $hwnd = if ($req.hwnd) { [long]$req.hwnd } else { 0 }
            $win = if ($req.window) { [string]$req.window } else { "" }
            $exact = if ($req.exact) { [bool]$req.exact } else { $false }
            $tf = if ($req.type) { [string]$req.type } else { "" }
            Write-Output ([FastUIA]::SetValueJson($hwnd, $win, [string]$req.name, [string]$req.value, $exact, $tf))
            [Console]::Out.Flush()
        } else {
            Write-Output '{"ok":false,"error":"unknown cmd"}'
            [Console]::Out.Flush()
        }
    } catch {
        $msg = $_.Exception.Message.Replace('\','\\').Replace('"','\"')
        Write-Output ("{""ok"":false,""error"":""$msg""}")
        [Console]::Out.Flush()
    }
}
