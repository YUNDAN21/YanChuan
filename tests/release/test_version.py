import re
from pathlib import Path

from livecaptions_meetings.http_transport import APPLICATION_VERSION, USER_AGENT

ROOT = Path(__file__).resolve().parents[2]


def test_backend_identity_matches_the_desktop_release_version():
    project = (ROOT / "apps/desktop-winui/LiveCaptions.csproj").read_text("utf-8")
    version = re.search(r"<Version>([^<]+)</Version>", project).group(1)
    assert APPLICATION_VERSION == version
    assert USER_AGENT == f"YanChuan/{version}"
