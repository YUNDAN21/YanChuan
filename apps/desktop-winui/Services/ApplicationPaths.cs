using System.Text.Json;

namespace LiveCaptions.Desktop.Services;

public static class ApplicationPaths
{
    public const string RuntimeMarker = "yanchuan.runtime.json";
    public static string BackendLogPath(string dataRoot) =>
        Path.Combine(dataRoot, "data", "desktop-backend", "stderr.log");
    public static string ThemeCachePath(string dataRoot) =>
        Path.Combine(dataRoot, "data", "desktop-winui", "theme.txt");
    public static string? FindMarker(string root)
    {
        foreach (var name in new[] { RuntimeMarker, "livecaptions.runtime.json" })
        {
            var path = Path.Combine(root, name);
            if (File.Exists(path)) return path;
        }
        return null;
    }

    internal static string? ReadRuntimeValue(string marker, string name)
    {
        using var document = JsonDocument.Parse(File.ReadAllText(marker));
        return document.RootElement.ValueKind == JsonValueKind.Object
            && document.RootElement.TryGetProperty(name, out var value)
            && value.ValueKind == JsonValueKind.String
            && value.GetString() is { Length: > 0 } text ? text : null;
    }

    internal static string? BackendArgument(string[] arguments)
    {
        var index = Array.IndexOf(arguments, "--backend");
        if (index < 0) return null;
        if (index + 1 == arguments.Length || string.IsNullOrWhiteSpace(arguments[index + 1])
            || arguments[index + 1].StartsWith("--", StringComparison.Ordinal))
            throw new ArgumentException("--backend 须指定 python、rust 或后端 exe 的完整路径。");
        return arguments[index + 1];
    }

    internal static (string Executable, bool IsPython) ResolveBackend(
        string root, string? backend, string? environmentBackend, string? pythonExecutable)
    {
        var selection = string.IsNullOrWhiteSpace(backend) ? null : backend;
        selection ??= string.IsNullOrWhiteSpace(environmentBackend) ? null : environmentBackend;
        var marker = selection is null ? FindMarker(root) : null;
        var markerBackend = marker is null ? null : ReadRuntimeValue(marker, "backend");
        selection ??= markerBackend;

        if (selection is null || selection.Equals("python", StringComparison.OrdinalIgnoreCase))
        {
            var bundled = Path.Combine(root, "backend", "python", "python.exe");
            return (pythonExecutable ?? (File.Exists(bundled) ? bundled
                : Path.Combine(root, "apps", "desktop-backend", ".venv", "Scripts", "python.exe")), true);
        }

        if (selection.Equals("rust", StringComparison.OrdinalIgnoreCase))
        {
            const string name = "yanchuan-backend.exe";
            if ((marker ?? FindMarker(root)) is not null) return (Path.Combine(root, "backend", name), false);
            var release = Path.Combine(root, "rust", "target", "release", name);
            var debug = Path.Combine(root, "rust", "target", "debug", name);
            return (File.Exists(release) || !File.Exists(debug) ? release : debug, false);
        }

        if (!Path.GetExtension(selection).Equals(".exe", StringComparison.OrdinalIgnoreCase)
            || (markerBackend is null && !Path.IsPathFullyQualified(selection)))
            throw new ArgumentException("后端须指定为 python、rust 或后端 exe 的完整路径。");
        var executable = markerBackend is null ? selection : Path.GetFullPath(selection, Path.GetFullPath(root));
        var nameOfExecutable = Path.GetFileName(executable);
        var isPython = nameOfExecutable.Equals("python.exe", StringComparison.OrdinalIgnoreCase)
            || nameOfExecutable.Equals("pythonw.exe", StringComparison.OrdinalIgnoreCase);
        return (markerBackend is not null && isPython ? pythonExecutable ?? executable : executable, isPython);
    }

    public static string DataRoot(string root, string localAppData, string? explicitRoot = null)
    {
        if (explicitRoot is not null) return explicitRoot;
        if (FindMarker(root) is null) return root;
        // Existing installations keep their configuration, API credentials, meetings and model paths.
        var legacy = Path.Combine(localAppData, "LiveCaptions");
        return Directory.Exists(legacy) ? legacy : Path.Combine(localAppData, "YanChuan");
    }
}
