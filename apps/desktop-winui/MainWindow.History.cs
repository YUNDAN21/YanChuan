using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.ViewModels;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Sidebar history ─────────────────────────────────────────────────────

    // A running summary keeps draining for its own meeting, so it never blocks switching.
    private bool HistoryLocked => !Model.Connected || Model.Active || deletingMeeting;

    private void ScheduleMeetingRows()
    {
        if (rowsQueued) return;
        rowsQueued = true;
        DispatcherQueue.TryEnqueue(() => { rowsQueued = false; RebuildMeetingRows(force: true); UpdateHeader(); UpdateCards(); });
    }

    private void RebuildMeetingRows(bool force = false)
    {
        var recording = Model.Active && Model.Mode == "meeting";
        var signature = $"{recording}|{HistoryLocked}|{Model.Directory}|{MeetingSearch.Text}|{DateTime.Now:yyyyMMdd}";
        if (!force && signature == meetingSignature) return;
        meetingSignature = signature;
        var groups = MeetingListProjection.Build(Model.Meetings, MeetingSearch.Text, Model.Directory,
            recording, HistoryLocked, DateTimeOffset.Now);
        meetingGroups.Source = groups;
        HistoryList.SelectedItem = groups.SelectMany(group => group).FirstOrDefault(row => row.Current);
        HistoryEmpty.Text = Model.Meetings.Count == 0 ? "还没有会议记录" : "没有匹配的会议";
        HistoryEmpty.Visibility = groups.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void MeetingSearchChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args) =>
        RebuildMeetingRows();

    private void RestoreHistorySelection() => DispatcherQueue.TryEnqueue(() =>
        HistoryList.SelectedItem = (meetingGroups.Source as List<MeetingGroup>)?
            .SelectMany(group => group).FirstOrDefault(row => row.Current));

    private async void OpenHistory(object sender, ItemClickEventArgs args)
    {
        if (args.ClickedItem is not MeetingRow row) return;
        if (view != "meeting") ShowView("meeting");
        if (row.Current) return;
        if (HistoryLocked)
        {
            RestoreHistorySelection();
            if (Model.Connected && !deletingMeeting) ShowNotice("录音进行中，结束后再切换会议");
            return;
        }
        await Run(() => Model.OpenAsync(row.Item));
    }

    private void MeetingRowEntered(object sender, PointerRoutedEventArgs args) => SetMoreVisible(sender, true);
    private void MeetingRowExited(object sender, PointerRoutedEventArgs args) => SetMoreVisible(sender, false);
    private void MeetingMenuFocused(object sender, RoutedEventArgs args) => ((UIElement)sender).Opacity = 1;
    private void MeetingMenuUnfocused(object sender, RoutedEventArgs args) => ((UIElement)sender).Opacity = 0;

    private static void SetMoreVisible(object sender, bool visible)
    {
        if (sender is Grid grid && grid.Children.OfType<Button>().FirstOrDefault() is { } more
            && more.FocusState == FocusState.Unfocused)
            more.Opacity = visible ? 1 : 0;
    }

    private void ShowMeetingMenu(object sender, RoutedEventArgs args)
    {
        if (sender is FrameworkElement { Tag: MeetingRow row } element)
            MeetingMenu(row).ShowAt(element, new FlyoutShowOptions { Placement = FlyoutPlacementMode.BottomEdgeAlignedRight });
    }

    private void MeetingRowRightTapped(object sender, RightTappedRoutedEventArgs args)
    {
        if (sender is not FrameworkElement { DataContext: MeetingRow row } element) return;
        MeetingMenu(row).ShowAt(element, new FlyoutShowOptions { Position = args.GetPosition(element) });
        args.Handled = true;
    }

    private MenuFlyout MeetingMenu(MeetingRow row)
    {
        var menu = new MenuFlyout();
        var reachable = Model.Connected && (row.Current || !HistoryLocked);
        MenuFlyoutItem Item(string text, string glyph, Func<Task> action, bool enabled)
        {
            var item = new MenuFlyoutItem { Text = text, Icon = new FontIcon { Glyph = glyph }, IsEnabled = enabled };
            item.Click += async (_, _) => await Run(action);
            return item;
        }
        menu.Items.Add(Item("重命名", "", () => RenameFromMenu(row), reachable));
        menu.Items.Add(Item("打开记录目录", "", () => { OpenDirectory(row.Item.Directory); return Task.CompletedTask; },
            true));
        menu.Items.Add(Item("复制全部内容", "", () => CopyFromMenu(row), reachable));
        menu.Items.Add(new MenuFlyoutSeparator());
        var delete = Item("删除会议…", "", () => DeleteMeetingAsync(row.Item), Model.Connected && !HistoryLocked);
        delete.Foreground = new SolidColorBrush(Root.ActualTheme == ElementTheme.Dark
            ? Microsoft.UI.ColorHelper.FromArgb(255, 255, 153, 164) : Microsoft.UI.ColorHelper.FromArgb(255, 196, 43, 28));
        menu.Items.Add(delete);
        return menu;
    }

    // Rename and copy act on the open meeting, so a row from history is opened first.
    private async Task<bool> OpenRowAsync(MeetingRow row)
    {
        if (!row.Current)
        {
            if (HistoryLocked) return false;
            await Model.OpenAsync(row.Item);
        }
        return string.Equals(Model.Directory, row.Item.Directory, StringComparison.OrdinalIgnoreCase);
    }

    private async Task RenameFromMenu(MeetingRow row)
    {
        if (!await OpenRowAsync(row)) return;
        if (view != "meeting") ShowView("meeting");
        BeginRename();
    }

    private async Task CopyFromMenu(MeetingRow row)
    {
        if (await OpenRowAsync(row)) await CopyContentAsync("all");
    }

    private async Task DeleteMeetingAsync(MeetingItem item)
    {
        if (deletingMeeting || !Model.Connected) return;
        if (Model.Active)
        {
            Model.ShowError(new InvalidOperationException("请先结束录音，再删除会议。"));
            return;
        }
        deletingMeeting = true;
        try
        {
            var dialog = new ContentDialog
            {
                XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme,
                Title = "删除会议？",
                Content = new TextBlock
                {
                    Text = $"“{item.Title}”的转写、AI 总结、问答记录和导出文件将永久删除。",
                    TextWrapping = TextWrapping.Wrap, MaxWidth = 400
                },
                PrimaryButtonText = "删除", CloseButtonText = "取消", DefaultButton = ContentDialogButton.Close
            };
            if (await dialog.ShowAsync() == ContentDialogResult.Primary)
            {
                await Run(() => Model.DeleteAsync(item));
            }
        }
        catch (Exception error) { Model.ShowError(error); }
        finally { deletingMeeting = false; Refresh("deletion.completed"); }
    }
}
