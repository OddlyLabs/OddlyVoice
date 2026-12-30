# OddlyVoice 插件开发完全指南（OVPP v1）

OddlyVoice 采用 **开放标准优先（Open-Standards First）** 的声明式插件架构 **OVPP v1（OddlyVoice Plugin Protocol v1）**。

开发者无需编译 DLL / 动态库、无需绑定任何宿主私有 SDK，只需编写一个 UTF-8 编码的 `.ovp.json` 插件清单（或搭配任意语言实现的 Wyoming 进程/服务），即可将云端语音 API、自建流式网关或本地离线模型接入 OddlyVoice 的全部能力：

- 单渠道实时听写与流式上屏
- 多渠道并行识别与「按住悬停 · 松手即选」浮窗
- Jev 智能选优与 LLM 融合定稿
- 插件管理会渲染配置表单，并可测试连接耗时

在「插件管理 → 添加插件」导入清单或订阅插件源。确认安装后可直接前往配置，也可以稍后在「已安装插件」中配置、测试并选用。内置的系统语音识别也在这里管理。

自研插件可以直接对接自己的本地模型或获准使用的免费接口。服务无需认证时，可以省略密钥字段和认证头。请在插件说明里写清音频的去向、账号要求和额度限制。使用本地进程时，宿主的域名限制无法约束该进程自行发起的连接，授权前应核实程序来源。

各插件的真实转写、协议替身和连接探测结果见 [ASR 接入实测记录](ASR_VALIDATION.md)。

---

## 目录

