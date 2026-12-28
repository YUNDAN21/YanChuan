# 言川 Tauri 桌面前端

言川使用 Tauri 2、WebView2、React、TypeScript 和 Vite。主窗口与置顶字幕窗通过 Rust 壳层连接独立的 JSON Lines 后台。默认使用 `yanchuan-backend.exe`，也可以连接 Python 后台进行对照。

## 声纹管理

1. 在「设置 → 发言人识别」中开启「自动区分发言人」。如需自动匹配姓名，请选择模型文件夹或下载声纹识别模型，启用本机声纹识别。开会前可在「参会人」中填写本次名单。
2. 名单留空时，自动匹配本机声纹库中的所有人。填写后，仅匹配名单内的参会人。「自动」表示自动识别的姓名。「可能是」仅供参考，不写入导出文件。
3. 点击发言人标签可更改本句归属。点击「修改姓名」会更新这个人在本场会议中的所有发言。打开「名单与分组」可整组指定发言人，已单独指定的发言会保留。
4. 在转写工具栏中选择「识别发言人」，在「本场识别」中查看结果。使用原录音或导入文件时，点击「开始识别」或「重新识别」。保存声纹时，选择同一人在不同时间的 2～3 段清晰发言，确认姓名后点击「保存声纹」。评分综合考虑清晰度、有效时长、同组声音的相似度以及与其他组的差异。
5. 在「声纹库与模型」中可查看声纹样本、修改姓名、撤销上次更新或删除声纹。手动确认的样本不会自动替换。后续样本需在另外两场会议中得到验证，才会用于识别。每人最多保留 10 段手动确认或已验证的样本，另加 4 段待验证样本。

要为新成员添加声纹，请打开「设置 → 发言人识别 → 声纹库与模型」，点击「添加声纹」。选择一场有录音的历史会议后，可按发言人查看推荐片段，或搜索原文手动选段。也可以导入录音或用麦克风录制。试听并确认选中的片段都来自同一人，再填写姓名并保存。此操作不会改动原会议的分组和姓名。

声纹保存在数据目录的 `voiceprints.sqlite3`，由 Windows 当前用户的 DPAPI 保护。声纹库不保存原始音频。历史会议中的姓名单独保存，删除声纹不影响已保存的会议记录。未保留录音时，会后自动识别仅使用本场已有的声音特征，切换会议后无法再试听或重新选择片段。缺少模型时仍可使用匿名分组。

## 会后调整分段

在支持修改正文的已结束会议中，点击「修改 → 拆分本句」。点击正文中的分界位置，确认前后两句及发言人。有录音时可试听分界前后各最多 3 秒，拖动滑块或以 0.1 秒为单位微调。找不到明显停顿时，程序会按文字位置估算时间。原始录音保持不变。

同一音源、时间相邻且不跨总结范围的发言可合并。最近一次分段可以从相关句子的「修改」中撤销。再次调整分段、修改相关正文、更新发言人、重新识别或生成新总结后，之前的撤销可能失效。已有总结与问答正文不会随分段自动改写。

## 自定义词库

使用 Rust 后台时，依次打开「设置 → 识别模型 → 管理词库…」。默认不启用，打开「启用词库」并保存后，从下个新片段开始生效。已经开始识别的片段继续使用原设置，已确认的文字不会改变。可以直接添加，也可以批量导入。

- 点「添加词条」，填写标准词。已知模型容易写错时，补填左边的易错写法。
- 点「导入文件…」，选择不超过 1 MB 的 UTF-8 TXT 或 TSV 文件，也可以粘贴多行。核对预览，点「追加到词库」，最后点「保存」。重复或冲突时可以在预览中修正。
- 通用词库适合常用词。点「新建专题」可按项目整理词条，在「识别时使用」中选择只用通用词库，或叠加一个专题。「正在编辑」只决定手填和导入的位置，不会自动启用该专题。选中专题后可改名或删除。
- 点「导出与备份…」可将正在编辑的词库导出为 TXT 或 TSV。要同时保留全部专题、选择和开关，请用「备份为 JSON」。恢复时选择 JSON 备份，先核对条数再替换草稿，最后点「保存」。导出文件为明文，请妥善保管。

每行一个词条，允许单独的标准词，也可以用箭头、`->` 或制表符分隔两列。

```text
灵枢
延川字幕 → 言川字幕
言传字幕 → 言川字幕
```

「识别时提示标准词」在解码前把标准词提供给本地模型。「保守提示」会在没有命中完整标准词时关闭提示再识别一次，耗时可能增加。相似词仍可能误识。只想按规则纠错时可关闭识别提示，只有标准词的条目将暂不生效。

明确纠错在识别完成后按指定写法匹配。建议使用「延川字幕」这样的完整短语，减少改错地名或人名的机会。点「查看纠错记录」可对照当前会议或本次独立字幕的原始解码结果与纠错结果。词库改变不会回写历史会议。

[本地验证记录](../../docs/desktop-local-validation.md)列出了同一批音频下的命中、误改、字错率、耗时和发言人分组结果。

## 参会人名单与发言人分组

参会人名单支持每行一个姓名，也可使用顿号或逗号分隔。启用本机声纹识别后，名单留空时匹配全部已保存的声纹，填写后仅匹配名单内的参会人。

