use crate::model::*;
use futures_util::StreamExt;
use reqwest::header::{self, HeaderMap};
use reqwest::{Client, StatusCode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tauri::Manager as TauriManager;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn err<E: std::fmt::Display>(message: E) -> String {
    message.to_string()
}

#[derive(Default, Clone, Debug)]
pub struct AddOptions {
    pub folder: Option<String>,
    pub connections: Option<u32>,
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub cookies_netscape: Option<String>,
    pub user_agent: Option<String>,
    pub suggested_name: Option<String>,
    pub suggested_mime: Option<String>,
    pub reject_html: bool,
    pub use_ytdlp: bool,
}

#[derive(Default, Clone, Debug)]
pub struct RequestHeaders {
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub cookies_netscape: Option<String>,
    pub user_agent: Option<String>,
}

fn apply_headers(
    mut req: reqwest::RequestBuilder,
    headers: &RequestHeaders,
) -> reqwest::RequestBuilder {
    if let Some(referer) = headers.referer.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(header::REFERER, referer);
    }
    if let Some(cookies) = headers.cookies.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(header::COOKIE, cookies);
    }
    if let Some(ua) = headers.user_agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(header::USER_AGENT, ua);
    }
    req
}

pub struct Engine {
    pub app: AppHandle,
    pub client: Client,
    pub tasks: RwLock<HashMap<String, Arc<StdMutex<Download>>>>,
    runtimes: StdMutex<HashMap<String, CancellationToken>>,
    torrent_session: tokio::sync::OnceCell<Arc<librqbit::Session>>,
    torrent_ids: StdMutex<HashMap<String, usize>>,
    sniffing: StdMutex<Vec<SniffingItem>>,
    downloads_file: PathBuf,
    settings_file: PathBuf,
    settings: StdMutex<Settings>,
    dirty: AtomicBool,
}

struct SniffGuard {
    engine: Arc<Engine>,
    id: String,
}

impl Drop for SniffGuard {
    fn drop(&mut self) {
        let list = {
            let mut items = self.engine.sniffing.lock().unwrap();
            items.retain(|item| item.id != self.id);
            items.clone()
        };
        let _ = self.engine.app.emit("wisp:sniffing", list);
    }
}

impl Engine {
    pub fn boot(app: AppHandle) -> Result<Arc<Self>, String> {
        let data_dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("could not find the app data folder: {e}"))?;
        std::fs::create_dir_all(&data_dir).map_err(err)?;

        let downloads_file = data_dir.join("downloads.json");
        let settings_file = data_dir.join("settings.json");

        let fallback_downloads = app
            .path()
            .download_dir()
            .unwrap_or_else(|_| data_dir.join("downloads"));
        let _ = std::fs::create_dir_all(&fallback_downloads);

        let mut settings: Settings = std::fs::read_to_string(&settings_file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Settings {
                default_folder: fallback_downloads.to_string_lossy().to_string(),
                connections: 8,
                autostart_initialized: false,
            });
        if settings.default_folder.trim().is_empty() {
            settings.default_folder = fallback_downloads.to_string_lossy().to_string();
        }
        settings.connections = settings.connections.clamp(1, 16);
        let _ = std::fs::create_dir_all(&settings.default_folder);

