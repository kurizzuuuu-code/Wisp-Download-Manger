use serde::{Deserialize, Serialize};

pub const MIB: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Connecting,
    Downloading,
    Pausing,
    Paused,
    Completed,
    Error,
    Cancelled,
}

impl Status {
    /// True while the engine is (or is about to be) moving bytes.
    pub fn is_running(self) -> bool {
        matches!(
            self,
            Status::Queued | Status::Connecting | Status::Downloading | Status::Pausing
        )
    }

    pub fn is_live(self) -> bool {
        matches!(self, Status::Connecting | Status::Downloading)
    }
}

/// One byte range handed to a connection. Cursor is where the next byte goes.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Block {
    pub start: u64,
    pub end: u64,
    pub cursor: u64,
    /// Runtime-only: which worker currently owns this block.
    #[serde(skip)]
    pub owner: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Download {
    pub id: String,
    pub url: String,
    pub file_name: String,
    pub save_path: String,
    pub total_bytes: u64,
    pub downloaded: u64,
    pub status: Status,
    pub connections: u32,
    pub resumable: bool,
    pub content_type: String,
    pub created_at: i64,
    pub completed_at: Option<i64>,
    pub error: Option<String>,
    pub blocks: Vec<Block>,

    /// True when this download is handled by an external tool (e.g. yt-dlp)
    /// instead of Wisp's own block scheduler.
    #[serde(default)]
    pub external: bool,

    /// True when this download is a BitTorrent / magnet transfer handled by librqbit.
    #[serde(default)]
    pub torrent: bool,

    /// Optional browser headers forwarded by the extension so authenticated
    /// or referer-checked downloads work across retries and resumes.
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(skip)]
    pub cookies: Option<String>,
    #[serde(skip)]
    pub cookies_netscape: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,

    /// Filled by the speed sampler and sent to the UI with every snapshot.
    pub speed_bps: f64,
    pub last_sample: u64,
}

impl Download {
    pub fn refresh_downloaded(&mut self) {
        self.downloaded = self
            .blocks
            .iter()
            .map(|b| b.cursor.saturating_sub(b.start))
            .sum();
    }

    pub fn release_owners(&mut self) {
        for block in &mut self.blocks {
            block.owner = None;
        }
    }

    pub fn all_done(&self) -> bool {
        !self.blocks.is_empty() && self.blocks.iter().all(|b| b.cursor >= b.end)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Settings {
    pub default_folder: String,
    pub connections: u32,
    #[serde(default)]
    pub autostart_initialized: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_folder: String::new(),
            connections: 8,
            autostart_initialized: false,
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Probe {
    pub url: String,
    pub file_name: String,
    pub total_bytes: u64,
    pub resumable: bool,
    pub content_type: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct SniffingItem {
    pub id: String,
    pub url: String,
    pub host: String,
    pub label: String,
}
