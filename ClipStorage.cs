using System;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;

sealed partial class ReplayShelf
{
    readonly ClipStorageBar storageBar = new ClipStorageBar();
    DateTime storageRefreshUtc;
    string storageFolder;
    bool storageReading;

    async void RefreshClipStorage()
    {
        if (smokeMode || exiting || storageReading || !Visible || WindowState == FormWindowState.Minimized) return;
        string folder = Clips;
        if (folder == storageFolder && DateTime.UtcNow < storageRefreshUtc) return;
        storageReading = true;
        storageFolder = folder;
        storageRefreshUtc = DateTime.UtcNow.AddSeconds(15);
        try
        {
            var usage = await Task.Run(() => ClipStorageBar.Read(folder));
            if (!IsDisposed && folder == Clips)
            {
                storageBar.CurrentUsage = usage;
                ApplyStorageDisplay();
            }
        }
        finally { storageReading = false; }
    }

    static readonly string[] StorageUnits = { "B", "KB", "MB", "GB", "TB", "PB", "EB" };
    readonly ToolTip storageDetails = new ToolTip();

    void ApplyStorageDisplay()
    {
        var usage = storageBar.CurrentUsage;
        storageBar.UpdateDisplay(settings.MaxPrecision && settings.StorageExactBytes);
        storageDetails.SetToolTip(storageBar, usage == null ? null :
            "Clips: " + DisplayStorageSize(usage.Clips) + Environment.NewLine +
            "Other: " + DisplayStorageSize(usage.Other) + Environment.NewLine +
            "Free: " + DisplayStorageSize(usage.Free));
    }

    string DisplayStorageSize(ulong bytes)
    {
        return FormatStorageSize(bytes, settings.MaxPrecision && settings.StorageExactBytes);
    }

    static string FormatStorageSize(ulong bytes, bool exact)
    {
        if (exact) return bytes.ToString("N0") + " bytes";
        decimal value = bytes;
        int unit = 0;
        while (unit < StorageUnits.Length - 1 && value >= 1000)
        {
            value /= 1000;
            unit++;
        }
        value = Math.Round(value, 1, MidpointRounding.AwayFromZero);
        if (value >= 1000 && unit < StorageUnits.Length - 1)
        {
            unit++;
            value /= 1000;
        }
        return value.ToString("0.#") + " " + StorageUnits[unit];
    }

    sealed class ClipStorageBar : Control
    {
        static Color ClipsColor { get { return Blend(Surface, SurfaceInk, 0.47); } }
        static Color OtherColor { get { return Blend(Surface, SurfaceInk, 0.23); } }
        static Color FreeColor { get { return Blend(Surface, SurfaceInk, 0.09); } }
        public Usage CurrentUsage { get; set; }
        bool exactBytes;
        public ClipStorageBar()
        {
            SetStyle(ControlStyles.SupportsTransparentBackColor, true);
            BackColor = Color.Transparent;
            DoubleBuffered = true;
            ResizeRedraw = true;
            AccessibleName = "Clip drive storage";
        }

        public sealed class Usage
        {
            public string Drive;
            public ulong Clips, Other, Free, Total;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        static extern bool GetDiskFreeSpaceEx(string directory, out ulong available, out ulong total, out ulong free);

        public static Usage Read(string folder)
        {
            try
            {
                string root = Path.GetPathRoot(folder);
                ulong available, total, free;
                string probe = Directory.Exists(folder) ? folder : root;
                if (String.IsNullOrEmpty(probe) || !GetDiskFreeSpaceEx(probe, out available, out total, out free) || total == 0)
                    return null;

                ulong clips = 0;
                if (Directory.Exists(folder))
                    foreach (var file in new DirectoryInfo(folder).EnumerateFiles("*.mp4"))
                    {
                        try { clips += (ulong)file.Length; }
                        catch (FileNotFoundException) { }
                    }
                available = Math.Min(available, total);
                clips = Math.Min(clips, total - available);
                return new Usage { Drive = root.TrimEnd(Path.DirectorySeparatorChar), Clips = clips,
                    Other = total - available - clips, Free = available, Total = total };
            }
            catch (IOException) { return null; }
            catch (UnauthorizedAccessException) { return null; }
            catch (ArgumentException) { return null; }
        }

        public void UpdateDisplay(bool exact)
        {
            exactBytes = exact;
            var value = CurrentUsage;
            AccessibleDescription = value == null ? "Clip drive storage unavailable" :
                value.Drive + " · Clips " + FormatStorageSize(value.Clips, exactBytes) + ", Other " + FormatStorageSize(value.Other, exactBytes) + ", Free " + FormatStorageSize(value.Free, exactBytes);
            Invalidate();
        }

        static void TextAt(Graphics graphics, string text, Font font, Rectangle bounds, Color color, TextFormatFlags align)
        {
            TextRenderer.DrawText(graphics, text, font, bounds, color,
                align | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            base.OnPaint(e);
            const int inset = 10;
            int width = ClientSize.Width - 2 * inset;
            if (width < 8 || ClientSize.Height < 35) return;
            var g = e.Graphics;
            var value = CurrentUsage;
            Color panel = Blend(BackColorForStorage, ForeColor, 0.055);
            using (var shape = RoundedButtonPath(ClientSize.Width - 2, ClientSize.Height - 2, 1))
            using (var fill = new SolidBrush(panel))
            using (var border = new Pen(Blend(panel, ForeColor, 0.20)))
            {
                g.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
                g.FillPath(fill, shape);
                g.DrawPath(border, shape);
            }

            TextAt(g, value == null ? "Clip drive storage unavailable" : "Clip drive " + value.Drive,
                Font, new Rectangle(inset, 3, width, 21), ForeColor, TextFormatFlags.Left);
            if (value == null) return;

            int clipEnd = (int)Math.Round(width * (double)value.Clips / value.Total);
            int usedEnd = (int)Math.Round(width * (double)(value.Clips + value.Other) / value.Total);
            DrawSegment(g, ClipsColor, inset, clipEnd);
            DrawSegment(g, OtherColor, inset + clipEnd, usedEnd - clipEnd);
            DrawSegment(g, FreeColor, inset + usedEnd, width - usedEnd);
            using (var outline = new Pen(Blend(panel, ForeColor, 0.28)))
                g.DrawRectangle(outline, inset, 25, width - 1, 7);

            Legend(g, "Clips", value.Clips, ClipsColor, inset, width / 3);
            Legend(g, "Other", value.Other, OtherColor, inset + width / 3, width / 3);
            Legend(g, "Free", value.Free, FreeColor, inset + 2 * (width / 3), width - 2 * (width / 3));
        }

        public Color BackColorForStorage { get; set; }

        static void DrawSegment(Graphics graphics, Color color, int x, int width)
        {
            if (width <= 0) return;
            using (var brush = new SolidBrush(color)) graphics.FillRectangle(brush, x, 25, width, 8);
        }

        void Legend(Graphics graphics, string label, ulong bytes, Color color, int left, int width)
        {
            using (var brush = new SolidBrush(color)) graphics.FillRectangle(brush, left, 45, 7, 7);
            using (var pen = new Pen(Blend(BackColorForStorage, ForeColor, 0.45)))
                graphics.DrawRectangle(pen, left, 45, 6, 6);
            TextAt(graphics, label + " " + FormatStorageSize(bytes, exactBytes), Font, new Rectangle(left + 11, 39, Math.Max(0, width - 13), 21),
                ForeColor, TextFormatFlags.Left);
        }
    }
}
