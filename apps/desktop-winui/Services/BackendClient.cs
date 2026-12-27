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

    private sealed class Connection(Process process)
    {
        internal Process Process { get; } = process;
        internal readonly SemaphoreSlim Writes = new(1, 1);
        internal readonly ConcurrentDictionary<long, TaskCompletionSource<JsonElement>> Pending = new();
        internal Task Reader = Task.CompletedTask;
        internal Task Errors = Task.CompletedTask;
        internal volatile bool Ready, Lost, Closing;
    }

    private readonly SemaphoreSlim lifecycle = new(1, 1);
    private readonly object connectionGate = new();
    private Connection? current;
    private bool disposed;
    private long nextId;
    public event Action<BackendEvent>? EventReceived;
    public event Action<string>? Disconnected;

    public async Task<Hello> ConnectAsync()
    {
        await lifecycle.WaitAsync();
        try
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            var session = current;
            if (session is null || session.Process.HasExited || session.Lost)
            {
                if (session is not null) await ReleaseAsync(session, false);
                var start = CreateStartInfo(root, serviceRoot, verificationFile, nativeLibrary, pythonExecutable,
                    backend, Environment.GetEnvironmentVariable("YANCHUAN_BACKEND"));
                session = new Connection(Process.Start(start) ?? throw new IOException("无法启动后端进程"));
                lock (connectionGate) current = session;
                session.Errors = DrainErrorsAsync(session.Process);
                session.Reader = ReadAsync(session);
            }
            try
            {
                var hello = WireJson.Read<Hello>(await SendAsync(session, "hello", null));
                if (hello.Protocol != 1) throw new InvalidDataException("后端协议版本不匹配");
                lock (connectionGate)
                {
                    if (session.Lost) throw new IOException("后端已断开，请重新连接。");
                    session.Ready = true;
                }
                StartupMetrics.Record("backend_ready");
                return hello;
            }
            catch
            {
                await ReleaseAsync(session, false);
                throw;
            }
        }
        finally { lifecycle.Release(); }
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

    public Task<JsonElement> CallAsync(string method, object? parameters = null)
    {
        Connection? session;
        lock (connectionGate) session = current;
        return session is null
            ? Task.FromException<JsonElement>(new IOException("后端未连接，请重新连接。"))
            : SendAsync(session, method, parameters);
    }

    private async Task<JsonElement> SendAsync(Connection session, string method, object? parameters)
    {
        var timeout = TimeoutFor(method);
        using var deadline = new CancellationTokenSource(timeout);
        var id = Interlocked.Increment(ref nextId);
        var source = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        lock (connectionGate)
        {
            if (session != current || session.Lost || (!session.Ready && method != "hello")
                || (session.Closing && method != "shutdown"))
                throw new IOException("后端未连接，请重新连接。");
            session.Pending[id] = source;
        }
        var sent = false;
        try
        {
            var message = JsonSerializer.Serialize(new { id, method, @params = parameters ?? new { } }, WireJson.Options);
            await session.Writes.WaitAsync(deadline.Token);
            // Redirected anonymous pipes may block synchronously even for WriteLineAsync.
            var write = Task.Run(async () => {
                try
                {
                    var input = session.Process.StandardInput;
                    await input.WriteLineAsync(message);
                    await input.FlushAsync();
                }
                finally { session.Writes.Release(); }
            });
            _ = write.ContinueWith(t => { _ = t.Exception; }, TaskContinuationOptions.OnlyOnFaulted);
            await write.WaitAsync(deadline.Token);
            sent = true;
            return await source.Task.WaitAsync(deadline.Token);
        }
        catch (OperationCanceledException) when (deadline.IsCancellationRequested)
        {
            session.Pending.TryRemove(id, out _);
            // A completed write can still receive a late response. An incomplete frame
            // makes the whole pipe unusable and must never share a later connection.
            if (!sent)
            {
                Disconnect(session, "后端写入超时，请重新连接。");
                Abort(session.Process);
            }
            throw new TimeoutException($"后端在 {timeout.TotalSeconds:F0} 秒内没有响应，请稍后重试或重新连接。");
        }
        catch (IOException)
        {
            Disconnect(session, "后端通信中断，请重新连接。");
            throw;
        }
        finally { session.Pending.TryRemove(id, out _); }
    }

    private static void Abort(Process target)
    {
        try { if (!target.HasExited) target.Kill(entireProcessTree: true); }
        catch (Exception ex) when (ex is InvalidOperationException or System.ComponentModel.Win32Exception) { }
    }

    private void Disconnect(Connection session, string message)
    {
        bool notify;
        lock (connectionGate)
        {
            if (session.Lost) return;
            session.Lost = true;
            notify = current == session && session.Ready && !session.Closing;
            foreach (var pair in session.Pending)
                if (session.Pending.TryRemove(pair.Key, out var source))
                    source.TrySetException(new IOException(message));
        }
        if (notify) Disconnected?.Invoke(message);
    }

    private async Task ReadAsync(Connection session)
    {
        string message = "后端已退出，已保存的会议记录可重新打开。";
        try
        {
            while (await session.Process.StandardOutput.ReadLineAsync() is { } line)
            {
                lock (connectionGate)
                    if (current != session || session.Lost) return;
                using var doc = JsonDocument.Parse(line);
                var value = doc.RootElement;
                if (value.GetProperty("type").GetString() == "event")
                    EventReceived?.Invoke(WireJson.Read<BackendEvent>(value));
                else if (value.TryGetProperty("id", out var identifier) && identifier.TryGetInt64(out var id)
                         && session.Pending.TryRemove(id, out var response))
                {
                    if (value.TryGetProperty("error", out var error))
                        response.TrySetException(new InvalidOperationException(error.GetProperty("message").GetString()));
                    else response.TrySetResult(value.GetProperty("result").Clone());
                }
            }
        }
        catch (Exception ex) when (ex is IOException or JsonException or InvalidOperationException or KeyNotFoundException)
        { message = "后端通信中断，请重新连接。"; }
        finally { Disconnect(session, message); }
    }

    private Task DrainErrorsAsync(Process target) => DrainLogAsync(target.StandardError, () =>
    {
        var path = ApplicationPaths.BackendLogPath(serviceRoot ?? root);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        RotateLog(path);
        return new StreamWriter(new FileStream(path, FileMode.Append, FileAccess.Write, FileShare.ReadWrite), Encoding.UTF8);
    });

    internal static async Task DrainLogAsync(TextReader input, Func<TextWriter> open)
    {
        try
        {
            try
            {
                await using var log = open();
                while (await input.ReadLineAsync() is { } line)
                { await log.WriteLineAsync(line); await log.FlushAsync(); }
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException or NotSupportedException)
            {
                Debug.WriteLine("后端日志不可写，继续读取诊断输出。");
                while (await input.ReadLineAsync() is not null) { }
            }
        }
        catch (Exception error) when (error is IOException or ObjectDisposedException) { }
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

    private async Task ReleaseAsync(Connection session, bool shutdown)
    {
        lock (connectionGate) session.Closing = true;
        var target = session.Process;
        if (!target.HasExited && shutdown && session.Ready && !session.Lost)
        {
            try { await SendAsync(session, "shutdown", null); }
            catch (Exception error) when (error is IOException or TimeoutException) { }
            catch
            {
                // A refused shutdown keeps the live session available for a save retry.
                lock (connectionGate) session.Closing = false;
                throw;
            }
        }
        try
        {
            if (!target.HasExited)
            {
                var close = Task.Run(() => {
                    try { target.StandardInput.Close(); }
                    catch (Exception error) when (error is IOException or InvalidOperationException) { }
                });
                try { await Task.WhenAll(close, target.WaitForExitAsync()).WaitAsync(callTimeout ?? ExitGrace); }
                catch (TimeoutException)
                {
                    Abort(target);
                    await target.WaitForExitAsync().WaitAsync(ExitGrace);
                }
            }
            try { await Task.WhenAll(session.Reader, session.Errors).WaitAsync(TimeSpan.FromSeconds(2)); }
            catch (TimeoutException) { }
        }
        finally
        {
            Disconnect(session, "后端连接已关闭。");
            lock (connectionGate) if (current == session) current = null;
            target.Dispose();
        }
    }

    public async ValueTask DisposeAsync()
    {
        await lifecycle.WaitAsync();
        try
        {
            if (current is { } session) await ReleaseAsync(session, true);
            disposed = true;
        }
        finally { lifecycle.Release(); }
    }
}
