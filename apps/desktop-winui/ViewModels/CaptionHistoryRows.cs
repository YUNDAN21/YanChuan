using System.Collections.ObjectModel;
using System.ComponentModel;
using LiveCaptions.Desktop.Models;

namespace LiveCaptions.Desktop.ViewModels;

public sealed record CaptionRow(string Key, string Time, string Text, bool Pending, string SourceKey,
    int SourceOffset, string Translation = "");

/// <summary>Keep the XAML item and its COM wrapper while the pending text changes.</summary>
public sealed class CaptionDisplayRow(CaptionRow value) : INotifyPropertyChanged
{
    private static readonly Dictionary<string, PropertyChangedEventArgs> Changes =
        new[] { nameof(Key), nameof(Time), nameof(Text), nameof(Pending), nameof(SourceKey), nameof(SourceOffset), nameof(Translation) }
        .ToDictionary(name => name, name => new PropertyChangedEventArgs(name));
    public CaptionRow Value { get; private set; } = value;
    public string Key => Value.Key;
    public string Time => Value.Time;
    public string Text => Value.Text;
    public bool Pending => Value.Pending;
    public string SourceKey => Value.SourceKey;
    public int SourceOffset => Value.SourceOffset;
    public string Translation => Value.Translation;
    public event PropertyChangedEventHandler? PropertyChanged;

    public void Update(CaptionRow next)
    {
        var previous = Value;
        if (previous == next) return;
        Value = next;
        void Notify(string name) => PropertyChanged?.Invoke(this, Changes[name]);
        if (previous.Key != next.Key) Notify(nameof(Key));
        if (previous.Time != next.Time) Notify(nameof(Time));
        if (previous.Text != next.Text) Notify(nameof(Text));
        if (previous.Pending != next.Pending) Notify(nameof(Pending));
        if (previous.SourceKey != next.SourceKey) Notify(nameof(SourceKey));
        if (previous.SourceOffset != next.SourceOffset) Notify(nameof(SourceOffset));
        if (previous.Translation != next.Translation) Notify(nameof(Translation));
    }
}

/// <summary>Retain confirmed layout and replace only the changing tail of caption history.</summary>
public sealed class CaptionHistoryRows
{
    public ObservableCollection<CaptionDisplayRow> Rows { get; } = [];
    private int confirmedCount, confirmedRows, revision;
    private CaptionEntry? lastConfirmed;
    private readonly List<(TranslationUnit Unit, TranslationResult? Result)> translated = [];
    private string translationMode = "", translationLanguage = "";

    public void Invalidate()
    {
        revision++;
        confirmedCount = confirmedRows = 0;
        lastConfirmed = null;
        translated.Clear();
    }

    public static List<CaptionEntry> Tail(IReadOnlyList<CaptionEntry> source, CaptionEntry? pending)
    {
        var result = new List<CaptionEntry>(3);
        for (int index = Math.Max(0, source.Count - 2); index < source.Count; index++) result.Add(source[index]);
        if (pending is not null) result.Add(pending);
        return result;
    }

    public async Task<List<CaptionRow>?> CompactAsync(IReadOnlyList<CaptionEntry> source, CaptionEntry? pending,
        Func<CaptionEntry, Task<List<string>>> split)
    {
        var version = revision;
        var output = new List<CaptionRow>();
        foreach (var entry in Tail(source, pending))
        {
            var lines = await split(entry);
            if (version != revision) return null;
            Append(output, entry, lines);
        }
        return output;
    }

