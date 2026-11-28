using System;
using System.Drawing;
using System.Linq;
using System.Windows.Forms;

sealed partial class ReplayShelf
{
    sealed class ScrollViewport : Panel
    {
        const int BarWidth = 13;
        readonly ResizePanel clip = new ResizePanel();
        readonly ScrollTrack vertical = new ScrollTrack(true);
        readonly ScrollTrack horizontal = new ScrollTrack(false);
        Control body;
        Func<Size, Size> measure;
        bool layingOut;
        public int AvailableWidth { get { return Math.Max(0, ClientSize.Width - (vertical.Visible ? BarWidth : 0)); } }

        public ScrollViewport()
        {
            DoubleBuffered = true;
            ResizeRedraw = true;
            Controls.Add(clip);
            Controls.Add(vertical);
            Controls.Add(horizontal);
            vertical.Changed += MoveBody;
            horizontal.Changed += MoveBody;
        }

        public void Attach(Control content, Func<Size, Size> measureContent)
        {
            body = content;
            measure = measureContent;
            content.Dock = DockStyle.None;
            clip.Controls.Add(content);
            RefreshLayout();
        }

        public void SetContentBackground(Color color)
        {
            clip.BackColor = color;
            if (body != null) body.BackColor = color;
        }

        public void RefreshLayout()
        {
            if (body == null || layingOut || IsDisposed) return;
            layingOut = true;
            try
            {
                bool v = false, h = false;
                Size space = ClientSize, needed = space;
                for (int attempt = 0; attempt < 4; attempt++)
                {
                    space = new Size(Math.Max(0, ClientSize.Width - (v ? BarWidth : 0)),
                        Math.Max(0, ClientSize.Height - (h ? BarWidth : 0)));
                    needed = measure(space);
                    bool nextV = needed.Height > space.Height;
                    bool nextH = needed.Width > space.Width;
                    if (v == nextV && h == nextH) break;
                    v = nextV;
                    h = nextH;
                }
                clip.Bounds = new Rectangle(Point.Empty, space);
                body.Size = new Size(Math.Max(needed.Width, space.Width), Math.Max(needed.Height, space.Height));
                vertical.Bounds = new Rectangle(space.Width, 0, BarWidth, space.Height);
                horizontal.Bounds = new Rectangle(0, space.Height, space.Width, BarWidth);
                vertical.Visible = v;
                horizontal.Visible = h;
                vertical.SetExtent(space.Height, body.Height);
                horizontal.SetExtent(space.Width, body.Width);
                MoveBody();
            }
            finally { layingOut = false; }
        }

        void MoveBody()
        {
            if (body == null) return;
            var next = new Point(-horizontal.Value, -vertical.Value);
            if (body.Location == next) return;
            if (!body.IsHandleCreated || !clip.Visible)
            {
                body.Location = next;
                return;
            }

            // Do not copy stale pixels from the old position of the child window.
            const uint scrollFlags = 0x0001 | 0x0004 | 0x0008 | 0x0010 | 0x0100;
            if (!SetWindowPos(body.Handle, IntPtr.Zero, next.X, next.Y, 0, 0, scrollFlags))
                body.Location = next;
            clip.Invalidate(true);
        }

        public void Reveal(Control control)
        {
            if (control == null || !Contains(control)) return;
            Point point = clip.PointToClient(control.PointToScreen(Point.Empty));
            if (point.X < 0) horizontal.Step(point.X);
            else if (control.Width <= clip.Width && point.X + control.Width > clip.Width) horizontal.Step(point.X + control.Width - clip.Width);
            if (point.Y < 0) vertical.Step(point.Y);
            else if (control.Height <= clip.Height && point.Y + control.Height > clip.Height) vertical.Step(point.Y + control.Height - clip.Height);
        }

        protected override void OnResize(EventArgs e)
        {
            base.OnResize(e);
            RefreshLayout();
        }

