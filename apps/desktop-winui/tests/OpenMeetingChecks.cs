using System.Text.Json;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Services;
using LiveCaptions.Desktop.ViewModels;

static class OpenMeetingChecks
{
    private static void Check(bool value, string reason)
    { if (!value) throw new Exception(reason); }

    public static async Task RunAsync()
    {
        var meeting = new MeetingData("D:/meetings/a", new MeetingMetadata("a", "周会", "2026-12-08T01:00:00+00:00",
            null, "ended", 0), [new TranscriptEntry(1, "live:1", 0, 2, "第一句")], []);
        // Like the real backend: the event precedes the response.
        var withEvent = new OpenBackend(meeting, emitEvent: true);
        var model = new DesktopViewModel(withEvent);
        await model.OpenAsync(new MeetingItem("D:/meetings/a", "周会", "2026-12-08T01:00:00+00:00", "ended"));
        Check(model.MeetingId == "a" && model.Entries.Count == 1, "Opened meeting was not shown");
        Check(withEvent.ChatLists == 1, "An opened meeting was loaded more than once");
        // A backend that only answers the request still gets the meeting on screen.
        var responseOnly = new OpenBackend(meeting, emitEvent: false);
        model = new DesktopViewModel(responseOnly);
        await model.OpenAsync(new MeetingItem("D:/meetings/a", "周会", "2026-12-08T01:00:00+00:00", "ended"));
        Check(model.MeetingId == "a" && responseOnly.ChatLists == 1, "Response-only open was not loaded");
        Console.WriteLine("PASS: opening a meeting loads it once");
    }

    private sealed class OpenBackend(MeetingData meeting, bool emitEvent) : IBackendClient
    {
        public event Action<BackendEvent>? EventReceived;
        public event Action<string>? Disconnected { add { } remove { } }
        public int ChatLists { get; private set; }
        public Task<Hello> ConnectAsync() => throw new NotSupportedException();
        public Task<JsonElement> CallAsync(string method, object? parameters = null)
        {
            if (method == "chat.list")
            {
                ChatLists++;
                return Task.FromResult(JsonSerializer.SerializeToElement(
                    new ChatConversation(meeting.Metadata.Id, []), WireJson.Options));
            }
            var payload = JsonSerializer.SerializeToElement(meeting, WireJson.Options);
            if (method == "meetings.open" && emitEvent)
                EventReceived?.Invoke(new BackendEvent(1, null, "meeting.loaded", payload));
            return Task.FromResult(payload);
        }
        public ValueTask DisposeAsync() => ValueTask.CompletedTask;
    }
}