    public async Task<bool> UpdateAsync(IReadOnlyList<CaptionEntry> source, CaptionEntry? pending,
        Func<CaptionEntry, Task<List<string>>> split)
    {
        if (source.Count < confirmedCount || confirmedCount > 0
            && !ReferenceEquals(source[confirmedCount - 1], lastConfirmed)) Invalidate();
        var version = revision;
        var count = source.Count;
        var last = count > 0 ? source[count - 1] : null;
        var tail = new List<CaptionRow>();
        for (int index = confirmedCount; index < count; index++)
        {
            var entry = source[index];
            var lines = await split(entry);
            // A reset or resize can arrive while the splitter is in flight.
            if (version != revision || index >= source.Count || !ReferenceEquals(source[index], entry)) return false;
            Append(tail, entry, lines);
        }
        var newConfirmedRows = confirmedRows + tail.Count;
        if (pending is not null) Append(tail, pending, await split(pending));
        if (version != revision || source.Count < count
            || count > 0 && !ReferenceEquals(source[count - 1], last))
            return false;
        for (int index = 0; index < tail.Count; index++)
        {
            var position = confirmedRows + index;
            if (position < Rows.Count) Rows[position].Update(tail[index]);
            else Rows.Add(new CaptionDisplayRow(tail[index]));
        }
        while (Rows.Count > confirmedRows + tail.Count) Rows.RemoveAt(Rows.Count - 1);
        confirmedCount = count;
        confirmedRows = newConfirmedRows;
        lastConfirmed = count > 0 ? source[count - 1] : null;
        return true;
    }

    public static void Append(List<CaptionRow> output, CaptionEntry entry, List<string> lines)
    {
        int offset = 0;
        for (int index = 0; index < lines.Count; index++)
        {
            var start = entry.Text.IndexOf(lines[index], offset, StringComparison.Ordinal);
            if (start < 0) start = offset;
            output.Add(new CaptionRow($"{entry.Key}:{start}", index == 0 ? TranscriptEntry.Format(entry.StartSeconds) : "",
                lines[index], entry.Pending, entry.Key, start));
            offset = start + lines[index].Length;
        }
    }

    public void UpdateTranslations(CaptionSettings settings, IReadOnlyList<TranslationUnit> units,
        IReadOnlyDictionary<string, TranslationResult> results)
    {
        if (translationMode != settings.DisplayMode || translationLanguage != settings.TargetLanguage)
            translated.Clear();
        translationMode = settings.DisplayMode; translationLanguage = settings.TargetLanguage;
        var only = settings.DisplayMode == "translated";
        for (int index = 0; index < units.Count; index++)
        {
            var unit = units[index];
            var result = SubtitleProjection.Matching(unit, settings, results);
            if (index < translated.Count && translated[index] == (unit, result)) continue;
            var text = result?.State == "ready" ? result.Text
                : result?.State == "error" ? "翻译失败" : result?.State == "skipped" ? "未翻译" : "翻译中…";
            var row = new CaptionRow(unit.Key, TranscriptEntry.Format(unit.StartSeconds),
                only ? text : unit.Text, unit.Pending, unit.Key, 0, only ? "" : text);
            if (index < Rows.Count) Rows[index].Update(row);
            else Rows.Add(new CaptionDisplayRow(row));
            if (index < translated.Count) translated[index] = (unit, result);
            else translated.Add((unit, result));
        }
        while (Rows.Count > units.Count) Rows.RemoveAt(Rows.Count - 1);
        if (translated.Count > units.Count) translated.RemoveRange(units.Count, translated.Count - units.Count);
    }
}

/// <summary>Recent split results only; projected history owns its visible text independently.</summary>
public sealed class CaptionSplitCache
{
    private const int Capacity = 256, CharacterLimit = 128 * 1024;
    private readonly Dictionary<(string Key, string Text), List<string>> values = [];
    private readonly Queue<(string Key, string Text)> order = [];
    private int characters;
    public int Count => values.Count;

    public bool TryGetValue(CaptionEntry entry, out List<string> lines) =>
        values.TryGetValue((entry.Key, entry.Text), out lines!);

    public void Add(CaptionEntry entry, List<string> lines)
    {
        var key = (entry.Key, entry.Text);
        if (values.ContainsKey(key)) return;
        var size = entry.Key.Length + entry.Text.Length + lines.Sum(line => line.Length);
        if (size > CharacterLimit) return;
        while (order.Count >= Capacity || characters + size > CharacterLimit)
        {
            var oldest = order.Dequeue();
            var removed = values[oldest];
            characters -= oldest.Key.Length + oldest.Text.Length + removed.Sum(line => line.Length);
            values.Remove(oldest);
        }
        values.Add(key, lines); order.Enqueue(key); characters += size;
    }

    public void Clear() { values.Clear(); order.Clear(); characters = 0; }
}
