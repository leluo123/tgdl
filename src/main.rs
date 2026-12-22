//! tgdl — Telegram 频道/收藏夹 → 本地自动下载器（Rust 版）
//!
//! 用法:
//!   tgdl run       轮询 chats 里配置的聊天，把新出现的媒体下载到 download_dir
//!   tgdl login     只走一遍登录（会写 session 文件）
//!   tgdl list <chat>  打印最近 10 条消息（调试）
//!   tgdl whoami    打印当前登录账号
//!
//! 配置文件默认 ./config.json（可用环境变量 TGDL_CONFIG 指定）

use std::collections::HashMap;
use std::io::{self, Write as IoWrite};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use grammers_client::media::Media;
use grammers_client::message::Message;
use grammers_client::{Client, SignInError};
use grammers_mtsender::{ConnectionParams, SenderPool};
use grammers_session::storages::MemorySession;
use grammers_session::types::DcOption;
use grammers_session::{Session as GSession, SessionData};
use grammers_session::types::{PeerId, PeerRef};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

const CHUNK: usize = 512 * 1024;
const SAVE_EVERY: u64 = 4 * 1024 * 1024;

// ------------------------------- config ------------------------------------ //

fn d_api_id() -> i32 {
    4
}
fn d_api_hash() -> String {
    "014b35b6184100b085b0d0572f9b5103".to_string()
}
fn d_session() -> String {
    "session.db".to_string()
}
fn d_dir() -> String {
    "downloads".to_string()
}
fn d_poll() -> u64 {
    5
}

#[derive(Debug, Deserialize)]
struct Config {
    #[serde(default = "d_api_id")]
    api_id: i32,
    #[serde(default = "d_api_hash")]
    api_hash: String,
    #[serde(default = "d_session")]
    session: String,
    #[serde(default = "d_dir")]
    download_dir: String,
    #[serde(default)]
    chats: Vec<String>,
    #[serde(default)]
    proxy: Option<String>,
    #[serde(default = "d_poll")]
    poll_secs: u64,
}

// ------------------------------- state ------------------------------------- //

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Rec {
    #[serde(default)]
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    done: bool,
}

type State = HashMap<String, Rec>;
type LastIds = HashMap<String, i32>;

// --------------------------- session file --------------------------------- //
// 不用 grammers 自带的 sqlite 存储（libsql 要 C 工具链，交叉编译麻烦），
// 自己用 JSON 存 home_dc + dc_options（含 auth_key）。会话其它缓存（peer 等）不持久化。

#[derive(Serialize, Deserialize, Default)]
struct SavedSession {
    #[serde(default)]
    home_dc: i32,
    #[serde(default)]
    dc_options: Vec<DcOption>,
}

fn load_session_file(path: &Path) -> SessionData {
    let mut data = SessionData::default();
    if let Ok(s) = std::fs::read_to_string(path) {
        if let Ok(ss) = serde_json::from_str::<SavedSession>(&s) {
            if ss.home_dc > 0 {
                data.home_dc = ss.home_dc;
            }
            for o in ss.dc_options {
                data.dc_options.insert(o.id, o);
            }
        }
    }
    data
}

fn save_session_file(path: &Path, sess: &MemorySession) {
    let mut opts = Vec::new();
    for id in 1..=5 {
        if let Ok(Some(o)) = GSession::dc_option(sess, id) {
            opts.push(o);
        }
    }
    let home = GSession::home_dc_id(sess).unwrap_or(2);
    let ss = SavedSession { home_dc: home, dc_options: opts };
    if let Ok(s) = serde_json::to_string_pretty(&ss) {
        let _ = std::fs::write(path, s);
    }
}

fn load_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(path: &Path, st: &State) {
    if let Ok(s) = serde_json::to_string_pretty(st) {
        let _ = std::fs::write(path, s);
    }
}

fn save_last(path: &Path, last: &LastIds) {
    if let Ok(s) = serde_json::to_string(last) {
        let _ = std::fs::write(path, s);
    }
}

// ------------------------------- helpers ----------------------------------- //

fn prompt(msg: &str) -> String {
    print!("{msg}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    line.trim().to_string()
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c == '\0' { '_' } else { c })
        .collect();
    let s = s.trim().trim_end_matches(|c: char| c == '.' || c == ' ').to_string();
    if s.is_empty() {
        "unnamed".to_string()
    } else {
        s
    }
}