        protected override void OnMouseWheel(MouseEventArgs e)
        {
            var track = (ModifierKeys & Keys.Shift) != 0 || vertical.Maximum == 0 ? horizontal : vertical;
            if (track.Maximum == 0) { base.OnMouseWheel(e); return; }
            track.Step(-e.Delta * 54 / 120);
            var handled = e as HandledMouseEventArgs;
            if (handled != null) handled.Handled = true;
        }
    }

    sealed class ScrollTrack : Control
    {
        readonly bool vertical;
        int extent, window, value, dragOffset;
        bool dragging;
        public event Action Changed;
        public int Maximum { get { return Math.Max(0, extent - window); } }
        public int Value { get { return value; } }
        int TrackLength { get { return vertical ? Height : Width; } }
        int ThumbLength { get { return extent == 0 ? TrackLength : Math.Min(TrackLength, Math.Max(18, (int)((long)TrackLength * window / extent))); } }
        int Travel { get { return TrackLength - ThumbLength; } }
        int ThumbStart { get { return Maximum == 0 ? 0 : (int)((long)value * Travel / Maximum); } }

        public ScrollTrack(bool isVertical)
        {
            vertical = isVertical;
            DoubleBuffered = true;
            ResizeRedraw = true;
            SetStyle(ControlStyles.Selectable, true);
            TabStop = true;
            AccessibleName = vertical ? "Vertical scroll" : "Horizontal scroll";
            AccessibleRole = AccessibleRole.ScrollBar;
        }

        public void SetExtent(int visible, int full)
        {
            if (window == visible && extent == full) return;
            window = visible;
            extent = full;
            SetValue(value);
            Invalidate();
        }

        public void Step(int delta) { SetValue(value + delta); }

        void SetValue(int next)
        {
            next = Math.Max(0, Math.Min(Maximum, next));
            if (next == value) return;
            value = next;
            if (Changed != null) Changed();
            Invalidate();
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            Color track = Blend(Surface, SurfaceInk == Color.Black ? Color.White : Color.Black, 0.45);
            e.Graphics.Clear(track);
            var color = Blend(Surface, ContrastingInk(track), dragging || Focused ? 0.65 : 0.46);
            using (var brush = new SolidBrush(color))
            {
                if (vertical) e.Graphics.FillRectangle(brush, 2, ThumbStart, Math.Max(1, Width - 4), ThumbLength);
                else e.Graphics.FillRectangle(brush, ThumbStart, 2, ThumbLength, Math.Max(1, Height - 4));
            }
        }

        protected override void OnMouseDown(MouseEventArgs e)
        {
            base.OnMouseDown(e);
            if (e.Button != MouseButtons.Left) return;
            Focus();
            int at = vertical ? e.Y : e.X;
            if (at < ThumbStart || at >= ThumbStart + ThumbLength)
            {
                Step(at < ThumbStart ? -window : window);
                return;
            }
            dragging = true;
            dragOffset = at - ThumbStart;
            Capture = true;
            Invalidate();
        }

        protected override void OnMouseMove(MouseEventArgs e)
        {
            base.OnMouseMove(e);
            if (dragging && Travel > 0) SetValue((int)((long)((vertical ? e.Y : e.X) - dragOffset) * Maximum / Travel));
        }

        protected override void OnMouseUp(MouseEventArgs e)
        {
            base.OnMouseUp(e);
            if (e.Button == MouseButtons.Left) { Capture = false; dragging = false; Invalidate(); }
        }

        protected override void OnMouseCaptureChanged(EventArgs e) { base.OnMouseCaptureChanged(e); if (!Capture) { dragging = false; Invalidate(); } }
        protected override void OnGotFocus(EventArgs e) { base.OnGotFocus(e); Invalidate(); }
        protected override void OnLostFocus(EventArgs e) { base.OnLostFocus(e); Invalidate(); }
        protected override bool IsInputKey(Keys key)
        {
            return key == Keys.Left || key == Keys.Right || key == Keys.Up || key == Keys.Down ||
                key == Keys.PageDown || key == Keys.PageUp || key == Keys.Home || key == Keys.End || base.IsInputKey(key);
        }

