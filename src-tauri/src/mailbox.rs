// 邮箱模块：批量管理微软邮箱（outlook/hotmail），刷新令牌、读收件箱+垃圾箱、提取验证码。
// 由「叠号」fork 增加，供桌面端「邮箱」标签页使用。纯 reqwest + tokio-rustls，无额外系统依赖。
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

const TOKEN_URL: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
const SCOPE: &str = "offline_access https://outlook.office.com/IMAP.AccessAsUser.All";
const IMAP_HOST: &str = "outlook.office365.com";
const DEFAULT_CLIENT_ID: &str = "9e5f94bc-e8a4-4e73-b8be-63364c29d753";
const CONCURRENCY: usize = 8;

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Mailbox {
    pub email: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub checked_at: String,
}

#[derive(Clone, Serialize, Default)]
pub struct MailMsg {
    pub email: String,
    pub folder: String,
    pub subject: String,
    pub from: String,
    pub date: String,
    pub ts: i64,
    pub code: String,
    pub preview: String,
}

#[derive(Serialize)]
pub struct MailResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    #[serde(default)]
    pub history: Vec<MailMsg>,
}

fn store_path(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&dir);
    dir.join("mailboxes.json")
}

fn load(app: &AppHandle) -> Vec<Mailbox> {
    let p = store_path(app);
    match std::fs::read(&p) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

fn save(app: &AppHandle, rows: &[Mailbox]) {
    let p = store_path(app);
    if let Ok(s) = serde_json::to_vec_pretty(rows) {
        let _ = std::fs::write(&p, s);
    }
}

fn parse_line(line: &str) -> Option<Mailbox> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let seps = ["----", "\t", "|", ","];
    let mut parts: Vec<String> = Vec::new();
    for sep in seps {
        if line.contains(sep) {
            parts = line.split(sep).map(|s| s.trim().to_string()).collect();
            break;
        }
    }
    if parts.is_empty() {
        parts = line.split_whitespace().map(|s| s.to_string()).collect();
    }
    if parts.is_empty() || !parts[0].contains('@') {
        return None;
    }
    let email = parts[0].clone();
    let password = parts.get(1).cloned().unwrap_or_default();
    let (client_id, refresh_token) = if parts.len() == 3 {
        (String::new(), parts[2].clone())
    } else {
        (
            parts.get(2).cloned().unwrap_or_default(),
            parts.get(3).cloned().unwrap_or_default(),
        )
    };
    Some(Mailbox {
        email,
        password,
        client_id,
        refresh_token,
        status: "未检测".into(),
        checked_at: String::new(),
    })
}

// ---------- OAuth ----------
async fn refresh_access_token(mb: &mut Mailbox) -> Result<String, String> {
    if mb.refresh_token.is_empty() {
        return Err("没有 refresh_token".into());
    }
    let cid = if mb.client_id.is_empty() {
        DEFAULT_CLIENT_ID.to_string()
    } else {
        mb.client_id.clone()
    };
    let client = crate::platform::new_reqwest_client_builder()
        .build()
        .map_err(|e| e.to_string())?;
    let params = [
        ("client_id", cid.as_str()),
        ("grant_type", "refresh_token"),
        ("refresh_token", mb.refresh_token.as_str()),
        ("scope", SCOPE),
    ];
    let resp = client
        .post(TOKEN_URL)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(
            params
                .iter()
                .map(|(k, v)| format!("{}={}", pct_enc(k), pct_enc(v)))
                .collect::<Vec<_>>()
                .join("&"),
        )
        .send()
        .await
        .map_err(|e| format!("刷新请求失败：{e}"))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let desc = v
            .get("error_description")
            .and_then(|x| x.as_str())
            .unwrap_or("刷新失败");
        return Err(format!("{desc}"));
    }
    if let Some(rt) = v.get("refresh_token").and_then(|x| x.as_str()) {
        mb.refresh_token = rt.to_string();
    }
    match v.get("access_token").and_then(|x| x.as_str()) {
        Some(at) => Ok(at.to_string()),
        None => Err("返回里没有 access_token".into()),
    }
}

// ---------- IMAP (minimal, over tokio-rustls) ----------
fn tls_config() -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // 显式用 ring provider，避免「no process-level CryptoProvider」运行时 panic
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(cfg)
}

struct ImapConn {
    stream: tokio_rustls::client::TlsStream<TcpStream>,
    buf: Vec<u8>,
}

