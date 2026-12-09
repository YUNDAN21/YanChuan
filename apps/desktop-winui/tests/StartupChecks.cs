using System.Text.Json;
using System.Collections.Concurrent;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Services;
using LiveCaptions.Desktop.ViewModels;

static class StartupChecks
{
    public static async Task RunAsync()
    {
        var backend = new StartupBackend();
        var model = new DesktopViewModel(backend);
        model.PrepareConnection(action => action());
        model.PrepareConnection(action => action());
        await backend.Started.Task.WaitAsync(TimeSpan.FromSeconds(5));
        if (model.Connected || backend.Calls != 1) throw new Exception("Prepared connection was duplicated or applied early");
        var apply = model.ConnectAsync();
        if (apply.IsCompleted) throw new Exception("Startup did not wait for the prepared hello");
        backend.Hello.SetResult(new Hello(1, new Configuration(),
            new Snapshot(0, null, "idle", "idle", false, false, "", null, [], null)));
        await apply;
        if (!model.Connected || backend.Calls != 1 || backend.Methods is not ["meetings.list", "devices.list"])
            throw new Exception("Prepared connection changed initialization order or fetched hello twice");
        await model.ConnectAsync();
        if (backend.Calls != 2) throw new Exception("Reconnect reused a stale hello");
        var failing = new StartupBackend();
        model = new DesktopViewModel(failing);
        model.PrepareConnection(action => action());
        failing.Hello.SetException(new IOException("fixture startup failure"));
        try { await model.ConnectAsync(); throw new Exception("Startup failure was lost"); }
        catch (IOException) { }
        if (model.Connected) throw new Exception("Failed startup marked the model connected");
        await CheckEarlyNotificationsAsync();
        Console.WriteLine("PASS: parallel startup, single hello, original initialization order and reconnect");
    }

    private static async Task CheckEarlyNotificationsAsync()
    {
        var backend = new StartupBackend { NotifyWhileConnecting = true };
        var model = new DesktopViewModel(backend);
        var pending = new ConcurrentQueue<Action>();
        var notifications = 0;
        model.PropertyChanged += (_, _) => notifications++;
        model.PrepareConnection(pending.Enqueue);
        await backend.Started.Task.WaitAsync(TimeSpan.FromSeconds(5));
        if (backend.Hello.Task.IsCompleted || pending.Count != 2 || notifications != 0 ||
            model.State != "idle" || model.Error != "")
            throw new Exception("Early backend notifications bypassed the supplied UI dispatcher");
        if (!pending.TryDequeue(out var received)) throw new Exception("Missing queued event");
        received();
        if (model.State != "preparing" || notifications == 0)
            throw new Exception("Queued event was not applied by the UI dispatcher");
        var afterEvent = notifications;
        if (!pending.TryDequeue(out var disconnected)) throw new Exception("Missing queued disconnect");
        disconnected();
        if (model.Status != "后端已断开" || model.Error != "fixture early disconnect" ||
            notifications <= afterEvent || model.Connected)
            throw new Exception("Queued disconnect lost the original failure state");
        backend.Hello.SetException(new IOException("fixture early disconnect"));
        try { await model.ConnectAsync(); throw new Exception("Early connection failure was lost"); }
        catch (IOException) { }
    }

    private sealed class StartupBackend : IBackendClient
    {
        public event Action<BackendEvent>? EventReceived;
        public event Action<string>? Disconnected;
        public bool NotifyWhileConnecting;
        public readonly TaskCompletionSource Started = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public readonly TaskCompletionSource<Hello> Hello = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public int Calls;
        public readonly List<string> Methods = [];
        public Task<Hello> ConnectAsync()
        {
            Interlocked.Increment(ref Calls);
            if (NotifyWhileConnecting)
            {
                EventReceived?.Invoke(new BackendEvent(1, "fixture-session", "state",
                    JsonSerializer.SerializeToElement(new { state = "preparing", mode = "meeting", active = true })));
                Disconnected?.Invoke("fixture early disconnect");
            }
            Started.TrySetResult();
            return Hello.Task;
        }
        public Task<JsonElement> CallAsync(string method, object? parameters = null)
        {
            Methods.Add(method);
            return Task.FromResult(JsonSerializer.SerializeToElement(Array.Empty<object>()));
        }
        public ValueTask DisposeAsync() => ValueTask.CompletedTask;
    }
}
