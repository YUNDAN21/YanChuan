using System.Text.Json;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Services;
using LiveCaptions.Desktop.ViewModels;

static class RecordingRetentionChecks
{
    private static void Check(bool value, string reason)
    { if (!value) throw new Exception(reason); }

    public static async Task RunAsync()
    {
        var backend = new RecordingBackend();
        var model = new DesktopViewModel(backend);
        await model.ConnectAsync();
        Check(model.Configuration.RecordingRetention == "none" && model.Configuration.RecordingRetentionCount == 10,
            "Legacy settings did not default to no recordings / ten recent meetings");
        var saved = await model.ConfigureRecordingRetentionAsync("recent", 1, preview => {
            Check(preview.DeletionCount == 2 && preview.TotalBytes == 64088, "Deletion preview lost count or bytes");
            return Task.FromResult(false);
        });
        Check(!saved && backend.Saved == 0, "Cancelling deletion saved settings");
        saved = await model.ConfigureRecordingRetentionAsync("none", 10, _ => Task.FromResult(true));
        Check(saved && backend.Saved == 1 && backend.Confirmation == "approved-preview", "Confirmation token was not sent");
        backend.Emit("meeting.loaded", new MeetingData("service-directory", new("a", "公开会议", "", null, "ended", 0), [], [], RecordingPath: "service-recording.wav"));
        Check(model.RecordingPath == "service-recording.wav", "Recording path must come from meeting response");
        backend.Emit("meeting.recording", new MeetingRecordingInfo("other", "wrong.wav"));
        Check(model.RecordingPath == "service-recording.wav", "Another meeting changed current recording");
        backend.Emit("meeting.recording", new MeetingRecordingInfo("a", null));
        Check(model.RecordingPath is null, "Recording cleanup did not remove the action");
        Console.WriteLine("PASS: recording preview, cancellation, confirmation and meeting-owned paths");
    }

    private sealed class RecordingBackend : IBackendClient
    {
        public event Action<BackendEvent>? EventReceived;
        public event Action<string>? Disconnected { add { } remove { } }
        private long sequence;
        public int Saved;
        public string? Confirmation;
        public Task<Hello> ConnectAsync() => Task.FromResult(new Hello(1, new(),
            new(0, null, "idle", "idle", false, false, "", null, [], null)));
        public Task<JsonElement> CallAsync(string method, object? parameters = null)
        {
            if (method == "recordings.preview")
                return Task.FromResult(JsonSerializer.SerializeToElement(new RecordingRetentionPreview("approved-preview", 2, 64088), WireJson.Options));
            if (method == "recordings.configure")
            {
                Saved++;
                Confirmation = JsonSerializer.SerializeToElement(parameters, WireJson.Options).GetProperty("confirmation").GetString();
            }
            if (method == "chat.list") return Task.FromResult(JsonSerializer.SerializeToElement(new ChatConversation("a", []), WireJson.Options));
            return Task.FromResult(JsonSerializer.SerializeToElement(Array.Empty<object>()));
        }
        public void Emit(string name, object payload) => EventReceived?.Invoke(new(++sequence, null, name,
            JsonSerializer.SerializeToElement(payload, WireJson.Options)));
        public ValueTask DisposeAsync() => ValueTask.CompletedTask;
    }
}