        let mut map: HashMap<String, Arc<StdMutex<Download>>> = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&downloads_file) {
            if let Ok(list) = serde_json::from_str::<Vec<Download>>(&text) {
                for mut item in list {
                    // Nothing survives a restart mid-flight. Anything that was moving
                    // is parked as paused so the user can pick it back up.
                    if item.status.is_running() {
                        item.status = Status::Paused;
                    }
                    item.release_owners();
                    item.speed_bps = 0.0;
                    item.last_sample = item.downloaded;
                    map.insert(item.id.clone(), Arc::new(StdMutex::new(item)));
                }
            }
        }

        let client = Client::builder()
            .user_agent(concat!("Wisp/", env!("CARGO_PKG_VERSION"), " (Kurizu download manager)"))
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(60 * 30))
            .pool_max_idle_per_host(16)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(|e| format!("could not build the HTTP client: {e}"))?;

        let engine = Arc::new(Self {
            app,
            client,
            tasks: RwLock::new(map),
            runtimes: StdMutex::new(HashMap::new()),
            torrent_session: tokio::sync::OnceCell::new(),
            torrent_ids: StdMutex::new(HashMap::new()),
            sniffing: StdMutex::new(Vec::new()),
            downloads_file,
            settings_file,
            settings: StdMutex::new(settings),
            dirty: AtomicBool::new(true),
        });

        engine.persist_settings_sync();
        engine.spawn_ticker();
        Ok(engine)
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub async fn list(&self) -> Vec<Download> {
        let mut list: Vec<Download> = self
            .tasks
            .read()
            .await
            .values()
            .map(|task| task.lock().unwrap().clone())
            .collect();
        list.sort_by_key(|d| d.created_at);
        list.reverse();
        list
    }

    async fn sample_list(&self) -> (Vec<Download>, bool) {
        let tasks: Vec<Arc<StdMutex<Download>>> =
            self.tasks.read().await.values().cloned().collect();
        let mut any_live = false;
        let mut list = Vec::with_capacity(tasks.len());
        for task in tasks {
            let mut d = task.lock().unwrap();
            if d.status.is_live() {
                let delta = d.downloaded.saturating_sub(d.last_sample) as f64;
                if d.external || d.torrent {
                    if delta > 0.0 {
                        d.speed_bps = delta / 0.5;
                    } else {
                        d.speed_bps *= 0.7;
                        if d.speed_bps < 1.0 {
                            d.speed_bps = 0.0;
                        }
                    }
                } else {
                    d.speed_bps = delta / 0.5;
                }
                d.last_sample = d.downloaded;
                any_live = true;
            } else {
                d.speed_bps = 0.0;
                d.last_sample = d.downloaded;
            }
            list.push(d.clone());
        }
        list.sort_by_key(|d| d.created_at);
        list.reverse();
        (list, any_live)
    }

    fn emit_list(&self, list: &[Download]) {
        let _ = self.app.emit("wisp:downloads", list);
    }

    async fn emit_snapshot(&self) {
        let list = self.list().await;
        self.emit_list(&list);
    }

    fn spawn_ticker(self: &Arc<Self>) {
        let engine = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut tick: u64 = 0;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                tick = tick.wrapping_add(1);
                let (list, any_live) = engine.sample_list().await;
                let dirty = engine.dirty.swap(false, Ordering::SeqCst);
                if any_live || dirty {
                    engine.emit_list(&list);
                }
                if dirty || (any_live && tick % 4 == 0) {
                    engine.persist().await;
                }
            }
        });
    }

    pub async fn persist(&self) {
        let list = self.list().await;
        let Ok(json) = serde_json::to_string(&list) else {
            return;
        };
        let tmp = self.downloads_file.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &self.downloads_file);
        }
    }

    fn persist_settings_sync(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.settings()) {
            let _ = std::fs::write(&self.settings_file, json);
        }
    }

    async fn task(&self, id: &str) -> Result<Arc<StdMutex<Download>>, String> {
        self.tasks
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| "that download is not in the hoard anymore".to_string())
    }

    pub async fn add(
        self: &Arc<Self>,
        url: &str,
        folder: Option<String>,
        connections: Option<u32>,
    ) -> Result<Download, String> {
        self.add_with_options(
            url,
            AddOptions {
                folder,
                connections,
                ..Default::default()
            },
        )
        .await
    }

    fn begin_sniffing(self: &Arc<Self>, url: &str, label: &str) -> SniffGuard {
        let id = uuid::Uuid::new_v4().to_string();
        let host = if url.to_ascii_lowercase().starts_with("magnet:") {
            "magnet / p2p".to_string()
        } else {
            url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()))
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| "link".to_string())
        };
        let list = {
            let mut items = self.sniffing.lock().unwrap();
            items.push(SniffingItem {
                id: id.clone(),
                url: url.to_string(),
                host,
                label: label.to_string(),
            });
            items.clone()
        };
        let _ = self.app.emit("wisp:sniffing", list);
        SniffGuard {
            engine: self.clone(),
            id,
        }
    }

    pub fn emit_error(&self, url: &str, error: &str) {
        let _ = self.app.emit(
            "wisp:error",
            serde_json::json!({ "url": url, "error": error }),
        );
    }

    pub async fn add_with_options(
        self: &Arc<Self>,
        url: &str,
        opts: AddOptions,
    ) -> Result<Download, String> {
        let trimmed_url = url.trim();
        if trimmed_url.is_empty() {
            return Err("paste a link first".into());
        }

        // Deduplicate: if an active download with the exact same URL is already
        // running/queued, return it instead of starting a second copy.
        {
            let tasks = self.tasks.read().await;
            for task in tasks.values() {
                let d = task.lock().unwrap();
                if matches!(
                    d.status,
                    Status::Queued | Status::Connecting | Status::Downloading
                ) && d.url == trimmed_url
                {
                    return Ok(d.clone());
                }
            }
        }

        let settings = self.settings();
        let folder = opts
            .folder
            .filter(|f| !f.trim().is_empty())
            .unwrap_or(settings.default_folder);
        let folder_path = PathBuf::from(&folder);
        std::fs::create_dir_all(&folder_path)
            .map_err(|e| format!("could not open that save folder: {e}"))?;

        let req_headers = RequestHeaders {
            referer: opts.referer.filter(|s| !s.trim().is_empty()),
            cookies: opts.cookies.filter(|s| !s.trim().is_empty()),
            cookies_netscape: opts.cookies_netscape.filter(|s| !s.trim().is_empty()),
            user_agent: opts.user_agent.filter(|s| !s.trim().is_empty()),
        };

        let is_magnet = trimmed_url.to_ascii_lowercase().starts_with("magnet:");
        let is_torrent_http = !is_magnet
            && is_torrent_url(
                trimmed_url,
                opts.suggested_name.as_deref(),
                opts.suggested_mime.as_deref(),
            );
        let is_torrent = is_magnet || is_torrent_http;
        let external = !is_torrent && (opts.use_ytdlp || is_media_site_url(trimmed_url));

        let sniff_label = if is_torrent {
            "fetching torrent metadata…"
        } else if external {
            "fetching video info…"
        } else {
            "sniffing server…"
        };
        let sniff_guard = self.begin_sniffing(trimmed_url, sniff_label);

        let (final_url, file_name_raw, total_bytes, resumable, content_type, requested_connections) =
            if is_torrent {
                let raw_name = if is_magnet {
                    magnet_display_name(trimmed_url)
                } else {
                    torrent_display_name(trimmed_url, opts.suggested_name.as_deref())
                };
                (
                    trimmed_url.to_string(),
                    raw_name,
                    0u64,
                    true,
                    "application/x-bittorrent".to_string(),
                    1u32,
                )
            } else if external {
                let ytdlp = find_yt_dlp().ok_or_else(|| {
                    "yt-dlp is not installed. Download yt-dlp.exe and place it on PATH or in %APPDATA%\\dev.kurizu.wisp\\, then try again.".to_string()
                })?;
                let _cookie_guard = write_temp_cookies(req_headers.cookies_netscape.as_deref());
                // Ask yt-dlp what it would name the file.
                let mut cmd = tokio::process::Command::new(&ytdlp);
                hide_console_window(&mut cmd);
                let fmt_args = ytdlp_format_args(find_ffmpeg().is_some());
                cmd.args(["--no-playlist", "--get-filename", "-o", "%(title)s.%(ext)s"]);
                cmd.args(&fmt_args);
                if let Some(ref guard) = _cookie_guard {
                    cmd.arg("--cookies").arg(&guard.0);
                }
                if let Some(ua) = req_headers.user_agent.as_deref() {
                    cmd.args(["--user-agent", ua]);
                }
                if let Some(referer) = req_headers.referer.as_deref() {
                    cmd.args(["--referer", referer]);
                }
                cmd.arg(trimmed_url);
                let output = cmd
                    .output()
                    .await
                    .map_err(|e| format!("could not start yt-dlp: {e}"))?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    return Err(if stderr.is_empty() {
                        "yt-dlp could not read that link".to_string()
                    } else {
                        stderr
                    });
                }
                let stdout_str = String::from_utf8_lossy(&output.stdout);
                let first_line = stdout_str
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .trim();
                let name = sanitize_name(first_line);
                let name = if name.is_empty() {
                    "video.mp4".to_string()
                } else {
                    name
                };
                (
                    trimmed_url.to_string(),
                    name,
                    0u64,
                    false,
                    "video/mp4".to_string(),
                    1u32,
                )
            } else {
                let probe = probe(
                    &self.client,
                    trimmed_url,
                    &req_headers,
                    opts.suggested_name.as_deref(),
                    opts.suggested_mime.as_deref(),
                )
                .await?;
                if opts.reject_html
                    && probe
                        .content_type
                        .to_ascii_lowercase()
                        .starts_with("text/html")
                {
                    return Err(
                        "server returned an HTML page (likely a login or captcha check) — letting browser handle it"
                            .into(),
                    );
                }
                let requested = opts
                    .connections
                    .unwrap_or(settings.connections)
                    .clamp(1, 16);
                let conns = if probe.resumable { requested } else { 1 };
                (
                    probe.url,
                    probe.file_name,
                    probe.total_bytes,
                    probe.resumable,
                    probe.content_type,
                    conns,
                )
            };

        let id = uuid::Uuid::new_v4().to_string();
        let connections = requested_connections;

        // Deduplicate redirects (e.g. itch.io firing two CDN URLs for the same file)
        // and pick a unique filename while holding the tasks write lock.
        let download = {
            let mut tasks = self.tasks.write().await;
            let now = now_ms();
            for existing in tasks.values() {
                let d = existing.lock().unwrap();
                if matches!(
                    d.status,
                    Status::Queued | Status::Connecting | Status::Downloading
                ) {
                    let same_url = d.url == final_url;
                    let same_recent_file = !is_torrent
                        && !external
                        && total_bytes > 0
                        && d.total_bytes == total_bytes
                        && now.saturating_sub(d.created_at) < 15_000
                        && d.file_name.eq_ignore_ascii_case(&file_name_raw);
                    if same_url || same_recent_file {
                        return Ok(d.clone());
                    }
                }
            }

            let taken: std::collections::HashSet<String> = tasks
                .values()
                .map(|t| t.lock().unwrap().save_path.to_lowercase())
                .collect();
            let file_name = unique_name(&folder_path, &file_name_raw, &taken);
            let save_path = folder_path.join(&file_name);

            let download = Download {
                id: id.clone(),
                url: final_url,
                file_name,
                save_path: save_path.to_string_lossy().to_string(),
                total_bytes,
                downloaded: 0,
                status: Status::Queued,
                connections,
                resumable,
                content_type,
                created_at: now,
                completed_at: None,
                error: None,
                blocks: Vec::new(),
                external,
                torrent: is_torrent,
                referer: req_headers.referer,
                cookies: req_headers.cookies,
                cookies_netscape: req_headers.cookies_netscape,
                user_agent: req_headers.user_agent,
                speed_bps: 0.0,
                last_sample: 0,
            };
            tasks.insert(id.clone(), Arc::new(StdMutex::new(download.clone())));
            download
        };
        self.dirty.store(true, Ordering::SeqCst);
        drop(sniff_guard);
        self.emit_snapshot().await;
        self.persist().await;
        if is_torrent {
            self.spawn_torrent_run(&id);
        } else if external {
            self.spawn_external_run(&id);
        } else {
            self.spawn_run(&id);
        }
        Ok(download)
    }

    fn spawn_run(self: &Arc<Self>, id: &str) {
        let engine = self.clone();
        let id = id.to_string();
        tauri::async_runtime::spawn(async move {
            if let Err(message) = engine.run(&id).await {
                engine.fail(&id, message).await;
            }
        });
    }

    fn spawn_external_run(self: &Arc<Self>, id: &str) {
        let engine = self.clone();
        let id = id.to_string();
        tauri::async_runtime::spawn(async move {
            if let Err(message) = engine.run_external(&id).await {
                engine.fail(&id, message).await;
            }
        });
    }

    fn spawn_torrent_run(self: &Arc<Self>, id: &str) {
        let engine = self.clone();
        let id = id.to_string();
        tauri::async_runtime::spawn(async move {
            if let Err(message) = engine.run_torrent(&id).await {
                engine.fail(&id, message).await;
            }
        });
    }

    async fn get_torrent_session(&self) -> Result<Arc<librqbit::Session>, String> {
        self.torrent_session
            .get_or_try_init(|| async {
                let folder = self.downloads_folder().await;
                std::fs::create_dir_all(&folder)
                    .map_err(|e| format!("could not open downloads folder for torrents: {e}"))?;
                librqbit::Session::new(folder)
                    .await
                    .map_err(|e| format!("could not start BitTorrent engine: {e}"))
            })
            .await
            .cloned()
    }

    async fn run(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let task = self.task(id).await?;
        let token = CancellationToken::new();
        {
            let mut runtimes = self.runtimes.lock().unwrap();
            if let Some(old) = runtimes.insert(id.to_string(), token.clone()) {
                old.cancel();
            }
        }

        // A pause can land between "spawn the run" and "the run wakes up".
        // If that happened, let the run go quietly instead of resurrecting it.
        let status = task.lock().unwrap().status;
        if !matches!(status, Status::Queued | Status::Connecting | Status::Downloading) {
            if status == Status::Pausing {
                task.lock().unwrap().status = Status::Paused;
            }
            self.runtimes.lock().unwrap().remove(id);
            self.dirty.store(true, Ordering::SeqCst);
            self.emit_snapshot().await;
            return Ok(());
        }

        let (total, resumable, mut connections, save_path, url, req_headers, needs_reset) = {
            let d = task.lock().unwrap();
            (
                d.total_bytes,
                d.resumable,
                d.connections.clamp(1, 16),
                PathBuf::from(&d.save_path),
                d.url.clone(),
                RequestHeaders {
                    referer: d.referer.clone(),
                    cookies: d.cookies.clone(),
                    cookies_netscape: d.cookies_netscape.clone(),
                    user_agent: d.user_agent.clone(),
                },
                d.blocks.is_empty() || !d.resumable,
            )
        };

        if total == 0 {
            return Err("the server never told me how big this file is".into());
        }
        if !resumable {
            // A server that ignores Range can only be fetched in one piece.
            connections = 1;
        }

        // First run, or retry of a server without byte ranges: start over.
        if needs_reset {
            let new_blocks = if resumable {
                make_blocks(total, connections)
            } else {
                vec![Block {
                    start: 0,
                    end: total,
                    cursor: 0,
                    owner: None,
                }]
            };
            let mut d = task.lock().unwrap();
            d.blocks = new_blocks;
            d.connections = connections;
            d.downloaded = 0;
            d.last_sample = 0;
            d.error = None;
            d.speed_bps = 0.0;
        }

        {
            let mut d = task.lock().unwrap();
            d.status = Status::Connecting;
            d.error = None;
            d.release_owners();
        }
        self.emit_snapshot().await;

        if let Some(parent) = save_path.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }

        // Make sure the file is the right size. If it is damaged or gone, redo it.
        let file_ok = {
            let d = task.lock().unwrap();
            match std::fs::metadata(&save_path) {
                Ok(m) => m.len() == total && d.downloaded > 0,
                Err(_) => false,
            }
        };
        if !file_ok {
            let file = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&save_path)
                .await
                .map_err(|e| format!("could not create the file: {e}"))?;
            file.set_len(total)
                .await
                .map_err(|e| format!("could not reserve space for the file: {e}"))?;
            drop(file);
            let mut d = task.lock().unwrap();
            for block in &mut d.blocks {
                block.cursor = block.start;
                block.owner = None;
            }
            d.downloaded = 0;
            d.last_sample = 0;
        }

        let (worker_count, already_done) = {
            let mut d = task.lock().unwrap();
            d.refresh_downloaded();
            d.status = Status::Downloading;
            d.last_sample = d.downloaded;
            (
                (connections.min(d.blocks.len() as u32)).max(1) as usize,
                d.all_done() && d.downloaded >= total,
            )
        };

        if already_done {
            self.finish(id, &task, None).await;
            return Ok(());
        }
        self.emit_snapshot().await;

        let mut set = tokio::task::JoinSet::new();
        for worker_id in 0..worker_count {
            let engine = self.clone();
            let task = task.clone();
            let token = token.clone();
            let path = save_path.clone();
            let url = url.clone();
            let req_headers = req_headers.clone();
            set.spawn(async move {
                worker(
                    engine,
                    task,
                    token,
                    worker_id as u32,
                    path,
                    url,
                    req_headers,
                    total,
                    resumable,
                )
                .await
            });
        }

        let mut first_error: Option<String> = None;
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(message)) => {
                    if first_error.is_none() {
                        first_error = Some(message);
                    }
                    token.cancel();
                }
                Err(join_error) => {
                    if first_error.is_none() {
                        first_error = Some(format!("a download hand tripped: {join_error}"));
                    }
                    token.cancel();
                }
            }
        }

        self.finish(id, &task, first_error).await;
        Ok(())
    }

    async fn run_external(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let task = self.task(id).await?;
        let token = CancellationToken::new();
        {
            let mut runtimes = self.runtimes.lock().unwrap();
            if let Some(old) = runtimes.insert(id.to_string(), token.clone()) {
                old.cancel();
            }
        }

        let status = task.lock().unwrap().status;
        if !matches!(status, Status::Queued | Status::Connecting | Status::Downloading) {
            if status == Status::Pausing {
                task.lock().unwrap().status = Status::Paused;
            }
            self.runtimes.lock().unwrap().remove(id);
            self.dirty.store(true, Ordering::SeqCst);
            self.emit_snapshot().await;
            return Ok(());
        }

        let (url, save_path, referer, user_agent, cookies_netscape) = {
            let d = task.lock().unwrap();
            (
                d.url.clone(),
                PathBuf::from(&d.save_path),
                d.referer.clone(),
                d.user_agent.clone(),
                d.cookies_netscape.clone(),
            )
        };

        let ytdlp = find_yt_dlp()
            .ok_or_else(|| "yt-dlp is not installed. Download yt-dlp.exe and place it on PATH or in %APPDATA%\\dev.kurizu.wisp\\, then try again.".to_string())?;

        {
            let mut d = task.lock().unwrap();
            d.status = Status::Connecting;
            d.error = None;
        }
        self.emit_snapshot().await;

        let _cookie_guard = write_temp_cookies(cookies_netscape.as_deref());
        let ffmpeg_path = find_ffmpeg();

        let mut cmd = tokio::process::Command::new(&ytdlp);
        hide_console_window(&mut cmd);
        let fmt_args = ytdlp_format_args(ffmpeg_path.is_some());
        cmd.args([
            "--newline",
            "--progress",
            "--no-playlist",
            "--no-part",
            "--progress-template",
            "download:WISP_PROG|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s",
        ]);
        cmd.args(&fmt_args);
        cmd.args(["-o", save_path.to_str().unwrap_or("out.mp4")]);
        if let Some(ref ff) = ffmpeg_path {
            if let Some(parent) = ff.parent().filter(|p| !p.as_os_str().is_empty()) {
                cmd.arg("--ffmpeg-location").arg(parent);
            }
        }
        if let Some(ref guard) = _cookie_guard {
            cmd.arg("--cookies").arg(&guard.0);
        }
        if let Some(ref ua) = user_agent {
            cmd.args(["--user-agent", ua]);
        }
        if let Some(ref r) = referer {
            cmd.args(["--referer", r]);
        }
        cmd.arg(&url);
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start yt-dlp: {e}"))?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take();
        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            if let Some(mut se) = stderr {
                use tokio::io::AsyncReadExt;
                let _ = se.read_to_string(&mut buf).await;
            }
            buf
        });

        {
            let mut d = task.lock().unwrap();
            d.status = Status::Downloading;
        }
        self.emit_snapshot().await;

        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut reader = BufReader::new(stdout).lines();

        loop {
            if token.is_cancelled() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                {
                    let mut d = task.lock().unwrap();
                    d.release_owners();
                    d.speed_bps = 0.0;
                    if d.status == Status::Pausing {
                        d.status = Status::Paused;
                    }
                }
                self.dirty.store(true, Ordering::SeqCst);
                self.persist().await;
                self.emit_snapshot().await;
                self.runtimes.lock().unwrap().remove(id);
                return Ok(());
            }

            match tokio::time::timeout(Duration::from_millis(200), reader.next_line()).await {
                Ok(Ok(Some(line))) => {
                    if let Some(rest) = line.strip_prefix("WISP_PROG|") {
                        let parts: Vec<&str> = rest.split('|').collect();
                        if parts.len() >= 4 {
                            let parse_u64 = |s: &str| -> Option<u64> {
                                let t = s.trim();
                                if t.is_empty() || t == "NA" || t == "None" {
                                    return None;
                                }
                                t.parse::<u64>()
                                    .ok()
                                    .or_else(|| t.parse::<f64>().ok().map(|v| v.max(0.0) as u64))
                            };
                            let dl = parse_u64(parts[0]);
                            let tot = parse_u64(parts[1]).or_else(|| parse_u64(parts[2]));
                            let spd = parts[3].trim().parse::<f64>().ok();

                            let mut d = task.lock().unwrap();
                            if let Some(t) = tot {
                                if t > 0 {
                                    d.total_bytes = t;
                                }
                            }
                            if let Some(bytes) = dl {
                                d.downloaded = bytes;
                                if d.total_bytes < bytes {
                                    d.total_bytes = bytes;
                                }
                            }
                            if let Some(s) = spd {
                                if s > 0.0 {
                                    d.speed_bps = s;
                                }
                            }
                            d.status = Status::Downloading;
                        }
                    } else if line.contains("[download]") {
                        // Fallback parser: [download]  45.2% of ~10.00MiB at 1.23MiB/s ETA 00:05
                        let mut percent: Option<f64> = None;
                        let mut total: Option<u64> = None;
                        if let Some(idx) = line.find('%') {
                            let before = &line[..idx];
                            let num_str: String = before
                                .chars()
                                .rev()
                                .take_while(|c| c.is_ascii_digit() || *c == '.')
                                .collect::<String>()
                                .chars()
                                .rev()
                                .collect();
                            percent = num_str.parse().ok();
                        }
                        if let Some(of_idx) = line.find(" of ") {
                            let rest = &line[of_idx + 4..];
                            let size_token = rest
                                .split_whitespace()
                                .next()
                                .unwrap_or("")
                                .trim_start_matches('~');
                            total = parse_size(size_token);
                        }
                        let mut d = task.lock().unwrap();
                        if let Some(t) = total {
                            if t > 0 {
                                d.total_bytes = t;
                            }
                        }
                        if let Some(p) = percent {
                            if d.total_bytes > 0 {
                                d.downloaded =
                                    ((p / 100.0) * d.total_bytes as f64) as u64;
                            }
                        }
                        if line.contains("100%") && d.total_bytes > 0 {
                            d.downloaded = d.total_bytes;
                        }
                        d.status = Status::Downloading;
                    }
                    self.dirty.store(true, Ordering::SeqCst);
                }
                Ok(Ok(None)) => break,
                Ok(Err(_)) => break,
                Err(_) => continue,
            }
        }

        let exit_status = child.wait().await.map_err(|e| format!("yt-dlp exited badly: {e}"))?;

        if token.is_cancelled() {
            {
                let mut d = task.lock().unwrap();
                d.release_owners();
                d.speed_bps = 0.0;
                if d.status == Status::Pausing {
                    d.status = Status::Paused;
                }
            }
            self.dirty.store(true, Ordering::SeqCst);
            self.persist().await;
            self.emit_snapshot().await;
            self.runtimes.lock().unwrap().remove(id);
            return Ok(());
        }

        if !exit_status.success() {
            let stderr_buf = stderr_task.await.unwrap_or_default();
            let message = stderr_buf.trim().to_string();
            return Err(if message.is_empty() {
                "yt-dlp failed".to_string()
            } else {
                message
            });
        }

        // success: make sure file size is recorded
        if let Ok(meta) = std::fs::metadata(&save_path) {
            let mut d = task.lock().unwrap();
            d.total_bytes = meta.len();
            d.downloaded = meta.len();
        }

        self.finish(id, &task, None).await;
        Ok(())
    }

    async fn run_torrent(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let task = self.task(id).await?;
        let token = CancellationToken::new();
        {
            let mut runtimes = self.runtimes.lock().unwrap();
            if let Some(old) = runtimes.insert(id.to_string(), token.clone()) {
                old.cancel();
            }
        }

        let status = task.lock().unwrap().status;
        if !matches!(status, Status::Queued | Status::Connecting | Status::Downloading) {
            if status == Status::Pausing {
                task.lock().unwrap().status = Status::Paused;
            }
            self.runtimes.lock().unwrap().remove(id);
            self.dirty.store(true, Ordering::SeqCst);
            self.emit_snapshot().await;
            return Ok(());
        }

        let (url, save_path, req_headers) = {
            let mut d = task.lock().unwrap();
            d.status = Status::Connecting;
            d.error = None;
            (
                d.url.clone(),
                PathBuf::from(&d.save_path),
                RequestHeaders {
                    referer: d.referer.clone(),
                    cookies: d.cookies.clone(),
                    cookies_netscape: d.cookies_netscape.clone(),
                    user_agent: d.user_agent.clone(),
                },
            )
        };
        self.emit_snapshot().await;

        let output_dir = save_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(self.settings().default_folder));
        let _ = std::fs::create_dir_all(&output_dir);

        let session = self.get_torrent_session().await?;

        let add_torrent = if url.to_ascii_lowercase().starts_with("magnet:") {
            librqbit::AddTorrent::from_url(&url)
        } else {
            let req = apply_headers(self.client.get(&url), &req_headers);
            let resp = req
                .send()
                .await
                .map_err(|e| format!("could not fetch .torrent file: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("server answered {} for .torrent", resp.status().as_u16()));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| format!("failed reading .torrent file: {e}"))?;
            librqbit::AddTorrent::from_bytes(bytes)
        };

        let opts = librqbit::AddTorrentOptions {
            output_folder: Some(output_dir.to_string_lossy().to_string()),
            overwrite: true,
            ..Default::default()
        };

        let handle = session
            .add_torrent(add_torrent, Some(opts))
            .await
            .map_err(|e| format!("could not start torrent: {e}"))?
            .into_handle()
            .ok_or_else(|| "torrent was added in list-only mode".to_string())?;

        let torrent_id = handle.id();
        self.torrent_ids.lock().unwrap().insert(id.to_string(), torrent_id);
        // Ensure resuming an AlreadyManaged paused torrent unpauses it immediately.
        let _ = session.unpause(&handle).await;

        loop {
            if token.is_cancelled() {
                let cancelled = task.lock().unwrap().status == Status::Cancelled;
                if cancelled {
                    let _ = session
                        .delete(librqbit::api::TorrentIdOrHash::Id(torrent_id), true)
                        .await;
                } else {
                    let _ = session.pause(&handle).await;
                }
                {
                    let mut d = task.lock().unwrap();
                    d.release_owners();
                    d.speed_bps = 0.0;
                    if d.status == Status::Pausing {
                        d.status = Status::Paused;
                    }
                }
                self.dirty.store(true, Ordering::SeqCst);
                self.persist().await;
                self.emit_snapshot().await;
                self.runtimes.lock().unwrap().remove(id);
                return Ok(());
            }

            let stats = handle.stats();
            let real_name = handle.name();
            {
                let mut d = task.lock().unwrap();
                if let Some(ref name) = real_name {
                    let clean = sanitize_name(name);
                    if !clean.is_empty() && d.file_name != clean {
                        d.file_name = clean.clone();
                        d.save_path = output_dir.join(&clean).to_string_lossy().to_string();
                    }
                }
                d.total_bytes = stats.total_bytes;
                d.downloaded = stats.progress_bytes;
                if let Some(ref live) = stats.live {
                    d.connections = (live.snapshot.peer_stats.live as u32).max(1);
                }
                if stats.total_bytes > 0 {
                    d.status = Status::Downloading;
                } else {
                    d.status = Status::Connecting;
                }
            }
            self.dirty.store(true, Ordering::SeqCst);

            if let Some(err_msg) = stats.error {
                return Err(err_msg);
            }

            if stats.finished {
                let _ = session.pause(&handle).await;
                {
                    let mut d = task.lock().unwrap();
                    d.total_bytes = stats.total_bytes.max(stats.progress_bytes);
                    d.downloaded = d.total_bytes;
                }
                self.finish(id, &task, None).await;
                return Ok(());
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn finish(
        &self,
        id: &str,
        task: &Arc<StdMutex<Download>>,
        first_error: Option<String>,
    ) {
        self.runtimes.lock().unwrap().remove(id);
        let mut done_payload: Option<Download> = None;
        let cancelled_path: Option<PathBuf>;
        {
            let mut d = task.lock().unwrap();
            d.release_owners();
            d.speed_bps = 0.0;
            d.last_sample = d.downloaded;
            cancelled_path = if d.status == Status::Cancelled {
                Some(PathBuf::from(&d.save_path))
            } else {
                None
            };

            if d.status == Status::Cancelled {
                d.downloaded = 0;
                d.blocks.clear();
            } else if d.status == Status::Pausing {
                d.status = Status::Paused;
            } else if let Some(message) = first_error {
                d.status = Status::Error;
                d.error = Some(message);
            } else if d.external || d.torrent {
                d.status = Status::Completed;
                d.completed_at = Some(now_ms());
                if d.total_bytes == 0 {
                    d.total_bytes = d.downloaded;
                } else {
                    d.downloaded = d.total_bytes;
                }
                d.error = None;
                done_payload = Some(d.clone());
            } else if d.all_done() && d.downloaded >= d.total_bytes {
                d.status = Status::Completed;
                d.completed_at = Some(now_ms());
                d.downloaded = d.total_bytes;
                d.error = None;
                done_payload = Some(d.clone());
            } else {
                d.status = Status::Error;
                d.error = Some("the download stopped early — give it another go".into());
            }
        }

        if let Some(path) = cancelled_path {
            let _ = tokio::fs::remove_file(path).await;
        }
        self.dirty.store(true, Ordering::SeqCst);
        self.persist().await;
        self.emit_snapshot().await;
        if let Some(payload) = done_payload {
            let _ = self.app.emit("wisp:done", payload);
        }
    }

    async fn fail(&self, id: &str, message: String) {
        self.runtimes.lock().unwrap().remove(id);
        if let Ok(task) = self.task(id).await {
            let mut d = task.lock().unwrap();
            if d.status != Status::Cancelled {
                d.status = Status::Error;
                d.error = Some(message);
                d.speed_bps = 0.0;
                d.release_owners();
            }
        }
        self.dirty.store(true, Ordering::SeqCst);
        self.persist().await;
        self.emit_snapshot().await;
    }

    pub async fn pause(&self, id: &str) -> Result<(), String> {
        let task = self.task(id).await?;
        let mut cancel = false;
        {
            let mut d = task.lock().unwrap();
            match d.status {
                Status::Connecting | Status::Downloading => {
                    d.status = Status::Pausing;
                    d.speed_bps = 0.0;
                    cancel = true;
                }
                Status::Queued => {
                    d.status = Status::Paused;
                }
                _ => {}
            }
        }
        if cancel {
            if let Some(token) = self.runtimes.lock().unwrap().get(id) {
                token.cancel();
            }
        }
        self.dirty.store(true, Ordering::SeqCst);
        self.persist().await;
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn resume(self: &Arc<Self>, id: &str) -> Result<(), String> {
        if self.runtimes.lock().unwrap().contains_key(id) {
            return Err("the old hands are still letting go — one second".into());
        }
        let task = self.task(id).await?;
        let (external, torrent) = {
            let mut d = task.lock().unwrap();
            match d.status {
                Status::Completed => return Ok(()),
                Status::Connecting | Status::Downloading | Status::Pausing => {
                    return Err("this download is already running".into())
                }
                _ => {}
            }
            if !d.resumable && !d.external && !d.torrent {
                d.blocks.clear();
                d.downloaded = 0;
            }
            d.status = Status::Connecting;
            d.error = None;
            d.last_sample = d.downloaded;
            (d.external, d.torrent)
        };
        self.dirty.store(true, Ordering::SeqCst);
        self.persist().await;
        self.emit_snapshot().await;
        if torrent {
            self.spawn_torrent_run(id);
        } else if external {
            self.spawn_external_run(id);
        } else {
            self.spawn_run(id);
        }
        Ok(())
    }

    pub async fn retry(self: &Arc<Self>, id: &str) -> Result<(), String> {
        if self.runtimes.lock().unwrap().contains_key(id) {
            return Err("this download is still running".into());
        }
        let task = self.task(id).await?;
        let (external, torrent) = {
            let mut d = task.lock().unwrap();
            d.blocks.clear();
            d.downloaded = 0;
            d.last_sample = 0;
            d.status = Status::Connecting;
            d.error = None;
            d.completed_at = None;
            d.release_owners();
            (d.external, d.torrent)
        };
        self.dirty.store(true, Ordering::SeqCst);
        self.persist().await;
        self.emit_snapshot().await;
        if torrent {
            self.spawn_torrent_run(id);
        } else if external {
            self.spawn_external_run(id);
        } else {
            self.spawn_run(id);
        }
        Ok(())
    }

    pub async fn remove(&self, id: &str) -> Result<(), String> {
        let task = self.task(id).await?;
        let (status, path) = {
            let d = task.lock().unwrap();
            (d.status, d.save_path.clone())
        };
        let running = status.is_running();
        if running {
            if let Some(token) = self.runtimes.lock().unwrap().get(id) {
                token.cancel();
            }
            {
                let mut d = task.lock().unwrap();
                d.status = Status::Cancelled;
            }
        }
        self.tasks.write().await.remove(id);
        self.runtimes.lock().unwrap().remove(id);
        let maybe_tid = self.torrent_ids.lock().unwrap().remove(id);
        self.dirty.store(true, Ordering::SeqCst);

        if let Some(tid) = maybe_tid {
            if let Some(session) = self.torrent_session.get() {
                let _ = session
                    .delete(
                        librqbit::api::TorrentIdOrHash::Id(tid),
                        status != Status::Completed,
                    )
                    .await;
            }
        }

        if running {
            // Workers still hold the handle for a moment. Let them let go, then sweep.
            let path = PathBuf::from(path);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1800)).await;
                let _ = tokio::fs::remove_file(path).await;
            });
        } else if status != Status::Completed {
            let _ = tokio::fs::remove_file(&path).await;
        }

        self.persist().await;
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn clear_completed(&self) -> Result<(), String> {
        let ids: Vec<String> = self
            .tasks
            .read()
            .await
            .iter()
            .filter_map(|(id, task)| {
                let status = task.lock().unwrap().status;
                (status == Status::Completed).then(|| id.clone())
            })
            .collect();
        {
            let mut tasks = self.tasks.write().await;
            for id in &ids {
                tasks.remove(id);
            }
        }
        self.dirty.store(true, Ordering::SeqCst);
        self.persist().await;
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn save_settings(&self, next: Settings) -> Result<Settings, String> {
        let folder = next.default_folder.trim();
        if folder.is_empty() {
            return Err("pick a save folder first".into());
        }
        std::fs::create_dir_all(folder).map_err(|e| format!("that folder is not usable: {e}"))?;
        let initialized = self.settings.lock().unwrap().autostart_initialized;
        let clean = Settings {
            default_folder: folder.to_string(),
            connections: next.connections.clamp(1, 16),
            autostart_initialized: initialized || next.autostart_initialized,
        };
        *self.settings.lock().unwrap() = clean.clone();
        self.persist_settings_sync();
        Ok(clean)
    }

    pub fn mark_autostart_initialized(&self) {
        self.settings.lock().unwrap().autostart_initialized = true;
        self.persist_settings_sync();
    }

    pub async fn file_path(&self, id: &str) -> Result<PathBuf, String> {
        let task = self.task(id).await?;
        let path = task.lock().unwrap().save_path.clone();
        Ok(PathBuf::from(path))
    }

    pub async fn downloads_folder(&self) -> PathBuf {
        PathBuf::from(self.settings().default_folder)
    }

    /// Unminimize, show, and focus the main Wisp window so caught downloads
    /// immediately surface to the user. Toggle always-on-top briefly so Windows
    /// allows a background process to raise its window reliably.
    pub fn bring_to_front(&self) {
        if let Some(window) = self.app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_always_on_top(true);
            let _ = window.set_focus();
            let _ = window.set_always_on_top(false);
        }
    }
}

/// Ask the server what it has without committing to the whole file.
pub async fn probe(
    client: &Client,
    raw_url: &str,
    req_headers: &RequestHeaders,
    suggested_name: Option<&str>,
    suggested_mime: Option<&str>,
) -> Result<Probe, String> {
    let mut input = raw_url.trim().to_string();
    if input.is_empty() {
        return Err("paste a link first".into());
    }
    if !input.contains("://") {
        input = format!("https://{input}");
    }
    let parsed = url::Url::parse(&input).map_err(|_| "that does not look like a link".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("only http and https links for now".into());
    }

    let req = client
        .get(parsed.clone())
        .header(header::RANGE, "bytes=0-15")
        .header(header::ACCEPT_ENCODING, "identity");
    let response = apply_headers(req, req_headers)
        .send()
        .await
        .map_err(|e| format!("could not reach that server: {e}"))?;

    let status = response.status();
    let final_url = response.url().clone();
    let headers = response.headers().clone();

    if !status.is_success() {
        return Err(format!(
            "the server answered {} {}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        )
        .trim()
        .to_string());
    }

    let mut resumable = status == StatusCode::PARTIAL_CONTENT;
    let mut total = 0u64;

    if status == StatusCode::PARTIAL_CONTENT {
        if let Some(value) = headers.get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()) {
            if let Some((_, size)) = value.rsplit_once('/') {
                total = size.trim().parse().unwrap_or(0);
            }
        }
        if total == 0 {
            return Err("the server sent a partial response without a file size".into());
        }
    }
    if total == 0 {
        total = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if status == StatusCode::OK {
            // Server sent the whole file instead of a range: no parallel, no resume.
            resumable = false;
        }
    }
    if total == 0 {
        return Err("the server did not report a file size".into());
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();

    // Only read the tiny 206 partial slice (<= 16 bytes) for magic-byte sniffing;
    // on 200 OK we drop immediately so we never pull an entire large file here.
    let magic_ext = if status == StatusCode::PARTIAL_CONTENT {
        response
            .bytes()
            .await
            .ok()
            .and_then(|b| extension_from_magic(&b))
    } else {
        drop(response);
        None
    };

    let file_name = filename_from(
        &headers,
        &final_url,
        &parsed,
        suggested_name,
        &content_type,
        suggested_mime,
        magic_ext,
    );

    Ok(Probe {
        url: final_url.to_string(),
        file_name,
        total_bytes: total,
        resumable,
        content_type,
    })
}

fn filename_from(
    headers: &HeaderMap,
    final_url: &url::Url,
    original_url: &url::Url,
    suggested_name: Option<&str>,
    content_type: &str,
    suggested_mime: Option<&str>,
    magic_ext: Option<&'static str>,
) -> String {
    let mut base_name = String::new();

    // 1. Server Content-Disposition header (case-insensitive filename*= / filename=).
    if let Some(value) = headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
    {
        let parts: Vec<&str> = value.split(';').map(|p| p.trim()).collect();
        for part in &parts {
            if let Some((key, val)) = part.split_once('=') {
                if key.trim().eq_ignore_ascii_case("filename*") {
                    let cleaned = val.trim().trim_matches('"');
                    let cleaned = cleaned
                        .split_once("''")
                        .map(|(_, value)| value)
                        .unwrap_or(cleaned);
                    let decoded = percent_encoding::percent_decode_str(cleaned)
                        .decode_utf8_lossy()
                        .to_string();
                    let name = sanitize_name(&decoded);
                    if !name.is_empty() {
                        base_name = name;
                        break;
                    }
                }
            }
        }
        if base_name.is_empty() {
            for part in &parts {
                if let Some((key, val)) = part.split_once('=') {
                    if key.trim().eq_ignore_ascii_case("filename") {
                        let decoded =
                            percent_encoding::percent_decode_str(val.trim().trim_matches('"'))
                                .decode_utf8_lossy()
                                .to_string();
                        let name = sanitize_name(&decoded);
                        if !name.is_empty() {
                            base_name = name;
                            break;
                        }
                    }
                }
            }
        }
    }

    // 2. Browser-suggested filename (e.g. from <a download="..."> or Chrome's sniffer).
    if base_name.is_empty() {
        if let Some(suggested) = suggested_name.map(sanitize_name).filter(|s| !s.is_empty()) {
            base_name = suggested;
        }
    }

    // 3. Last non-empty path segment from the final URL (falling back to original URL).
    if base_name.is_empty() {
        for candidate_url in [final_url, original_url] {
            let segment = candidate_url
                .path_segments()
                .and_then(|pieces| pieces.rev().find(|s| !s.is_empty()))
                .unwrap_or("");
            let decoded = percent_encoding::percent_decode_str(segment)
                .decode_utf8_lossy()
                .to_string();
            let name = sanitize_name(&decoded);
            if !name.is_empty() {
                base_name = name;
                break;
            }
        }
    }

    let inferred_ext = extension_from_content_type(content_type)
        .or_else(|| suggested_mime.and_then(extension_from_content_type))
        .or_else(|| extension_from_url_query(final_url))
        .or_else(|| extension_from_url_query(original_url))
        .or(magic_ext);

    if base_name.is_empty() {
        return match inferred_ext {
            Some(ext) => format!("download.{ext}"),
            None => "download.bin".to_string(),
        };
    }

    ensure_extension(base_name, inferred_ext)
}

fn ensure_extension(name: String, inferred_ext: Option<&str>) -> String {
    let Some(ext) = inferred_ext else {
        return name;
    };

    if let Some((stem, existing)) = split_valid_extension(&name) {
        let lower = existing.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "php" | "asp" | "aspx" | "jsp" | "cgi" | "do" | "action" | "bin"
        ) && !stem.is_empty()
        {
            return sanitize_name(&format!("{stem}.{ext}"));
        }
        return name;
    }

    sanitize_name(&format!("{name}.{ext}"))
}

fn split_valid_extension(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() || ext.len() > 8 {
        return None;
    }
    let valid_chars = ext.chars().all(|c| c.is_ascii_alphanumeric());
    let has_letter = ext.chars().any(|c| c.is_ascii_alphabetic());
    if valid_chars && has_letter {
        Some((stem, ext))
    } else {
        None
    }
}

fn extension_from_content_type(content_type: &str) -> Option<&'static str> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        // Images
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" | "image/pjpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/avif" => Some("avif"),
        "image/svg+xml" => Some("svg"),
        "image/bmp" | "image/x-ms-bmp" => Some("bmp"),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some("ico"),
        "image/tiff" => Some("tiff"),
        "image/heic" => Some("heic"),
        "image/heif" => Some("heif"),
        "image/jxl" => Some("jxl"),
        // Video
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/x-matroska" => Some("mkv"),
        "video/quicktime" => Some("mov"),
        "video/x-msvideo" => Some("avi"),
        "video/mpeg" => Some("mpeg"),
        "video/ogg" => Some("ogv"),
        // Audio
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
        "audio/ogg" => Some("ogg"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        "audio/mp4" | "audio/x-m4a" => Some("m4a"),
        "audio/aac" => Some("aac"),
        "audio/webm" => Some("weba"),
        // Archives
        "application/zip" | "application/x-zip-compressed" => Some("zip"),
        "application/x-7z-compressed" => Some("7z"),
        "application/vnd.rar" | "application/x-rar-compressed" => Some("rar"),
        "application/gzip" | "application/x-gzip" => Some("gz"),
        "application/x-tar" => Some("tar"),
        "application/x-xz" => Some("xz"),
        "application/zstd" => Some("zst"),
        "application/x-bzip2" => Some("bz2"),
        // Torrents & Packages
        "application/x-bittorrent" => Some("torrent"),
        "application/vnd.microsoft.portable-executable"
        | "application/x-msdownload"
        | "application/x-dosexec" => Some("exe"),
        "application/x-msi" => Some("msi"),
        "application/vnd.android.package-archive" => Some("apk"),
        "application/x-iso9660-image" => Some("iso"),
        "application/x-apple-diskimage" => Some("dmg"),
        // Documents & Text
        "application/pdf" => Some("pdf"),
        "application/json" => Some("json"),
        "text/plain" => Some("txt"),
        "text/csv" => Some("csv"),
        "application/xml" | "text/xml" => Some("xml"),
        "application/epub+zip" => Some("epub"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "application/msword" => Some("doc"),
        "application/vnd.ms-excel" => Some("xls"),
        "application/vnd.ms-powerpoint" => Some("ppt"),
        _ => None,
    }
}

fn extension_from_url_query(url: &url::Url) -> Option<&'static str> {
    for (k, v) in url.query_pairs() {
        let key = k.to_ascii_lowercase();
        if matches!(key.as_str(), "format" | "fm" | "ext" | "f" | "type") {
            let val = v.trim().trim_start_matches('.').to_ascii_lowercase();
            let mapped = match val.as_str() {
                "png" => Some("png"),
                "jpg" | "jpeg" | "pjpg" => Some("jpg"),
                "webp" => Some("webp"),
                "gif" => Some("gif"),
                "avif" => Some("avif"),
                "svg" => Some("svg"),
                "bmp" => Some("bmp"),
                "ico" => Some("ico"),
                "mp4" => Some("mp4"),
                "webm" => Some("webm"),
                "mp3" => Some("mp3"),
                "wav" => Some("wav"),
                "pdf" => Some("pdf"),
                "zip" => Some("zip"),
                "torrent" => Some("torrent"),
                _ => None,
            };
            if mapped.is_some() {
                return mapped;
            }
        }
    }
    None
}

