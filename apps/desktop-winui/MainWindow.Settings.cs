using System.Diagnostics;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.Views;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Schedule, theme and settings ────────────────────────────────────────

    private async void ScheduleChanged(object sender, RoutedEventArgs args) => await SaveSchedule();
    private async void IntervalChanged(NumberBox sender, NumberBoxValueChangedEventArgs args) => await SaveSchedule();
    private async Task SaveSchedule()
    {
        if (updating || !Model.Connected || !double.IsFinite(Interval.Value)) return;
        await Run(async () => await Model.Backend.CallAsync("schedule.set",
            new { minutes = (int)Math.Round(Interval.Value), automatic = Automatic.IsChecked == true }));
    }

    private void ApplyTheme()
    {
        var dark = Model.Configuration.Appearance == "dark";
        Root.RequestedTheme = dark ? ElementTheme.Dark : ElementTheme.Light;
        ThemeIcon.Glyph = dark ? "\uE706" : "\uE708";
        IconActions.Describe(ThemeButton, dark ? "切换浅色模式" : "切换深色模式");
        Services.WindowChrome.ApplyCaptionButtons(AppWindow, Root.RequestedTheme);
        captions?.ApplyTheme(Root.RequestedTheme);
    }

    private async void ToggleTheme(object sender, RoutedEventArgs args) =>
        await SetAppearance(Model.Configuration.Appearance == "dark" ? "light" : "dark");

    private async void ThemeOptionClicked(object sender, RoutedEventArgs args)
    {
        var mode = (string)((FrameworkElement)sender).Tag;
        SyncThemeOptions(); // ToggleButtons flip themselves; the saved configuration decides which is on.
        if (mode != Model.Configuration.Appearance) await SetAppearance(mode);
    }

    private async Task SetAppearance(string mode)
    {
        if (changingTheme || !Model.Connected) return;
        changingTheme = true;
        ThemeButton.IsEnabled = ThemeLightOption.IsEnabled = ThemeDarkOption.IsEnabled = false;
        try { await Run(async () => await Model.Backend.CallAsync("appearance.set", new { mode })); }
        finally
        {
            changingTheme = false;
            ThemeButton.IsEnabled = ThemeLightOption.IsEnabled = ThemeDarkOption.IsEnabled = Model.Connected;
            SyncThemeOptions();
        }
    }

    private void SyncThemeOptions()
    {
        var dark = Model.Configuration.Appearance == "dark";
        ThemeLightOption.IsChecked = !dark;
        ThemeDarkOption.IsChecked = dark;
    }

    private void RefreshSettings()
    {
        SyncThemeOptions();
        var wasUpdating = updating;
        updating = true;
        TrayToggle.IsOn = Model.Configuration.CloseToTray;
        updating = wasUpdating;
        var profiles = Model.Configuration.ApiProfiles;
        var profile = profiles.FirstOrDefault(p => p.Id == Model.Configuration.SelectedApiProfile);
        ProfileSummary.Text = profile is null ? "尚未配置"
            : $"当前：{profile.Name}"
              + (profile.Model.Length > 0 ? $" · {profile.Model}" : profile.UsesLocalAgent ? " · 默认模型" : "")
              + $" · 共 {profiles.Count} 个配置";
        var templates = Model.Configuration.PromptTemplates;
        var template = templates.FirstOrDefault(t => t.Id == Model.Configuration.SelectedPromptTemplate);
        TemplateSummary.Text = template is null ? $"共 {templates.Count} 个模板"
            : $"当前：{template.Name} · 共 {templates.Count} 个模板";
    }

    private void SettingsCategoryChanged(object sender, SelectionChangedEventArgs args)
    {
        var category = (SettingsNav.SelectedItem as ListViewItem)?.Tag as string ?? "appearance";
        SettingsAppearance.Visibility = category == "appearance" ? Visibility.Visible : Visibility.Collapsed;
        SettingsAudio.Visibility = category == "audio" ? Visibility.Visible : Visibility.Collapsed;
        SettingsModels.Visibility = category == "models" ? Visibility.Visible : Visibility.Collapsed;
        SettingsAi.Visibility = category == "ai" ? Visibility.Visible : Visibility.Collapsed;
        SettingsTemplates.Visibility = category == "templates" ? Visibility.Visible : Visibility.Collapsed;
        SettingsDiagnostics.Visibility = category == "diagnostics" ? Visibility.Visible : Visibility.Collapsed;
        if (category == "audio" && Model.Connected) _ = Run(Model.RefreshDevicesAsync);
    }

    private async void TrayToggled(object sender, RoutedEventArgs args)
    {
        if (updating || !Model.Connected) return;
        var on = TrayToggle.IsOn;
        if (on == Model.Configuration.CloseToTray) return;
        await Run(async () =>
        {
            if (on) tray.Show();
            try { await Model.Backend.CallAsync("window.configure", new { close_to_tray = on }); }
            catch { if (!Model.Configuration.CloseToTray) tray.Dispose(); throw; }
            if (!on) tray.Dispose();
        });
        RefreshSettings();
    }

    private async void RefreshDevices(object sender, RoutedEventArgs args) => await Run(Model.RefreshDevicesAsync);

    private void PopulateDevicePickers()
    {
        updatingDevices = true;
        try
        {
            Fill(MicrophonePicker, "microphone", microphoneId);
            Fill(SystemPicker, "system", systemId);
            // A device that disappeared falls back to the system default, matching what the picker shows.
            microphoneId = DeviceId(MicrophonePicker); systemId = DeviceId(SystemPicker);
        }
        finally { updatingDevices = false; }

        void Fill(ComboBox box, string kind, string? selected)
        {
            var items = new List<DeviceInfo> { new("", "跟随系统默认设备", kind) };
            items.AddRange(Model.Devices.Where(device => device.Kind == kind));
            box.ItemsSource = items;
            box.SelectedItem = items.FirstOrDefault(device => device.Id == (selected ?? "")) ?? items[0];
        }
    }

    private static string? DeviceId(ComboBox box) => box.SelectedItem is DeviceInfo { Id.Length: > 0 } device ? device.Id : null;

    private void DeviceChanged(object sender, SelectionChangedEventArgs args)
    {
        if (updatingDevices) return;
        microphoneId = DeviceId(MicrophonePicker); systemId = DeviceId(SystemPicker);
    }

    private void EditProfiles(object sender, RoutedEventArgs args)
    {
        if (!Model.Connected) return;
        var editor = new ApiProfilesView(Model.Configuration, Model.Backend);
        editor.Finished += () =>
        {
            if (ReferenceEquals(ProfilesPanel.Content, editor)) FinishProfileEdit();
        };
        ProfilesPanel.Content = editor;
        ShowView("profiles");
    }

    private void FinishProfileEdit()
    {
        ShowView("settings");
        EditProfilesButton.Focus(FocusState.Programmatic);
    }

    private async void ManageModels(object sender, RoutedEventArgs args) =>
        await Run(() => ModelManagementDialog.ShowAsync(this, Root, Model));
    private async void EditTemplates(object sender, RoutedEventArgs args) =>
        await Run(() => ConfigurationDialogs.TemplatesAsync(Root.XamlRoot, Model.Configuration, Model.Backend));

    private void OpenBackendLog(object sender, RoutedEventArgs args)
    {
        var path = Services.ApplicationPaths.BackendLogPath(root);
        try
        {
            if (!File.Exists(path)) throw new IOException("启动本地后端后会生成诊断日志。");
            Process.Start(new ProcessStartInfo(path) { UseShellExecute = true });
        }
        catch (Exception error) { Model.ShowError(error); }
    }
    private async void Reconnect(object sender, RoutedEventArgs args) => await Run(Model.ConnectAsync);
}
