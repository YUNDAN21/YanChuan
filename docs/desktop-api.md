# 桌面服务与进程协议 v1

从 v0.4.0 起，Tauri 前端经 JSON Lines 调用 `rust/crates/lc-backend`，后台组合 `lc-service` 和独立的识别、采集、翻译与会议模块。上一版 WinUI + Python 也使用此协议，Python 服务仍可作为库调用。核心模型适配器保持独立。

## 通信

每行一个 UTF-8 JSON 对象，换行由 JSON 转义。父进程启动后先请求 `hello`：

```json
{"id":1,"method":"hello","params":{}}
{"type":"response","id":1,"result":{"protocol":1,"configuration":{},"snapshot":{}}}
{"type":"event","seq":1,"session_id":"session-id","name":"state","payload":{"state":"preparing","mode":"meeting","active":true}}
```

响应通过 ID 关联，设备枚举、API 模型查询和本地模型清单均可异步完成，响应可能乱序。清单检查不占用控制读取线程，停止指令可独立处理。错误为 `{"type":"response","id":1,"error":{"code":"request_failed","message":"..."}}`。事件顺序号在进程内单调递增；会话 ID 每次开始更新。快照包含当前顺序号，客户端按顺序应用事件，修订字幕原位更新而不是重复追加。

配置只通过父子管道提供给本地编辑器，不进入日志或导出。stdout 不是诊断输出；stderr 不承载请求。退出先请求 `shutdown` 并等待响应和进程结束；父进程异常关闭时 stdin EOF 同样收尾。

Tauri 启动时连接后台并读取会议列表，音频设备按需在设置页枚举。重连后重新获取状态，启动时按需等待首次转写才加载识别模型。设置 `YANCHUAN_STARTUP_TRACE` 为显式文件路径，可记录窗口激活、后台就绪和会议列表就绪等阶段的启动秒数与 PID。`--verify-startup` 和 `--verify-exit` 可验证启动与退出，验证时使用独立的 `--data-root`。详见[桌面开发说明](../apps/desktop-tauri/README.md)。

字幕窗按窗口宽度与显示模式呈现确认历史、待定字幕和译文。撤回或修订译文时，客户端以当前事件投影为准。

## 方法

