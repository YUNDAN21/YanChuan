using System.Collections.ObjectModel;
using System.ComponentModel;
using System.Runtime.CompilerServices;
using System.Text.Json;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Services;

namespace LiveCaptions.Desktop.ViewModels;

public sealed class DesktopViewModel : INotifyPropertyChanged
{
    private static readonly PropertyChangedEventArgs AllPropertiesChanged = new(null);
    private static int firstCaptionRecorded;
    public IBackendClient Backend { get; }
    public Action<Action> Post { get; set; } = action => action();
    public event PropertyChangedEventHandler? PropertyChanged;
    public event Action<string>? Changed;
    public ObservableCollection<TranscriptEntry> Entries { get; } = [];
    public ObservableCollection<SummaryEntry> Summaries { get; } = [];
    public ObservableCollection<CaptionEntry> Captions { get; } = [];
    public ObservableCollection<MeetingItem> Meetings { get; } = [];
    public ObservableCollection<ChatMessage> ChatMessages { get; } = [];
    public string MeetingId { get; private set; } = "";
    public string ChatActivity { get; private set; } = "";
    private ChatPreview? chatPreview;
    public string ChatPreviewText => chatPreview?.Text ?? "";
    public ChatContextState ChatContext { get; private set; } = new();
    public bool ChatBusy => ChatContext.Compressing || ChatMessages.Any(m => m.Status == "pending");
    public List<DeviceInfo> Devices { get; private set; } = [];
    public Configuration Configuration { get; private set; } = new();
    public List<TranslationUnit> TranslationUnits { get; } = [];
    public Dictionary<string, TranslationResult> Translations { get; } = [];
    public string TranslationStatus { get; private set; } = "";
    public CaptionEntry? Pending { get; private set; }
    public string Directory { get; private set; } = "";
    public string? RecordingPath { get; private set; }
    public string MeetingTitle { get; private set; } = "";
    public string MeetingStartedAt { get; private set; } = "";
    public string? MeetingEndedAt { get; private set; }
    public string State { get; private set; } = "idle";
    public string Mode { get; private set; } = "idle";
    public bool Active { get; private set; }
    public string? SessionId { get; private set; }
    public AudioSourceState AudioSource { get; private set; } = new("both");
    private bool sendingSource;
    public bool SourceSwitching => sendingSource || AudioSource.Switching;
    public bool SummaryBusy { get; private set; }
    public bool Connected { get; private set; }
    public string Status { get; private set; } = "正在连接本地后端…";
    public string SummaryStatus { get; private set; } = "只总结新增内容，原始转写自动保存";
    public string Error { get; private set; } = "";
    public string ExportError { get; private set; } = "";
    private bool captionsWatched;
    public string LiveText => Pending?.Text ?? (Active ? "正在聆听…" : "等待开始");
    private long sequence;
    private Task<Hello>? preparedConnection;

    public DesktopViewModel(IBackendClient backend)
    {
        Backend = backend;
        backend.EventReceived += value => Post(() => Apply(value));
        backend.Disconnected += message => Post(() =>
        {
            Connected = false; Active = false; SummaryBusy = false; chatPreview = null;
            Status = "后端已断开"; Error = message; Notify("connection");
        });
    }

    internal void PrepareConnection(Action<Action> post)
    {
        Post = post;
        preparedConnection ??= Task.Run(Backend.ConnectAsync);
    }

    public async Task ConnectAsync()
    {
        var prepared = preparedConnection;
        preparedConnection = null;
        var hello = await (prepared ?? Backend.ConnectAsync());
        Configuration = hello.Configuration;
        Load(hello.Snapshot);
        Connected = true; Error = ""; Notify("configuration");
        await RefreshMeetingsAsync();
        StartupMetrics.Record("meetings_ready");
        await RefreshDevicesAsync();
        if (captionsWatched) await WatchCaptionsAsync(true);
    }

    public async Task WatchCaptionsAsync(bool enabled)
    {
        captionsWatched = enabled;
        if (Connected) await Backend.CallAsync("captions.watch", new { enabled });
    }

    public async Task RetryExportAsync() => await Backend.CallAsync("meetings.export", new { meeting_id = MeetingId });