        protected override void OnKeyDown(KeyEventArgs e)
        {
            base.OnKeyDown(e);
            switch (e.KeyCode)
            {
                case Keys.Up: case Keys.Left: Step(-32); break;
                case Keys.Down: case Keys.Right: Step(32); break;
                case Keys.PageUp: Step(-window); break;
                case Keys.PageDown: Step(window); break;
                case Keys.Home: SetValue(0); break;
                case Keys.End: SetValue(Maximum); break;
                default: return;
            }
            e.Handled = true;
        }
    }

    static void RevealInputs(ScrollViewport viewport, Control container)
    {
        foreach (Control child in container.Controls)
        {
            child.GotFocus += delegate { viewport.Reveal(child); };
            if (child.HasChildren && !(child is ScrollViewport)) RevealInputs(viewport, child);
        }
    }

    sealed class ResizePanel : Panel
    {
        public ResizePanel()
        {
            DoubleBuffered = true;
            ResizeRedraw = true;
        }
    }

    sealed class ClipSlider : Control
    {
        int value, maximum = 100;
        public event EventHandler ValueChanged;
        public int SmallChange = 1, LargeChange = 10;
        ClipSlider trimStart, trimEnd, dragHandle;
        Func<int, string> describeValue;

        public void SetTrimHandles(ClipSlider start, ClipSlider end)
        {
            trimStart = start;
            trimEnd = end;
            foreach (var handle in new[] { start, end })
            {
                handle.Visible = false;
                Controls.Add(handle);
                handle.ValueChanged += delegate { Invalidate(); };
            }
        }
        public int Maximum
        {
            get { return maximum; }
            set { maximum = Math.Max(1, value); Value = this.value; Invalidate(); }
        }

        public int Value
        {
            get { return value; }
            set
            {
                int next = Math.Max(0, Math.Min(Maximum, value));
                if (trimStart != null) next = Math.Max(trimStart.Value, Math.Min(trimEnd.Value, next));
                if (this.value == next) return;
                this.value = next;
                RefreshValueDescription();
                Invalidate();
                if (ValueChanged != null) ValueChanged(this, EventArgs.Empty);
            }
        }

        public void SetValueDescription(Func<int, string> describe)
        {
            describeValue = describe;
            RefreshValueDescription();
        }

        public void RefreshValueDescription()
        {
            AccessibleDescription = describeValue == null ? Value + " / " + Maximum : describeValue(Value);
        }

        public ClipSlider()
        {
            DoubleBuffered = true;
            ResizeRedraw = true;
            SetStyle(ControlStyles.Selectable | ControlStyles.SupportsTransparentBackColor, true);
            BackColor = Color.Transparent;
            TabStop = true;
            Height = 23;
            AccessibleRole = AccessibleRole.Slider;
        }

        const int TrackStart = 9;
        int TrackWidth { get { return Math.Max(1, Width - TrackStart - 9); } }
        int HandlePosition(int position) { return TrackStart + (int)Math.Round(TrackWidth * (double)position / Maximum); }

        protected override void OnPaint(PaintEventArgs e)
        {
            base.OnPaint(e);
            int center = Height / 2;
            int thumb = HandlePosition(Value);
            Color handle = Blend(Surface, SurfaceInk, Enabled ? 0.65 : 0.25);
            using (var track = new Pen(Blend(Surface, SurfaceInk, 0.30), 2))
            using (var fill = new SolidBrush(handle))
            {
                e.Graphics.DrawLine(track, TrackStart, center, TrackStart + TrackWidth, center);
                e.Graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
                if (trimStart == null) e.Graphics.FillEllipse(fill, thumb - 6, center - 6, 12, 12);
                else
                {
                    int startX = HandlePosition(trimStart.Value), endX = HandlePosition(trimEnd.Value);
                    using (var range = new Pen(Blend(Surface, SurfaceInk, 0.53), 3))
                        e.Graphics.DrawLine(range, startX, center, endX, center);
                    e.Graphics.FillEllipse(fill, startX - 6, center - 6, 12, 12);
                    e.Graphics.FillEllipse(fill, endX - 6, center - 6, 12, 12);
                    using (var playhead = new SolidBrush(SurfaceInk))
                        e.Graphics.FillRectangle(playhead, thumb - 1, center - 12, 3, 24);
                }
            }
            if (Focused && ShowFocusCues) ControlPaint.DrawFocusRectangle(e.Graphics, ClientRectangle);
        }

