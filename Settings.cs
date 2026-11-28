using System;
using System.Collections.Generic;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Windows.Forms;
using System.Xml.Serialization;
using NAudio.CoreAudioApi;
using NAudio.Wave;
using NAudio.Wave.SampleProviders;

public sealed class AppearancePreset
{
    public string Name;
    public int? Background;
    public int? Accent;

    public override string ToString() { return Name; }
}

public sealed class AudioOutputPreference
{
    public string DeviceId;
    public int Level = 100;
}

public sealed class ShelfSettings
{
    public int Display = 1;
    public int Duration = 2;
    public int ReplayDurationSeconds;
    public int FrameRate = 60;
    public int Quality = 2;
    public VideoPreferences Video;
    public bool Cursor;
    public bool Playback = true;
    public string PlaybackDevice = "";
    public AudioOutputPreference[] ExtraOutputs;
    public int PlaybackLevel = 100;
    public bool Microphone;
    public string MicDevice = "";
    public string FallbackMicDevice;
    public int? FallbackMicLevel;
    public AudioOutputPreference[] MicDeviceLevels;
    public AudioOutputPreference[] OutputDeviceLevels;
    public int MicLevel = 75;
    public bool SaveSound = true;
    public int ClipSoundVolume = 100;
    public string SoundPath = "";
    public string SoundName = "";
    public int Shortcut;
    public uint ShortcutKey;
    public uint ShortcutModifiers;
    public ShelfSettings CloneForSetup() { return (ShelfSettings)MemberwiseClone(); }
    public string ClipFolder;
    public bool UiAnimations = true;
    public int? WindowBackgroundArgb;
    public int? AccentArgb;
    public AppearancePreset[] ImportedThemes;
    public string SelectedThemeName;
    public string BackgroundImageFile;
    public bool ResumeReplayBuffer;
    public bool MaxPrecision;
    public bool TrimDecimalSeconds;
    public bool StorageExactBytes;
}

sealed partial class ReplayShelf
{
    static readonly int[] ReplayLengths = { 30, 60, 300 };
    const int MaximumReplaySeconds = (Int32.MaxValue / 60 - 1) * 60;

    static int GetReplaySeconds(ShelfSettings options)
    {
        if (options.ReplayDurationSeconds > 0)
            return Math.Min(MaximumReplaySeconds, options.ReplayDurationSeconds);
        return ReplayLengths[Math.Max(0, Math.Min(ReplayLengths.Length - 1, options.Duration))];
    }

