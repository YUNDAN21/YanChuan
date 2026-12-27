using System.Collections;
using LiveCaptions.Desktop.Models;
using LiveCaptions.Desktop.ViewModels;

static class CaptionHistoryChecks
{
    private static void Check(bool value, string message)
    { if (!value) throw new Exception(message); }

    public static async Task RunAsync()
    {
        var history = new CaptionHistoryRows();
        var source = new List<CaptionEntry> { new("a", " 同一行。同一行。 ", 5) };
        var calls = 0;
        Task<List<string>> Split(CaptionEntry entry)
        {
            calls++;
            return Task.FromResult(entry.Text.Trim().Split('。', StringSplitOptions.RemoveEmptyEntries)
                .Select(text => text + "。").ToList());
        }
        var pending = new CaptionEntry("p", "尾句。", 8, true);
        await history.UpdateAsync(source, pending, Split);
        var first = history.Rows[0];
        Check(first.SourceOffset == 1 && history.Rows[1].SourceOffset == 5
            && first.Time == "00:00:05" && history.Rows[1].Time == "", "Repeated lines or timestamps changed");
        Check(history.Rows[^1].Pending, "Pending flag lost");
        var pendingRow = history.Rows[^1];
        var collectionChanges = 0;
        history.Rows.CollectionChanged += (_, _) => collectionChanges++;
        var properties = new List<string?>();
        pendingRow.PropertyChanged += (_, change) => properties.Add(change.PropertyName);
        await history.UpdateAsync(source, pending with { Text = "修订。" }, Split);
        Check(calls == 3 && ReferenceEquals(first, history.Rows[0]), "Pending update rebuilt confirmed history");
        Check(ReferenceEquals(pendingRow, history.Rows[^1]) && collectionChanges == 0 && properties.SequenceEqual(["Text"]),
            "Pending text recreated its XAML item or sent unrelated property notifications");
        source.Add(pending with { Pending = false });
        await history.UpdateAsync(source, null, Split);
        Check(!history.Rows[^1].Pending && history.Rows[^1].Text == "尾句。", "Confirmation did not replace pending tail");
        var expected = new List<CaptionRow>();
        foreach (var entry in source) CaptionHistoryRows.Append(expected, entry, await Split(entry));
        Check(history.Rows.Select(row => row.Value).SequenceEqual(expected), "Incremental history differs from full projection");
        history.Invalidate();
        await history.UpdateAsync(source, null, entry => Task.FromResult(new List<string> { entry.Text.Trim() }));
        Check(history.Rows.Count == 2, "Reflow did not replace old line boundaries");
        source.Clear(); source.Add(new("reset", "新场。", 0));
        await history.UpdateAsync(source, null, Split);
        Check(history.Rows.Count == 1 && history.Rows[0].SourceKey == "reset", "Same-size reset retained old history");

        var delayed = new TaskCompletionSource<List<string>>();
        source.Add(new("wait", "等待。", 1));
        var updating = history.UpdateAsync(source, null, _ => delayed.Task);
        history.Invalidate(); source.Clear();
        delayed.SetResult(["等待。"]);
        Check(!await updating, "An old split survived a reset or resize");
        var gate = new TaskCompletionSource<List<string>>();
        var compact = history.CompactAsync([new("old", "旧场", 0)], null, _ => gate.Task);
        history.Invalidate();
        gate.SetResult(["旧场"]);
        Check(await compact is null, "An old compact split survived a reset or resize");
        await history.UpdateAsync(source, null, Split);
        Check(history.Rows.Count == 0, "Reset left rows behind");
        source.Add(new("one", "一。", 1));
        await history.UpdateAsync(source, null, Split);
        var pendingSplit = new TaskCompletionSource<List<string>>();
        updating = history.UpdateAsync(source, pending, _ => pendingSplit.Task);
        source[0] = new("replaced", "新。", 1);
        pendingSplit.SetResult(["尾句。"]);
        Check(!await updating, "Snapshot replacement while awaiting pending was applied");
        await history.UpdateAsync(source, null, Split);
        Check(history.Rows.Single().SourceKey == "replaced", "Snapshot did not recover after stale split");

        var tail = CaptionHistoryRows.Tail(new IndexedHistory(100_000), pending);
        Check(tail.Count == 3 && tail[0].Key == "99998" && tail[1].Key == "99999" && tail[2] == pending,
            "Compact source copied or reordered the meeting");
        Check(CaptionHistoryRows.Tail([], null).Count == 0, "Empty compact history changed");
        var cache = new CaptionSplitCache();
        var original = new CaptionEntry("first", "原文", 0);
        cache.Add(original, ["原文"]);
        for (int i = 0; i < 4000; i++) cache.Add(new(i.ToString(), "字", i), ["字"]);
        Check(cache.Count == 256 && !cache.TryGetValue(original, out _), "Split cache is unbounded");
        var last = new CaptionEntry("3999", "字", 0);
        Check(cache.TryGetValue(last, out var lines) && lines.SequenceEqual(["字"]), "Recent split was evicted");
        Check(!cache.TryGetValue(last with { Text = "修订" }, out _), "Revised text reused an old split");
        cache.Clear();
        for (int i = 0; i < 100; i++) cache.Add(new(i.ToString(), new string('字', 4000), i), [new string('字', 4000)]);
        Check(cache.Count <= 16, "Split cache ignores text size");
        cache.Add(new("huge", new string('字', 128 * 1024), 0), ["字"]);
        Check(!cache.TryGetValue(new("huge", new string('字', 128 * 1024), 0), out _), "Oversized entry entered cache");
        cache.Clear(); Check(cache.Count == 0, "Cache invalidation failed");
        CheckTranslations();
        CheckFrameCoalescing();
        var displayed = new CaptionDisplayRow(new("k", "t", "text", true, "s", 3, "translation"));
        var changes = new List<string?>();
        displayed.PropertyChanged += (_, change) => changes.Add(change.PropertyName);
        displayed.Update(new("k2", "t2", "text2", false, "s2", 4, "translation2"));
        Check(changes.SequenceEqual(["Key", "Time", "Text", "Pending", "SourceKey", "SourceOffset", "Translation"])
            && displayed.Text == "text2" && displayed.Translation == "translation2", "Row updates omitted a bound property");
        displayed.Update(displayed.Value);
        Check(changes.Count == 7, "An identical row notified XAML again");
        Console.WriteLine("PASS: incremental caption history, stale split rejection, bounded cache and compact tail");
    }

