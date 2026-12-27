# 言川 · Windows 安装包

英文品牌名 **YanChuan**。安装窗口、开始菜单、桌面快捷方式和 Windows 应用列表显示“言川”，程序为 `YanChuan.exe`，安装包命名为 `YanChuan-<版本>-Setup-x64.exe`。

全新安装默认位于 `%LOCALAPPDATA%\Programs\YanChuan`，可自行选择目录。v0.6.0 随包提供 Tauri 前端、Rust 后台和原生识别运行库。安装与运行需要 Microsoft Edge WebView2 Evergreen，模型另行下载，API 密钥、本地配置和会议不进入安装包。

新用户的数据保存在 `%LOCALAPPDATA%\YanChuan`。已有 `%LOCALAPPDATA%\LiveCaptions` 时应用继续使用原目录，会议、模型、自定义路径与 API 配置保持原值。内部注册键保留旧标识，用于识别原安装位置并原位更新；升级时检查新旧 EXE 的文件占用，要求先退出应用，安装新程序后仅删除明确列出的旧入口文件与快捷方式。

旧版 Python 运行目录没有逐文件安装清单，Tauri 和 WinUI + Rust 升级都会完整保留该目录。卸载使用明确程序文件清单，不递归删除安装根目录，不删除用户数据或额外保存的模型文件。

## 构建 Tauri + Rust 安装包

