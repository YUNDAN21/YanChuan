"""Report rendering checks against the documented artifact shapes."""

import json

import pytest
import render_report
from render_report import FIX_CHECKS, INPUTS, LIVE_CHECKS, load, main, render


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False), encoding="utf-8")
    return path


def checks_for(part, status="pass"):
    return {name: {"status": status, "elapsed_ms": 12.5} for name in LIVE_CHECKS[part]}


def make_example(directory):
    directory.mkdir(parents=True, exist_ok=True)
    args = ["--example", "--output", str(directory / "report.md")]

    def add(option, filename, value):
        args.extend(["--" + option, str(write_json(directory / filename, value))])

    add("matrix", "cpu.json", {"device": "cpu", "counts": {"exact_match": 49}})
    add("matrix-extra", "extra.json", {"exact_match": True})
    add("matrix", "gpu.json", {"device": "Vulkan1", "counts": {"exact_match": 4}})
    add(
        "fleurs",
        "fleurs.json",
        {
            "resolved_device": "Vulkan1",
            "sample_count": 165,
            "languages": {
                lang: {
                    "metric": "WER" if lang == "en" else "CER",
                    "error_rate": 0.12,
                    "python_q8_error_rate": 0.12,
                    "delta_percentage_points": 0.0,
                    "rtf": 0.04,
                    "clips": count,
                }
                for lang, count in (("zh", 56), ("en", 63), ("ja", 46))
            },
        },
    )
    for variant, size in (("python", 100 * 1024**2), ("rust", 75 * 1024**2)):
        add(
            "s43-" + variant,
            variant + "-setup.json",
            {
                "bytes": size,
                "payload_bytes": size * 2,
                "payload_files": size // 1024**2,
                "credentials_scan_passed": True,
                "models_included": False,
                "configuration_included": False,
            },
        )
    add(
        "s43-details",
        "details.json",
        {
            "components": [{"component": "fixture", "python_mib": 100, "rust_mib": 0}],
            "dependencies": {"images": 10, "imports": 20, "resolved": True},
            "audit_note": "fixture audit",
            "evidence": "fixture evidence",
        },
    )
    add(
        "portable",
        "portable.json",
        {"success": True, "backend_exit_code": 0, "remaining_processes": 0},
    )
    add(
        "d23",
        "d23.json",
        {"stages": [{"stage": "client", "passed": True, "seconds": 0, "log": "fake.log"}]},
    )
    add(
        "d23",
        "unload.json",
        {
            variant: {
                phase: {"private_working_set_mib": size, "commit_mib": size + 20}
                for phase, size in (("before", 100), ("after", 50))
            }
            for variant in ("python", "rust")
        },
    )
    add(
        "cpu-measurement",
        "measure-python-C1-1.json",
        {"case": "C1", "rtf": 0.5, "memory_bytes": {"after_warmup": {"private_usage": 1024**2}}},
    )
    add(
        "startup",
        "startup.json",
        {
            "format": 1,
            "comparison": [
                {
                    "variant": "Rust",
                    "scenario": "Startup",
                    "temperature": "warm",
                    "runs": 5,
                    "trace_ms": {"window_activated": {"median": 80.5, "n": 5}},
                    "resources": [
                        {
                            "phase": "idle",
                            "component": "backend",
                            "commit_bytes": {"run_medians": {"median": 2 * 1024**2}},
                        }
                    ],
                }
            ],
        },
    )
    add(
        "soak",
        "soak.json",
        {
            "status": "incomplete",
            "runs": [
                {
                    "variant": "rust",
                    "run": "fixture/meeting-01",
                    "steady_samples": 10,
                    "transcript": {"metric": "CER", "error_rate": 0.12},
                    "diagnostics": {"rtf_by_loop": [0.2, 0.21]},
                    "checks": {
                        "handles.increase": {"value": 0, "limit": 10, "passed": True},
                        "threads.increase": {"value": None, "limit": 0, "passed": None},
                    },
                }
            ],
        },
    )
    unit = {
        "name": "example",
        "source": {"files": 2, "lines": 100, "sloc": 85},
        "tests": {"files": 1, "lines": 25, "sloc": 20},
        "test_functions": 3,
    }
    add(
        "maintenance",
        "maintenance.json",
        {
            "scope": "static example",
            "rust": [unit],
            "python": [unit],
            "protocol": {
                "methods": {name: {"count": 51} for name in ("documented", "python", "rust")},
                "events": {name: {"count": 29} for name in ("documented", "python", "rust")},
            },
            "release": {
                "python": {"file_count": 4, "lines": 100},
                "rust": {"file_count": 5, "lines": 120},
            },
        },
    )
    add(
        "acceptance",
        "acceptance.json",
        {"cross_data": {"passed": True, "evidence": "synthetic matrix log"}},
    )
    add(
        "s5-fix",
        "winhttp.json",
        {
            "evidence": "synthetic handle regression log",
            "checks": {
                **{key: {"passed": True, "handle_growth": 0} for key in FIX_CHECKS},
                "tls_cancel": {
                    "passed": True,
                    "cancel_return_ms": 24,
                    "peer_close_seconds": 7,
                    "handle_growth": 15,
                },
            },
        },
    )
    add("s5-n2", "live-agent.json", {"mode": "live", "checks": checks_for("agent")})
    add("s5-n2", "live-http.json", {"mode": "live", "checks": checks_for("http")})
    gaps = directory / "gaps.md"
    gaps.write_text("### Synthetic gap\n\nFixture only.\n", encoding="utf-8")
    args.extend(["--gaps", str(gaps)])
    return args


