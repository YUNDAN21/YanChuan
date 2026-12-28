using System.Diagnostics;
using System.Text.Json;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Services;
using LiveCaptions.Desktop.ViewModels;

static void Check(bool condition, string reason)
{ if (!condition) throw new Exception(reason); }

if (args.Contains("--backend-selection-only"))
{
    BackendSelectionChecks.Run();
    return;
}

var root = Path.GetFullPath(args[0]);
var backend = ApplicationPaths.BackendArgument(args);
var step2Only = args.Contains("--step2-only");
var brandingRoot = Path.Combine(Path.GetTempPath(), "yanchuan-paths-" + Guid.NewGuid().ToString("N"));
var bundle = Path.Combine(brandingRoot, "bundle");
var localData = Path.Combine(brandingRoot, "local");
Directory.CreateDirectory(bundle);
Check(ApplicationPaths.DataRoot(bundle, localData) == bundle, "Development data path changed");
File.WriteAllText(Path.Combine(bundle, "yanchuan.runtime.json"), "{}");
Check(ApplicationPaths.DataRoot(bundle, localData) == Path.Combine(localData, "YanChuan"), "New brand data path missing");
var legacyData = Path.Combine(localData, "LiveCaptions");
Directory.CreateDirectory(legacyData);
File.WriteAllText(Path.Combine(legacyData, "retained.txt"), "keep");
Check(ApplicationPaths.DataRoot(bundle, localData) == legacyData, "Existing data was not reused after rename");
Check(ApplicationPaths.DataRoot(bundle, localData, "explicit") == "explicit", "Explicit data root was overridden");
File.Delete(Path.Combine(bundle, "yanchuan.runtime.json"));
File.WriteAllText(Path.Combine(bundle, "livecaptions.runtime.json"), "{}");
Check(ApplicationPaths.FindMarker(bundle) is not null, "Legacy runtime marker not recognized");
var themeCache = ApplicationPaths.ThemeCachePath(bundle);
Check(ThemeCache.Read(themeCache) is null, "Missing theme cache was not ignored");
ThemeCache.Write(themeCache, "dark");
Check(ThemeCache.Read(themeCache) == "dark", "Theme cache was not kept");
ThemeCache.Write(themeCache, "light");
Check(ThemeCache.Read(themeCache) == "light", "Theme cache was not replaced");
ThemeCache.Write(themeCache, "blue");
Check(ThemeCache.Read(themeCache) == "light", "Invalid theme reached the cache");
File.WriteAllText(themeCache, "garbage");
Check(ThemeCache.Read(themeCache) is null, "Corrupt theme cache was trusted");
var backendLog = Path.Combine(bundle, "stderr.log");
File.WriteAllBytes(backendLog, new byte[BackendClient.LogLimitBytes + 1]);
BackendClient.RotateLog(backendLog);
Check(!File.Exists(backendLog) && new FileInfo(backendLog + ".1").Length == BackendClient.LogLimitBytes + 1,
    "Oversized backend log was not rotated");
File.WriteAllText(backendLog, "small");
BackendClient.RotateLog(backendLog);
Check(File.ReadAllText(backendLog) == "small", "A small backend log was rotated");
Check(Path.GetFullPath(brandingRoot).StartsWith(Path.GetFullPath(Path.GetTempPath()), StringComparison.OrdinalIgnoreCase),
    "Temporary branding fixture escaped its workspace");
