using System.Text.Json;
using System.Runtime.InteropServices.WindowsRuntime;
using System.Runtime.InteropServices;
using System.Diagnostics;
using LiveCaptions.Desktop.Models;
using Microsoft.UI.Xaml;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics.Imaging;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using LiveCaptions.Desktop.Views;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Silent verification ─────────────────────────────────────────────────

    private async Task VerifyRecordingsAsync()
    {
        try
        {
            if (!Model.Connected) throw new InvalidOperationException("后端未连接");
            var meeting = Model.Meetings.First();
            await Model.OpenAsync(meeting);
            ShowView("meeting");
            if (string.IsNullOrEmpty(Model.RecordingPath) || RecordingButton.Visibility != Visibility.Visible)
                throw new InvalidOperationException("会议页录音操作未显示");
            await CaptureVerificationAsync(Root, "recording-meeting");
            ShowView("settings");
            SettingsNav.SelectedItem = SettingsNav.Items.OfType<ListViewItem>().First(item => (string)item.Tag == "audio");
            RecordingRetentionPicker.SelectedIndex = 1;
            RecordingRetentionCount.Value = 10;
            await CaptureVerificationAsync(Root, "recording-settings");
            var original = Model.Configuration.RecordingRetention;
            RecordingRetentionPicker.SelectedIndex = 0;
            SaveRecordingRetention(this, new RoutedEventArgs());
            ContentDialog? dialog = null;
            var deadline = DateTime.UtcNow.AddSeconds(10);
            while (dialog is null)
            {
                if (DateTime.UtcNow > deadline) throw new TimeoutException("录音删除确认未显示");
                await Task.Delay(25);
                foreach (var popup in VisualTreeHelper.GetOpenPopupsForXamlRoot(Root.XamlRoot))
                    if (FindDialog(popup.Child) is { } found) { dialog = found; break; }
            }
            await CaptureVerificationAsync(dialog, "recording-confirmation");
            dialog.Hide();
            while (savingRecording) await Task.Delay(25);
            var settings = WireJson.Read<Configuration>(await Model.Backend.CallAsync("configuration.get"));
            if (settings.RecordingRetention != original) throw new InvalidOperationException("取消确认改变了设置");
            if (reportPath is not null) await File.WriteAllTextAsync(reportPath, JsonSerializer.Serialize(new {
                success = true, silent = true, device_opened = false, recording_action_visible = true,
                settings_visible = true, confirmation_visible = true, cancellation_preserved_settings = true
            }));
        }
        catch (Exception error)
        {
            if (reportPath is not null) await File.WriteAllTextAsync(reportPath,
                JsonSerializer.Serialize(new { success = false, error = error.Message, stack = error.StackTrace }));
        }
    }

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
            var clipboardText = await VerifyClipboardAsync();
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
            var presentation = await VerifyPresentationAsync();
            await File.WriteAllTextAsync(reportPath ?? Path.Combine(root, "data", "winui-verification.json"),
                JsonSerializer.Serialize(new { success = true, meeting_directory = meetingDirectory,
                    entries = Model.Entries.Count, summaries = Model.Summaries.Count,
                    snapshot.Meeting!.Metadata.SummaryCursor, renamed_title = snapshot.Meeting.Metadata.Title,
                    copy_characters = copied.Length, clipboard_verified = true, chat_turns = 2, chat_reopened = true,
                    chat_answers = history.Messages.Where(m => m.Role == "assistant").Select(m => m.Text),
                    silent = true, device_opened = false, presentation }, WireJson.Options));
        }
        catch (Exception error)
        {
            Model.ShowError(error);
            if (reportPath is not null) await File.WriteAllTextAsync(reportPath,
                JsonSerializer.Serialize(new { success = false, error = error.Message,
                    type = error.GetType().FullName, hresult = error.HResult, stack = error.StackTrace }));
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

    private async Task<string> VerifyClipboardAsync()
    {
        // The shared Windows clipboard can be temporarily busy during an automated run.
        // Retry only in this verification path; the user-facing copy action is unchanged.
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                await CopyContentAsync("all");
                return await Clipboard.GetContent().GetTextAsync();
            }
            catch (COMException error) when (error.HResult == unchecked((int)0x800401D0) && attempt < 19)
            { await Task.Delay(250); }
        }
    }

    private async Task VerifyCaptionsAsync()
    {
        var completed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        void Changed(string kind) { if (kind == "finished") completed.TrySetResult(); }
        var original = Model.Configuration.Captions;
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
            if (captions?.Content is FrameworkElement content)
                await CaptureVerificationAsync(content, "captions");
            await File.WriteAllTextAsync(reportPath ?? Path.Combine(root, "data", "caption-verification.json"),
                JsonSerializer.Serialize(new { success = true, silent = true, device_opened = false,
                    original = translated.SourceText, translation = translated.Text,
                    target = translated.TargetLanguage, captions = Model.Captions.Count }, WireJson.Options));
        }
        catch (Exception error)
        {
            Model.ShowError(error);
            if (reportPath is not null) await File.WriteAllTextAsync(reportPath,
                JsonSerializer.Serialize(new { success = false, error = error.Message,
                    type = error.GetType().FullName, hresult = error.HResult, stack = error.StackTrace }));
        }
        finally
        {
            Model.Changed -= Changed;
            try { await Model.Backend.CallAsync("captions.configure", original); }
            catch (Exception error)
            {
                Model.ShowError(error);
                await File.WriteAllTextAsync(reportPath ?? Path.Combine(root, "data", "caption-verification.json"),
                    JsonSerializer.Serialize(new { success = false, error = "字幕验证后无法恢复设置，请检查字幕偏好。" }));
            }
        }
    }

    private async Task<Dictionary<string, double>> VerifyPresentationAsync()
    {
        var timings = new Dictionary<string, double>();
        if (screenshotPath is null) return timings;
        var previousView = view;
        var previousTheme = Root.RequestedTheme;
        ShowView("meeting");
        await CaptureVerificationAsync(Root, "meeting");
        var clock = Stopwatch.StartNew();
        ShowView("settings");
        for (var index = 0; index < SettingsNav.Items.Count; index++)
        {
            SettingsNav.SelectedIndex = index;
            await Task.Delay(50);
        }
        timings["settings_categories_seconds"] = clock.Elapsed.TotalSeconds;
        SettingsNav.SelectedIndex = 0;
        await CaptureVerificationAsync(Root, "settings");
        ShowView("meeting");
        SourcePicker.IsDropDownOpen = true;
        await Task.Delay(100);
        if (!SourcePicker.IsDropDownOpen) throw new InvalidOperationException("音源下拉菜单未打开");
        SourcePicker.IsDropDownOpen = false;
        clock.Restart();
        var management = ModelManagementDialog.ShowAsync(this, Root, Model);
        ContentDialog? dialog = null;
        var deadline = DateTime.UtcNow.AddSeconds(10);
        while (dialog is null)
        {
            if (management.IsFaulted) await management;
            if (DateTime.UtcNow > deadline) throw new TimeoutException("模型管理窗口未打开");
            await Task.Delay(25);
            foreach (var popup in VisualTreeHelper.GetOpenPopupsForXamlRoot(Root.XamlRoot))
                if (FindDialog(popup.Child) is { } found) { dialog = found; break; }
        }
        timings["models_dialog_seconds"] = clock.Elapsed.TotalSeconds;
        await CaptureVerificationAsync(dialog, "models");
        dialog.Hide();
        await management;
        ShowView("chat");
        try
        {
            foreach (var theme in new[] { ElementTheme.Light, ElementTheme.Dark })
            {
                Root.RequestedTheme = theme;
                await Task.Delay(100);
                if (Root.ActualTheme != theme) throw new InvalidOperationException("聊天主题尚未生效");
                await CaptureVerificationAsync(Root, theme == ElementTheme.Light ? "chat-light" : "chat-dark");
            }
        }
        finally
        {
            Root.RequestedTheme = previousTheme;
            ShowView(previousView);
        }
        return timings;
    }

    private static ContentDialog? FindDialog(DependencyObject? element)
    {
        if (element is null) return null;
        if (element is ContentDialog dialog) return dialog;
        for (var index = 0; index < VisualTreeHelper.GetChildrenCount(element); index++)
            if (FindDialog(VisualTreeHelper.GetChild(element, index)) is { } found) return found;
        return null;
    }

    private async Task CaptureVerificationAsync(FrameworkElement element, string suffix)
    {
        if (screenshotPath is null) return;
        await Task.Delay(100);
        var bitmap = new RenderTargetBitmap();
        await bitmap.RenderAsync(element);
        var pixels = await bitmap.GetPixelsAsync();
        var path = Path.Combine(Path.GetDirectoryName(screenshotPath)!,
            Path.GetFileNameWithoutExtension(screenshotPath) + "-" + suffix + ".png");
        using var file = File.Create(path);
        using var stream = file.AsRandomAccessStream();
        var encoder = await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, stream);
        encoder.SetPixelData(BitmapPixelFormat.Bgra8, BitmapAlphaMode.Premultiplied,
            (uint)bitmap.PixelWidth, (uint)bitmap.PixelHeight, 96, 96, pixels.ToArray());
        await encoder.FlushAsync();
    }
}
