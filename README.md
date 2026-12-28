# 言川 · YanChuan

言川是一款面向 Windows 的实时字幕与会议记录工具。它能听取电脑声音或麦克风音频，生成字幕和带时间戳的转写，再通过 AI 翻译、总结和问答整理内容。适合观看外语视频、记录线上会议，以及回顾课程和访谈。

**v0.6.2** · [下载 Windows x64 安装版](https://github.com/YUNDAN21/YanChuan/releases/download/v0.6.2/YanChuan-0.6.2-Setup-x64.exe) · [更新日志](CHANGELOG.md)

语音识别在本机运行。启用 AI 翻译、总结或问答后，相应文字会发送给你配置的模型服务。

在「设置 → 发言人识别」中开启「自动区分发言人」，无需提前填写名单。双路录制时，麦克风和系统声音分别分组。点击发言人标签可以更换本句的发言人，选择「修改姓名」则会更新本场会议中属于这个人的所有发言。

会后点击转写正文可以定位录音。两个人接话被记成一句时，点击「修改 → 拆分本句」，在两句之间点击，试听并调整分界，再分别指定发言人。也可以合并同一音源的相邻发言，或从「修改」中撤销最近一次分段。

经常和同一组人开会时，可在「声纹库」中启用本机声纹识别。会中点击发言旁的标签即可指定姓名。点击「添加声纹」，可以从历史会议中选择推荐片段，也可以导入录音或用麦克风录制。确认保存后，下次开会就能自动匹配。空名单允许匹配所有本机档案，填写后只会自动绑定名单内的人。详见[建档与更正](apps/desktop-tauri/README.md#声纹管理)。

开发与评测见[发言人识别对比实验](experiments/speaker-lab/README.md)。实验依赖和真实录音均不随主程序分发。

## 界面预览

### 会议主窗口

左侧可以搜索历史会议和查看分组笔记，右侧并排显示带时间戳的转写与 AI 总结。录制、自动总结和会议问答都可以从顶部进入。

![言川会议主窗口，包含历史会议侧栏、带时间戳的转写和 AI 总结](docs/images/meeting.jpg)

### 会议问答

打开「会议问答」后，回答占用主工作区。回答可引用原文时间戳，也可整条复制或加入当前会议的笔记。

![会议问答工作区，包含 Markdown 回答、时间戳引用和输入栏](docs/images/meeting-chat.jpg)

### AI 连接设置

左栏管理已保存的连接。新建时在右栏选择服务商预设、通用 API 协议或本地 Agent。

![AI 连接管理页面，展示服务商预设、通用 API 和本地 Agent](docs/images/api-connections.jpg)

### 桌面双语字幕

置顶字幕窗可以同时显示原文和译文。收起历史后，鼠标移出字幕窗时背景自动透明。

![桌面悬浮字幕，上方是英文原文，下方是中文译文](docs/images/bilingual-captions.jpg)

*截图使用上一版界面和示例数据。*

## 功能介绍

| 功能 | 可以做什么 |
| --- | --- |
| 实时语音转文字 | 支持中文、日语、英语和自动语言识别；可采集系统声音、麦克风，或同时采集两者。 |
| 桌面悬浮字幕 | 窗口始终置顶，默认显示两行，支持按语义拆分短字幕和展开历史；鼠标移出时自动隐藏背景。 |
| 字幕自动翻译 | 可选择中文、日语或英语，支持仅原文、上下双语和仅译文三种显示方式。 |
| 会议转写 | 为内容添加时间戳，自动保存到本地；录音中可切换系统声音、麦克风或两者；支持会议改名、历史回看、完整复制和删除。 |
| 长录音导入 | 支持 WAV、FLAC、MP3、M4A 等录音和视频音轨，可继续未完成的文件转写。 |
| AI 会议总结 | 支持手动总结和定时总结，可创建、编辑和切换多套提示词模板。 |
| 会议问答 | 结合会议全文与聊天记录多轮提问。支持查看上下文用量、压缩早期对话和为问答单独选择模型。 |
| 分组笔记 | 按会议收集回答，也可手动新建分组与笔记；支持编辑、重命名、删除和 Markdown 预览。 |
| 内容排版 | 总结与问答支持 Markdown，包括标题、列表、表格、代码块、行内公式和独立公式。 |
| 多服务配置 | 支持 Chat Completions、Responses、Anthropic Messages 和本机 Codex、Antigravity（agy），可保存多个连接并获取 HTTP 模型列表。 |
| 深浅主题与托盘 | 支持浅色和深色模式，可在关闭主窗口后保留在托盘并继续录制。 |

## 安装部署

### 安装版

适合直接使用，不需要安装 Python、.NET 或 Visual Studio。

1. 从 [GitHub Releases](https://github.com/YUNDAN21/YanChuan/releases) 下载 `YanChuan-<版本>-Setup-x64.exe`。
2. 运行安装程序，选择安装目录及是否创建桌面快捷方式。
3. 打开“言川”，按下面的步骤下载识别模型并选择音源。

更新版本时先退出正在运行的应用，再执行新安装包。已有会议、API 配置和模型路径会继续沿用。

### 便携版

发布页提供便携版时，可下载 `YanChuan-<版本>-win-x64.zip`，完整解压后运行 `YanChuan.exe`。便携版同样将配置和会议保存到用户数据目录，方便更换程序目录或更新版本。

### 运行要求

- Windows 10 1809 或更新版本（x64），以及 Microsoft Edge WebView2 Evergreen 运行时。
- 默认使用 Vulkan GPU 加速，需要支持 Vulkan 的显卡及驱动。
- 可在模型管理中切换到 CPU 推理，切换前先停止转写；设置会在重启后保留。
- 安装包不含模型，首次下载模型需要联网；模型准备好后可在本地转写。
- AI 翻译、总结和问答需要另行配置可用的模型服务。

### 从源码运行

Tauri 桌面版需要 **Node.js、Rust 的 Windows x64 MSVC 工具链、Visual Studio C++ Build Tools 和 WebView2**。构建前端、后台以及指定开发数据目录的步骤见[桌面开发说明](apps/desktop-tauri/README.md)。Python 库与测试应用使用 uv 和各自的 `.venv`。

Git 源码不包含原生 DLL。进行真实识别前，需要准备兼容的 CrispASR Vulkan 运行库到 `runtime/native/win-x64/`；可从已发布便携包的 `backend/native/` 复制，或按[原生构建说明](experiments/native-qwen/README.md)自行构建。识别模型通过应用单独下载。

## 配置与使用

### 1. 准备识别模型

打开 **设置 → 识别模型 → 管理识别模型**，选择模型与存放目录，下载识别模型和分段模型。也可以选择已有的兼容 GGUF 文件，在此切换 Vulkan GPU 或 CPU 推理。

目前提供 **Qwen3-ASR 0.6B Q8** 和 **1.7B Q8**：0.6B 资源占用较低，1.7B 需要更多内存与显存。默认使用 0.6B。

### 2. 选择声音来源

在主窗口选择「系统声音」「麦克风」或「系统 + 麦克风」，再选择识别语言。可在 **设置 → 音频设备** 中指定麦克风和系统声音设备。

- 观看视频或记录电脑播放的内容：选择系统声音。
- 记录自己讲话：选择麦克风。
- 同时记录线上会议与自己的发言：选择系统声音和麦克风。

### 3. 使用实时字幕

点击左侧「实时字幕」打开悬浮窗，再点击播放图标开始识别。

字幕默认居中显示最近两行。鼠标移入可显示控件，移出后背景自动透明；点击历史图标向上查看过往字幕。展开历史时背景保持显示。

需要翻译时，点击字幕窗中的翻译图标，启用自动翻译，选择目标语言、显示方式和所用服务。

### 4. 记录会议与导入录音

选择音源和语言后，点击右上角「开始录制」。点击「结束会议」，应用会保存尾段内容。

在「设置 → 音频设备」中选择是否保留录音和录音音质。原音以 WAV 保存。使用 Opus 时，每路可选 64、32、24 或 16 kbps，压缩在会后进行，需要本机安装 FFmpeg。每路 64 kbps 时，双路录音每小时约 57.6 MB，实际大小随内容变化。回听时可同时听两路，也可单独听麦克风或系统声音。

#### 导入已有录音

点击左侧「导入录音」，选择本地文件。视频和多音轨文件只转写第一条音轨，时间从解码后的音频起点算起。格式支持取决于文件实际编码。

| 文件扩展名 | 解码方式 |
| --- | --- |
| WAV、FLAC | 内置解码 |
| MP3、M4A、AAC、WMA、M4B、MP4、MOV、3GP | 优先使用 Windows 媒体组件，无法解码时尝试本机 FFmpeg |
| OGG、OGA、Opus、WebM、MKA、MKV、AMR、AIFF、AIF、APE | 需要本机 FFmpeg |

可选的 FFmpeg 需支持 fd 输入协议。请将 ffmpeg.exe 所在目录加入 PATH 后重启言川，或用环境变量 YANCHUAN_FFMPEG 指定程序的绝对路径。应用不会下载解码器。

除 WAV 和 FLAC 外，导入时会先在本机解码，每小时音频约需 115 MB 临时空间，任务结束后释放。解码期间可以停止。打开未完成的文件会议，点击「继续转写」并重新选择未改动的原文件。应用会用原解码方式重新解码，再从已保存的进度继续识别。若原文件或解码结果无法确认，请从「导入录音」新建会议。

在左侧历史列表打开会议。点击标题旁的铅笔就地改名，按 Enter 保存。顶部的复制按钮会复制整场转写和总结，历史会议右侧的「更多操作」可删除对应会议。

会议、录音导入和独立字幕一次运行一种转写任务，切换前先停止当前任务。

### 5. 配置 AI 服务

打开左侧 **设置 → AI 连接 → 管理连接 → 新建连接**。选 DeepSeek、硅基流动、OpenAI、Anthropic 或 OpenRouter 预设可自动填写配置名称、API 地址和协议。使用自建服务或代理时，在「通用 API」中按服务要求选择 **Chat Completions**、**Responses** 或 **Anthropic Messages**，再填写地址、密钥和模型。

| 配置项 | 填写内容 |
| --- | --- |
| API 地址 | 服务商或自建服务提供的地址。 |
| API 密钥 | 对应服务的访问密钥。 |
| 模型 | 输入模型 ID，或点击获取模型列表后选择。 |

点击「保存并使用」即可将当前连接用于总结。可在 **设置 → 提示词模板** 中新建、复制、编辑和切换模板。

使用已登录的本机 Agent 时，在「新建连接」选择 **Codex** 或 **Antigravity (agy)**。配置会显示命令行程序的实际路径和当前默认模型。点击模型框旁的刷新图标可获取模型列表，留空则跟随 CLI 的默认模型。总结使用“保存并使用”选中的连接，问答可在输入区的模型菜单中另选连接和模型。Agent 调用云端模型时，请求中的转写会发送给对应服务。

点击主窗口顶部的「自动总结」设置间隔，默认每 **5 分钟**一次，可调整为 **1–120 分钟**。点击总结区域的「立即总结」可随时手动总结。

打开「会议问答」，在输入框下方的模型菜单里选择问答使用的连接、模型和思考强度。悬停上下文圆环可查看用量，点击后可调整容量、压缩早期对话或恢复完整聊天上下文。**Ctrl + Enter 发送，Enter 换行**。

会议全文能放进当前上下文时，言川与问题一起提交全文。超过容量时，会议助手按需搜索和读取原文，并保留时间戳引用。

### 6. 窗口与诊断

在 **设置 → 外观** 中切换浅色或深色，或开启「关闭窗口后保留在托盘」。录制时关闭主窗口，录制会继续。点击托盘图标可恢复窗口，右键选择「退出」可保存并退出。

遇到连接或问答问题时，可从 **设置 → 诊断 → 打开诊断日志** 查看状态和耗时。

### 数据保存位置

全新安装默认保存在 `%LOCALAPPDATA%\YanChuan`，会议与配置位于其中的 `data/`，模型默认位于 `models/`；模型也可以指定其他目录。已有旧版数据目录时会继续使用原位置。

会议记录以 SQLite 保存，同时生成可阅读的 Markdown 导出。会议标题下方一行右侧的文件夹图标可打开当前会议目录。

## 测试

在仓库根目录运行 `powershell -ExecutionPolicy Bypass -File scripts/test_all.ps1`，脚本会汇总各套件的结果和耗时。
追加 `-SkipClient` 可跳过 C# 客户端测试，追加 `-Only root-core,release` 可只运行指定套件。
推送或提交针对 `main` 的拉取请求时，GitHub Actions 运行相同脚本。见 [CI 工作流](.github/workflows/ci.yml)。

## 参与贡献

欢迎提交使用反馈、Bug 报告、功能建议和 Pull Request。

### 反馈问题

提交 Issue 时请附上应用版本、Windows 版本、显卡型号、声音来源、复现步骤，以及预期和实际结果。界面问题可以附截图；识别问题可提供适合公开的短音频与参考文字。

分享日志或示例前，请去掉 API 密钥、私人服务地址、会议隐私和个人路径。

### 提交改动

1. Fork 仓库并创建功能分支。较大的功能或结构调整先通过 Issue 讨论。
2. 按“从源码运行”准备环境，完成改动并运行相关模块的测试。
3. 提交 PR，说明解决的问题、改动内容及验证方式；界面改动附效果截图。

Windows 桌面版采用 **Tauri 2 + React 前端与独立 Rust 后台**。识别、采集、翻译和会议功能分别作为独立模块维护，界面通过 JSON Lines 客户端访问后台。

| 位置 | 主要职责 |
| --- | --- |
| `apps/desktop-tauri/` | Windows 主窗口、字幕悬浮窗与 Tauri 进程桥接。 |
| `rust/` | 桌面后台及识别、采集、翻译和会议模块。 |
| `apps/desktop-winui/`、`apps/desktop-backend/` | 上一版桌面实现，保留用于对照。 |
| `src/livecaptions_asr/` | 语音识别、音频解码与分段 API。 |
| `packages/` | 音频采集、会议保存、AI 服务、翻译和桌面服务。 |
| `tests/`、各模块的 `tests/` | 测试。 |
| `docs/`、`examples/` | 接口说明与组合示例。 |

开发细节可查阅[项目约定](AGENTS.md)、[架构说明](docs/decoupling.md)、[Python API](docs/python-api.md)和[桌面进程接口](docs/desktop-api.md)。安装包构建见[安装版说明](installer/README.md)，公开源码范围见[发布准备说明](docs/publication.md)。

## 致谢与交流

感谢以下开源项目、模型及其维护者，让言川能够实现本地语音识别、会议记录和桌面字幕。

### 开源模型

| 模型 | 在言川中的用途 |
| --- | --- |
| [Qwen3-ASR](https://github.com/QwenLM/Qwen3-ASR) | 使用 0.6B / 1.7B 模型进行本地语音识别。 |
| [Silero VAD](https://github.com/snakers4/silero-vad) | 检测音频中的人声活动，为分段提供依据。 |
| [Smart Turn](https://github.com/pipecat-ai/smart-turn) | 判断语音是否说完，辅助选择分段切分点。 |

### 开源项目

| 项目 | 在言川中的用途 |
| --- | --- |
| [CrispASR](https://github.com/CrispStrobe/CrispASR) / [GGML](https://github.com/ggml-org/ggml) | 原生语音识别运行时、GGUF 模型推理及 CPU / Vulkan GPU 支持。 |
| [ONNX Runtime](https://github.com/microsoft/onnxruntime) | 运行人声检测与语音端点判断模型。 |
| [Tauri](https://github.com/tauri-apps/tauri) / [React](https://github.com/facebook/react) | Windows 桌面窗口与前端。 |
| [markdown-it](https://github.com/markdown-it/markdown-it) / [KaTeX](https://github.com/KaTeX/KaTeX) | 总结、问答和笔记的 Markdown 与公式渲染。 |
| [Windows App SDK / WinUI 3](https://github.com/microsoft/WindowsAppSDK) | 上一版 Windows 桌面界面。 |
| [WinUIEx](https://github.com/dotMorten/WinUIEx) | 桌面窗口扩展与字幕悬浮窗的透明背景。 |
| [PyAudioWPatch](https://github.com/s0d3s/PyAudioWPatch) | Windows WASAPI 系统声音与麦克风采集。 |
| [Markdig](https://github.com/xoofx/markdig) | 总结、问答和笔记的 Markdown 解析。 |
| [CSharpMath](https://github.com/verybadcat/CSharpMath) / [SkiaSharp](https://github.com/mono/SkiaSharp) | LaTeX 数学公式渲染。 |
| [uv](https://github.com/astral-sh/uv) | Python 项目、依赖和独立虚拟环境管理。 |

也感谢为这些项目贡献代码、文档、模型和问题反馈的开发者。

### 社区交流

感谢 [LinuxDo（LINUX DO）](https://linux.do/) 社区的开放分享，也欢迎大家在社区交流言川的使用体验、本地模型与语音应用实践。

遇到问题或有功能建议，欢迎提交 [GitHub Issues](https://github.com/YUNDAN21/YanChuan/issues)；代码与文档改进欢迎提交 [Pull Request](https://github.com/YUNDAN21/YanChuan/pulls)。
