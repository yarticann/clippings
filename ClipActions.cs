using System;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.VisualBasic.FileIO;

sealed partial class ReplayShelf
{
    [StructLayout(LayoutKind.Sequential)]
    struct RecycleBinInfo
    {
        public int Size;
        public long Bytes;
        public long Count;
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    static extern int SHQueryRecycleBin(string rootPath, ref RecycleBinInfo info);

    ContextMenuStrip ClipMenu(FileInfo file)
    {
        var menu = CreateThemedMenu();
        menu.Items.Add("Rename…", null, delegate { RunClipAction(() => RenameClip(file)); });
        menu.Items.Add("Duplicate", null, async delegate
        {
            menu.Enabled = false;
            try
            {
                await Task.Run(() => DuplicateClip(file.FullName));
                RefreshLibrary();
            }
            catch (Exception error) { ReportFailure("Clip action failed", error); }
            finally { if (!menu.IsDisposed) menu.Enabled = true; }
        });
        menu.Items.Add("Trim…", null, async delegate
        {
            try { await TrimClip(file); }
            catch (Exception error) { ReportFailure("Trim could not open", error); }
        });
        menu.Items.Add("Open file location", null, delegate
        {
            RunClipAction(() => Process.Start("explorer.exe", "/select," + Quote(file.FullName)), false);
        });
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add("Delete…", null, delegate { RunClipAction(() => DeleteClip(file)); });
        return menu;
    }

    ContextMenuStrip CreateThemedMenu()
    {
        var menu = new ContextMenuStrip { BackColor = Surface, ForeColor = SurfaceInk, ShowImageMargin = false,
            Padding = new Padding(5), Renderer = new ToolStripProfessionalRenderer(new MenuColors()) };
        menu.Opening += delegate
        {
            menu.BackColor = Surface;
            menu.ForeColor = SurfaceInk;
            foreach (ToolStripItem item in menu.Items) item.ForeColor = SurfaceInk;
        };
        menu.ItemAdded += delegate(object sender, ToolStripItemEventArgs args)
        {
            var item = args.Item;
            item.ForeColor = SurfaceInk;
            if (!(item is ToolStripMenuItem)) return;
            item.Padding = new Padding(12, 7, 12, 7);
            item.Font = Font;
        };
        return menu;
    }

    sealed class MenuColors : ProfessionalColorTable
    {
        public override Color ToolStripDropDownBackground { get { return Surface; } }
        public override Color MenuBorder { get { return AccentBorder; } }
        public override Color MenuItemSelected { get { return SelectedAccent; } }
        public override Color MenuItemBorder { get { return AccentBorder; } }
        public override Color SeparatorDark { get { return AccentBorder; } }
        public override Color SeparatorLight { get { return SeparatorDark; } }
    }

    void RunClipAction(Action action, bool refresh = true)
    {
        try
        {
            action();
            if (refresh) RefreshLibrary();
        }
        catch (Exception error) { ReportFailure("Clip action failed", error); }
    }

