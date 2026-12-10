"""Render a Step 5 report from explicitly selected experiment summaries."""

import argparse
import json
import math
import statistics
from collections import Counter, defaultdict
from pathlib import Path

PENDING = "待测"
PASS = "通过"
FAIL = "未通过"
CANCELLED = "已取消（用户裁决）"
REPO = Path(__file__).resolve().parents[3]
FIX_CHECKS = {
    "tls_cancel": "TLS 握手取消（沙箱外）",
    "http_cancel": "普通 HTTP 取消",
    "success_200": "成功请求 200 次",
    "success_400": "成功请求 400 次",
}
LIVE_CHECKS = {
    "agent": (
        "agent.codex.version",
        "agent.codex.catalog",
        "agent.agy.version",
        "agent.agy.catalog",
        "agent.file",
        "agent.codex.chat",
        "agent.agy.chat",
        "agent.codex.summary",
        "agent.agy.cancel",
    ),
    "http": (
        "http.models",
        "http.file",
        "http.summary",
        "http.chat",
        "http.translation",
        "http.resources_before",
        "http.cancel_50ms",
        "http.cancel_150ms",
        "http.cancel_400ms",
        "http.cancel_1000ms",
        "http.resources_after",
    ),
}
LIVE_STATUS = {"pass": True, "fail": False}
MIB = 1024**2
STAGES = (
    "window_activated",
    "backend_ready",
    "meetings_ready",
    "first_caption",
    "first_caption_after_start",
)
INPUTS = (
    "fleurs",
    "matrix",
    "matrix_extra",
    "cpu_measurement",
    "d23",
    "s43_python",
    "s43_rust",
    "s43_details",
    "portable",
    "startup",
    "soak",
    "maintenance",
    "acceptance",
    "s5_fix",
    "s5_n2",
)


def load(path):
    """A missing file represents missing evidence; invalid JSON is an error."""
    if not path.is_file():
        return None
    data = json.loads(path.read_text(encoding="utf-8-sig"))
    if not isinstance(data, dict):
        raise TypeError(f"Expected a JSON object: {path}")
    return data


def value_at(data, *keys):
    for key in keys:
        if not isinstance(data, dict):
            return None
        data = data.get(key)
    return data


def number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def cell(value, spec=None):
    if value is None:
        return PENDING
    if isinstance(value, bool):
        return PASS if value else FAIL
    if spec:
        return format(value, spec) if number(value) else PENDING
    return str(value).replace("|", r"\|").replace("\n", " ")


def status(flag):
    return PASS if flag is True else FAIL if flag is False else PENDING


def all_present(flags):
    return False if False in flags else True if flags and all(f is True for f in flags) else None


def table(lines, headers, rows):
    lines.extend(
        [
            "| " + " | ".join(headers) + " |",
            "| " + " | ".join("---" for _ in headers) + " |",
        ]
    )
    for row in rows:
        lines.append("| " + " | ".join(cell(item) for item in row) + " |")
    lines.append("")


def section(lines, number_, title):
    lines.extend([f"## {number_}. {title}", ""])


def collect_matrices(reports, extra):
    counts = {}
    for report in reports:
        device = report.get("device", PENDING)
        current = Counter(report.get("counts", {}))
        # A later supplied summary replaces an earlier snapshot of the same matrix.
        counts[device] = current
    if extra:
        # The original CPU summary has 49 entries. Explicit extras are independent
        # comparisons from the CPU continuation; callers must not include duplicates.
        cpu = counts.setdefault("cpu", Counter())
        for report in extra:
            cpu["exact_match" if report.get("exact_match") is True else "other"] += 1
    return counts


def matrix_gate(counts, device, expected):
    result = counts.get(device)
    if not result:
        return None
    if sum(result.values()) < expected:
        return (
            False if any(key != "exact_match" and count for key, count in result.items()) else None
        )
    return result["exact_match"] == expected and sum(result.values()) == expected


def gpu_gate(fleurs, matrices):
    # FLEURS baseline error rates are stored rounded to six decimal places.
    report = next(
        (r for r in reversed(fleurs) if r.get("resolved_device", r.get("device")) == "Vulkan1"),
        None,
    )
    if not report or report.get("sample_count") != 165:
        return None
    metrics = report.get("languages", {})
    comparisons = []
    for language in ("zh", "en", "ja"):
        actual = value_at(metrics, language, "error_rate")
        baseline = value_at(metrics, language, "python_q8_error_rate")
        comparisons.append(
            abs(actual - baseline) <= 0.0000005 if number(actual) and number(baseline) else None
        )
    return all_present(comparisons + [matrix_gate(matrices, "Vulkan1", 4)])