impl ImapConn {
    async fn connect() -> Result<Self, String> {
        let tcp = TcpStream::connect((IMAP_HOST, 993))
            .await
            .map_err(|e| format!("连接失败：{e}"))?;
        let connector = TlsConnector::from(tls_config());
        let dns = ServerName::try_from(IMAP_HOST.to_string()).map_err(|e| e.to_string())?;
        let mut stream = connector
            .connect(dns, tcp)
            .await
            .map_err(|e| format!("TLS 失败：{e}"))?;
        // 读问候行
        let mut tmp = [0u8; 1024];
        let n = stream.read(&mut tmp).await.map_err(|e| e.to_string())?;
        let _greeting = &tmp[..n];
        Ok(ImapConn {
            stream,
            buf: Vec::new(),
        })
    }

    async fn fill(&mut self) -> Result<(), String> {
        let mut tmp = [0u8; 8192];
        let n = self
            .stream
            .read(&mut tmp)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("连接被关闭".into());
        }
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }

    // 读直到出现以 tag 开头的状态行（tag OK/NO/BAD），返回整段原始字节
    async fn read_until_tag(&mut self, tag: &str) -> Result<Vec<u8>, String> {
        let mut consumed = 0usize;
        loop {
            // 在已缓冲数据里按行扫描，正确跳过 {N} 字面量
            let mut i = consumed;
            loop {
                // 找一行结尾
                let line_end = match find_crlf(&self.buf, i) {
                    Some(p) => p,
                    None => break, // 需要更多数据
                };
                let line = &self.buf[i..line_end];
                // 字面量 {N}
                if let Some(nbytes) = literal_len(line) {
                    let data_start = line_end + 2;
                    let data_end = data_start + nbytes;
                    if self.buf.len() < data_end {
                        break; // 等更多数据
                    }
                    i = data_end;
                    continue;
                }
                // 普通行；检查是否为 tag 状态行
                let s = String::from_utf8_lossy(line);
                let st = s.trim_start();
                if st.starts_with(tag) {
                    let after = &st[tag.len()..];
                    let after = after.trim_start();
                    if after.starts_with("OK")
                        || after.starts_with("NO")
                        || after.starts_with("BAD")
                    {
                        let end = line_end + 2;
                        let out = self.buf[..end].to_vec();
                        self.buf.drain(..end);
                        return Ok(out);
                    }
                }
                i = line_end + 2;
            }
            consumed = 0; // 简化：重新从头扫（buf 未被 drain）
            self.fill().await?;
        }
    }

    async fn send(&mut self, line: &str) -> Result<(), String> {
        self.stream
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.stream.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn find_crlf(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < buf.len() {
        if buf[i] == b'\r' && buf[i + 1] == b'\n' {
            return Some(i);
        }
        i += 1;
    }
    None
}

// 若行以 {N} 结尾返回 N
fn literal_len(line: &[u8]) -> Option<usize> {
    let s = std::str::from_utf8(line).ok()?;
    let s = s.trim_end();
    if !s.ends_with('}') {
        return None;
    }
    let open = s.rfind('{')?;
    let inner = &s[open + 1..s.len() - 1];
    let inner = inner.trim_end_matches('+'); // {N+}
    inner.parse::<usize>().ok()
}

async fn imap_fetch(
    email: &str,
    access_token: &str,
    folder_cmd: &str, // IMAP 文件夹名
    limit: usize,
) -> Result<Vec<MailMsg>, String> {
    let mut conn = ImapConn::connect().await?;
    // XOAUTH2
    let auth = format!("user={email}\x01auth=Bearer {access_token}\x01\x01");
    let b64 = base64::engine::general_purpose::STANDARD.encode(auth.as_bytes());
    conn.send(&format!("a1 AUTHENTICATE XOAUTH2 {b64}\r\n")).await?;
    let resp = conn.read_until_tag("a1").await?;
    let resp_s = String::from_utf8_lossy(&resp);
    if !resp_s.contains("a1 OK") {
        // 失败时服务器可能发 "+ base64"，需要补发空行再读；这里直接当失败
        return Err("IMAP 认证失败".into());
    }
    // SELECT
    conn.send(&format!("a2 SELECT \"{folder_cmd}\"\r\n")).await?;
    let sel = conn.read_until_tag("a2").await?;
    if !String::from_utf8_lossy(&sel).contains("a2 OK") {
        return Ok(Vec::new());
    }
    // SEARCH ALL
    conn.send("a3 SEARCH ALL\r\n").await?;
    let search = conn.read_until_tag("a3").await?;
    let search_s = String::from_utf8_lossy(&search);
    let mut ids: Vec<u64> = Vec::new();
    for line in search_s.lines() {
        let l = line.trim_start();
        if let Some(rest) = l.strip_prefix("* SEARCH") {
            for tok in rest.split_whitespace() {
                if let Ok(n) = tok.parse::<u64>() {
                    ids.push(n);
                }
            }
        }
    }
    ids.sort_unstable();
    let take: Vec<u64> = ids.iter().rev().take(limit).cloned().collect();
    let mut out = Vec::new();
    let mut tagn = 10u32;
    for id in take {
        tagn += 1;
        let tag = format!("a{tagn}");
        conn.send(&format!("{tag} FETCH {id} BODY.PEEK[]\r\n")).await?;
        let raw = conn.read_until_tag(&tag).await?;
        if let Some(mb) = extract_rfc822(&raw) {
            out.push(parse_message(email, &mb));
        }
    }
    let _ = conn.send("a999 LOGOUT\r\n").await;
    Ok(out)
}

// 从 FETCH 响应里取出 RFC822 字面量内容
fn extract_rfc822(raw: &[u8]) -> Option<Vec<u8>> {
    // 找第一行里的 {N}
    let crlf = find_crlf(raw, 0)?;
    let first = &raw[..crlf];
    let n = literal_len(first)?;
    let start = crlf + 2;
    let end = (start + n).min(raw.len());
    Some(raw[start..end].to_vec())
}

fn parse_message(email: &str, rfc822: &[u8]) -> MailMsg {
    let parsed = mailparse::parse_mail(rfc822);
    let (subject, from, date, body) = match parsed {
        Ok(m) => {
            let h = &m.headers;
            let get = |name: &str| -> String {
                use mailparse::MailHeaderMap;
                h.get_first_value(name).unwrap_or_default()
            };
            let subject = get("Subject");
            let from = get("From");
            let date = get("Date");
            let body = extract_body(&m);
            (subject, from, date, body)
        }
        Err(_) => (String::new(), String::new(), String::new(), String::new()),
    };
    let ts = parse_date_ts(&date);
    let date_bj = to_beijing(&date);
    let code = extract_code(&subject, &body);
    let preview: String = body.trim().chars().take(400).collect();
    MailMsg {
        email: email.to_string(),
        folder: String::new(),
        subject,
        from,
        date: date_bj,
        ts,
        code,
        preview,
    }
}

fn extract_body(m: &mailparse::ParsedMail) -> String {
    if m.subparts.is_empty() {
        let ct = m.ctype.mimetype.to_lowercase();
        let txt = m.get_body().unwrap_or_default();
        if ct.contains("html") {
            return strip_html(&txt);
        }
        return txt;
    }
    // 先找 text/plain
    for p in &m.subparts {
        if p.ctype.mimetype.eq_ignore_ascii_case("text/plain") {
            if let Ok(t) = p.get_body() {
                return t;
            }
        }
    }
    for p in &m.subparts {
        let b = extract_body(p);
        if !b.trim().is_empty() {
            return b;
        }
    }
    String::new()
}

fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

fn extract_code(subject: &str, body: &str) -> String {
    let text = format!("{subject}\n{body}");
    // 优先关键词附近
    let lower = text.to_lowercase();
    let kws = ["验证码", "verification", "code", "otp", "安全代码", "security code", "pin"];
    for kw in kws {
        if let Some(pos) = lower.find(kw) {
            let tail: String = text[pos..].chars().take(40).collect();
            if let Some(code) = find_digits(&tail) {
                return code;
            }
        }
    }
    find_digits(&text).unwrap_or_default()
}

fn find_digits(s: &str) -> Option<String> {
    let bytes: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let len = i - start;
            if (4..=8).contains(&len) {
                // 前后不能紧挨其它数字（已由边界保证）
                return Some(bytes[start..i].iter().collect());
            }
        } else {
            i += 1;
        }
    }
    None
}