    static string RenamePath(string source, string name)
    {
        name = name.Trim();
        if (name.EndsWith(".mp4", StringComparison.OrdinalIgnoreCase)) name = name.Substring(0, name.Length - 4);
        if (String.IsNullOrWhiteSpace(name) || name.EndsWith(".") || name.EndsWith(" ") || name.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
            throw new ActionableError("Enter a valid Windows filename.");
        string stem = name.Split('.')[0].TrimEnd().ToUpperInvariant();
        if (new[] { "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$" }.Contains(stem) ||
            (stem.Length == 4 && (stem.StartsWith("COM") || stem.StartsWith("LPT")) && "123456789¹²³".Contains(stem[3])))
            throw new ActionableError("That filename is reserved by Windows.");
        return Path.Combine(Path.GetDirectoryName(source), name + Path.GetExtension(source));
    }

    static void MoveClip(string source, string name)
    {
        string target = RenamePath(source, name);
        if (target == source) return;
        if (!String.Equals(target, source, StringComparison.OrdinalIgnoreCase))
        {
            if (File.Exists(target)) throw new ActionableError("A clip with that name already exists.");
            File.Move(source, target);
            return;
        }
        string pending = Path.Combine(Path.GetDirectoryName(source), Guid.NewGuid().ToString("N") + ".partial");
        File.Move(source, pending);
        try { File.Move(pending, target); }
        catch { File.Move(pending, source); throw; }
    }

    void RenameClip(FileInfo file)
    {
        using (var dialog = PreferencesWindow("Rename clip", new Size(480, 112)))
        {
            var entry = new TextBox { Left = 17, Top = 15, Width = 446, Anchor = AnchorStyles.Top | AnchorStyles.Left | AnchorStyles.Right, Text = Path.GetFileNameWithoutExtension(file.Name), AccessibleName = "Clip name" };
            dialog.Controls.Add(entry);
            dialog.Shown += delegate { entry.Focus(); entry.SelectAll(); };
            Button save;
            DialogFooter(dialog, "Rename", out save);
            save.Enabled = false;
            entry.TextChanged += delegate
            {
                save.Enabled = !String.IsNullOrWhiteSpace(entry.Text) &&
                    !String.Equals(entry.Text.Trim(), Path.GetFileNameWithoutExtension(file.Name), StringComparison.Ordinal);
            };
            save.Click += delegate
            {
                try { MoveClip(file.FullName, entry.Text); dialog.DialogResult = DialogResult.OK; }
                catch (Exception error) { ReportFailure("Rename failed", error); }
            };
            ShowAnimatedDialog(dialog, this);
        }
    }

    static string NextClipPath(string source, string suffix)
    {
        string dir = Path.GetDirectoryName(source);
        string name = Path.GetFileNameWithoutExtension(source) + suffix;
        string path = Path.Combine(dir, name + ".mp4");
        for (int number = 2; File.Exists(path); number++) path = Path.Combine(dir, name + " " + number + ".mp4");
        return path;
    }

    static string DuplicateClip(string source)
    {
        string pending = Path.Combine(Path.GetDirectoryName(source), Guid.NewGuid().ToString("N") + ".partial");
        try
        {
            File.Copy(source, pending);
            string target = NextClipPath(source, " - copy");
            File.Move(pending, target);
            return target;
        }
        finally { File.Delete(pending); }
    }

    void DeleteClip(FileInfo file)
    {
        var bin = new RecycleBinInfo { Size = Marshal.SizeOf(typeof(RecycleBinInfo)) };
        string root = Path.GetPathRoot(file.FullName);
        bool canRecycle = new DriveInfo(root).DriveType == DriveType.Fixed && SHQueryRecycleBin(root, ref bin) == 0;
        using (var dialog = PreferencesWindow("Delete clip", new Size(560, 158)))
        {
            var name = new Label { Text = file.Name, Left = 16, Top = 16, Width = 528, Height = 26, AutoEllipsis = true, UseMnemonic = false };
            var warning = new Label
            {
                Text = (canRecycle ? "" : "The Recycle Bin is unavailable for this drive. ") + "Permanent deletion cannot be undone.",
                Left = 16, Top = 51, Width = 528, Height = 42, ForeColor = Muted
            };
            dialog.Controls.Add(name);
            dialog.Controls.Add(warning);
            Button recycle;
            var footer = DialogFooter(dialog, "Move to Recycle Bin", out recycle);
            recycle.Width = 159;
            recycle.Enabled = canRecycle;
            recycle.DialogResult = DialogResult.Yes;
            var permanent = new SmoothButton { DialogResult = DialogResult.No };
            StyleButton(permanent, "Delete permanently", 157);
            footer.Controls.Add(permanent);
            dialog.AcceptButton = dialog.CancelButton;
            dialog.Shown += delegate { dialog.ActiveControl = (Control)dialog.CancelButton; };
            var choice = ShowAnimatedDialog(dialog, this);
            if (choice == DialogResult.No) File.Delete(file.FullName);
            else if (choice == DialogResult.Yes)
            {
                try { FileSystem.DeleteFile(file.FullName, UIOption.AllDialogs, RecycleOption.SendToRecycleBin); }
                catch (OperationCanceledException) { }
            }
        }
    }

    static double ClipSeconds(string path)
    {
        string response = RunTool("ffprobe.exe", "-v error -show_entries format=duration -of csv=p=0 " + Quote(path));
        double length;
        if (!Double.TryParse(response.Trim(), NumberStyles.Float, CultureInfo.InvariantCulture, out length) || Double.IsNaN(length) || length <= 0)
            throw new ActionableError("Could not read clip duration.");
        return length;
    }

    static Image TrimPreview(string path, decimal position)
    {
        string frame = Path.Combine(Data, "preview-" + Guid.NewGuid().ToString("N") + ".jpg");
        try
        {
            RunTool("ffmpeg.exe", "-v error -ss " + position.ToString(CultureInfo.InvariantCulture) + " -i " + Quote(path) +
                " -frames:v 1 -vf scale=540:-2 -q:v 4 -update 1 " + Quote(frame));
            using (var image = Image.FromFile(frame)) return new Bitmap(image);
        }
        finally { File.Delete(frame); }
    }

    sealed class TrimDestination
    {
        public string Path;
        public bool ReplaceOriginal;
    }

    TrimDestination ChooseTrimDestination(Form owner, FileInfo file)
    {
        using (var dialog = PreferencesWindow("Save trimmed clip", new Size(530, 221)))
        {
            var originalName = Path.GetFileNameWithoutExtension(file.Name);
            var copyName = Path.GetFileNameWithoutExtension(NextClipPath(file.FullName, " - trimmed"));
            var entry = new TextBox { Left = 17, Top = 37, Width = 496, Anchor = AnchorStyles.Top | AnchorStyles.Left | AnchorStyles.Right, Text = copyName, AccessibleName = "Trimmed clip name" };
            var copy = new RadioButton { Left = 17, Top = 73, Width = 190, Text = "Save as copy", Checked = true };
            var replace = new RadioButton { Left = 17, Top = 103, Width = 210, Text = "Overwrite original" };
            var message = new Label { Left = 17, Top = 138, Width = 496, Height = 30, ForeColor = Muted };
            dialog.Controls.Add(new Label { Text = "Clip name", Left = 17, Top = 13, Width = 100 });
            dialog.Controls.Add(entry);
            dialog.Controls.Add(copy);
            dialog.Controls.Add(replace);
            dialog.Controls.Add(message);
            replace.CheckedChanged += delegate
            {
                if (replace.Checked && entry.Text == copyName) entry.Text = originalName;
                else if (!replace.Checked && entry.Text == originalName) entry.Text = copyName;
            };
            dialog.Shown += delegate { entry.Focus(); entry.SelectAll(); };
            TrimDestination destination = null;
            Button save;
            DialogFooter(dialog, "Save", out save);
            entry.TextChanged += delegate { save.Enabled = !String.IsNullOrWhiteSpace(entry.Text); };
            save.Click += delegate
            {
                try
                {
                    string target = RenamePath(file.FullName, entry.Text);
                    bool same = String.Equals(target, file.FullName, StringComparison.OrdinalIgnoreCase);
                    if (same && copy.Checked)
                        throw new ActionableError("Choose a different name for the copy.");
                    if (!same && File.Exists(target))
                        throw new ActionableError("A different clip already has that name.");
                    if (replace.Checked && MessageBox.Show(dialog, "Replace “" + file.Name +
                        "” with the trimmed clip? This cannot be undone.", "Overwrite original",
                        MessageBoxButtons.YesNo, MessageBoxIcon.Warning, MessageBoxDefaultButton.Button2) != DialogResult.Yes) return;
                    destination = new TrimDestination { Path = target, ReplaceOriginal = replace.Checked };
                    dialog.DialogResult = DialogResult.OK;
                }
                catch (Exception error) { message.Text = ExplainFailure("Trim options could not be applied", error); }
            };
            return ShowAnimatedDialog(dialog, owner) == DialogResult.OK ? destination : null;
        }
    }

    static async Task<string> ExportTrim(string source, decimal start, decimal end, TrimDestination destination = null)
    {
        var available = await Encoders.Value;
        var encoder = available.FirstOrDefault(item => item.Codecs.Contains("h264"));
        if (encoder == null) throw new ActionableError("No encoder is available for trim export.");
        return await Task.Run(delegate
        {
            string pending = Path.Combine(Path.GetDirectoryName(source), Guid.NewGuid().ToString("N") + ".partial");
            try
            {
                var original = new FileInfo(source);
                long originalLength = original.Length;
                DateTime originalWrite = original.LastWriteTimeUtc;
                RunTool("ffmpeg.exe", "-v error -ss " + start.ToString(CultureInfo.InvariantCulture) + " -i " + Quote(source) +
                    " -t " + (end - start).ToString(CultureInfo.InvariantCulture) + " -map 0:v:0 -map 0:a? -pix_fmt " +
                    (encoder.Id == "qsv" || encoder.Id == "amf" ? "nv12 " : "yuv420p ") +
                    EncodeOptions(encoder, "h264", "Constant quality", 25, 19, "Balanced") +
                    " -c:a aac -b:a 192k -movflags +faststart -f mp4 " + Quote(pending), 600000);
                string output = destination == null ? NextClipPath(source, " - trimmed") : destination.Path;
                if (destination == null || !destination.ReplaceOriginal)
                {
                    File.Move(pending, output);
                    return output;
                }

                string framePacket = RunTool("ffprobe.exe", "-v error -select_streams v:0 -read_intervals %+#1 -show_entries packet=size -of csv=p=0 " + Quote(pending));
                int packetSize;
                if (!Int32.TryParse(framePacket.Trim(), out packetSize) || packetSize <= 0)
                    throw new ActionableError("The selected range produced no video. The original was preserved.");
                original.Refresh();
                if (!original.Exists || original.Length != originalLength || original.LastWriteTimeUtc != originalWrite)
                    throw new ActionableError("The original clip changed during export. It was preserved.");

                if (String.Equals(source, output, StringComparison.OrdinalIgnoreCase))
                {
                    File.Replace(pending, source, null);
                    return source;
                }

                // Place the new file first. If removing the original fails, undo the new placement.
                File.Move(pending, output);
                try { File.Delete(source); }
                catch
                {
                    File.Delete(output);
                    throw;
                }
                return output;
            }
            finally { File.Delete(pending); }
        });
    }

    [DllImport("user32.dll", SetLastError = true)]
    static extern IntPtr SetParent(IntPtr child, IntPtr parent);
    [DllImport("user32.dll", EntryPoint = "GetWindowLongW")]
    static extern int GetPreviewWindowStyle(IntPtr window, int index);
    [DllImport("user32.dll", EntryPoint = "SetWindowLongW")]
    static extern int SetPreviewWindowStyle(IntPtr window, int index, int value);
    [DllImport("user32.dll")]
    static extern bool SetWindowPos(IntPtr window, IntPtr insertAfter, int x, int y, int width, int height, uint flags);
    [DllImport("user32.dll")]
    static extern IntPtr GetParent(IntPtr window);

    static string VideoTimestamp(decimal seconds)
    {
        long whole = (long)Decimal.Truncate(seconds);
        long minutes = whole / 60;
        return minutes < 60
            ? String.Format("{0}:{1:00}", minutes, whole % 60)
            : String.Format("{0}:{1:00}:{2:00}", minutes / 60, minutes % 60, whole % 60);
    }

    sealed class TimestampInput : NumericUpDown
    {
        protected override void UpdateEditText()
        {
            if (UserEdit) ValidateEditText();
            ChangingText = true;
            Text = VideoTimestamp(Value);
        }

        protected override void ValidateEditText()
        {
            string input = Text.Trim();
            UserEdit = false;
            decimal seconds;
            if (input != VideoTimestamp(Value) && TryReadTimestamp(input, out seconds))
                Value = Math.Min(Maximum, seconds);
            UpdateEditText();
        }

        static bool TryReadTimestamp(string input, out decimal seconds)
        {
            seconds = 0;
            var parts = input.Split(':');
            if (parts.Length != 2 && parts.Length != 3) return false;
            for (int index = 0; index < parts.Length; index++)
            {
                int part;
                if (!Int32.TryParse(parts[index], NumberStyles.None, CultureInfo.InvariantCulture, out part) ||
                    (index > 0 && part >= 60)) return false;
                seconds = seconds * 60 + part;
            }
            return true;
        }

        protected override void OnTextBoxKeyPress(object sender, KeyPressEventArgs e)
        {
            e.Handled = !Char.IsControl(e.KeyChar) && !Char.IsDigit(e.KeyChar) && e.KeyChar != ':';
        }

        public override void UpButton()
        {
            if (UserEdit) ValidateEditText();
            base.UpButton();
        }

        public override void DownButton()
        {
            if (UserEdit) ValidateEditText();
            base.DownButton();
        }
    }

    static NumericUpDown TrimTimeInput(int left, decimal maximum, decimal value, string label, bool exact)
    {
        var input = exact ? new NumericUpDown() : new TimestampInput();
        input.SetBounds(left, 393, 102, input.Height);
        input.Maximum = maximum;
        input.DecimalPlaces = exact ? 2 : 0;
        input.Increment = exact ? 0.1m : 1m;
        input.Value = value;
        input.AccessibleName = label;
        return input;
    }

    async Task TrimClip(FileInfo file)
    {
        double length = await Task.Run(() => ClipSeconds(file.FullName));
        using (var dialog = PreferencesWindow("Trim clip", new Size(654, 522)))
        using (var debounce = new System.Windows.Forms.Timer { Interval = 140 })
        using (var playbackClock = new System.Windows.Forms.Timer { Interval = 100 })
        {
            var picture = new PictureBox { Left = 16, Top = 12, Width = 622, Height = 290, BackColor = Color.Black, SizeMode = PictureBoxSizeMode.Zoom, AccessibleName = "Clip preview" };
            dialog.Controls.Add(picture);
            int ticks = Math.Max(1, (int)Math.Min(Int32.MaxValue, Math.Floor(length * 100)));
            var trimStart = new ClipSlider { Maximum = ticks, SmallChange = 10, LargeChange = 100 };
            var trimEnd = new ClipSlider { Maximum = ticks, Value = ticks, SmallChange = 10, LargeChange = 100 };
            var scrub = new ClipSlider { Maximum = ticks, AccessibleName = "Trim timeline and playback position", SmallChange = 10, LargeChange = 100 };
            scrub.SetTrimHandles(trimStart, trimEnd);
            dialog.Controls.Add(scrub);
            decimal max = (decimal)length;
            bool exact = settings.MaxPrecision && settings.TrimDecimalSeconds;
            var start = TrimTimeInput(83, max, 0, "Start time", exact);
            var end = TrimTimeInput(250, max, max, "End time", exact);
            Func<decimal, string> previewTime = value => exact ? value.ToString("0.00") + " s" : VideoTimestamp(value);
            dialog.Controls.Add(start);
            dialog.Controls.Add(end);
            var startLabel = new Label { Text = exact ? "Start (s)" : "Start", Left = 17, Width = 65 };
            var endLabel = new Label { Text = exact ? "End (s)" : "End", Left = 191, Width = 59 };
            dialog.Controls.Add(startLabel);
            dialog.Controls.Add(endLabel);
            var markStart = new SmoothButton { Left = 373, Top = 390 };
            var markEnd = new SmoothButton { Left = 508, Top = 390 };
            StyleButton(markStart, "Set start here", 124);
            StyleButton(markEnd, "Set end here", 124);
            Func<int, decimal> sliderTime = value => value == ticks ? max : Math.Min(max, value / 100M);
            Func<int, decimal> scrubTime = value => value == trimStart.Value ? start.Value :
                value == trimEnd.Value ? end.Value : Math.Max(start.Value, Math.Min(end.Value, sliderTime(value)));
            scrub.SetValueDescription(value => previewTime(scrubTime(value)));
            markStart.Click += delegate { start.Value = scrubTime(scrub.Value); };
            markEnd.Click += delegate { end.Value = scrubTime(scrub.Value); };
            Action stopPlayback = null;
            bool syncingTrim = false;
            Action syncTrim = delegate
            {
                if (syncingTrim) return;
                syncingTrim = true;
                try
                {
                    if (stopPlayback != null) stopPlayback();
                    trimStart.Value = Math.Min(ticks, (int)(start.Value * 100));
                    trimEnd.Value = Math.Min(ticks, (int)(end.Value * 100));
                    scrub.Value = scrub.Value;
                    scrub.RefreshValueDescription();
                }
                finally { syncingTrim = false; }
            };
            trimStart.ValueChanged += delegate
            {
                if (syncingTrim) return;
                start.Value = Math.Min(sliderTime(trimStart.Value), Math.Max(0, end.Value - 0.01M));
                syncTrim();
            };
            trimEnd.ValueChanged += delegate
            {
                if (syncingTrim) return;
                end.Value = Math.Max(sliderTime(trimEnd.Value), Math.Min(max, start.Value + 0.01M));
                syncTrim();
            };
            start.ValueChanged += delegate { syncTrim(); };
            end.ValueChanged += delegate { syncTrim(); };
            dialog.Controls.Add(markStart);
            dialog.Controls.Add(markEnd);
            var state = new Label { Left = 17, Top = 438, Width = 610, Height = 27, ForeColor = Muted };
            dialog.Controls.Add(state);

            var play = new SmoothButton { Left = 16, Top = 350 };
            StyleButton(play, "Play from here", 141);
            dialog.Controls.Add(play);
            Process player = null;
            IntPtr playerWindow = IntPtr.Zero;
            long playerPosition = -1;
            Stopwatch openingPlayer = null;
            string playerFailure = null;
            bool followingPlayer = false;
            bool seekPending = false;
            bool exporting = false;
            bool previewBusy = false;
            int loaded = -1;
            Action request = delegate { debounce.Stop(); debounce.Start(); };
            scrub.ValueChanged += delegate
            {
                if (followingPlayer) return;
                if (player != null) seekPending = true;
                request();
            };

            stopPlayback = delegate
            {
                playbackClock.Stop();
                var current = player;
                player = null;
                playerWindow = IntPtr.Zero;
                seekPending = false;
                play.Text = "Play from here";
                if (current == null) return;
                try { if (!current.HasExited) current.Kill(); }
                catch (InvalidOperationException) { }
                finally { current.Dispose(); }
                if (!dialog.IsDisposed) { loaded = -1; request(); }
            };
            playbackClock.Tick += delegate
            {
                if (player == null) return;
                if (player.HasExited)
                {
                    int code = player.ExitCode;
                    stopPlayback();
                    if (code != 0) ReportFailure("Trim playback failed", new IOException(playerFailure ?? "The preview player stopped."));
                    return;
                }
                if (playerWindow == IntPtr.Zero)
                {
                    player.Refresh();
                    var child = player.MainWindowHandle;
                    if (child != IntPtr.Zero)
                    {
                        int style = GetPreviewWindowStyle(child, -16);
                        SetPreviewWindowStyle(child, -16, (style & ~unchecked((int)0x80CF0000)) | 0x40000000);
                        SetParent(child, picture.Handle);
                        if (GetParent(child) != picture.Handle ||
                            !SetWindowPos(child, IntPtr.Zero, 0, 0, picture.Width, picture.Height, 0x0074))
                        {
                            stopPlayback();
                            ReportActionableFailure("Trim playback failed", "Windows could not open the preview inside Trim. Close Trim and try again.");
                            return;
                        }
                        playerWindow = child;
                    }
                    else if (openingPlayer.ElapsedMilliseconds > 6000)
                    {
                        stopPlayback();
                        ReportActionableFailure("Trim playback failed", "The preview player did not open. Close Trim and try again.");
                        return;
                    }
                }
                long centiseconds = System.Threading.Interlocked.Read(ref playerPosition);
                if (centiseconds < 0 || seekPending || scrub.Capture) return;
                followingPlayer = true;
                try { scrub.Value = (int)Math.Min(ticks, centiseconds); }
                finally { followingPlayer = false; }
                state.Text = "Preview at " + previewTime(scrubTime(scrub.Value));
                if (centiseconds >= end.Value * 100M) stopPlayback();
            };
            Action<decimal> playAt = delegate(decimal position)
            {
                if (position >= end.Value) return;
                try
                {
                    string ffplay = Path.Combine(ToolFolder, "ffplay.exe");
                    if (!File.Exists(ffplay)) throw new ActionableError("ffplay.exe is required for in-window playback. Install the full FFmpeg package.");
                    System.Threading.Interlocked.Exchange(ref playerPosition, -1);
                    playerFailure = null;
                    openingPlayer = Stopwatch.StartNew();
                    player = new Process
                    {
                        StartInfo = new ProcessStartInfo(ffplay,
                            "-hide_banner -loglevel error -stats -autoexit -window_title " + Quote("clippings preview") +
                            " -left -32000 -top -32000 -x " + picture.Width + " -y " + picture.Height +
                            " -ss " + position.ToString(CultureInfo.InvariantCulture) + " -i " + Quote(file.FullName) +
                            " -t " + (end.Value - position).ToString(CultureInfo.InvariantCulture))
                        { UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true }
                    };
                    player.ErrorDataReceived += delegate(object sender, DataReceivedEventArgs args)
                    {
                        if (!ReferenceEquals(sender, player) || String.IsNullOrWhiteSpace(args.Data)) return;
                        string line = args.Data.Trim();
                        int space = line.IndexOf(' ');
                        double seconds;
                        if (space > 0 && Double.TryParse(line.Substring(0, space), NumberStyles.Float, CultureInfo.InvariantCulture, out seconds)
                            && !Double.IsInfinity(seconds) && !Double.IsNaN(seconds))
                            System.Threading.Interlocked.Exchange(ref playerPosition, (long)Math.Max(0, seconds * 100));
                        else if (!line.StartsWith("nan", StringComparison.Ordinal)) playerFailure = line;
                    };
                    player.Start();
                    player.BeginErrorReadLine();
                    debounce.Stop();
                    seekPending = false;
                    play.Text = "Stop playback";
                    playbackClock.Start();
                }
                catch (Exception error)
                {
                    stopPlayback();
                    state.Text = ExplainFailure("Trim playback failed", error);
                    SetStatus(state.Text);
                }
            };
            play.Click += delegate
            {
                if (player != null) { stopPlayback(); return; }
                playAt(scrub.Value == trimEnd.Value ? start.Value : scrubTime(scrub.Value));
            };
            dialog.Shown += delegate { request(); };
            debounce.Tick += async delegate
            {
                debounce.Stop();
                if (seekPending && player != null)
                {
                    if (scrub.Capture || (Control.MouseButtons & MouseButtons.Left) != MouseButtons.None) { request(); return; }
                    decimal target = scrub.Value == trimEnd.Value ? end.Value : scrubTime(scrub.Value);
                    stopPlayback();
                    playAt(target);
                    return;
                }
                if (previewBusy || exporting || player != null || scrub.Value == loaded) return;
                previewBusy = true;
                int requested = scrub.Value;
                try
                {
                    decimal position = Math.Max(start.Value, Math.Min(max - 0.01M, scrubTime(requested)));
                    var frame = await Task.Run(() => TrimPreview(file.FullName, position));
                    if (dialog.IsDisposed || player != null || scrub.Value != requested) frame.Dispose();
                    else
                    {
                        var old = picture.Image;
                        picture.Image = frame;
                        if (old != null) old.Dispose();
                        state.Text = "Preview at " + previewTime(scrubTime(requested));
                    }
                }
                catch (Exception error) { if (!dialog.IsDisposed && !exporting) state.Text = ExplainFailure("Trim operation failed", error); }
                finally
                {
                    previewBusy = false;
                    loaded = requested;
                    if (!dialog.IsDisposed && scrub.Value != loaded && !exporting) request();
                }
            };

            Button save;
            DialogFooter(dialog, "Save trim…", out save, minimumBodySize: new Size(390, 330));
            var body = picture.Parent;
            Action layoutPreview = delegate
            {
                bool compact = body.ClientSize.Width < 650;
                int controlsHeight = compact ? 222 : 184;
                int previewWidth = body.ClientSize.Width - 32;
                int previewHeight = body.ClientSize.Height - controlsHeight;
                body.SuspendLayout();
                try
                {
                    picture.SetBounds(16, 12, previewWidth, previewHeight);
                    int bottom = picture.Bottom;
                    scrub.SetBounds(17, bottom + 2, previewWidth, 30);
                    play.Top = bottom + 48;
                    start.Top = end.Top = bottom + 91;
                    startLabel.Top = endLabel.Top = bottom + 95;
                    markStart.Location = new Point(compact ? 16 : 373, bottom + (compact ? 126 : 88));
                    markEnd.Location = new Point(compact ? 151 : 508, markStart.Top);
                    state.SetBounds(17, bottom + (compact ? 174 : 136), previewWidth, state.Height);
                }
                finally { body.ResumeLayout(false); }

            };
            body.ClientSizeChanged += delegate { layoutPreview(); };
            bool playbackResizeQueued = false;
            picture.SizeChanged += delegate
            {
                if (playerWindow == IntPtr.Zero || playbackResizeQueued) return;
                playbackResizeQueued = true;
                picture.BeginInvoke((Action)delegate
                {
                    playbackResizeQueued = false;
                    if (playerWindow != IntPtr.Zero && !picture.IsDisposed)
                        SetWindowPos(playerWindow, IntPtr.Zero, 0, 0, picture.ClientSize.Width, picture.ClientSize.Height, 0x0014);
                });
            };
            layoutPreview();
            Action updateSaveTrim = () => save.Enabled = !exporting && end.Value > start.Value;
            start.ValueChanged += delegate { updateSaveTrim(); };
            end.ValueChanged += delegate { updateSaveTrim(); };
            updateSaveTrim();
            dialog.FormClosing += delegate(object sender, FormClosingEventArgs args) { if (exporting) args.Cancel = true; };
            save.Click += async delegate
            {
                if (end.Value <= start.Value) { state.Text = "End time must be later than start time."; return; }
                stopPlayback();
                var destination = ChooseTrimDestination(dialog, file);
                if (destination == null) return;
                exporting = true;
                play.Enabled = false;
                save.Enabled = false;
                state.Text = "Exporting trimmed copy…";
                try
                {
                    string output = await ExportTrim(file.FullName, start.Value, end.Value, destination);
                    SetStatus("Saved " + Path.GetFileName(output));
                    exporting = false;
                    dialog.DialogResult = DialogResult.OK;
                }
                catch (Exception error) { state.Text = ExplainFailure("Trim export failed", error); }
                finally { exporting = false; updateSaveTrim(); play.Enabled = true; }
            };
            try { if (ShowAnimatedDialog(dialog, this) == DialogResult.OK) RefreshLibrary(); }
            finally
            {
                stopPlayback();
                if (picture.Image != null) picture.Image.Dispose();
            }
        }
    }
}