    private static void CheckFrameCoalescing()
    {
        var frames = new Queue<Action>();
        var latest = 0; var shown = 0; var renders = 0;
        using var invalidation = new RenderInvalidation(frames.Enqueue, () => { renders++; shown = latest; });
        for (int i = 0; i < 10000; i++) { latest = i; invalidation.Request(); }
        Check(frames.Count == 1 && renders == 0, "Events rendered before a display frame or queued duplicate frames");
        frames.Dequeue()();
        Check(renders == 1 && shown == 9999, "Frame did not render the latest state");
        invalidation.Request(); frames.Dequeue()();
        Check(renders == 2, "Invalidation did not recover after a frame");
        invalidation.Request(); invalidation.Dispose(); frames.Dequeue()(); invalidation.Request();
        Check(renders == 2 && frames.Count == 0, "Closed caption window retained rendering work");
        RenderInvalidation? nested = null;
        nested = new(frames.Enqueue, () => nested!.Request());
        nested.Request(); frames.Dequeue()();
        Check(frames.Count == 1, "Invalidation during rendering did not schedule a following frame");
        nested.Dispose(); frames.Dequeue()();
    }

    private static void CheckTranslations()
    {
        var units = Enumerable.Range(0, 5000).Select(i => new TranslationUnit(i.ToString(), "原文", i, "zh", false)).ToList();
        var results = units.ToDictionary(unit => unit.Key, unit => new TranslationResult(unit.Key, unit.Text,
            "译文" + unit.Key, "en", unit.StartSeconds, false, "ready", "", 0));
        var settings = new CaptionSettings { DisplayMode = "translated", TargetLanguage = "en" };
        results["4999"] = results["4999"] with { SourceText = "已修订" };
        results["4998"] = results["4998"] with { State = "error" };
        Check(SubtitleProjection.Compact(settings, units, results) == ("译文4996", "译文4997"),
            "Translated tail changed matching, error filtering or ordering");
        settings.DisplayMode = "bilingual";
        Check(SubtitleProjection.Compact(settings, units, results) == ("原文", "翻译中…"), "Bilingual pending text changed");
        var history = new CaptionHistoryRows();
        history.UpdateTranslations(settings, units, results);
        var first = history.Rows[0];
        results["2"] = results["2"] with { State = "skipped" };
        history.UpdateTranslations(settings, units, results);
        Check(ReferenceEquals(first, history.Rows[0]) && history.Rows[2].Translation == "未翻译",
            "Translation update rebuilt unrelated rows or changed skipped text");
        Check(history.Rows[4998].Translation == "翻译失败" && history.Rows[4999].Translation == "翻译中…",
            "Expanded translation state text changed");
        units.RemoveAt(4999);
        units.Add(new("pending", "新句", 5000, "zh", true));
        history.UpdateTranslations(settings, units, results);
        Check(history.Rows[^1].Pending && history.Rows[^1].Text == "新句", "Pending unit replacement was lost");
        settings.DisplayMode = "translated";
        history.UpdateTranslations(settings, units, results);
        Check(history.Rows[0].Text == "译文0" && history.Rows[0].Translation == ""
            && history.Rows[^1].Text == "翻译中…", "Translated-only history changed");
        settings.TargetLanguage = "ja";
        history.UpdateTranslations(settings, units, results);
        Check(history.Rows[0].Text == "翻译中…", "Language switch retained an old translation");
        history.Invalidate(); units.Clear();
        history.UpdateTranslations(settings, units, results);
        Check(history.Rows.Count == 0, "Translation reset retained history");
    }

    private sealed class IndexedHistory(int count) : IReadOnlyList<CaptionEntry>
    {
        public int Count => count;
        public CaptionEntry this[int index] => new(index.ToString(), "正文", index);
        public IEnumerator<CaptionEntry> GetEnumerator() => throw new Exception("History was enumerated in compact mode");
        IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();
    }
}
