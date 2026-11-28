using System;
using System.IO;
using System.Media;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.Win32;
using NAudio.Wave;

[assembly: System.Reflection.AssemblyTitle("clippings")]
[assembly: System.Reflection.AssemblyProduct("clippings")]

sealed partial class ReplayShelf
{
    const string AppName = "clippings";
    const string SoundFilter = "Audio files|*.wav;*.mp3;*.m4a;*.aac;*.flac;*.ogg;*.opus;*.wma;*.aiff;*.aif|All files|*.*";

    const string NotificationAppId = "yarticann.Clippings";
    object notificationSender;
    SoundPlayer clipSound;

    void ShowWindowsNotification(string title, string message)
    {
        try
        {
            const string notifications = "Windows.UI.Notifications.";
            const string projection = ", Windows, ContentType=WindowsRuntime";
            if (notificationSender == null)
            {
                using (var key = Registry.CurrentUser.CreateSubKey(@"Software\Classes\AppUserModelId\" + NotificationAppId))
                    key.SetValue("DisplayName", AppName);
                var manager = Type.GetType(notifications + "ToastNotificationManager" + projection, true);
                notificationSender = manager.GetMethod("CreateToastNotifier", new[] { typeof(string) })
                    .Invoke(null, new object[] { NotificationAppId });
            }

            var xmlType = Type.GetType("Windows.Data.Xml.Dom.XmlDocument" + projection, true);
            var xml = Activator.CreateInstance(xmlType);
            string content = "<toast><visual><binding template=\"ToastGeneric\"><text>" +
                System.Security.SecurityElement.Escape(title) + "</text><text>" +
                System.Security.SecurityElement.Escape(message) + "</text></binding></visual></toast>";
            xmlType.GetMethod("LoadXml", new[] { typeof(string) }).Invoke(xml, new object[] { content });
            var toastType = Type.GetType(notifications + "ToastNotification" + projection, true);
            var toast = Activator.CreateInstance(toastType, xml);
            var notifierType = Type.GetType(notifications + "ToastNotifier" + projection, true);
            notifierType.GetMethod("Show", new[] { toastType }).Invoke(notificationSender, new[] { toast });
        }
        catch (Exception error) { RecordDiagnosticFailure("Notification could not be shown", error.GetBaseException().Message); }
    }

    static string ImportClipSound(string source)
    {
        string destination = Path.Combine(Data, "sound-" + Guid.NewGuid().ToString("N") + ".wav");
        try
        {
            RunTool("ffmpeg.exe", "-v error -nostdin -i " + Quote(source) +
                " -map 0:a:0 -vn -t 10 -ac 2 -ar 44100 -c:a pcm_s16le " + Quote(destination), 20000);
            using (var sound = new SoundPlayer(destination)) sound.Load();
            return destination;
        }
        catch
        {
            DeleteStagedSound(destination);
            throw;
        }
    }

    static void VerifySoundImport(string folder)
    {
        foreach (var extension in new[] { "wav", "mp3", "m4a", "aac", "flac" })
        {
            string source = Path.Combine(folder, "tone." + extension);
            RunTool("ffmpeg.exe", "-v error -nostdin -f lavfi -i sine=frequency=440:duration=0.15 " + Quote(source));
            string imported = ImportClipSound(source);
            DeleteStagedSound(imported);
        }
    }

    static void DeleteStagedSound(string path)
    {
        if (String.IsNullOrEmpty(path)) return;
        if (!String.Equals(Path.GetDirectoryName(path), Data, StringComparison.OrdinalIgnoreCase) ||
            !Path.GetFileName(path).StartsWith("sound-", StringComparison.Ordinal) ||
            !Path.GetExtension(path).Equals(".wav", StringComparison.OrdinalIgnoreCase)) return;
        try { File.Delete(path); }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    static SoundPlayer CreateSound(string path, int volume)
    {
        if (volume <= 0) return null;
        if (String.IsNullOrEmpty(path))
        {
            string setting = Registry.GetValue(@"HKEY_CURRENT_USER\AppEvents\Schemes\Apps\.Default\SystemAsterisk\.Current", "", null) as string;
            if (String.IsNullOrEmpty(setting)) return null;
            path = Environment.ExpandEnvironmentVariables(setting);
        }
        if (!File.Exists(path) || new FileInfo(path).Length > 2000000)
            throw new ActionableError("The selected sound is unavailable.");

        using (var reader = new AudioFileReader(path))
        {
            reader.Volume = volume / 100f;
            var memory = new MemoryStream();
            try
            {
                using (var writer = new WaveFileWriter(memory, new WaveFormat(reader.WaveFormat.SampleRate, 16, reader.WaveFormat.Channels)))
                {
                    var samples = new float[4096];
                    int count;
                    while ((count = reader.Read(samples, 0, samples.Length)) > 0) writer.WriteSamples(samples, 0, count);
                }
                var player = new SoundPlayer(new MemoryStream(memory.ToArray(), false));
                try { player.Load(); }
                catch { ReleaseSound(player); throw; }
                return player;
            }
            finally { memory.Dispose(); }
        }
    }

    static void ReleaseSound(SoundPlayer player)
    {
        if (player == null) return;
        if (player.Stream != null) player.Stream.Dispose();
        player.Dispose();
    }

    void LoadClipSound()
    {
        ReleaseSound(clipSound);
        clipSound = null;
        if (!settings.SaveSound || settings.ClipSoundVolume == 0) return;
        try { clipSound = CreateSound(settings.SoundPath, settings.ClipSoundVolume); }
        catch (Exception error)
        {
            ReportFailure("Clip sound unavailable", error);
            if (!String.IsNullOrEmpty(settings.SoundPath))
                try { clipSound = CreateSound(null, settings.ClipSoundVolume); }
                catch (Exception fallbackError) { ReportFailure("Default sound unavailable", fallbackError); }
        }
    }

    void PlaySaveFeedback()
    {
        if (smokeMode || clipSound == null) return;
        try { clipSound.Play(); }
        catch (Exception error) { ReportFailure("Clip sound failed", error); }
    }

    string ExplainFailure(string title, Exception error)
    {
        RecordDiagnosticFailure(title, error.Message);
        string message = DescribeFailure(title, error);
        if (!smokeMode && !IsDisposed && tray.Visible)
        {
            string banner = message.Length > 245 ? message.Substring(0, 242) + "." : message;
            ShowWindowsNotification(title, banner);
        }
        return message;
    }

    static string DescribeFailure(string title, Exception error)
    {
        var known = error as ActionableError;
        if (known != null) return known.Message;
        switch (ClassifyError(error.Message))
        {
            case "Disk full": return title + ". Free up disk space and try again.";
            case "Access denied": return title + ". Check the file or folder permissions.";
            case "File locked": return title + ". Close any app using the file and try again.";
            case "File missing": return title + ". Check that the required file still exists.";
            case "Encoder unavailable": return title + ". Choose another encoder in Video settings.";
            case "Capture source unavailable": return title + ". Make sure the capture window is open and visible.";
            case "Buffer not ready": return title + ". Wait for the replay buffer to collect footage.";
            case "Name already exists": return title + ". Choose a different name.";
            case "Unsupported media": return title + ". Try a supported media format.";
            case "Audio device unavailable": return title + ". Check the selected device in Audio settings and try again.";
            case "Timeout": return title + ". The operation took too long. Try again.";
            case "Invalid input": return title + ". Check the selected options and try again.";
            default: return title + ". Try again. If it keeps happening, check the diagnostic report.";
        }
    }

    // Only app-written explanations should use this type.
    sealed class ActionableError : System.IO.IOException
    {
        public ActionableError(string message) : base(message) { }
    }

    void ReportFailure(string title, Exception error)
    {
        if (!IsDisposed) SetStatus(ExplainFailure(title, error));
    }

    void ReportActionableFailure(string title, string message)
    {
        ReportFailure(title, new ActionableError(message));
    }
}
