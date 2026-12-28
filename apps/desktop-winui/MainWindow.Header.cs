using System.Globalization;
using LiveCaptions.Desktop.Models;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.System;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Header, cards and window title ──────────────────────────────────────

    private void UpdateWindowTitle()
    {
        var detail = view switch { "chat" => "会议问答", "settings" => "设置", "profiles" => "API 配置", _ => "会议转写" };
        if (Model.State == "preparing" && progressStatus.Length > 0)
        {
            var progress = $"{progressStatus} · {(DateTime.Now - progressStarted).TotalSeconds:F0}s";
            Title = $"言川 · {progress}";
            AppTitleDetail.Text = progress;
            return;
        }
        Title = $"言川 · {detail}";
        AppTitleDetail.Text = detail;
    }

    private bool Recording => Model.Active && Model.Mode == "meeting" && Model.State == "recording";

    private void UpdateHeader()
    {
        var meeting = view == "meeting";
        BackButton.Visibility = meeting ? Visibility.Collapsed : Visibility.Visible;
        ChatToggle.Visibility = ScheduleButton.Visibility = meeting ? Visibility.Visible : Visibility.Collapsed;
        RenameButton.Visibility = meeting && !renaming ? Visibility.Visible : Visibility.Collapsed;
        if (!renaming) TitleText.Visibility = Visibility.Visible;
        TitleText.Text = view switch
        {
            "chat" => "会议问答", "settings" => "设置", "profiles" => "API 配置",
            _ => Model.MeetingTitle.Length > 0 ? Model.MeetingTitle
                : pendingTitle.Length > 0 ? pendingTitle : "新会议",
        };
        RecordingPill.Visibility = meeting && Recording ? Visibility.Visible : Visibility.Collapsed;
        MetaText.Text = view switch
        {
            "chat" => Model.MeetingId.Length > 0 ? $"{Model.MeetingTitle} · 回答时按需查阅完整原文"
                : "打开或开始一场会议后即可提问",
            "settings" or "profiles" => "",
            _ => MeetingMeta(),
        };
        MetaText.Visibility = MetaText.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        FitTitle();
    }

    private MeetingItem? CurrentListItem => Model.Directory.Length == 0 ? null : Model.Meetings.FirstOrDefault(item =>
        string.Equals(item.Directory, Model.Directory, StringComparison.OrdinalIgnoreCase));

    private string MeetingMeta()
    {
        if (!Model.Connected || Model.Directory.Length == 0) return Model.Status;
        var parts = new List<string>();
        if (MeetingTime.Parse(Model.MeetingStartedAt) is { } started)
            parts.Add(started.ToString(started.Year == DateTimeOffset.Now.Year ? "M 月 d 日 HH:mm" : "yyyy 年 M 月 d 日 HH:mm",
                CultureInfo.InvariantCulture));
        if (Recording) parts.Add("本地识别，自动保存");
        else if (Model.Active) parts.Add(Model.Status);
        else
        {
            if (MeetingTime.Duration(Model.MeetingStartedAt, Model.MeetingEndedAt ?? CurrentListItem?.EndedAt) is { } duration)
                parts.Add($"时长 {duration}");
            parts.Add(Model.State == "error" ? Model.Status : "本地识别，已自动保存");
        }
        return string.Join(" · ", parts);
    }

    private void TitleAreaResized(object sender, SizeChangedEventArgs args) => FitTitle();

    // Text in a horizontal StackPanel is measured unbounded, so cap it to keep long titles trimmed.
    private void FitTitle()
    {
        var width = TitleArea.ActualWidth;
        if (width <= 0) return;
        TitleText.MaxWidth = Math.Max(120, width - 44);
        TitleEdit.MaxWidth = Math.Max(200, width - 8);
        MetaText.MaxWidth = Math.Max(120, width - (RecordingPill.Visibility == Visibility.Visible
            ? RecordingPill.ActualWidth + 10 : 0));
    }

    private void UpdateRecordingClock()
    {
        if (!Recording) { recordClock.Stop(); recordingSince = null; return; }
        recordingSince ??= DateTimeOffset.Now;
        if (!recordClock.IsEnabled) recordClock.Start();
        var elapsed = DateTimeOffset.Now - (MeetingTime.Parse(Model.MeetingStartedAt) ?? recordingSince.Value);
        if (elapsed < TimeSpan.Zero) elapsed = TimeSpan.Zero;
        RecordingClock.Text = $"录制中 {(int)elapsed.TotalHours:00}:{elapsed.Minutes:00}:{elapsed.Seconds:00}";
    }

    private void UpdateCards()
    {
        var entries = Model.Entries.Count;
        var live = Model.Active && Model.Mode != "captions";
        TranscriptCount.Text = entries == 0 ? "" : live
            ? $"{entries} 段 · {(transcriptFollowing ? "跟随最新" : "已暂停跟随")}" : $"{entries} 段";
        TranscriptEmpty.Visibility = entries == 0 ? Visibility.Visible : Visibility.Collapsed;
        TranscriptEmptyTitle.Text = !live ? "还没有转写内容"
            : Model.State == "preparing" ? "正在准备识别…" : "正在聆听…";
        TranscriptEmptyHint.Text = live ? "识别出的句子会逐条出现在这里。"
            : "点击右上角「开始录制」，或从左侧导入录音。识别出的句子会逐条出现在这里。";
        LiveBadge.Visibility = live ? Visibility.Visible : Visibility.Collapsed;
        var duration = MeetingTime.Duration(Model.MeetingStartedAt, Model.MeetingEndedAt ?? CurrentListItem?.EndedAt);
        TranscriptFooterText.Text = live ? Model.LiveText
            : entries == 0 ? ""
            : duration is null ? $"共 {entries} 段" : $"本次转写已结束 · 共 {duration}";
        TranscriptFooter.Visibility = TranscriptFooterText.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        var summaries = Model.Summaries.Count;
        SummaryCount.Text = summaries == 0 ? "" : $"{summaries} 次";
        SummaryEmpty.Visibility = summaries == 0 ? Visibility.Visible : Visibility.Collapsed;
        SummaryEmptyHint.Text = Model.Configuration.AutomaticSummary
            ? $"录制或导入后，每 {Model.Configuration.IntervalMinutes} 分钟自动总结新增内容；也可以点「立即总结」。"
            : "自动总结已关闭，有转写内容后可点「立即总结」。";
    }

    private void ShowNotice(string text)
    {
        CopyNotice.Text = text;
        CopyToast.Visibility = Visibility.Visible;
        copyClock.Stop(); copyClock.Start();
    }

    private void NoticeClosed(InfoBar sender, InfoBarClosedEventArgs args) => sender.Visibility = Visibility.Collapsed;

    // ── Meeting title ───────────────────────────────────────────────────────

    private string? renameOwner;

    private void BeginRename(object sender, RoutedEventArgs args) => BeginRename();

    private void BeginRename()
    {
        if (!Model.Connected || renaming) return;
        renameOwner = Model.MeetingId;
        renaming = true;
        TitleEdit.Text = Model.Directory.Length > 0 ? Model.MeetingTitle : pendingTitle;
        TitleText.Visibility = RenameButton.Visibility = Visibility.Collapsed;
        TitleEdit.Visibility = Visibility.Visible;
        TitleEdit.Focus(FocusState.Programmatic);
        TitleEdit.SelectAll();
    }

    private async void TitleEditKeyDown(object sender, KeyRoutedEventArgs args)
    {
        if (args.Key == VirtualKey.Enter) { args.Handled = true; await CommitRename(); }
        else if (args.Key == VirtualKey.Escape) { args.Handled = true; EndRename(); }
    }

    private async void TitleEditLostFocus(object sender, RoutedEventArgs args) => await CommitRename();

    private async Task CommitRename()
    {
        if (!renaming || committingRename) return;
        committingRename = true;
        var title = TitleEdit.Text.Trim();
        try
        {
            var owner = renameOwner;
            if (owner is null || owner != Model.MeetingId) return;
            if (owner.Length == 0) pendingTitle = title;
            else if (title.Length > 0 && title != Model.MeetingTitle) await Run(() => Model.RenameAsync(title, owner));
        }
        finally { committingRename = false; EndRename(); }
    }

    private void EndRename()
    {
        renaming = false;
        renameOwner = null;
        TitleEdit.Visibility = Visibility.Collapsed;
        UpdateHeader();
    }
}
