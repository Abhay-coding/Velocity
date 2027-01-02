// A plain Windows app with a magenta window and a file dialog, and a watcher that films the window.
// Every frame with another colour inside means that something covered it.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;

static class Flash {
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr w);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr w, out Box r);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowW(string c, string t);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr w, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [StructLayout(LayoutKind.Sequential)] struct Box { public int L, T, R, B; }

    // Args: watch <seconds> <png> <left> <top> <width> <height>   film a region and report
    //       host <open|several|save|folder|message> <seconds> <folder>   show a window and its dialog
    [ComImport, Guid("DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7")] class Dialog { }
    [ComImport, Guid("42F85136-DB7E-439C-85F1-E4075D135FC8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDialog {
        [PreserveSig] int Show(IntPtr owner);
        void a(); void b(); void c(); void d(); void e();
        void SetOptions(uint options);
        void GetOptions(out uint options);
        void f(); void g(); void h(); void i(); void j(); void k(); void l(); void m(); void n();
        void GetResult(out IItem item);
    }
    [ComImport, Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IItem { void a(); void b(); void GetDisplayName(uint kind, [MarshalAs(UnmanagedType.LPWStr)] out string name); }

    [DllImport("user32.dll")] static extern int GetWindowLongW(IntPtr w, int i);
    [DllImport("user32.dll")] static extern int SetWindowLongW(IntPtr w, int i, int v);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint p);
    delegate bool Each(IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each e, IntPtr l);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr w, System.Text.StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern bool SetPropW(IntPtr w, string n, IntPtr v);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr GetPropW(IntPtr w, string n);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr w, uint c);

    // An installed Velocity leaves windows with its mark alone, so the test build gets these.
    static void Reserve(uint owner) {
        while (true) {
            EnumWindows((w, l) => {
                uint p, q; GetWindowThreadProcessId(w, out p); GetWindowThreadProcessId(GetWindow(w, 4), out q);
                if (p != owner && q != owner) return true;
                var name = new System.Text.StringBuilder(64); GetClassNameW(w, name, 64);
                if (name.ToString() == "#32770" && GetPropW(w, "Velocity.Hidden") == IntPtr.Zero) SetPropW(w, "Velocity.Hidden", new IntPtr(1));
                return true;
            }, IntPtr.Zero);
            Thread.Sleep(3);
        }
    }

    // Claude takes the layered style away from its dialog 0.3 seconds after it was shown. VELOCITY_TRIAL_STRIP does the same, again and again.
    static void Strip() {
        uint own = (uint)Process.GetCurrentProcess().Id; int times = 0; DateTime shown = DateTime.MaxValue;
        AppDomain.CurrentDomain.ProcessExit += (s, e) => Console.WriteLine("STRIPPED " + times);
        while (true) {
            EnumWindows((w, l) => {
                uint p; GetWindowThreadProcessId(w, out p); var box = new Box();
                if (p != own || !IsWindowVisible(w) || !GetWindowRect(w, out box) || (GetWindowLongW(w, -20) & 0x80000) == 0) return true;
                if (shown == DateTime.MaxValue) shown = DateTime.Now;
                if ((DateTime.Now - shown).TotalMilliseconds > 300) { SetWindowLongW(w, -20, GetWindowLongW(w, -20) & ~0x80000); times++; }
                return true;
            }, IntPtr.Zero);
            Thread.Sleep(200);
        }
    }

    [STAThread] static int Main(string[] a) {
        SetProcessDPIAware();
        if (a[0] == "reserve") { Reserve(uint.Parse(a[1])); return 0; }
        if (a[0] == "watch") {
            // The filmed page has to lie above the other windows of the desktop.
            var page = a.Length > 7 ? FindWindowW(null, a[7]) : IntPtr.Zero;
            if (page != IntPtr.Zero) { SetWindowPos(page, new IntPtr(-1), 0, 0, 0, 0, 3); Thread.Sleep(150); }
            Watch(double.Parse(a[1]), a[2], new Rectangle(int.Parse(a[3]), int.Parse(a[4]), int.Parse(a[5]), int.Parse(a[6])), () => true); return 0; }
        new Thread(() => Reserve((uint)Process.GetCurrentProcess().Id)) { IsBackground = true }.Start();
        if (Environment.GetEnvironmentVariable("VELOCITY_TRIAL_STRIP") != null) new Thread(Strip) { IsBackground = true }.Start();
        var form = new Form { Text = "Velocity trial host", BackColor = Color.Magenta, StartPosition = FormStartPosition.Manual, Bounds = new Rectangle(200, 80, 1400, 850), TopMost = false };
        form.Shown += (s, e) => {
            SetForegroundWindow(form.Handle);
            var inside = form.RectangleToScreen(form.ClientRectangle);
            var filming = new Thread(() => Watch(double.Parse(a[2]), a[3] + "\\flash-" + a[1] + ".png", inside, () => true));
            var wait = new System.Windows.Forms.Timer { Interval = 800 };
            wait.Tick += (x, y) => {
                wait.Stop();
                filming.Start();
                Thread.Sleep(150);
                var clock = Stopwatch.StartNew();
                if (a[1] == "message") {
                    var end = new System.Windows.Forms.Timer { Interval = 1000 };
                    end.Tick += (q, z) => { end.Stop(); SendKeys.Send("{ENTER}"); };
                    end.Start();
                    Console.WriteLine("HOST " + MessageBox.Show(form, "An ordinary message", "Velocity trial message"));
                } else {
                    if (a[1] == "folder") {
                        var choose = (IDialog)new Dialog(); uint options; choose.GetOptions(out options); choose.SetOptions(options | 0x20);
                        int code = choose.Show(form.Handle); string folder = "";
                        if (code == 0) { IItem item; choose.GetResult(out item); item.GetDisplayName(0x80058000, out folder); }
                        Console.WriteLine("HOST " + (code == 0 ? "OK" : "Cancel") + " folder=" + folder + " after_ms=" + clock.ElapsedMilliseconds);
                        filming.Join(); form.Close(); return;
                    }
                    FileDialog d = a[1] == "save" ? (FileDialog)new SaveFileDialog { FileName = "new.txt" } : new OpenFileDialog { Multiselect = a[1] == "several" };
                    d.Filter = "All files|*.*";
                    d.InitialDirectory = a[3];
                    var result = d.ShowDialog(form);
                    Console.WriteLine("HOST " + result + " file=" + (result == DialogResult.OK ? string.Join(" | ", d.FileNames) : "") + " after_ms=" + clock.ElapsedMilliseconds);
                }
                filming.Join();
                form.Close();
            };
            wait.Start();
        };
        Application.Run(form);
        return 0;
    }

    static void Watch(double seconds, string png, Rectangle area, Func<bool> go) {
        // Every 6th pixel in both directions is enough to notice a window.
        var frames = new List<KeyValuePair<double, double>>();
        var clock = Stopwatch.StartNew();
        bool saved = false; int button = 0; int[] before = null; var moves = new List<double>();
        using (var shot = new Bitmap(area.Width, area.Height, PixelFormat.Format32bppRgb))
        using (var g = Graphics.FromImage(shot)) {
            while (clock.Elapsed.TotalSeconds < seconds) {
                double at = clock.Elapsed.TotalMilliseconds;
                g.CopyFromScreen(area.Location, Point.Empty, area.Size);
                var data = shot.LockBits(new Rectangle(Point.Empty, area.Size), ImageLockMode.ReadOnly, PixelFormat.Format32bppRgb);
                var row = new int[area.Width];
                int other = 0, all = 0, changed = 0, at_ = 0; var now = new int[(area.Width / 6 + 1) * (area.Height / 6 + 1)];
                // The button of an installed Velocity is counted on its own.
                var b = new Box(); var w = FindWindowW("Velocity.DialogCompanion", null);
                bool beside = w != IntPtr.Zero && GetWindowRect(w, out b) && b.R > b.L;
                if (beside && IsWindowVisible(w)) button++;
                for (int y = 4; y < area.Height - 4; y += 6) {
                    Marshal.Copy(data.Scan0 + y * data.Stride, row, 0, area.Width);
                    for (int x = 4; x < area.Width - 4; x += 6) { if (beside && area.X + x >= b.L - 12 && area.X + x <= b.R + 12 && area.Y + y >= b.T - 12 && area.Y + y <= b.B + 12) continue; all++; if ((row[x] & 0xFFFFFF) != 0xFF00FF) other++; now[at_] = row[x] & 0xFFFFFF; if (before != null && before[at_] != now[at_]) changed++; at_++; }
                }
                shot.UnlockBits(data);
                if (changed * 200 > all) moves.Add(at); before = now;
                frames.Add(new KeyValuePair<double, double>(at, 100.0 * other / all));
                if (other * 200 > all && !saved) { saved = true; shot.Save(png, ImageFormat.Png); }
            }
        }
        double first = -1, last = -1, longest = 0; int covered = 0;
        for (int i = 0; i < frames.Count; i++) {
            if (i > 0) longest = Math.Max(longest, frames[i].Key - frames[i - 1].Key);
            if (frames[i].Value > 0.5) { covered++; if (first < 0) first = frames[i].Key; last = frames[i].Key; }
        }
        Console.WriteLine("FILM frames=" + frames.Count + " longest_gap_ms=" + longest.ToString("0") + " covered=" + covered + " first_ms=" + first.ToString("0") + " last_ms=" + last.ToString("0") + " old_button=" + button);
        // Each frame in which more than half a percent of the picture changed.
        Console.WriteLine("MOVES " + moves.Count + " at " + string.Join(" ", moves.ConvertAll(m => m.ToString("0")).ToArray()));
    }
}
