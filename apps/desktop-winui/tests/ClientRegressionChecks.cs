using System.Globalization;
using System.Text.Json;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Services;
using LiveCaptions.Desktop.ViewModels;

static class ClientRegressionChecks
{
    private static void Check(bool ok, string message)
    {
        if (!ok) throw new Exception(message);
    }

    public static async Task RunAsync()
    {
        foreach (var failOpen in new[] { true, false })
        {
            var input = new StringReader("first\nsecond\nthird\n");
            await BackendClient.DrainLogAsync(input, () => failOpen ? throw new IOException() : new FullLog());
            Check(input.Peek() < 0, "stderr was not drained after log failure");
        }

        var old = CultureInfo.CurrentCulture;
        try
        {
            foreach (var culture in new[] { "zh-CN", "de-DE" })
            {
                CultureInfo.CurrentCulture = CultureInfo.GetCultureInfo(culture);
                var usage = new ChatContextUsage("m", 4000, 4096, 8096, 8192, false, MeetingTokens: 8500);
                foreach (int number in new[] { 4096, 8192, 8500 })
                    Check(usage.Description.Contains(number.ToString("N0")), "Locale-specific token count missing");
            }
        }
        finally { CultureInfo.CurrentCulture = old; }
        Check(TranscriptEntry.Format(86401) == "24:00:01" && TranscriptEntry.Format(360001) == "100:00:01",
            "Elapsed time wrapped");

        var hello = WireJson.Read<Hello>(JsonDocument.Parse("""
            {"protocol":1,"configuration":{"automatic_summary":null,"interval_minutes":null,
             "chat_context_tokens":null},"snapshot":{"state":"idle","captions":[]}}
            """).RootElement);
        var settings = hello.Configuration;
        Check(!settings.AutomaticSummary && settings.IntervalMinutes == 5 && settings.ChatContextTokens == 272000,
            "Legacy null settings did not load");
        Check(WireJson.Read<Configuration>(JsonDocument.Parse("{}").RootElement).AutomaticSummary,
            "Missing automatic flag should use the default");
        settings.AutomaticSummary = true;
        Check(WireJson.Read<Configuration>(JsonSerializer.SerializeToElement(settings, WireJson.Options)).AutomaticSummary,
            "Updated settings were lost");

        var active = new ModelDownload("downloading", "", 0, 1, "recognition", 3);
        var done = active with { State = "completed" };
        Check(done.Supersedes(active) && !active.Supersedes(done) &&
            !(done with { Generation = 2 }).Supersedes(active) && (active with { Generation = 4 }).Supersedes(done),
            "Download generation or terminal state regressed");

        var fake = new Fake();
        var notes = new NotesViewModel(fake);
        notes.SelectNote(fake.Stored);
        try { await notes.SaveAsync("note", "B"); throw new Exception("Expected timeout"); }
        catch (TimeoutException) { }
        Check(fake.Stored.Content == "B", "Missing committed write");
        await notes.SaveAsync("note", "A");
        Check(fake.Stored.Content == "A" && fake.Calls == 2, "Unconfirmed write survived a revert");

        var model = new DesktopViewModel(fake);
        var capture = new CaptionSessionControl(model);
        var started = capture.StartAsync("system", "auto", null, null);
        var closed = capture.StopAsync();
        fake.Emit("state", new { state = "preparing", mode = "meeting", active = true });
        fake.Launch.SetResult(JsonSerializer.SerializeToElement(new { session_id = "original" }));
        await Task.WhenAll(started, closed);
        await capture.StopAsync();
        Check(fake.Stops.SequenceEqual(["original"]), "Late start stopped a different meeting or was lost");

        var unit = new TranslationUnit("p:0", "same", 1, "en", true);
        var result = new TranslationResult(unit.Key, unit.Text, "译文", "zh", 1, true, "ready", "", 1, "en");
        fake.Emit("translation.units", new { units = new[] { unit }, removed = Array.Empty<string>() });
        fake.Emit("translation", result);
        Check(model.Translations.Count == 1, "Valid translation disappeared");
        fake.Emit("translation.units", new { units = new[] { unit }, removed = new[] { unit.Key } });
        Check(model.Translations.Count == 1, "Unchanged unit lost translation");
        fake.Emit("translation.units", new { units = new[] { unit with { SourceLanguage = "ja" } }, removed = new[] { unit.Key } });
        fake.Emit("translation", result);
        Check(model.Translations.Count == 0, "Reused key showed stale translation");
        for (int i = 0; i < 200; i++)
        {
            var next = unit with { Key = "p@" + i };
            fake.Emit("translation.units", new { units = new[] { next }, removed = new[] { unit.Key } });
            fake.Emit("translation", result with { Key = next.Key });
            unit = next;
        }
        Check(model.Translations.Count == 1, "Retired translations accumulated");
        fake.Emit("meeting.loaded", new MeetingData("B", new("B", "B", "", null, "ended", 0), [], []));
        try { await model.RenameAsync("new", "A"); throw new Exception("Changed a different meeting"); }
        catch (InvalidOperationException) { }
        Check(fake.Renames == 0, "Rename sent after switching");
        Console.WriteLine("PASS: client settings, independent operations and late responses");
    }

    sealed class FullLog : StringWriter
    {
        public override Task FlushAsync() => Task.FromException(new IOException());
    }

    sealed class Fake : IBackendClient
    {
        public NoteEntry Stored = new("id", "g", "note", "A", null, "", "");
        public int Calls, Renames;
        public List<string> Stops = [];
        public TaskCompletionSource<JsonElement> Launch = new(TaskCreationOptions.RunContinuationsAsynchronously);
        private int sequence;
        public event Action<BackendEvent>? EventReceived;
        public event Action<string>? Disconnected { add { } remove { } }
        public Task<Hello> ConnectAsync() => throw new NotSupportedException();
        public ValueTask DisposeAsync() => ValueTask.CompletedTask;
        public void Emit(string name, object value) => EventReceived?.Invoke(
            new(++sequence, "later", name, JsonSerializer.SerializeToElement(value, WireJson.Options)));

        public Task<JsonElement> CallAsync(string method, object? parameters = null)
        {
            var body = JsonSerializer.SerializeToElement(parameters, WireJson.Options);
            if (method == "session.start") return Launch.Task;
            if (method == "session.stop") Stops.Add(body.GetProperty("session_id").GetString()!);
            if (method == "meetings.rename") Renames++;
            if (method == "notes.update")
            {
                Stored = Stored with { Content = body.GetProperty("content").GetString()! };
                if (++Calls == 1) throw new TimeoutException();
                return Task.FromResult(JsonSerializer.SerializeToElement(Stored, WireJson.Options));
            }
            return Task.FromResult(JsonSerializer.SerializeToElement(new ChatConversation("B", []), WireJson.Options));
        }
    }
}