fn extension_from_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE" {
        return Some("wav");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"AVI " {
        return Some("avi");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some("avif");
        }
        if brand == b"heic" || brand == b"heix" || brand == b"mif1" {
            return Some("heic");
        }
        return Some("mp4");
    }
    if bytes.len() >= 2 && bytes.starts_with(b"BM") {
        return Some("bmp");
    }
    if bytes.len() >= 4 && bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some("ico");
    }
    if bytes.len() >= 5 && bytes.starts_with(b"%PDF-") {
        return Some("pdf");
    }
    if bytes.len() >= 4 && bytes.starts_with(b"PK\x03\x04") {
        return Some("zip");
    }
    if bytes.len() >= 6 && bytes.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        return Some("7z");
    }
    if bytes.len() >= 7 && bytes.starts_with(b"Rar!\x1a\x07") {
        return Some("rar");
    }
    if bytes.len() >= 2 && bytes.starts_with(&[0x1F, 0x8B]) {
        return Some("gz");
    }
    if bytes.len() >= 4 && bytes.starts_with(b"\x1A\x45\xDF\xA3") {
        return Some("webm");
    }
    if bytes.len() >= 4 && bytes.starts_with(b"fLaC") {
        return Some("flac");
    }
    if bytes.len() >= 4 && bytes.starts_with(b"OggS") {
        return Some("ogg");
    }
    if bytes.len() >= 3 && bytes.starts_with(b"ID3") {
        return Some("mp3");
    }
    None
}

