from io import BytesIO
from types import SimpleNamespace

import pytest
from livecaptions_meetings import model_catalog as catalog


def test_final_model_page_cannot_exceed_deadline(monkeypatch):
    now = [0]

    class Slow(BytesIO):
        def read1(self, n):
            now[0] += 41
            return super().read1(n)

    monkeypatch.setattr(catalog, "monotonic", lambda: now[0])
    monkeypatch.setattr(
        catalog,
        "provider_opener",
        lambda: SimpleNamespace(open=lambda *a, **kw: Slow(b'{"data":[]}')),
    )
    with pytest.raises(catalog.ModelCatalogError, match="超时"):
        catalog.list_api_models(catalog.ModelCatalogSettings("https://example.invalid/v1", ""))