def d23_records(reports):
    stages = {}
    unload = None
    for report in reports:
        for entry in report.get("stages", []):
            stages[entry["stage"]] = entry
        if (
            "python" in report
            and "rust" in report
            and "before" in report["python"]
            and "after" in report["rust"]
        ):
            unload = report
    return stages, unload


def acceptance_flag(acceptance, key):
    entry = acceptance.get(key, {})
    if isinstance(entry, dict) and entry.get("evidence"):
        flag = entry.get("passed")
        return flag if isinstance(flag, bool) else None
    return None


def soak_gate(soak):
    if not soak:
        return None
    if soak.get("status") == "failed":
        return False
    runs = Counter(row.get("variant") for row in soak.get("runs", []))
    if runs["rust"] < 5 or runs["python"] < 2:
        return None
    return True if soak.get("status") == "passed" else None


def fix_gate(fix):
    return all_present([value_at(fix, "checks", check, "passed") for check in FIX_CHECKS])


def live_parts(reports):
    # Reports may cover only one part; take the latest supplied run for each part.
    parts = {}
    for report in reports:
        if report.get("mode") != "live":
            continue
        for part in LIVE_CHECKS:
            rows = {
                name: row
                for name, row in report.get("checks", {}).items()
                if name == part or name.startswith(part + ".")
            }
            if rows:
                parts[part] = rows
    return parts


def live_gate(parts):
    flags = []
    for part, required in LIVE_CHECKS.items():
        rows = parts.get(part, {})
        flags.extend(LIVE_STATUS.get(value_at(rows, name, "status")) for name in required)
        if any(row.get("status") == "fail" for row in rows.values()):
            flags.append(False)
    return all_present(flags)


