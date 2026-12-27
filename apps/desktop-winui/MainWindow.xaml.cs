using LiveCaptions.Desktop.ViewModels;
using LiveCaptions.Desktop.Views;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow : Window
{
    public DesktopViewModel Model { get; }
    private readonly string root, themeCache;
    private readonly string? verifyFile, reportPath;
    private readonly bool verifyCaptions;
    private readonly bool verifyStartup;
    private readonly bool verifyExit;
    private readonly bool verifyRecordings;
    private readonly string? screenshotPath;
    private CaptionWindow? captions;
    private string? microphoneId, systemId;
    private bool updating, updatingDevices;
    private bool closing => lifetime.Exiting;
    private bool closed => lifetime.Finished;
    private bool transcriptFollowing = true, summaryFollowing = true;
    private ScrollViewer? transcriptScroll, summaryScroll;
    private ScrollViewer? chatScroll;
    private string view = "meeting";
    private bool chatOpen => view == "chat";
    private bool settingsOpen => view is "settings" or "profiles";
    private bool chatFollowing = true;
    private readonly DispatcherTimer copyClock = new() { Interval = TimeSpan.FromSeconds(3) };
    private readonly DispatcherTimer startupClock = new() { Interval = TimeSpan.FromSeconds(1) };
    private readonly DispatcherTimer recordClock = new() { Interval = TimeSpan.FromSeconds(1) };
    private DateTime progressStarted;
    private string progressStatus = "";
    private DateTimeOffset? recordingSince;
    private readonly DispatcherTimer contextClock = new() { Interval = TimeSpan.FromMilliseconds(350) };
    private long contextRevision;
    private bool chatSending, contextRequestRunning, contextDirty, changingTheme, deletingMeeting;
    private long notesRevision;
    private bool notesDialogOpen;
    private bool renaming, committingRename, startDanger, rowsQueued;
    // Title for the next new meeting, named before recording starts. Opening history never changes it.
    private string pendingTitle = "";
    private string meetingSignature = "", shownError = "";
    private readonly CollectionViewSource meetingGroups;
    private readonly Services.WindowLifetime lifetime = new();
    private readonly Services.DesktopTray tray;
    private bool forceExit;
    private sealed record SidebarNote(string GroupId, string? NoteId, string Title)
    {
        public override string ToString() => Title;
    }

    public MainWindow(DesktopViewModel model, string root, string? verifyFile = null, string? reportPath = null,
                      bool verifyCaptions = false, bool verifyStartup = false, bool verifyExit = false,
                      string? screenshotPath = null, bool verifyRecordings = false)
    {
        Model = model; this.root = root; this.verifyFile = verifyFile; this.reportPath = reportPath;
        this.verifyCaptions = verifyCaptions;
        this.verifyStartup = verifyStartup;
        this.verifyExit = verifyExit;
        this.screenshotPath = screenshotPath;
        this.verifyRecordings = verifyRecordings;
        InitializeComponent(); Root.DataContext = model;
        meetingGroups = (CollectionViewSource)Root.Resources["MeetingGroups"];
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        if (AppWindowTitleBar.IsCustomizationSupported())
            AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        if (MicaController.IsSupported()) SystemBackdrop = new MicaBackdrop();
        else BackdropFallback.Visibility = Visibility.Visible;
        tray = new Services.DesktopTray(RestoreFromTray, ExitFromTray, () => Root.ActualTheme);
        Closed += (_, _) => tray.Dispose();
        contextClock.Tick += async (_, _) =>
        {
            contextClock.Stop();
            await RefreshContextUsage();
        };
        Services.AppIcons.Apply(this);
        copyClock.Tick += (_, _) => { copyClock.Stop(); CopyToast.Visibility = Visibility.Collapsed; CopyNotice.Text = ""; };
        recordClock.Tick += (_, _) => UpdateRecordingClock();
        model.Post = action => DispatcherQueue.TryEnqueue(() => action());
        model.Changed += Refresh;
        model.Meetings.CollectionChanged += (_, _) => ScheduleMeetingRows();
        AppWindow.Resize(new SizeInt32(1500, 1000));
        if (AppWindow.Presenter is OverlappedPresenter presenter) presenter.PreferredMinimumWidth = 1040;
        AppWindow.Closing += Closing;
        Root.Loaded += Loaded;
        startupClock.Tick += (_, _) => { if (Model.State == "preparing") UpdateWindowTitle(); };
        var version = typeof(App).Assembly.GetName().Version;
        VersionText.Text = version is null ? "言川" : $"言川 {version.ToString(3)}";
        SettingsNav.SelectedIndex = 0;
        themeCache = Services.ApplicationPaths.ThemeCachePath(root);
        // Paint the first frame in the last known theme; the backend's configuration replaces it on connect.
        if (!Model.Connected && Services.ThemeCache.Read(themeCache) is { } cachedTheme)
            Model.Configuration.Appearance = cachedTheme;
        ApplyTheme();
        RebuildMeetingRows(force: true);
        UpdateHeader(); UpdateCards();
    }

    private async void Loaded(object sender, RoutedEventArgs args)
    {
        Root.Loaded -= Loaded;
        var scale = Root.XamlRoot.RasterizationScale;
        var work = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
        var size = new SizeInt32(Math.Min(work.Width - 40, (int)(1360 * scale)),
                                Math.Min(work.Height - 40, (int)(880 * scale)));
        AppWindow.MoveAndResize(new RectInt32(work.X + (work.Width - size.Width) / 2,
            work.Y + (work.Height - size.Height) / 2, size.Width, size.Height));
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.PreferredMinimumWidth = (int)(1040 * scale);
            presenter.PreferredMinimumHeight = (int)(640 * scale);
        }
        transcriptScroll = FindScroll(TranscriptList); summaryScroll = FindScroll(SummaryList);
        FindChatScroll();
        if (transcriptScroll is not null) transcriptScroll.ViewChanged += (_, _) =>
        {
            var following = transcriptScroll.ScrollableHeight - transcriptScroll.VerticalOffset < 40;
            if (following == transcriptFollowing) return;
            transcriptFollowing = following;
            UpdateCards();
        };
        if (summaryScroll is not null) summaryScroll.ViewChanged += (_, _) =>
            summaryFollowing = summaryScroll.ScrollableHeight - summaryScroll.VerticalOffset < 40;
        await Run(Model.ConnectAsync);
        if (verifyRecordings)
        {
            await VerifyRecordingsAsync();
            await Model.Backend.DisposeAsync();
            Application.Current.Exit();
            return;
        }
        if (verifyStartup)
        {
            try { await CaptureVerificationAsync(Root, "startup"); }
            finally { Close(); }
            return;
        }
        if (verifyFile is not null)
        {
            if (verifyCaptions) await VerifyCaptionsAsync();
            else await VerifyAsync(verifyFile);
            Services.StartupMetrics.Record("verification_completed");
            if (verifyExit)
            {
                await Model.Backend.DisposeAsync();
                captions?.Close();
                Application.Current.Exit();
            }
        }
    }

    private void Refresh(string kind)
    {
        if (kind == "chat.preview")
        {
            RefreshChatPreview();
            return;
        }
        updating = true;
        var stopping = Model.Active && Model.Mode != "captions";
        if (stopping != startDanger)
        {
            startDanger = stopping;
            StartButton.Style = (Style)Application.Current.Resources[stopping ? "DangerButtonStyle" : "AccentButtonStyle"];
        }
        StartIcon.Glyph = Model.Active ? "" : "";
        StartLabel.Text = !Model.Active ? "开始录制" : Model.Mode switch
        { "captions" => "字幕运行中", "file" => "停止转写", _ => "结束会议" };
        AutomationProperties.SetName(StartButton, StartLabel.Text);
        StartButton.IsEnabled = Model.Connected && (!Model.Active || Model.Mode != "captions");
        ImportButton.IsEnabled = Model.Connected && !Model.Active;
        ScheduleButton.IsEnabled = Model.Connected;
        ThemeButton.IsEnabled = ThemeLightOption.IsEnabled = ThemeDarkOption.IsEnabled = Model.Connected && !changingTheme;
        TrayToggle.IsEnabled = Model.Connected && !closing;
        EditProfilesButton.IsEnabled = Model.Connected && !closing;
        (ProfilesPanel.Content as ApiProfilesView)?.SetConnected(Model.Connected);
        tray.Update(Model.Status);
        TitleEdit.IsEnabled = Model.Connected;
        RenameButton.IsEnabled = Model.Connected && (Model.Directory.Length > 0 || !Model.Active);
        LanguagePicker.IsEnabled = !Model.Active;
        SourcePicker.IsEnabled = Model.Connected && !Model.SourceSwitching
            && (!Model.Active || Model.Mode == "meeting" && Model.State == "recording");
        SourceHint.Text = Model.SourceSwitching ? "正在切换音源…"
            : Model.Active && Model.Mode == "meeting" && Model.State == "recording" ? "录音中可直接切换音源" : "";
        if (Model.Active && Model.Mode == "meeting"
            && (kind is "session.source" or "snapshot" or "error"))
            SourcePicker.SelectedItem = SourcePicker.Items.OfType<ComboBoxItem>().FirstOrDefault(
                item => (string)item.Tag == (Model.AudioSource.RequestedSource ?? Model.AudioSource.Source));
        CopyAllButton.IsEnabled = Model.Connected && Model.Entries.Count + Model.Summaries.Count > 0;
        CopyTranscriptButton.IsEnabled = Model.Connected && Model.Entries.Count > 0;
        CopySummaryButton.IsEnabled = Model.Connected && Model.Summaries.Count > 0;
        ChatSendButton.IsEnabled = Model.Connected && Model.MeetingId.Length > 0 && !Model.ChatBusy && !chatSending;
        ChatCancelButton.Visibility = Model.ChatBusy ? Visibility.Visible : Visibility.Collapsed;
        ChatCancelButton.IsEnabled = Model.Connected;
        ChatContextRing.IsIndeterminate = Model.ChatContext.Compressing;
        ChatContextNotice.Text = Model.ChatActivity.Length > 0 ? Model.ChatActivity : Model.ChatContext.StateText;
        ChatContextNotice.Visibility = ChatContextNotice.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (kind is "chat" or "meeting" or "meeting.deleted" or "connection" or "snapshot")
            RefreshChatPreview();
        SummaryButton.IsEnabled = Model.Connected && Model.Entries.Count > 0 && !Model.SummaryBusy;
        SummaryIcon.Glyph = Model.SummaryBusy ? "" : "";
        SummaryButtonLabel.Text = Model.SummaryBusy ? "总结中…" : "立即总结";
        SummaryProgress.IsActive = Model.SummaryBusy;
        SummaryProgress.Visibility = Model.SummaryBusy ? Visibility.Visible : Visibility.Collapsed;
        FolderButton.IsEnabled = Model.Directory.Length > 0;
        RecordingButton.Visibility = string.IsNullOrEmpty(Model.RecordingPath) ? Visibility.Collapsed : Visibility.Visible;
        ExportBar.Message = Model.ExportError;
        ExportBar.IsOpen = Model.ExportError.Length > 0;
        ExportBar.Visibility = ExportBar.IsOpen ? Visibility.Visible : Visibility.Collapsed;
        RetryExportButton.IsEnabled = Model.Connected;
        ReconnectButton.Visibility = Model.Connected ? Visibility.Collapsed : Visibility.Visible;
        SettingsReconnectButton.IsEnabled = !Model.Connected;
        BackendSummary.Text = Model.Connected ? "已连接" : "已断开 · 点击“重新连接”重启本地后端";
        NotesTree.IsEnabled = NewNoteButton.IsEnabled = ManageNotesButton.IsEnabled = Model.Connected;
        if (kind is "configuration" or "notes.changed" or "connection")
            _ = RefreshSidebarNotes();
        // Reopen the error bar only for a new error, so closing it is not undone by the next event.
        if (Model.Error.Length > 0 && (kind == "error" || Model.Error != shownError))
        { ErrorBar.Message = Model.Error; ErrorBar.IsOpen = true; ErrorBar.Visibility = Visibility.Visible; }
        shownError = Model.Error;
        if (kind is "configuration" or "appearance")
        {
            Automatic.IsChecked = Model.Configuration.AutomaticSummary;
            Interval.Value = Model.Configuration.IntervalMinutes;
            ScheduleLabel.Text = Model.Configuration.AutomaticSummary
                ? $"自动总结 · 每 {Model.Configuration.IntervalMinutes} 分钟" : "自动总结 · 已关闭";
            AutomationProperties.SetName(ScheduleButton, ScheduleLabel.Text);
            var effort = ChatOptionsFlyout.EffortLabel(Model.Configuration.ChatReasoningEffort);
            var chatProfile = Model.Configuration.ApiProfiles.FirstOrDefault(p => p.Id ==
                (Model.Configuration.ChatApiProfile ?? Model.Configuration.SelectedApiProfile));
            var chatModel = string.IsNullOrWhiteSpace(Model.Configuration.ChatModel)
                ? chatProfile?.Model : Model.Configuration.ChatModel;
            if (string.IsNullOrWhiteSpace(chatModel) && chatProfile?.UsesLocalAgent == true)
                chatModel = $"{chatProfile.Name}（默认模型）";
            ChatEffortLabel.Text = string.IsNullOrWhiteSpace(chatModel) ? effort : $"{chatModel} · {effort}";
            ToolTipService.SetToolTip(ChatOptionsButton,
                $"模型：{(string.IsNullOrWhiteSpace(chatModel) ? "未选择" : chatModel)}\n思考强度：{effort}");
            ApplyTheme();
            if (Model.Connected) Services.ThemeCache.Write(themeCache, Model.Configuration.Appearance);
            RefreshSettings();
        }
        if (kind == "devices") PopulateDevicePickers();
        if (renaming && renameOwner != Model.MeetingId) EndRename();
        if ((kind is "meeting" or "meeting.loaded" or "meeting.renamed" or "meeting.deleted") && !renaming)
            TitleEdit.Text = Model.MeetingTitle;
        if (kind == "progress") { progressStarted = DateTime.Now; progressStatus = Model.Status; startupClock.Start(); }
        if (Model.State != "preparing") { startupClock.Stop(); progressStatus = ""; }
        UpdateWindowTitle();
        if (kind == "transcript" && transcriptFollowing && Model.Entries.Count > 0)
            TranscriptList.ScrollIntoView(Model.Entries[^1]);
        if (kind == "summary.summary" && summaryFollowing && Model.Summaries.Count > 0)
            SummaryList.ScrollIntoView(Model.Summaries[^1]);
        if (kind == "chat" && chatFollowing && Model.ChatPreviewText.Length == 0 && Model.ChatMessages.Count > 0)
            ChatList.ScrollIntoView(Model.ChatMessages[^1]);
        if (kind is "configuration" or "meeting" or "meeting.loaded" or "meeting.deleted" or "transcript"
            or "chat" or "chat.updated" or "summary.summary" or "state" or "snapshot" or "disconnected")
            ScheduleContextUsage();
        RebuildMeetingRows();
        UpdateRecordingClock();
        UpdateHeader();
        UpdateCards();
        updating = false;
    }

    // ── Views ───────────────────────────────────────────────────────────────

    private void ShowView(string next)
    {
        if (renaming) EndRename();
        if (view == "profiles" && next != "profiles") ProfilesPanel.Content = null;
        view = next;
        ChatPanel.Visibility = chatOpen ? Visibility.Visible : Visibility.Collapsed;
        SettingsPanel.Visibility = view == "settings" ? Visibility.Visible : Visibility.Collapsed;
        ProfilesPanel.Visibility = view == "profiles" ? Visibility.Visible : Visibility.Collapsed;
        SettingsSelected.Visibility = settingsOpen ? Visibility.Visible : Visibility.Collapsed;
        IconActions.Describe(BackButton, view == "profiles" ? "返回 AI 连接" : "返回会议记录");
        ArrangeWorkspace();
        UpdateHeader();
        UpdateWindowTitle();
        if (chatOpen) { ChatInput.Focus(FocusState.Programmatic); ScheduleContextUsage(); RefreshChatPreview(); }
        if (view == "settings") RefreshSettings();
    }

    private void ToggleChat(object sender, RoutedEventArgs args) => ShowView(chatOpen ? "meeting" : "chat");
    private void ToggleSettings(object sender, RoutedEventArgs args) => ShowView(settingsOpen ? "meeting" : "settings");
    private void GoBack(object sender, RoutedEventArgs args)
    {
        if (view == "profiles") FinishProfileEdit();
        else ShowView("meeting");
    }
    private void WorkspaceResized(object sender, SizeChangedEventArgs args) => ArrangeWorkspace();
    private void ContentTabChanged(object sender, SelectionChangedEventArgs args) => ArrangeWorkspace();

    private void ArrangeWorkspace()
    {
        if (ChatPanel is null || Workspace is null || ContentTabs is null || SettingsPanel is null) return;
        var meeting = view == "meeting";
        Workspace.Visibility = settingsOpen ? Visibility.Collapsed : Visibility.Visible;
        var compact = meeting && Workspace.ActualWidth < 900;
        TranscriptColumn.Width = chatOpen ? new GridLength(0) : new GridLength(1, GridUnitType.Star);
        ChatColumn.Width = chatOpen ? new GridLength(1, GridUnitType.Star) : new GridLength(0);
        SummaryColumn.Width = !meeting || compact ? new GridLength(0) : new GridLength(1, GridUnitType.Star);
        ContentTabs.Visibility = compact ? Visibility.Visible : Visibility.Collapsed;
        TranscriptPanel.Visibility = meeting && (!compact || ContentTabs.SelectedIndex == 0) ? Visibility.Visible : Visibility.Collapsed;
        SummaryPanel.Visibility = meeting && (!compact || ContentTabs.SelectedIndex == 1) ? Visibility.Visible : Visibility.Collapsed;
        Grid.SetColumn(SummaryPanel, compact ? 0 : 1);
        Workspace.ColumnSpacing = meeting ? 16 : 0;
        MeetingControls.Visibility = meeting ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OpenCaptions(object sender, RoutedEventArgs args)
    {
        if (captions is null)
        {
            captions = new CaptionWindow(Model, () => (microphoneId, systemId));
            captions.Closed += (_, _) => captions = null;
        }
        captions.ShowControls(); captions.ApplyTheme(Root.RequestedTheme); captions.Activate();
    }

    // ── Window lifetime ─────────────────────────────────────────────────────

    private void RestoreFromTray()
    {
        if (closed) return;
        AppWindow.Show();
        if (AppWindow.Presenter is OverlappedPresenter presenter
            && presenter.State == OverlappedPresenterState.Minimized) presenter.Restore();
        Activate();
        WinUIEx.WindowExtensions.SetForegroundWindow(this);
    }

    private void ExitFromTray()
    {
        if (closing || closed) return;
        forceExit = true;
        RestoreFromTray();
        Close();
    }

    private async void Closing(AppWindow sender, AppWindowClosingEventArgs args)
    {
        Services.StartupMetrics.Record("closing_requested");
        if (closed) return;
        args.Cancel = true;
        if (closing) return;
        try
        {
            await lifetime.CloseAsync(Services.WindowLifetime.ShouldHide(Model.Configuration.CloseToTray,
                forceExit, verifyFile is not null, verifyStartup, verifyExit),
                () => { tray.Show(); tray.Update(Model.Status); AppWindow.Hide(); },
                async () =>
                {
                    contextClock.Stop(); recordClock.Stop(); contextRevision++;
                    StartButton.IsEnabled = false; ImportButton.IsEnabled = false;
                    Title = "言川 · 正在保存并退出…";
                    AppTitleDetail.Text = "正在保存并退出…";
                    await Model.Backend.DisposeAsync();
                    Services.StartupMetrics.Record("backend_closed");
                },
                () => { tray.Dispose(); captions?.Close(); Close(); });
        }
        catch (Exception error) { forceExit = false; RestoreFromTray(); Model.ShowError(error); }
    }

    private static ScrollViewer? FindScroll(DependencyObject parent)
    {
        if (parent is ScrollViewer scroll) return scroll;
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(parent); i++)
            if (FindScroll(VisualTreeHelper.GetChild(parent, i)) is { } child) return child;
        return null;
    }
}
