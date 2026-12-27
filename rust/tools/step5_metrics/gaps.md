### 协议与服务覆盖（Step 5 当时的基线）

以下数字为 Step 5 原始记录。当前方法与事件数量见下节按源码生成的统计表。按文档、Python 路由和 Rust 分发器的实际方法名集合核对，均为 51 个方法（含 10 个 notes 子方法和 4 个在模型管理小节定义的方法）。Python 与 Rust 服务各发出 29 种事件，名称集合一致。文档可明确识别 28 种事件；尚缺 `models.download` 作为事件的描述（同名方法已记录）。路由已接线，以下实机验证仍按各自门禁判定。

依据：`docs/desktop-api.md:27–65,81–94,125,135–146,180–196`；`apps/desktop-backend/src/livecaptions_backend/protocol.py:24–140`；`packages/desktop-service/src/livecaptions_service/service.py:303–321`；`rust/crates/lc-backend/src/router.rs:28–237`；`rust/crates/lc-service/src/settings.rs:118–130`；`rust/crates/lc-service/src/service.rs:2209–2327`。可复算工具为同目录 `collect_maintenance_metrics.ps1`。

### 已知行为差异

| 项目 | 核对结果与当前状态 | 依据（仓库相对路径及行号） |
| --- | --- | --- |
| verify-pcm 录音留存 | Rust 验证入口支持 recording；Python runner 仍不接收该关键字。D23 在 Python none/Rust none/Rust all 的 WAV、FLAC 对照中通过，Python 产品代码仍原样。 | `apps/desktop-backend/src/livecaptions_backend/verification.py:33`；`packages/desktop-service/src/livecaptions_service/service.py:435`；`rust/crates/lc-backend/src/verification.rs:31`；`work/rust/daytime/d23/report.md:62` |
| 模型下载 | Python 用 spawn 子进程；Rust 用工作线程、WinHTTP 取消句柄，并核对 206 声明范围与正文长度。文档仍称独立进程，切换默认后台时需更新描述。真实 CDN/证书待测。 | `packages/desktop-service/src/livecaptions_service/models.py:200–217`；`rust/crates/lc-service/src/models.rs:537`；`rust/crates/lc-service/src/native_assets.rs:207–241`；`docs/desktop-api.md:182`；`work/rust/step2/d2/report.md:52–53,66` |
| WASAPI | Python PortAudio 枚举序号，Rust 原生端点 ID；默认端点角色不同，原混音格式取前两声道回退待实机核对。D23 仅验证设备枚举。 | `packages/audio-capture/src/livecaptions_audio/wasapi.py:33–56,217–226`；`rust/crates/lc-capture-wasapi/src/device.rs:136`；`rust/crates/lc-capture-wasapi/src/stream.rs:215–225`；`work/rust/step1/c2/report.md:15–17,59–60`；`work/rust/daytime/d23/report.md:72` |
| ORT 定位 | Rust CLI 支持 --ort-library、LC_ORT_DLL 和同目录 DLL，Python 由 wheel 解析；已有 WinUI 装配与便携验证。 | `rust/crates/lc-backend/src/main.rs:179–188,238`；`apps/desktop-backend/src/livecaptions_backend/__main__.py:131–142`；`work/rust/step2/e3/report.md:5`；`work/rust/step4/s43/report.md:23` |
| 强类型参数和旧配置 | 正常 WinUI 调用对齐；复合畸形输入的错误优先级、整数类型限制以及非常规 JSON 值的历史配置仍有差异。EFIX2 已补字符串/null/缺键的兼容。 | `work/rust/step2/d3/report.md:47–48`；`work/rust/step2/efix2/report.md:73`；`work/rust/step2/contract.md:1–31` |
| stdout 断管 | Rust 输出丢失唤醒读循环、取消在途 API 查询，再收尾。Python 停采后可能等待下一行/EOF。已完成回归。 | `apps/desktop-backend/src/livecaptions_backend/__main__.py:32–44,86–88`；`rust/crates/lc-backend/src/transport.rs:53,171,291`；`work/rust/step3/h1/report.md:44` |
| HTTP JSON 和总结 abandon | Rust 拒绝非标准 NaN/Infinity 及孤立代理项；abandon 停收总结并取消、拦截迟到写库。正常 JSON 与已确认检查点不受影响。TLS 补测见下表。 | `rust/crates/lc-meetings/src/client.rs:224,546`；`rust/crates/lc-meetings/src/worker.rs:218`；`work/rust/step3/f1/report.md:49–52` |
| 本地 Agent | Rust 接受绝对 .exe，使用挂起创建和 Job Object 回收子进程树；Python 可由 shutil.which 匹配 .cmd/.bat。本机 Codex 与 Agy 已完成真实抽检，见下表。 | `rust/crates/lc-meetings/src/agent_process.rs:55,251–299,574`；`rust/crates/lc-meetings/src/local_agent.rs:72–99`；`work/rust/step3/f2/report.md:6,45–46,53`；`work/rust/step3/ffix/report.md:13,36`；`work/rust/step3/g3/report.md:51,55` |
| 查阅接口和 Unicode | Rust cursor/limit/terms 和 Duration 类型限制非法取值，预览丢弃孤立 UTF-16 代理项；正常 UTF-8 文本对齐。 | `work/rust/step3/g1/report.md:87–90` |
| 集合顺序、链接与底层错误 | Rust 同 casefold 的模型 ID 稳定排序，按 reparse point 保守拒绝链接；Python set 顺序随机。D23 比较 translation.units.removed 时按集合比对。OS/SQLite 错误英文细节可能有差异。 | `rust/crates/lc-meetings/src/model_catalog.rs:144`；`rust/crates/lc-meetings/src/deletion.rs:77–78`；`work/rust/step2/d1/report.md:78–81`；`work/rust/daytime/d23/report.md:60` |
| 底层加载及退出清理 | CPU 侧 ggml.dll 也静态引用 ggml-vulkan.dll；Rust spool 关闭即删、切源即时唤醒、停流失败保留另一轨和尾部、启动 import 阶段为日志兼容、退出分步隔离 panic。均已实施；硬件路径仍需实机验证。 | `work/rust/step1/a1/report.md:76`；`rust/crates/lc-capture/src/spool.rs:39`；`work/rust/step1/bfix/report.md:11,33–35`；`work/rust/step2/e1/report.md:52`；`work/rust/step3/hfix/report.md:7,49` |
| 打包凭据审计 | S4-3 发现上游 crispasr.dll 内嵌疑似测试 TLS 私钥，Rust 审计仅对清单内上游 DLL 的私钥单类匹配豁免。发布单测、实际包审计已通过，需保留披露。 | `work/rust/step4/s43/report.md:26–28` |