def render(data, sources, gaps=None, example=False):
    """Return report Markdown; data uses the explicit input groups in INPUTS."""
    lines = ["# Rust 后台替代评估报告（草稿）", ""]
    if example:
        lines.extend(["**示例报告：本页使用合成统计数据，不可作为验收证据。**", ""])

    fleurs = data.get("fleurs", [])
    matrices = collect_matrices(data.get("matrix", []), data.get("matrix_extra", []))
    stages, unload = d23_records(data.get("d23", []))
    maintenance = data.get("maintenance", {})
    startup = data.get("startup", [])
    soak = data.get("soak", {})
    acceptance = data.get("acceptance", {})
    fix = data.get("s5_fix", {})
    live = live_parts(data.get("s5_n2", []))
    installers = [data.get("s43_python", {}), data.get("s43_rust", {})]
    portable = data.get("portable", {})
    release_details = data.get("s43_details", {})

    client_pass = value_at(stages, "client", "passed")
    winui_pass = all_present(
        [acceptance_flag(acceptance, key) for key in ("winui_python", "winui_rust")]
    )
    gates = [
        ("CPU 严格对照 100%", matrix_gate(matrices, "cpu", 50), "matrix、matrix-extra"),
        ("GPU 精度对照", gpu_gate(fleurs, matrices), "FLEURS、Vulkan1 矩阵"),
        (
            "Rust 测试、C# ClientTests、双后台 WinUI",
            all_present([acceptance_flag(acceptance, "rust_tests"), client_pass, winui_pass]),
            "D23、acceptance",
        ),
        ("交叉数据矩阵", acceptance_flag(acceptance, "cross_data"), "acceptance"),
        ("S5-FIX WinHTTP 句柄回归", fix_gate(fix), "s5-fix"),
        ("S5-N2 真实抽检", live_gate(live), "s5-n2"),
        ("用户真实会议", acceptance_flag(acceptance, "real_meeting"), "acceptance"),
    ]
    verdict = all_present([flag for _, flag, _ in gates])
    completed = sum(flag is True for _, flag, _ in gates)
    failed = sum(flag is False for _, flag, _ in gates)
    section(lines, 1, "执行摘要与替代结论")
    lines.extend(
        [
            (
                f"{len(gates)} 项验收（含真实会议）：{completed} 项通过，{failed} 项未通过，"
                f"{len(gates) - completed - failed} 项待测。"
            ),
            "",
            "建议进入默认 Rust 切换决策，短期保留 Python 回退版本。"
            if verdict is True
            else "建议保留当前默认后台，待未通过项修复且待测项补齐后作替代决策。",
            "",
        ]
    )
    table(
        lines,
        ("核心量化对比", "Python", "Rust"),
        [
            ("安装包（MiB）", *[mib(item.get("bytes")) for item in installers]),
            ("解压体积（MiB）", *[mib(item.get("payload_bytes")) for item in installers]),
            ("发布文件数", *[item.get("payload_files") for item in installers]),
            (
                "静态测试函数数（不含共享工具）",
                *[
                    maintenance_total(maintenance, lang, "test_functions")
                    for lang in ("python", "rust")
                ],
            ),
        ],
    )

    section(lines, 2, "判定标准逐项验收矩阵")
    table(
        lines,
        ("判定项", "状态", "证据组"),
        [(name, status(flag), group) for name, flag, group in gates]
        + [("2 小时 12x soak、启动及内存测量", CANCELLED, "第 5 步用户裁决")],
    )
    table(
        lines,
        ("D23 阶段", "状态", "耗时（秒）", "证据文件"),
        [
            (name, status(row.get("passed")), cell(row.get("seconds"), ".2f"), row.get("log"))
            for name, row in sorted(stages.items())
        ]
        or [("D23", PENDING, None, None)],
    )
    if acceptance:
        table(
            lines,
            ("附加验收", "状态", "证据"),
            [
                (key, status(entry.get("passed")), entry.get("evidence"))
                for key, entry in sorted(acceptance.items())
                if isinstance(entry, dict) and key != "startup_memory"
            ],
        )
    lines.extend(["未重启 Windows 的首次启动只能作为近似冷启动；热启动独立报告。", ""])

    section(lines, 3, "体积与分发对比")
    size_rows = []
    for name, key in (
        ("安装包（字节）", "bytes"),
        ("解压后（字节）", "payload_bytes"),
        ("文件数", "payload_files"),
    ):
        python, rust = (item.get(key) for item in installers)
        difference = (
            (rust - python) / python if number(python) and python and number(rust) else None
        )
        size_rows.append((name, python, rust, cell(difference, "+.2%")))
    table(lines, ("指标", "Python", "Rust", "Rust 相对差值"), size_rows)
    table(
        lines,
        ("发布审计", "Python", "Rust"),
        [
            ("凭据扫描", *[status(item.get("credentials_scan_passed")) for item in installers]),
            ("模型包含", *[included(item.get("models_included")) for item in installers]),
            (
                "本地配置包含",
                *[included(item.get("configuration_included")) for item in installers],
            ),
        ],
    )
    lines.extend(
        [
            (
                f"Rust 便携验证：{status(portable.get('success'))}；"
                f"退出码 {cell(portable.get('backend_exit_code'))}；"
                f"残留进程 {cell(portable.get('remaining_processes'))}。"
            ),
            "",
        ]
    )
    table(
        lines,
        ("发布构成", "Python (MiB)", "Rust (MiB)"),
        [
            (item.get("component"), item.get("python_mib"), item.get("rust_mib"))
            for item in release_details.get("components", [])
        ]
        or [(None,) * 3],
    )
    dependencies = release_details.get("dependencies", {})
    table(
        lines,
        ("Rust DLL 依赖检查", "结果"),
        [
            ("映像数", dependencies.get("images")),
            ("导入项数", dependencies.get("imports")),
            ("全部解析", status(dependencies.get("resolved"))),
        ],
    )
    lines.extend(
        [
            f"上游 DLL 凭据审计：{release_details.get('audit_note', PENDING)}",
            f"详情依据：{release_details.get('evidence', PENDING)}",
            "",
        ]
    )

    section(lines, 4, "启动性能对比")
    lines.extend([f"打包版 WinUI 启动测量{CANCELLED}。", ""])
    comparisons = [row for report in startup for row in report.get("comparison", [])]
    if comparisons:
        table(
            lines,
            ("后台", "场景", "启动类型", "次数", "阶段", "中位数（ms）", "有效样本"),
            [
                (
                    row.get("variant"),
                    row.get("scenario"),
                    row.get("temperature"),
                    row.get("runs"),
                    step,
                    cell(value_at(row, "trace_ms", step, "median"), ".2f"),
                    value_at(row, "trace_ms", step, "n"),
                )
                for row in comparisons
                for step in STAGES
            ],
        )

    section(lines, 5, "内存、显存与长时稳定性")
    lines.extend(["没有 2 小时连续运行数据。", f"打包版 WinUI 内存测量{CANCELLED}。", ""])
    lines.extend(["### D23 卸载辅助进程（MiB）", ""])
    table(
        lines,
        ("后台", "阶段", "私有工作集", "提交量", "专用显存"),
        [
            (
                variant,
                phase,
                *[
                    cell(value_at(unload, variant, phase, metric), ".2f")
                    for metric in ("private_working_set_mib", "commit_mib", "dedicated_gpu_mib")
                ],
            )
            for variant in ("python", "rust")
            for phase in ("before", "after")
        ],
    )
    lines.extend(
        [
            (
                f"真实后台卸载前约 +100 MiB 的复查结论："
                f"{status(acceptance_flag(acceptance, 'unload_recheck'))}。"
            ),
            "",
        ]
    )
    if comparisons:
        lines.extend(["### 打包版短会议与空闲卸载（MiB）", ""])
        table(
            lines,
            (
                "后台",
                "启动类型",
                "阶段",
                "组件",
                "私有工作集中位数",
                "提交量中位数",
                "专用显存中位数",
            ),
            [
                (
                    row.get("variant"),
                    row.get("temperature"),
                    resource.get("phase"),
                    resource.get("component"),
                    *[
                        mib(value_at(resource, key, "run_medians", "median"))
                        for key in (
                            "private_working_set_bytes",
                            "commit_bytes",
                            "dedicated_gpu_bytes",
                        )
                    ],
                )
                for row in comparisons
                for resource in row.get("resources", [])
            ],
        )
    if soak:
        lines.extend(
            [
                "### 补充回放记录",
                "",
                f"回放状态：{status(soak_gate(soak))}。剔除前 60 s 和末 30 s 后判定稳态。",
                "",
                (
                    r"转写允许差异为 $\max(\Delta_{\mathrm{py}}, 0.002)$，其中 "
                    r"$\Delta_{\mathrm{py}}=|E_{\mathrm{py},1}-E_{\mathrm{py},2}|$。"
                ),
                "",
            ]
        )
        render_soak(lines, soak)
    render_fix(lines, fix)

    section(lines, 6, "CPU / GPU 识别精度与吞吐对比")
    table(
        lines,
        ("设备", "严格一致数", "总次数", "其余结果"),
        [
            (
                device,
                counts.get("exact_match", 0),
                sum(counts.values()),
                ", ".join(f"{key}={count}" for key, count in counts.items() if key != "exact_match")
                or "无",
            )
            for device, counts in sorted(matrices.items())
        ]
        or [("cpu", None, None, None), ("Vulkan1", None, None, None)],
    )
    table(
        lines,
        ("设备", "语言", "样本", "指标", "Python 基线", "Rust", "差值（百分点）", "Rust RTF"),
        [
            (
                report.get("resolved_device", report.get("device")),
                lang,
                scores.get("clips"),
                scores.get("metric"),
                cell(scores.get("python_q8_error_rate"), ".4%"),
                cell(scores.get("error_rate"), ".4%"),
                cell(scores.get("delta_percentage_points"), "+.6f"),
                cell(scores.get("rtf"), ".4f"),
            )
            for report in fleurs
            for lang, scores in report.get("languages", {}).items()
        ]
        or [(None,) * 8],
    )
    lines.extend([r"$\mathrm{RTF}=T_{\mathrm{inference}}/T_{\mathrm{audio}}$。", ""])
    render_cpu(lines, data.get("cpu_measurement", []))
    lines.extend(
        [
            f"D23 WAV/FLAC 对照：{status(value_at(stages, 'pcm', 'passed'))}。",
            (
                "按第 5 步裁决，FLEURS 与 Vulkan1 M5 一致即可满足短样本 GPU 判据；"
                "长时转写仍使用 Python 两次运行的自差门槛。"
            ),
            "",
        ]
    )

    section(lines, 7, "功能缺口与已知差异清单")
    render_live(lines, live)
    lines.extend([gaps.strip() if gaps else PENDING, ""])

    section(lines, 8, "双线维护成本量化评估")
    render_maintenance(lines, maintenance)
    lines.extend(
        [
            (
                "协议变更需同步文档、Python 路由与服务、Rust DTO/facade/router、WinUI 模型与 ViewModel、"
                "交叉测试及夹具。静态测试函数数与参数化实际用例数口径不同；发布脚本按两线文件清单计数。"
            ),
            "",
        ]
    )

    section(lines, 9, "是否替代的建议与后续路线")
    if verdict is True:
        lines.extend(
            ["建议默认切换 Rust，保留可回退的 Python 安装包；确认交叉数据兼容后再规划清理。", ""]
        )
    else:
        lines.extend(["替代决定待测。当前优先完成以下尚未通过的验收项：", ""])
        lines.extend(f"- {name}（{status(flag)}）" for name, flag, _ in gates if flag is not True)
        lines.extend(["", "全部通过后可考虑默认切换 Rust，短期保留 Python 回退版本。", ""])

    lines.extend(["## 输入证据路径", ""])
    for key in (*INPUTS, "gaps"):
        entries = sources.get(key, [])
        if entries:
            for path, exists in entries:
                suffix = "" if exists else f"（{PENDING}）"
                lines.append(f"- {key}：{path}{suffix}")
        else:
            lines.append(f"- {key}：{PENDING}")
    return "\n".join(lines) + "\n"


