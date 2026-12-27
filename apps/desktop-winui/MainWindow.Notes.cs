using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.ViewModels;
using LiveCaptions.Desktop.Views;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace LiveCaptions.Desktop;

public sealed partial class MainWindow
{
    // ── Notes ───────────────────────────────────────────────────────────────

    private async Task RefreshSidebarNotes()
    {
        var revision = ++notesRevision;
        if (!Model.Connected || closing) return;
        try
        {
            var groups = await NotesViewModel.SidebarAsync(Model.Backend);
            if (revision != notesRevision || !Model.Connected || closing) return;
            var existing = NotesTree.RootNodes.ToDictionary(n => ((SidebarNote)n.Content).GroupId, n => n.IsExpanded);
            var selected = (NotesTree.SelectedNode?.Content as SidebarNote);
            NotesTree.RootNodes.Clear();
            foreach (var (group, notes) in groups)
            {
                var parent = new TreeViewNode
                {
                    Content = new SidebarNote(group.Id, null, group.Title),
                    IsExpanded = existing.TryGetValue(group.Id, out var expanded) ? expanded : true
                };
                foreach (var note in notes)
                    parent.Children.Add(new TreeViewNode { Content = new SidebarNote(group.Id, note.Id, note.Title) });
                NotesTree.RootNodes.Add(parent);
                if (selected?.GroupId == group.Id)
                    NotesTree.SelectedNode = selected.NoteId is null ? parent
                        : parent.Children.FirstOrDefault(n => ((SidebarNote)n.Content).NoteId == selected.NoteId);
            }
            NotesEmpty.Visibility = groups.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        }
        catch (Exception error)
        {
            if (revision == notesRevision && Model.Connected && !closing) Model.ShowError(error);
        }
    }
    private async Task ShowNotebook(string? groupId = null, string? noteId = null, bool createNote = false)
    {
        if (notesDialogOpen || !Model.Connected || closing) return;
        notesDialogOpen = true;
        try
        {
            await Run(() => NotesDialog.ShowAsync(Root.XamlRoot, Model.Backend, Model.MeetingId,
                groupId, noteId, createNote, (save, resume) =>
                {
                    lifetime.SaveNotesAsync = save;
                    lifetime.ResumeNotes = resume;
                }));
        }
        finally { lifetime.SaveNotesAsync = null; lifetime.ResumeNotes = null; notesDialogOpen = false; await RefreshSidebarNotes(); }
    }
    private async void OpenNotes(object sender, RoutedEventArgs args) => await ShowNotebook();
    private async void NewSidebarNote(object sender, RoutedEventArgs args) =>
        await ShowNotebook((NotesTree.SelectedNode?.Content as SidebarNote)?.GroupId, createNote: true);
    private async void OpenSidebarNote(TreeView sender, TreeViewItemInvokedEventArgs args)
    {
        if (args.InvokedItem is not TreeViewNode node || node.Content is not SidebarNote item) return;
        if (item.NoteId is null) { node.IsExpanded = !node.IsExpanded; return; }
        await ShowNotebook(item.GroupId, item.NoteId);
    }
    private async void AddAnswerToNotes(object sender, RoutedEventArgs args)
    {
        if (((Button)sender).Tag is not ChatMessage { CanAddToNotes: true } message) return;
        var meetingId = Model.MeetingId;
        await Run(async () =>
        {
            await NotesViewModel.AddAnswerAsync(Model.Backend, meetingId, message.RequestId);
            ShowNotice("已加入对应会议的笔记");
        });
    }
}