| 方法 | 参数 / 返回 |
| --- | --- |
| `hello` | 协议版本、配置、状态快照。仅当顶层 `speakers` 为 true 时启用发言人识别功能 |
| `snapshot` | 活动任务、会议、字幕、总结状态及顺序号 |
| `devices.list` | 设备 ID、名称、kind；不打开录音 |
| `session.start` | `mode` 取 meeting / file / captions，另有 `title`、`file`（仅 file）、`selection`。Rust 新建会议或导入文件时可选 `participants` |
| `lexicon.get` | 返回通用词库及全局开关。词库内容不随配置、快照或普通事件广播 |
| `lexicon.save` | 用 `lexicon` 更新通用词库及全局开关，保留所有专题 |
| `lexicon.book` | 返回 `revision`、`universal`、`groups`、`active_group`、`cues` |
| `lexicon.saveBook` | 提交完整的 `book`，检查修订号与有效词条后原子保存，返回新版本 |
| `speakers.update` | `meeting_id` 与完整 `settings`，更新名单及分组 |
| `speakers.correct` | `meeting_id`、发言人设置的版本号 `revision`、`entry_id`、`scope`，指定姓名时传 `name` |
| `speakers.analyze`、`speakers.cancel` | 当前 `meeting_id`，取消时还要传 `generation` |
| `voiceprints.list` | 返回启用状态、模型目录、下载进度、库版本、当前任务和样本元数据 |
| `voiceprints.configure`、`voiceprints.download` | 库 `revision`，配置时还需要 `enabled` 和绝对目录 `models` |
| `voiceprints.clip`、`voiceprints.enroll` | 当前会议和任务编号，试听按片段 ID，建档需提交选样及姓名 |
| `voiceprints.recordings`、`voiceprints.excerpts` | 列出可用的历史录音，按 `meeting_id` 获取片段和临时 `token`。可选 `auto` 请求推荐，`refresh` 请求重新分析 |
| `voiceprints.recommendations`、`voiceprints.preview`、`voiceprints.release` | 按 `token` 查询推荐进度或取消分析（`cancel`），试听另传片段 `id`，结束选段时释放临时数据 |
| `voiceprints.add` | 传库版本 `revision` 和姓名 `name`。历史会议传 `token` 和选中的 `ids`，导入录音和麦克风录音传 `clips`（每段含 `start` 和 `pcm`）。不改动原会议 |
| `voiceprints.rename`、`voiceprints.forget`、`voiceprints.undo` | 库 `revision`，前两项传档案编号 `person`，改名另传 `name` |
| `transcript.review`、`transcript.edit` | 当前会议与发言 ID，更正时附带修订号与操作 |
| `transcript.segments` | Rust 接收 `meeting_id`，查询分段修订号、可撤销操作与涉及的发言。可选 `entry_id` 获取该句每 20 ms 的录音能量，或传 `edit` 执行 `split`、`merge`、`undo`。操作成功后推送 `meeting.resegmented`，更新本场会议快照并保留问答。拆分位置按 UTF-16 偏移，时间按录音起点计算秒数。 |
| `lexicon.review` | Rust 接收当前会议的 `meeting_id`，返回已明确纠错的记录。独立字幕省略此参数 |
| `speakers.update` | Rust 接收当前 `meeting_id` 和完整的 `settings`，返回更新后的 `speakers` |
| `session.stop` | 可选 `cancel`；默认停止采集并确认尾句 |
| `session.source` | `source`: system / microphone / both；`session_id`: 当前录音会话 ID；返回已确认音源、待切换音源和 switching |
| `meetings.list` | 已保存会议元数据与目录 |
| `meetings.open` | `directory`，只打开当前记录根目录下已有 SQLite 会议 |
| `meetings.rename` | `title`，非空单行名称；返回更新后的元数据，同步磁盘导出并保留目录 |
| `meetings.delete` | `directory`；永久删除指定会议目录，返回 id/title/directory/current；当前会议录音或总结中拒绝删除 |
| `meetings.content` | `kind`: all / transcript / summaries，返回 `text`，包含全部已确认内容 |
| `meetings.export` | 从 SQLite 重试写入 Markdown / JSON；返回 `success` 与 `error`，不调用 AI |
| `chat.list` | 当前会议的 `meeting_id`、按 ID 排序的 `messages`、上下文状态及可空的 `preview` |
| `chat.usage` | 可选 `question`（输入框草稿）；返回 meeting_id、estimated_tokens、reserved_tokens、total_tokens、context_tokens 和 over_budget，不调用 AI |
| `chat.compress` | `meeting_id`；后台压缩早期聊天，返回会议与请求 ID；保留最近两轮原始问答 |
| `chat.context.reset` | `meeting_id`；恢复完整聊天上下文，不删除消息，不改变会议原文 |
| `chat.send` | `question`；立即返回 `meeting_id`、`request_id`、`estimated_tokens`，推理在独立线程执行 |
| `chat.cancel` | 可选 `request_id`，停止当前会议的等待并丢弃迟到结果，本地 Agent 请求同时结束对应的 CLI 进程 |
| `chat.configure` | 部分更新：可选 `api_profile_id`、整数 `context_tokens`（最小 8192）、`model`、`reasoning_effort`；未传字段保持当前值 |
| `summary.request` | 是否有未总结内容；成功后保存并推进检查点 |
| `schedule.set` | 整数 `minutes` 1–120、`automatic` |
| `configuration.get` | 本地配置，含 API 密钥，勿记录 |
| `recordings.preview` | `mode`: none / recent / all，整数 `count`（1–999，默认 10）；返回 `token`、`deletion_count`、`total_bytes`，不保存、不删除 |
| `recordings.read` | Rust 桌面端在 `hello.playback` 为 true 时可读取当前会议录音。传入 `meeting_id`、字节偏移 `offset` 和长度 `length`（0 至 131072），返回文件总字节数 `size`、媒体类型 `mime` 和字节数组 `bytes`。长度为 0 时只读文件信息。录制及转写期间不可用，导入文件需与原文件记录相符 |
| `recordings.configure` | 沿用预览的 `mode`、`count` 和 `confirmation` token。Rust 桌面端可另传每路码率 `kbps`，省略时保留原音质。有待删除录音时须确认且清理范围未变化，成功后保存设置并清理 |
| `profiles.save` | `profiles` 列表和 `selected_id`，先校验再原子保存 |
| `profiles.select` | 配置 `id`；当前总结任务保持旧客户端快照 |
| `profiles.models` | `base_url`、`api_key`、`protocol`；返回去重排序的模型 ID 列表，允许使用未保存草稿，不需要填写 model |
| `profiles.agent_version` | `connection` 为 `codex` 或 `agy`，可选 `executable`；返回已安装 CLI 的版本，允许使用未保存草稿 |
| `profiles.agent_catalog` | `connection`、可选 `executable` 及 `include_models`，返回实际路径、CLI 默认模型、可选模型 ID 和名称，以及查询警告 |
| `templates.save` | `templates` 列表和 `selected_id`，草稿保存前不影响现有配置 |
| `templates.defaults` | 四种预置正文 |
| `appearance.set` | `mode`: light / dark |
| `window.configure` | 布尔值 `close_to_tray`；保存关闭主窗口后的行为，不改变录音或任务状态 |
| `captions.configure` | `enabled`、`display_mode`（original / bilingual / translated）、`target_language`（zh / ja / en）、可空 `api_profile_id` |
| `captions.watch` | 布尔值 `enabled`，订阅或关闭悬浮字幕；返回当前订阅状态 |
| `subtitle.split` | `text`、可用 `width`、前端实测 `glyph_widths`；返回保持原文的语义短行 |
| `shutdown` | 停止采集、等待尾句和当前总结、关闭存储，返回 closed |

`selection` 包含 `source`（system / microphone / both）、`language`（auto / zh / ja / en）、可空的 `microphone_id` / `system_id`。设备采集使用有界 PCM；文件由核心逐段解码与识别。

会议处于 recording 时可调用 `DesktopService.set_source(source, session_id=...)`，JSONL 对应 `session.source`。请求只排队，设备操作在采集线程进行；一次只允许一个待切换请求。新设备打开成功后发送确认事件，失败时返回原音源与错误，录音继续。加载、停止、文件导入或独立字幕状态拒绝此会议指令；会话 ID 防止过期请求影响下一场会议。切换保持同一会议、模型、识别流及时间轴，使用本次开始时选定的设备 ID。

配置项包含 `id`、`name`、`model` 和 `connection`。`connection` 默认 `http`，适用于已有配置；HTTP 项使用 `base_url`、`api_key` 与 `protocol`（`chat_completions` / `responses` / `anthropic`）。本地 Agent 项使用 `connection` 值 `codex` 或 `agy`，可选 `executable` 完整路径，留空从本机查找 CLI。总结和问答分别选择配置 ID。模板项包含 `id`、`name`、`prompt`。