// 极简 RFC2822 日期 → 时间戳（秒）。失败返回 0。
fn parse_date_ts(date: &str) -> i64 {
    // 用 mailparse 的 dateparse
    mailparse::dateparse(date).unwrap_or(0)
}

fn to_beijing(date: &str) -> String {
    let ts = parse_date_ts(date);
    if ts == 0 {
        return date.to_string();
    }
    // 东八区
    let bj = ts + 8 * 3600;
    let (y, mo, d, h, mi, s) = civil_from_unix(bj);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} 北京")
}

// Unix 秒 → 公历（UTC 基础，调用方已加时区偏移）
fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let h = (rem / 3600) as u32;
    let mi = ((rem % 3600) / 60) as u32;
    let s = (rem % 60) as u32;
    // Howard Hinnant's algorithm
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, h, mi, s)
}

// 读一个号的收件箱+垃圾箱，挑最新一封
async fn fetch_latest(mb: &mut Mailbox, per_folder: usize) -> Result<Vec<MailMsg>, String> {
    let at = refresh_access_token(mb).await?;
    mb.status = "有效".into();
    let mut all: Vec<MailMsg> = Vec::new();
    if let Ok(mut inbox) = imap_fetch(&mb.email, &at, "INBOX", per_folder).await {
        for m in inbox.iter_mut() {
            m.folder = "收件箱".into();
        }
        all.append(&mut inbox);
    }
    if let Ok(mut junk) = imap_fetch(&mb.email, &at, "Junk", per_folder).await {
        for m in junk.iter_mut() {
            m.folder = "垃圾箱".into();
        }
        all.append(&mut junk);
    }
    Ok(all)
}