def test_missing_inputs_mark_pending(tmp_path, monkeypatch):
    monkeypatch.setattr(render_report, "REPO", tmp_path)
    output = tmp_path / "empty.md"
    absent = tmp_path / "absent.json"
    assert main(["--matrix", str(absent), "--gaps", str(absent), "--output", str(output)]) == 0
    result = output.read_text("utf-8")
    assert "0 项通过，0 项未通过，7 项待测" in result
    assert "待测" in result
    assert "absent.json（待测）" in result
    assert all(f"## {n}." in result for n in range(1, 10))


def test_example_report_cli(tmp_path):
    args = make_example(tmp_path)
    assert main(args) == 0
    result = (tmp_path / "report.md").read_text("utf-8")
    assert "示例报告" in result
    assert "5 项通过，0 项未通过，2 项待测" in result
    assert "| cpu | 50 | 50 | 无 |" in result
    assert "| Vulkan1 | 4 | 4 | 无 |" in result
    assert "12.0000%" in result
    assert "-25.00%" in result
    assert "| fixture | 100 | 0 |" in result
    assert "fixture audit" in result
    assert "| Rust | Startup | warm | 5 | window_activated | 80.50 | 5 |" in result
    assert "| python | before | 100.00 | 120.00 | 待测 |" in result
    assert "| fixture/meeting-01 | handles.increase | 0 | 10 | 通过 |" in result
    assert "| fixture/meeting-01 | threads.increase | 待测 | 0 | 待测 |" in result
    assert "| methods | 51 | 51 | 51 |" in result
    assert "没有 2 小时连续运行数据" in result.split("## 5.")[1].split("## 6.")[0]
    assert "| S5-FIX WinHTTP 句柄回归 | 通过 |" in result
    assert "| TLS 握手取消（沙箱外） | 通过 | 24 | 7 | 15 |" in result
    assert "| S5-N2 真实抽检 | 通过 |" in result
    assert "| http.summary | 通过 | 12.500 |" in result
    assert "Synthetic gap" in result


def test_failure_and_incomplete_evidence():
    data = {
        "matrix": [{"device": "cpu", "counts": {"exact_match": 49, "different": 1}}],
        "soak": {"status": "failed", "runs": []},
        "acceptance": {
            "cross_data": {"passed": False, "evidence": "fixture failure"},
            "real_meeting": {"passed": True},
        },
    }
    result = render(data, {})
    assert "| CPU 严格对照 100% | 未通过 |" in result
    assert "| 2 小时 12x soak、启动及内存测量 | 已取消（用户裁决） |" in result
    assert "| 用户真实会议 | 待测 |" in result
    assert "| 交叉数据矩阵 | 未通过 |" in result