`local_agent_catalog()` 使用 Codex 的 `config/read`、`model/list`，或 agy 的 `--print /model` 和 `models` 获取信息。返回的 `default_model` 供界面显示，配置中的空模型仍跟随 CLI。传 `include_models=false` 只查询实际路径和默认模型。

`LocalAgentClient` 通过现有的 `SummaryClient` 和 `ChatClient` 契约接入。每次模型调用按行读取独立进程的 UTF-8 JSON 事件。Codex 使用 App Server 的临时会话和 `item/agentMessage/delta`，agy 使用 headless 流的 `agent_response` 文本增量。`MeetingAgent` 从生成中的 JSON 提取回答正文，完成后核对引用并保存。字幕翻译使用 HTTP 连接。 [Codex App Server](https://learn.chatgpt.com/docs/app-server) [agy Headless 模式](https://antigravity.google/docs/cli/headless/)

`configuration.close_to_tray` 默认 false，持久化在不含密钥的 `data/meeting-appearance.json`，与主题相互保留。开启后关闭主窗口只隐藏到托盘，录音和已打开的字幕窗口继续运行。托盘点击/双击恢复主窗口，右键提供“打开言川”和“退出”；显式退出调用原有后端收尾流程，停止采集、保存尾句并释放模型后关闭窗口和托盘。托盘由 WinUI 层基于已有 WinUIEx 实现，Python 仅保存偏好，不控制 Windows 通知区域。

## Rust 后台的自定义词库

词库保存在数据根目录下的 `data/asr-lexicon.json`。没有这个文件时总开关关闭。旧版词条会作为通用词库读取。保存后，实时转写、独立字幕、文件导入和续写都从下一次开始识别的新片段起使用新版本。同一片段的临时字幕、最终解码、无提示重试和明确纠错使用同一版。已确认的文字保持原样。下面的兼容请求包含一个标准词和一个明确纠错规则。

```json
{
  "id": 1,
  "method": "lexicon.save",
  "params": {
    "lexicon": {
      "enabled": true,
      "hints": true,
      "guarded": true,
      "entries": [
        {"standard": "灵枢"},
        {"alias": "延川字幕", "standard": "言川字幕"}
      ]
    }
  }
}
```

新版界面通过 `lexicon.book` 读取全部设置。返回的 `universal` 沿用上述 `lexicon` 结构。`groups` 是最多 32 个 `{name, entries}` 对象组成的数组，名称不区分大小写，最长 32 字。`active_group` 为专题原名或 `null`。提交 `lexicon.saveBook` 时把修改后的完整对象放进 `params.book`，保留原修订号。若其他窗口已保存，后台返回 `stale_lexicon`，应重新读取再合并。普通日志、启动参数和广播都不携带专题名称。

- 识别使用通用词库加至多一个专题，合计条数限制针对所有词库，提示字节限制针对本次组合。每个专题分别与通用词库检查冲突，互斥专题允许为同一易错写法设置不同的标准词。
- `cues` 可省略，最多填 32 个场景词。设置后，初次识别命中场景词才应用提示和规则。此时若同时启用 `hints` 和 `guarded`，临时字幕只解码一次，确认正文保留初次读法。核对接口的 `unprompted` 表示未提示的读法，`suggestion` 表示待人工确认的建议，两者都可能省略。
- 未设置场景词时，`hints` 让 Qwen3-ASR 在解码前收到去重后的标准词上下文。没有单词权重。开启 `guarded` 后，若本次解码没有命中任何完整标准词，后台再做一次无提示识别并使用第二次结果。该选项增加耗时，也无法避免完整同音词的误识。旧客户端省略 `guarded` 时使用单次提示。
- `alias` 可为空。非空时，后台在选定的原文中按大小写精确、最长优先匹配，仅执行一遍。两个汉字的易错写法要求独立出现，英文标识符检查边界。规则不跨已确认的识别窗口，不扩展同音字。关闭 `hints` 时，只有填写易错写法的规则可以改动文字。
- 最多 1000 条，每个字段最多 64 个字符，非空易错写法至少含两个文字或数字。启用识别提示时最多 64 个不同的标准词，按英文逗号和空格拼接后不超过 512 个 UTF-8 字节。不同易错写法可对应同一标准词，拒绝重复规则、冲突和易错写法同时作为标准词的配置。
- 本地转写、字幕和送入翻译的文本使用同一结果。明确纠错的原文随会议写入 SQLite，独立字幕仅在内存保留。`lexicon.review` 返回含 `start_seconds`、`original`、`text` 的数组。`original` 是所采用的模型解码结果，可能已经受识别提示影响。

## 选中一处更正和撤销

新版桌面端新建的会议在 `MeetingData.edits` 中按正文行编号提供 `revision`、`can_undo` 和 `changed`。空对象表示尚未修改。旧会议没有这一字段，不能更正或撤销。只用选中的文字添加词条时调用词库接口即可。

- `transcript.review` 接收 `meeting_id` 和 `entry_id`，返回 `original`（选定的模型原文）、`automatic`（完成词库纠错后的文本）、`current`（当前正文）与该行的 `state`。
- `transcript.edit` 只接受当前会议和已确认的正文行。未修改的行使用修订号 0。选区相对于该行正文，按 UTF-16 代码单元计算，不含时间戳和发言人标签。右端不包含在内。后台同时检查修订号、区间和原选中文字，拒绝截断代理对的偏移。选区与替换内容各限 512 字。以下示例更正「🎙言川字幕，言川字幕。」里的第二处。

```json
{
  "id": 8, "method": "transcript.edit",
  "params": {
    "meeting_id": "example",
    "edit": {
      "entry_id": 1, "revision": 0,
      "action": {
        "kind": "replace", "start_utf16": 7, "end_utf16": 11,
        "expected": "言川字幕", "replacement": "言川笔记"
      }
    }
  }
}
```

撤销时保留 `entry_id`，传入最新 `revision` 和 `"action": {"kind":"undo"}`。更正和撤销都返回 `{entry,state}`，递增修订号并发送 `meeting.edited`。该事件携带会议编号、`edit` 及可能更新的 `caption`、`translation`，按旧单元的位置替换受影响的字幕和翻译输入。原有总结、问答快照、发言人标注和文件断点保持不变。新问题重新读取正文。

## 本机声纹

声纹默认关闭。启用后，仅在勾选「区分发言人」时自动匹配姓名。完成转写后可通过 `speakers.analyze` 单独分析有录音的旧会议。实时任务通过 `meeting.voice` 异步发送 `meeting_id`、`entry_id`、`revision` 和单条 `label`，同一编辑版本也会有新标注。会后识别及人工更正通过 `meeting.speakers` 更新完整状态。`meeting.voice.status` 携带 `meeting_id`、`generation`、`busy` 和 `status`，可据此过滤前次任务的进度。按发言 ID 查看 `labels`，其中 `group` 是当前编号，`name` 是绑定姓名，`manual` 表示人工指定，`suggestion` 只供提示。整场分析完成后 `reviewed` 为真。手动更正的 `scope` 可取 `entry`、`group` 或恢复单句自动判断的 `reset`。

`voiceprints.list` 的 `meeting`、`generation` 和库 `revision` 分别对应任务所属会议、任务代次和档案版本。以 `meeting_id` 和 `generation` 请求样本，`clip` 另传 `id`，只对可试听片段返回 16 kHz 单声道有符号 16 位采样数组。每段推荐样本的 `assigned` 列出覆盖的发言及同一声音样本关联的手动标注，包含发言起点 `start` 和姓名 `name`。空姓名表示已手动分组。界面排除与目标姓名不符的片段。保存时另传 `revision`、`group`、`ids`（同组 2～3 段）和 `name`，服务按最新会议记录再次检查。提取的向量只在本地工作进程、后台与加密的档案库之间使用。删除档案会清空撤销记录，已有会议中的姓名会保留。

## Rust 后台的发言人分组

`session.start` 省略 `participants` 沿用原有分段。传空数组开启分组并允许匹配本机已启用的全部档案，传姓名数组同时设置本次名单。最多 64 人，姓名不区分大小写查重。独立字幕不支持该字段，续写自动沿用本次会议的设置。编号仅在当前会议有效，声学特征不写入会议数据库。续写会重新读取已处理的音频来恢复分组，不重新识别或改写前段文字。

开启后，会议快照和 `meeting.loaded` 包含 `speakers`。其中 `turns` 将发言 ID 映射到自动分组，`settings` 保存编辑版本、名单、整组绑定和单条更正。新增的 `transcript` 事件包含 `speaker_id`，有音源时还有 `speaker_source`。快照的 `sources` 按发言 ID 记录 `microphone`、`system` 或 `mixed`，文件导入没有设备标注。下面的请求将组 1 绑定到甲，将原本分错的第 6 条单独移到组 2。

```json
{
  "id": 2,
  "method": "speakers.update",
  "params": {
    "meeting_id": "<当前会议 ID>",
    "settings": {
      "revision": 0,
      "participants": ["甲", "乙"],
      "bindings": {"1": "甲", "2": "乙"},
      "overrides": {"6": 2}
    }
  }
}
```

给单句指定姓名时，调用 `speakers.correct` 并传 `scope="entry"`。只想把这句归入未命名的会后分组时，在 `speakers.update` 的 `settings.review_links` 中保存这句和该组代表句的 ID。例如 `{"6": 9}` 表示第 6 句跟随第 9 句的会后分组，重新识别时按第 9 句的新编号显示。两句必须属于同一场会议，不能把同一句同时写入 `overrides` 和 `review_links`。匿名分组不会生成姓名或长期声纹样本。

使用读取到的最新 `revision`。提交成功后版本递增，`meeting.speakers` 携带 `meeting_id` 和完整的 `speakers`。会议不符或版本过期时拒绝更新。组 0 表示未区分，1 到 32 为自动编号，33 到 64 为手动分组。删除绑定可恢复匿名，删除单条更正可恢复自动分组。绑定会同步该组的现有发言和后续发言，允许将误拆的多个组绑定给同一人。会议转写导出按当前绑定显示，字幕和翻译输入不加姓名。

## 事件与生命周期

- `state`：idle / preparing / recording / draining / ended / error，附带 mode 和 active。同一时刻只有一个转写任务。转写结束即释放会话，最后一段总结在后台继续，进度以 `summary.busy` 报告；此时可开始新会议或打开其他会议，未完成的总结只写入所属会议，重新打开该会议时继续报告进度。总结进行中的会议不能删除。退出时最多等待数秒，未完成的总结不推进检查点，下次从原处继续。识别速度低于实时时，内存中的 90 秒采集缓冲之外的音频从临时文件补读：录音期间整段 16 kHz PCM（约 115 MB/小时）写入系统临时目录，以关闭即删除方式打开，会话结束或进程退出时移除，不属于保存录音。停止后 `draining` 会继续识别完剩余部分。临时文件不可写时，录音同样不会中止：跳过已丢失的音频（以静音补齐，后续时间戳不变），发出一条 `error` 提示后继续转写。CPU 推理线程为逻辑处理器数的一半（4–8），GPU 为 4。
- `session.source`：`source` 为实际音源，`requested_source` 为待切换音源（无请求时 null），`switching` 为切换状态，失败时附 `error`。按事件所属 session_id 应用，完成事件可能早于请求响应。快照中以 `audio_source` 提供同样的状态字段。
- `progress`：核心启动阶段、状态及秒数；`file.progress`：已处理秒数与块数。
- Rust 的 `capture.warning` 保留字符串格式。麦克风和系统声音分别累计异常次数、时间戳异常次数、可估算的缺失帧和时长、缺失量未知的次数。客户端以同一路的最新汇总替换旧汇总。每次实际启动后，首个非空包若仅标记数据不连续，后台单独记录 `capture start discontinuity` 信息。后续异常仍计入警告。
- `meeting.loaded`：元数据、目录、完整转写和总结；`transcript`：新增确认记录。
- `meeting.recording`：`meeting_id` 与可空的 `recording_path`，更新当前会议的录音操作；快照和 `meeting.loaded` 同样提供 `recording_path`，不写入会议导出。
- `meeting.renamed`：更新后的会议元数据；`chat.updated`：`meeting_id`、全部消息和 `context` 状态。聊天事件归属以 payload 的会议 ID 为准，外层 session_id 仍属于当前识别会话。
- `chat.preview` 提供 `meeting_id`、`request_id`、`revision` 和当前已生成的 `text`，只用于展示正在回答的请求。切换会议时可从 `chat.list` 恢复该预览。任务完成、失败或取消后，以 `chat.updated` 的最终状态为准。
- `meeting.deleted`：id/title/directory/current，删除成功后移除历史项；若删除的是当前会议，清空转写、总结、问答和会议名称，后端回到 idle。
- `captions`：新增确认语义段 `confirmed` 和可空 `pending`。修订按段 ID 处理，仅 sentence 提交历史。文件同样使用核心语义事件投影，不通过前端再判边界。
- `captions.reset`：新任务开始时清空上一任务字幕和译文；随后按新任务事件增量填充。
- `summary.summary`、`summary.busy`、`summary.error`：独立总结状态；失败不推进检查点。
- `summary.export`：磁盘导出警告，空字符串表示已成功导出。SQLite 成功提交总结和检查点后，导出失败仍推送 `summary.summary`；不作为总结失败重试。`meeting.loaded` 与快照中的会议字段包含 `export_error`。
- `configuration`、`appearance`：成功保存后的配置或主题；`error`：安全错误消息；`finished`：本次转写和收尾完成。
- `translation.units`：新增语义短行与移除的临时行键；`translation`：按 key/source_text/target_language 关联的译文、ready/error/skipped 状态；`translation.reset`：语言或服务改变后的旧结果失效；`translation.status`：独立配置或网络状态。快照包含 translation_units、translations 与 translation_state。

重新连接启动一个空闲后端，不自动录音。原始转写实时提交 SQLite；历史打开时重建 Markdown 导出。关闭或取消时保留已确认记录，总结失败可手动重试。

停止指令通过采集器的非阻塞 `request_stop()` 立即固定采集截止点，音频设备在所属线程收尾；已接收音频继续完成识别。关闭自动总结时，停止只等待已提交的手动总结，不为新尾句新增请求；自动模式则总结最终新增内容。

会议与文件任务持续投影字幕短行；开启悬浮字幕订阅后才提交对应翻译，关闭订阅会作废尚未完成的结果。独立字幕任务按字幕偏好直接翻译。前端重连后重新订阅，双语模式在新译文等待期间显示新原文；仅译文模式不回退显示原文。

后端日志（`data/desktop-backend/stderr.log`）为每次转写记录以下诊断行，均不含转写正文：

- `recognizer model=… device=… threads=… logical_processors=…`：加载识别模型时。
- `session started mode=… source=… language=…`、`session ended mode=… result=completed|cancelled|error after=…s entries=…`：会话开始与结束。
- `session failed mode=… code=… type=… after=…s message=…`：会话失败；消息与界面提示相同，已去除 API 密钥。
- `recognition lag=…s speed=…x`：每分钟一次，speed 低于 1.0 表示跟不上实时。
- `recognition fell behind the capture buffer at=…s skipped=…s`：发生跳过时。
- `capture ended audio=…s recognized=…s lag=…s skipped=…s`：采集结束时。

## 聊天历史压缩与会议查阅

点击问答输入框的上下文圆环，可查看固定上下文、聊天历史和原文规模，执行“保存并压缩”，查看聊天摘要或恢复完整历史。手动会议时间范围设置及接口已删除。

`ChatCoordinator.compress(directory, meeting_id, client, context_tokens=...)` 仅压缩较早的已完成问答，最近两轮原样保留。使用提交时的问答模型与独立压缩提示词；会议原文不进入历史压缩请求。成功且估算占用减少后，原子保存摘要和消息检查点，原聊天消息仍完整留存。

`chat_context` 表持久化 summary、through_message、model、updated_at、status、request_id、error、revision；旧试用数据中的范围字段不再读取。状态为 idle / compressing / completed / failed / cancelled / interrupted。失败、取消和迟到结果不替换已有摘要。`chat.context.reset` 恢复原聊天上下文。

会议问答使用 `MeetingStore.reference_snapshot()` 获取提交时已确认的不可变原文快照，再由 `MeetingAgent` 查阅。`MeetingReference` 独立提供目录、Unicode 关键词搜索和分页读取，原文分片有稳定 ID、原记录 ID 和时间戳，不改变数据库、识别边界或导出。当前快照按会议标题及最后记录 ID 缓存，新问题才纳入新转写。

模型先选择局部查证或整场遍历。局部查证通过 directory / search / read / scan / answer 指令逐步获取资料；整场问题由宿主按顺序遍历每批原文，提取与问题有关的事实，完整覆盖后整理答案。旧工具结果退出下一轮输入，保留有界工作笔记及原文 ID，需要时重新读取。回答引用只接受已读取的原文编号，逐批回查后附时间戳。达到预算或请求上限时明确失败，不静默漏过材料。

该循环使用跨协议 JSON 文字动作契约，复用 Chat Completions / Responses / Anthropic 的现有消息传输，不要求服务支持某家的原生工具调用格式；模型须按提示输出结构化 JSON。解析失败有明确错误，不把工具指令当回答显示。只允许会议只读工具，无文件路径、Shell 或外部网络工具。

`chat.updated` 除消息和 context 外，还包含 activity、activity_request_id。请求进行中的搜索、读取、遍历进度、回查状态和已等待秒数改由 `chat.activity` 发送，只含 `meeting_id`、`request_id` 和 `activity`，不重发聊天记录。前端只为当前会议的待处理请求更新状态。`chat.cancel` 同时停止当前查阅的后续模型请求，丢弃正在等待的迟到结果；切换会议后结果仍归属原会议。

`chat.usage` 返回 meeting_tokens（索引）、history_tokens、question_tokens、source_tokens（完整本地原文规模）、tool_tokens（查阅预留）、retrieval_mode、can_compress、compressed 等。完整原文不计入固定上下文，每次实际模型请求另做输入预算检查。容量仍按 token 估算，默认预留回答 4096、查阅 2048；超限提示压缩聊天历史或提高模型容量。

## 分组笔记

`livecaptions_meetings.NoteStore(path)` 为独立 SQLite 笔记 API，支持分组及笔记 CRUD。
`livecaptions_service.NotesService(root)` 组合笔记库与会议来源查询，无界面、无模型请求。
`DesktopService.note_call(action, **params)` 在服务控制锁下转发并推送 `notes.changed`（payload 为 action），JSONL 接口如下：

| 方法 | 参数 | 返回 |
| --- | --- | --- |
| `notes.groups` | 无 | 分组列表，含 id/title/meeting_id/note_count |
| `notes.tree` | 无 | 每个分组返回 group 和 notes，均只含 id、title。空分组保留，读取正文用 `notes.list` |
| `notes.group.create` | title | 新分组 |
| `notes.group.rename` | group_id, title | 更新后的分组 |
| `notes.group.delete` | group_id | true，级联删除组内笔记 |
| `notes.meeting_group` | meeting_id | 获取或创建会议对应组 |
| `notes.list` | group_id | 完整笔记列表 |
| `notes.create` | group_id, title?, content? | 新笔记 |
| `notes.update` | note_id, title, content | 更新后的笔记 |
| `notes.delete` | note_id | true |
| `notes.from_chat` | meeting_id, request_id | 将已完成的 assistant 回答保存为笔记 |

笔记包含 id、group_id、title、content、source_request_id、created_at、updated_at。
正文保持原始 Markdown；手动笔记 source_request_id 为 null。摘录只从指定会议的持久化问答读取，界面不上传重新拼装的回复，也不依赖当前打开会议。
同一会议组内相同 request_id 只保留一份摘录，再次添加不会覆盖编辑。会议和笔记组分别命名；组创建时采用会议名称，之后可独立改名。

数据独立保存于 `data/notes.sqlite3`，首次使用自动建表，不迁移或改动旧会议数据库。
删除会议保留笔记；删除组只影响该组笔记。笔记不进入问答模型上下文，不影响转写、总结游标和会话互斥。

## 会议问答

`ChatClient`、`ChatHistory`、`ChatCoordinator` 位于会议库，不依赖桌面服务、识别或 UI。会议问答通过注入的 MeetingAgent 执行查阅，普通 ChatClient 调用仍可独立使用。只有成功完成的历史问答纳入后续上下文；启用压缩后使用早期摘要及未压缩轮次。

聊天独立选择已有 API；首次发送时将当前选择固定为聊天配置，之后切换总结配置不改变聊天服务。现有三协议均支持 user/assistant 多轮消息，Responses 使用本地完整历史和 store=false。当前请求固定客户端与会议快照；切换配置仅影响下一任务，继续录音产生的新条目在下次提问纳入。每个会议同时一个问题，不同会议可以分别处理；取消立即更新状态，HTTP 请求可能持续至响应或超时，但迟到结果被丢弃。

问答模型与思考强度持久化为 `chat_model`（空值跟随所选连接的模型）和 `chat_reasoning_effort`，不改变总结或翻译配置。强度支持 default / none / low / medium / high / xhigh / max；default 不向服务添加参数。Chat Completions 使用 `reasoning_effort`，Responses 使用 `reasoning.effort`；Anthropic 的 none 使用 `thinking.type=disabled`，其他显式档位使用 `output_config.effort`。各档位的模型支持情况由服务决定，不自动重试或降低档位。切换聊天连接且未指定模型时清除旧模型覆盖；只调整容量时保留模型和强度。

SQLite `chat_message` 表按需创建，不改已有转写和总结。消息包含 id、request_id、role、text、status、error、model、created_at、through_entry；状态为 completed/pending/failed/cancelled/interrupted。只保存用户问题和最终回答，不保存提示词、密钥或服务原始错误正文。独立连接允许在界面切换会议后向原会议保存回答；进程重新打开记录时将遗留 pending 标记为 interrupted。

## 删除会议

会议库提供 `meeting_for_deletion(root, directory)` 和 `delete_meeting(root, directory)`，只接受显式会议根目录的一个直属会议目录，拒绝根目录本身、外部路径及含符号链接/junction 的目录，使用会议 SQLite 确认记录归属。删除覆盖该目录内的转写、总结、问答数据库及导出文件，不处理模型、配置或外部音频文件。

服务负责先结束所属总结工作线程并关闭存储，调用 `ChatCoordinator.forget` 释放该会议所有等待中或已取消的聊天连接，迟到回复不再写入或发送事件。当前会议仍在采集或总结时要求先完成任务。WinUI 历史项右侧垃圾桶打开确认框，取消为默认选项；删除当前会议时清空内容，删除其他历史项时保留当前内容。删除失败显示错误，并在数据库仍存在时恢复当前记录。

## 字幕翻译组合

`livecaptions_translation.TranslationWorker` 是独立无网络调度 API，桌面服务注入具体 `ApiTranslator`。翻译仅消费实时字幕的语义短行，不改变识别边界，也不改写原文。部分字幕合并修订、确认文本复用缓存、切换语言/服务忽略旧请求结果。服务关闭时结束工作线程；普通停止识别不等待翻译。

字幕偏好单独保存到 `data/caption-settings.json`。`api_profile_id=null` 跟随当前 API，否则使用同一配置库中的独立项目。只需译文时前端不回退显示原文。透明观看是前端显示状态，不通过后端改变录音或翻译。


## 原生模型管理与释放

`models.list` 返回 `settings`、`assets`、`sources=["huggingface"]`、`runtime="crispasr-0.8.45-lc1"` 和下载状态。
`models.configure` 接受 `selected_model`（qwen-0.6b / qwen-1.7b）、`source`、可选绝对 `directory` 和 `model_file`（兼容 Q8 GGUF）；活动会话期间拒绝切换。
`models.download` 下载选定的识别和分段模型。Rust 后台的下载状态和事件携带 `target` 与 `generation`。识别和分段模型的目标为 `recognition`，声纹识别模型为 `speakers`。`models.cancel` 须传入当前任务的目标和代次，任务已变更时拒绝取消。Python 对照后台仅支持识别模型下载。

GGUF 分段文件保留供重试续传，大小与格式检查通过后才原子替换。GGUF 检查架构、张量边界、型号和精度，ONNX 检查固定大小与 CPU 运行时输入接口；不计算文件哈希。ONNX 就绪检查按路径、大小和修改时间缓存。
旧 selected_model/directory 保留；旧 ModelScope 选择映射到当前唯一有效 Hugging Face 源，旧 safetensors 缓存保持原位。
模型管理不会修改会议、API 密钥、模板、翻译或外观文件。模型切换和服务 close 显式释放原生权重。

任一会议、独立字幕或文件转写进入 ended/error、完成停止后补读时，桌面服务开始计时。空闲满 10 分钟调用 `DesktopRuntime.close()`，释放识别、人声检测和端点模型；失败和取消的任务同样计时。时限为服务常量 `MODEL_IDLE_UNLOAD_SECONDS`，不是用户设置。新任务取消待执行计时，若卸载已开始则等待关闭后按原设备、原 Q8_0 配置重新加载，沿用已有 progress 事件。退出、模型切换和空闲卸载串行协调，不重复关闭同一模型；GPU 失败不转 CPU。总结、问答、笔记和翻译继续独立工作。卸载可释放显存和部分进程内存，但分配器与驱动可能保留高水位。

GGUF 结构检查在进程内最多缓存 16 个文件版本，键包含解析后的绝对路径、大小、纳秒修改时间、创建/状态时间与文件标识。修改或替换文件后重新检查；失败不缓存，返回结果相互独立。识别型号与精度仍在每次引擎加载时核对，模型装入设备的时机不变。

后台默认加载包内 `backend/native/crispasr.dll`，开发模式加载 `runtime/native/win-x64/crispasr.dll`。
`--native-library` 可显式指定固定 ABI 运行库；`--device cpu` 显式使用 CPU，默认 Vulkan 独显。

推理设备持久化于 `data/model-settings.json` 的 `device` 字段：`cpu`、`vulkan` 或显式 `VulkanN`。
旧文件缺少该字段时使用 `vulkan`。`models.configure` 接受可选 `device`，不传则保留当前设备；
`models.list` 的 `settings.device` 返回当前进程实际选择（包含命令行覆盖）。
保存成功推送 `models.configured`，payload 为 `{ "device": "cpu" }` 等。
活动转写期间拒绝切换；空闲切换关闭已有识别器并释放模型，下一会话重新加载，GPU 失败不回退。
后台不指定 `--device` 时读取保存值；显式参数只覆盖当前进程，随后通过界面保存可持久化新的选择。

## 获取 API 模型列表

会议库 `list_api_models(ModelCatalogSettings(base_url, api_key, protocol))` 提供独立同步查询 API，不依赖模型、会议存储或界面。Chat Completions / Responses 使用兼容的 GET `/models` 与 Bearer 认证；Anthropic 使用 GET `/models`、`x-api-key`、`anthropic-version`，自动读取分页。

桌面服务 `api_models(...)` 消费当前编辑草稿，不保存配置或修改正在运行的总结、翻译和问答客户端。JSONL 在独立查询线程处理 `profiles.models`，查询期间仍能响应停止录音等控制命令。HTTP 错误仅返回状态码与提示，不回传服务响应正文或密钥，也不跟随重定向。

模型列表、总结、问答和翻译共用应用 `User-Agent` 与 `Accept: application/json`。各协议认证头保持不变：兼容 OpenAI 的协议使用 Bearer，Anthropic 使用自己的密钥及版本头。HTTP 401 显示认证失败；403 的 HTML/挑战响应显示网关防护提示，其他 403 显示权限及访问规则提示。诊断不读取或展示错误响应正文。

WinUI 的“API 配置”中点击“获取模型列表”，随后在模型框选择或输入关键词筛选；仍可手动填写模型 ID。修改地址、密钥、协议或切换配置会清空旧列表，并忽略旧请求的迟到结果。获取失败/列表为空时显示原因，已填写的模型保留；仅“保存并使用”持久化草稿。
会议问答的用量接口会按实际策略返回 `retrieval_mode`：`false` 表示完整会议原文与聊天历史能在配置容量及回答预留内一次提交；`true` 表示需要按需查阅。没有独立的会议时长或 32k 原文门槛。`chat.send` 返回的 `estimated_tokens` 与同一问题的 `chat.usage` 一致；`tool_tokens` 在完整提交时为 0。

问答/历史压缩默认 180 秒任务时限，期间 `chat.activity` 带当前阶段与已等待秒数；超时保存失败状态，可以重新发送，原记录和总结检查点保留。API 日志位于应用数据目录的 `data/desktop-backend/stderr.log`，新增请求阶段、耗时、正文块计数及 token 数字，不包含请求或响应正文。

本地 Agent 的诊断日志使用同一请求 ID 串起问答阶段、CLI 类型、首次正文耗时、总耗时、增量数、退出码及失败类别。言川只记录诊断字段，CLI stderr 用于本地归类错误。

## 原始录音保留

会议设置 `recording_retention` 支持 `none`（默认不保存）、`recent` 和 `all`；`recording_retention_count` 为 1–999 的整数，默认 10，选择 recent 时使用。旧配置缺少字段时按 none / 10 处理。它们随现有会议设置持久化，不是密钥字段。`configuration` 还提供 `recording_directory` 和 `recording_bytes_per_hour`，供界面呈现位置与大小。

Rust 桌面端将麦克风和系统声音分轨保存在同一份 16 kHz 双声道录音中。`recordings.configure` 的整数参数 `kbps` 对应配置字段 `recording_kbps`。0（默认）保留 PCM16 格式的 `recording.wav`，每小时约 230.4 MB。16、24、32、64 分别指定每路 Opus 的目标码率，单位为 kbps。双路估算大小分别为每小时 14.4、21.6、28.8、57.6 MB，实际大小随内容变化。新设置从下一场录制起生效。会后由本机 FFmpeg 压缩到 `recording.opus`，压缩失败时保留 WAV。

旧版 Python 服务只保存实时会议实际接收的混合单声道 16 kHz 音频，包括切换音源后的内容。文件固定为该会议目录下的 `recording.wav`，16-bit PCM WAV，与 PcmSpool 使用相同量化和时间线。实测十分钟为 19,200,044 字节，每小时约 115.2 MB（109.9 MiB）。字幕模式和文件导入不保存、不复制、不占保留数量。录音不进入 Markdown / JSON 内容导出，也不进入安装包或公开源码。

`livecaptions_meetings.MeetingRecording(directory, on_error)` 流式接收 PCM16 字节，增量更新 WAV 长度，不积累整场音频。采集包 `RecordingBacklog` 将混合 PCM 同时交给临时 PcmSpool 和可注入录音写入器；关闭前仍可从 spool 补读，关闭后释放临时文件。录音写入失败只报告一条 error，转写继续，已写出的部分保留。下次服务启动调用 `repair_recording`，按实际文件长度修复未完成的 WAV 头；不保证断电或物理介质损坏后的数据恢复。WAV 采用 RIFF 格式，单文件上限约 4 GiB（约 37 小时），达到上限时按写入失败处理并保留已有录音。

会议库 `recording_path`、`recording_files`、`plan_recording_retention` 与 `apply_recording_retention` 提供独立路径查询、清理预览和清理接口，只操作固定录音文件，按数据库中的会议开始时间排序。recent 在录音写完和设置改变后保留最新 N 场录音；正在录音的文件计入排序但永不在活动期间删除，短暂超出上限会在结束后清理。all 不删。none 不为新会议创建录音；设置变更时清理已完成录音，当前正在录制的文件继续写完并保留，后续可通过新的预览确认删除。改变保存方式不在当前会议中途启停录音。删除会议仍通过原会议删除 API 连同录音一起删除，笔记继续保留。

服务用预览 token 绑定方式、数量、待删除路径、大小和修改时间。预览不改变设置，取消不保存；确认范围变化则拒绝保存，要求重新预览，避免删除未确认的录音。保存设置后的清理只使用已确认的文件清单，不因这期间新出现录音而扩大删除范围。WinUI 设置页展示数量、总大小及不可恢复提示，默认按钮为取消；会议页仅在服务返回录音路径时显示“在文件夹中显示录音”，将该路径交给资源管理器选中文件，不拼路径、不自行删除。
