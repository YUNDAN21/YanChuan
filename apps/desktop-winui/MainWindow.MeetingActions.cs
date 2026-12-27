using System.Diagnostics;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage.Pickers;
using Windows.ApplicationModel.DataTransfer;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Meeting actions ─────────────────────────────────────────────────────

    public async Task Run(Func<Task> action)
    { try { await action(); } catch (Exception error) { Model.ShowError(error); } }
    private async void RetryExport(object sender, RoutedEventArgs args) => await Run(Model.RetryExportAsync);
    private static string Tag(ComboBox box) => (string)((ComboBoxItem)box.SelectedItem).Tag;
    private async void SourceChanged(object sender, SelectionChangedEventArgs args)
    {
        if (updating || !Model.Connected || !Model.Active || Model.Mode != "meeting"
            || Model.State != "recording") return;
        await Run(() => Model.SetSourceAsync(Tag(SourcePicker)));
    }
    private async void ToggleMeeting(object sender, RoutedEventArgs args) => await Run(async () =>
    {
        if (Model.Active) await Model.Backend.CallAsync("session.stop", new { session_id = Model.SessionId });
        else
        {
            await Model.StartAsync("meeting", pendingTitle, Tag(SourcePicker), Tag(LanguagePicker), microphoneId, systemId);
            pendingTitle = "";
        }
    });
    private async void ImportFile(object sender, RoutedEventArgs args) => await Run(async () =>
    {
        var picker = new FileOpenPicker();
        WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(this));
        picker.FileTypeFilter.Add(".wav"); picker.FileTypeFilter.Add(".flac");
        var file = await picker.PickSingleFileAsync();
        if (file is not null)
        {
            if (view != "meeting") ShowView("meeting");
            await Model.StartAsync("file", Path.GetFileNameWithoutExtension(file.Name),
                Tag(SourcePicker), Tag(LanguagePicker), microphoneId, systemId, file.Path);
        }
    });
    private async void Summarize(object sender, RoutedEventArgs args) => await Run(Model.SummarizeAsync);

    private void SetClipboard(string text, string notice = "已复制到剪贴板")
    {
        if (string.IsNullOrWhiteSpace(text)) return;
        var data = new DataPackage(); data.SetText(text); Clipboard.SetContent(data); Clipboard.Flush();
        ShowNotice(notice);
    }
    private async void CopyContent(object sender, RoutedEventArgs args) => await Run(async () =>
        await CopyContentAsync((string)((Button)sender).Tag));
    private async Task CopyContentAsync(string kind)
    {
        var result = await Model.Backend.CallAsync("meetings.content", new { kind, meeting_id = Model.MeetingId });
        SetClipboard(result.GetProperty("text").GetString() ?? "", kind switch
        { "transcript" => "已复制全部转写", "summaries" => "已复制全部总结", _ => "已复制会议全部内容" });
    }

    private void OpenFolder(object sender, RoutedEventArgs args) => OpenDirectory(Model.Directory);
    private void ShowRecording(object sender, RoutedEventArgs args)
    {
        if (string.IsNullOrEmpty(Model.RecordingPath)) return;
        try
        {
            var start = new ProcessStartInfo("explorer.exe") { UseShellExecute = false };
            start.ArgumentList.Add("/select," + Model.RecordingPath);
            Process.Start(start);
        }
        catch (Exception error) { Model.ShowError(error); }
    }
    private static void OpenDirectory(string directory)
    {
        if (System.IO.Directory.Exists(directory)) Process.Start(new ProcessStartInfo(directory) { UseShellExecute = true });
    }
}
