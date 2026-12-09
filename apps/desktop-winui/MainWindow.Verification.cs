using System.Text.Json;
using LiveCaptions.Desktop.Models;
using Microsoft.UI.Xaml;
using Windows.ApplicationModel.DataTransfer;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Silent verification ─────────────────────────────────────────────────

    private async Task VerifyAsync(string file)
    {
        var completed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        void Changed(string kind) { if (kind == "finished") completed.TrySetResult(); }
        Model.Changed += Changed;
        try
        {
            await Model.StartAsync("file", "WinUI 无声功能验证", "system", "zh", null, null, file);
            await completed.Task.WaitAsync(TimeSpan.FromMinutes(8));
            if (Model.Entries.Count == 0) throw new InvalidOperationException("真实文件没有转写结果");
            if (Model.Summaries.Count == 0)
            {
                await Model.SummarizeAsync();
                var deadline = DateTime.UtcNow.AddMinutes(3);
                while (Model.SummaryBusy || Model.Summaries.Count == 0)
                { if (DateTime.UtcNow > deadline) throw new TimeoutException("总结未完成"); await Task.Delay(200); }
            }
            var meetingDirectory = Model.Directory;
            await Model.RenameAsync("WinUI 会议问答无声验证");
            var content = await Model.Backend.CallAsync("meetings.content", new { kind = "all" });
            var copied = content.GetProperty("text").GetString() ?? "";
            if (!copied.Contains(Model.Entries[0].Text) || !copied.Contains(Model.Summaries[0].Text))
                throw new InvalidOperationException("完整会议内容导出缺少转写或总结");
            await CopyContentAsync("all");
            var clipboardText = await Clipboard.GetContent().GetTextAsync();
            if (clipboardText != copied) throw new InvalidOperationException("剪贴板内容与完整会议不一致");
            if (!chatOpen) ToggleChat(this, new RoutedEventArgs());
            await Model.SendChatAsync("原文主要说了什么？请简短回答，并引用时间戳。");
            await WaitForChatAsync(1);
            await Model.SendChatAsync("请用更简短的一句话重述你刚才的回答，保留时间戳。");
            await WaitForChatAsync(2);
            await Model.Backend.CallAsync("meetings.open", new { directory = meetingDirectory });
            var snapshot = WireJson.Read<Snapshot>(await Model.Backend.CallAsync("snapshot"));
            if (snapshot.Meeting?.Entries.Count != Model.Entries.Count) throw new InvalidOperationException("历史重开校验失败");
            var history = WireJson.Read<ChatConversation>(await Model.Backend.CallAsync("chat.list"));
            if (history.Messages.Count(m => m.Role == "assistant" && m.Status == "completed") != 2)
                throw new InvalidOperationException("重新打开会议后聊天记录不完整");
            await File.WriteAllTextAsync(reportPath ?? Path.Combine(root, "data", "winui-verification.json"),
                JsonSerializer.Serialize(new { success = true, meeting_directory = meetingDirectory,
                    entries = Model.Entries.Count, summaries = Model.Summaries.Count,
                    snapshot.Meeting!.Metadata.SummaryCursor, renamed_title = snapshot.Meeting.Metadata.Title,
                    copy_characters = copied.Length, clipboard_verified = true, chat_turns = 2, chat_reopened = true,
                    chat_answers = history.Messages.Where(m => m.Role == "assistant").Select(m => m.Text),
                    silent = true, device_opened = false }, WireJson.Options));
        }
        catch (Exception error)
        {
            Model.ShowError(error);
            if (reportPath is not null) await File.WriteAllTextAsync(reportPath,
                JsonSerializer.Serialize(new { success = false, error = error.Message }));
        }
        finally { Model.Changed -= Changed; }
    }

    private async Task WaitForChatAsync(int answers)
    {
        var deadline = DateTime.UtcNow.AddMinutes(3);
        while (true)
        {
            var conversation = WireJson.Read<ChatConversation>(await Model.Backend.CallAsync("chat.list"));
            if (conversation.Messages.Any(m => m.Status == "failed"))
                throw new InvalidOperationException("真实会议问答请求失败");
            if (conversation.Messages.Count(m => m.Role == "assistant" && m.Status == "completed") >= answers) return;
            if (DateTime.UtcNow > deadline) throw new TimeoutException("会议问答未完成");
            await Task.Delay(500);
        }
    }

    private async Task VerifyCaptionsAsync()
    {
        var completed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        void Changed(string kind) { if (kind == "finished") completed.TrySetResult(); }
        Model.Changed += Changed;
        try
        {
            await Model.Backend.CallAsync("captions.configure", new CaptionSettings {
                Enabled = true, DisplayMode = "bilingual", TargetLanguage = "en",
                ApiProfileId = Model.Configuration.Captions.ApiProfileId });
            OpenCaptions(this, new RoutedEventArgs());
            await Model.StartAsync("captions", "", "system", "zh", null, null);
            await completed.Task.WaitAsync(TimeSpan.FromMinutes(8));
            var deadline = DateTime.UtcNow.AddMinutes(2);
            while (!Model.Translations.Values.Any(t => !t.Pending && t.State == "ready"))
            { if (DateTime.UtcNow > deadline) throw new TimeoutException("翻译没有完成"); await Task.Delay(200); }
            var translated = Model.Translations.Values.First(t => !t.Pending && t.State == "ready");
            await File.WriteAllTextAsync(reportPath ?? Path.Combine(root, "data", "caption-verification.json"),
                JsonSerializer.Serialize(new { success = true, silent = true, device_opened = false,
                    original = translated.SourceText, translation = translated.Text,
                    target = translated.TargetLanguage, captions = Model.Captions.Count }, WireJson.Options));
        }
        catch (Exception error)
        {
            Model.ShowError(error);
            if (reportPath is not null) await File.WriteAllTextAsync(reportPath,
                JsonSerializer.Serialize(new { success = false, error = error.Message }));
        }
        finally { Model.Changed -= Changed; }
    }
}