fn ext_from_mime(mime: Option<&str>) -> &'static str {
    match mime.unwrap_or("") {
        "video/mp4" => "mp4",
        "video/x-matroska" => "mkv",
        "video/webm" => "webm",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "application/x-tgsticker" => "tgs",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "application/zip" => "zip",
        "application/x-rar-compressed" => "rar",
        "application/x-7z-compressed" => "7z",
        "application/pdf" => "pdf",
        "application/x-apk" | "application/vnd.android.package-archive" => "apk",
        _ => "bin",
    }
}

/// (size, file name) for media types we know how to save; None for the rest.
fn media_info(m: &Media, msg_id: i32) -> Option<(u64, String)> {
    match m {
        Media::Document(d) => {
            let size = d.size().unwrap_or(0) as u64;
            let mut name = d.name().unwrap_or("").to_string();
            if name.is_empty() {
                name = format!("{}.{}", msg_id, ext_from_mime(d.mime_type()));
            }
            Some((size, name))
        }
        Media::Photo(p) => Some((p.size().unwrap_or(0) as u64, format!("{msg_id}.jpg"))),
        Media::Sticker(s) => {
            let d = &s.document;
            let mut name = d.name().unwrap_or("").to_string();
            if name.is_empty() {
                name = format!("{}.{}", msg_id, ext_from_mime(d.mime_type()));
            }
            Some((d.size().unwrap_or(0) as u64, name))
        }
        _ => None, // WebPage / Geo / Poll / Contact ... 没有可下载的文件
    }
}

fn parse_peer_spec(spec: &str) -> Option<PeerId> {
    if spec == "me" {
        return None; // handled by caller (needs get_me)
    }
    if let Ok(v) = spec.parse::<i64>() {
        return PeerId::from_bot_api_dialog_id(v);
    }
    None
}

// ------------------------------- context ----------------------------------- //

struct Ctx {
    client: Client,
    state: State,
    state_path: PathBuf,
    download_dir: PathBuf,
}

impl Ctx {
    async fn download(&mut self, msg: &Message, chat_key: &str) {
        let mid = msg.id();
        let key = format!("{chat_key}:{mid}");
        if self.state.get(&key).map(|r| r.done).unwrap_or(false) {
            return;
        }
        let media = match msg.media() {
            Some(m) => m,
            None => return,
        };
        let (size, raw_name) = match media_info(&media, mid) {
            Some(x) => x,
            None => return,
        };
        let name = sanitize(&raw_name);
        let path = self.download_dir.join(&name);

        // 断点 = 磁盘实际大小
        let mut have = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        self.state.insert(
            key.clone(),
            Rec {
                name: name.clone(),
                size,
                offset: have,
                done: false,
            },
        );
        if size > 0 && have >= size {
            if let Some(r) = self.state.get_mut(&key) {
                r.done = true;
            }
            save_state(&self.state_path, &self.state);
            log::info!("已完成跳过 #{mid} {name}");
            return;
        }

        log::info!(
            "开始/续传 #{mid} -> {name} (offset={have}/{size})"
        );

        let mut backoff = 2u64;
        loop {
            let mut it = self
                .client
                .iter_download(&media)
                .chunk_size(CHUNK as i32)
                .skip_chunks((have / CHUNK as u64) as i32);
            let mut skip_first = (have % CHUNK as u64) as usize;
            let mut first = true;

            let mut file = match tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .await
            {
                Ok(f) => f,
                Err(e) => {
                    log::error!("打不开文件 {path:?}: {e}");
                    return;
                }
            };

            let mut written = have;
            let mut saved_at = have;
            let mut err: Option<String> = None;

            loop {
                match it.next().await {
                    Ok(Some(mut buf)) => {
                        if first {
                            first = false;
                            if skip_first > 0 {
                                if buf.len() >= skip_first {
                                    buf.drain(..skip_first);
                                } else {
                                    buf.clear();
                                }
                                skip_first = 0;
                            }
                        }
                        if buf.is_empty() {
                            continue;
                        }
                        if let Err(e) = file.write_all(&buf).await {
                            err = Some(format!("写入失败: {e}"));
                            break;
                        }
                        written += buf.len() as u64;
                        if written - saved_at >= SAVE_EVERY {
                            saved_at = written;
                            if let Some(r) = self.state.get_mut(&key) {
                                r.offset = written;
                            }
                            save_state(&self.state_path, &self.state);
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        err = Some(format!("{e}"));
                        break;
                    }
                }
            }
            let _ = file.flush().await;

            if let Some(err) = err {
                have = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                log::warn!("下载中断 #{mid}: {err}；{backoff}s 后从 {have} 继续");
                tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(120);
                continue;
            }

            have = written;
            if let Some(r) = self.state.get_mut(&key) {
                r.offset = written;
            }
            if size == 0 || written >= size {
                if let Some(r) = self.state.get_mut(&key) {
                    r.done = true;
                }
                save_state(&self.state_path, &self.state);
                log::info!("完成 #{mid} {name} ({written} bytes)");
                return;
            }
            // 服务器提前结束但没报错：当作中断，重来一轮
            log::warn!("#{mid} 没下完（{written}/{size}），重试");
            tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(120);
        }
    }
}

// ------------------------------- main -------------------------------------- //

async fn connect(cfg: &Config) -> Result<(Client, Arc<MemorySession>), Box<dyn std::error::Error + Send + Sync>> {
    let data = load_session_file(Path::new(&cfg.session));
    let session = Arc::new(MemorySession::from(data));
    let mut params = ConnectionParams::default();
    if let Some(p) = &cfg.proxy {
        params.proxy_url = Some(p.clone());
    }
    let SenderPool { runner, handle, .. } =
        SenderPool::with_configuration(Arc::clone(&session), cfg.api_id, params);
    let client = Client::new(handle);
    tokio::spawn(runner.run());
    Ok((client, session))
}

async fn ensure_login(client: &Client, cfg: &Config) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if client.is_authorized().await? {
        return Ok(());
    }
    println!("未登录，开始登录流程。");
    let phone = prompt("手机号（国际格式，例如 +8613800000000）：");
    let token = client.request_login_code(&phone, &cfg.api_hash).await?;
    let code = prompt("Telegram 发来的验证码：");
    match client.sign_in(&token, &code).await {
        Ok(_) => {}
        Err(SignInError::PasswordRequired(tok)) => {
            let pw = prompt("两步验证密码：");
            client.check_password(tok, pw.trim()).await?;
        }
        Err(e) => return Err(Box::new(e)),
    }
    println!("登录成功。");
    Ok(())
}

