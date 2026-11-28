using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Windows.Forms;
using NAudio.CoreAudioApi;
using NAudio.Wave;
using NAudio.Wave.SampleProviders;

sealed partial class ReplayShelf
{
    sealed class AudioMeter : Control
    {
        int peak;
        public AudioMeter() { DoubleBuffered = true; ResizeRedraw = true; SetStyle(ControlStyles.SupportsTransparentBackColor, true); BackColor = Color.Transparent; AccessibleName = "Live audio level"; }
        public void SetPeak(float value) { int next = Math.Max(0, Math.Min(30, (int)Math.Ceiling(value * 30))); if (peak != next) { peak = next; Invalidate(); } }
        protected override void OnPaint(PaintEventArgs e)
        {
            base.OnPaint(e);
            float step = (Width - 2f) / 30f;
            using (var idle = new SolidBrush(Blend(Surface, SurfaceInk, 0.15)))
            using (var green = new SolidBrush(Color.FromArgb(92, 192, 122)))
            using (var yellow = new SolidBrush(Color.FromArgb(225, 187, 80)))
            using (var red = new SolidBrush(Color.FromArgb(225, 103, 103)))
                for (int i = 0; i < 30; i++)
                    e.Graphics.FillRectangle(i >= peak ? idle : i < 21 ? green : i < 27 ? yellow : red, 1 + i * step, 5, Math.Max(1, step - 2), Math.Max(2, Height - 10));
        }
    }

    static void RoundPanel(Control panel)
    {
        Action round = delegate {
            if (panel.Width < 2 || panel.Height < 2) return;
            using (var shape = RoundedButtonPath(panel.Width, panel.Height, 0)) {
                var old = panel.Region;
                panel.Region = new Region(shape);
                if (old != null) old.Dispose();
            }
        };
        panel.SizeChanged += delegate { round(); };
        round();
    }

    sealed class AudioManagerRow : IDisposable
    {
        public string Id, Name;
        public bool Available;
        public MMDevice Device;
        public CheckBox Selected;
        public ComboBox Role;
        public ClipSlider Gain;
        public AudioMeter Meter;
        public Button Test;
        public void Dispose() { if (Device != null) Device.Dispose(); }
    }

    static int SavedGain(AudioOutputPreference[] values, string id, int defaultValue)
    {
        var item = (values ?? new AudioOutputPreference[0]).FirstOrDefault(x => x != null && x.DeviceId == id);
        return Math.Max(0, Math.Min(200, item == null ? defaultValue : item.Level));
    }

