using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text;
using System.Text.Json;
using LiveCaptions.Desktop.Models;

namespace LiveCaptions.Desktop.Services;

public sealed class BackendClient(string root, string? serviceRoot = null, string? verificationFile = null,
    string? nativeLibrary = null, string? pythonExecutable = null, TimeSpan? callTimeout = null,
    string? backend = null) : IBackendClient
{
    // Every request returns promptly or runs its work on a backend thread, so a request that
    // stays silent means the backend is stuck; the UI reports it instead of waiting forever.
    private static readonly TimeSpan DefaultTimeout = TimeSpan.FromSeconds(60);
    private static readonly TimeSpan SlowTimeout = TimeSpan.FromMinutes(2);
    private static readonly TimeSpan ExitGrace = TimeSpan.FromSeconds(60);

    private TimeSpan TimeoutFor(string method) => callTimeout ?? method switch
    {
        // Startup imports the runtime; shutdown drains the session; discovery may query a service.
        "hello" or "shutdown" or "devices.list" or "models.list" or "profiles.models"
            or "profiles.agent_version" or "profiles.agent_catalog" => SlowTimeout,
        _ => DefaultTimeout,
    };

    private Process? process;
    private readonly SemaphoreSlim writes = new(1, 1);
    private readonly object connectionGate = new();
    private bool connected;
    private readonly ConcurrentDictionary<long, TaskCompletionSource<JsonElement>> pending = new();
    private long nextId;
    private bool closing;
    private Task? reader;
    private Task? errors;
    public event Action<BackendEvent>? EventReceived;
    public event Action<string>? Disconnected;

    public async Task<Hello> ConnectAsync()
    {
        if (process is not null && !process.HasExited && connected)
            return WireJson.Read<Hello>(await CallAsync("hello"));
        if (process is not null && !process.HasExited) await EndProcessAsync(process);
        if (reader is not null) await reader;
        if (errors is not null) await errors;
        process?.Dispose();
        closing = false;
        var start = CreateStartInfo(root, serviceRoot, verificationFile, nativeLibrary, pythonExecutable,
            backend, Environment.GetEnvironmentVariable("YANCHUAN_BACKEND"));
        process = Process.Start(start) ?? throw new IOException("无法启动后端进程");
        lock (connectionGate) connected = true;
        reader = ReadAsync(process);
        errors = DrainErrorsAsync(process);
        var hello = WireJson.Read<Hello>(await CallAsync("hello"));
        if (hello.Protocol != 1) throw new InvalidDataException("后端协议版本不匹配");
        StartupMetrics.Record("backend_ready");
        return hello;
    }

    internal static ProcessStartInfo CreateStartInfo(string root, string? serviceRoot = null,
        string? verificationFile = null, string? nativeLibrary = null, string? pythonExecutable = null,
        string? backend = null, string? environmentBackend = null)
    {
        var (executable, isPython) = ApplicationPaths.ResolveBackend(root, backend, environmentBackend, pythonExecutable);
        if (!File.Exists(executable))
        {
            var message = isPython ? "请先运行启动脚本安装后端依赖。" : "找不到后端可执行文件。";
            throw new FileNotFoundException($"{message}路径：{executable}", executable);
        }
        var start = new ProcessStartInfo(executable)
        {
            WorkingDirectory = root, UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true,
            StandardInputEncoding = new UTF8Encoding(false),
            StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8,
        };
        if (isPython)
        {
            start.ArgumentList.Add("-u"); start.ArgumentList.Add("-m");
            start.ArgumentList.Add("livecaptions_backend");
            start.Environment["PYTHONUTF8"] = "1";
            start.Environment["PYTHONDONTWRITEBYTECODE"] = "1";
        }
        start.ArgumentList.Add("--root");
        start.ArgumentList.Add(serviceRoot ?? root);
        if (verificationFile is not null)
        { start.ArgumentList.Add("--verify-pcm"); start.ArgumentList.Add(verificationFile); }
        if (nativeLibrary is not null)
        { start.ArgumentList.Add("--native-library"); start.ArgumentList.Add(nativeLibrary); }
        return start;
    }

    public async Task<JsonElement> CallAsync(string method, object? parameters = null)
    {
        var target = process;
        if (target is null || target.HasExited) throw new IOException("后端未连接，请重新连接。");
        var id = Interlocked.Increment(ref nextId);
        var source = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        lock (connectionGate)
        {
            if (!connected) throw new IOException("后端未连接，请重新连接。");
            pending[id] = source;
        }
        try
        {
            var message = JsonSerializer.Serialize(new { id, method, @params = parameters ?? new { } }, WireJson.Options);
            await writes.WaitAsync();
            try { await target.StandardInput.WriteLineAsync(message); await target.StandardInput.FlushAsync(); }
            finally { writes.Release(); }
            var timeout = TimeoutFor(method);
            try { return await source.Task.WaitAsync(timeout); }
            catch (TimeoutException)
            {
                // A late response finds no pending request and is dropped by the reader.
                throw new TimeoutException($"后端在 {timeout.TotalSeconds:F0} 秒内没有响应，请稍后重试或重新连接。");
            }
        }
        catch { pending.TryRemove(id, out _); throw; }
    }

    private static async Task EndProcessAsync(Process target)
    {
        try { target.StandardInput.Close(); } catch (IOException) { }
        try { await target.WaitForExitAsync().WaitAsync(ExitGrace); }
        catch (TimeoutException)
        {
            // A stuck backend must not keep reconnect or exit waiting; end it and its children.
            try { target.Kill(entireProcessTree: true); } catch (InvalidOperationException) { }
            await target.WaitForExitAsync();
        }
    }

    private async Task ReadAsync(Process target)
    {
        string message = "后端已退出，已保存的会议记录可重新打开。";
        try
        {
            while (await target.StandardOutput.ReadLineAsync() is { } line)
            {
                using var doc = JsonDocument.Parse(line);
                var value = doc.RootElement;
                if (value.GetProperty("type").GetString() == "event")
                    EventReceived?.Invoke(WireJson.Read<BackendEvent>(value));
                else if (value.TryGetProperty("id", out var identifier) && identifier.TryGetInt64(out var id)
                         && pending.TryRemove(id, out var response))
                {
                    if (value.TryGetProperty("error", out var error))
                        response.TrySetException(new InvalidOperationException(error.GetProperty("message").GetString()));
                    else response.TrySetResult(value.GetProperty("result").Clone());
                }
            }
        }
        catch (Exception ex) when (ex is IOException or JsonException or InvalidOperationException)
        { message = "后端通信中断，请重新连接。"; }
        finally
        {
            lock (connectionGate)
            {
                connected = false;
                foreach (var pair in pending)
                    if (pending.TryRemove(pair.Key, out var source)) source.TrySetException(new IOException(message));
            }
            if (!closing) Disconnected?.Invoke(message);
        }
    }

    private async Task DrainErrorsAsync(Process target)
    {
        var path = ApplicationPaths.BackendLogPath(serviceRoot ?? root);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        RotateLog(path);
        await using var file = new FileStream(path,
            FileMode.Append, FileAccess.Write, FileShare.ReadWrite);
        await using var log = new StreamWriter(file, Encoding.UTF8);
        // Python's adapter never logs requests or configuration payloads.
        while (await target.StandardError.ReadLineAsync() is { } line)
        { await log.WriteLineAsync(line); await log.FlushAsync(); }
    }

    // Each backend start appends to one log; keep the current file and one older generation.
    internal const long LogLimitBytes = 5 * 1024 * 1024;

    internal static void RotateLog(string path)
    {
        try
        {
            if (File.Exists(path) && new FileInfo(path).Length > LogLimitBytes)
                File.Move(path, path + ".1", overwrite: true);
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
    }

    public async ValueTask DisposeAsync()
    {
        closing = true;
        if (process is { HasExited: false })
        {
            try { if (connected) await CallAsync("shutdown"); }
            catch (Exception error) when (error is IOException or TimeoutException) { }
            await EndProcessAsync(process);
        }
        if (reader is not null) await reader;
        if (errors is not null) await errors;
        process?.Dispose();
        process = null;
    }
}