def test_latest_matrix_and_d23_stage():
    data = {
        "matrix": [
            {"device": "cpu", "counts": {"exact_match": 1}},
            {"device": "cpu", "counts": {"exact_match": 50}},
        ],
        "d23": [
            {"stages": [{"stage": "pcm", "passed": False}]},
            {"stages": [{"stage": "pcm", "passed": True}]},
        ],
    }
    result = render(data, {})
    assert "| cpu | 50 | 50 | 无 |" in result
    assert "| pcm | 通过 |" in result
    assert "D23 WAV/FLAC 对照：通过" in result


def test_inputs_are_named_in_report():
    result = render({}, {})
    for key in INPUTS:
        assert f"- {key}：待测" in result


@pytest.mark.parametrize("body", ["[1,2]", "not json"])
def test_invalid_input_is_error(tmp_path, body):
    path = tmp_path / "invalid.json"
    path.write_text(body, encoding="utf-8")
    with pytest.raises((TypeError, json.JSONDecodeError)):
        load(path)


def test_bom_json(tmp_path):
    path = tmp_path / "encoding.json"
    path.write_text('{"zero": 0}', encoding="utf-8-sig")
    assert load(path) == {"zero": 0}


def test_cancelled_measurements_cannot_block_verdict(tmp_path):
    args = make_example(tmp_path)
    write_json(tmp_path / "soak.json", {"status": "failed"})
    write_json(
        tmp_path / "acceptance.json",
        {
            **{
                key: {"passed": True, "evidence": "fixture"}
                for key in (
                    "cross_data",
                    "rust_tests",
                    "winui_python",
                    "winui_rust",
                    "real_meeting",
                )
            },
            "startup_memory": {"passed": False, "evidence": "legacy measurement"},
        },
    )
    assert main(args) == 0
    result = (tmp_path / "report.md").read_text("utf-8")
    assert "7 项通过，0 项未通过，0 项待测" in result
    assert "建议默认切换 Rust" in result
    assert "startup_memory" not in result


def test_live_defaults_and_explicit_reports(tmp_path, monkeypatch):
    monkeypatch.setattr(render_report, "REPO", tmp_path)
    directory = tmp_path / "work/rust/step5/live"
    output = tmp_path / "out.md"

    def live_run(name, mode, *parts):
        target = directory / ("run-" + name)
        target.mkdir(parents=True)
        return write_json(
            target / "report.json",
            {"mode": mode, "checks": {k: v for part in parts for k, v in part.items()}},
        )

    agent = live_run("1", "live", checks_for("agent"))
    live_run("2", "live", checks_for("http"))
    failed = live_run("3", "live", {"http.run": {"status": "fail"}})
    fake = live_run("4", "fake", checks_for("agent"), checks_for("http"))

    assert main(["--output", str(output)]) == 0
    result = output.read_text("utf-8")
    assert "| S5-N2 真实抽检 | 未通过 |" in result
    assert "| agent.agy.cancel | 通过 |" in result
    assert "| http.run | 未通过 |" in result
    assert "| http.chat | 待测 |" in result
    assert failed.relative_to(tmp_path).as_posix() in result

    assert main(["--output", str(output), "--s5-n2", str(agent), "--s5-n2", str(fake)]) == 0
    result = output.read_text("utf-8")
    assert "| S5-N2 真实抽检 | 待测 |" in result
    assert "| agent.agy.cancel | 通过 |" in result
    assert "| http.chat | 待测 |" in result
    assert "| http.run |" not in result


def test_winhttp_regression_failure_blocks_gate():
    data = {"s5_fix": {"checks": {"success_400": {"passed": False, "handle_growth": 400}}}}
    result = render(data, {})
    assert "| S5-FIX WinHTTP 句柄回归 | 未通过 |" in result
    assert "| 成功请求 400 次 | 未通过 | — | — | 400 |" in result
