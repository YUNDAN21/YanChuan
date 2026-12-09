using System.Diagnostics;
using System.Text.Json;

namespace LiveCaptions.Desktop.Services;

internal static class StartupMetrics
{
    private static readonly object Gate = new();
    // Opt-in measurements contain only stages and elapsed time, never application data.
    internal static void Record(string stage)
    {
        if (Environment.GetEnvironmentVariable("YANCHUAN_STARTUP_TRACE") is not { Length: > 0 } path) return;
        try
        {
            using var process = Process.GetCurrentProcess();
            var seconds = (DateTime.UtcNow - process.StartTime.ToUniversalTime()).TotalSeconds;
            lock (Gate)
                File.AppendAllText(path, JsonSerializer.Serialize(new { stage, seconds, pid = process.Id }) + Environment.NewLine);
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
    }
}