fn sanitize_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 32 => '_',
            c => c,
        })
        .collect();
    out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.len() > 180 {
        // Preserve file extension when truncating long filenames, staying on UTF-8 char boundaries.
        if let Some((stem, ext)) = split_valid_extension(&out) {
            let ext_with_dot = format!(".{ext}");
            let max_stem = 180usize.saturating_sub(ext_with_dot.len());
            let mut truncated = String::new();
            for c in stem.chars() {
                if truncated.len() + c.len_utf8() > max_stem {
                    break;
                }
                truncated.push(c);
            }
            out = format!("{}{}", truncated.trim_end_matches(['.', ' ']), ext_with_dot);
        } else {
            let mut truncated = String::new();
            for c in out.chars() {
                if truncated.len() + c.len_utf8() > 180 {
                    break;
                }
                truncated.push(c);
            }
            out = truncated.trim_end_matches(['.', ' ']).to_string();
        }
    }
    out
}

fn unique_name(
    folder: &Path,
    name: &str,
    taken: &std::collections::HashSet<String>,
) -> String {
    let is_free = |candidate: &str| {
        let full = folder.join(candidate);
        !full.exists() && !taken.contains(&full.to_string_lossy().to_lowercase())
    };
    if is_free(name) {
        return name.to_string();
    }
    let (stem, ext) = match split_valid_extension(name) {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    for i in 1..10_000 {
        let candidate = format!("{stem} ({i}){ext}");
        if is_free(&candidate) {
            return candidate;
        }
    }
    format!("{stem}-{}{ext}", now_ms())
}

fn make_blocks(total: u64, connections: u32) -> Vec<Block> {
    if total == 0 {
        return Vec::new();
    }
    let hands = connections.max(1) as u64;
    let wanted = (hands * 6).clamp(1, 96);
    let block_size = (total / wanted).clamp(512 * 1024, 16 * MIB);
    let mut blocks = Vec::new();
    let mut start = 0u64;
    while start < total {
        let end = (start + block_size).min(total);
        blocks.push(Block {
            start,
            end,
            cursor: start,
            owner: None,
        });
        start = end;
    }
    blocks
}

#[allow(clippy::too_many_arguments)]
async fn worker(
    engine: Arc<Engine>,
    task: Arc<StdMutex<Download>>,
    token: CancellationToken,
    worker_id: u32,
    save_path: PathBuf,
    url: String,
    req_headers: RequestHeaders,
    total: u64,
    resumable: bool,
) -> Result<(), String> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&save_path)
        .await
        .map_err(|e| format!("could not open the file for writing: {e}"))?;

    loop {
        if token.is_cancelled() {
            return Ok(());
        }

        let claimed = {
            let mut d = task.lock().unwrap();
            let found = d
                .blocks
                .iter()
                .position(|b| b.cursor < b.end && b.owner.is_none());
            found.map(|index| {
                d.blocks[index].owner = Some(worker_id);
                let block = &d.blocks[index];
                (index, block.cursor, block.end)
            })
        };
        let Some((index, mut cursor, end)) = claimed else {
            return Ok(());
        };

        file.seek(std::io::SeekFrom::Start(cursor))
            .await
            .map_err(err)?;
        let mut attempts = 0u32;

        while cursor < end {
            if token.is_cancelled() {
                release_block(&task, index, worker_id);
                return Ok(());
            }
            match pull_range(
                &engine.client,
                &task,
                index,
                &mut cursor,
                end,
                total,
                resumable,
                &token,
                &mut file,
                &url,
                &req_headers,
            )
            .await
            {
                Ok(()) => {
                    attempts = 0;
                }
                Err(message) => {
                    if token.is_cancelled() {
                        release_block(&task, index, worker_id);
                        return Ok(());
                    }
                    attempts += 1;
                    if attempts >= 4 {
                        release_block(&task, index, worker_id);
                        return Err(message);
                    }
                    tokio::time::sleep(Duration::from_millis(700 * 2u64.pow(attempts))).await;
                    file.seek(std::io::SeekFrom::Start(cursor))
                        .await
                        .map_err(err)?;
                }
            }
        }

        {
            let mut d = task.lock().unwrap();
            if let Some(block) = d.blocks.get_mut(index) {
                block.cursor = end;
                if block.owner == Some(worker_id) {
                    block.owner = None;
                }
            }
            d.refresh_downloaded();
        }
    }
}