fn now_bj_string() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + 8 * 3600;
    let (y, mo, d, h, mi, s) = civil_from_unix(now);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

// ---------- Tauri 命令 ----------
#[derive(Serialize)]
pub struct ImportResult {
    pub ok: bool,
    pub added: usize,
    pub updated: usize,
    pub total: usize,
}

#[tauri::command]
pub async fn mailbox_import(app: AppHandle, text: String) -> Result<ImportResult, String> {
    let mut rows = load(&app);
    let mut added = 0;
    let mut updated = 0;
    for line in text.lines() {
        if let Some(mb) = parse_line(line) {
            if let Some(ex) = rows
                .iter_mut()
                .find(|r| r.email.eq_ignore_ascii_case(&mb.email))
            {
                ex.password = mb.password;
                ex.client_id = mb.client_id;
                ex.refresh_token = mb.refresh_token;
                ex.status = "未检测".into();
                updated += 1;
            } else {
                rows.push(mb);
                added += 1;
            }
        }
    }
    let total = rows.len();
    save(&app, &rows);
    Ok(ImportResult {
        ok: true,
        added,
        updated,
        total,
    })
}

#[derive(Serialize)]
pub struct ListRow {
    pub email: String,
    pub status: String,
    pub checked_at: String,
}

#[derive(Serialize)]
pub struct ListResult {
    pub rows: Vec<ListRow>,
    pub total: usize,
    pub valid: usize,
}

#[tauri::command]
pub async fn mailbox_list(app: AppHandle) -> Result<ListResult, String> {
    let rows = load(&app);
    let valid = rows.iter().filter(|r| r.status == "有效").count();
    let total = rows.len();
    Ok(ListResult {
        rows: rows
            .into_iter()
            .map(|r| ListRow {
                email: r.email,
                status: r.status,
                checked_at: r.checked_at,
            })
            .collect(),
        total,
        valid,
    })
}

#[derive(Serialize)]
pub struct CheckProgress {
    pub ok: bool,
    pub done: usize,
    pub total: usize,
    pub valid: usize,
}

// 同步（阻塞直到全部检测完）；前端分批调用或整体调用
#[tauri::command]
pub async fn mailbox_check(app: AppHandle, email: Option<String>) -> Result<CheckProgress, String> {
    let mut rows = load(&app);
    let sem = Arc::new(Semaphore::new(CONCURRENCY));
    let indices: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| email.as_ref().map(|e| &r.email == e).unwrap_or(true))
        .map(|(i, _)| i)
        .collect();
    let total = indices.len();
    let mut handles = Vec::new();
    for &i in &indices {
        let mut mb = rows[i].clone();
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.ok();
            let ok = refresh_access_token(&mut mb).await.is_ok();
            mb.status = if ok { "有效".into() } else { "需手动重登".into() };
            mb.checked_at = now_bj_string();
            (mb, ok)
        }));
    }
    let mut valid = 0;
    for (h, &i) in handles.into_iter().zip(indices.iter()) {
        if let Ok((mb, ok)) = h.await {
            rows[i] = mb;
            if ok {
                valid += 1;
            }
        }
    }
    save(&app, &rows);
    Ok(CheckProgress {
        ok: true,
        done: total,
        total,
        valid,
    })
}

