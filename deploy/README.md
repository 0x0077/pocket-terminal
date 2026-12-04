# 自有云服务器中继

此目录提供 Linux + systemd 部署包。中继复用官方 `bore-cli 0.6.0`，安装时使用 `--version '=0.6.0' --locked`。本地代码和测试不代表已经部署到公网。

需要一台有公网 IP、能被手机移动网络访问的 Linux 云服务器，**不强制购买域名**。推荐已有 systemd 247 或更新版本的发行版；服务器需安装 Rust/Cargo、构建工具与 OpenSSL。一个中继实例只允许一个 Mac 占用固定数据端口。

## 部署到服务器

把本目录复制到服务器，在确认服务器和范围后，以 root 身份运行：

```sh
sh install-relay.sh
systemctl status pocket-relay.service
```

安装脚本会从 crates.io 构建锁定版本，生成 256 位随机中继密钥，保存到 `/etc/pocket-relay/relay-secret`（权限 `600`），并启动 systemd 服务。再次执行会保留已有密钥。未配置密钥、格式不正确或 systemd 无法加载密钥时，服务拒绝启动，不会退化成开放中继。

在云安全组和服务器防火墙中放行：

| TCP 端口 | 用途 |
| --- | --- |
| `7835` | Mac 主动连接的 bore 控制与转发协议，必须通过中继密钥认证 |
| `7443` | 手机连接的 TLS 数据端口，由 Mac 上的 Pocket Terminal 完成 TLS 和配对认证 |

TLS 私钥和手机配对码保留在 Mac 上；中继持有的是独立的中继认证密钥。手机流量会经过服务器，需留意服务器流量额度。中继端口不是普通网页托管，也不应再套一层会终止 TLS 的 HTTP 反向代理。

## 将中继密钥安全复制到 Mac

通过你已信任并验证主机密钥的 SSH/SCP 通道，传送 `/etc/pocket-relay/relay-secret` 到 Mac 项目的 `.pocket-terminal/relay-secret`。不要把密钥贴进聊天、命令行参数、Git 或日志。支持 root SSH 的服务器可以在 Mac 上执行以下命令；如果 root SSH 被禁用，使用服务器已有的受控管理方式传送文件，不要为此开放 root 登录。

```sh
umask 077
mkdir -p .pocket-terminal
scp root@RELAY_IP:/etc/pocket-relay/relay-secret .pocket-terminal/relay-secret
chmod 600 .pocket-terminal/relay-secret
```

这里的 `RELAY_IP` 替换为服务器公网 IP，命令中只出现文件路径，不包含密钥值。

## 从 Mac 启动远程连接

```sh
./target/release/pocket-terminal \
  --remote \
  --relay RELAY_IP \
  --remote-port 7443 \
  --relay-secret-file .pocket-terminal/relay-secret
```

成功握手后程序会自动打开本地配对页面。使用手机相机扫码，并在继续访问之前核对页面上的 TLS 证书 SHA-256 指纹。证书是 Mac 自动生成的自签名证书，**首次访问仍会出现证书提示**，扫码不会绕过该提示。浏览器无法核对指纹时不要盲目继续。

远程证书保存在 `.pocket-terminal/remote/`，与局域网证书分开。如果更换服务器 IP，旧证书会因主机名不同而明确拒绝启动；使用新的 `--state-dir` 生成该地址对应的证书和配对码，再重新扫码。

出门前关闭手机 Wi-Fi，用移动数据验证静态页面、配对和一个可丢弃的终端任务。电脑必须保持开机、联网且服务运行；关机、休眠或合盖睡眠会断开连接，macOS 锁屏也可能阻止终端界面操作。中继断线被检测到后会按原端口重连，终端输入不会自动重发。

## 查看状态、停止和回滚

```sh
systemctl status pocket-relay.service
journalctl -u pocket-relay.service -n 50 --no-pager
systemctl disable --now pocket-relay.service
```

停止 Mac 上的 Pocket Terminal 后，它原有的终端任务仍在电脑上运行。停止中继会切断远程访问。要回滚安装，先停用服务，再删除本部署创建的 `/etc/systemd/system/pocket-relay.service`、`/usr/local/libexec/pocket-relay-start` 和 `/opt/pocket-relay`，运行 `systemctl daemon-reload`，并撤销云安全组/防火墙的两个端口规则。确认不再需要后再删除 `/etc/pocket-relay` 中的密钥。

## 隔离本机验证

`relay_test_server.rs` 是仅监听回环地址的测试夹具：控制端口 `7835`，转发端口 `17445`，要求 `BORE_SECRET` 环境变量包含至少 32 字节的可丢弃测试值。它不属于云端部署入口，也不会操作真实终端。

```sh
cargo run -p pocket-terminal --example relay_test_server
cargo test -p pocket-terminal authenticated_relay_forwards_tcp_and_rejects_wrong_secret -- --ignored --test-threads=1
```

两者会使用同一个本机控制端口，不要同时运行。集成测试创建自己的临时中继，验证双向 TCP 数据和错误密钥拒绝；它不能替代服务器公网、防火墙和真实手机网络验收。

官方实现参考：[bore 项目](https://github.com/ekzhang/bore)、[0.6.0 源码](https://docs.rs/crate/bore-cli/0.6.0/source/src/server.rs)。
