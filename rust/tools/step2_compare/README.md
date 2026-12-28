# 第 2 步双后台对照

在仓库根目录用已配置的 Python 后台环境运行。两项自检均启动真实 Python 后台进程。

```powershell
uv run --project apps/desktop-backend --no-sync python rust/tools/step2_compare/run_script.py --self-test
uv run --project apps/desktop-backend --no-sync python rust/tools/step2_compare/cross_data.py --self-test
```

用 `--rust` 指向实际构建产物。两个入口都接受 `--native-library`、`--ort-library` 和 `--timeout`。仅跑指定请求脚本时，给 `run_script.py` 传入一个或多个 `--script`。

```powershell
uv run --project apps/desktop-backend --no-sync python rust/tools/step2_compare/run_script.py --rust $backend
uv run --project apps/desktop-backend --no-sync python rust/tools/step2_compare/cross_data.py --rust $backend
```

每份脚本为每个进程新建临时根目录，两种后台都使用 `--root`。驱动等待进程与读取线程退出，再检查 stderr 是否含配置或草稿的夹具密钥。模型目录使用隔离路径，HTTP 场景只连接本机回环服务。

## 请求脚本

| 文件 | 覆盖内容 |
| --- | --- |
| `scripts/01-settings.jsonl` | 握手、配置读取、外观和托盘、字幕配置与监听、聊天配置、总结间隔、模型清单和配置、API 配置保存和选择、校验错误、模板、字幕折行和快照 |
| `scripts/02-meetings.jsonl` | 会议列表、打开、全文、改名、导出失败和重试、录音清理预览与确认、删除当前和非当前会议、有会议但未配置的总结和聊天 |
| `scripts/03-invalid.jsonl` | 坏 JSON、缺键、参数和 ID 类型、重复键、第 3 步预检、启动和录音参数 |
| `scripts/04-empty-concurrent.jsonl` | 空根目录、慢模型目录请求期间的清单和停止、API 查询 FIFO、回环分页、重定向、错误脱敏、stdin EOF |

非空普通行原样发往后台，适合提交畸形 JSON 和精度敏感的 ID。普通请求逐条收发，脚本末尾默认追加 `shutdown`。

- `{"$wait":"meeting.loaded"}` 从最近一次请求开始查找事件，接受先于响应到达的事件。连续等待从上一次匹配的位置继续。
- `$send` 包装需要替换变量的请求。`{"$ref":"latest"}` 和 `{"$ref":"older"}` 引用本次运行的会议目录。`$save` 将名称映射到响应内的路径，如 `{"confirmation":["result","token"]}`，后续可引用该 token。`$expect` 可以断言响应顶层指定字段的完整值。
- `{"$export_block":true}` 在最近会议里临时占用 `transcript.md.tmp`，令导出失败。`false` 移除占用，随后重试。
- 首行 `{"$empty":true}` 使用空会议目录。`$change_recording` 修改指定 WAV 的 mtime，用来验证原预览 token 失效。
- `{"$catalog":true}` 运行带门闩的回环 HTTP 对照。慢请求阻塞期间先完成其他队列和控制请求，再释放门闩并检查 API 队列的出队顺序。
- 末行 `$eof` 的值是最后一个查询请求。将查询入队后关闭 stdin，确认该查询仍返回响应且后台正常退出。

## 比较规则

驱动按接收顺序保留全部响应与事件，包括等待期间和关停时的事件。两侧检查 UTF-8、LF、键序、Python JSON 分隔符及字符串转义。比较失败时返回非零退出码，并显示首处差异的帧索引与字段路径。

- 会议、会话等协议 UUID 和录音预览 token 按首次出现编号。同一值在后续帧使用同一编号。响应外层的请求 `id` 全部保留，包括嵌套 JSON、整数、浮点和其精度。
- 归一化 UTC 时间戳、会议正文头部的开始时间、临时根路径前缀，以及会议目录名中由时间戳和 UUID 组成的部分。
- 逐个检查事件原始 `seq` 从 1 连续增长，并严格比较快照原始 `sequence`、耗时、转写时间、事件顺序、对象键、空值和错误。

## 交叉数据矩阵

矩阵先跑 Python → Python → Python 基线。指定 `--rust` 后，对照 Python → Rust → Python 和 Rust → Python → Rust。第一后台打开会议并写入标题、导出以及四类设置。第二后台读回前一步的设置和会议，修改后用预览 token 确认录音清理。第三后台再次读回，校验磁盘内容在重开前后逐字节一致。

各链使用同一组独立复制的夹具。夹具含已结束会议、转写、总结、总结错误和静音 WAV，由 Python 会议库在子进程启动前生成。两次写入前均模拟 WAV 头长度失真和半帧尾部，并检查下一后台修复损坏的 WAV 时保留完好 WAV 的 mtime。每步退出后逐字节比较会议导出和设置文件，核对 SQLite 的 DDL、数据行和完整性检查结果。种子包含缺少新字段的设置和旧 ModelScope 选择，写入阶段覆盖自定义模板、HTTP 与本地 Agent 配置、聊天及启用态字幕配置。

另可用会议库的夹具生成器验证 Rust 首次建库的 DDL 和初始导出字节，再由 Python 改名，最后由 Rust 重开。

~~~powershell
Push-Location rust
cargo build -p lc-meetings --example step2_seed --locked --offline
Pop-Location
$creator = Join-Path $env:CARGO_TARGET_DIR 'debug/examples/step2_seed.exe'
uv run --project apps/desktop-backend --no-sync python rust/tools/step2_compare/cross_data.py --rust $backend --rust-seed $creator
~~~
