using LiveCaptions.Desktop.Models;

namespace LiveCaptions.Desktop.ViewModels;

public static class SubtitleProjection
{
    public static bool SameUnit(TranslationUnit unit, TranslationResult result) =>
        result.Key == unit.Key && result.SourceText == unit.Text && result.Pending == unit.Pending
        && result.StartSeconds == unit.StartSeconds
        && (result.SourceLanguage is null || result.SourceLanguage == unit.SourceLanguage);

    public static TranslationResult? Matching(TranslationUnit unit, CaptionSettings settings,
        IReadOnlyDictionary<string, TranslationResult> results) =>
        results.TryGetValue(unit.Key, out var result) && SameUnit(unit, result)
        && result.TargetLanguage == settings.TargetLanguage ? result : null;

    public static (string Top, string Bottom) Compact(CaptionSettings settings,
        IReadOnlyList<TranslationUnit> units, IReadOnlyDictionary<string, TranslationResult> results)
    {
        if (settings.DisplayMode == "translated")
        {
            string? bottom = null;
            for (int index = units.Count - 1; index >= 0; index--)
            {
                var result = Matching(units[index], settings, results);
                if (result?.State != "ready") continue;
                if (bottom is not null) return (result.Text, bottom);
                bottom = result.Text;
            }
            return ("", bottom ?? (units.Count > 0 ? "翻译中…" : "译文将在这里显示"));
        }
        var current = units.LastOrDefault();
        return (current?.Text ?? "", current is null ? "字幕和译文将在这里显示"
            : Matching(current, settings, results)?.State == "ready"
                ? Matching(current, settings, results)!.Text : "翻译中…");
    }
}
