using System;
using System.Diagnostics;
using System.Drawing;

using System.Windows.Forms;

sealed partial class ReplayShelf
{
    static bool uiAnimations = true;
    // Never prioritize high-refresh UI effects over active capture or clip export.
    internal static int AnimationFpsBudget(Control control)
    {
        var form = control.FindForm();
        while (form != null)
        {
            var shelf = form as ReplayShelf;
            if (shelf != null)
                return shelf.recorder != null || shelf.starting || shelf.saving ? 60 : 125;
            form = form.Owner;
        }
        return 60;
    }

    static bool CanAnimate(Control control)
    {
        if (!uiAnimations || !SystemInformation.IsMenuAnimationEnabled || control == null ||
            control.IsDisposed || !control.IsHandleCreated || !control.Visible) return false;
        var form = control.FindForm();
        return form != null && form.Visible && form.WindowState != FormWindowState.Minimized && !form.Disposing;
    }

    // A solid, theme-colored layered window fades away from the live page.
    // No screenshots, duplicated text, or repeated page layout/painting.
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool RedrawWindow(IntPtr hwnd, IntPtr rect, IntPtr region, uint flags);

    sealed class PageFade : IDisposable
    {
        readonly Control host;
        readonly Form form;
        readonly NativeFadeCurtain curtain;
        readonly UiFrameTimer timer;
        readonly Stopwatch clock = new Stopwatch();
        readonly int duration;
        bool finished;
        public PageFade(Control host, int duration)
        {
            this.host = host; this.duration = duration;
            form = host.FindForm();
            timer = new UiFrameTimer(host);
            Color color = form.BackColor; curtain = new NativeFadeCurtain(form, host.RectangleToScreen(host.ClientRectangle), color);
            host.SizeChanged += EndEvent; host.LocationChanged += EndEvent;
            host.VisibleChanged += EndEvent; host.Disposed += EndEvent;
            form.LocationChanged += EndEvent; form.Resize += EndEvent;
            form.VisibleChanged += EndEvent; form.Deactivate += EndEvent;
            timer.Tick += delegate {
                if (!CanAnimate(host) || curtain.IsDisposed || !curtain.Visible) { Dispose(); return; }
                double p = Math.Min(1, clock.Elapsed.TotalMilliseconds / duration);
                if (p >= 1) { Dispose(); return; }
                try { curtain.SetOpacity(0.92 * Math.Pow(1-p, 1.25)); } catch (Exception error) { Debug.WriteLine(error); Dispose(); }
            };
        }

        public bool ShowCover()
        {
            if (finished) return false;
            try { curtain.Show(); return !finished && curtain.Visible; }
            catch (Exception error) { Debug.WriteLine(error); Dispose(); return false; }
        }
        public void Start()
        {
            if (finished) return;
            if (!CanAnimate(host)) { Dispose(); return; }
            clock.Start(); timer.Start();
        }
        void EndEvent(object sender, EventArgs e) { Dispose(); }
        public void Dispose()
        {
            if (finished) return;
            finished = true;
            timer.Dispose();
            host.SizeChanged -= EndEvent; host.LocationChanged -= EndEvent;
            host.VisibleChanged -= EndEvent; host.Disposed -= EndEvent;
            form.LocationChanged -= EndEvent; form.Resize -= EndEvent;
            form.VisibleChanged -= EndEvent; form.Deactivate -= EndEvent;
            pageFades.Remove(host);
            curtain.Dispose();
        }
    }
    static readonly System.Collections.Generic.Dictionary<Control, PageFade> pageFades =
        new System.Collections.Generic.Dictionary<Control, PageFade>();

    static void StopPageFades(Control root)
    {
        if (root == null || root.IsDisposed) return;
        PageFade fade;
        if (pageFades.TryGetValue(root, out fade)) fade.Dispose();
        var children = new Control[root.Controls.Count];
        root.Controls.CopyTo(children, 0);
        foreach (Control child in children) StopPageFades(child);
    }

    static void AnimateViewChange(Control host, int milliseconds, Action change)
    {
        // A fast second navigation cancels any existing fade before swapping.
        var owner = host.FindForm();
        if (owner != null) StopPageFades(owner);
        else StopPageFades(host);
        bool animate = CanAnimate(host) && host.ClientSize.Width > 220 && host.ClientSize.Height > 80 &&
            !SystemInformation.TerminalServerSession && owner != null && Form.ActiveForm == owner;
        PageFade next = null;
        if (animate)
        {
            try
            {
                next = new PageFade(host, milliseconds);
                pageFades[host] = next;
                if (!next.ShowCover()) { next.Dispose(); next = null; }
            }
            catch (Exception error) { if (next != null) next.Dispose(); next = null; Debug.WriteLine(error); }
        }
        IntPtr window = host.Visible && host.IsHandleCreated ? host.Handle : IntPtr.Zero;
        const uint setRedraw = 0x000B;
        if (window != IntPtr.Zero) SendMessage(window, setRedraw, IntPtr.Zero, IntPtr.Zero);
        host.SuspendLayout();
        bool success = false;
        try { change(); success = true; }
        finally
        {
            try { host.ResumeLayout(true); }
            finally
            {
                if (window != IntPtr.Zero && !host.IsDisposed && host.IsHandleCreated && host.Handle == window)
                    SendMessage(window, setRedraw, new IntPtr(1), IntPtr.Zero);
                if (!host.IsDisposed) { host.Invalidate(true); if (host.IsHandleCreated) RedrawWindow(host.Handle, IntPtr.Zero, IntPtr.Zero, 0x0181); }
                if (next != null)
                {
                    if (success) next.Start();
                    else next.Dispose();
                }
            }
        }
    }

    static void CancelViewFades(Control host)
    {
        if (host == null || host.IsDisposed) return;
        StopPageFades(host);
        FinishSelectionAnimations(host);
    }
    static void FinishSelectionAnimations(Control host)
    {
        if (host.IsDisposed) return;
        var button = host as SmoothButton;
        if (button != null) button.FinishSelection();
        foreach (Control child in host.Controls) FinishSelectionAnimations(child);
    }

    static DialogResult ShowAnimatedDialog(Form dialog, IWin32Window owner)
    {
        var control = owner as Control;
        if (!CanAnimate(control) || !SystemInformation.IsMenuAnimationEnabled)
            return dialog.ShowDialog(owner);
        using (var timer = new UiFrameTimer(dialog))
        {
            var elapsed = new Stopwatch();
            double original = dialog.Opacity;
            EventHandler shown = delegate {
                elapsed.Start();
                timer.Start();
            };
            timer.Tick += delegate {
                if (dialog.IsDisposed || !dialog.Visible) { timer.Stop(); return; }
                double p = Math.Min(1, elapsed.Elapsed.TotalMilliseconds / 160.0);
                if (!uiAnimations) p = 1;
                dialog.Opacity = original * (0.25 + 0.75 * (1 - Math.Pow(1 - p, 2)));
                if (p >= 1) timer.Stop();
            };
            dialog.Opacity = original * 0.25;
            dialog.Shown += shown;
            try { return dialog.ShowDialog(owner); }
            finally
            {
                timer.Stop();
                dialog.Shown -= shown;
                if (!dialog.IsDisposed) dialog.Opacity = original;
            }
        }
    }
}
