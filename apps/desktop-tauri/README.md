# 言川 Tauri 桌面前端

言川使用 Tauri 2、WebView2、React、TypeScript 和 Vite。主窗口与置顶字幕窗通过 Rust 壳层连接独立的 JSON Lines 后台。默认使用 `yanchuan-backend.exe`，也可以连接 Python 后台进行对照。

## 开发预览与检查

在 Windows 上准备 WebView2 Runtime、Node.js 及本项目锁定的 npm 依赖。构建原生程序还需要 Rust MSVC 工具链和 Visual Studio 2022 C++ Build Tools。迁移工作区的 `work/tauri/env.ps1` 用于加载本机工具链和离线环境。

从仓库根目录运行：

~~~powershell
. ./work/tauri/env.ps1
Set-Location apps/desktop-tauri
npm run check:ui
npm run build:preview
npm run dev
~~~

`check:ui` 先做 TypeScript 类型检查，再在 Node 中检查状态、事件、组件渲染和模拟应答。预览构建写入 `work/tauri/t1b/ui-dist`。在普通浏览器打开 `http://127.0.0.1:5174` 可使用模拟会议、历史和字幕。用 `?chat` 直接打开问答，用 `?captions` 直接打开字幕窗。

## 构建并启动桌面应用

原生整合阶段在 `apps/desktop-tauri` 运行：

~~~powershell
npm run tauri build -- --no-bundle -- --locked --offline
~~~

Tauri 将 `npm run build` 生成的 `dist/` 嵌入 `YanChuan.exe`。使用已有的 Rust 后台和原生运行时启动，并指定独立的数据根目录：

~~~powershell
Set-Location -LiteralPath '<仓库根目录>'
$runRoot = Join-Path (Get-Location) "work/tauri/runs/manual-$([guid]::NewGuid().ToString('N'))"
& '<YanChuan.exe 路径>' --root (Get-Location).Path --data-root $runRoot --backend '<Rust 后端 exe 完整路径>' --native-library '<原生识别 DLL 路径>'
~~~

后台选择依次取 `--backend`、`YANCHUAN_BACKEND`、运行时 marker 的 `backend` 字段，最后默认 `rust`。`--backend` 接受 `rust`、`python` 或 exe 完整路径。使用 Python 后台时可通过 `--backend-python` 指定解释器。带运行时 marker 的便携版可省略 `--data-root`，应用优先使用现有的 `%LOCALAPPDATA%/LiveCaptions`，否则使用 `%LOCALAPPDATA%/YanChuan`。

启动参数和窗口行为以迁移工作区中的 `work/tauri/contract.md`（v3）和 `work/tauri/commands.md` 为准。`work/tauri/contract-v2.md` 记录试验版启动和测量约定。后端 JSON Lines 接口见 [桌面协议](../../docs/desktop-api.md)。

## 无声联调

原生验收在 Windows 桌面上执行，每次使用独立的 `--data-root` 和 `--report <json>`。

- `--verify-startup` 等待首屏会议列表渲染后退出。用 `--verify-exit` 检查显式退出和后台收尾。
- `--verify-pcm <wav>` 使用音频样本验证文件转写、历史重开、字幕呈现和剪贴板。报告 `stages` 从自检开始计时，启动跟踪另从进程创建计时。核对报告的 `success`、进程退出码和 `backend_closed` 阶段。
- `--scene meeting` 打开最新会议。`--scene captions` 打开处于停止状态的字幕窗，冷启动时显示最近会议的已保存原文。阶段 `scene_ready` 到达后窗口保持打开，供截图。

如需记录各阶段的时间，将 `YANCHUAN_STARTUP_TRACE` 设为本次运行的 JSON Lines 输出路径。迁移工作区从仓库根目录运行发布检查：

~~~powershell
uv run --project apps/desktop-backend --no-sync python work/rust/check_pub_nolocal.py
~~~
