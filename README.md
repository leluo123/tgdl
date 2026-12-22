# tgdl

> Telegram 收件箱自动下载器 —— 单文件 Rust 可执行，专给有 root 的 ARM 设备（Android / Linux ARM）

轮询你指定的聊天（**收藏夹**、**频道**、群组），把新出现的媒体文件自动下载到本地。

- 单二进制，**静态链接 musl，无运行时依赖**（`aarch64-unknown-linux-musl`，约 2.8MB）
- **断点续传**：断点 = 磁盘上文件的真实大小，永远 append；断网/断电/重启后接着下
- 失败自动重试（指数退避 2s → 120s，无限重试）
- 水位线（per-chat last message id）防止把历史消息全下回来
- 配置一个 `config.json` 就够，也可当 systemd 服务 / KernelSU·Magisk 开机自启
- 支持 SOCKS5 代理（`socks5://host:port`）

> 仅用于**你自己的账号、你自己的会话**里你本来就能看到的内容。下载别人群的受限内容、
> 或用来做批量搬运/爬取，请自行确认遵守 Telegram ToS 与当地法律。

---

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

`api_id` / `api_hash` 的默认值 4 / `014b…`是 Telegram 官方 Android 客户端开源代码里公开的那对
（`BuildVars.java`）；如果 Telegram 报 `API_ID_PUBLISHED_FLOOD`，请换成你自己在 my.telegram.org 申请的。

### 部署 A · Linux ARM（Armbian / Ubuntu / Debian）

```sh
unzip tgdl-arm-dist.zip -d /root/tgdl-dist
cd /root/tgdl-dist && sh install.sh     # 装到 /opt/tgdl，注册并启动 tgdl.service
systemctl status tgdl; tail -f /opt/tgdl/tgdl.log
```

### 部署 B · Android（root / KernelSU / Magisk）

```sh
adb push tgdl-aarch64-musl /data/local/tmp/tgdl/tgdl
adb push config.json       /data/local/tmp/tgdl/config.json   # 路径改成 /data/local/tmp/tgdl/...
adb shell 'cd /data/local/tmp/tgdl && chmod 755 tgdl && ./tgdl whoami'
adb shell 'cd /data/local/tmp/tgdl && nohup ./tgdl run >> tgdl.log 2>&1 &'
# 开机自启：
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
- 同一个 auth_key 同时被另一台客户端（比如你手机上的 Telegram 客户端）使用的话，
  对方退出登录有可能让这份 session 一起失效。
- 纯轮询，不订阅 Telegram 推送；单一账号。

## License

**Attribution-Only（署名唯一）** — 见 [LICENSE](LICENSE)。

用、改、分发、商用都随便，**唯一要求是保留署名**（原作者 `leluo123`，
出处 https://github.com/leluo123/tgdl）。软件按「原样」提供，不附带担保。

> 如果你想要一个 GitHub 能自动识别的标准协议：MIT 的效果和这份完全一致
> （MIT 的唯一实质义务就是保留版权声明 = 署名），只是文本更长。