async fn resolve_chats(
    client: &Client,
    specs: &[String],
) -> Result<Vec<(PeerRef, String)>, Box<dyn std::error::Error + Send + Sync>> {
    let mut out = Vec::new();
    for spec in specs {
        let s = spec.trim();
        if s.is_empty() {
            continue;
        }
        let peer = if s == "me" {
            let me = client.get_me().await?;
            let pid = me.id();
            let p = client.resolve_peer(pid.to_ambient_ref()).await?;
            p.to_ref().await?
        } else if let Some(pid) = parse_peer_spec(s) {
            let p = client.resolve_peer(pid.to_ambient_ref()).await?;
            p.to_ref().await?
        } else {
            let name = s.trim_start_matches('@');
            match client.resolve_username(name).await? {
                Some(p) => p.to_ref().await?,
                None => {
                    log::warn!("找不到 chat: {s}");
                    continue;
                }
            }
        };
        let peer = match peer {
            Some(p) => p,
            None => {
                log::warn!("chat 没有可用的 PeerRef: {s}");
                continue;
            }
        };
        let key = peer.id.to_string();
        out.push((peer, key));
    }
    Ok(out)
}


fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return Err("hex length odd".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}

/// 把一对 (dc_id, auth_key hex) 写进 grammers 的 session 里（等价于「已登录」）。
async fn cmd_import(
    cfg: &Config,
    session: &MemorySession,
    dc_id: i32,
    hexkey: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let bytes = hex_decode(hexkey).map_err(|e| format!("hex: {e}"))?;
    if bytes.len() != 256 {
        return Err(format!("auth key 应该是 256 字节，实际 {}", bytes.len()).into());
    }
    let mut key = [0u8; 256];
    key.copy_from_slice(&bytes);
    let mut opt = GSession::dc_option(session, dc_id)?.ok_or_else(|| format!("未知 dc id {dc_id}"))?;
    opt.auth_key = Some(key);
    GSession::set_dc_option(session, &opt).await?;
    GSession::set_home_dc_id(session, dc_id).await?;
    save_session_file(Path::new(&cfg.session), session);
    println!("已导入 dc{dc_id} 的 auth_key，home dc = {dc_id}");
    Ok(())
}

async fn cmd_whoami(client: &Client) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match client.get_me().await {
        Ok(me) => println!("已登录: {} (id {})", me.full_name(), me.id()),
        Err(e) => println!("取 get_me 失败: {e}"),
    }
    Ok(())
}