fn release_block(task: &Arc<StdMutex<Download>>, index: usize, worker_id: u32) {
    let mut d = task.lock().unwrap();
    if let Some(block) = d.blocks.get_mut(index) {
        if block.owner == Some(worker_id) {
            block.owner = None;
        }
    }
    d.refresh_downloaded();
}

#[allow(clippy::too_many_arguments)]
async fn pull_range(
    client: &Client,
    task: &Arc<StdMutex<Download>>,
    index: usize,
    cursor: &mut u64,
    end: u64,
    total: u64,
    resumable: bool,
    token: &CancellationToken,
    file: &mut tokio::fs::File,
    url: &str,
    req_headers: &RequestHeaders,
) -> Result<(), String> {
    let req = client
        .get(url)
        .header(header::RANGE, format!("bytes={}-{}", *cursor, end - 1))
        .header(header::ACCEPT_ENCODING, "identity");
    let response = apply_headers(req, req_headers)
        .send()
        .await
        .map_err(|e| format!("network hiccup: {e}"))?;

    let status = response.status();
    let ranged_ok = status == StatusCode::PARTIAL_CONTENT;
    let whole_file_ok = status == StatusCode::OK
        && !resumable
        && *cursor == 0
        && end == total;
    if !ranged_ok && !whole_file_ok {
        return Err(format!(
            "the server answered {} instead of a byte range",
            status.as_u16()
        ));
    }

    let mut stream = response.bytes_stream();
    while let Some(item) = stream.next().await {
        if token.is_cancelled() {
            return Ok(());
        }
        let chunk = item.map_err(|e| format!("connection dropped: {e}"))?;
        if chunk.is_empty() {
            continue;
        }
        let remaining = end.saturating_sub(*cursor);
        if remaining == 0 {
            break;
        }
        let take = (chunk.len() as u64).min(remaining);
        file.write_all(&chunk[..take as usize])
            .await
            .map_err(|e| format!("could not write to disk: {e}"))?;
        *cursor += take;
        {
            let mut d = task.lock().unwrap();
            if let Some(block) = d.blocks.get_mut(index) {
                block.cursor = *cursor;
            }
            d.downloaded = d.downloaded.saturating_add(take);
            d.status = Status::Downloading;
        }
        if *cursor >= end {
            break;
        }
    }

    file.flush().await.map_err(err)?;

    if *cursor < end {
        return Err("the connection closed before the range was done".into());
    }
    Ok(())
}
/// Is this a media page (YouTube, Facebook video, TikTok, IG, X, etc.) that
/// should be routed through yt-dlp instead of raw HTTP range probing?
fn is_media_site_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str().map(|h| h.to_lowercase()) else {
        return false;
    };
    let path = parsed.path().to_lowercase();
    let is_host = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));

    if is_host("youtube.com") || host == "youtu.be" {
        return true;
    }
    if host == "fb.watch" {
        return true;
    }
    if is_host("facebook.com") {
        let query = parsed.query().unwrap_or("").to_lowercase();
        return path.contains("/watch")
            || path.contains("/video")
            || path.contains("/reel")
            || path.contains("/share/v")
            || path.contains("/share/r")
            || path.contains("/posts/")
            || path.contains("/permalink")
            || query.contains("story_fbid=");
    }
    if is_host("tiktok.com") {
        return true;
    }
    if is_host("instagram.com") {
        return path.contains("/reel/")
            || path.contains("/reels/")
            || path.contains("/p/")
            || path.contains("/tv/");
    }
    if is_host("x.com") || is_host("twitter.com") {
        return path.contains("/status/");
    }
    if is_host("vimeo.com") || is_host("twitch.tv") || is_host("dailymotion.com") || host == "dai.ly"
    {
        return true;
    }
    if is_host("bilibili.com") || host == "b23.tv" || is_host("rumble.com") || is_host("soundcloud.com")
    {
        return true;
    }
    false
}