    public async Task<bool> ConfigureRecordingRetentionAsync(string mode, int count,
        Func<RecordingRetentionPreview, Task<bool>> confirm)
    {
        var preview = WireJson.Read<RecordingRetentionPreview>(await Backend.CallAsync(
            "recordings.preview", new { mode, count }));
        if (preview.DeletionCount > 0 && !await confirm(preview)) return false;
        await Backend.CallAsync("recordings.configure", new { mode, count, confirmation = preview.Token });
        return true;
    }

    public async Task RefreshDevicesAsync()
    {
        Devices = WireJson.Read<List<DeviceInfo>>(await Backend.CallAsync("devices.list"));
        Notify("devices");
    }

    public async Task RefreshMeetingsAsync()
    {
        var meetings = WireJson.Read<List<MeetingItem>>(await Backend.CallAsync("meetings.list"));
        Meetings.Clear(); foreach (var item in meetings) Meetings.Add(item);
    }

    public async Task<string> StartAsync(string mode, string title, string source, string language,
                                 string? microphoneId, string? systemId, string? file = null)
    {
        Error = "";
        var started = await Backend.CallAsync("session.start", new { mode, title, file,
            selection = new { source, language, microphone_id = microphoneId, system_id = systemId } });
        return started.GetProperty("session_id").GetString() ?? throw new InvalidDataException("启动响应缺少会话标识。");
    }

    public async Task OpenAsync(MeetingItem item)
    {
        var meeting = WireJson.Read<MeetingData>(await Backend.CallAsync("meetings.open", new { item.Directory }));
        // The backend sends meeting.loaded before this response, so the meeting is normally on
        // screen already; loading it again would rebuild every list and refetch the chat.
        if (meeting.Metadata.Id != MeetingId || meeting.Directory != Directory) LoadMeeting(meeting);
    }

    public async Task SetSourceAsync(string source)
    {
        if (SourceSwitching || source == AudioSource.Source) return;
        sendingSource = true;
        Error = "";
        Notify("source.request");
        try
        {
            // Events carry the confirmed source. A delayed response cannot undo a newer event.
            await Backend.CallAsync("session.source", new { source, session_id = SessionId });
        }
        finally
        {
            sendingSource = false;
            Notify("source.request");
        }
    }

    public async Task SummarizeAsync()
    {
        var requested = await Backend.CallAsync("summary.request", new { meeting_id = MeetingId });
        if (requested.ValueKind == JsonValueKind.False)
        { SummaryStatus = "暂无未总结的新内容"; Notify("summary"); }
    }

    public Task RenameAsync(string title) => RenameAsync(title, MeetingId);

    public async Task RenameAsync(string title, string owner)
    {
        if (owner.Length == 0 || owner != MeetingId) throw new InvalidOperationException("会议已切换，请重新操作。");
        await Backend.CallAsync("meetings.rename", new { title, meeting_id = owner });
        await RefreshMeetingsAsync();
    }

    public async Task DeleteAsync(MeetingItem item)
    {
        var deleted = WireJson.Read<DeletedMeeting>(
            await Backend.CallAsync("meetings.delete", new { item.Directory }));
        ApplyDeletion(deleted);
        Notify("meeting.deleted");
    }

    private void ApplyDeletion(DeletedMeeting deleted)
    {
        foreach (var item in Meetings.Where(item =>
            string.Equals(item.Directory, deleted.Directory, StringComparison.OrdinalIgnoreCase)).ToList())
            Meetings.Remove(item);
        if (MeetingId != deleted.Id) return;
        ClearMeeting();
    }

    private void ClearMeeting()
    {
        Directory = MeetingTitle = MeetingId = MeetingStartedAt = "";
        MeetingEndedAt = null;
        RecordingPath = null;
        Entries.Clear(); Summaries.Clear(); ChatMessages.Clear();
        chatPreview = null;
        ChatContext = new(); ChatActivity = "";
        SummaryBusy = false; SummaryStatus = ""; Error = "";
        ExportError = "";
    }

    public async Task RefreshChatAsync()
    {
        var conversation = WireJson.Read<ChatConversation>(await Backend.CallAsync("chat.list",
            MeetingId.Length > 0 ? new { meeting_id = MeetingId } : null));
        LoadChat(conversation);
    }

    public async Task SendChatAsync(string question) =>
        await Backend.CallAsync("chat.send", new { question, meeting_id = MeetingId });

