using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Windows;
using System.Windows.Automation;

// SkyEye v1.0.0 standalone FastUIA worker — compiled directly via built-in csc.exe (zero PowerShell host!).
// Features: CacheRequest batch-fetch, in-worker element handle cache, EnumWindows, role/type filter, IsPassword flag.
class Program {
    [DllImport("user32.dll")]
    static extern IntPtr GetForegroundWindow();

    delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")]
    static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")]
    static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);
    [DllImport("user32.dll")]
    static extern int GetWindowTextLength(IntPtr hWnd);
    [DllImport("user32.dll")]
    static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    static readonly Condition QueryCond;
    static readonly CacheRequest FastCache;
    static readonly Dictionary<string, AutomationElement> HandleCache = new Dictionary<string, AutomationElement>();
    static int TreeGen = 0;
    const int MAX_HANDLE_CACHE = 256;

    static Program() {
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

        FastCache = new CacheRequest();
        FastCache.Add(AutomationElement.NameProperty);
        FastCache.Add(AutomationElement.ControlTypeProperty);
        FastCache.Add(AutomationElement.BoundingRectangleProperty);
        FastCache.Add(AutomationElement.IsPasswordProperty);
        FastCache.TreeScope = TreeScope.Element;
    }

    static string Esc(string s) {
        if (string.IsNullOrEmpty(s)) return "";
        return s.Replace("\\", "\\\\").Replace("\"", "\\\"").Replace("\r", " ").Replace("\n", " ").Replace("\t", " ");
    }

    static string JsonStr(string line, string key) {
        var m = Regex.Match(line, "\"" + Regex.Escape(key) + "\"\\s*:\\s*\"((?:\\\\.|[^\"])*)\"");
        if (!m.Success) return "";
        return m.Groups[1].Value.Replace("\\\"", "\"").Replace("\\\\", "\\").Replace("\\n", "\n").Replace("\\r", "\r").Replace("\\t", "\t");
    }

    static long JsonLong(string line, string key, long defVal) {
        var m = Regex.Match(line, "\"" + Regex.Escape(key) + "\"\\s*:\\s*(-?\\d+)");
        long v;
        return m.Success && long.TryParse(m.Groups[1].Value, out v) ? v : defVal;
    }

    static bool JsonBool(string line, string key) {
        var m = Regex.Match(line, "\"" + Regex.Escape(key) + "\"\\s*:\\s*(true|false)", RegexOptions.IgnoreCase);
        return m.Success && m.Groups[1].Value.Equals("true", StringComparison.OrdinalIgnoreCase);
    }

    static string ListWindowsJson() {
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

    static IntPtr FindHwndByTitle(string titleSub) {
        if (string.IsNullOrWhiteSpace(titleSub)) return IntPtr.Zero;
        string needle = titleSub.ToLowerInvariant();
        IntPtr match = IntPtr.Zero;
        EnumWindows((hWnd, lParam) => {
            if (!IsWindowVisible(hWnd)) return true;
            int len = GetWindowTextLength(hWnd);
            if (len <= 0) return true;
            var tsb = new StringBuilder(len + 1);
            GetWindowText(hWnd, tsb, tsb.Capacity);
            if (tsb.ToString().ToLowerInvariant().Contains(needle)) {
                match = hWnd;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return match;
    }

    static AutomationElement GetRoot(long hwnd, string windowTitle) {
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

    static string TreeJson(long hwnd, string windowTitle, int maxItems) {
        try {
            TreeGen++;
            int gen = TreeGen;
            HandleCache.Clear();
            var root = GetRoot(hwnd, windowTitle);
            string title = "";
            try { title = root.Current.Name ?? ""; } catch {}
            AutomationElementCollection found;
            using (FastCache.Activate()) {
                found = root.FindAll(TreeScope.Descendants, QueryCond);
            }
            var sb = new StringBuilder(2048);
            sb.Append("{\"ok\":true,\"gen\":").Append(gen).Append(",\"window\":\"").Append(Esc(title)).Append("\",\"items\":[");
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
                    string refId = "g" + gen + ":" + count;
                    if (HandleCache.Count < MAX_HANDLE_CACHE) {
                        HandleCache[refId] = el;
                    }
                    sb.Append("{\"id\":").Append(count)
                      .Append(",\"ref\":\"").Append(refId).Append("\"")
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

    static string TryInvokeEl(AutomationElement el, string name, int cx, int cy) {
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
    }

    static string InvokeIdJson(string refOrId) {
        if (string.IsNullOrEmpty(refOrId)) {
            return "{\"ok\":false,\"found\":false,\"error\":\"stale_element\"}";
        }
        string key = refOrId.StartsWith("g") ? refOrId : ("g" + TreeGen + ":" + refOrId);
        AutomationElement el;
        if (!HandleCache.TryGetValue(key, out el)) {
            return "{\"ok\":false,\"found\":false,\"error\":\"stale_element\",\"ref\":\"" + Esc(refOrId) + "\"}";
        }
        try {
            var cur = el.Current;
            Rect r = cur.BoundingRectangle;
            int cx = (int)Math.Round(r.Left + r.Width * 0.5);
            int cy = (int)Math.Round(r.Top + r.Height * 0.5);
            return TryInvokeEl(el, cur.Name ?? "", cx, cy);
        } catch (ElementNotAvailableException) {
            HandleCache.Remove(key);
            return "{\"ok\":false,\"found\":false,\"error\":\"stale_element\",\"ref\":\"" + Esc(refOrId) + "\"}";
        } catch (Exception ex) {
            return "{\"ok\":false,\"found\":false,\"error\":\"" + Esc(ex.Message) + "\"}";
        }
    }

    static string WithReqId(string json, long reqId) {
        if (reqId <= 0 || string.IsNullOrEmpty(json) || json[0] != '{') return json;
        return "{\"req_id\":" + reqId + "," + json.Substring(1);
    }

    static AutomationElement FindEl(long hwnd, string windowTitle, string target, bool exact, string typeFilter, out string winTitle, out string matchedName, out int cx, out int cy) {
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
                    best = el; bestName = name;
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

    static void Main() {
        Console.InputEncoding = Encoding.UTF8;
        Console.OutputEncoding = Encoding.UTF8;
        // Warm static constructor
        GetForegroundWindow();
        Console.WriteLine("{\"ok\":true,\"ready\":true,\"engine\":\"fastuia-exe-v1.0.0\"}");
        Console.Out.Flush();

        string line;
        while ((line = Console.In.ReadLine()) != null) {
            line = line.Trim();
            if (line.Length == 0) continue;
            long reqId = JsonLong(line, "req_id", 0);
            try {
                string cmd = JsonStr(line, "cmd");
                string resp;
                if (cmd == "quit") {
                    Console.WriteLine(WithReqId("{\"ok\":true,\"quitting\":true}", reqId));
                    Console.Out.Flush();
                    break;
                } else if (cmd == "windows") {
                    resp = ListWindowsJson();
                } else if (cmd == "tree") {
                    resp = TreeJson(JsonLong(line, "hwnd", 0), JsonStr(line, "window"), (int)JsonLong(line, "max", 120));
                } else if (cmd == "find") {
                    string win, name; int cx, cy;
                    var el = FindEl(JsonLong(line, "hwnd", 0), JsonStr(line, "window"), JsonStr(line, "name"), JsonBool(line, "exact"), JsonStr(line, "type"), out win, out name, out cx, out cy);
                    if (el == null) resp = "{\"ok\":false,\"window\":\"" + Esc(win) + "\",\"error\":\"not found\"}";
                    else resp = "{\"ok\":true,\"window\":\"" + Esc(win) + "\",\"match\":{\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}}";
                } else if (cmd == "invoke") {
                    string win, name; int cx, cy;
                    var el = FindEl(JsonLong(line, "hwnd", 0), JsonStr(line, "window"), JsonStr(line, "name"), JsonBool(line, "exact"), JsonStr(line, "type"), out win, out name, out cx, out cy);
                    if (el == null) resp = "{\"ok\":false,\"found\":false,\"window\":\"" + Esc(win) + "\",\"error\":\"not found\"}";
                    else resp = TryInvokeEl(el, name, cx, cy);
                } else if (cmd == "invoke_id") {
                    string refStr = JsonStr(line, "ref");
                    if (string.IsNullOrEmpty(refStr)) {
                        refStr = JsonStr(line, "id");
                    }
                    if (string.IsNullOrEmpty(refStr)) {
                        long numId = JsonLong(line, "id", 0);
                        refStr = numId > 0 ? numId.ToString() : "";
                    }
                    resp = InvokeIdJson(refStr);
                } else if (cmd == "set_value") {
                    string win, name; int cx, cy;
                    var el = FindEl(JsonLong(line, "hwnd", 0), JsonStr(line, "window"), JsonStr(line, "name"), JsonBool(line, "exact"), JsonStr(line, "type"), out win, out name, out cx, out cy);
                    if (el == null) resp = "{\"ok\":false,\"found\":false,\"error\":\"not found\"}";
                    else {
                        object pat;
                        if (el.TryGetCurrentPattern(ValuePattern.Pattern, out pat)) {
                            ((ValuePattern)pat).SetValue(JsonStr(line, "value"));
                            resp = "{\"ok\":true,\"found\":true,\"set\":true,\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
                        } else {
                            resp = "{\"ok\":true,\"found\":true,\"set\":false,\"name\":\"" + Esc(name) + "\",\"x\":" + cx + ",\"y\":" + cy + "}";
                        }
                    }
                } else {
                    resp = "{\"ok\":false,\"error\":\"unknown cmd\"}";
                }
                Console.WriteLine(WithReqId(resp, reqId));
                Console.Out.Flush();
            } catch (Exception ex) {
                Console.WriteLine(WithReqId("{\"ok\":false,\"error\":\"" + Esc(ex.Message) + "\"}", reqId));
                Console.Out.Flush();
            }
        }
    }
}