def included(value):
    return "是" if value is True else "否" if value is False else PENDING


def mib(value):
    return cell(value / MIB if number(value) else None, ".2f")


def median(values):
    valid = [v for v in values if number(v)]
    return statistics.median(valid) if valid else None


def render_cpu(lines, reports):
    grouped = defaultdict(list)
    for variant, report in reports:
        grouped[(variant, report.get("case"))].append(report)
    table(
        lines,
        ("后台", "样本", "测量次数", "RTF 中位数", "预热后私有提交（MiB）", "峰值私有提交（MiB）"),
        [
            (
                variant,
                case,
                len(rows),
                cell(median([row.get("rtf") for row in rows]), ".4f"),
                mib(
                    median(
                        [
                            value_at(row, "memory_bytes", "after_warmup", "private_usage")
                            for row in rows
                        ]
                    )
                ),
                mib(
                    median([value_at(row, "memory_bytes", "peak", "private_usage") for row in rows])
                ),
            )
            for (variant, case), rows in sorted(grouped.items())
        ]
        or [(None,) * 6],
    )


def render_fix(lines, fix):
    lines.extend(["### S5-FIX WinHTTP 句柄回归", ""])
    table(
        lines,
        ("场景", "状态", "取消返回（ms）", "对端关闭（s）", "句柄增量"),
        [
            (
                name,
                status(value_at(fix, "checks", key, "passed")),
                "—"
                if key.startswith("success_")
                else value_at(fix, "checks", key, "cancel_return_ms"),
                "—"
                if key.startswith("success_")
                else value_at(fix, "checks", key, "peer_close_seconds"),
                value_at(fix, "checks", key, "handle_growth"),
            )
            for key, name in FIX_CHECKS.items()
        ],
    )
    if evidence := fix.get("evidence"):
        lines.extend([f"依据：{evidence}", ""])


