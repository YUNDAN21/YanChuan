import json
import re
from pathlib import Path
from xml.etree import ElementTree

import pytest
from livecaptions_meetings.http_transport import APPLICATION_VERSION, USER_AGENT

ROOT = Path(__file__).resolve().parents[2]
RUST = ROOT / "rust"


@pytest.fixture
def desktop_version():
    project = ElementTree.parse(ROOT / "apps/desktop-winui/LiveCaptions.csproj")
    version = project.findtext("./PropertyGroup/Version")
    assert version, "Missing WinUI release version"
    return version


def test_backend_identity_matches_the_desktop_release_version(desktop_version):
    assert APPLICATION_VERSION == desktop_version
    assert USER_AGENT == f"YanChuan/{desktop_version}"


def test_rust_user_agent_matches_the_desktop_release_version(desktop_version):
    transport = (RUST / "crates/lc-meetings/src/http_transport.rs").read_text("utf-8")
    user_agent = re.search(
        r'^pub const USER_AGENT:\s*&str\s*=\s*"([^"]+)";', transport, re.MULTILINE
    )
    assert user_agent is not None, "Missing Rust USER_AGENT literal"
    assert user_agent[1] == f"YanChuan/{desktop_version}"


@pytest.mark.parametrize(
    ("source", "pattern"),
    [
        ("crates/lc-service/tests/translation_protocols.rs", r'"user-agent: yanchuan/([^"\s]+)"'),
        ("tools/step3_compare/fake_http.py", r'"User-Agent":\s*"YanChuan/([^"\s]+)"'),
    ],
)
def test_rust_user_agent_fixtures_match_desktop_version(desktop_version, source, pattern):
    user_agent = re.search(pattern, (RUST / source).read_text("utf-8"))
    assert user_agent is not None, f"Missing User-Agent expectation in {source}"
    assert user_agent[1] == desktop_version


def test_rust_agent_fixture_matches_the_desktop_release_version(desktop_version):
    fixture = RUST / "crates/lc-meetings/tests/fixtures/step3/local_agent.json"
    cases = json.loads(fixture.read_text("utf-8"))["cases"]
    initializations = []
    for case in cases:
        if case["settings"]["agent"] != "codex":
            continue
        frame = json.loads(case["request_frames"][0])
        assert frame["method"] == "initialize", case["id"]
        initializations.append(frame["params"]["clientInfo"]["version"])
    assert initializations and set(initializations) == {desktop_version}