async fn cmd_list(client: &Client, cfg: &Config, spec: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let chats = resolve_chats(client, &[spec.to_string()]).await?;
    for (peer, _key) in &chats {
        let mut it = client.iter_messages(peer.clone()).limit(15);
        while let Some(m) = it.next().await? {
            let media = m.media();
            let dinfo = media.as_ref().and_then(|mm| media_info(mm, m.id()));
            println!(
                "#{} {:<10} {}",
                m.id(),
                match dinfo {
                    Some((sz, _)) => format!("{sz}B"),
                    None => "nofile".to_string(),
                },
                match dinfo {
                    Some((_, n)) => n,
                    None => {
                        let t = m.text().replace('\n', " ");
                        t.chars().take(40).collect()
                    }
                }
            );
        }
    }
    let _ = cfg;
    Ok(())
}

async fn async_main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    simple_logger::SimpleLogger::new()
        .with_level(log::LevelFilter::Info)
        .init()
        .ok();

    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("run");

    let cfg_path = std::env::var("TGDL_CONFIG").unwrap_or_else(|_| "config.json".to_string());
    let cfg: Config = serde_json::from_str(&std::fs::read_to_string(&cfg_path)?)?;

    let (client, session) = connect(&cfg).await?;

    match cmd {
        "login" => {
            ensure_login(&client, &cfg).await?;
            save_session_file(Path::new(&cfg.session), &session);
            cmd_whoami(&client).await?;
        }
        "whoami" => {
            cmd_whoami(&client).await?;
        }
        "import" => {
            let dc_id: i32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
            let hexkey = args.get(3).map(|s| s.as_str()).unwrap_or("");
            cmd_import(&cfg, &session, dc_id, hexkey).await?;
        }
        "list" => {
            ensure_login(&client, &cfg).await?;
            let spec = args.get(2).cloned().unwrap_or_else(|| "me".to_string());
            cmd_list(&client, &cfg, &spec).await?;
        }
        "run" => {
            ensure_login(&client, &cfg).await?;
            save_session_file(Path::new(&cfg.session), &session);
            if cfg.chats.is_empty() {
                log::warn!("config.chats 是空的，用 ['me'] 兜底");
            }
            let chat_specs: Vec<String> = if cfg.chats.is_empty() {
                vec!["me".to_string()]
            } else {
                cfg.chats.clone()
            };
            let chats = resolve_chats(&client, &chat_specs).await?;
            for (p, k) in &chats {
                log::info!("监听 chat peer={k}");
            }
            let _ = &chats.first().map(|(p, _)| p.clone());

            let base = Path::new(&cfg.session).parent().unwrap_or(Path::new(".")).to_path_buf();
            let state_path = base.join("tgdl_state.json");
            let last_path = base.join("tgdl_last_ids.json");
            let dl_dir = PathBuf::from(&cfg.download_dir);
            let _ = std::fs::create_dir_all(&dl_dir);

            let state: State = load_json(&state_path);
            let mut last_ids: LastIds = load_json(&last_path);

            let mut ctx = Ctx {
                client: client.clone(),
                state,
                state_path: state_path.clone(),
                download_dir: dl_dir,
            };

            // 首次见到这个 chat：把水位线设到当前最新，免得把历史全下回来
            for (peer, key) in &chats {
                if !last_ids.contains_key(key) {
                    let mut it = client.iter_messages(peer.clone()).limit(1);
                    if let Some(m) = it.next().await? {
                        last_ids.insert(key.clone(), m.id());
                        log::info!("首次见到 {key}，水位线设为 {}", m.id());
                    } else {
                        last_ids.insert(key.clone(), 0);
                    }
                }
            }
            save_last(&last_path, &last_ids);

            loop {
                for (peer, key) in &chats {
                    let cur_last = *last_ids.get(key).unwrap_or(&0);
                    let mut it = client.iter_messages(peer.clone()).limit(50);
                    let mut msgs: Vec<Message> = Vec::new();
                    while let Some(m) = it.next().await? {
                        msgs.push(m);
                    }
                    msgs.reverse(); // 旧→新
                    let mut max_id = cur_last;
                    for m in &msgs {
                        let mid = m.id();
                        if mid > cur_last {
                            if m.media().is_some() {
                                log::info!("发现新消息 #{mid} → {key}");
                            }
                            ctx.download(m, key).await;
                        }
                        max_id = max_id.max(mid);
                    }
                    last_ids.insert(key.clone(), max_id);
                }
                save_last(&last_path, &last_ids);
                save_session_file(Path::new(&cfg.session), &session);
                tokio::time::sleep(std::time::Duration::from_secs(cfg.poll_secs)).await;
            }
        }
        other => {
            println!("未知命令: {other}\n用法: tgdl [run|login|list <chat>|whoami]");
        }
    }

    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async_main())
}
