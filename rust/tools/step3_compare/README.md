# 第 3 步双后台黑盒对照

在 Windows 仓库根目录运行。工具使用桌面后台现有的 uv 环境、VS x64 的 `cl.exe` 和测试目标构建出的 `lc-fake-agent.exe`。

~~~powershell
. .\work\rust\env.ps1
$env:LC_FAKE_AGENT_EXE = "$env:LC_REPO/work/rust/target/f2/debug/lc-fake-agent.exe"
uv run --project apps/desktop-backend --no-sync python rust/tools/step3_compare/run_cases.py --self-test
uv run --project apps/desktop-backend --no-sync python rust/tools/step3_compare/cross_data.py --self-test
~~~

也可以用 `--fake-agent` 直接传入该产物的绝对路径。H1 的接线和 debug 构建完成后，用 `--rust` 运行同一套门禁。

~~~powershell
$backend = "$env:LC_REPO/work/rust/target/h1/debug/yanchuan-backend.exe"
uv run --project apps/desktop-backend --no-sync python rust/tools/step3_compare/run_cases.py --rust $backend
uv run --project apps/desktop-backend --no-sync python rust/tools/step3_compare/cross_data.py --rust $backend
~~~

如果使用 H1 目录里的假 Agent 产物，把 `LC_FAKE_AGENT_EXE` 改为同目录的 `debug/lc-fake-agent.exe`。两入口均支持 `--timeout`，单位为秒。定位单一差异时，给 `run_cases.py` 传一个或多个 `--case`，例如 `--case chat-targeted --case agent-codex-cancel`。

## 45 个场景

| 场景前缀 | 核对内容 |
| --- | --- |
| `summary-` | 三种协议的手动总结、认证失败及输出截断，三种自动尾段排空，手动设置下尾段保留。切换会议后后台排空、删除保护和重开接管 |
| `chat-` | 三种协议直答和用量，定向目录、搜索、读取、重读、回答、回查。全局遍历及定向转遍历覆盖全部片段。无效引用、跨会议归属及取消重试 |
| `compress-` | 三种协议的压缩，最近两轮与全部原消息保留。失败、取消和重置的检查点 |
| `translation-` | 三种协议的字幕翻译，同语言零 POST、失败状态、关闭后清空结果 |
| `notes-` | CRUD、计数、显式会议关联及摘录、重复摘录保留编辑、删会后保留独立笔记 |
| `agent-` | Codex 和 agy 的 PATH 查找、版本、模型目录、正文增量到达、主动取消回收、stderr 认证错误脱敏 |
| `errors` | 空会议、错误会议 ID、空问题、null 问题、笔记、总结间隔与 Agent 参数校验 |

文件会话在临时目录编译 CPU 测试桩 DLL，并生成极小的 GGUF 结构与 1 秒合成 WAV，使用两个后台原有的文件模式入口。用例不打开任何音频设备。假 AI 只绑定 `127.0.0.1`。假 Agent 从临时 PATH 中的两个复制件启动，使用隔离的配置目录。当前假 Agent 的增量和最终正文是纯文字。流式用例断言正文增量到达后台，并核对会议问答对缺少 JSON 封装的结果发出的安全错误。成功的 `chat.preview` 需要能返回会议问答 JSON 的假 Agent 夹具。

## 比对规则

- 按原始接收顺序比较每条响应和事件。检查 UTF-8、LF、唯一对象键、键序、Python JSON 分隔符、转义及数字写法。原始事件 `seq` 必须从 1 连续递增，握手的 `snapshot.sequence` 必须为 0。
- 比对只归一化协议生成的 UUID、UTC 时间、启动计时和临时目录前缀。聊天行可能恰好写于同一微秒，时间按请求 ID 和角色绑定到该行，跨次出现仍须匹配。启动计时接受 Python 的整数零，Rust 须使用浮点数。请求 `id`、转写片段时间、计数、检查点、错误及事件顺序均保持原值。
- 假 AI 检查端点、认证和请求头，捕获原始 POST 字节。同一场景的两次运行复用回环端口，HTTP 请求体逐字节比对。任一未预期的请求、遗漏的请求或不同字节均使对照失败。
- 两侧后台普通启动。子进程按 PID 和 Windows 进程创建时间确认，用进程句柄判断是否退出。各后台退出后的常规收尾期限为 0.5 秒。已确认属于本场景 Agent 的 `conhost.exe` 必须在该 Agent 退出后 3 秒内退出。超时报后台侧、进程名、PID 和父进程链。
- 各后台退出后检查 stderr、崩溃诊断及 Windows 错误报告进程。密钥字段只允许出现在可信配置编辑投影，用例的普通响应、事件和 stderr 一律扫描假密钥。

## 交叉数据矩阵

自检执行两个独立的 Python → Python → Python 链路。Rust 门禁另外执行 Python → Rust → Python 和 Rust → Python → Rust，与 Python 基线逐阶段对照。

1. 第一后台通过文件模式建会、提交转写，写入总结失败记录、三轮问答、压缩检查点和摘录。
2. 第二后台打开同一数据根，从 API 核对会议清单、原消息、压缩检查点、总结错误和摘录。改名后追加问答并推进压缩检查点，重试总结、编辑笔记和导出。
3. 第三后台重开确认可读性，并比较重开前后的原始 SQLite 记录和导出字节。

各阶段检查 `sqlite_master`、全表记录、`integrity_check`、`foreign_key_check` 以及 `meeting.json`、`transcript.md`、`summaries.md`。不同链路的导出仅替换生成的会议 ID 和时间戳后逐字节比较，同链路重开复核使用原始字节。

~~~powershell
uv run --project apps/desktop-backend --no-sync python -m pytest -p no:cacheprovider rust/tools/step3_compare -q
uv run --project apps/desktop-backend --no-sync ruff check rust/tools/step3_compare
uv run --project apps/desktop-backend --no-sync ruff format --check rust/tools/step3_compare
uv run --project apps/desktop-backend --no-sync python work/rust/check_pub_nolocal.py
~~~