// 收件中心：收所有有效号，每号返回最新一封
#[tauri::command]
pub async fn mailbox_collect(app: AppHandle) -> Result<Vec<MailMsg>, String> {
    let mut rows = load(&app);
    let sem = Arc::new(Semaphore::new(CONCURRENCY));
    let indices: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.status == "有效" || r.status.is_empty() || r.status == "未检测")
        .map(|(i, _)| i)
        .collect();
    let mut handles = Vec::new();
    for &i in &indices {
        let mut mb = rows[i].clone();
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.ok();
            let res = fetch_latest(&mut mb, 3).await;
            mb.checked_at = now_bj_string();
            match res {
                Ok(mut msgs) => {
                    msgs.sort_by_key(|m| std::cmp::Reverse(m.ts));
                    let latest = msgs.into_iter().next();
                    mb.status = "有效".into();
                    (mb, latest)
                }
                Err(_) => {
                    mb.status = "需手动重登".into();
                    (mb, None)
                }
            }
        }));
    }
    let mut out: Vec<MailMsg> = Vec::new();
    for (h, &i) in handles.into_iter().zip(indices.iter()) {
        if let Ok((mb, latest)) = h.await {
            rows[i] = mb;
            if let Some(m) = latest {
                out.push(m);
            }
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(m.ts));
    save(&app, &rows);
    Ok(out)
}

// 单账号历史（最近 15 封，收件箱+垃圾箱）
#[tauri::command]
pub async fn mailbox_mail(app: AppHandle, email: String) -> Result<MailResult, String> {
    let mut rows = load(&app);
    let idx = rows.iter().position(|r| r.email == email);
    let idx = match idx {
        Some(i) => i,
        None => {
            return Ok(MailResult {
                ok: false,
                msg: Some("找不到该邮箱".into()),
                history: vec![],
            })
        }
    };
    let mut mb = rows[idx].clone();
    let res = fetch_latest_n(&mut mb, 15).await;
    mb.checked_at = now_bj_string();
    match res {
        Ok(mut msgs) => {
            mb.status = "有效".into();
            rows[idx] = mb;
            save(&app, &rows);
            msgs.sort_by_key(|m| std::cmp::Reverse(m.ts));
            Ok(MailResult {
                ok: true,
                msg: None,
                history: msgs,
            })
        }
        Err(e) => {
            mb.status = "需手动重登".into();
            rows[idx] = mb;
            save(&app, &rows);
            Ok(MailResult {
                ok: false,
                msg: Some(e),
                history: vec![],
            })
        }
    }
}

async fn fetch_latest_n(mb: &mut Mailbox, per_folder: usize) -> Result<Vec<MailMsg>, String> {
    fetch_latest(mb, per_folder).await
}

#[tauri::command]
pub async fn mailbox_delete(app: AppHandle, emails: Vec<String>) -> Result<bool, String> {
    let lset: std::collections::HashSet<String> =
        emails.iter().map(|e| e.to_lowercase()).collect();
    let rows: Vec<Mailbox> = load(&app)
        .into_iter()
        .filter(|r| !lset.contains(&r.email.to_lowercase()))
        .collect();
    save(&app, &rows);
    Ok(true)
}

#[tauri::command]
pub async fn mailbox_clear(app: AppHandle) -> Result<bool, String> {
    save(&app, &[]);
    Ok(true)
}

#[tauri::command]
pub async fn mailbox_export(app: AppHandle, emails: Option<Vec<String>>) -> Result<String, String> {
    let rows = load(&app);
    let filter: Option<std::collections::HashSet<String>> =
        emails.map(|v| v.iter().map(|e| e.to_lowercase()).collect());
    let mut lines = Vec::new();
    for r in rows {
        if let Some(ref f) = filter {
            if !f.contains(&r.email.to_lowercase()) {
                continue;
            }
        }
        lines.push(format!(
            "{}----{}----{}----{}",
            r.email, r.password, r.client_id, r.refresh_token
        ));
    }
    Ok(lines.join("\n"))
}

// 避免未使用告警
#[allow(dead_code)]
fn _unused(_c: Cursor<Vec<u8>>) {}


fn pct_enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{:02X}", b)),
        }
    }
    o
}
