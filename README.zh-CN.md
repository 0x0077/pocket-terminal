# Pocket Terminal

出门后，用手机继续操作 Mac 上正在运行的终端程序。

出门前用 Pocket Terminal 启动 Claude Code（或任何命令），手机扫码，之后用流量就能继续看输出、回复消息、批准权限。程序始终在你的 Mac 上运行，手机只是多了一个看它、操作它的窗口。

[English](README.md)

- **Claude Code 聊天界面**：消息、Markdown 排版的回复、折叠成卡片的工具调用，权限确认变成大按钮。点一下就能切回原始终端。
- **其他命令用真实终端画面**：颜色、光标、中文对齐、600 行历史，常用快捷键（Esc、Ctrl+C、Shift+Tab、方向键）。
- **切换网络不断线**：Wi-Fi 和移动数据之间切换会自动重连，从断开的地方接着显示；断网时输入的内容会排队，恢复后补发，并且只发一次。
- **Mac 锁屏也能用**：输入直接写进程序的伪终端，不投屏，不需要辅助功能权限，不占用剪贴板。
- **单个小程序**：约 7 MB，手机网页已打包在里面。不需要 Node.js，运行时不下载任何东西，不用注册账号。

> 目前只支持 macOS。

## 安装

```sh
curl -fsSL https://github.com/0x0077/pocket-terminal/releases/latest/download/install.sh | sh
```

脚本会按 CPU（Apple Silicon 或 Intel）下载对应的程序，校验 SHA-256 后装到 `~/.local/bin`。用 `POCKET_TERMINAL_VERSION=v0.1.0` 指定版本，用 `POCKET_TERMINAL_INSTALL_DIR` 指定安装目录。卸载直接删掉这个文件即可。

手机在外面要能连回 Mac，还需要二选一：

| | [Tailscale](https://tailscale.com/download)（推荐） | `cloudflared` |
| --- | --- | --- |
| 安装 | Mac 和手机都装，登录同一个账号 | 只在 Mac 上 `brew install cloudflared` |
| 实时输出 | WebSocket 推送，延迟最低 | 轮询，稍慢 |
| 隐私 | 你的设备之间端到端加密 | Cloudflare 会解密转发，能看到内容 |
| 地址 | 固定 | 每次启动都变，需要重新扫码 |

检测到 Tailscale 就自动用它，否则用 Cloudflare。

## 使用

在项目文件夹里运行：

```sh
pocket-terminal claude --continue
```

`pocket-terminal` 后面就是要运行的命令。终端里会显示二维码，用手机相机扫一下即可。电脑照常使用：输出照样显示在终端窗口里，键盘照常能输入。终端尺寸跟随最近操作的那一端，手机离开几秒后电脑自动恢复原来的尺寸。

更多例子：

```sh
pocket-terminal zsh                    # 任意 shell 或终端程序
pocket-terminal --tailscale claude     # 指定用 Tailscale
pocket-terminal --cloudflare claude    # 指定用 Cloudflare 临时隧道
pocket-terminal --local claude         # 只在本机调试，打开 http://127.0.0.1:7443
```

托管的程序退出时，Pocket Terminal 跟着退出。关掉手机页面不会停止电脑上的任何东西。

**正式依赖之前**：先关掉手机 Wi-Fi，用流量完整试一次。Mac 必须开机、联网、不休眠（合上盖子通常会休眠）。

## 聊天界面的原理

命令是 `claude` 时，Pocket Terminal 会通过 `--settings` 加一个 `SessionStart` hook，让 Claude Code 报告它正在写的对话记录文件。服务端跟踪这个文件，把新内容推给手机，手机渲染成聊天。权限确认这类选择题从实时终端画面中识别出来，变成按钮；点按钮发送的就是你手动会按的方向键和回车。

因为用到了 `--settings`，你自己传 `--settings` 或用 `claude -p` 时只显示终端画面。回复要等 Claude Code 写进对话记录才出现，所以是一段一段出现，不是逐字出现。

## 安全

- **配对码**：随机 256 位，放在二维码网址的 `#pair=` 部分，浏览器不会把这部分发给服务器。页面读取后立刻从地址栏清除，保存在手机浏览器本地，直到你点「断开」。拿到二维码的人就能控制程序，不要截图分享。
- **每个接口都要认证**，拒绝其他网站发起的请求和 WebSocket 连接，终端文本从不当作 HTML 插入页面。
- **本地数据**保存在启动目录的 `.pocket-terminal/`：配对码、直连模式的 TLS 密钥和日志，只有你自己可读。请把它加进 `.gitignore`。删除 `.pocket-terminal/token` 即可让已配对的手机失效（Cloudflare 模式每次启动都会换新码）。
- **日志只记录收到了输入**（类型和字节数），从不记录内容。
- **Cloudflare 模式不是端到端加密**：Cloudflare 会解密并转发流量。介意的话请用 Tailscale。

发现安全问题请看 [SECURITY.md](SECURITY.md)。

## 其他连接方式

| 参数 | 作用 |
| --- | --- |
| `--public-url https://host:port --listen 0.0.0.0:port` | 使用你自己的公网地址。会生成自签名证书，信任前先在配对页核对 SHA-256 指纹。 |
| `--listen 0.0.0.0:7443 --tls-host 192.168.1.20` | 仅局域网，走 HTTPS。 |
| `--remote --relay HOST --relay-secret-file FILE` | 通过自建的 [bore](https://github.com/ekzhang/bore) 中继，见 [deploy/README.md](deploy/README.md)。 |
| `--state-dir DIR` | 配对码和密钥的保存位置（默认 `.pocket-terminal`）。 |
| `--no-open` | 不自动在浏览器打开本地配对页。 |

不带命令运行 `pocket-terminal` 会进入早期的实验性自动化模式：通过 macOS 辅助功能读取和输入已经打开的 Terminal、Warp 窗口。它远不如托管命令可靠，而且需要辅助功能权限。

## 限制

- 只支持 macOS，计划支持 Linux。
- 无法接入已经在运行的程序，需要通过 Pocket Terminal 启动（`claude --continue` 可以接上上次的对话）。

## 从源码构建

需要 Rust（stable）、Wasm 编译目标和 `wasm-bindgen-cli`：

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
sh scripts/build.sh            # 先构建手机网页，再生成 target/release/pocket-terminal
```

CI 运行的检查：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo clippy -p pocket-web --target wasm32-unknown-unknown --all-targets
cargo test --workspace
```

目录：`crates/server`（Rust 服务端、伪终端托管、连接方式），`crates/web`（用 Rust 写、编译成 WebAssembly 的手机网页），`crates/protocol`（两边共用的数据类型），`web/`（HTML 和 CSS，构建时打包进程序）。

发布：改好 `Cargo.toml` 里的 `version`，推送同名标签（如 `v0.1.0`），发布流程会构建两种 Mac 程序、生成校验文件，连同 `install.sh` 一起发布。

## 许可证

[MIT](LICENSE)。Pocket Terminal 是独立项目，与 Anthropic 无关。