Directory.Delete(brandingRoot, recursive: true);
MarkdownChecks.Run(Path.Combine(Path.GetTempPath(), "livecaptions-markdown-checks"));
await SourceSwitchChecks.RunAsync();
MeetingListChecks.Run();
await OpenMeetingChecks.RunAsync();
await StartupChecks.RunAsync();
await WindowLifetimeChecks.RunAsync();
await ClientRegressionChecks.RunAsync();
await CaptionHistoryChecks.RunAsync();
await RecordingRetentionChecks.RunAsync();
var contextUsage = new ChatContextUsage("m", 4000, 4096, 8096, 8192, false);
Check(contextUsage.Percent > 98 && contextUsage.Percent < 99, "Context ring ratio omitted output reserve");
Check(contextUsage.Description.Contains(8192.ToString("N0")) && contextUsage.Description.Contains(4096.ToString("N0")), "Context tooltip missing limit/reserve");
Check((contextUsage with { TotalTokens = 10000, OverBudget = true }).Percent == 100, "Over-budget ring must be clamped");
var fake = new MeetingBackend();
var viewModel = new DesktopViewModel(fake);
var notifications = new List<System.ComponentModel.PropertyChangedEventArgs>();
viewModel.PropertyChanged += (_, change) => notifications.Add(change);
await viewModel.ConnectAsync();
Check(notifications.Count >= 2 && notifications.All(change => change.PropertyName is null
    && ReferenceEquals(change, notifications[0])), "Full-property notifications changed semantics or recreated COM arguments");
var sampleMeeting = new MeetingData("meeting-a", new("a", "原名", "2026-10-27", null, "ended", 0), [], []);
fake.CurrentMeeting = "a";
fake.Emit("meeting.loaded", sampleMeeting);
fake.Emit("chat.updated", new ChatConversation("a", [new(1, "req", "assistant", "", "pending", "", "model", "", 0)]));
Check(viewModel.ChatBusy, "Chat pending state missing");
fake.Emit("chat.updated", new ChatConversation("a", [], Activity: "正在搜索会议原文…", ActivityRequestId: "req"));
Check(viewModel.ChatActivity == "正在搜索会议原文…", "Agent activity did not reach the view model");
fake.Emit("chat.updated", new ChatConversation("a", [], Activity: "错误请求", ActivityRequestId: "old"));
Check(viewModel.ChatActivity == "正在搜索会议原文…", "An unrelated request changed the activity");
fake.Emit("chat.updated", new ChatConversation("other", [new(1, "req", "assistant", "wrong meeting", "completed", "", "model", "", 0)]));
Check(viewModel.ChatBusy && viewModel.ChatMessages[0].Text == "", "Cross-meeting answer leaked");
fake.Emit("chat.preview", new ChatPreview("a", "req", "正确", 1));
Check(viewModel.ChatBusy && viewModel.ChatPreviewText == "正确" && viewModel.ChatMessages[0].Text == "",
    "Preview did not arrive independently of the final answer");
fake.Emit("chat.preview", new ChatPreview("a", "req", "正确回", 2));
fake.Emit("chat.updated", new ChatConversation("a", [], Preview: new("a", "req", "过期", 1)));
fake.Emit("chat.preview", new ChatPreview("other", "req", "其他会议", 3));
fake.Emit("chat.preview", new ChatPreview("a", "other", "其他请求", 4));
Check(viewModel.ChatPreviewText == "正确回", "A stale or unrelated preview changed the current answer");
fake.Emit("chat.updated", new ChatConversation("a", [new(1, "req", "assistant", "正确回答", "completed", "", "model", "", 0)]));
fake.Emit("chat.preview", new ChatPreview("a", "req", "迟到增量", 5));
Check(viewModel.ChatActivity == "" && viewModel.ChatPreviewText == "",
    "Completed answer retained activity or preview state");
fake.Emit("chat.updated", new ChatConversation("a", [], Activity: "迟到进度", ActivityRequestId: "req"));
Check(viewModel.ChatActivity == "", "Late activity replaced the completed answer state");
fake.Emit("chat.updated", new ChatConversation("a", [new(1, "req", "assistant", "", "pending", "", "model", "", 0)]));
Check(!viewModel.ChatBusy && viewModel.ChatMessages.Count == 1 && viewModel.ChatMessages[0].Text == "正确回答", "Stale history replaced final answer");
fake.Emit("chat.updated", new ChatConversation("a", [], new(Status: "compressing", Revision: 1)));
Check(viewModel.ChatBusy, "Compression must disable sending and allow cancellation");
fake.Emit("chat.updated", new ChatConversation("other", [], new(Summary: "wrong", Revision: 99)));
Check(viewModel.ChatContext.Summary == "", "Cross-meeting chat memory leaked");
fake.Emit("chat.updated", new ChatConversation("a", [], new(Summary: "摘要", Status: "completed", Revision: 2)));
Check(!viewModel.ChatBusy && viewModel.ChatMessages[0].Text == "正确回答",
    "Compression changed displayed original history or retained busy state");
