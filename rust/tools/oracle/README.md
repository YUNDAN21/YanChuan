# Python 识别对照数据

这些脚本用当前仓库的 Python 代码生成 Rust 移植所需的对照。请在 Windows PowerShell 中从仓库根目录运行，使用桌面后端已有的虚拟环境。所有脚本启动时检查三个 Python 包的导入路径，并关闭 Windows 错误对话框。

## 生成夹具和运行记录

~~~powershell
. .\work\rust\env.ps1
$env:UV_CACHE_DIR = "$env:TEMP/uv-oracle"

uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/make_fixtures.py
uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/make_decode.py
uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/make_unicode.py
uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/run_matrix.py --device cpu --budget-seconds 1500
~~~

- `make_fixtures.py` 生成数值和文本夹具。5,000,000 字节预算只统计本入口负责的 fixtures 和 text 两棵目录。入口清单位于 `rust/testdata/fixtures/` 的各个子目录。文本结果位于 `rust/testdata/text/`。
- `make_decode.py` 生成 `rust/testdata/synthetic/` 中的十个合成夹具，再解码公开样本和合成音频。夹具使用 `.wav.fixture` 或 `.flac.fixture` 后缀，容器包括 WAV、WAVEX、RF64 和 FLAC。用 `--synthetic-only` 只处理合成音频，用 `--extra-only` 把新增的 PCM32、float64 和 RF64 追加到现有解码全量清单。
- `make_unicode.py` 导出 Python 3.12 的四份全码点位图，格式见 [Unicode 夹具](../../testdata/unicode/README.md)。
- `run_case.py` 运行一个用例，接受 `--case`、`--mode`、`--language`、`--device`。C5 和 C6 通过 `--input` 指定一个文件。`--output-dir` 可将两次对照运行保存在不同目录。Python 抛出的运行错误写入 JSONL 的 `end`，失败时进程返回 1。
- `run_matrix.py` 为每组参数启动独立子进程，写出每例耗时、结果和终端日志。默认选择 C1–C4 和 C6。可用 `--cases`、`--modes`、`--languages` 筛选，也可加 `--skip-existing` 复用已完成的结果。矩阵把 C6 短音的 `audio_too_short` 计为预期结果。

~~~powershell
uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/run_case.py --case C1 --mode M1 --language zh --device cpu
uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/run_case.py --case C6 --mode M5 --language auto --device cpu --input rust/testdata/synthetic/short-50ms.wav.fixture
~~~

在沙箱外生成包含 FLEURS 的 Vulkan 全矩阵。

~~~powershell
uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/run_matrix.py --device vulkan --cases C1 C2 C3 C4 C5 C6
~~~

只跑 FLEURS 时可用 `--cases C5`，或用 `--modes M3 M5` 选择其中两种模式。`--device Vulkan0` 可指定 Vulkan 设备编号。


## 输出格式

- 小端原始数组用 `.f32` 或 `.f64`，同名 JSON 记录 `dtype` 和 `shape`。重采样目录还保存了每隔 13 项取一个的 SciPy 参考值。字幕条目的 `start`、`end` 是以 Unicode 码点计的索引。
- 解码输出在 `work/rust/oracle/decode/`。每个源对应 `<input>.f32`、形状侧车 `<input>.json` 和分块记录 `<input>.chunks.json`。根目录的 `index.json` 汇总输入、PCM 样本数和解码结果。短音的记录包含错误码和中文原文，PCM 长度为 0。
- 运行输出在 `work/rust/oracle/runs/<device>/`。C1–C4 用 `<case>__<mode>__<lang>.jsonl`。C5 和 C6 用 `C5--<相对路径各段>` 或 `C6--<合成夹具名>` 作为前缀，避免多个源文件互相覆盖。JSONL 内的 `meta.case` 仍为 C5 或 C6，用 `meta.input` 区分文件。
- 首行 `meta` 记录用例、模式、语言、模型设备和版本、输入路径、拼接前样本数、尾部静音及包长。样本路径相对 `LC_SAMPLES`，合成文件使用 `synthetic/` 前缀。末行 `end` 记录成功状态或错误码、错误消息。
- 正文依次记录实际执行的 `vad` 帧、`endpoint` 探测、`window`、`asr` 识别调用及 `event`。VAD 帧和探测从 0 编号。每次调用的 `asr` 带有样本区间。静音窗口用 `skipped_silent: true` 标记。每次运行的前 3 个实际端点探测在相邻的 `features/` 下留存 `1×80×800` 张量。模型准备时的合成调用排除在记录之外。
- M4 额外记录 `state`、`warning` 和 `feed`。M5 记录 `chunk`，文件模式的 `packet_samples` 为 `null`。M1、M3 和 M4 的流式输入包含补入的一秒静音。

## 比较两次运行

~~~powershell
uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/compare_runs.py left.jsonl right.jsonl --left-pcm left.f32 --right-pcm right.f32 --json work/rust/oracle/comparison.json
~~~

