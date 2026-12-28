using System.Text;
using Markdig.Syntax;
using Markdig.Syntax.Inlines;
using Markdig;

namespace LiveCaptions.Desktop.Rendering;

/// <summary>Presentation-only parsing. Never evaluates HTML or fetches resources.</summary>
public static class MarkdownDocument
{
    private static readonly MarkdownPipeline Pipeline = new MarkdownPipelineBuilder()
        .UsePipeTables().UseEmphasisExtras().UseTaskLists().UseMathematics().Build();

    public static Markdig.Syntax.MarkdownDocument Parse(string? text) =>
        Markdown.Parse(NormalizeMathDelimiters(text ?? ""), Pipeline);

    // AI APIs also emit \( \) and \[ \]; Markdig's math extension uses $ and $$.
    // Leave code fences, inline code, escaped slashes and unclosed delimiters alone.
    public static string NormalizeMathDelimiters(string text)
    {
        var result = new StringBuilder(text.Length);
        // Markdig supplies source spans for indented blocks, nested fences and exact inline runs.
        var code = Markdown.Parse(text, Pipeline).Descendants()
            .Where(node => node is CodeBlock or CodeInline)
            .Select(node => node.Span).OrderBy(span => span.Start).ToArray();
        var next = 0;
        for (var index = 0; index < text.Length;)
        {
            while (next < code.Length && code[next].End < index) next++;
            var boundary = next < code.Length ? code[next].Start : text.Length;
            if (index >= boundary)
            {
                var end = Math.Min(text.Length, code[next++].End + 1);
                result.Append(text, index, end - index);
                index = end;
                continue;
            }
            if (text[index] == '\\' && index + 1 < text.Length)
            {
                if (text[index + 1] == '\\')
                { result.Append(@"\\"); index += 2; continue; }
                if (text[index + 1] is '(' or '[')
                {
                    bool display = text[index + 1] == '[';
                    var ending = display ? @"\]" : @"\)";
                    int close = text.IndexOf(ending, index + 2, StringComparison.Ordinal);
                    if (close >= 0 && close < boundary)
                    {
                        var content = text[(index + 2)..close].Trim();
                        result.Append(display ? "\n$$\n" : "$").Append(content).Append(display ? "\n$$\n" : "$");
                        index = close + 2; continue;
                    }
                }
            }
            result.Append(text[index++]);
        }
        return result.ToString();
    }
}
