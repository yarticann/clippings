using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Windows.Forms;

sealed partial class ReplayShelf
{
    // Owner-drawn only when styled; native button behavior, keyboard and accessibility stay intact.
    sealed class SmoothButton : Button
    {
        public bool Styled;
        bool hovered, pressed, keyPressed;
        double hoverAmount, hoverFrom;
        UiFrameTimer selectionTimer;
        System.Diagnostics.Stopwatch selectionClock;
        Color selectionFrom, selectionCurrent;
        UiFrameTimer hoverTimer;
        System.Diagnostics.Stopwatch hoverClock;
        public SmoothButton()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint |
                ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw |
                ControlStyles.SupportsTransparentBackColor, true);
        }

        Color SurroundColor()
        {
            for (Control container = Parent; container != null; container = container.Parent)
                if (container.BackColor.A == 255) return container.BackColor;
            return Surface;
        }

        void PaintSurround(PaintEventArgs e)
        {
            // Always initialize every pixel of the double buffer, including rounded corners.
            e.Graphics.Clear(SurroundColor());
            if (Parent == null) return;
            var state = e.Graphics.Save();
            try
            {
                e.Graphics.TranslateTransform(-Left, -Top);
                InvokePaintBackground(Parent, new PaintEventArgs(e.Graphics,
                    new Rectangle(Left, Top, Width, Height)));
            }
            finally { e.Graphics.Restore(state); }
        }

        protected override void OnPaintBackground(PaintEventArgs e)
        {
            if (!Styled) { base.OnPaintBackground(e); return; }
            PaintSurround(e);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (!Styled) { base.OnPaint(e); return; }
            if (Width < 5 || Height < 5) return;
            PaintSurround(e);
            var g = e.Graphics;
            Color background = SelectionColor;
            Color ink = ForeColor;
            if (background.ToArgb() == SurroundColor().ToArgb()) background = Blend(background, ink, 0.10);
            if (!Enabled)
            {
                background = Blend(background, ink, 0.08);
                ink = Blend(ink, background, 0.45);
            }
            else if ((pressed && hovered) || keyPressed) background = Blend(background, ink, 0.20);
            else background = Blend(background, ink, 0.10 * (uiAnimations ? hoverAmount : (hovered ? 1 : 0)));

            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            using (var shape = RoundedButtonPath(Width - 2, Height - 2, 1))
            using (var brush = new SolidBrush(background))
                g.FillPath(brush, shape);
            var bounds = Rectangle.FromLTRB(Padding.Left + 6, Padding.Top,
                Math.Max(Padding.Left + 6, Width - Padding.Right - 6),
                Math.Max(Padding.Top, Height - Padding.Bottom));
            var align = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine |
                TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding | TextFormatFlags.PreserveGraphicsClipping;
            if (TextAlign == ContentAlignment.MiddleLeft || TextAlign == ContentAlignment.TopLeft || TextAlign == ContentAlignment.BottomLeft) align |= TextFormatFlags.Left;
            else if (TextAlign == ContentAlignment.MiddleRight || TextAlign == ContentAlignment.TopRight || TextAlign == ContentAlignment.BottomRight) align |= TextFormatFlags.Right;
            else align |= TextFormatFlags.HorizontalCenter;
            if (!ShowKeyboardCues) align |= TextFormatFlags.HidePrefix;
            TextRenderer.DrawText(g, Text, Font, bounds, ink, align);
            if (Focused && ShowFocusCues && Enabled)
            {
                using (var focus = RoundedButtonPath(Width - 8, Height - 8, 4))
                using (var pen = new Pen(Blend(background, ink, 0.75)) { DashStyle = DashStyle.Dot })
                    g.DrawPath(pen, focus);
            }
        }
        public Color SelectionColor { get { return selectionTimer == null ? BackColor : selectionCurrent; } }
        public void FinishSelection()
        {
            if (selectionTimer == null) return;
            selectionTimer.Stop(); selectionTimer.Dispose(); selectionTimer = null;
            if (!IsDisposed) Invalidate();
        }
        public void AnimateSelection(Color from)
        {
            FinishSelection();
            if (!Styled || !CanAnimate(this) || from.ToArgb() == BackColor.ToArgb()) { Invalidate(); return; }
            selectionFrom = selectionCurrent = from;
            selectionClock = System.Diagnostics.Stopwatch.StartNew();
            selectionTimer = new UiFrameTimer(this, 60);
            selectionTimer.Tick += delegate {
                double p = Math.Min(1, selectionClock.Elapsed.TotalMilliseconds / 110.0);
                if (!CanAnimate(this)) p = 1;
                selectionCurrent = Blend(selectionFrom, BackColor, p * p * (3 - 2 * p));
                if (p >= 1) FinishSelection();
                else Invalidate();
            };
            selectionTimer.Start();
            Invalidate();
        }
        void StopHover()
        {
            if (hoverTimer != null) { hoverTimer.Stop(); hoverTimer.Dispose(); hoverTimer = null; }
            hoverAmount = hovered ? 1 : 0;
        }
        void AnimateHover()
        {
            if (!Styled || !CanAnimate(this)) { StopHover(); Invalidate(); return; }
            hoverFrom = hoverAmount;
            hoverClock = System.Diagnostics.Stopwatch.StartNew();
            if (hoverTimer == null)
            {
                hoverTimer = new UiFrameTimer(this, 60);
                hoverTimer.Tick += delegate {
                    double p = Math.Min(1, hoverClock.Elapsed.TotalMilliseconds / 70.0);
                    if (!CanAnimate(this)) p = 1;
                    hoverAmount = hoverFrom + ((hovered ? 1 : 0) - hoverFrom) * p;
                    if (p >= 1) StopHover();
                    Invalidate();
                };
            }
            hoverTimer.Start();
            Invalidate();
        }
        protected override void Dispose(bool disposing) { if (disposing) { StopHover(); FinishSelection(); } base.Dispose(disposing); }
        protected override void OnVisibleChanged(EventArgs e) { if (!Visible) { StopHover(); FinishSelection(); } base.OnVisibleChanged(e); }
        protected override void OnMouseEnter(EventArgs e) { base.OnMouseEnter(e); hovered = true; AnimateHover(); }
        protected override void OnMouseLeave(EventArgs e) { base.OnMouseLeave(e); hovered = false; AnimateHover(); }
        protected override void OnMouseDown(MouseEventArgs e) { if (e.Button == MouseButtons.Left) pressed = true; base.OnMouseDown(e); Invalidate(); }
        protected override void OnMouseUp(MouseEventArgs e) { pressed = false; base.OnMouseUp(e); Invalidate(); }
        protected override void OnMouseCaptureChanged(EventArgs e) { if (!Capture) pressed = false; base.OnMouseCaptureChanged(e); Invalidate(); }
        protected override void OnKeyDown(KeyEventArgs e) { if (e.KeyCode == Keys.Space) keyPressed = true; base.OnKeyDown(e); Invalidate(); }
        protected override void OnKeyUp(KeyEventArgs e) { keyPressed = false; base.OnKeyUp(e); Invalidate(); }
        protected override void OnLostFocus(EventArgs e) { keyPressed = pressed = false; base.OnLostFocus(e); Invalidate(); }
        protected override void OnGotFocus(EventArgs e) { base.OnGotFocus(e); Invalidate(); }
        protected override void OnEnabledChanged(EventArgs e) { if (!Enabled) pressed = keyPressed = false; base.OnEnabledChanged(e); Invalidate(); }
    }
}