### 实测范围与待验证项

| 验证 | 当前状态 / 后续 | 依据 |
| --- | --- | --- |
| WinHTTP 取消与句柄回收 | Claude 已在沙箱外验证 TLS 握手取消。取消在 30 ms 内返回调用方，对端套接字约 7.5 s 后关闭，句柄增量稳定在约 16。普通 HTTP 取消的句柄严格无增长。成功请求分别执行 200 次和 400 次，句柄均无增长。旧代码每次成功请求泄漏 1 个句柄，已修复。 | `work/rust/step5/r2/brief.md`（D2）；`work/rust/step5/fix/report.md:10–18` |
| 2 小时 12x 回放 | 用户裁决取消。节流与分析工具保留，未运行 2 小时回放。 | `work/rust/step5/decisions.md:33–48` |
| 真实外部 AI API | 仅实测 krill 配置的 `responses` 协议。模型列表、总结、问答、翻译和 50 / 150 / 400 / 1000 ms 四档 TLS 取消均通过。`chat_completions`、`anthropic` 和聊天压缩（`chat.compress`）尚未实测。 | `work/rust/step5/live/run-20261210T032247Z-9e2e98bc/report.json`；`work/rust/step5/r2/brief.md`（D2） |
| 真实本地 Agent | 本机 Codex 0.167.0 与 Agy 1.5.27 的版本、模型目录和问答均通过，另验证 Codex 总结和 Agy 取消，无残留进程。 | `work/rust/step5/live/run-20261210T031513Z-f8ccbb1b/report.json` |
| 真远端下载、系统代理/证书、双向断点续传 | 短本机回环已有资产范围和取消覆盖。真实 CDN、系统代理/信任链及 Python↔Rust 断点续传仍待测。 | `work/rust/step2/d1/report.md:93`；`work/rust/step2/d2/report.md:66` |
| 损坏 ONNX 的实际 ORT 错误路径 | 待测，需真实 onnxruntime.dll，白天执行。 | `work/rust/step2/efix/report.md:9,62` |
| 真后台空闲卸载前 +100 MiB | 已复查，结论是辅助进程现象。两个真后台各转写一次 `asr_zh.wav`，按生产期限空闲 600 s 后卸载，再在同一进程重载成功。Rust 卸载前私有工作集 182.1 MiB、提交量 3169.7 MiB，Python 为 212.6 / 3605.1 MiB；卸载后 Rust 73.0 / 177.7 MiB，Python 101.9 / 719.1 MiB，两侧专用显存均从 1939.2 降到 73.2 MiB。 | `work/rust/step5/d1/runs/20261210-121109/measurements.json`；`work/rust/daytime/d23/report.md:65–70` |
| 真 WASAPI：单/双路混音、切源、格式回退、热插拔 | 双路混音（系统声音 + 麦克风）已在用户真实会议中实测 12 分 45 秒，无跳过。切源、格式回退、热插拔仍只有假设备测试。 | `work/rust/step1/c2/report.md:17,59–60`；`work/rust/step2/e1/report.md:65`；`work/rust/step5/meeting/data/desktop-backend/stderr.log` |
| 用户真实会议 | 已完成。2026-12-10 用户用开发版 WinUI + Rust release 后台开了一场 12 分 45 秒的会议，音源为系统声音 + 麦克风。764.6 s 音频全部识别，跳过 0 s，识别延迟一般在 0.2–0.3 s，最高 0.9 s；12 条转写，3 次本机 Codex 总结都完成，会议正常结束，总结覆盖全部 12 条。日志无报错。此前一场约 11 分钟的会议同样正常，因 Claude 桌面应用重启被一并结束，状态停在 recording；Python 后台对这种中断也不修正状态，两边一致。 | `work/rust/step5/meeting/data/desktop-backend/stderr.log` |
| WinUI 静默验证及打包版测量 | 开发版 WinUI 分别接 Python 和当前 Rust 后台，启动、录音、字幕、文件四个分支全部通过，截图逐项一致。唯一差别是 Rust 的浅色问答截图里缺上下文用量（深色截图有 2%）：验证流程打开问答页后立即截图，用量要 350 ms 去抖后才刷新。两个后台在转写结束后和重开会议后的 `chat.usage` 返回完全相同。打包版 WinUI 启动和内存测量已由用户裁决取消。 | `work/rust/step5/winui/runs/20261210-122732/`；`work/rust/step5/winui/probe/20261210-123057/usage.json`；`work/rust/step5/decisions.md:41–48` |
| NSIS 实装、覆盖升级和卸载保留用户数据 | 已生成安装包、通过便携验证，安装/升级/卸载实际操作待用户确认。 | `work/rust/step4/s41b/report.md:31`；`work/rust/step4/s43/report.md:3,19–23` |
