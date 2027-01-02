// Throwaway: a small window that says what reaches it, and a few questions about other windows.
using System; using System.Collections.Generic; using System.Diagnostics; using System.Drawing; using System.IO; using System.Runtime.InteropServices; using System.Text; using System.Threading; using System.Windows.Forms;
static class Tool {
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr w);
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr w, int how);
  [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string kind, string title);
  [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr w, int message, IntPtr a, IntPtr b);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out int pid);
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(int access, bool inherit, int pid);
  [DllImport("advapi32.dll")] static extern bool OpenProcessToken(IntPtr process, int access, out IntPtr token);
  [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr at, int size, out int needed);
  [DllImport("advapi32.dll")] static extern IntPtr GetSidSubAuthority(IntPtr sid, int index);
  [DllImport("advapi32.dll")] static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
  static string Level(int pid) {
    IntPtr token; if (!OpenProcessToken(OpenProcess(0x1000, false, pid), 8, out token)) return "unknown";
    int size; GetTokenInformation(token, 25, IntPtr.Zero, 0, out size);
    IntPtr at = Marshal.AllocHGlobal(size); GetTokenInformation(token, 25, at, size, out size);
    IntPtr sid = Marshal.ReadIntPtr(at);
    return "0x" + Marshal.ReadInt32(GetSidSubAuthority(sid, Marshal.ReadByte(GetSidSubAuthorityCount(sid)) - 1)).ToString("x");
  }
  static StreamWriter log;
  static void Say(string line) { lock (log) { log.WriteLine(line); log.Flush(); } }
  class Field : Panel {
    public int Step, Downs;
    public Field() { DoubleBuffered = true; }
    protected override void OnPaint(PaintEventArgs e) {
      e.Graphics.Clear((Downs & 1) == 1 ? Color.LightGreen : Color.White);
      e.Graphics.FillRectangle(Brushes.RoyalBlue, (Step * 20) % Math.Max(1, Width - 40), 10, 40, 40);
      e.Graphics.DrawString(Step.ToString(), Font, Brushes.Black, 10, 60);
    }
    protected override void OnMouseDown(MouseEventArgs e) { Downs++; Say("field down " + e.X + " " + e.Y); Invalidate(); base.OnMouseDown(e); }
    protected override void OnMouseUp(MouseEventArgs e) { Say("field up " + e.X + " " + e.Y); base.OnMouseUp(e); }
    protected override void OnClick(EventArgs e) { Say("field click"); base.OnClick(e); }
  }
  static int Beside(string file) {
    log = new StreamWriter(new FileStream(file, FileMode.Create, FileAccess.Write, FileShare.ReadWrite));
    Application.EnableVisualStyles();
    var f = new Form { Text = "For the phone", StartPosition = FormStartPosition.Manual, Location = new Point(300, 200), ClientSize = new Size(600, 420) };
    var field = new Field { Bounds = new Rectangle(0, 0, 600, 260) };
    var button = new Button { Text = "Press", Bounds = new Rectangle(30, 290, 180, 90) };
    var list = new ListBox { Bounds = new Rectangle(260, 280, 310, 130) };
    for (int n = 0; n < 300; n++) list.Items.Add("Line " + n);
    button.Click += delegate { Say("button click"); };
    f.Controls.Add(field); f.Controls.Add(button); f.Controls.Add(list);
    int top = 0;
    var t = new System.Windows.Forms.Timer { Interval = 200 };
    t.Tick += delegate { field.Step++; field.Invalidate(); if (list.TopIndex != top) { top = list.TopIndex; Say("list top " + top); } };
    f.Shown += delegate {
      foreach (Control c in new Control[] { field, button, list }) { var r = c.RectangleToScreen(new Rectangle(Point.Empty, c.Size)); Say("place " + c.GetType().Name + " " + (r.X + r.Width / 2) + " " + (r.Y + r.Height / 2)); }
      Say("ready " + f.Handle.ToInt64()); t.Start();
    };
    Application.Run(f); return 0;
  }
  [STAThread] static int Main(string[] a) {
    switch (a[0]) {
      case "beside": return Beside(a[1]);
      case "front": {
        IntPtr w = new IntPtr(long.Parse(a[1]));
        for (int n = 0; n < 10 && GetForegroundWindow() != w; n++) { keybd_event(0x12, 0, 0, UIntPtr.Zero); keybd_event(0x12, 0, 2, UIntPtr.Zero); ShowWindow(w, 5); SetForegroundWindow(w); Thread.Sleep(150); }
        Console.WriteLine(GetForegroundWindow() == w); return 0;
      }
      case "edit": {
        IntPtr edit = FindWindowEx(new IntPtr(long.Parse(a[1])), IntPtr.Zero, "Edit", null);
        int selection = SendMessage(edit, 0xB0, IntPtr.Zero, IntPtr.Zero).ToInt32();
        Console.WriteLine("caret " + (selection & 0xffff) + " first " + SendMessage(edit, 0xCE, IntPtr.Zero, IntPtr.Zero).ToInt32()); return 0;
      }
      case "pointer": Console.WriteLine(Cursor.Position.X + " " + Cursor.Position.Y + " front " + GetForegroundWindow().ToInt64()); return 0;
      case "levels":
        Console.WriteLine("this program " + Level(Process.GetCurrentProcess().Id));
        foreach (var p in Process.GetProcesses()) foreach (var name in new[] { "meldow", "tool", "chrome", "notepad", "msedge", "explorer", "node" }) if (p.ProcessName.ToLower().StartsWith(name)) Console.WriteLine(p.ProcessName + " " + p.Id + " session " + p.SessionId + " " + Level(p.Id));
        return 0;
    }
    return 2;
  }
}