def render_live(lines, parts):
    lines.extend(
        ["### S5-N2 真实抽检", "", "Agent 和 HTTP 分别采用最后一份对应的真实抽检报告。", ""]
    )
    rows = []
    for part, required in LIVE_CHECKS.items():
        checks = parts.get(part, {})
        for name in dict.fromkeys((*required, *checks)):
            check = checks.get(name, {})
            rows.append(
                (
                    name,
                    "告警"
                    if check.get("status") == "warning"
                    else status(LIVE_STATUS.get(check.get("status"))),
                    cell(check.get("elapsed_ms"), ".3f"),
                    cell(check.get("cancel_to_terminal_ms"), ".3f"),
                    check.get("terminal_state"),
                )
            )
    table(lines, ("检查", "状态", "耗时（ms）", "取消至终态（ms）", "终态"), rows)


def render_soak(lines, soak):
    runs = soak.get("runs", [])
    table(
        lines,
        ("会议", "后台", "稳态样本", "指标", "整场错误率", "Python 自差", "首轮 RTF", "末轮 RTF"),
        [
            (
                row.get("run"),
                row.get("variant"),
                row.get("steady_samples"),
                value_at(row, "transcript", "metric"),
                cell(value_at(row, "transcript", "error_rate"), ".4%"),
                cell(row.get("python_baseline"), ".4%"),
                cell((value_at(row, "diagnostics", "rtf_by_loop") or [None])[0], ".4f"),
                cell((value_at(row, "diagnostics", "rtf_by_loop") or [None])[-1], ".4f"),
            )
            for row in runs
        ]
        or [(None,) * 8],
    )
    table(
        lines,
        ("会议", "判定指标", "实测", "上限", "状态"),
        [
            (
                row.get("run"),
                name,
                cell(check.get("value"), ".6g"),
                cell(check.get("limit"), ".6g"),
                status(check.get("passed")),
            )
            for row in runs
            for name, check in sorted(row.get("checks", {}).items())
        ]
        or [(None,) * 5],
    )