在「名单与分组」中，选择「保存名单」可更新参会人。原分组可编辑时，按钮显示为「保存名单与原分组」，保存后同步更新历史记录和导出内容。选择「不指定姓名」可取消原分组的指定姓名。点击单句的编号或姓名，进入「名单与分组」可调整本句所属分组。已手动指定姓名的发言需先恢复自动识别。会后分组与原分组独立编号，整组改名立即生效。

如需匿名分组，请在「声纹库与模型」中关闭「启用本机声纹识别」。关闭后，程序根据本次声音和停顿在本机分组，不跨录音匹配姓名。短句、音色相似、噪声、缺少停顿和同时说话可能导致漏分或错分。重要记录请核对原话和发言归属。

## 开发预览与检查

在 Windows 上准备 WebView2 Runtime、Node.js 和 npm。构建原生程序还需要 Rust MSVC 工具链和 Visual Studio C++ Build Tools。资源已经缓存的环境可以离线构建。

从仓库根目录运行：

~~~powershell
Set-Location apps/desktop-tauri
npm ci
npm run check:ui
npm run dev
~~~

`check:ui` 先做 TypeScript 类型检查，再在 Node 中检查状态、事件、组件渲染和模拟应答。在普通浏览器打开 `http://127.0.0.1:5174` 可使用模拟会议、历史和字幕。用 `?chat` 直接打开问答，用 `?captions` 直接打开字幕窗。

## 构建并启动桌面应用

在仓库根目录使用新的构建目录。后台和独立的声纹进程都需要显式构建。

~~~powershell
cargo build --release --locked --manifest-path rust/Cargo.toml -p lc-backend -p lc-voice --bins
Push-Location apps/desktop-tauri
npm run tauri build -- --no-bundle -- --locked
Pop-Location
.venv/Scripts/python.exe -B -X utf8 scripts/prepare_tauri_runtime.py --frontend apps/desktop-tauri/src-tauri/target/release/YanChuan.exe --index apps/desktop-tauri/dist/index.html --backend rust/target/release/yanchuan-backend.exe --worker rust/target/release/voice-worker.exe --runtime '<声纹运行库目录>'
~~~

使用自定义目标目录时替换上述路径。声纹运行库目录须包含 `sherpa-onnx-c-api.dll`、`onnxruntime.dll`、`onnxruntime_providers_shared.dll`、`sherpa.LICENSE` 和 `ort.LICENSE`。脚本将这五个文件和 worker 放入后台旁的新 `voice/`，并根据最终 EXE 和前端入口生成同目录的 `YanChuan.build.json`。重新准备时选择尚无 `voice/` 的后台输出目录。

Tauri 将 `npm run build` 生成的 `dist/` 嵌入 `YanChuan.exe`。使用已有的 Rust 后台和原生运行时启动，并指定独立的数据根目录：

~~~powershell
Set-Location -LiteralPath '<仓库根目录>'
$runRoot = Join-Path (Get-Location) "work/tauri/runs/manual-$([guid]::NewGuid().ToString('N'))"
& '<YanChuan.exe 路径>' --root (Get-Location).Path --data-root $runRoot --backend '<Rust 后端 exe 完整路径>' --native-library '<原生识别 DLL 路径>'
~~~

后台选择依次取 `--backend`、`YANCHUAN_BACKEND`、运行时 marker 的 `backend` 字段，最后默认 `rust`。`--backend` 接受 `rust`、`python` 或 exe 完整路径。使用 Python 后台时可通过 `--backend-python` 指定解释器。带运行时 marker 的程序可省略 `--data-root`。默认优先使用现有的 `%LOCALAPPDATA%/LiveCaptions`，否则使用 `%LOCALAPPDATA%/YanChuan`。

本地隔离试用时，可在可写的独立程序目录中为 `yanchuan.runtime.json` 增加布尔字段 `"portable_data": true`。此时设置、会议、日志和 WebView2 缓存保存在程序目录的 `local-data` 下。启动时忽略 `YANCHUAN_BACKEND`，按运行时配置选取随附后台。显式传入的 `--data-root` 和 `--backend` 仍优先。首次启动不会复制日用版数据或模型。

后端 JSON Lines 接口见[桌面协议](../../docs/desktop-api.md)。

## 无声联调

原生验收在 Windows 桌面上执行，每次使用独立的 `--data-root` 和 `--report <json>`。

- `--verify-startup` 等待首屏会议列表渲染后退出。用 `--verify-exit` 检查显式退出和后台收尾。
- `--verify-pcm <wav>` 使用音频样本验证文件转写、历史重开、字幕呈现和剪贴板。报告 `stages` 从自检开始计时，启动跟踪另从进程创建计时。核对报告的 `success`、进程退出码和 `backend_closed` 阶段。
- `--scene meeting` 打开最新会议。`--scene captions` 打开处于停止状态的字幕窗，冷启动时显示最近会议的已保存原文。阶段 `scene_ready` 到达后窗口保持打开，供截图。

如需记录各阶段的时间，将 `YANCHUAN_STARTUP_TRACE` 设为本次运行的 JSON Lines 输出路径。从仓库根目录运行发布检查：

~~~powershell
uv run --project apps/desktop-backend --no-sync python scripts/check_publication.py
~~~