1. [架构与进程运行模型](#1-架构与进程运行模型)
2. [清单规范（`.ovp.json`）完整参考](#2-清单规范ovpjson完整参考)
3. [模板插值与极简 JSONPath](#3-模板插值与极简-jsonpath)
4. [接入协议](#4-接入协议)
   - [4.1 `openai-http`（OpenAI Audio API 标准）](#41-openai-httpopenai-audio-api-标准)
   - [4.2 `ws-stream`（标准流式 WebSocket）](#42-ws-stream标准流式-websocket)
   - [4.3 `wyoming-tcp`（Wyoming over TCP）](#43-wyoming-tcpwyoming-over-tcp)
   - [4.4 `wyoming-stdio`（本地常驻子进程，推荐本地封装）](#44-wyoming-stdio本地常驻子进程推荐本地封装)
5. [音频规格与帧对齐约定](#5-音频规格与帧对齐约定)
6. [实战：编写生产级 `wyoming-stdio` 常驻插件](#6-实战编写生产级-wyoming-stdio-常驻插件)
7. [插件源目录与分发（`index.json`）](#7-插件源目录与分发indexjson)
8. [安全沙箱与校验规则](#8-安全沙箱与校验规则)
9. [调用速度与稳定性调优手册](#9-调用速度与稳定性调优手册)
10. [本地调试、自动化测试与排错清单](#10-本地调试自动化测试与排错清单)

---

## 1. 架构与进程运行模型

### 1.1 每个插件都会产生一个进程吗？

**不会。** 插件是否产生独立进程完全取决于 `transport.protocol`：

| `protocol` | 是否由宿主拉起进程 | 底层通信机制 | 流式预览 | 预热与复用策略 |
| :--- | :---: | :--- | :---: | :--- |
| `system-speech` | **否** | Windows SAPI 5 / macOS Speech.framework | **是** | 使用已安装语言和系统权限，macOS 可用性取决于系统 |
| `web-speech` | 按用户操作打开配对页（内置） | 浏览器 SpeechRecognition 和本机 WebSocket | **是** | 默认由浏览器选择语音服务，可配置为仅本机识别 |
| `http-audio` | **否** | 自定义 HTTP POST 和认证头 | 否（停录后上传） | 复用受域名权限约束的连接池 |
| `openai-http` | **否** | 宿主内置 `reqwest` HTTP/2 连接池 | 否（停录后上传 WAV） | 启动/按键预初始化连接池 + DNS 预解析，连接池保活 90s |
| `ws-stream` | **否** | 宿主内置 `tokio-tungstenite`（`TCP_NODELAY`） | **是** | 按下热键瞬间预建 WS 放入 6s 预热槽，开录零握手复用 |
| `wyoming-tcp` | **否** | 宿主直连 TCP Socket（`TCP_NODELAY`） | **是** | 按下热键瞬间预建 TCP 放入 8s 预热槽，开录零建连复用 |
| `wyoming-stdio` | **是**（按需/常驻） | 本地子进程 `stdin` / `stdout` 管道 | **是** | `keepAlive: true` 时随应用启动/切换渠道自动常驻，每个已启用渠道最多 1 个极轻量无窗子进程 |

### 1.2 数据目录与安装结构

用户安装的非内置插件统一存放在应用数据目录的 `plugins/` 下：

- **Windows**：`%APPDATA%\OddlyVoice\plugins\`
- **macOS**：`~/Library/Application Support/OddlyVoice/plugins/`

目录结构如下：

```text
OddlyVoice/
├── settings.json              # 当前渠道、多渠道列表、pluginConfigs、pluginSources
├── bin/                       # 可选：存放本地 wyoming-stdio 可执行文件
└── plugins/
    ├── registry.json          # 插件来源 URL、SHA-256、localExec 授权状态、安装时间
    ├── my-plugin.ovp.json     # 插件清单（文件名与 manifest.id 一致）
    └── ...
```

### 1.3 生命周期全链路

```text
应用启动 / 切换启用渠道
  └─► prewarm_persistent()
        ├─ openai-http  ──► 初始化域名白名单 HTTP/2 连接池 + DNS
        └─ wyoming-stdio (keepAlive=true) ──► 后台无窗拉起常驻子进程（并可预热上游连接）

按下录音热键（Hold 按下瞬间，长按阈值 300ms 到达前）
  └─► prewarm()
        ├─ ws-stream    ──► 若 URL/Headers 不含 {{uuid}}，提前完成 TLS + WS 握手（TTL 6s）
        ├─ wyoming-tcp  ──► 提前完成 TCP 建连（TTL 8s）
        └─ wyoming-stdio──► 检查常驻子进程存活，若退出则自动拉起

开始录音（麦克风与引擎并行启动）
  └─► 16kHz / 16-bit LE / Mono PCM 实时送入引擎
        ├─ 增量结果 ──► partial 回调 ──► 浮窗实时渲染 / 流式上屏
        └─ 松手停录 ──► 发送 audio-stop / endMessage ──► 15s 定稿限时 ──► 返回最终文本

会话结束 / 应用退出
  ├─ keepAlive 子进程：成功且读到完整终止事件后才回收。取消、超时或 error 后丢弃，下一轮重新启动
  └─ 主程序退出：调用 shutdown_all_plugin_runtimes() 立即清理所有常驻子进程与预热连接
```

---

## 2. 清单规范（`.ovp.json`）完整参考

单个清单文件必须为 **UTF-8 编码**（宿主自动兼容剥离 UTF-8 BOM，建议无 BOM 保存），体积上限 **512 KB**。

### 2.1 顶层字段

| 字段 | 类型 | 必填 | 说明与约束 |
| :--- | :--- | :---: | :--- |
| `ovpp` | `number` | 是 | 协议版本号，当前固定为 `1`。 |
| `id` | `string` | 是 | 插件唯一 ID：长度 `1–48`，必须以小写字母或数字开头，仅允许 `a-z`、`0-9`、`-`、`_`。禁止使用保留字 `multi`、`all`、`none` 及内置 ID（`system-speech`、`openai-whisper`、`local-whisper`、`wyoming-local`、`web-speech`）。 |
| `name` | `string` | 是 | 插件完整显示名（不可为空），显示在「已安装插件」列表中。 |
| `shortName` | `string` | 否 | 浮窗短名称（建议 2–6 字），留空时回退为 `name`。 |
| `version` | `string` | 否 | 语义化版本号，默认 `"1.0.0"`。 |
| `description` | `string` | 否 | 简短描述，展示在导入预览与设置卡片。 |
| `tags` | `string[]` | 否 | 标签列表，例如 `["开放标准", "流式", "本地离线"]`。 |
| `icon` | `string \| null` | 否 | 兜底回退使用的内置 Tabler 线性图标名。支持 `"cloud"`、`"bolt"`、`"cpu"`、`"microphone"`、`"puzzle"`、`"sparkles"`、`"terminal"`、`"world"`。旧别名 `"plug"` 映射到 `"puzzle"`，`"server"` 映射到 `"world"`。省略或填写未知名称时，按传输协议回退。 |
| `iconSvg` | `string` | **是** | **必填**。内嵌单色 SVG 矢量图标源码（≤ 16 KB，须包含 `<svg ... viewBox="...">...</svg>`）。宿主会进行严格安全过滤（禁止 `<script>`、`<image>`、`<foreignObject>`、`<use>`、`<style>`、`on*=` 事件及外部 `http:`/`data:`/`file:` 引用），并自动按当前主题主色（`currentColor`）着色渲染。 |
| `homepage` | `string \| null` | 否 | 项目主页或接口文档链接。 |
| `requiresLogin` | `boolean` | 否 | 默认 `false`。若为 `true`（或在 `tags` 中含 `"需登录"`），界面会展示「需登录」暖黄徽章提示用户该渠道依赖账号登录态或 Cookie。 |
| `permissions` | `object` | 是 | 权限声明对象（见 2.2）。 |
| `configSchema` | `ConfigField[]` | 否 | 用户可配置的表单项数组（见 2.3）。在「已安装插件」中打开该插件的配置，即可查看这些表单项。Windows 使用 DPAPI 加密保存 `type: "secret"` 字段。 |
| `transport` | `object` | 是 | 传输协议配置对象（见第 4 节）。 |
| `textSelection` | `object` | 否 | 可单独选择的文字优选服务，见下文。 |

#### 二次编辑优选

在清单顶层添加以下可选对象。完整示例见 [local-selection.ovp.json](../examples/asr/local-selection.ovp.json)。原有 `transport` 继续负责语音识别。用户必须在「智能定稿 → 二次编辑优选」中主动选中该插件，录音渠道的勾选不代表同意转发其他渠道的文字。修改插件 ID 或服务地址后需重新选择。

```json
{
  "textSelection": {
    "url": "https://editor.example.org/v1/chat/completions",
    "model": "{{config.editorModel}}",
    "apiKey": "{{config.editorKey}}"
  }
}
```

- `url` 是完整固定地址，主机必须列在 `permissions.domains` 中。只允许 HTTPS 或本机回环 HTTP，不能含模板、账号、密码、片段或查询参数，不跟随重定向。
- `model` 必填。`apiKey` 可省略，使用时以 Bearer 认证发送。两个字段均支持 `{{config.*}}`，密钥应由用户在 `configSchema` 的 `secret` 字段填写。
- 宿主并行发送非流式 Chat Completions 请求。系统消息说明优选规则，用户消息为 JSON 字符串数组，按渠道顺序保留每条非空定稿，包括重复项。失败、跳过和未定稿的渠道不参与。全相同或只有一条原文时不发送。
- `choices[0].message.content` 应只包含从 1 开始的编号，例如 `"2"`。可返回 `"0"` 弃选。每路限时 5 秒，响应上限 64 KiB。两路必须选中相同原文。异常、弃选或分歧时，宿主高亮本地推荐供手选，绝不将服务返回的文字直接写入输入框。

### 2.1.1 内嵌单色 `iconSvg` 规范

插件图标全部通过清单内置的 `iconSvg` 字段分发，零额外网络请求、零外部图片文件依赖，导入前预览、插件源目录、已安装列表、渠道选择、录音历史与浮窗均可直接离线高清渲染：

- **必须提供 `iconSvg`**：缺少 `iconSvg` 或未通过安全校验的 `.ovp.json` 会被宿主拒绝导入。
- **推荐尺寸与配色**：使用 `viewBox="0 0 24 24"`，通过 `fill="currentColor"`（面性剪影）或 `fill="none" stroke="currentColor" stroke-width="1.85"`（线性轮廓）绘制单色图标；宿主在渲染时会将其统一着色为当前主题主色，自动适配浅色/深色与全部主题色板。
- **安全约束**：体积上限 `16 KB`；仅允许纯矢量图形元素（`<path>`、`<circle>`、`<rect>`、`<polygon>`、`<g>` 等），严禁 `<script>`、`<foreignObject>`、`<image>`、`<use>`、`<style>`、`<animate>`、`<!DOCTYPE>`、内联 `on*=` 事件以及除 `http://www.w3.org/2000/svg` 外的任何外部/数据 URI。
- **统一容器规范**：固定正方形容器、约 28% 外圆角、1px 主题边框、图标本体约 64% 居中留白；应用主仓库不内置任何第三方厂商 Logo。

### 2.2 `permissions` 权限声明

```json
"permissions": {
  "domains": ["api.example.com", "*.asr.example.org"],
  "localExec": false
}
```

- `domains`（`string[]`）：`openai-http`、`http-audio`、`ws-stream` 和 `wyoming-tcp` 必须至少声明一个域名或 IP。
  - 支持精确匹配（大小写不敏感）或子域名通配 `*.example.com`。
  - 严格防止后缀伪造：`*.example.com` **不会**匹配 `example.com` 或 `notexample.com`。
  - HTTP 重定向（最多 4 跳）的每一跳目标主机也会被白名单二次校验。
- `wyoming-stdio` 插件必须把 `localExec` 设为 `true`，并由用户在安装确认页授权执行本地命令。其他协议应设为 `false`。

### 2.3 `configSchema` 配置表单字段

每一项对应插件配置中的一个输入框。保存后可在 `settings.json` 的 `pluginConfigs.<pluginId>.<key>` 中找到配置。

| 字段 | 类型 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `key` | `string` | 是 | 配置键名，在 `transport` 中以 `{{config.<key>}}` 引用。 |
| `label` | `string` | 是 | 界面显示的中文/英文标签。 |
| `type` | `string` | 否 | `"text"`（默认）\| `"secret"`（密文掩码）\| `"url"` \| `"number"` \| `"boolean"`（开关，`default` 必须是字符串 `"true"` 或 `"false"`）。 |
| `default` | `string` | 否 | 默认值（用户未填写时生效）。 |
| `placeholder` | `string` | 否 | 输入框占位提示文案。 |
| `required` | `boolean` | 否 | 是否必填。若为 `true` 且用户值与 `default` 均为空，录音与测试连接时会直接提示缺失字段。 |

---

## 3. 模板插值与极简 JSONPath

### 3.1 模板插值语法

在 `transport` 的 URL、Headers、参数、命令行 `args`、环境变量 `env`、`startMessage`、`endMessage` 中均可使用：

- `{{config.<key>}}`：替换为对应配置值（用户值优先，其次 `configSchema.default`；若仍未填写则替换为空字符串 `""`）。
- `{{uuid}}`：每次听写会话生成全新的 UUID v4（例如 `550e8400-e29b-41d4-a716-446655440000`）。

> **性能提示**：如果 `ws-stream` 的 `url` 或 `headers` 中包含 `{{uuid}}`，宿主无法在录音前确定最终握手参数，因此会自动跳过按键预热（`prewarm`）。若上游不强制要求 URL 中带随机 UUID，建议不要放在握手 URL 中，或改放到 `startMessage` 里。

### 3.2 极简 JSONPath 语法

用于 `openai-http` 的 `textPath` 以及 `ws-stream` 的 `typePath` / `partialPath` / `finalPath` / `errorPath`：

- 可选前缀 `$.` 会自动剥离。
- 使用 `.` 分隔对象字段名与非负整数数组下标：
  - `text` → `root["text"]`
  - `$.data.result` → `root["data"]["result"]`
  - `channel.alternatives.0.transcript` → `root["channel"]["alternatives"][0]["transcript"]`
- 类型自动转字符串：
  - `String` → 原样返回
  - `Bool` → `"true"` / `"false"`（非常适合匹配 Deepgram 的 `"is_final": true`）
  - `Number` → 数字字符串（如 `"0"`、`"200"`）
  - `Null` / `Object` / `Array` → 视为未命中（`None`）

---

## 4. 接入协议

系统原生和浏览器识别在「插件管理 → 已安装插件」配置。商业云、本地模型和聚合接口按音频格式选用 HTTP 或 WebSocket。独有签名流程、gRPC、设备 API 或离线 SDK 可由外部适配器实现，再通过 Wyoming TCP 或 Stdio 进入同一套音频和结果生命周期。可直接使用兼容接口生成器，也可以导入完整清单，或从 `examples/asr/vosk.ovp.json` 开始编写本地 SDK 适配器。

浏览器配对复用 OddlyVoice 的 16 kHz 单声道录音。开启并保存「仅本机识别」后，使用「测试引擎」检查当前语言的离线包。如果缺包，在配对页点「下载」并保持页面开启。下载需要网络。只有浏览器确认可用，宿主才会送出录音，并要求浏览器本机转写。语言包缺失、浏览器不支持或检查超时都不会触发在线回退。

如果默认浏览器不支持音轨输入，可从配对页复制临时链接，在同一台电脑上的其他桌面浏览器完成配对。链接在发起配对后的两分钟内可用。重新发起配对会使旧链接失效。配对页不会请求麦克风权限。

### 自定义 HTTP POST（`http-audio`）

必填 `url` 和 `encoding`。可加 `headers`（认证头可引用密钥配置）、`textPath`（默认 `text`）和 `errorPath`。服务可返回 JSON 或 `text/plain`。例如 `$.results.*.alternatives.0.transcript` 可按数组顺序提取并拼接多个结果。

| `encoding` | 请求体 |
| --- | --- |
| `wav` | 16 kHz 单声道 PCM16 WAV |
| `pcm16` | 16 kHz 单声道有符号小端 PCM，可在 `headers` 设置 MIME |
| `json-base64` | `audioTemplate` 使用 `{{audio}}`。默认封装 WAV，`rawPcm: true` 发送裸 PCM |
| `multipart` | `audioField` 指定 WAV 字段名，`fields` 添加附加表单字段。由宿主生成 Content-Type 边界 |

HTTP「测试连接」发送 HEAD，不上传录音。405 或 501 表示服务不支持 HEAD。本地 Whisper 的 HEAD 404 也只能确认服务可达。用简短试录验证认证、模型和实际转写。

### 4.1 `openai-http`（OpenAI Audio API 标准）

适用于所有兼容 `POST /v1/audio/transcriptions` 的云端或本地 HTTP 服务（OpenAI、Groq、硅基流动、Whisper.cpp Server、Faster-Whisper Server、FunASR HTTP 等）。

#### `transport` 字段

| 字段 | 类型 | 必填 | 默认值 | 说明 |
| :--- | :--- | :---: | :--- | :--- |
| `protocol` | `string` | 是 | `"openai-http"` | 固定值。 |
| `url` | `string` | 是 | — | 转写接口完整 URL（支持插值）。 |
| `apiKey` | `string` | 否 | `""` | 非空时自动添加 `Authorization: Bearer <apiKey>`。 |
| `model` | `string` | 否 | `""` | multipart 表单字段 `model`。 |
| `language` | `string` | 否 | `""` | multipart 表单字段 `language`。 |
| `prompt` | `string` | 否 | `""` | multipart 表单字段 `prompt`。 |
| `headers` | `Record<string, string>` | 否 | `{}` | 附加 HTTP 请求头（值为空时跳过）。 |
| `textPath` | `string` | 否 | `"text"` | 响应 JSON 中提取转写结果的 JSONPath；若响应非 JSON 则直接取纯文本。 |

#### 宿主行为细节

- 录音期间缓存 PCM，停录后使用零依赖快速编码器封装为标准 44 字节头 **16kHz / 16-bit / Mono WAV**（表单字段 `file`，文件名 `audio.wav`，`Content-Type: audio/wav`），并附加 `response_format=json`。
- 请求超时 `30s`；复用按域名白名单隔离的 HTTP/2 + Keep-Alive 连接池（单主机最多 8 条空闲连接，保活 `90s`，`TCP_NODELAY` 开启）。
- 「测试连接」按钮发送 `HEAD` 请求探测网络连通性与鉴权（`401/403` 明确提示检查 API Key）。

#### 示例（硅基流动 SenseVoice）

```json
{
  "ovpp": 1,
  "id": "siliconflow-sensevoice",
  "name": "硅基流动 SenseVoiceSmall",
  "shortName": "硅基流动",
  "version": "1.0.0",
  "tags": ["开放标准", "OpenAI API", "中文推荐"],
  "icon": "sparkles",
  "iconSvg": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.9\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9Z\"/><path d=\"M19 15l.8 2.2L22 18l-2.2.8L19 21l-.8-2.2L16 18l2.2-.8Z\"/></svg>",
  "permissions": { "domains": ["api.siliconflow.cn"], "localExec": false },
  "configSchema": [
    { "key": "apiKey", "label": "API Key", "type": "secret", "required": true },
    { "key": "model", "label": "模型名称", "type": "text", "default": "FunAudioLLM/SenseVoiceSmall", "required": true }
  ],
  "transport": {
    "protocol": "openai-http",
    "url": "https://api.siliconflow.cn/v1/audio/transcriptions",
    "apiKey": "{{config.apiKey}}",
    "model": "{{config.model}}",
    "textPath": "text"
  }
}
```

---

### 4.2 `ws-stream`（标准流式 WebSocket）

适用于支持双向全双工流式传输的云端或自建 WebSocket 语音服务（Deepgram、OpenAI Realtime 桥接、阿里云/火山网关等）。

#### `transport` 字段

| 字段 | 类型 | 必填 | 默认值 | 说明 |
| :--- | :--- | :---: | :--- | :--- |
| `protocol` | `string` | 是 | `"ws-stream"` | 固定值。 |
| `url` | `string` | 是 | — | `ws://` 或 `wss://` 地址（支持插值）。 |
| `headers` | `Record<string, string>` | 否 | `{}` | 握手附加 HTTP 头（如 `Authorization`）。 |
| `startMessage` | `string \| null` | 否 | `null` | 建连后立刻发送的首条 JSON 文本帧（支持插值）。 |
| `audioMode` | `string` | 否 | `"binary-pcm"` | `"binary-pcm"`（发送原始 PCM16 LE 二进制帧）或 `"json-base64"`（Base64 后填入 `audioTemplate`）。 |
| `audioTemplate` | `string \| null` | 否 | `null` | `audioMode="json-base64"` 时生效，默认 `{"type":"audio","audio":"{{audio}}"}`。 |
| `chunkMs` | `number` | 否 | `40` | 音频分片时长，宿主自动钳位到 `20–500` ms。推荐 `20`（低延迟 / Opus 友好）或 `40`。 |
| `endMessage` | `string \| null` | 否 | `null` | 录音结束并发送完尾帧后发送的结束消息，如 `{"type":"eof"}` 或 `{"type":"CloseStream"}`。 |
| `typePath` | `string \| null` | 否 | `null` | 下行 JSON 中区分事件类型的路径；若为 `null`，则直接按 `partialPath` / `finalPath` 提取文本。 |
| `partialType` | `string` | 否 | `"partial"` | 增量识别事件的 `typePath` 匹配值。 |
| `finalType` | `string` | 否 | `"final"` | 终态识别事件的 `typePath` 匹配值。 |
| `errorType` | `string` | 否 | `"error"` | 错误事件的 `typePath` 匹配值。 |
| `partialPath` | `string \| null` | 否 | `null` | 增量文本 JSONPath。 |
| `finalPath` | `string \| null` | 否 | `null` | 终态文本 JSONPath。 |
| `errorPath` | `string` | 否 | `"error"` | 错误消息 JSONPath。 |
| `appendPartials` | `boolean` | 否 | `false` | `false`：每次 `partial` 为全量覆盖；`true`：每次 `partial` 为增量追加。 |
| `commitOnFinal` | `boolean` | 否 | `false` | 适用于 Deepgram 等分句定稿服务：收到 `finalType` 时将本句追加到 `committed` 缓冲区而不立刻断开，直到收到 `Close` 或流结束。 |

#### 服务端实现注意事项（针对自建 WS 网关）

1. **务必懒启动上游识别**：OddlyVoice 在「测试连接」或「按键预热」时会先完成 WS 握手（此时尚未发送音频帧，或直接断开）。WS 服务端在 `accept` 阶段只应做 `prewarm`，**收到第一帧真实音频后再启动上游识别任务**。
2. **监控下游任务提前报错**：使用 `select!` 同时监听客户端音频帧与下游识别任务，一旦鉴权失败或上游报错，立刻下发 `{"type":"error","error":"..."}` 并关闭连接，不要让客户端干等到松手。

---

### 4.3 `wyoming-tcp`（Wyoming over TCP）

原生兼容 Home Assistant / Rhasspy 开源语音协议 [Wyoming](https://github.com/rhasspy/wyoming)，可直接连接 `wyoming-faster-whisper`、`wyoming-sherpa-onnx`、`wyoming-vosk` 等生态服务。

#### `transport` 字段

| 字段 | 类型 | 必填 | 默认值 | 说明 |
| :--- | :--- | :---: | :--- | :--- |
| `protocol` | `string` | 是 | `"wyoming-tcp"` | 固定值。 |
| `host` | `string` | 是 | — | 主机名或 IP（须在 `permissions.domains` 白名单内）。 |
| `port` | `string` | 是 | — | 端口号字符串（支持插值，如 `"{{config.port}}"`）。 |
| `name` | `string` | 否 | `""` | 写入 `transcribe.data.name`，供服务端路由具体模型/渠道。 |
| `language` | `string` | 否 | `""` | 写入 `transcribe.data.language`（如 `"zh"`）。 |
| `chunkMs` | `number` | 否 | `40` | 发送 `audio-chunk` 的分片时长（`20–500` ms）。 |

---

### 4.4 `wyoming-stdio`（本地常驻子进程，推荐本地封装）

通过本地子进程的 `stdin` / `stdout` 走标准 Wyoming 协议通信。这是封装 **Python 本地模型（Faster-Whisper / SenseVoice / Sherpa-ONNX）**、**Rust/Go 独立二进制** 或 **自定义 SDK** 的**最稳定、最快**方案：

- **零端口冲突**：纯内存管道 IPC，不占用任何 TCP 端口，无需防火墙放行。
- **零黑窗**：Windows 下宿主自动附带 `CREATE_NO_WINDOW`（`0x08000000`），完全后台静默运行。
- **零冷启动**：开启 `"keepAlive": true` 后，宿主在启动/切换渠道时即后台预热子进程，并将同一子进程跨多轮听写持续复用（模型权重与上游 TLS 连接常驻内存）。
- **逻辑错误不杀进程**：若插件在完整收到 `audio-stop` 后返回标准 `{"type":"error","data":{"text":"未检测到有效语音"}}`，宿主会判定协议对齐、保留子进程继续复用，不触发冷重启。

#### `transport` 字段

| 字段 | 类型 | 必填 | 默认值 | 说明 |
| :--- | :--- | :---: | :--- | :--- |
| `protocol` | `string` | 是 | `"wyoming-stdio"` | 固定值。 |
| `command` | `string` | 是 | — | 可执行文件绝对路径或 `PATH` 中的命令名（如 `"python3"`、`"C:\\...\\my-asr.exe"` 或 `"{{config.pythonPath}}"`）。支持 `{{config.*}}` 模板插值，安全审查界面会对此类动态命令路径展示额外高风险提示。 |
| `args` | `string[]` | 否 | `[]` | 命令行参数数组（每项均支持 `{{config.*}}` 插值）。 |
| `env` | `Record<string, string>` | 否 | `{}` | 附加环境变量（值支持插值）。 |
| `name` | `string` | 否 | `""` | 写入 `transcribe.data.name`。 |
| `language` | `string` | 否 | `""` | 写入 `transcribe.data.language`。 |
| `chunkMs` | `number` | 否 | `40` | 分片时长（`20–500` ms；需要 20ms Opus 帧时推荐设为 `20`）。 |
| `keepAlive` | `boolean` | 否 | `false` | **强烈建议设为 `true`**。启用常驻子进程复用；为 `false` 时每次听写结束即 kill 子进程。 |

#### Wyoming 线协议格式（TCP 与 Stdio 通用）

每条事件由 **1 行 JSON 头（`\n` 结尾）** + **可选 `data_length` 字节额外 JSON** + **可选 `payload_length` 字节二进制负载** 组成：

```text
{"type":"<event_type>","data":{...},"data_length":0,"payload_length":<N>}\n<N bytes raw payload>
```

**宿主发送给插件的事件序列：**

1. **连通性探针（在已安装插件的配置中点击「测试连接」时）**
   ```json
   {"type":"describe"}
   ```
   插件应立即回复（超时 `1200ms`）：
   ```json
   {"type":"info","data":{"asr":[{"name":"my-local-asr"}]}}
   ```

2. **一次完整的识别会话（`keepAlive: true` 时在同一进程内循环重复）**
   ```json
   {"type":"transcribe","data":{"name":"base","language":"zh"}}
   {"type":"audio-start","data":{"rate":16000,"width":2,"channels":1}}
   {"type":"audio-chunk","data":{"rate":16000,"width":2,"channels":1},"payload_length":640}
   <紧跟 640 字节原始 PCM16 LE，中间不加换行符>
   ...
   {"type":"audio-stop"}
   ```

**插件回复给宿主的事件：**

流式服务先发送 `transcript-start`，发送完整的 `transcript` 后再发 `transcript-stop`。宿主支持只发送 `transcript` 的旧服务。对于部分结果，宿主将 `transcript-chunk.data.text` 当作当前轮的完整预览，重复预览会去重。

- 实时增量预览（可选，0 次或多次）：
  ```json
  {"type":"transcript-chunk","data":{"text":"你好世"}}
  ```
- 最终定稿（每轮会话**必须**且仅发送一次，与 `error` 二选一）：
  ```json
  {"type":"transcript","data":{"text":"你好世界。"}}
  ```
- 本轮识别错误（每轮会话最多一次，与 `transcript` 二选一）：
  ```json
  {"type":"error","data":{"text":"未检测到有效语音"}}
  ```

---

## 5. 音频规格与帧对齐约定

OddlyVoice 音频管线在宿主侧统一完成重采样与声道混音，交付给所有插件的音频参数恒定为：

- **采样率**：`16000 Hz`
- **位深编码**：`16-bit Signed Integer Little-Endian (PCM16 LE)`
- **声道数**：`1`（单声道）
- **比特率**：`32,000 bytes/sec`（即 `640 bytes / 20ms` = `320 samples / 20ms`）

### 帧对齐关键陷阱（必读）

- 录音结束前的**最后一包**音频长度可能不足一个完整的 `chunkMs`（例如仅剩 180 采样 = 360 字节）。
- 如果你的插件内部使用了 **Opus 编码器** 或固定窗口 VAD（仅接受 `2.5 / 5 / 10 / 20 / 40 / 60 ms` 的标准帧长），**切勿直接把收到的 `payload` 裸传给编码器**！
- 正确做法：在插件内维护一个 `PcmFramer` 缓冲区：
  1. 收到 `audio-chunk` 时追加到缓冲区，循环切出严格的 `320 samples`（20ms / 640 字节）送入编码器；
  2. 收到 `audio-stop` 时，将不足 320 采样的尾部**补零（zero-padding）**到 320 采样再送入最后一帧。

---

## 6. 实战：编写生产级 `wyoming-stdio` 常驻插件

### 6.1 黄金开发铁律（避免 90% 的故障）

1. **`stdout` 必须 100% 纯净**：`stdout` 只能输出合法的 Wyoming JSON 行！严禁调用 `print(...)`、严禁让第三方库（如 PyTorch/ONNX/Transformers 下载进度条）往 `stdout` 打日志。所有日志必须输出到 `sys.stderr` 或日志文件。
2. **每写出一条事件后必须立即 `flush()`**：否则在非 TTY 管道模式下会触发 libc / Python 的 4–8KB 块缓冲，导致宿主端一直读不到结果直至 15s 超时！
3. **以二进制模式读写**：Windows 上文本模式会把 `\n` 转为 `\r\n` 甚至触发 `Ctrl+Z (0x1A)` 截断二进制 PCM；务必使用 `sys.stdin.buffer` / `sys.stdout.buffer`（Python）或原始字节流（Rust/Go/Node）。
4. **完整处理 `data_length` 和 `payload_length`**：按规范先读 `data_length` 字节，再读 `payload_length` 字节，确保管道偏移永远不错位。
5. **优雅响应 `stdin` EOF**：当读到空行（EOF）时立刻跳出主循环并退出进程（exit code `0`），确保宿主关闭或重启时无僵尸进程。
6. **单轮状态必须在 `audio-start` 时重置**：`keepAlive: true` 会跨多轮复用同一进程，切勿把上一轮的音频缓冲区或状态带入下一轮。

### 6.2 完整 Python 常驻插件模板（零外部依赖）

以下模板完整实现了 `describe`、`transcribe`、`audio-start`、`audio-chunk`、`audio-stop`、多轮复用与安全错误处理，可直接替换 `transcribe_pcm()` 接入 Faster-Whisper / Sherpa-ONNX / SenseVoice 等任意引擎：

```python
#!/usr/bin/env python3
"""生产级 OddlyVoice Wyoming Stdio 常驻插件模板（支持 keepAlive 多轮复用）"""
import json
import os
import sys

# 防止第三方库把进度条/日志污染到 stdout
os.environ.setdefault("HF_HUB_DISABLE_PROGRESS_BARS", "1")
os.environ.setdefault("TQDM_DISABLE", "1")


def log(msg: str) -> None:
    """所有调试日志只能写 stderr，绝不写 stdout"""
    sys.stderr.write(f"[my-asr] {msg}\n")
    sys.stderr.flush()


def read_exact(n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sys.stdin.buffer.read(n - len(buf))
        if not chunk:
            raise EOFError("stdin closed mid-frame")
        buf.extend(chunk)
    return bytes(buf)


def read_event():
    line = sys.stdin.buffer.readline()
    if not line:
        return None, {}, b""
    hdr = json.loads(line.decode("utf-8"))
    data = hdr.get("data") or {}
    dlen = int(hdr.get("data_length", 0))
    if dlen > 0:
        data = json.loads(read_exact(dlen).decode("utf-8"))
    plen = int(hdr.get("payload_length", 0))
    payload = read_exact(plen) if plen > 0 else b""
    return hdr, data, payload


def write_event(event_type: str, data: dict) -> None:
    raw = (json.dumps({"type": event_type, "data": data}, ensure_ascii=False) + "\n").encode("utf-8")
    sys.stdout.buffer.write(raw)
    sys.stdout.buffer.flush()


def init_model():
    """在进程启动时加载一次模型，keepAlive=true 下后续听写零冷启动"""
    log("loading model...")
    # 例如：return WhisperModel("small", device="cuda", compute_type="float16")
    return None


def transcribe_pcm(model, pcm_bytes: bytes, language: str) -> str:
    """将 16kHz / 16-bit LE / Mono PCM 转为文本"""
    sec = len(pcm_bytes) / 32000.0
    if sec < 0.1:
        raise ValueError("音频过短，未检测到有效语音")
    # 在此处调用真实推理模型
    return f"识别示例（语言={language or 'auto'}，时长={sec:.2f}s）"


def main() -> None:
    model = init_model()
    language = "zh"
    pcm = bytearray()

    while True:
        try:
            hdr, data, payload = read_event()
        except EOFError:
            break
        except Exception as exc:
            log(f"read error: {exc}")
            break

        if hdr is None:
            break

        kind = hdr.get("type", "")
        if kind == "describe":
            write_event("info", {"asr": [{"name": "my-local-asr"}]})
        elif kind == "transcribe":
            language = str(data.get("language") or language)
        elif kind == "audio-start":
            pcm.clear()
        elif kind == "audio-chunk":
            pcm.extend(payload)
            # 若支持流式模型，可在此高频输出 partial：
            # write_event("transcript-chunk", {"text": partial_text})
        elif kind == "audio-stop":
            try:
                text = transcribe_pcm(model, bytes(pcm), language)
                write_event("transcript", {"text": text})
            except Exception as exc:
                # error 结束本轮，宿主会丢弃当前进程并在下轮启动新进程
                write_event("error", {"text": str(exc)})
            finally:
                pcm.clear()


if __name__ == "__main__":
    main()
```

配套的 `.ovp.json` 清单：

```json
{
  "ovpp": 1,
  "id": "my-local-asr",
  "name": "我的本地语音引擎（常驻）",
  "shortName": "本地ASR",
  "version": "1.0.0",
  "description": "基于 Wyoming Stdio 的常驻本地语音识别插件，零端口占用、零冷启动。",
  "tags": ["本地离线", "Wyoming Stdio", "常驻免启"],
  "icon": "terminal",
  "iconSvg": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M5 7l5 5-5 5\"/><path d=\"M12 19h7\"/></svg>",
  "permissions": {
    "domains": [],
    "localExec": true
  },
  "configSchema": [
    {
      "key": "pythonPath",
      "label": "Python 路径",
      "type": "text",
      "default": "python",
      "required": true
    },
    {
      "key": "scriptPath",
      "label": "插件脚本绝对路径",
      "type": "text",
      "placeholder": "C:\\path\\to\\my_asr_plugin.py",
      "required": true
    },
    {
      "key": "language",
      "label": "识别语言",
      "type": "text",
      "default": "zh",
      "required": false
    }
  ],
  "transport": {
    "protocol": "wyoming-stdio",
    "command": "{{config.pythonPath}}",
    "args": ["-u", "{{config.scriptPath}}"],
    "env": {
      "PYTHONUNBUFFERED": "1",
      "PYTHONUTF8": "1"
    },
    "language": "{{config.language}}",
    "chunkMs": 20,
    "keepAlive": true
  }
}
```

> **提示**：对于 Python 插件，在 `args` 中加 `"-u"` 并设置 `PYTHONUNBUFFERED=1`、`PYTHONUTF8=1`，可以彻底杜绝 Windows GBK 编码与管道缓冲问题；并且宿主会将 `command`、`args`、`env` 拼接为签名（`stdio_signature`），只要用户修改了配置项，下一次调用会自动优雅重启常驻子进程使新配置生效。

---

## 7. 插件源目录与分发（`index.json`）

可以将多个 `.ovp.json` 托管在 GitHub Pages、Cloudflare R2、私有 Git 仓库静态页面或本地 HTTP 服务上，并通过一个 `index.json`（`ovppIndex: 1`）供用户一键订阅：

```json
{
  "ovppIndex": 1,
  "name": "示例语音插件源",
  "description": "开源与自建开放标准语音识别插件集合",
  "plugins": [
    {
      "id": "groq-whisper",
      "name": "Groq Whisper Large v3 Turbo",
      "shortName": "Groq",
      "version": "1.0.0",
      "protocol": "openai-http",
      "icon": "bolt",
      "iconSvg": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M13 3l-7 10h6l-1 8 7-10h-6z\"/></svg>",
      "description": "超快云端 OpenAI 兼容接口",
      "url": "https://example.com/plugins/groq-whisper.ovp.json",
      "sha256": "可选：64位小写十六进制 SHA-256，用于防篡改校验"
    }
  ]
}
```

插件源条目的 `icon` 和 `iconSvg` 字段均为可选：提供 `iconSvg` 后，用户在插件源列表中**安装前即可直接预览单色矢量 Logo**；省略时按协议显示默认 Tabler 图标（`openai-http` 云朵、`ws-stream` 拼图、`wyoming-tcp` 网络节点、`wyoming-stdio` 终端、`system-speech` 麦克风），并在安装后以目标 `.ovp.json` 内置的必填 `iconSvg` 为准。

### 批量安装

- 可以一次拖入多个 `.ovp.json` 文件、文件夹或 ZIP 压缩包，也可以从文件对话框选择 ZIP。可以把多个清单放在 ZIP 根目录或子目录。核对确认页中的插件及其权限后，点一次「确认安装」或「授权并安装」。
- ZIP 导入只读取 `.ovp.json` 清单，包内的 `index.json`、脚本和其他附件不会安装。若插件依赖本地程序，请先按插件说明单独安装该程序。每个 ZIP 最大 32 MiB、最多 4096 个条目。每份清单解压后最大 512 KiB，一批最多处理 256 份本地文件或包内清单。
- 从插件源批量安装时，宿主会校验条目提供的 `sha256`，并跳过需要本地执行权限的 `wyoming-stdio` 插件。可点击对应条目的「查看并安装」进行授权。

---

## 8. 安全沙箱与校验规则

OddlyVoice 宿主层在导入与运行期执行以下强制校验：

1. **传输协议限 HTTPS**：远程导入单个 `.ovp.json` 或订阅 `index.json` 仅允许 `https://`，仅在访问本机回环地址（`127.0.0.1` / `localhost` / `::1`）时放行 `http://`。
2. **严格域名白名单**：每次 HTTP/WS/TCP 连接及每次 HTTP 重定向都必须命中 `permissions.domains`。
3. **本地命令显式授权与磁盘防篡改**：`wyoming-stdio` 必须同时满足 `manifest.permissions.localExec == true` 且 `registry.json` 中 `approvedLocalExec == true`；宿主启动加载时会复算磁盘 `.ovp.json` 的 SHA-256，如文件在安装后被篡改则自动撤销 `approvedLocalExec` 授权。
4. **体积与保留字保护**：清单与插件源上限 512 KB，禁止覆盖内置模板 ID；本地敏感密钥（`type: "secret"`、LLM/Jev API Key）在 Windows 上采用系统 DPAPI 加密持久化。
5. 在「已安装插件」中保存配置或卸载插件时，宿主会调用 `evict_plugin_runtime(plugin_id)`，关闭旧的预热连接与常驻子进程。

---

## 9. 调用速度与稳定性调优手册

以下是实测验证过的高收益性能与稳定性最佳实践：

### 9.1 消除冷启动延迟

1. **常驻模式优先**：本地插件一律开启 `"keepAlive": true`，并将重量级初始化（模型加载、设备注册缓存、TLS/WS 上游建连）放到进程启动期或后台预热中完成。OddlyVoice 在**应用启动与切换渠道时**就会自动预热 `keepAlive` 插件，实现首次按键即用。
2. **复用 HTTP/WS 客户端**：插件内部切忌每次识别都 `reqwest::Client::new()` 或新建 HTTP Session，应全局复用带连接池（Keep-Alive `60–90s`）与 `TCP_NODELAY` 的客户端。
3. **开启 `TCP_NODELAY`**：流式音频每 20–40ms 发送小帧（几百字节）；如果不关闭 Nagle 算法，Windows 的 Delayed ACK 会让每个小包白白卡顿 **40–200ms**。
4. **避免在 `ws-stream` 握手 URL 中放 `{{uuid}}`**：保留静态 URL/Headers 可触发宿主在按键瞬间提前 300ms 预热 WS 握手。
5. **长连接设置空闲 TTL**：云端 WebSocket/长连接通常在空闲 60s 后被 NAT 或服务端静默断开；在插件内记录 `last_used`（如超过 `50s` 主动重连），并在首包发送失败时自动无感重连一次，彻底消除「隔了一分钟再说话必失败一次」的问题。

### 9.2 避免 Windows 并发与定时器陷阱

1. **必须全双工异步收发**：不要在 `while frame = audio.recv()` 循环里夹带 `sleep(1ms)` 或 `recv_timeout(1ms)` 去轮询服务端下行消息。Windows 默认系统时钟粒度为 **15.6ms**，每 20ms 音频帧 sleep 一次 `1ms` 会导致 4 秒音频平白多耗 **3.3 秒以上**！务必拆分为读写双端并用 `select!` / 独立读写线程并发处理。
2. **合理的分片大小 `chunkMs`**：
   - 使用 20ms Opus 帧或追求极致首字延迟：设 `"chunkMs": 20`（640 B/包）。
   - 普通云端流式 PCM WebSocket：设 `"chunkMs": 40`（1280 B/包）。
   - 不建议超过 `100ms`，否则实时流式预览会明显卡顿。
3. **渐进式尾轮询退避**：若上游协议停录后需要轮询定稿，优先使用 `[60ms, 90ms, 130ms, 180ms, 250ms]` 的渐进间隔，而不是一上来就固定 `sleep(250ms)`。

### 9.3 宿主超时预算与容错约定

| 阶段 | 宿主超时限制 | 插件侧建议 |
| :--- | :---: | :--- |
| 录音进行中（`audio-stop` 发出前） | `120s` 静默宽限 | 支持非流式本地模型全程不发 `transcript-chunk`、仅在停录后返回 `transcript`，不会被误杀。 |
| 停录定稿阶段（`audio-stop` / `endMessage` 发出后） | `15s` 总限时 | 上游请求超时建议控制在 `8–12s` 以内，确保在宿主超时前主动返回清晰的 `error` 文案。 |
| 「测试连接」探针（`describe`） | `1.2s`（Stdio / Wyoming TCP）<br>`8s`（HTTP / WS） | `describe` 应立即回复 `info`，不要等模型加载完才回复（可将重量级加载异步化或放到后台线程）。 |

---

## 10. 本地调试、自动化测试与排错清单

### 10.1 脱离 GUI 独立压测 `wyoming-stdio` 插件

开发本地插件时，强烈建议先用下面的 Python 脚本文本模拟 OddlyVoice 宿主连续跑 2 轮会话（含 `describe`、非对齐尾帧、多轮复用），确认延迟与退出码全部正常后再导入主程序：

```python
import json, math, struct, subprocess, time

CMD = ["python", "-u", "my_asr_plugin.py"]  # 替换为你的插件命令

proc = subprocess.Popen(CMD, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

# 1) 测试 describe 探针
t0 = time.perf_counter()
proc.stdin.write(b'{"type":"describe"}\n')
proc.stdin.flush()
print(f"describe ({(time.perf_counter()-t0)*1000:.1f}ms):", proc.stdout.readline().decode().strip())

# 2) 构造 0.6s PCM16 + 非对齐尾帧（故意测试帧对齐逻辑）
samples = [int(500 * math.sin(2 * math.pi * 440 * i / 16000)) for i in range(9600 + 180)]
pcm = struct.pack("<" + "h" * len(samples), *samples)

# 3) 连续跑 2 轮会话验证 keepAlive 复用
for round_idx in (1, 2):
    ts = time.perf_counter()
    proc.stdin.write(b'{"type":"transcribe","data":{"language":"zh"}}\n')
    proc.stdin.write(b'{"type":"audio-start","data":{"rate":16000,"width":2,"channels":1}}\n')
    for pos in range(0, len(pcm), 640):
        chunk = pcm[pos : pos + 640]
        hdr = json.dumps({
            "type": "audio-chunk",
            "data": {"rate": 16000, "width": 2, "channels": 1},
            "payload_length": len(chunk),
        }).encode() + b"\n"
        proc.stdin.write(hdr + chunk)
    proc.stdin.write(b'{"type":"audio-stop"}\n')
    proc.stdin.flush()

    while True:
        line = proc.stdout.readline().decode("utf-8", "replace").strip()
        if not line:
            raise RuntimeError("插件提前关闭了 stdout！")
        evt = json.loads(line)
        print(f"[round {round_idx}]", evt)
        if evt.get("type") in ("transcript", "error"):
            print(f"[round {round_idx}] done in {(time.perf_counter()-ts)*1000:.0f}ms")
            break

proc.stdin.close()
rc = proc.wait(timeout=5)
print("exit code:", rc)
```

### 10.2 常见故障速查表

| 现象 / 报错 | 常见原因 | 解决方案 |
| :--- | :--- | :--- |
| 导入时提示「无法解析 `.ovp.json`」 | JSON 语法错误（如末尾多余逗号）、非 UTF-8 编码、或 `protocol` 拼写错误 | 宿主已自动剥离 UTF-8 BOM；请确保合法 JSON 并检查 `ovpp: 1` 及协议枚举值（`system-speech` / `openai-http` / `ws-stream` / `wyoming-tcp` / `wyoming-stdio`）。 |
| 「插件尝试访问未授权域名」 | URL 或重定向后的 Host 不在 `permissions.domains` 中 | 将目标域名精确加入 `permissions.domains`（或使用 `*.domain.com`）。 |
| 「未授权本地命令执行」 | 插件安装时未获得授权，或磁盘清单后来发生了变化 | 在「添加插件」中重新导入，核对命令和参数后再授权本地执行。 |
| 识别一直卡住直到 15s 超时 | `wyoming-stdio` 写出后未 `flush()`；或 `stdout` 混入了非 JSON 日志导致解析错位 | Python 加 `-u` 并在每次写入后 `flush()`；所有日志改写 `stderr`。 |
| 第二次说话失败或明显变慢 | 插件在第一轮 `audio-stop` 后自己 `break` 退出了；或内部长连接空闲超时未重连 | `keepAlive: true` 插件必须是 `while True` 循环，直到 `stdin` EOF 才退出；内部长连接增加空闲 TTL 检查与首包失败自动重连。 |
| 下游报 `Opus 编码失败 -1` | 直接将 40ms 或不规则尾帧送入 20ms Opus 编码器 | 在插件端加 `PcmFramer` 按 320 采样切帧并补零尾帧。 |
| 进程列表里看不到插件进程 | 网络型插件在宿主进程内运行。`wyoming-stdio` 会在启用后按需启动 | 可在「已安装插件」中打开配置，点击「测试连接」验证连通性与延迟。 |
