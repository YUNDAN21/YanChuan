namespace LiveCaptions.Desktop.ViewModels;

/// <summary>Merge presentation invalidations until the next display frame.</summary>
public sealed class RenderInvalidation(Action<Action> enqueue, Action render) : IDisposable
{
    private bool queued, disposed;
    public void Request()
    {
        if (queued || disposed) return;
        queued = true;
        enqueue(Run);
    }
    private void Run()
    {
        queued = false;
        if (!disposed) render();
    }
    public void Dispose() => disposed = true;
}