    public async Task RetryChatAsync(string requestId)
    {
        var question = ChatMessages.FirstOrDefault(m => m.RequestId == requestId && m.Role == "user");
        if (question is not null) await SendChatAsync(question.Text);
    }

    private bool AwaitingAnswer(string requestId) => ChatMessages.Any(m =>
        m.RequestId == requestId && m.Role == "assistant" && m.Status == "pending");

    private bool ApplyChatPreview(ChatPreview preview)
    {
        if (preview.MeetingId != MeetingId || !AwaitingAnswer(preview.RequestId)) return false;
        if (chatPreview?.RequestId == preview.RequestId && chatPreview.Revision >= preview.Revision) return false;
        chatPreview = preview;
        return true;
    }

    private void LoadChat(ChatConversation conversation)
    {
        if (conversation.MeetingId != MeetingId) return;
        if (conversation.Context is { } context && context.Revision >= ChatContext.Revision)
            ChatContext = context;
        foreach (var message in conversation.Messages)
        {
            var old = ChatMessages.FirstOrDefault(m => m.Id == message.Id);
            if (old is null) ChatMessages.Add(message);
            else if (old.Status != "pending" && message.Status == "pending") continue;
            else if (old != message) ChatMessages[ChatMessages.IndexOf(old)] = message;
        }
        if (chatPreview is not null && !AwaitingAnswer(chatPreview.RequestId)) chatPreview = null;
        if (conversation.Preview is not null) ApplyChatPreview(conversation.Preview);
        if (conversation.ActivityRequestId.Length > 0 && AwaitingAnswer(conversation.ActivityRequestId))
            ChatActivity = conversation.Activity;
        else if (!ChatMessages.Any(m => m.Status == "pending")) ChatActivity = "";
        Notify("chat");
    }

    public void ShowError(Exception error)
    {
        Error = error.Message; Notify("error");
    }

    private static void RecordFirstCaption(string? text)
    {
        if (!string.IsNullOrWhiteSpace(text) && Interlocked.Exchange(ref firstCaptionRecorded, 1) == 0)
            StartupMetrics.Record("first_caption");
    }