比较器保留 JSONL 顺序。时间与精确比较的数值保留原始 JSON 记号，`1` 和 `1.0`、`0.30000000000000004` 和 `0.3` 均存在差异。`end` 比较 `ok`、`error_code`、`error_message`，字段缺失与 `false` 或 `null` 区分。两侧各需有一条终止 `end`；`window`、`asr`、`event` 任一类型只在一侧存在时比较失败。`--require-nonempty` 额外要求至少存在一种转写记录，可用于 M2 自比。

### 元数据和 PCM

- `meta` 比较 `case`、`mode`、`language`、`input`、`device`、`threads`、`sample_rate`、`input_samples`、`appended_silence_samples`、`packet_samples`。O 的旧记录省略 `sample_rate` 时按已固定的整数 `16000` 读取。
- 每侧须有运行时、NumPy、ONNX Runtime、CrispASR 版本字段，版本值可不同。运行时可写 `python`、`python_version` 或 `rust_version`，NumPy 可写 `numpy` 或 `numpy_version`，ONNX Runtime 可写 `onnxruntime` 或 `onnxruntime_version`。未使用的运行库可写 `null`。额外的 `*_version` 字段也须成对存在。其余键在结果的 `ignored_meta_fields` 中列出。
- C1 在 `<name>.jsonl` 旁导出 `<name>.f32`。文件无头部，每样本为 4 字节小端 IEEE 754 float32，按 16 kHz 单声道顺序写入实际解码 PCM。完整写入流末追加的静音时共 `input_samples + appended_silence_samples` 个样本。侧车只含 `input_samples` 个样本时，比较器根据记录补零。M5 直接拼接实际解码块，`appended_silence_samples` 为 0。两个显式 PCM 参数各自优先于同名侧车，历史 Python 记录未标明实际 PCM 时按未知处理，不自动采用旧侧车或 `work/rust/oracle/decode/<input>.f32`。
- PCM 比较使用 float32 原始位。已确认 PCM 不同时 VAD 容差为 `1e-5`；相同或未知时 VAD 比较原始概率记号。端点概率容差为 `1e-4`。同值而拼写不同的概率记号判为差异。

### 首处差异和触发证据

每次端点探测的特征使用 `features/<name>__probe<N>.f32` 和同名形状 JSON，形状为 `[1, 80, 800]`。至少有前三次实际探测的特征。额外保存的探测全部参与比对，两侧须保存同一组探测，逐元素绝对差值上限为 `1e-5`。

输出首处差异的两侧行号、类型、原始 JSON 和原因。转写文本、语言、事件、结束记录、特征及没有因果证据的概率差异记为 `unexplained`。可解释的差异仍返回退出码 1，JSON 中的 `classification` 为 `explainable_flip`。若较早的概率差异就是窗口的触发证据，窗口记录附带 `preceding_probability_difference`，保留该概率差异的行号和原文。

- 对 `window`，只解释 `start`、`end`、`final` 或 `boundary` 的变化。必须是实际决定边界的同一帧，两侧概率跨过 `0.5` 且两侧距阈值都严格小于 VAD 的 `1e-4` 或端点的 `1e-3`。VAD 与端点均将等于阈值视为通过。
- 语义端点的旧记录可从最后有声帧加 19 个 VAD 帧定位探测，再核对两侧的同一 probe、帧号和上下文。旧记录里未受前一窗口夹紧的起点，以及语义端点和静音超时的末次有声帧，可按 200 ms 前置或尾部保留换算。批量 `feed` 后记录窗口，紧邻窗口的 VAD 行无法充当触发证据。
- C1 可在 `window` 记录 `start_vad_frame`（建立段落的有声帧）、`end_vad_frame`（决定窗口结束时间的末次有声帧）、`trigger_vad_frame`（令静音条件成立并产出最终窗口的帧）、`trigger_endpoint_probe`（实际接受边界的探测编号）。坐标沿用现有的零基帧号与探测编号，只写确实参与决策的字段。
- 对 M5 的 `chunk`，只使用决定 `pause` 切点的 1,600 样本 RMS 帧。两侧 RMS 必须跨过 `0.003`，且两侧距阈值均严格小于 `1e-6`，恰等于阈值属于非静音。切点改变后，旧拼接 PCM 可能不再包含同一候选帧。此时两侧需按实际切前数据记录 `chunk.rms_frames`，键为该帧起点的绝对 16 kHz 样本序号字符串，值为 RMS。应记录候选区内全部帧，以便查到落选一侧的同一帧。源采样率换算使实际切点与帧尾相差一个样本时，可在 `chunk.rms_cut_frame` 写出选中帧的起始样本序号。

M2 的 `mode` 和 `packet_samples` 仍是行为元数据。比较不同分包策略时，原始运行应保留真实元数据。如需验证输出等价，C1 需要在比较入口为这两个字段提供独立的归一化约定。
