# 言川 Tauri 桌面前端

言川使用 Tauri 2、WebView2、React、TypeScript 和 Vite。主窗口与置顶字幕窗通过 Rust 壳层连接独立的 JSON Lines 后台。默认使用 `yanchuan-backend.exe`，也可以连接 Python 后台进行对照。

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

从仓库根目录构建 Rust 后台与桌面前端：

~~~powershell
cargo build --release --locked --manifest-path rust/Cargo.toml -p lc-backend
Set-Location apps/desktop-tauri
npm run tauri build -- --no-bundle -- --locked
~~~

Tauri 将 `npm run build` 生成的 `dist/` 嵌入 `YanChuan.exe`。使用已有的 Rust 后台和原生运行时启动，并指定独立的数据根目录：

~~~powershell
Set-Location -LiteralPath '<仓库根目录>'
$runRoot = Join-Path (Get-Location) "work/tauri/runs/manual-$([guid]::NewGuid().ToString('N'))"
& '<YanChuan.exe 路径>' --root (Get-Location).Path --data-root $runRoot --backend '<Rust 后端 exe 完整路径>' --native-library '<原生识别 DLL 路径>'
~~~

后台选择依次取 `--backend`、`YANCHUAN_BACKEND`、运行时 marker 的 `backend` 字段，最后默认 `rust`。`--backend` 接受 `rust`、`python` 或 exe 完整路径。使用 Python 后台时可通过 `--backend-python` 指定解释器。带运行时 marker 的便携版可省略 `--data-root`，应用优先使用现有的 `%LOCALAPPDATA%/LiveCaptions`，否则使用 `%LOCALAPPDATA%/YanChuan`。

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