    static int ParseReplayMinutes(string text)
    {
        decimal minutes;
        if (Decimal.TryParse(text, NumberStyles.AllowDecimalPoint | NumberStyles.AllowLeadingWhite | NumberStyles.AllowTrailingWhite,
            CultureInfo.CurrentCulture, out minutes) && minutes <= MaximumReplaySeconds / 60m)
        {
            int seconds = (int)Math.Round(minutes * 60m, MidpointRounding.AwayFromZero);
            if (seconds > 0) return seconds;
        }
        throw new ArgumentException("Enter a positive replay length in minutes. For example, enter " +
            (2.5m).ToString(CultureInfo.CurrentCulture) + " for 2 minutes and 30 seconds.");
    }
    static readonly int[] VideoBitrates = { 10, 16, 25 };
    static readonly string SettingsPath = Path.Combine(Data, "settings.xml");
    static readonly string StartupLink = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Startup), AppName + ".lnk");
    static readonly string LegacyStartupLink = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Startup), "Replay Shelf.lnk");

    static bool StartupEnabled { get { return !PortableMode && (File.Exists(StartupLink) || File.Exists(LegacyStartupLink)); } }
    static readonly XmlSerializer SettingsSerializer = new XmlSerializer(typeof(ShelfSettings));

    Tuple<int?, int?> ReadAppearanceTheme(string path)
    {
        var json = new System.Web.Script.Serialization.JavaScriptSerializer { MaxJsonLength = 16384, RecursionLimit = 8 };
        Dictionary<string, object> theme;
        try
        {
            using (var file = File.OpenRead(path))
            {
                if (file.Length > 16384) throw new ActionableError("Choose a theme file no larger than " + DisplayStorageSize(16384) + ".");
                using (var reader = new StreamReader(file))
                    theme = json.DeserializeObject(reader.ReadToEnd()) as Dictionary<string, object>;
            }
        }
        catch (ArgumentException) { throw new ActionableError("Check that the theme file contains valid JSON."); }
        catch (InvalidOperationException) { throw new ActionableError("Check that the theme file contains valid JSON."); }

        object version;
        if (theme == null || !theme.TryGetValue("version", out version) || !(version is int) || (int)version != 1)
            throw new ActionableError("Use a clippings theme with version set to 1.");
        return Tuple.Create(ReadThemeColor(theme, "background"), ReadThemeColor(theme, "accent"));
    }

    static int? ReadThemeColor(Dictionary<string, object> theme, string field)
    {
        object value;
        if (!theme.TryGetValue(field, out value) || value == null) return null;

        string hex = value as string;
        int rgb;
        if (hex == null || hex.Length != 7 || hex[0] != '#' ||
            !Int32.TryParse(hex.Substring(1), NumberStyles.AllowHexSpecifier,
                CultureInfo.InvariantCulture, out rgb))
            throw new ActionableError("Set " + field + " to a #RRGGBB color or null for the default.");
        return unchecked((int)0xff000000) | rgb;
    }

    static string FormatAppearanceTheme(int? background, int? accent)
    {
        return String.Join(Environment.NewLine, new[]
        {
            "{",
            "  \"version\": 1,",
            "  \"background\": " + FormatThemeColor(background) + ",",
            "  \"accent\": " + FormatThemeColor(accent),
            "}", ""
        });
    }

    static string FormatThemeColor(int? value)
    {
        return value.HasValue ? "\"#" + (value.Value & 0xffffff).ToString("X6") + "\"" : "null";
    }

    static ShelfSettings ReadSettings(string path)
    {
        using (var file = File.OpenRead(path))
        {
            var value = (ShelfSettings)SettingsSerializer.Deserialize(file);
            if (PortableMode)
            {
                value.ClipFolder = ResolvePortablePath(value.ClipFolder);
                value.SoundPath = ResolvePortablePath(value.SoundPath);
            }
            return value;
        }
    }

    static string ResolvePortablePath(string path)
    {
        if (String.IsNullOrWhiteSpace(path) || Path.IsPathRooted(path)) return path;
        string full = Path.GetFullPath(Path.Combine(AppFolder, path));
        return full.StartsWith(AppFolder, StringComparison.OrdinalIgnoreCase) ? full : null;
    }

    static string StorePortablePath(string path)
    {
        if (String.IsNullOrWhiteSpace(path) || !Path.IsPathRooted(path)) return path;
        string full = Path.GetFullPath(path);
        return full.StartsWith(AppFolder, StringComparison.OrdinalIgnoreCase) ? full.Substring(AppFolder.Length) : full;
    }

    static void WriteSettings(string path, ShelfSettings value)
    {
        if (PortableMode)
        {
            value = value.CloneForSetup();
            value.ClipFolder = StorePortablePath(value.ClipFolder);
            value.SoundPath = StorePortablePath(value.SoundPath);
        }
        string pending = path + ".tmp";
        try
        {
            using (var file = File.Create(pending)) SettingsSerializer.Serialize(file, value);
            if (File.Exists(path)) File.Replace(pending, path, null);
            else File.Move(pending, path);
        }
        finally { if (File.Exists(pending)) File.Delete(pending); }
    }

    ShelfSettings LoadSettings()
    {
        var value = new ShelfSettings { ClipFolder = DefaultClips };
        try
        {
            if (File.Exists(SettingsPath)) value = ReadSettings(SettingsPath);
            else if (File.Exists(Path.Combine(Data, "hotkey.txt")))
                Int32.TryParse(File.ReadAllText(Path.Combine(Data, "hotkey.txt")), out value.Shortcut);
        }
        catch (IOException) { }
        catch (InvalidOperationException) { }
        value.Display = Math.Max(1, Math.Min(Screen.AllScreens.Length, value.Display));
        value.Duration = Math.Max(0, Math.Min(2, value.Duration));
        value.Quality = Math.Max(0, Math.Min(2, value.Quality));
        value.FrameRate = value.FrameRate == 30 ? 30 : 60;
        value.ClipSoundVolume = Math.Max(0, Math.Min(100, value.ClipSoundVolume));
        value.PlaybackLevel = Math.Max(0, Math.Min(200, value.PlaybackLevel));
        value.MicLevel = Math.Max(0, Math.Min(200, value.MicLevel));

        if (String.IsNullOrWhiteSpace(value.ClipFolder) || !Path.IsPathRooted(value.ClipFolder)) value.ClipFolder = DefaultClips;
        return value;
    }

    static MMDevice FindAudioDevice(DataFlow flow, string id)
    {
        using (var devices = new MMDeviceEnumerator())
        {
            try
            {
                var device = String.IsNullOrEmpty(id) ? devices.GetDefaultAudioEndpoint(flow, Role.Multimedia) : devices.GetDevice(id);
                if (device.State == DeviceState.Active && device.DataFlow == flow) return device;
                device.Dispose();
            }
            catch (System.Runtime.InteropServices.COMException error)
            {
                if (error.ErrorCode != unchecked((int)0x80070490) && error.ErrorCode != unchecked((int)0x88890004)) throw;
            }

            string input = flow == DataFlow.Render ? "playback device for game audio" : "microphone";
            throw new ActionableError("The selected " + input +
                " is no longer available in Windows. Choose an available device in Settings and try again.");
        }
    }

    sealed class AudioChoice
    {
        public readonly string Id;
        readonly string name;
        public AudioChoice(string id, string label) { Id = id; name = label; }
        public override string ToString() { return name; }
    }

    static ComboBox Choice(object[] options, int index)
    {
        var box = new ComboBox
        {
            DropDownStyle = ComboBoxStyle.DropDownList, Dock = DockStyle.Fill,
            MaximumSize = new Size(225, 0), Margin = new Padding(0, 5, 0, 3)
        };
        box.DropDown += delegate
        {
            int width = box.Width;
            foreach (object item in box.Items)
                width = Math.Max(width, TextRenderer.MeasureText(item.ToString(), box.Font).Width +
                    SystemInformation.VerticalScrollBarWidth + 8);
            box.DropDownWidth = Math.Min(width, Screen.FromControl(box).WorkingArea.Width);
        };
        ThemeAccent(box);
        box.Items.AddRange(options);
        box.SelectedIndex = index;
        return box;
    }

    static ComboBox AudioDevices(DataFlow flow, string selected)
    {
        var box = Choice(new object[] { new AudioChoice("", "Windows default") }, 0);
        using (var devices = new MMDeviceEnumerator())
        {
            foreach (var device in devices.EnumerateAudioEndPoints(flow, DeviceState.Active))
            {
                using (device)
                {
                    int index = box.Items.Add(new AudioChoice(device.ID, device.FriendlyName));
                    if (device.ID == selected) box.SelectedIndex = index;
                }
            }
        }
        if (!String.IsNullOrEmpty(selected) && box.SelectedIndex == 0)
            box.SelectedIndex = box.Items.Add(new AudioChoice(selected, "Disconnected device"));
        return box;
    }

    static string OutputSummary(AudioOutputPreference[] items)
    {
        return String.Join("|", (items ?? new AudioOutputPreference[0]).Where(x => x != null).Select(x => x.DeviceId + "=" + x.Level));
    }
    static TableLayoutPanel SettingsGroup(string title)
    {
        var panel = new TableLayoutPanel { Text = title, ColumnCount = 2, Padding = new Padding(20, 15, 20, 15), Margin = Padding.Empty };
        ThemeAccent(panel);
        RoundPanel(panel);
        panel.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 138));
        panel.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
        var heading = new Label { Text = title, Font = new Font("Segoe UI", 16, FontStyle.Bold), Dock = DockStyle.Fill };
        panel.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
        panel.Controls.Add(heading, 0, 0);
        panel.SetColumnSpan(heading, 2);

        return panel;
    }

    static void SettingsRow(TableLayoutPanel group, string label, Control value, int height = 33)
    {
        int row = group.RowStyles.Count;
        group.RowStyles.Add(new RowStyle(SizeType.Absolute, height));
        if (label.Length == 0)
        {
            group.Controls.Add(value, 0, row);
            group.SetColumnSpan(value, 2);
        }
        else
        {
            group.Controls.Add(new Label { Text = label, Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft }, 0, row);
            group.Controls.Add(value, 1, row);
            if (String.IsNullOrEmpty(value.AccessibleName)) value.AccessibleName = label;
        }
    }

    static CheckBox Check(string text, bool enabled)
    {
        return new CheckBox { Text = text, Checked = enabled, Dock = DockStyle.Fill };
    }

    static NumericUpDown Level(int value)
    {
        return new NumericUpDown { Minimum = 0, Maximum = 200, Increment = 5, Value = value, Dock = DockStyle.Fill, MaximumSize = new Size(100, 0), Margin = new Padding(0, 5, 0, 2) };
    }

    static void ChangeStartup(bool enable)
    {
        if (PortableMode) return;
        if (!enable)
        {
            if (File.Exists(StartupLink)) File.Delete(StartupLink);
            if (File.Exists(LegacyStartupLink)) File.Delete(LegacyStartupLink);
            return;
        }
        if (File.Exists(StartupLink) && !File.Exists(LegacyStartupLink)) return;

        var shellType = Type.GetTypeFromProgID("WScript.Shell");
        dynamic shell = Activator.CreateInstance(shellType);
        dynamic link = null;
        try
        {
            link = shell.CreateShortcut(StartupLink);
            link.TargetPath = Application.ExecutablePath;
            link.IconLocation = Application.ExecutablePath + ",0";
            link.Arguments = "--tray";
            link.WorkingDirectory = AppDomain.CurrentDomain.BaseDirectory;
            link.Save();
            if (File.Exists(LegacyStartupLink)) File.Delete(LegacyStartupLink);
        }
        finally
        {
            if (link != null) System.Runtime.InteropServices.Marshal.FinalReleaseComObject(link);
            System.Runtime.InteropServices.Marshal.FinalReleaseComObject(shell);
        }
    }

    static void LayoutSettings(TableLayoutPanel layout, Action leaveAudio, params TableLayoutPanel[] groups)
    {
        var sidebar = new FlowLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty,
            Padding = new Padding(10, 13, 10, 8), FlowDirection = FlowDirection.TopDown,
            WrapContents = false, AccessibleName = "Settings categories" };
        ThemeAccent(sidebar);
        var pages = new ResizePanel { Dock = DockStyle.Fill, Margin = Padding.Empty };
        layout.Controls.Add(sidebar, 0, 0);
        layout.Controls.Add(pages, 1, 0);
        var sections = new ScrollViewport[groups.Length];
        var buttons = new Button[groups.Length];
        int selected = -1;
        Action<int> selectSection = delegate(int section)
        {
            if (selected == section) return;
            Action change = delegate
            {
            if (selected >= 0)
            {
                if (groups[selected].Text == "Audio") leaveAudio();
                sections[selected].Hide();
                ThemeAccent(buttons[selected]);
                buttons[selected].AccessibleDescription = "";
            }
            selected = section;
            ThemeAccent(buttons[section], true);
            buttons[section].AccessibleDescription = "Selected category";
            sections[section].Show();
            sections[section].BringToFront();
            sections[section].RefreshLayout();
            };
            if (selected < 0) change(); else AnimateViewChange(pages, 150, change);
        };

        for (int index = 0; index < groups.Length; index++)
        {
            int section = index;
            var group = groups[index];
            var viewport = new ScrollViewport { Dock = DockStyle.Fill, Visible = false, AccessibleName = group.Text + " settings" };
            var page = new Panel();
            page.Controls.Add(group);
            sections[index] = viewport;
            pages.Controls.Add(viewport);
            viewport.Attach(page, delegate(Size space)
            {
                int width = Math.Max(400, space.Width);
                int panelWidth = Math.Min(760, width - 28);
                int height = group.Padding.Vertical + (int)group.RowStyles.Cast<RowStyle>().Sum(row => row.Height);
                group.SetBounds((width - panelWidth) / 2, 14, panelWidth, height);
                return new Size(width, height + 28);
            });
            RevealInputs(viewport, group);

            var button = new SmoothButton { TextAlign = ContentAlignment.MiddleLeft, Padding = new Padding(9, 0, 0, 0),
                Margin = new Padding(0, 0, 0, 4), AccessibleRole = AccessibleRole.PageTab };
            StyleButton(button, group.Text, 154);
            button.Height = 34;
            button.FlatAppearance.BorderSize = 0;
            buttons[index] = button;
            sidebar.Controls.Add(button);
            button.Click += delegate { selectSection(section); };
        }
        selectSection(0);
    }

    void OpenSettings()
    {
        if (settingsView != null) return;
        try { ShowSettings(); }
        catch (Exception error) { ReportFailure("Settings could not open", error); }
    }

    void ShowSettings()
    {
        var form = this;
        var view = new Panel { Dock = DockStyle.Fill, Padding = new Padding(12, 4, 12, 8), AccessibleName = "Settings" };

        try
        {
            Action updateSave = delegate { };
            var layout = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 1, Margin = Padding.Empty };
            layout.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 176));
            layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            view.Controls.Add(layout);

            var misc = SettingsGroup("Miscellaneous");
            var maxPrecision = Check("Max Precision", settings.MaxPrecision);
            var trimSeconds = Check("Show decimal seconds in the trim editor", settings.TrimDecimalSeconds);
            var storageBytes = Check("Show exact byte counts for storage", settings.StorageExactBytes);
            trimSeconds.Margin = storageBytes.Margin = new Padding(21, 3, 3, 3);
            SettingsRow(misc, "", maxPrecision);
            SettingsRow(misc, "", trimSeconds);
            SettingsRow(misc, "", storageBytes);
            Action updatePrecision = delegate
            {
                trimSeconds.Enabled = storageBytes.Enabled = maxPrecision.Checked;
                updateSave();
            };
            maxPrecision.CheckedChanged += delegate { updatePrecision(); };
            updatePrecision();

            var capture = SettingsGroup("Capture");
            var displays = MonitorChoices(Screen.AllScreens);
            var display = Choice(displays, Math.Min(settings.Display, displays.Length) - 1);
            var length = new TextBox
            {
                Text = (GetReplaySeconds(settings) / 60m).ToString("0.####", CultureInfo.CurrentCulture),
                AccessibleName = "Replay length in minutes",
                Dock = DockStyle.Fill,
                MaximumSize = new Size(100, 0),
                Margin = new Padding(0, 5, 0, 3)
            };
            var cursor = Check("Capture mouse cursor", settings.Cursor);
            SettingsRow(capture, "Monitor", display);
            SettingsRow(capture, "Replay length (min)", length);
            SettingsRow(capture, "", cursor);

            var playbackEnabled = Check("Capture playback audio", settings.Playback);
            var micEnabled = Check("Capture microphone", settings.Microphone);

            var quality = SettingsGroup("Quality");
            var video = (settings.Video ?? LegacyVideo(settings)).Copy();
            var summary = new Label { Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft };
            Action updateSummary = delegate
            {
                summary.Text = video.Experienced ? "Experienced · " + video.Fps + " FPS · " + video.Codec.ToUpperInvariant()
                    : "Simple · " + new[] { "Auto", "Smaller files", "Balanced", "High quality" }[video.SimplePreset];
            };
            updateSummary();
            var videoButton = new SmoothButton { Anchor = AnchorStyles.Left };
            StyleButton(videoButton, "Video settings…", 140);
            videoButton.Click += async delegate
            {
                videoButton.Enabled = false;
                videoButton.Text = "Detecting encoders…";
                try
                {
                    var available = await Encoders.Value;
                    if (view.IsDisposed) return;
                    video = ShowVideo(form, video, available, display.SelectedIndex + 1, ParseReplayMinutes(length.Text), playbackEnabled.Checked || micEnabled.Checked, maxPrecision.Checked && storageBytes.Checked);
                    updateSummary();
                    updateSave();
                }
                catch (Exception error) { if (!view.IsDisposed) MessageBox.Show(form, ExplainFailure("Video settings could not be applied", error), "Video settings"); }
                finally
                {
                    if (!view.IsDisposed) { videoButton.Enabled = true; videoButton.Text = "Video settings…"; }
                }
            };
            SettingsRow(quality, "", summary, 46);
            SettingsRow(quality, "", videoButton, 43);

            var audio = SettingsGroup("Audio");
            var audioDraft = settings.CloneForSetup();
            var moreOutputs = new SmoothButton { Anchor = AnchorStyles.Left };
            var moreMics = new SmoothButton { Anchor = AnchorStyles.Left };
            var outputSummary = new Label { Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft };
            var micSummary = new Label { Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft };
            StyleButton(moreOutputs, "Manage outputs", 165);
            StyleButton(moreMics, "Manage microphones", 175);
            Action updateAudioSummary = delegate
            {
                outputSummary.Text = (1 + (audioDraft.ExtraOutputs ?? new AudioOutputPreference[0]).Length) + " selected";
                micSummary.Text = audioDraft.FallbackMicDevice == null ? "1 primary" : "1 primary, 1 fallback";
            };
            updateAudioSummary();
            moreOutputs.Click += delegate {
                try { audioDraft = ManageAudio(form, audioDraft, false); updateAudioSummary(); updateSave(); }
                catch (Exception error) { ReportFailure("Settings could not open", error); }
            };
            moreMics.Click += delegate {
                try { audioDraft = ManageAudio(form, audioDraft, true); updateAudioSummary(); updateSave(); }
                catch (Exception error) { ReportFailure("Settings could not open", error); }
            };
            SettingsRow(audio, "", playbackEnabled, 40);
            SettingsRow(audio, "", moreOutputs, 42);
            SettingsRow(audio, "Outputs", outputSummary, 35);
            SettingsRow(audio, "", micEnabled, 40);
            SettingsRow(audio, "", moreMics, 42);
            SettingsRow(audio, "Microphones", micSummary, 35);
            var controls = SettingsGroup("Hotkeys and storage");
            var key = ReadClipKey(settings);
            var keyButton = new SmoothButton { Anchor = AnchorStyles.Left };
            StyleButton(keyButton, key.Label + "  ·  Change", 200);
            keyButton.Click += delegate { key = PickShortcut(form, key); updateSave(); keyButton.Text = key.Label + "  ·  Change"; };
            var sound = Check("Play a sound when a save starts", settings.SaveSound);
            string soundPath = settings.SoundPath;
            string soundName = settings.SoundName;
            string staging = null;
            System.Media.SoundPlayer soundPreview = null;
            var volume = new ClipSlider { Maximum = 100, Value = settings.ClipSoundVolume,
                SmallChange = 1, LargeChange = 10, Dock = DockStyle.Fill, AccessibleName = "Clip sound volume" };
            var volumeLabel = new Label { Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleRight };
            var volumeRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2 };
            volumeRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            volumeRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 58));
            volumeRow.Controls.Add(volume, 0, 0);
            volumeRow.Controls.Add(volumeLabel, 1, 0);
            Action updateVolume = delegate { volumeLabel.Text = volume.Value + "%"; };
            volume.ValueChanged += delegate { updateVolume(); };
            updateVolume();
            var soundText = new Label { Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft, AutoEllipsis = true };
            Action updateSoundLabel = delegate
            {
                soundText.Text = String.IsNullOrEmpty(soundPath) ? "Windows default · first 10 s of custom sounds used" : soundName;
            };
            updateSoundLabel();
            var soundButtons = new FlowLayoutPanel { Dock = DockStyle.Fill, WrapContents = false, Margin = new Padding(0) };
            var chooseSound = new SmoothButton();
            var previewSound = new SmoothButton();
            var defaultSound = new SmoothButton();
            StyleButton(chooseSound, "Choose sound…", 124);
            StyleButton(previewSound, "Preview", 80);
            StyleButton(defaultSound, "Use default", 97);
            foreach (var button in new[] { chooseSound, previewSound, defaultSound }) soundButtons.Controls.Add(button);
            chooseSound.Click += async delegate
            {
                string input;
                using (var picker = new OpenFileDialog { Title = "Choose clip sound", Filter = SoundFilter, CheckFileExists = true })
                {
                    if (picker.ShowDialog(form) != DialogResult.OK) return;
                    input = picker.FileName;
                }
                chooseSound.Enabled = false;
                updateSave();
                defaultSound.Enabled = false;
                try
                {
                    string imported = await System.Threading.Tasks.Task.Run(() => ImportClipSound(input));
                    if (view.IsDisposed || !view.Visible) { DeleteStagedSound(imported); return; }
                    DeleteStagedSound(staging);
                    staging = soundPath = imported;
                    soundName = Path.GetFileName(input);
                    sound.Checked = true;
                    updateSoundLabel();
                    updateSave();
                }
                catch (Exception error) { ReportFailure("Sound import failed", error); }
                finally
                {
                    if (!view.IsDisposed) { chooseSound.Enabled = true; defaultSound.Enabled = !String.IsNullOrEmpty(soundPath); updateSave(); }
                }
            };
            previewSound.Click += delegate
            {
                try
                {
                    ReleaseSound(soundPreview);
                    soundPreview = CreateSound(soundPath, volume.Value);
                    if (soundPreview != null) soundPreview.Play();
                }
                catch (Exception error) { ReportFailure("Sound preview failed", error); }
            };
            defaultSound.Enabled = !String.IsNullOrEmpty(soundPath);
            defaultSound.Click += delegate
            {
                DeleteStagedSound(staging);
                staging = soundPath = soundName = null;
                defaultSound.Enabled = false;
                updateSoundLabel();
                updateSave();
            };
            var startup = Check("Open in the tray at Windows sign-in", StartupEnabled);
            var path = new TextBox { Text = settings.ClipFolder, Dock = DockStyle.Fill, AccessibleName = "Clip folder path", Margin = new Padding(0, 5, 0, 0) };
            var browse = new SmoothButton();
            StyleButton(browse, "Browse…", 84);
            browse.Anchor = AnchorStyles.Right;
            var folderRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, Margin = new Padding(0) };
            folderRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            folderRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 91));
            path.Dock = DockStyle.None;
            path.Anchor = AnchorStyles.Left | AnchorStyles.Right;
            folderRow.Controls.Add(path, 0, 0);
            folderRow.Controls.Add(browse, 1, 0);
            browse.Click += delegate
            {
                using (var picker = new FolderBrowserDialog { SelectedPath = path.Text })
                    if (picker.ShowDialog(form) == DialogResult.OK) path.Text = picker.SelectedPath;
            };
            SettingsRow(controls, "Save hotkey", keyButton, 39);
            SettingsRow(controls, "", sound);
            SettingsRow(controls, "", soundButtons, 39);
            SettingsRow(controls, "", soundText, 31);
            SettingsRow(controls, "Clip sound volume", volumeRow, 42);
            SettingsRow(controls, "Clip folder", folderRow, 43);
            if (!PortableMode) SettingsRow(controls, "", startup, 38);
            else startup.Dispose();
            var appearance = SettingsGroup("Appearance");
            int? background = settings.WindowBackgroundArgb;
            int? accent = settings.AccentArgb;
            var presets = new List<AppearancePreset>(settings.ImportedThemes ?? new AppearancePreset[0]);
            var custom = new AppearancePreset { Name = "Custom colors" };
            var resetBackground = new SmoothButton { Anchor = AnchorStyles.Left, Enabled = background.HasValue || accent.HasValue };
            var themeChoice = Choice(new object[]
            {
                custom,
                new AppearancePreset { Name = "clippings Purple" },
                new AppearancePreset { Name = "Ocean Blue", Background = Color.FromArgb(15, 26, 39).ToArgb(), Accent = Color.FromArgb(48, 94, 143).ToArgb() },
                new AppearancePreset { Name = "Forest Green", Background = Color.FromArgb(19, 34, 28).ToArgb(), Accent = Color.FromArgb(48, 104, 76).ToArgb() },
                new AppearancePreset { Name = "Ember", Background = Color.FromArgb(36, 23, 22).ToArgb(), Accent = Color.FromArgb(148, 65, 49).ToArgb() },
                new AppearancePreset { Name = "Light Slate", Background = Color.FromArgb(230, 235, 244).ToArgb(), Accent = Color.FromArgb(176, 194, 219).ToArgb() }
            }, 0);
            themeChoice.AccessibleName = "Theme";
            themeChoice.Items.AddRange(presets.ToArray());
            var currentTheme = themeChoice.Items.Cast<AppearancePreset>().Skip(1)
                .FirstOrDefault(item => item.Background == background && item.Accent == accent &&
                    (settings.SelectedThemeName == null || String.Equals(item.Name, settings.SelectedThemeName, StringComparison.OrdinalIgnoreCase)));
            if (currentTheme != null) themeChoice.SelectedItem = currentTheme;
            themeChoice.SelectedIndexChanged += delegate
            {
                var preset = themeChoice.SelectedItem as AppearancePreset;
                if (preset == null || preset == custom) { updateSave(); return; }
                background = preset.Background;
                accent = preset.Accent;
                ApplyWindowBackground(background);
                ApplyAccent(accent);
                resetBackground.Enabled = background.HasValue || accent.HasValue;
                updateSave();
            };
            SettingsRow(appearance, "Theme", themeChoice, 39);
            var animations = Check("UI animations", settings.UiAnimations);
            SettingsRow(appearance, "", animations, 39);
            animations.CheckedChanged += delegate { uiAnimations = animations.Checked; if (!uiAnimations) CancelViewFades(this); updateSave(); };
            var idgaf = Check("Enable IDGAF mode", video.Idgaf);
            SettingsRow(misc, "", idgaf, 39);
            SettingsRow(misc, "", new Label
            {
                Text = "Experimental features. Unlocks image and GIF backgrounds and advanced encoder options in Experienced video settings.",
                Dock = DockStyle.Fill, ForeColor = Muted
            }, 58);
            string backgroundFile = settings.BackgroundImageFile;
            string stagedBackground = null;
            var removeImage = new SmoothButton { Anchor = AnchorStyles.Left, Enabled = video.Idgaf && !String.IsNullOrEmpty(backgroundFile) };
            var pickImage = new SmoothButton { Anchor = AnchorStyles.Left, Enabled = video.Idgaf };
            StyleButton(pickImage, "Choose image...", 145);
            pickImage.Click += delegate
            {
                using (var picker = new OpenFileDialog
                {
                    Filter = "Images (*.png;*.jpg;*.jpeg;*.bmp;*.gif)|*.png;*.jpg;*.jpeg;*.bmp;*.gif"
                })
                {
                    if (picker.ShowDialog(form) != DialogResult.OK) return;
                    string candidate = null;
                    try
                    {
                        candidate = StageBackgroundImage(picker.FileName, video.Idgaf);
                        ApplyBackgroundImage(candidate, video.Idgaf);
                        DeleteStagedBackground(stagedBackground);
                        backgroundFile = stagedBackground = candidate;
                        removeImage.Enabled = true;
                        updateSave();
                    }
                    catch (Exception error)
                    {
                        DeleteStagedBackground(candidate);
                        ReportFailure("Background image could not be loaded", error);
                    }
                }
            };
            StyleButton(removeImage, "Remove image", 145);
            removeImage.Click += delegate
            {
                ApplyBackgroundImage(null, false);
                DeleteStagedBackground(stagedBackground);
                backgroundFile = stagedBackground = null;
                removeImage.Enabled = false;
                updateSave();
            };
            const int imageRowHeight = 39;
            int imageRow = misc.RowStyles.Count;
            SettingsRow(misc, "Background image", pickImage, imageRowHeight);
            SettingsRow(misc, "", removeImage, imageRowHeight);
            Action updateImageRows = delegate
            {
                misc.SuspendLayout();
                try
                {
                    for (int row = imageRow; row <= imageRow + 1; row++)
                    {
                        misc.RowStyles[row].Height = video.Idgaf ? imageRowHeight : 0;
                        foreach (Control control in misc.Controls)
                            if (misc.GetRow(control) == row) control.Visible = video.Idgaf;
                    }
                    pickImage.Enabled = video.Idgaf;
                    removeImage.Enabled = video.Idgaf && !String.IsNullOrEmpty(backgroundFile);
                }
                finally { misc.ResumeLayout(true); }
                if (misc.Parent != null && misc.Parent.Parent != null)
                {
                    var viewport = misc.Parent.Parent.Parent as ScrollViewport;
                    if (viewport != null) viewport.RefreshLayout();
                }
            };
            idgaf.CheckedChanged += delegate
            {
                video.Idgaf = idgaf.Checked;
                updateImageRows();
                RestoreBackgroundImage(backgroundFile, video.Idgaf);
                updateSave();
            };
            updateImageRows();
            var pickBackground = new SmoothButton { Anchor = AnchorStyles.Left };
            StyleButton(pickBackground, "Choose color...", 145);
            pickBackground.Click += delegate
            {
                using (var picker = new ColorDialog { Color = WindowBackground(background), FullOpen = true })
                {
                    if (picker.ShowDialog(form) != DialogResult.OK) return;
                    themeChoice.SelectedItem = custom;
                    background = picker.Color.ToArgb();
                    ApplyWindowBackground(background);
                    resetBackground.Enabled = background.HasValue || accent.HasValue;
                    updateSave();
                }
            };
            var pickAccent = new SmoothButton { Anchor = AnchorStyles.Left };
            StyleButton(pickAccent, "Choose color...", 145);
            pickAccent.Click += delegate
            {
                using (var picker = new ColorDialog { Color = accent.HasValue ? WindowBackground(accent) : DefaultAccent, FullOpen = true })
                {
                    if (picker.ShowDialog(form) != DialogResult.OK) return;
                    themeChoice.SelectedItem = custom;
                    accent = picker.Color.ToArgb();
                    ApplyAccent(accent);
                    resetBackground.Enabled = background.HasValue || accent.HasValue;
                    updateSave();
                }
            };

            StyleButton(resetBackground, "Reset to default", 145);
            resetBackground.Click += delegate
            {
                themeChoice.SelectedIndex = 1;
            };
            SettingsRow(appearance, "Background color", pickBackground, 39);
            SettingsRow(appearance, "Accent color", pickAccent, 39);
            SettingsRow(appearance, "", resetBackground, 39);
            var importTheme = new SmoothButton { Anchor = AnchorStyles.Left };
            StyleButton(importTheme, "Import theme...", 145);
            importTheme.Click += delegate
            {
                using (var picker = new OpenFileDialog { Filter = "clippings themes (*.json)|*.json" })
                {
                    if (picker.ShowDialog(form) != DialogResult.OK) return;
                    try
                    {
                        var theme = ReadAppearanceTheme(picker.FileName);
                        string name = Path.GetFileNameWithoutExtension(picker.FileName);
                        var preset = presets.FirstOrDefault(item => item.Name == name &&
                            item.Background == theme.Item1 && item.Accent == theme.Item2);
                        if (preset == null)
                        {
                            string uniqueName = name;
                            for (int suffix = 2; themeChoice.Items.Cast<AppearancePreset>()
                                .Any(item => String.Equals(item.Name, uniqueName, StringComparison.OrdinalIgnoreCase)); suffix++)
                                uniqueName = name + " (" + suffix + ")";
                            preset = new AppearancePreset { Name = uniqueName, Background = theme.Item1, Accent = theme.Item2 };
                            presets.Add(preset);
                            themeChoice.Items.Add(preset);
                        }
                        themeChoice.SelectedItem = preset;
                    }
                    catch (Exception error) { ReportFailure("Theme could not be imported", error); }
                }
            };
            var exportTheme = new SmoothButton { Anchor = AnchorStyles.Left };
            StyleButton(exportTheme, "Export theme...", 145);
            exportTheme.Click += delegate
            {
                using (var picker = new SaveFileDialog
                {
                    Filter = "clippings themes (*.json)|*.json", FileName = "clippings-theme.json", DefaultExt = "json"
                })
                {
                    if (picker.ShowDialog(form) != DialogResult.OK) return;
                    try { File.WriteAllText(picker.FileName, FormatAppearanceTheme(background, accent)); }
                    catch (Exception error) { ReportFailure("Theme could not be exported", error); }
                }
            };
            SettingsRow(appearance, "Theme file", importTheme, 39);
            SettingsRow(appearance, "", exportTheme, 39);


            Action stopMeter = delegate { };

            var footer = new FlowLayoutPanel { Dock = DockStyle.Bottom, Height = 52, Padding = new Padding(14, 7, 14, 4), FlowDirection = FlowDirection.RightToLeft, WrapContents = false };
            var save = new SmoothButton();
            StyleButton(save, "Save settings", 119);
            var cancel = new SmoothButton();
            StyleButton(cancel, "Cancel", 78);
            footer.Controls.Add(save);
            footer.Controls.Add(cancel);
            var setup = new SmoothButton();
            StyleButton(setup, "Setup guide…", 107);
            footer.Controls.Add(setup);
            cancel.Click += delegate { ShowHome(); };
            setup.Click += delegate { ShowHome(); ShowSetupGuide(); };
            if (recorder != null)
            {
                var note = new Label { Text = "Restart the buffer to apply capture and audio settings.",
                    Dock = DockStyle.Bottom, Height = 26, Padding = new Padding(17, 0, 0, 0) };
                view.Controls.Add(note);
            }
            view.Controls.Add(footer);
            LayoutSettings(layout, stopMeter, appearance, capture, quality, audio, controls, misc);
            Func<object[]> draftValues = () => new object[]
            {
                display.SelectedIndex, length.Text, cursor.Checked, playbackEnabled.Checked, audioDraft.PlaybackDevice, audioDraft.PlaybackLevel, OutputSummary(audioDraft.ExtraOutputs), OutputSummary(audioDraft.OutputDeviceLevels),
                micEnabled.Checked, audioDraft.MicDevice, audioDraft.FallbackMicDevice, audioDraft.MicLevel, audioDraft.FallbackMicLevel, OutputSummary(audioDraft.MicDeviceLevels), key.Code, key.Modifiers, sound.Checked, volume.Value,
                soundPath ?? "", path.Text, startup.Checked, background, accent, backgroundFile, animations.Checked,
                themeChoice.SelectedIndex, presets.Count, maxPrecision.Checked, trimSeconds.Checked, storageBytes.Checked
            }.Concat(video.Values()).ToArray();
            var initialValues = draftValues();
            updateSave = () => save.Enabled = chooseSound.Enabled && !draftValues().SequenceEqual(initialValues);
            foreach (var combo in new[] { display }) combo.SelectedIndexChanged += delegate { updateSave(); };
            foreach (var check in new[] { cursor, playbackEnabled, micEnabled, sound, startup, trimSeconds, storageBytes }) check.CheckedChanged += delegate { updateSave(); };


            volume.ValueChanged += delegate { updateSave(); };
            length.TextChanged += delegate { updateSave(); };
            path.TextChanged += delegate { updateSave(); };
            updateSave();

            save.Click += delegate
            {
                try
                {
                    int replaySeconds = ParseReplayMinutes(length.Text);
                    string folder = path.Text.Trim();
                    if (!Path.IsPathRooted(folder) || folder.Length < 3) throw new ActionableError("Enter a full clip folder path.");
                    folder = Path.GetFullPath(folder);
                    if (folder != Clips || !Directory.Exists(folder)) Directory.CreateDirectory(folder);
                    var update = new ShelfSettings
                    {
                        Display = display.SelectedIndex + 1, Duration = settings.Duration, ReplayDurationSeconds = replaySeconds, Cursor = cursor.Checked,
                        Video = video,
                        Playback = playbackEnabled.Checked, PlaybackDevice = audioDraft.PlaybackDevice, PlaybackLevel = audioDraft.PlaybackLevel, ExtraOutputs = audioDraft.ExtraOutputs, OutputDeviceLevels = audioDraft.OutputDeviceLevels,
                        Microphone = micEnabled.Checked, MicDevice = audioDraft.MicDevice, MicLevel = audioDraft.MicLevel, FallbackMicDevice = audioDraft.FallbackMicDevice, FallbackMicLevel = audioDraft.FallbackMicLevel, MicDeviceLevels = audioDraft.MicDeviceLevels,                        ShortcutKey = key.Code, ShortcutModifiers = key.Modifiers, SaveSound = sound.Checked, ClipSoundVolume = volume.Value, SoundPath = soundPath, SoundName = soundName, ClipFolder = folder, WindowBackgroundArgb = background, AccentArgb = accent,
                        ResumeReplayBuffer = settings.ResumeReplayBuffer,
                        MaxPrecision = maxPrecision.Checked, TrimDecimalSeconds = trimSeconds.Checked, StorageExactBytes = storageBytes.Checked,
                        ImportedThemes = presets.ToArray(),
                        SelectedThemeName = ((AppearancePreset)themeChoice.SelectedItem).Name,
                        UiAnimations = animations.Checked,
                        BackgroundImageFile = backgroundFile
                    };
                    CheckShortcut(key);
                    bool wasEnabled = StartupEnabled;
                    if (!PortableMode) ChangeStartup(startup.Checked);
                    try { WriteSettings(SettingsPath, update); }
                    catch { ChangeStartup(wasEnabled); throw; }
                    string previousSound = settings.SoundPath;
                    string previousBackground = settings.BackgroundImageFile;
                    stagedBackground = null;
                    settings = update;
                    UpdateReplayLengthLabel();
                    ApplyStorageDisplay();
                    staging = null;
                    LoadClipSound();
                    if (previousSound != settings.SoundPath) DeleteStagedSound(previousSound);
                    if (previousBackground != backgroundFile) DeleteStagedBackground(previousBackground);
                    ShowHome();
                    SetShortcut();
                    page = 0;
                    RefreshLibrary();
                }
                catch (Exception error) { ReportFailure("Settings could not save", error); }
            };
            view.Disposed += delegate
            {
                try
                {
                    stopMeter();
                    ReleaseSound(soundPreview);
                    DeleteStagedSound(staging);
                    DeleteStagedBackground(stagedBackground);
                }
                finally
                {

                    if (!IsDisposed && !Disposing)
                    {
                        uiAnimations = settings.UiAnimations;
                        ApplyWindowBackground(settings.WindowBackgroundArgb);
                        ApplyAccent(settings.AccentArgb);
                        RestoreBackgroundImage(settings.BackgroundImageFile, (settings.Video ?? LegacyVideo(settings)).Idgaf);
                    }
                }
            };
            MakeBackgroundVisible(view);
            SwitchView(delegate
            {
                settingsView = view;
                content.Controls.Add(view);
                homeView.Hide();
                view.BringToFront();
                AcceptButton = save;
                UpdateNavigation();
            });
        }
        catch
        {
            view.Dispose();

            settingsView = null;
            homeView.Show();
            AcceptButton = null;
            UpdateNavigation();
            throw;
        }
    }
}