def maintenance_total(maintenance, variant, field):
    units = [
        unit
        for unit in maintenance.get(variant, [])
        if not unit.get("name", "").endswith("(shared tooling)")
    ]
    if not units:
        return None
    values = [unit.get(field) for unit in units]
    return sum(values) if all(number(v) for v in values) else None


def render_maintenance(lines, maintenance):
    lines.extend([maintenance.get("scope", PENDING), ""])
    table(
        lines,
        (
            "实现",
            "统计单位",
            "源码文件",
            "源码行",
            "源码 SLOC",
            "测试文件",
            "测试行",
            "测试 SLOC",
            "测试函数",
        ),
        [
            (
                variant,
                unit.get("name"),
                *[
                    value_at(unit, group, key)
                    for group in ("source", "tests")
                    for key in ("files", "lines", "sloc")
                ],
                unit.get("test_functions"),
            )
            for variant in ("python", "rust", "rust_support_python")
            for unit in maintenance.get(variant, [])
        ]
        or [(None,) * 9],
    )
    table(
        lines,
        ("协议", "文档", "Python", "Rust"),
        [
            (
                kind,
                *[
                    value_at(maintenance, "protocol", kind, source, "count")
                    for source in ("documented", "python", "rust")
                ],
            )
            for kind in ("methods", "events")
        ],
    )
    table(
        lines,
        ("DTO 字段统计口径", "数量"),
        [
            (
                "Rust 选定文件可序列化公开字段",
                value_at(maintenance, "protocol", "dto", "rust_public_serializable_fields"),
            ),
            (
                "WinUI record 参数与可写属性",
                value_at(maintenance, "protocol", "dto", "winui_record_and_writable_properties"),
            ),
        ],
    )
    table(
        lines,
        ("发布流程", "文件数", "行数"),
        [
            (
                variant,
                value_at(maintenance, "release", variant, "file_count"),
                value_at(maintenance, "release", variant, "lines"),
            )
            for variant in ("python", "rust")
        ],
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    repeated = {"fleurs", "matrix", "matrix_extra", "cpu_measurement", "d23", "startup", "s5_n2"}
    for name in INPUTS:
        parser.add_argument(
            "--" + name.replace("_", "-"),
            type=Path,
            action="append" if name in repeated else "store",
            help=(
                "real live_check report, repeatable; defaults to work/rust/step5/live/run-*/report.json"
                if name == "s5_n2"
                else "repeat for multiple reports"
                if name in repeated
                else "input JSON report"
            ),
        )
    parser.add_argument("--gaps", type=Path, default=Path(__file__).with_name("gaps.md"))
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument(
        "--example", action="store_true", help="label synthetic evidence explicitly"
    )
    args = parser.parse_args(argv)
    data, sources = {}, {}
    for name in INPUTS:
        supplied = getattr(args, name)
        paths = supplied or [] if name in repeated else [supplied] if supplied else []
        if name == "s5_n2" and not supplied and not args.example:
            live_dir = REPO / "work/rust/step5/live"
            paths = sorted(live_dir.glob("run-*/report.json"))
        values = []
        sources[name] = []
        for path in paths:
            report = load(path)
            source = path.relative_to(REPO) if path.is_relative_to(REPO) else path
            sources[name].append((source.as_posix(), report is not None))
            if report is None:
                continue
            if name == "cpu_measurement":
                # Existing C1B artifact names identify the implementation.
                variant = (
                    path.name.split("-")[1]
                    if path.name.startswith("measure-")
                    else report.get("variant")
                )
                if variant not in {"python", "rust"}:
                    raise ValueError(f"Missing CPU measurement variant: {path}")
                report = (variant, report)
            values.append(report)
        data[name] = values if name in repeated else values[0] if values else {}
    gaps = args.gaps.read_text(encoding="utf-8-sig") if args.gaps.is_file() else None
    sources["gaps"] = [(args.gaps.as_posix(), gaps is not None)]
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(render(data, sources, gaps, args.example), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