    private void Apply(BackendEvent value)
    {
        if (value.Seq <= sequence) return;
        sequence = value.Seq;
        switch (value.Name)
        {
            case "state":
                SessionId = value.SessionId;
                var previous = State;
                State = value.Payload.GetProperty("state").GetString()!;
                Mode = value.Payload.GetProperty("mode").GetString()!;
                Active = value.Payload.GetProperty("active").GetBoolean();
                Status = StateLabel(State);
                // A new meeting is listed as soon as it records, so the sidebar shows what is being captured.
                if (State == "recording" && previous != "recording" && Mode != "captions")
                    _ = RefreshAfterFinishAsync();
                break;
            case "session.source":
                if (value.SessionId != SessionId) break;
                AudioSource = WireJson.Read<AudioSourceState>(value.Payload);
                if (!string.IsNullOrEmpty(AudioSource.Error)) Error = AudioSource.Error;
                break;
            case "meeting.loaded": LoadMeeting(WireJson.Read<MeetingData>(value.Payload)); break;
            case "meeting.cleared":
                if (value.Payload.GetString() == MeetingId) ClearMeeting();
                break;
            case "meeting.recording":
                var recording = WireJson.Read<MeetingRecordingInfo>(value.Payload);
                if (recording.MeetingId == MeetingId) RecordingPath = recording.RecordingPath;
                break;
            case "meeting.renamed":
                var metadata = WireJson.Read<MeetingMetadata>(value.Payload);
                if (metadata.Id == MeetingId) MeetingTitle = metadata.Title;
                break;
            case "meeting.deleted": ApplyDeletion(WireJson.Read<DeletedMeeting>(value.Payload)); break;
            case "chat.updated": LoadChat(WireJson.Read<ChatConversation>(value.Payload)); break;
            case "chat.activity":
                // Progress text only; the message list is unchanged and not resent.
                var activity = WireJson.Read<ChatActivityUpdate>(value.Payload);
                if (activity.MeetingId == MeetingId && AwaitingAnswer(activity.RequestId))
                    ChatActivity = activity.Activity;
                break;
            case "chat.preview":
                if (ApplyChatPreview(WireJson.Read<ChatPreview>(value.Payload)))
                    Changed?.Invoke("chat.preview");
                return;
            case "transcript":
                var entry = WireJson.Read<TranscriptEntry>(value.Payload);
                RecordFirstCaption(entry.Text);
                Entries.Add(entry);
                break;
            case "captions":
                foreach (var item in WireJson.Read<List<CaptionEntry>>(value.Payload.GetProperty("confirmed")))
                {
                    RecordFirstCaption(item.Text);
                    Captions.Add(item);
                }
                var pending = value.Payload.GetProperty("pending");
                Pending = pending.ValueKind == JsonValueKind.Null ? null : WireJson.Read<CaptionEntry>(pending);
                RecordFirstCaption(Pending?.Text);
                break;
            case "captions.cleared":
                if (value.SessionId != SessionId) break;
                goto case "captions.reset";
            case "captions.reset":
                Captions.Clear(); Pending = null;
                TranslationUnits.Clear(); Translations.Clear(); TranslationStatus = "";
                break;
            case "translation.units":
                var removed = WireJson.Read<List<string>>(value.Payload.GetProperty("removed")).ToHashSet();
                var incoming = WireJson.Read<List<TranslationUnit>>(value.Payload.GetProperty("units"));
                var updates = incoming.ToDictionary(unit => unit.Key);
                TranslationUnits.RemoveAll(old => {
                    if (!removed.Contains(old.Key) && !updates.ContainsKey(old.Key)) return false;
                    if (!updates.TryGetValue(old.Key, out var replacement) || replacement != old)
                        Translations.Remove(old.Key);
                    return true;
                });
                foreach (var key in removed)
                    if (!updates.ContainsKey(key)) Translations.Remove(key);
                TranslationUnits.AddRange(incoming);
                break;
            case "translation":
                var result = WireJson.Read<TranslationResult>(value.Payload);
                var source = TranslationUnits.FindLast(unit => unit.Key == result.Key);
                if (source is null || !SubtitleProjection.SameUnit(source, result)) return;
                Translations[result.Key] = result;
                TranslationStatus = result.Error;
                break;
            case "translation.reset": Translations.Clear(); TranslationStatus = ""; break;
            case "translation.status": TranslationStatus = value.Payload.GetString() ?? ""; break;
            case "summary.summary":
                // A snapshot loaded just before may already hold this summary.
                var summary = WireJson.Read<SummaryEntry>(value.Payload);
                if (Summaries.All(item => item.Id != summary.Id)) Summaries.Add(summary);
                SummaryStatus = "总结已保存"; break;
            case "summary.busy": SummaryBusy = value.Payload.GetBoolean();
                if (SummaryBusy) SummaryStatus = "正在总结…"; break;
            case "summary.error": SummaryStatus = value.Payload.GetString() ?? "总结失败"; break;
            case "summary.export": ExportError = value.Payload.GetString() ?? ""; break;
            case "error": Error = value.Payload.GetString() ?? "操作失败"; break;
            case "configuration": Configuration = WireJson.Read<Configuration>(value.Payload); break;
            case "appearance": Configuration.Appearance = value.Payload.GetString()!; break;
            case "progress":
                var stage = value.Payload.GetProperty("stage").GetString() ?? "";
                var phase = value.Payload.GetProperty("state").GetString();
                var seconds = value.Payload.GetProperty("seconds").GetDouble();
                Status = $"{StageLabel(stage)} · {(phase == "reused" ? "已复用" : phase == "completed" ? $"{seconds:F1}s" : "进行中…")}";
                break;
            case "file.progress":
                Status = "已转写 " + TranscriptEntry.Format(value.Payload.GetProperty("processed_seconds").GetDouble());
                break;
            case "finished":
                AudioSource = AudioSource with { Switching = false, RequestedSource = null };
                Pending = null;
                _ = RefreshAfterFinishAsync(); break;
        }
        Notify(value.Name);
    }

    private async Task RefreshAfterFinishAsync()
    {
        try { await RefreshMeetingsAsync(); } catch (Exception error) { ShowError(error); }
    }