fake.Emit("chat.updated", new ChatConversation("a", [], new(Status: "compressing", Revision: 1)));
Check(!viewModel.ChatBusy && viewModel.ChatContext.Summary == "摘要",
    "Stale context response replaced completed compression");
var splitUsage = new ChatContextUsage("a", 9000, 4096, 13096, 8192, true,
    MeetingTokens: 8500, HistoryTokens: 300, QuestionTokens: 10, SourceTokens: 900000, ToolTokens: 2048, RetrievalMode: true);
Check(splitUsage.Description.Contains(8500.ToString("N0")) && splitUsage.Description.Contains("按需读取"),
    "Context tooltip omitted meeting budget diagnosis");
fake.Emit("meeting.renamed", sampleMeeting.Metadata with { Title = "新名" });
Check(viewModel.MeetingTitle == "新名", "Rename event was not projected");
fake.Emit("summary.export", "导出失败");
Check(viewModel.ExportError == "导出失败", "Export warning was not projected");
fake.Emit("summary.export", "");
Check(viewModel.ExportError == "", "Successful retry did not clear export warning");
fake.Emit("translation.units", new { units = new[] { new TranslationUnit("old", "旧字幕", 0, "zh", false) }, removed = Array.Empty<string>() });
Check(viewModel.TranslationUnits.Count == 1, "Fixture translation unit missing");
fake.Emit("captions.reset", (object?)null);
Check(viewModel.TranslationUnits.Count == 0 && viewModel.Captions.Count == 0
    && viewModel.Translations.Count == 0 && viewModel.Pending is null, "Session reset retained stale captions");
viewModel.Meetings.Add(new("meeting-a", "新名", "2026-10-27", "ended"));
viewModel.Meetings.Add(new("meeting-b", "另一个会议", "2026-10-27", "ended"));
fake.Emit("meeting.deleted", new DeletedMeeting("b", "meeting-b", "另一个会议", false));
Check(viewModel.MeetingId == "a" && viewModel.Meetings.Count == 1, "Deleting history changed current meeting");
fake.Emit("meeting.deleted", new DeletedMeeting("a", "meeting-a", "新名", true));
Check(viewModel.MeetingId == "" && viewModel.Directory == "" && viewModel.ChatMessages.Count == 0
    && viewModel.Meetings.Count == 0 && viewModel.Entries.Count == 0 && viewModel.Summaries.Count == 0,
    "Deleting current meeting retained stale content");
fake.Emit("chat.updated", new ChatConversation("a", [new(2, "late", "assistant", "late", "completed", "", "", "", 0)]));
Check(viewModel.ChatMessages.Count == 0, "Deleted meeting received a late answer");
fake.Disconnect();
await viewModel.ConnectAsync();
Check(viewModel.MeetingId == "" && viewModel.ChatMessages.Count == 0 && !viewModel.Active, "Reconnect retained obsolete meeting state");
var chrome = new CaptionChromeState();
Check(!chrome.Visible, "Compact captions must hide chrome outside the pointer");
chrome.PointerInside = true; Check(chrome.Visible, "Hover did not reveal chrome");
chrome.Expanded = true; chrome.PointerInside = false; Check(chrome.Visible, "History must keep chrome visible");
chrome.Expanded = false; chrome.OpenInteractions = 1; Check(chrome.Visible, "Open dialogs must keep chrome visible");
chrome.OpenInteractions = 0; Check(!chrome.Visible, "Closing history/dialog must restore auto transparency");
var subtitleSettings = new CaptionSettings { TargetLanguage = "zh", DisplayMode = "bilingual" };
var units = new List<TranslationUnit> { new("a", "first", 0, "en", false), new("b", "second", 1, "en", false) };
var translationResults = new Dictionary<string, TranslationResult> {
    ["b"] = new("b", "second", "第二句", "zh", 1, false, "ready", "", 0) };