        void Seek(int x)
        {
            double fraction = Math.Max(0, Math.Min(1, (double)(x - TrackStart) / TrackWidth));
            (dragHandle ?? this).Value = (int)Math.Round(fraction * Maximum);
        }

        protected override void OnMouseDown(MouseEventArgs e)
        {
            base.OnMouseDown(e);
            if (e.Button != MouseButtons.Left || e.X < TrackStart - 8) return;
            Focus();
            dragHandle = this;
            if (trimStart != null && Math.Abs(e.Y - Height / 2) <= 7)
            {
                int startDistance = Math.Abs(e.X - HandlePosition(trimStart.Value));
                int endDistance = Math.Abs(e.X - HandlePosition(trimEnd.Value));
                if (Math.Min(startDistance, endDistance) <= 8)
                    dragHandle = startDistance < endDistance ||
                        (startDistance == endDistance && e.X < HandlePosition(trimEnd.Value)) ? trimStart : trimEnd;
            }
            Capture = true;
            if (dragHandle == this) Seek(e.X);
        }

        protected override void OnMouseMove(MouseEventArgs e)
        {
            base.OnMouseMove(e);
            if (Capture && e.Button == MouseButtons.Left) Seek(e.X);
        }

        protected override void OnMouseUp(MouseEventArgs e)
        {
            base.OnMouseUp(e);
            if (Capture && e.Button == MouseButtons.Left) Capture = false;
            dragHandle = null;
        }

        protected override bool IsInputKey(Keys key)
        {
            switch (key & Keys.KeyCode)
            {
                case Keys.Left: case Keys.Right: case Keys.Up: case Keys.Down:
                case Keys.Home: case Keys.End: case Keys.PageUp: case Keys.PageDown: return true;
                default: return base.IsInputKey(key);
            }
        }

        protected override void OnKeyDown(KeyEventArgs e)
        {
            base.OnKeyDown(e);
            switch (e.KeyCode)
            {
                case Keys.Left: case Keys.Down: Value = (int)Math.Max(0L, (long)Value - SmallChange); break;
                case Keys.Right: case Keys.Up: Value = (int)Math.Min(Maximum, (long)Value + SmallChange); break;
                case Keys.PageDown: Value = (int)Math.Max(0L, (long)Value - LargeChange); break;
                case Keys.PageUp: Value = (int)Math.Min(Maximum, (long)Value + LargeChange); break;
                case Keys.Home: Value = 0; break;
                case Keys.End: Value = Maximum; break;
                default: return;
            }
            e.Handled = true;
        }

        protected override void OnGotFocus(EventArgs e) { base.OnGotFocus(e); Invalidate(); }
        protected override void OnLostFocus(EventArgs e) { base.OnLostFocus(e); Invalidate(); }
    }

    static ScrollViewport WrapDialogBody(Form form, int footerHeight, Size? minimumBodySize)
    {
        var initial = form.ClientSize;
        var body = new ResizePanel { Size = new Size(initial.Width, Math.Max(0, initial.Height - footerHeight)) };
        var controls = form.Controls.Cast<Control>().ToArray();
        foreach (Control control in controls) body.Controls.Add(control);
        var viewport = new ScrollViewport { Dock = DockStyle.Fill, Tag = minimumBodySize ?? body.Size };
        viewport.Attach(body, delegate(Size space) { return (Size)viewport.Tag; });
        RevealInputs(viewport, body);
        form.Controls.Add(viewport);
        return viewport;
    }

    static void EnableDialogResize(Form form)
    {
        form.FormBorderStyle = FormBorderStyle.Sizable;
        form.MinimumSize = new Size(325, 175);
        form.MaximizeBox = true;
        form.SizeGripStyle = SizeGripStyle.Show;
    }
}
