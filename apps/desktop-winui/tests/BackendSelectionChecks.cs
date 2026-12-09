using LiveCaptions.Desktop.Services;

internal static class BackendSelectionChecks
{
    public static void Run()
    {
        var fixture = Directory.CreateTempSubdirectory("yanchuan-backend-selection-");
        try { CheckSelection(fixture.FullName); }
        finally { fixture.Delete(recursive: true); }
        Console.WriteLine("PASS: backend selection and launch arguments (no backend started)");
    }

    private static void CheckSelection(string root)
    {
        var python = Path.Combine(root, "apps", "desktop-backend", ".venv", "Scripts", "python.exe");
        var release = Path.Combine(root, "rust", "target", "release", "yanchuan-backend.exe");
        var debug = Path.Combine(root, "rust", "target", "debug", "yanchuan-backend.exe");
        var bundledPython = Path.Combine(root, "backend", "python", "python.exe");
        var bundledRust = Path.Combine(root, "backend", "yanchuan-backend.exe");
        var custom = Path.Combine(root, "custom backend", "backend.exe");
        var customPython = Path.Combine(root, "custom backend", "pythonw.exe");
        var marker = Path.Combine(root, ApplicationPaths.RuntimeMarker);
        var legacyMarker = Path.Combine(root, "livecaptions.runtime.json");

        Check(ApplicationPaths.BackendArgument(["--verify-startup"]) is null, "Unexpected backend flag");
        Check(ApplicationPaths.BackendArgument([root, "--step2-only", "--backend", custom]) == custom,
            "Backend argument with spaces was split");
        CheckError<ArgumentException>(() => ApplicationPaths.BackendArgument(["--backend"]), "--backend");
        CheckError<ArgumentException>(() => ApplicationPaths.BackendArgument(["--backend", "--step2-only"]), "--backend");
        CheckError<ArgumentException>(() => BackendClient.CreateStartInfo(root, backend: "relative.exe"), "完整路径");

        CheckError<FileNotFoundException>(() => BackendClient.CreateStartInfo(root), python);
        CheckError<FileNotFoundException>(() => BackendClient.CreateStartInfo(root, backend: "rust"), release);
        CreatePlaceholder(python);
        CreatePlaceholder(debug);
        Check(BackendClient.CreateStartInfo(root).FileName == python, "Default did not choose development Python");
        Check(BackendClient.CreateStartInfo(root, backend: "rust").FileName == debug, "Rust debug fallback failed");
        CreatePlaceholder(release);
        Check(BackendClient.CreateStartInfo(root, backend: "rust").FileName == release, "Rust release did not win over debug");

        CreatePlaceholder(bundledPython);
        CreatePlaceholder(bundledRust);
        CreatePlaceholder(custom);
        CreatePlaceholder(customPython);
        File.WriteAllText(marker, "{}");
        Check(BackendClient.CreateStartInfo(root).FileName == bundledPython, "Marker without backend did not choose bundled Python");
        File.WriteAllText(marker, """{"backend":false}""");
        Check(BackendClient.CreateStartInfo(root).FileName == bundledPython, "Non-string marker field did not choose bundled Python");
        Check(BackendClient.CreateStartInfo(root, backend: "rust").FileName == bundledRust, "Packaged Rust path was ignored");
        File.WriteAllText(marker, """{"backend":"backend/yanchuan-backend.exe"}""");
        File.WriteAllText(legacyMarker, """{"backend":"backend/python/python.exe"}""");
        Check(BackendClient.CreateStartInfo(root).FileName == bundledRust, "Current marker did not win over legacy marker");
        Check(BackendClient.CreateStartInfo(root, environmentBackend: "python").FileName == bundledPython,
            "YANCHUAN_BACKEND did not win over marker");
        Check(BackendClient.CreateStartInfo(root, backend: " \t", environmentBackend: "python").FileName == bundledPython,
            "Whitespace backend did not defer to the environment");
        Check(BackendClient.CreateStartInfo(root, backend: custom, environmentBackend: "python").FileName == custom,
            "Command line did not win over environment");
        var missing = Path.Combine(root, "missing.exe");
        CheckError<FileNotFoundException>(() => BackendClient.CreateStartInfo(root,
            backend: missing, environmentBackend: "python"), missing);

        File.Delete(marker);
        var pythonStart = BackendClient.CreateStartInfo(root, root, "sample file.wav", "custom runtime.dll");
        var rustStart = BackendClient.CreateStartInfo(root, root, "sample file.wav", "custom runtime.dll", backend: custom);
        string[] sharedArguments = ["--root", root, "--verify-pcm", "sample file.wav", "--native-library", "custom runtime.dll"];
        Check(pythonStart.FileName == bundledPython && pythonStart.ArgumentList.SequenceEqual(
            new[] { "-u", "-m", "livecaptions_backend" }.Concat(sharedArguments)), "Legacy Python launch changed");
        Check(BackendClient.CreateStartInfo(root, backend: customPython).ArgumentList[0] == "-u",
            "Explicit pythonw.exe was treated as a direct backend");
        Check(BackendClient.CreateStartInfo(root, pythonExecutable: customPython).FileName == customPython,
            "Legacy Python override was ignored");
        Check(rustStart.ArgumentList.SequenceEqual(sharedArguments), "Direct executable arguments changed");
        foreach (var name in new[] { "PYTHONUTF8", "PYTHONDONTWRITEBYTECODE" })
        {
            Check(pythonStart.Environment[name] == "1", $"Python launch did not set {name}");
            rustStart.Environment.TryGetValue(name, out var inherited);
            Check(inherited == Environment.GetEnvironmentVariable(name), $"Rust launch overrode {name}");
        }
        rustStart.Environment.TryGetValue("LC_ORT_DLL", out var ortLibrary);
        Check(ortLibrary == Environment.GetEnvironmentVariable("LC_ORT_DLL"), "Rust ONNX Runtime environment was changed");

        File.Delete(bundledRust);
        CheckError<FileNotFoundException>(() => BackendClient.CreateStartInfo(root, backend: "rust"), bundledRust);
    }

    private static void CreatePlaceholder(string path)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllText(path, "");
    }

    private static void CheckError<T>(Action action, string expectedText) where T : Exception
    {
        try { action(); }
        catch (T error) when (error.Message.Contains(expectedText, StringComparison.Ordinal)) { return; }
        throw new Exception($"Expected {typeof(T).Name} containing {expectedText}");
    }

    private static void Check(bool condition, string reason)
    { if (!condition) throw new Exception(reason); }
}
