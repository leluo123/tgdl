# tgdl

> 基于 MTProto 协议的媒体自动下载器 —— 单个 Rust 可执行文件（aarch64 静态链接）

轮询你指定的会话（自己账号的对话、群组、频道），把新出现的媒体文件自动下载到本地。

> ## ⚠️ 免责声明 / Disclaimer
>
> 本项目**仅用于学习与研究**（MTProto 协议、Rust 异步网络编程、断点续传实现）。
>
> - 只能用于**你自己的账号**、以及**你自己有权访问**的内容；
> - 不得用于批量爬取、搬运、盗链、传播违法或侵权内容；
> - 本项目**不包含**任何绕过网络限制的服务器、节点或服务（`proxy` 字段只是标准的
>   SOCKS5 客户端支持，默认关闭）；
> - **请遵守你所在地的法律法规。若你所在的国家/地区不允许访问或使用相关的通讯服务，
>   请不要下载、不要安装、不要使用本项目**；
> - 一切使用行为及后果由使用者自行承担，作者不承担任何责任。

---

## 特性

- 单二进制，**静态链接 musl，无运行时依赖**（`aarch64-unknown-linux-musl`，约 2.8MB）
- **断点续传**：断点 = 磁盘上文件的真实大小，永远 append；断网 / 断电 / 重启后接着下
- 失败自动重试（指数退避 2s → 120s，无限重试）
- 水位线（per-chat last message id）防止把历史消息全下回来
- 配置一个 `config.json` 就够，也可当 systemd 服务 / Android `service.d` 脚本开机自启
- 可选 SOCKS5 出站代理（`proxy` 字段，默认 `null`）

## 用法

```
tgdl run               # 常驻：轮询 + 下载（systemd / nohup 用这个）
tgdl whoami            # 看当前登录账号
tgdl list [chat]       # 打印最近消息（调试）；chat 例子 me / -1001234567890
tgdl login             # 交互式登录：手机号 → 验证码 →（两步验证密码）
tgdl import <dc> <hex> # 把一对 (dc_id, 256 字节 auth_key) 写进 session 文件
```

配置文件默认 `./config.json`，可用环境变量 `TGDL_CONFIG=/path/config.json` 指定。

### 配置示例（`config.example.json`）

```jsonc
{
  "api_id": 4,
  "api_hash": "014b35b6184100b085b0d0572f9b5103",
  "session": "/opt/tgdl/session.json",   // session 文件；state 文件写在同目录
  "download_dir": "/opt/tgdl/downloads",
  "chats": ["me", "-1001234567890"],     // "me" = 自己的收藏夹；-100… = Bot API 风格的频道 id
  "proxy": null,                          // 例如 "socks5://127.0.0.1:7890"
  "poll_secs": 5
}
```

`api_id` / `api_hash` 用的是 Telegram Desktop 公开的那对（17349 / `3445…`）；官方 Android 的 4 / `014b…`
已被列入 published 黑名单（登录相关调用会直接报 `API_ID_PUBLISHED_FLOOD`）。如果这套也被封，
请换成你自己在 my.telegram.org 申请的 api_id。

### 部署 A · Linux ARM（Armbian / Ubuntu / Debian）

```sh
unzip tgdl-arm-dist.zip -d /root/tgdl-dist
cd /root/tgdl-dist && sh install.sh     # 装到 /opt/tgdl，注册并启动 tgdl.service
systemctl status tgdl; tail -f /opt/tgdl/tgdl.log
```

### 部署 B · Android

```sh
adb push tgdl-aarch64-musl /data/local/tmp/tgdl/tgdl
adb push config.json       /data/local/tmp/tgdl/config.json   # 路径改成 /data/local/tmp/tgdl/...
adb shell 'cd /data/local/tmp/tgdl && chmod 755 tgdl && ./tgdl whoami'
adb shell 'cd /data/local/tmp/tgdl && nohup ./tgdl run >> tgdl.log 2>&1 &'
# 开机自启（KernelSU / Magisk 的 service.d）：
adb push deploy/tgdl-android-service-d.sh /data/adb/service.d/tgdl.sh
adb shell 'chmod 755 /data/adb/service.d/tgdl.sh'
```

## 构建

```sh
rustup target add aarch64-unknown-linux-musl
# musl 目标默认的链接器可能还是 gcc/ld，需要让 rustc 用自带的 rust-lld：
LLD=$(find "$(rustc --print sysroot)" -name rust-lld | head -1)
mkdir -p .cargo && printf '[target.aarch64-unknown-linux-musl]\nlinker = "%s"\n' "$LLD" > .cargo/config.toml
cargo build --release --target aarch64-unknown-linux-musl
# 产物: target/aarch64-unknown-linux-musl/release/tgdl
```

本机（x86_64 Linux / WSL）直接 `cargo build` 也可以跑。

依赖：`grammers-client 0.12`（含 `proxy`）、`grammers-session 0.12`
（`default-features = false, features = ["serde"]` —— 不用它自带的 libsql/sqlite，自己用 JSON 存 session，
所以能纯 Rust 交叉编译）、`grammers-mtsender`、tokio、serde_json、simple_logger。

## 工作方式（实现要点）

- **轮询**：每 `poll_secs` 秒 `iter_messages(limit 50)`，只处理 `id > 水位线` 的消息；
  首次见到某 chat 时把水位线设成当前最新（不背历史）
- **下载**：`iter_download(&media).chunk_size(512K).skip_chunks(offset/512K)`，首块丢掉 `offset % 512K`
  的字节，然后**永远 append** 到文件 —— 断点就是文件真实大小，不依赖 state 里的数字
- **只认** `Document / Photo / Sticker`，`WebPage` 等一律跳过
- **重试**：出错 → 重新读取文件大小 → 2s→4s→…→120s 退避 → 从断点续传
- **状态**：`tgdl_state.json`（key = `chat:id`，每 4MB 落盘一次）与 `tgdl_last_ids.json`（水位线）
- **Session**：`session.json` 里存 `home_dc` + `dc_options`（含 256 字节 auth_key）；
  `tgdl login` 会把新登录写回去

## 注意

- `session.json` 里的 auth_key **等同登录权**，别提交到仓库 / 别外传。本项目 `.gitignore` 已忽略
  `session*.json`、`config.json`、`tgdl_state.json` 等。
- **一个 auth_key 只能在一个 IP 上用**：同一个 key 被两个 IP 同时连接会被服务端判定
  `AUTH_KEY_DUPLICATED` 并永久作废（已实测）。多设备请各自独立登录（各自拥有独立 auth_key），
  不要共用同一个 session 文件。
- 纯轮询，不订阅推送；单一账号。

## License

**MIT** — 见 [LICENSE](LICENSE)。

MIT 的唯一实质义务就是**保留署名**：在副本 / 衍生作品里保留版权与许可声明
（版权人 `leluo123`）。其余条文全是「按原样提供、不担保」。
