import json
import tomllib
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


def test_tauri_and_rust_release_versions():
    app = ROOT / "apps/desktop-tauri"
    version = tomllib.loads((RUST / "Cargo.toml").read_text("utf-8"))["workspace"]["package"][
        "version"
    ]
    for manifest in ("package.json", "package-lock.json", "src-tauri/tauri.conf.json"):
        assert json.loads((app / manifest).read_text("utf-8"))["version"] == version
    manifest = tomllib.loads((app / "src-tauri/Cargo.toml").read_text("utf-8"))
    assert manifest["package"]["version"] == version
    for path in (RUST / "Cargo.lock", app / "src-tauri/Cargo.lock"):
        packages = tomllib.loads(path.read_text("utf-8"))["package"]
        local = [item for item in packages if "source" not in item]
        assert local and all(item["version"] == version for item in local)


def test_rust_user_agent_matches_workspace_version():
    manifest = tomllib.loads((RUST / "crates/lc-meetings/Cargo.toml").read_text("utf-8"))
    assert manifest["package"]["version"]["workspace"]
    transport = (RUST / "crates/lc-meetings/src/http_transport.rs").read_text("utf-8")
    assert (
        'pub const USER_AGENT: &str = concat!("YanChuan/", env!("CARGO_PKG_VERSION"));' in transport
    )


def test_rust_user_agent_fixtures_match_desktop_version(desktop_version):
    rust = (RUST / "crates/lc-service/tests/translation_protocols.rs").read_text("utf-8")
    assert 'concat!("user-agent: yanchuan/", env!("CARGO_PKG_VERSION"))' in rust
    fixture = (RUST / "tools/step3_compare/fake_http.py").read_text("utf-8")
    assert f'"YanChuan/{desktop_version}"' in fixture
    assert 'f"YanChuan/{RUST_VERSION}"' in fixture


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