    private void Load(Snapshot value)
    {
        sequence = value.Sequence; State = value.State; Mode = value.Mode; Active = value.Active;
        SessionId = value.SessionId;
        AudioSource = value.AudioSource ?? new("both");
        SummaryBusy = value.SummaryBusy; SummaryStatus = string.IsNullOrEmpty(value.SummaryState)
            ? "只总结新增内容，原始转写自动保存" : value.SummaryState;
        Status = StateLabel(State); Pending = value.Pending;
        Captions.Clear(); foreach (var caption in value.Captions) Captions.Add(caption);
        TranslationUnits.Clear(); TranslationUnits.AddRange(value.TranslationUnits ?? []);
        Translations.Clear(); foreach (var translation in value.Translations ?? []) Translations[translation.Key] = translation;
        TranslationStatus = value.TranslationState;
        if (value.Meeting is not null) LoadMeeting(value.Meeting);
        else
        {
            Directory = MeetingTitle = MeetingId = MeetingStartedAt = "";
            MeetingEndedAt = null;
            RecordingPath = null;
            Entries.Clear(); Summaries.Clear(); ChatMessages.Clear();
            chatPreview = null;
            ChatContext = new(); ChatActivity = "";
            ExportError = "";
        }
        Notify("snapshot");
    }

    private void LoadMeeting(MeetingData value)
    {
        Directory = value.Directory; MeetingTitle = value.Metadata.Title; MeetingId = value.Metadata.Id;
        MeetingStartedAt = value.Metadata.StartedAt; MeetingEndedAt = value.Metadata.EndedAt;
        ExportError = value.ExportError;
        RecordingPath = value.RecordingPath;
        ChatContext = new(); ChatActivity = "";
        chatPreview = null;
        ChatMessages.Clear();
        Entries.Clear(); Summaries.Clear();
        foreach (var entry in value.Entries) Entries.Add(entry);
        foreach (var summary in value.Summaries) Summaries.Add(summary);
        Notify("meeting");
        _ = RefreshChatAfterOpenAsync();
    }

    private async Task RefreshChatAfterOpenAsync()
    {
        try { await RefreshChatAsync(); } catch (Exception error) { ShowError(error); }
    }

    private void Notify(string kind)
    {
        PropertyChanged?.Invoke(this, AllPropertiesChanged);
        Changed?.Invoke(kind);
    }

    private static string StateLabel(string state) => state switch
    {
        "idle" => "就绪 · 本地识别，自动保存", "preparing" => "正在准备识别模型…",
        "recording" => "正在转写", "draining" => "正在收齐尾句…",
        "ended" => "本次转写已结束", "error" => "转写已停止，请查看提示", _ => state,
    };

    private static string StageLabel(string stage) => stage switch
    {
        "startup_total" => "准备完成", "capture_import" => "导入采集依赖",
        "recognizer_import" => "导入识别接口", "endpoint_import" => "导入检测接口",
        "segmentation_prepare" => "准备分段模型", "vad_prepare" => "加载 Silero",
        "endpoint_prepare" => "加载 Smart Turn", "recognizer_prepare" => "准备识别模型",
        "engine_load" => "加载识别模型", "native_model_validate" => "校验 GGUF 格式",
        "native_library" => "加载原生运行库", "native_weights" => "将模型装入设备",
        "native_model" => "复用原生模型",
        "warmup" => "首次推理预热",
        "stream_setup" => "创建识别会话", "audio_start" => "打开音频设备", _ => stage,
    };
}

/// <summary>Ownership of a standalone caption start survives its window closing.</summary>
public sealed class CaptionSessionControl(DesktopViewModel model)
{
    private Task<string>? launch;
    private string? stopped;
    public bool Starting => launch is { IsCompleted: false };

    public async Task StartAsync(string source, string language, string? microphone, string? system)
    {
        if (Starting) return;
        var pending = launch = model.StartAsync("captions", "", source, language, microphone, system);
        try { await pending; }
        catch { if (launch == pending) launch = null; throw; }
    }

    public async Task StopAsync()
    {
        var pending = launch;
        var id = pending is not null ? await pending
            : model.Active && model.Mode == "captions" ? model.SessionId : null;
        if (string.IsNullOrEmpty(id) || id == stopped) return;
        stopped = id;
        try { await model.Backend.CallAsync("session.stop", new { session_id = id }); }
        catch { if (stopped == id) stopped = null; throw; }
    }

    public void Finished(string? id)
    {
        if (launch is { IsCompletedSuccessfully: true } && launch.Result == id) launch = null;
    }
}