先按[桌面构建步骤](../apps/desktop-tauri/README.md#构建并启动桌面应用)构建后台、voice-worker 和前端，运行 `scripts/prepare_tauri_runtime.py` 生成构建戳并布置独立声纹运行库。用 `scripts/package_desktop_tauri.py` 将已构建的 `YanChuan.exe`、同目录的 `YanChuan.build.json`、Rust 后台和运行库组装为便携目录与 ZIP。构建戳记录前端 EXE 的大小、UTC 修改时间和内嵌入口资源路径。`--target-dir` 指定包含 `release/` 的 Cargo 目标目录。载荷通过检查后，可用 NSIS 3.13 生成安装包。下例中的工具和构建路径按环境填写。

```powershell
$package = 'work/tauri/t4/dist/YanChuan-0.6.0-win-x64'
$setup = 'dist/YanChuan-0.6.0-Setup-x64.exe'
.venv/Scripts/python.exe -B -X utf8 scripts/package_desktop_tauri.py --target-dir '<Tauri 目标目录>' --rust-exe '<yanchuan-backend.exe 路径>' --output $package
if ($LASTEXITCODE -ne 0) { throw '便携版构建失败' }
uv run --project apps/desktop-backend --no-sync python scripts/package_installer_tauri.py --package $package --compiler '<makensis.exe 路径>' --output $setup --build-directory 'work/installer-build/tauri'
```

便携目录保留在 `work/tauri/t4/` 内，以符合 `scripts/verify_portable_tauri.py --package $package` 的隔离要求。Rust 依赖声明合并后台、声纹进程和 Tauri 壳层的依赖。Tauri 载荷检查 DLL 白名单、第三方声明、文件路径与大小、内嵌资源和凭据模式。`--ort-dir` 和 `--vc-redist` 可指定 ONNX Runtime 和 Visual C++ 运行库来源。安装包编译日志保存在构建目录的 `compile.log`。

## 上一版 WinUI + Python 构建

工具使用项目内已准备的 NSIS 3.13，许可证与帮助位于 `work/installer-tools/`。工具本身不进入发布包。

```powershell
uv run --project apps/desktop-backend --no-sync python scripts/package_desktop.py --no-archive --output dist/YanChuan-0.3.0-win-x64
uv run --project apps/desktop-backend --no-sync python scripts/package_installer.py --package dist/YanChuan-0.3.0-win-x64 --compiler work/installer-tools/nsis/nsis-3.13/Bin/makensis.exe
```

脚本检查 DLL 白名单、文件路径和大小、排除模型及本地配置，并扫描真实本地凭据。发布清单只记录路径和大小，不计算或比较文件哈希。构建日志位于 `work/installer-build/`，安装包旁附 JSON 体积和构建记录。当前未配置代码签名。

### 上一版安装包验证

`tests/release/test_installer.py` 覆盖清单、凭据扫描、安装路径转义、精确卸载、中文品牌与旧安装识别。

`scripts/verify_installer.py` 使用项目验证目录中的临时安装位置和隔离的 LOCALAPPDATA，检查文件存在及大小、快捷方式、卸载注册、重复安装、占用拒绝、后台握手、DLL 加载及卸载后数据保留。检测到现有正式安装或同名快捷方式时停止，不操作用户安装。该脚本不计算文件哈希，不打开设备或播放声音。

```powershell
uv run --project apps/desktop-backend --no-sync python scripts/verify_installer.py --installer dist/YanChuan-0.3.0-Setup-x64.exe --package dist/YanChuan-0.3.0-win-x64 --output data/verification/yanchuan-installer
```

## WinUI + Rust 对照构建

Rust 版载荷包含 WinUI 和 `backend/yanchuan-backend.exe`。启动时，WinUI 从 `yanchuan.runtime.json` 选择包内后台。ONNX Runtime 1.31.x、VS2022 x64 CRT 及其许可证放在 `backend/`，CrispASR 和 GGML 放在 `backend/native/`。Rust 依赖的许可证记录在 `THIRD-PARTY-RUST.json` 和 `THIRD-PARTY-RUST-NOTICES.txt`。载荷排除 Python 运行时、模型、会议和本地配置。凭据检查按模式扫描载荷，发布清单记录文件路径和字节数。

### 构建 Rust 载荷和安装包

在仓库根目录的 PowerShell 中执行。准备已还原自包含 WinUI 发布依赖的 MSBuild 环境、Windows x64 MSVC Rust 工具链、离线 Cargo 缓存、VS2022 x64 CRT 和 NSIS 3.13。下例使用项目的 Cargo 缓存和已有的 NSIS，按实际位置设置 `$compiler`，输出目录和安装包名中的版本应与 `LiveCaptions.csproj` 一致。

```powershell
$package = 'dist/YanChuan-0.3.0-rust-win-x64'
$setup = 'dist/YanChuan-0.3.0-rust-Setup-x64.exe'
$build = 'work/installer-build/YanChuan-0.3.0-rust-Setup-x64'
$compiler = (Resolve-Path -LiteralPath '..\LiveCaptions\work\installer-tools\nsis\nsis-3.13\Bin\makensis.exe').Path

uv run --project apps/desktop-backend --no-sync --offline python scripts/package_desktop_rust.py --no-restore --no-archive --output $package --cargo-home work/rust/cargo-home
if ($LASTEXITCODE -ne 0) { throw 'Rust 载荷构建失败' }
uv run --project apps/desktop-backend --no-sync --offline python scripts/package_installer_rust.py --package $package --compiler $compiler --output $setup --build-directory $build
if ($LASTEXITCODE -ne 0) { throw 'Rust 安装包构建失败' }
```

载荷脚本会调用 MSBuild 发布 WinUI，并以离线、锁定依赖的方式编译 `lc-backend`。保留 `--no-archive` 可只生成供 NSIS 使用的目录，去掉该参数会另生成 ZIP。已有的 Release 后台可用 `--rust-exe` 指定。ONNX Runtime 默认取自桌面后端 `.venv` 的 `onnxruntime` 包，可用 `--ort-dir` 指定其他 1.31.x 资产目录。CRT 按 `--vc-redist`、`VCToolsRedistDir`、`vswhere.exe` 的顺序查找。NSIS 编译日志位于 `$build/compile.log`，体积和编译记录附在安装包旁的同名 JSON 中。

### 无声验证 Rust 载荷

从仓库根目录运行下列命令。用已有模型目录替换 `$models` 的占位值。每轮使用新建的验证目录以隔离数据。验证脚本从载荷启动 Rust 后台，检查公开 PCM 的转写和实际加载的 CrispASR、ONNX Runtime 路径。

```powershell
$models = (Resolve-Path -LiteralPath '<已有模型目录>').Path
$verify = 'work/rust/step4/runs/portable-rust'
uv run --project apps/desktop-backend --no-sync --offline python scripts/verify_portable_rust.py --package $package --model-store $models --audio data/samples/long-public-zh.wav --data-root "$verify/data-root" --report "$verify/verify.json"
```