var pair = SubtitleProjection.Compact(subtitleSettings, units, translationResults);
Check(pair.Top == "second" && pair.Bottom == "第二句", "Bilingual pairing failed");
translationResults["a"] = new("a", "first", "第一句", "zh", 0, false, "ready", "", 0);
Check(SubtitleProjection.Compact(subtitleSettings, units, translationResults) == pair, "Late translation regressed captions");
units.Add(new("c", "new untranslated source", 2, "en", false));
var pendingPair = SubtitleProjection.Compact(subtitleSettings, units, translationResults);
Check(pendingPair.Top == "new untranslated source" && pendingPair.Bottom == "翻译中…",
    "Pending translation froze the previous source");
units.RemoveAt(2);
subtitleSettings.DisplayMode = "translated";
pair = SubtitleProjection.Compact(subtitleSettings, units, translationResults);
Check(pair.Top == "第一句" && pair.Bottom == "第二句", "Translation-only view exposed source text");
subtitleSettings.TargetLanguage = "ja";
pair = SubtitleProjection.Compact(subtitleSettings, units, translationResults);
Check(pair.Top == "" && pair.Bottom == "翻译中…", "Target language switch showed stale translation");
translationResults["b"] = new("b", "obsolete source", "stale", "ja", 1, false, "ready", "", 1);
Check(SubtitleProjection.Compact(subtitleSettings, units, translationResults).Bottom == "翻译中…", "Revision mismatch showed stale translation");
var temporary = Path.Combine(Path.GetTempPath(), "livecaptions-client-" + Guid.NewGuid().ToString("N"));
Directory.CreateDirectory(temporary);
await using (var client = new BackendClient(root, temporary, backend: backend))
{
    var events = new List<BackendEvent>();
    client.EventReceived += message => { lock (events) events.Add(message); };
    var hello = await client.ConnectAsync();
    if (!step2Only)
    {
        var emptyUsage = WireJson.Read<ChatContextUsage>(await client.CallAsync("chat.usage", new { question = "draft 中文" }));
        Check(emptyUsage.MeetingId is null && emptyUsage.ContextTokens == 272000 && emptyUsage.TotalTokens > 4096,
            "Context estimate JSONL contract failed");
    }
    Check(hello.Protocol == 1 && !hello.Snapshot.Active, "Handshake failed");
    Check(!hello.Configuration.CloseToTray, "Tray behavior must default to closing");
    await client.CallAsync("window.configure", new { close_to_tray = true });
    var windowConfiguration = WireJson.Read<Configuration>(await client.CallAsync("configuration.get"));
    Check(windowConfiguration.CloseToTray, "Tray preference did not roundtrip");
    await client.CallAsync("appearance.set", new { mode = "dark" });
    Check(WireJson.Read<Configuration>(await client.CallAsync("configuration.get")).CloseToTray,
        "Theme switch cleared tray preference");
    Check((await client.CallAsync("captions.watch", new { enabled = true })).GetBoolean(),
        "Caption watch subscription failed");
    Check(!(await client.CallAsync("captions.watch", new { enabled = false })).GetBoolean(),
        "Caption watch unsubscribe failed");
    var cpuInventory = WireJson.Read<ModelInventory>(await client.CallAsync("models.configure",
        new { selected_model = "qwen-0.6b", device = "cpu" }));
    Check(cpuInventory.Settings.Device == "cpu", "CPU selection did not roundtrip");
    var gpuInventory = WireJson.Read<ModelInventory>(await client.CallAsync("models.configure",
        new { selected_model = "qwen-0.6b", device = "vulkan" }));
    Check(gpuInventory.Settings.Device == "vulkan", "GPU selection did not roundtrip");
    await client.CallAsync("models.configure", new { selected_model = "qwen-0.6b", device = "cpu" });
    if (!step2Only)
    {
        var notebook = new NotesViewModel(client);
        await notebook.LoadAsync(null);
        Check(notebook.Groups.Count == 0, "Fresh notebook should be empty");
        await notebook.CreateNoteAsync();
        Check(notebook.Group is not null && notebook.Note is not null, "Manual note/group creation failed");
        await notebook.SaveAsync("中文笔记", "# 内容\n\n$x^2$\n\n$$\ny=1\n$$");
        await notebook.RenameGroupAsync("自定义分组");
        var reopenedNotebook = new NotesViewModel(client);
        await reopenedNotebook.LoadAsync(null);
        Check(reopenedNotebook.Group?.Title == "自定义分组"
            && reopenedNotebook.Note?.Title == "中文笔记"
            && reopenedNotebook.Note.Content.Contains("$x^2$"), "Notebook persistence/Unicode failed");
        var sidebarGroups = await NotesViewModel.SidebarAsync(client);
        Check(sidebarGroups.Count == 1 && sidebarGroups[0].Group.Title == "自定义分组"
            && sidebarGroups[0].Notes.Single().Title == "中文笔记", "Sidebar group/note hierarchy missing");
        var firstNoteId = reopenedNotebook.Note!.Id;
        var firstGroupId = reopenedNotebook.Group!.Id;
        await reopenedNotebook.CreateGroupAsync();
        await reopenedNotebook.CreateNoteAsync();
        var directNotebook = new NotesViewModel(client);
        await directNotebook.LoadAsync(null, firstGroupId, firstNoteId);
        Check(directNotebook.Group?.Id == firstGroupId && directNotebook.Note?.Id == firstNoteId,
            "Sidebar navigation opened the wrong group or note");
        await reopenedNotebook.DeleteGroupAsync();
        await reopenedNotebook.LoadAsync(null, firstGroupId, firstNoteId);
        await reopenedNotebook.DeleteNoteAsync();
        Check(reopenedNotebook.Notes.Count == 0, "Note delete failed");
        await reopenedNotebook.DeleteGroupAsync();
        Check(reopenedNotebook.Groups.Count == 0, "Group delete failed");
    }
    await client.CallAsync("chat.configure", new { model = "independent-model", reasoning_effort = "high" });
    await client.CallAsync("chat.configure", new { context_tokens = 16384 });
    var chatOptions = WireJson.Read<Configuration>(await client.CallAsync("configuration.get"));
    Check(chatOptions.ChatModel == "independent-model" && chatOptions.ChatReasoningEffort == "high"
        && chatOptions.ChatContextTokens == 16384, "Partial chat options lost model/effort");
    var presetProfiles = ApiProfilePreset.Providers.Select(preset => preset.CreateDraft()).ToList();
    var deepSeek = presetProfiles.Single(profile => profile.Name == "DeepSeek");
    var siliconFlow = presetProfiles.Single(profile => profile.Name == "硅基流动");
    Check(deepSeek.Protocol == "chat_completions" && siliconFlow.Protocol == "chat_completions",
        "DeepSeek and SiliconFlow must start with the Chat Completions protocol");
    Check(presetProfiles.All(profile => profile.Connection == "http" && profile.ApiKey == "" && profile.Model == ""),
        "API preset drafts must start with independent HTTP credentials and model selection");
    deepSeek.ApiKey = "local-test-credential";
    deepSeek.Model = "fixture-chat-model";
    var anotherDraft = ApiProfilePreset.Providers.Single(preset => preset.Name == deepSeek.Name).CreateDraft();
    Check(anotherDraft.Id != deepSeek.Id && anotherDraft.ApiKey == "" && anotherDraft.Model == "",
        "Creating a second API draft inherited the first draft's settings");
    var customProtocols = new Dictionary<string, string>
    {
        ["Chat Completions"] = "chat_completions", ["Responses"] = "responses", ["Anthropic Messages"] = "anthropic",
    };
    var customProfiles = ApiProfilePreset.Protocols.Select(preset => preset.CreateDraft()).ToList();
    Check(customProfiles.Count == customProtocols.Count && customProfiles.All(profile =>
        profile.Connection == "http" && profile.BaseUrl == "" && profile.Name == ApiProfilePreset.TypeLabel(profile)
        && customProtocols[profile.Name] == profile.Protocol), "Custom connection choices use the wrong protocol or address");
    foreach (var profile in customProfiles) profile.BaseUrl = "http://127.0.0.1:1234/v1";

    var profiles = new List<ApiProfile>(chatOptions.ApiProfiles);
    foreach (var agent in ApiProfilePreset.Agents)
    {
        var profile = agent.CreateDraft();
        profile.Id = profile.Connection;
        profiles.Add(profile);
    }
    profiles.AddRange(presetProfiles);
    profiles.AddRange(customProfiles);
    await client.CallAsync("profiles.save", new { profiles, selected_id = deepSeek.Id });
    var savedProfileOptions = WireJson.Read<Configuration>(await client.CallAsync("configuration.get"));
    Check(savedProfileOptions.SelectedApiProfile == deepSeek.Id && presetProfiles.Concat(customProfiles).All(preset =>
        savedProfileOptions.ApiProfiles.Any(profile => profile.Id == preset.Id && profile.Name == preset.Name
            && profile.BaseUrl == preset.BaseUrl && profile.Protocol == preset.Protocol)),
        "API preset fields did not roundtrip through the real backend");
    await client.CallAsync("profiles.save", new { profiles, selected_id = "codex" });
    await client.CallAsync("chat.configure", new { api_profile_id = "agy", model = "independent-model" });
    var agentOptions = WireJson.Read<Configuration>(await client.CallAsync("configuration.get"));
    Check(agentOptions.SelectedApiProfile == "codex" && agentOptions.ChatApiProfile == "agy"
        && agentOptions.ApiProfiles.Count(profile => profile.UsesLocalAgent) == 2,
        "Local agent profile selection did not roundtrip");
    await client.CallAsync("captions.configure", new CaptionSettings { Enabled = false,
        DisplayMode = "translated", TargetLanguage = "ja" });
    var captionConfiguration = WireJson.Read<Configuration>(await client.CallAsync("configuration.get"));
    Check(captionConfiguration.Captions.DisplayMode == "translated" && captionConfiguration.Captions.TargetLanguage == "ja", "Caption settings roundtrip failed");
    var probes = Enumerable.Range(0, 12).Select(i => $"probe-{i}").ToArray();
    var calls = await Task.WhenAll(probes.Select(text => client.CallAsync("subtitle.split",
        new { text, width = 1000, glyph_widths = text.Distinct().ToDictionary(c => c.ToString(), _ => 10d) })));
    Check(calls.Select(result => string.Concat(WireJson.Read<List<string>>(result))).SequenceEqual(probes),
        "Response correlation failed");
    await client.CallAsync("appearance.set", new { mode = "dark" });
    var configuration = WireJson.Read<Configuration>(await client.CallAsync("configuration.get"));
    Check(configuration.Appearance == "dark", "UTF8 configuration failed");
    var templates = configuration.PromptTemplates.Select(t => t.Copy()).ToList();
    templates.Add(new PromptTemplate { Id = "custom", Name = "中文模板", Prompt = "日本語と English 的测试" });
    await client.CallAsync("templates.save", new { templates, selected_id = "custom" });
    configuration = WireJson.Read<Configuration>(await client.CallAsync("configuration.get"));
    Check(configuration.PromptTemplates[^1].Name == "中文模板", "Chinese template roundtrip failed");
    var draft = configuration.PromptTemplates[^1].Copy(); draft.Name = "discarded";
    Check(configuration.PromptTemplates[^1].Name == "中文模板", "Draft isolation failed");
    try { await client.CallAsync("session.start", new { mode = "invalid" }); throw new Exception("Expected validation error"); }
    catch (InvalidOperationException) { }
    var split = WireJson.Read<List<string>>(await client.CallAsync("subtitle.split", new {
        text = "今天确认字幕，明天讨论翻译。", width = 100,
        glyph_widths = "今天确认字幕，明讨论翻译。".Distinct().ToDictionary(c => c.ToString(), _ => 20d) }));
    Check(split.Count > 1 && string.Concat(split) == "今天确认字幕，明天讨论翻译。", "Subtitle preservation failed");
    Check(events.Any(e => e.Name == "appearance") && events.Any(e => e.Name == "configuration"), "Events missing");
}
// A fresh child uses the saved configuration and remains idle.
await using (var client = new BackendClient(root, temporary, backend: backend))
{
    var hello = await client.ConnectAsync();
    Check(hello.Configuration.Appearance == "dark" && !hello.Snapshot.Active, "Restart persistence failed");
    Check(WireJson.Read<ModelInventory>(await client.CallAsync("models.list")).Settings.Device == "cpu",
        "Inference device did not survive backend restart");
    Check(hello.Configuration.ChatModel == "independent-model"
        && hello.Configuration.ChatReasoningEffort == "high"
        && hello.Configuration.SelectedApiProfile == "codex" && hello.Configuration.ChatApiProfile == "agy",
        "Chat options did not survive restart");
    var disconnected = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
    client.Disconnected += _ => disconnected.TrySetResult();
    await client.CallAsync("shutdown");
    await disconnected.Task.WaitAsync(TimeSpan.FromSeconds(10));
    try { await client.CallAsync("snapshot"); throw new Exception("Expected disconnected error"); }
    catch (IOException) { }
    var reconnect = await client.ConnectAsync();
    Check(!reconnect.Snapshot.Active, "Reconnect must not auto-record");
}
// A silent backend fails the request instead of waiting forever, and disposal still ends it.
var timedOut = new BackendClient(root, temporary, callTimeout: TimeSpan.FromMilliseconds(1), backend: backend);
try
{
    try { await timedOut.ConnectAsync(); throw new Exception("Expected a request timeout"); }
    catch (TimeoutException error) { Check(error.Message.Contains("没有响应"), "Timeout message missing"); }
}
finally { await timedOut.DisposeAsync().AsTask().WaitAsync(TimeSpan.FromSeconds(90)); }
Console.WriteLine("PASS: real backend process, correlation, UTF8, draft isolation, events, semantic layout, restart and reconnect");

sealed class MeetingBackend : IBackendClient
{
    public event Action<BackendEvent>? EventReceived;
    public event Action<string>? Disconnected;
    public string CurrentMeeting = "";
    private long sequence;
    public Task<Hello> ConnectAsync() => Task.FromResult(new Hello(1, new Configuration(),
        new Snapshot(sequence, null, "idle", "idle", false, false, "", null, [], null)));
    public Task<JsonElement> CallAsync(string method, object? parameters = null) => Task.FromResult(
        method == "chat.list" ? JsonSerializer.SerializeToElement(new ChatConversation(CurrentMeeting, []), WireJson.Options)
        : JsonSerializer.SerializeToElement(Array.Empty<object>()));
    public void Emit(string name, object? value) => EventReceived?.Invoke(new BackendEvent(++sequence,
        null, name, JsonSerializer.SerializeToElement(value, WireJson.Options)));
    public void Disconnect() => Disconnected?.Invoke("test disconnect");
    public ValueTask DisposeAsync() => ValueTask.CompletedTask;
}