    ShelfSettings ManageAudio(Form owner, ShelfSettings draft, bool microphones)
    {
        var result = draft.CloneForSetup();
        var rows = new List<AudioManagerRow>();
        var flow = microphones ? DataFlow.Capture : DataFlow.Render;
        var deviceList = new MMDeviceEnumerator();
        var meterSources = new Dictionary<string, WasapiCapture>(StringComparer.OrdinalIgnoreCase);
        WasapiCapture testSource = null;
        WasapiOut monitor = null;
        VolumeSampleProvider monitorGain = null;
        AudioManagerRow testing = null;
        bool updating = false;
        try
        {
            MMDevice defaultDevice = null;
            try { defaultDevice = deviceList.GetDefaultAudioEndpoint(flow, Role.Multimedia); } catch (Exception error) { System.Diagnostics.Debug.WriteLine(error); }
            rows.Add(new AudioManagerRow { Id = "", Name = "Windows default" + (defaultDevice == null ? " (unavailable)" : " - " + defaultDevice.FriendlyName), Available = defaultDevice != null, Device = defaultDevice });
            foreach (var device in deviceList.EnumerateAudioEndPoints(flow, DeviceState.Active))
                rows.Add(new AudioManagerRow { Id = device.ID, Name = device.FriendlyName, Available = true, Device = device });
            var saved = microphones ? new[] { draft.MicDevice, draft.FallbackMicDevice } : new[] { draft.PlaybackDevice }.Concat((draft.ExtraOutputs ?? new AudioOutputPreference[0]).Where(x => x != null).Select(x => x.DeviceId));
            var savedLevels = microphones ? draft.MicDeviceLevels : draft.OutputDeviceLevels;
            foreach (string id in saved.Concat((savedLevels ?? new AudioOutputPreference[0]).Where(x => x != null).Select(x => x.DeviceId)).Where(x => !String.IsNullOrEmpty(x)).Distinct())
            {
                if (rows.Any(x => x.Id == id)) continue;
                string name = "Disconnected device";
                try { using (var device = deviceList.GetDevice(id)) name = device.FriendlyName + " (disconnected)"; } catch (Exception error) { System.Diagnostics.Debug.WriteLine(error); }
                rows.Add(new AudioManagerRow { Id = id, Name = name });
            }

            using (var dialog = new Form { Text = microphones ? "Manage microphones" : "Manage outputs", StartPosition = FormStartPosition.CenterParent, ClientSize = new Size(700, 520), MinimumSize = new Size(550, 340), ShowInTaskbar = false, Font = new Font("Segoe UI", 11) })
            using (var timer = new System.Windows.Forms.Timer { Interval = 100 })
            using (var tip = new ToolTip())
            {
                dialog.BackColor = owner.BackColor; dialog.ForeColor = owner.ForeColor;
                var shell = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 3, Padding = new Padding(15) };
                shell.RowStyles.Add(new RowStyle(SizeType.Absolute, 73));
                shell.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
                shell.RowStyles.Add(new RowStyle(SizeType.Absolute, 48));
                var heading = new Panel { Dock = DockStyle.Fill };
                var title = new Label { Text = dialog.Text, Font = new Font("Segoe UI", 18, FontStyle.Bold), Dock = DockStyle.Top, Height = 34 };
                var description = new Label { Text = microphones ? "Choose a primary mic, an optional fallback, and test each individually." : "Select the playback devices to include in your clips.", Dock = DockStyle.Fill };
                heading.Controls.Add(description); heading.Controls.Add(title);
                shell.Controls.Add(heading, 0, 0);
                var viewport = new ScrollViewport { Dock = DockStyle.Fill };
                var list = new Panel();
                viewport.Attach(list, delegate(Size space) {
                    int y = 0;
                    foreach (Control card in list.Controls) { card.SetBounds(0, y, Math.Max(390, space.Width - 8), card.Height); y += card.Height + 9; }
                    return new Size(Math.Max(398, space.Width), y);
                });
                shell.Controls.Add(viewport, 0, 1);
                var footer = new FlowLayoutPanel { Dock = DockStyle.Fill, FlowDirection = FlowDirection.RightToLeft, WrapContents = false };
                var apply = new SmoothButton(); StyleButton(apply, "Apply", 104); ThemeAccent(apply, true);
                var cancel = new SmoothButton { DialogResult = DialogResult.Cancel }; StyleButton(cancel, "Cancel", 104);
                footer.Controls.Add(apply); footer.Controls.Add(cancel);
                shell.Controls.Add(footer, 0, 2); dialog.Controls.Add(shell); dialog.CancelButton = cancel;

                Action stopTest = delegate {
                    var outp = monitor; monitor = null; monitorGain = null;
                    if (outp != null) outp.Dispose();
                    var source = testSource; testSource = null;
                    if (source != null) source.Dispose();
                    if (testing != null) { testing.Test.Text = "Test mic"; testing = null; }
                };
                foreach (var row in rows)
                {
                    var card = new TableLayoutPanel { ColumnCount = 3, RowCount = microphones ? 3 : 2, Height = microphones ? 128 : 91, Padding = new Padding(12, 8, 12, 8), Margin = Padding.Empty };
                    ThemeAccent(card); RoundPanel(card);
                    card.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 58));
                    card.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 42));
                    card.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 63));
                    card.RowStyles.Add(new RowStyle(SizeType.Absolute, 35));
                    card.RowStyles.Add(new RowStyle(SizeType.Absolute, 32));
                    if (microphones) card.RowStyles.Add(new RowStyle(SizeType.Absolute, 39));
                    var name = new Label { Text = row.Name, Font = new Font("Segoe UI", 11, FontStyle.Bold), Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft, AutoEllipsis = true };
                    tip.SetToolTip(name, row.Name);
                    int level;
                    if (microphones)
                    {
                        string role = row.Id == draft.MicDevice ? "Primary" : row.Id == draft.FallbackMicDevice ? "Fallback" : "Unused";
                        row.Role = Choice(new object[] { "Unused", "Primary", "Fallback" }, role == "Primary" ? 1 : role == "Fallback" ? 2 : 0);
                        row.Role.MaximumSize = new Size(145, 0); row.Role.Anchor = AnchorStyles.Right;
                        row.Role.AccessibleName = row.Name + " microphone role";
                        card.Controls.Add(name, 0, 0);
                        card.Controls.Add(row.Role, 1, 0); card.SetColumnSpan(row.Role, 2);
                        level = SavedGain(draft.MicDeviceLevels, row.Id, role == "Primary" ? draft.MicLevel : role == "Fallback" ? (draft.FallbackMicLevel ?? draft.MicLevel) : 75);
                        row.Role.SelectedIndexChanged += delegate {
                            if (updating || row.Role.SelectedIndex == 0) return;
                            updating = true;
                            try { foreach (var other in rows) if (other != row && other.Role != null && other.Role.SelectedIndex == row.Role.SelectedIndex) other.Role.SelectedIndex = 0; }
                            finally { updating = false; }
                        };
                    }
                    else
                    {
                        var extra = (draft.ExtraOutputs ?? new AudioOutputPreference[0]).FirstOrDefault(x => x != null && x.DeviceId == row.Id);
                        bool selected = row.Id == draft.PlaybackDevice || extra != null;
                        row.Selected = new CheckBox { Text = row.Name, Checked = selected, Dock = DockStyle.Fill, Font = name.Font, AutoEllipsis = true };
                        tip.SetToolTip(row.Selected, row.Name);
                        card.Controls.Add(row.Selected, 0, 0); card.SetColumnSpan(row.Selected, 3);
                        name.Dispose();
                        level = SavedGain(draft.OutputDeviceLevels, row.Id, row.Id == draft.PlaybackDevice ? draft.PlaybackLevel : extra != null ? extra.Level : 100);
                    }
                    row.Meter = new AudioMeter { Dock = DockStyle.Fill, Margin = new Padding(0, 2, 12, 2), AccessibleName = row.Name + " live level" };
                    row.Gain = new ClipSlider { Maximum = 200, Value = level, Dock = DockStyle.Fill, AccessibleName = row.Name + " clip volume" };
                    row.Gain.SetValueDescription(x => x + "%");
                    var value = new Label { Text = level + "%", Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleRight };
                    row.Gain.ValueChanged += delegate { value.Text = row.Gain.Value + "%"; if (testing == row && monitorGain != null) monitorGain.Volume = row.Gain.Value / 100f; };
                    card.Controls.Add(row.Meter, 0, 1); card.Controls.Add(row.Gain, 1, 1); card.Controls.Add(value, 2, 1);
                    if (microphones)
                    {
                        var actions = new FlowLayoutPanel { Dock = DockStyle.Fill, WrapContents = false, Margin = Padding.Empty };
                        row.Test = new SmoothButton(); StyleButton(row.Test, "Test mic", 107); row.Test.Enabled = row.Available;
                        var hear = new CheckBox { Text = "Hear my mic (headphones)", AutoSize = true, Margin = new Padding(8, 9, 0, 0) };
                        actions.Controls.Add(row.Test); actions.Controls.Add(hear);
                        card.Controls.Add(actions, 0, 2); card.SetColumnSpan(actions, 3);
                        row.Test.Click += delegate {
                            if (testing == row) { stopTest(); return; }
                            stopTest();
                            try {
                                testing = row; row.Test.Text = "Stop test";
                                testSource = new WasapiCapture(row.Device, false, 60);
                                var source = testSource;
                                var format = source.WaveFormat;
                                var extended = format as WaveFormatExtensible;
                                var buffer = new BufferedWaveProvider(extended == null ? format : extended.ToStandardWaveFormat()) { BufferDuration = TimeSpan.FromMilliseconds(180), DiscardOnBufferOverflow = true };
                                source.DataAvailable += delegate(object sender, WaveInEventArgs e) { if (monitor != null && testSource == source) buffer.AddSamples(e.Buffer, 0, e.BytesRecorded); };
                                source.RecordingStopped += delegate(object sender, StoppedEventArgs e) {
                                    if (dialog.IsDisposed || !dialog.IsHandleCreated) return;
                                    try { dialog.BeginInvoke(new Action(delegate { if (testSource == source) { stopTest(); if(e.Exception != null) ReportFailure("Microphone test failed", e.Exception); } })); } catch (InvalidOperationException) { }
                                };
                                source.StartRecording();
                                if (hear.Checked) { monitorGain = new VolumeSampleProvider(buffer.ToSampleProvider()) { Volume = row.Gain.Value / 100f }; monitor = new WasapiOut(AudioClientShareMode.Shared, true, 50); monitor.Init(new SampleToWaveProvider(monitorGain)); monitor.Play(); }
                            } catch (Exception error) { stopTest(); ReportFailure("Microphone test failed", error); }
                        };
                        hear.CheckedChanged += delegate { if (testing == row) { stopTest(); row.Test.PerformClick(); } };
                    }
                    list.Controls.Add(card);
                }
                apply.Click += delegate {
                    if (microphones) {
                        var primary = rows.FirstOrDefault(x => x.Role.SelectedIndex == 1);
                        var fallback = rows.FirstOrDefault(x => x.Role.SelectedIndex == 2);
                        if (primary == null) { MessageBox.Show(dialog, "Choose a primary microphone. You can turn capture off in Audio settings.", AppName); return; }
                        if (fallback != null && primary.Device != null && fallback.Device != null && primary.Device.ID == fallback.Device.ID) { MessageBox.Show(dialog, "Choose two different microphones for primary and fallback.", AppName); return; }
                        result.MicDevice = primary.Id; result.MicLevel = primary.Gain.Value;
                        result.FallbackMicDevice = fallback == null ? null : fallback.Id; result.FallbackMicLevel = fallback == null ? (int?)null : fallback.Gain.Value;
                        result.MicDeviceLevels = rows.Select(x => new AudioOutputPreference { DeviceId = x.Id, Level = x.Gain.Value }).ToArray();
                    } else {
                        var chosen = rows.Where(x => x.Selected.Checked).ToArray();
                        if (chosen.Where(x => x.Device != null).GroupBy(x => x.Device.ID).Any(g => g.Count() > 1)) { MessageBox.Show(dialog, "Windows default and its named device are the same output. Select only one of them.", AppName); return; }
                        if (chosen.Length == 0) { MessageBox.Show(dialog, "Select at least one output. You can turn playback capture off in Audio settings.", AppName); return; }
                        var primary = chosen.FirstOrDefault(x => x.Id == draft.PlaybackDevice) ?? chosen[0];
                        result.PlaybackDevice = primary.Id; result.PlaybackLevel = primary.Gain.Value;
                        result.ExtraOutputs = chosen.Where(x => x != primary).Select(x => new AudioOutputPreference { DeviceId = x.Id, Level = x.Gain.Value }).ToArray();
                        result.OutputDeviceLevels = rows.Select(x => new AudioOutputPreference { DeviceId = x.Id, Level = x.Gain.Value }).ToArray();
                    }
                    dialog.DialogResult = DialogResult.OK;
                };
                // Open shared capture only while this microphone dialog is visible so inactive meters can read activity.
                dialog.Shown += delegate {
                    if (microphones) foreach (var row in rows.Where(x => x.Device != null)) {
                        string id = row.Device.ID;
                        if (meterSources.ContainsKey(id)) continue;
                        WasapiCapture capture = null;
                        try { capture = new WasapiCapture(row.Device, false, 60); capture.StartRecording(); meterSources.Add(id, capture); }
                        catch (Exception error) { if (capture != null) capture.Dispose(); System.Diagnostics.Debug.WriteLine(error); }
                    }
                    viewport.RefreshLayout(); timer.Start();
                };
                timer.Tick += delegate {
                    foreach (var row in rows) {
                        float peak = 0;
                        try { if (row.Device != null && row.Device.State == DeviceState.Active) peak = row.Device.AudioMeterInformation.MasterPeakValue * row.Gain.Value / 100f; }
                        catch (Exception error) { System.Diagnostics.Debug.WriteLine(error); }
                        row.Meter.SetPeak(peak);
                    }
                };
                dialog.FormClosed += delegate { timer.Stop(); stopTest(); };
                RevealInputs(viewport, list);
                return ShowAnimatedDialog(dialog, owner) == DialogResult.OK ? result : draft;
            }
        }
        finally {
            if (monitor != null) monitor.Dispose();
            if (testSource != null) testSource.Dispose();
            foreach (var capture in meterSources.Values) capture.Dispose();
            foreach (var row in rows) row.Dispose();
            deviceList.Dispose();
        }
    }
}
