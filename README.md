# FastTAB for OpenIDEA

<p align="center">
  <img src="logo.png" alt="FastTAB logo" width="160" />
</p>

轻量 **FIM**（Fill-In-the-Middle）灰色幽灵行内补全。Version **0.1.0**，需要 OpenIDEA **plugin API ^1.19**（`fetch_stream` / SSE）。

只走 Completions：`prompt` + `suffix` → `/completions`。Endpoint、Model、API Key 均由你在设置里填写。

## 什么是 FIM？

**FIM（Fill-In-the-Middle）**：模型同时看光标**前面**和**后面**的代码，补上中间缺的那一段（适合在函数中间、括号中间续写）。  
本插件**不做**聊天式 `/chat/completions`，只发 FIM 的 `prompt` + `suffix`。

## 推荐：DeepSeek FIM 怎么配

1. **Settings › Plugins › FastTAB › 连接**
   - **Endpoint**：`https://api.deepseek.com/beta`  
     （官方 FIM 在 **`/beta`**，不要填 `/v1`）
   - **Model**：`deepseek-flash`（或以「探测」列出的 ID 为准）
2. **API Key**  
   - 快速上手页点 **打开 Secrets / 权限** → **Secrets → API Key**  
   - 填 DeepSeek 控制台的 Key；**不要**写进 Endpoint / Model / 普通设置
3. **探测授权**  
   - 点 **探测当前 Endpoint**，网络询问选 **Always allow / 一直允许**

然后回编辑器打字：停顿约 **750ms** 出灰色提示；**Tab** 接受，**Esc** 取消；**Alt+P** 立即请求（建议授予可选 `ide.commands`）。

也可命令面板运行 **FastTAB: 上手说明（怎么填 API）**。

## 其它服务

| 字段 | 填什么 |
| --- | --- |
| **Endpoint** | 兼容 FIM Completions 的基址（例：本机 Ollama `http://localhost:11434`） |
| **Model** | 服务商模型名（必填；可用「探测」看 `/models`） |
| **API Key** | 只在 Secrets 里填；本机无鉴权可跳过 |

远程仅 HTTPS；本机可用 HTTP。URL 不要带用户名、密码、query 或 fragment。

## 常用命令

- `guide` / 设置页「显示上手说明」
- `open-api-key`：打开 Secrets / 权限页
- `open-setup`：打开快速上手设置页
- `probe`：无鉴权 `GET /models`（不发送 Key、不生成）
- `use-settings`：清除命令覆盖，回到设置页控制
- `toggle` / `trigger`（Alt+P）

## 行为摘要

- 单一光标、无选中；取消静默；鉴权/超时失败 Warning 一次
- 上下文约前 **2800** / 后 **480** 字符；流式 SSE，幽灵字一次返回整段
- 输出上限：自动 **192** / Alt+P **256** tokens；去重叠 / 散文 / 回声
- 超时默认：自动 **5s**，Alt+P **12s**；停顿默认 **750ms**（高级页可调）

## 权限说明（Capabilities）

| Capability | 为何需要 |
| --- | --- |
| `storage` / `editor.read` / `editor.write` | 读写编辑器上下文并插入补全 |
| `net:localhost` | 连接本机 FIM 服务（如 Ollama） |
| `net:api.deepseek.com` | 使用 DeepSeek 官方 FIM（`/beta`） |
| `net:ask` | 探测/补全时访问你在设置里填写的其它 Endpoint |
| `secrets` | 用系统钥匙串保存 API Key（插件读不到明文） |
| `ide.commands` | Alt+P 时唤起宿主灰色幽灵提示 |

## 构建

需要 Rust、`wasm32-wasip2`。可选安装 `openidea-plugin` CLI。

```powershell
./build.ps1
# Optional:
./build.ps1 -Link
```

安装：OpenIDEA Settings › Plugins › Install Plugin from Disk（选本插件目录），或 link 后 Reload。

发布到官方插件商店（[openidea-plugins](https://github.com/l0ng-ai/openidea-plugins)）见 `marketplace/README.md`。