fn is_torrent_url(url: &str, suggested_name: Option<&str>, suggested_mime: Option<&str>) -> bool {
    if suggested_mime
        .map(|m| m.to_ascii_lowercase().contains("x-bittorrent"))
        .unwrap_or(false)
    {
        return true;
    }
    if suggested_name
        .map(|n| n.trim().to_ascii_lowercase().ends_with(".torrent"))
        .unwrap_or(false)
    {
        return true;
    }
    url::Url::parse(url)
        .ok()
        .map(|u| u.path().to_ascii_lowercase().ends_with(".torrent"))
        .unwrap_or(false)
}

fn magnet_display_name(magnet_url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(magnet_url) {
        for (k, v) in parsed.query_pairs() {
            if k == "dn" {
                let clean = sanitize_name(&v);
                if !clean.is_empty() {
                    return clean;
                }
            }
        }
    }
    "magnet-torrent".to_string()
}

fn torrent_display_name(url: &str, suggested_name: Option<&str>) -> String {
    if let Some(name) = suggested_name.map(sanitize_name).filter(|s| !s.is_empty()) {
        return name
            .strip_suffix(".torrent")
            .or_else(|| name.strip_suffix(".TORRENT"))
            .unwrap_or(&name)
            .to_string();
    }
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(seg) = parsed.path_segments().and_then(|p| p.rev().find(|s| !s.is_empty())) {
            let decoded = percent_encoding::percent_decode_str(seg)
                .decode_utf8_lossy()
                .to_string();
            let clean = sanitize_name(&decoded);
            let stripped = clean
                .strip_suffix(".torrent")
                .or_else(|| clean.strip_suffix(".TORRENT"))
                .unwrap_or(&clean);
            if !stripped.is_empty() {
                return stripped.to_string();
            }
        }
    }
    "torrent".to_string()
}

