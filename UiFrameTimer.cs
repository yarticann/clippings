using System;
using System.Diagnostics;
using System.Threading;
using System.Windows.Forms;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

// Short-lived, display-aware frame clock. No global timer-resolution changes.
// One shot at a time: do not queue or catch up on frames when the UI is busy.
sealed class UiFrameTimer : IDisposable
{
    readonly Control owner;
    readonly int maxFps;
    System.Threading.Timer timer;
    EventWaitHandle signal;
    RegisteredWaitHandle registration;
    int generation, queued;
    bool disposed, running, native;
    int slowFrames;
    long scheduledAt;
    public int Interval = 16;
    public event EventHandler Tick;
    public UiFrameTimer(Control owner, int maxFps = 125) { this.owner = owner; this.maxFps = maxFps; }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern bool EnumDisplaySettings(string device, int mode, IntPtr devMode);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern SafeWaitHandle CreateWaitableTimerEx(IntPtr attributes, string name, uint flags, uint access);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetWaitableTimer(SafeWaitHandle handle, ref long due, int period, IntPtr callback, IntPtr arg, bool resume);
    [DllImport("kernel32.dll")]
    static extern bool CancelWaitableTimer(SafeWaitHandle handle);

    static string cachedDisplay;
    static int cachedHz = 60;
    static long cachedAt;
    static int RefreshRate(Control control)
    {
        try
        {
            string device = Screen.FromControl(control).DeviceName;
            long now = Stopwatch.GetTimestamp();
            if (device == cachedDisplay && (now - cachedAt) / (double)Stopwatch.Frequency < 2) return cachedHz;
            int hz = 60;
            // DEVMODEW is 220 bytes; dmSize at 68 and dmDisplayFrequency at 184.
            IntPtr mode = Marshal.AllocHGlobal(220);
            try
            {
                Marshal.Copy(new byte[220], 0, mode, 220);
                Marshal.WriteInt16(mode, 68, 220);
                if (EnumDisplaySettings(device, -1, mode))
                {
                    int value = Marshal.ReadInt32(mode, 184);
                    if (value >= 24 && value <= 1000) hz = value;
                }
            }
            finally { Marshal.FreeHGlobal(mode); }
            cachedDisplay = device; cachedHz = hz; cachedAt = now;
            return hz;
        }
        catch (Exception error) { Debug.WriteLine(error); return 60; }
    }

    internal static int ChooseInterval(int hz, int cores, bool onBattery, bool remote, int maximum)
    {
        int fps = Math.Max(24, Math.Min(Math.Min(125, maximum), hz >= 24 ? hz : 60));
        if (cores <= 2 || remote) fps = Math.Min(30, fps);
        else if (cores <= 4 || onBattery) fps = Math.Min(60, fps);
        return Math.Max(8, (int)Math.Ceiling(1000.0 / fps));
    }

    internal static int BackoffInterval(int current)
    {
        return current < 17 ? 17 : current < 34 ? 34 : current;
    }

    public void Start()
    {
        if (disposed || running) return;
        Interval = ChooseInterval(RefreshRate(owner), Environment.ProcessorCount,
            SystemInformation.PowerStatus.PowerLineStatus == PowerLineStatus.Offline,
            SystemInformation.TerminalServerSession, Math.Min(maxFps, ReplayShelf.AnimationFpsBudget(owner)));
        running = true; slowFrames = 0;
        int epoch = Interlocked.Increment(ref generation);
        Action pulse = delegate {
            if (Volatile.Read(ref generation) != epoch ||
                Interlocked.CompareExchange(ref queued, 1, 0) != 0) return;
            try
            {
                if (!owner.IsHandleCreated || owner.IsDisposed) { Interlocked.Exchange(ref queued, 0); return; }
                owner.BeginInvoke((MethodInvoker)delegate {
                    try
                    {
                        if (disposed || !running || Volatile.Read(ref generation) != epoch) return;
                        long started = Stopwatch.GetTimestamp();
                        double delay = (started - Interlocked.Read(ref scheduledAt)) * 1000.0 / Stopwatch.Frequency;
                        var handler = Tick;
                        if (handler != null) handler(this, EventArgs.Empty);
                        if (disposed || !running || Volatile.Read(ref generation) != epoch) return;
                        double work = (Stopwatch.GetTimestamp() - started) * 1000.0 / Stopwatch.Frequency;
                        if (delay > Interval * 1.8 || work > Interval * 0.7) slowFrames++;
                        else slowFrames = Math.Max(0, slowFrames - 1);
                        if (slowFrames >= 2) { Interval = BackoffInterval(Interval); slowFrames = 0; }
                        if (ReplayShelf.AnimationFpsBudget(owner) <= 60) Interval = Math.Max(17, Interval);
                    }
                    finally
                    {
                        Interlocked.Exchange(ref queued, 0);
                        if (!disposed && running && Volatile.Read(ref generation) == epoch) Schedule(Interval);
                    }
                });
            }
            catch (InvalidOperationException) { Interlocked.Exchange(ref queued, 0); }
        };
        try
        {
            // High-resolution per-timer handle, without changing the system timer period.
            var handle = CreateWaitableTimerEx(IntPtr.Zero, null, 2, 0x100002);
            if (!handle.IsInvalid)
            {
                signal = new EventWaitHandle(false, EventResetMode.AutoReset);
                signal.SafeWaitHandle = handle;
                registration = ThreadPool.RegisterWaitForSingleObject(signal,
                    delegate(object state, bool timeout) { pulse(); }, null, Timeout.Infinite, false);
                native = true;
            }
            else handle.Dispose();
        }
        catch (Exception error)
        {
            Debug.WriteLine(error);
            if (registration != null) { registration.Unregister(null); registration = null; }
            if (signal != null) { signal.Dispose(); signal = null; }
        }
        // Also available if the high-resolution API is not supported.
        timer = new System.Threading.Timer(delegate { pulse(); }, null, Timeout.Infinite, Timeout.Infinite);
        Schedule(1);
    }

    void Schedule(int milliseconds)
    {
        Interlocked.Exchange(ref scheduledAt, Stopwatch.GetTimestamp());
        if (native && signal != null)
        {
            long due = -10000L * milliseconds;
            if (SetWaitableTimer(signal.SafeWaitHandle, ref due, 0, IntPtr.Zero, IntPtr.Zero, false)) return;
            native = false;
        }
        if (timer != null) timer.Change(milliseconds, Timeout.Infinite);
    }

    public void Stop()
    {
        running = false;
        Interlocked.Increment(ref generation);
        var current = timer;
        timer = null;
        if (current != null) current.Dispose();
        if (registration != null) { registration.Unregister(null); registration = null; }
        if (signal != null)
        {
            CancelWaitableTimer(signal.SafeWaitHandle);
            signal.Dispose(); signal = null;
        }
        native = false;
    }
    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        Stop();
        Tick = null;
    }
}
