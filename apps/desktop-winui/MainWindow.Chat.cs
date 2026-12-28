using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Views;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.System;
using Windows.UI.Core;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Meeting chat ────────────────────────────────────────────────────────

    private void RefreshChatPreview()
    {
        ChatPreview.Text = Model.ChatPreviewText;
        ChatPreview.Visibility = ChatPreview.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (!chatOpen || !chatFollowing || ChatPreview.Visibility != Visibility.Visible) return;
        ChatList.UpdateLayout();
        FindChatScroll();
        chatScroll?.ChangeView(null, chatScroll.ScrollableHeight, null, disableAnimation: true);
    }

    private void FindChatScroll()
    {
        if (chatScroll is not null) return;
        chatScroll = FindScroll(ChatList);
        if (chatScroll is not null) chatScroll.ViewChanged += (_, _) =>
            chatFollowing = chatScroll.ScrollableHeight - chatScroll.VerticalOffset < 40;
    }

    private async void SendChat(object sender, RoutedEventArgs args) => await SendChatInput();
    private async Task SendChatInput()
    {
        if (chatSending || !ChatSendButton.IsEnabled || string.IsNullOrWhiteSpace(ChatInput.Text)) return;
        chatSending = true; ChatSendButton.IsEnabled = false;
        var text = ChatInput.Text;
        try { await Run(async () => { await Model.SendChatAsync(text); if (ChatInput.Text == text) ChatInput.Text = ""; }); }
        finally { chatSending = false; Refresh("chat"); }
    }
    private async void ChatInputKeyDown(object sender, KeyRoutedEventArgs args)
    {
        if (args.Key == VirtualKey.Enter && (Microsoft.UI.Input.InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Control) & CoreVirtualKeyStates.Down) != 0)
        { args.Handled = true; await SendChatInput(); }
    }
    private void ChatInputChanged(object sender, TextChangedEventArgs args) => ScheduleContextUsage();
    private void ScheduleContextUsage()
    {
        contextRevision++;
        contextDirty = true;
        if (ChatContextButton is null || Model is null) return;
        ChatContextButton.IsEnabled = Model.Connected;
        if (!Model.Connected)
        {
            ChatContextRing.Value = 0;
            ChatContextPercent.Text = "";
            ToolTipService.SetToolTip(ChatContextButton, "后端未连接，上下文用量暂不可用");
            return;
        }
        if (!chatOpen || closed || closing) return;
        contextClock.Stop(); contextClock.Start();
    }
    private async Task RefreshContextUsage()
    {
        if (contextRequestRunning || !Model.Connected || !chatOpen || closed || closing) return;
        contextRequestRunning = true;
        contextDirty = false;
        var revision = contextRevision;
        var meeting = Model.MeetingId;
        try
        {
            var usage = WireJson.Read<ChatContextUsage>(await Model.Backend.CallAsync("chat.usage",
                meeting.Length > 0 ? new { question = ChatInput.Text, meeting_id = meeting } : (object)new { question = ChatInput.Text }));
            if (closed || closing || revision != contextRevision || (usage.MeetingId ?? "") != Model.MeetingId
                || meeting != Model.MeetingId) return;
            ChatContextRing.Value = usage.Percent;
            ChatContextRing.Foreground = usage.OverBudget
                ? new SolidColorBrush(Microsoft.UI.Colors.OrangeRed)
                : (Microsoft.UI.Xaml.Media.Brush)Root.Resources["ContextRingBrush"];
            ChatContextPercent.Text = $"{usage.Percent:F0}%";
            ToolTipService.SetToolTip(ChatContextButton, usage.Description);
            AutomationProperties.SetName(ChatContextButton, usage.Description);
        }
        catch (Exception)
        {
            if (!closed && revision == contextRevision)
                ToolTipService.SetToolTip(ChatContextButton,
                    $"上下文上限：{Model.Configuration.ChatContextTokens:N0} token\n用量获取失败，点击调整上限");
        }
        finally
        {
            contextRequestRunning = false;
            if (contextDirty && !closed && !closing && chatOpen)
            { contextClock.Stop(); contextClock.Start(); }
        }
    }
    private async void CancelChat(object sender, RoutedEventArgs args) => await Run(async () =>
        await Model.Backend.CallAsync("chat.cancel", new { meeting_id = Model.MeetingId,
            request_id = Model.ChatMessages.LastOrDefault(m => m.Status == "pending")?.RequestId ?? Model.ChatContext.RequestId }));
    private async void RetryChat(object sender, RoutedEventArgs args) =>
        await Run(() => Model.RetryChatAsync((string)((Button)sender).Tag));
    private void OpenChatOptions(object sender, RoutedEventArgs args) =>
        ChatOptionsFlyout.Show(ChatOptionsButton, Model.Configuration, Model.Backend, Model.ShowError);
    private async void ChatCapacity(object sender, RoutedEventArgs args) => await Run(() =>
        ChatContextDialog.ShowAsync(Root.XamlRoot, Root.RequestedTheme, Model, ChatInput.Text));

    private void CopyChatMessage(object sender, RoutedEventArgs args) =>
        SetClipboard(LiveCaptions.Desktop.Rendering.MarkdownClipboard.Format(((Button)sender).Tag as string ?? ""));
}