struct TempCookieFile(PathBuf);

impl Drop for TempCookieFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_temp_cookies(netscape: Option<&str>) -> Option<TempCookieFile> {
    let text = netscape.map(str::trim).filter(|s| !s.is_empty())?;
    let path = std::env::temp_dir().join(format!("wisp-cookies-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, text).ok()?;
    Some(TempCookieFile(path))
}

fn ytdlp_format_args(has_ffmpeg: bool) -> Vec<&'static str> {
    if has_ffmpeg {
        vec![
            "-f",
            "bestvideo[ext=mp4]+bestaudio[ext=m4a]/bestvideo+bestaudio/best",
            "--merge-output-format",
            "mp4",
        ]
    } else {
        vec!["-f", "best[ext=mp4]/best/b"]
    }
}

#[cfg(target_os = "windows")]
fn hide_console_window(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(0x08000000);
}

#[cfg(not(target_os = "windows"))]
fn hide_console_window(_cmd: &mut tokio::process::Command) {}

#[cfg(target_os = "windows")]
fn hide_console_window_std(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000);
}

#[cfg(not(target_os = "windows"))]
fn hide_console_window_std(_cmd: &mut std::process::Command) {}

fn find_bundled_binary(names: &[&str]) -> Option<PathBuf> {
    let mut roots = vec![dirs_app_data()];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("bin"));
            roots.push(dir.join("resources").join("bin"));
            roots.push(dir.to_path_buf());
        }
    }
    for root in roots {
        for name in names {
            let candidate = root.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_ffmpeg() -> Option<PathBuf> {
    if let Some(path) = find_bundled_binary(&["ffmpeg.exe", "ffmpeg"]) {
        return Some(path);
    }
    let mut cmd = std::process::Command::new("ffmpeg");
    hide_console_window_std(&mut cmd);
    if let Ok(out) = cmd.arg("-version").output() {
        if out.status.success() {
            return Some(PathBuf::from("ffmpeg"));
        }
    }
    None
}

/// Locate the yt-dlp binary: %APPDATA% override, bundled app bin/, then PATH.
fn find_yt_dlp() -> Option<PathBuf> {
    if let Some(path) = find_bundled_binary(&["yt-dlp.exe", "yt-dlp"]) {
        return Some(path);
    }
    let mut cmd = std::process::Command::new("yt-dlp");
    hide_console_window_std(&mut cmd);
    if let Ok(out) = cmd.arg("--version").output() {
        if out.status.success() {
            return Some(PathBuf::from("yt-dlp"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        let mut where_cmd = std::process::Command::new("where");
        hide_console_window_std(&mut where_cmd);
        if let Ok(out) = where_cmd.arg("yt-dlp").output() {
            if out.status.success() {
                let line = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !line.is_empty() && Path::new(&line).exists() {
                    return Some(PathBuf::from(line));
                }
            }
        }
    }
    None
}

fn dirs_app_data() -> PathBuf {
    // Mirror Engine::boot's app data resolution.
    if let Some(base) = std::env::var_os("APPDATA") {
        PathBuf::from(base).join("dev.kurizu.wisp")
    } else {
        PathBuf::from(".")
    }
}

/// Parse a size token like "10.00MiB" or "1.23GiB" into bytes.
fn parse_size(token: &str) -> Option<u64> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    // split numeric and unit
    let mut num_end = 0;
    for (i, c) in token.char_indices() {
        if c.is_ascii_digit() || c == '.' {
            num_end = i + c.len_utf8();
        } else {
            break;
        }
    }
    let (num_str, unit) = token.split_at(num_end);
    let value: f64 = num_str.parse().ok()?;
    let mult = match unit.trim() {
        "B" | "" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "KB" | "K" => 1000.0,
        "MB" | "M" => 1000.0 * 1000.0,
        "GB" | "G" => 1000.0 * 1000.0 * 1000.0,
        _ => return None,
    };
    Some((value * mult) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn infers_png_from_content_type_when_url_has_no_ext() {
        let url = url::Url::parse("https://images.example.com/photo-12345").unwrap();
        let name = filename_from(&HeaderMap::new(), &url, &url, None, "image/png", None, None);
        assert_eq!(name, "photo-12345.png");
    }

    #[test]
    fn infers_png_from_query_format_param() {
        let url = url::Url::parse("https://pbs.twimg.com/media/AbCdEfG?format=png&name=large")
            .unwrap();
        let name = filename_from(
            &HeaderMap::new(),
            &url,
            &url,
            None,
            "application/octet-stream",
            None,
            None,
        );
        assert_eq!(name, "AbCdEfG.png");
    }

    #[test]
    fn infers_png_from_magic_bytes() {
        let url = url::Url::parse("https://cdn.example.com/blob/999").unwrap();
        let magic = extension_from_magic(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");
        let name = filename_from(
            &HeaderMap::new(),
            &url,
            &url,
            None,
            "application/octet-stream",
            None,
            magic,
        );
        assert_eq!(name, "999.png");
    }

    #[test]
    fn replaces_script_extension_with_real_image_format() {
        let url = url::Url::parse("https://example.com/download.php?id=7").unwrap();
        let name = filename_from(&HeaderMap::new(), &url, &url, None, "image/jpeg", None, None);
        assert_eq!(name, "download.jpg");
    }

    #[test]
    fn numeric_dot_suffix_is_not_treated_as_extension() {
        let url = url::Url::parse("https://example.com/photo.12345").unwrap();
        let name = filename_from(&HeaderMap::new(), &url, &url, None, "image/webp", None, None);
        assert_eq!(name, "photo.12345.webp");
    }

    #[test]
    fn sanitize_name_preserves_extension_on_long_names() {
        let long = format!("{}.png", "a".repeat(220));
        let sanitized = sanitize_name(&long);
        assert!(sanitized.len() <= 180);
        assert!(sanitized.ends_with(".png"));
    }

    #[test]
    fn unique_name_avoids_in_memory_taken_paths_for_bulk_downloads() {
        let dir = std::env::temp_dir();
        let mut taken = HashSet::new();
        let first = unique_name(&dir, "image.png", &taken);
        assert_eq!(first, "image.png");
        taken.insert(dir.join(&first).to_string_lossy().to_lowercase());
        let second = unique_name(&dir, "image.png", &taken);
        assert_eq!(second, "image (1).png");
    }
}
