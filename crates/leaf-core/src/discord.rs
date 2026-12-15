use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use discord_rich_presence::{
    DiscordIpc, DiscordIpcClient,
    activity::{Activity, Timestamps},
};

use crate::buffer::DocFormat;
use crate::config::DiscordConfig;

const RECONNECT_COOLDOWN: Duration = Duration::from_secs(60);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_DISCORD_FIELD_CHARS: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceSnapshot {
    Document {
        file_path: PathBuf,
        title: String,
        format: DocFormat,
        chapter: Option<String>,
        page_1based: u32,
        total_pages: u32,
        pct: u8,
        session_start_ts: i64,
    },
    Library,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresencePayload {
    pub details: String,
    pub state: Option<String>,
    pub start_timestamp: Option<i64>,
}

fn clamp_discord_field(s: &str) -> String {
    let count = s.chars().count();
    if count <= MAX_DISCORD_FIELD_CHARS {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(MAX_DISCORD_FIELD_CHARS - 1).collect();
    out.push('…');
    out
}

pub fn format_presence_payload(
    snapshot: &PresenceSnapshot,
    cfg: &DiscordConfig,
) -> Option<PresencePayload> {
    if !cfg.enabled {
        return None;
    }
    match snapshot {
        PresenceSnapshot::Empty => None,
        PresenceSnapshot::Library => {
            if !cfg.show_library {
                return None;
            }
            Some(PresencePayload {
                details: "Browsing Library".to_owned(),
                state: None,
                start_timestamp: None,
            })
        }
        PresenceSnapshot::Document {
            title,
            format,
            chapter,
            page_1based,
            total_pages,
            pct,
            session_start_ts,
            ..
        } => {
            let details = if cfg.hide_title {
                match format {
                    DocFormat::Pdf => "Reading a PDF".to_owned(),
                    DocFormat::Epub => "Reading an EPUB".to_owned(),
                    DocFormat::Cbz => "Reading a CBZ".to_owned(),
                }
            } else {
                let trimmed = title.trim();
                if trimmed.is_empty() {
                    format!("Reading {}", format.as_str())
                } else {
                    clamp_discord_field(trimmed)
                }
            };

            let progress = format!("p. {page_1based}/{total_pages} ({pct}%)");
            let state = match chapter.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                Some(ch) => clamp_discord_field(&format!("{ch} · {progress}")),
                None => progress,
            };

            Some(PresencePayload {
                details,
                state: Some(state),
                start_timestamp: Some(*session_start_ts),
            })
        }
    }
}

#[derive(Debug)]
enum RpcEvent {
    Update(PresencePayload),
    Clear,
    Shutdown(SyncSender<()>),
}

pub struct DiscordWorker {
    tx: Sender<RpcEvent>,
    handle: Option<JoinHandle<()>>,
    client_id: String,
    /// Cleared on shutdown: a detached (timed-out) old worker checks
    /// this before applying any queued event, so it can never clear
    /// a replacement worker's presence after the fact.
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl DiscordWorker {
    pub fn spawn(client_id: impl Into<String>) -> Option<Self> {
        let client_id = client_id.into().trim().to_owned();
        if client_id.is_empty() {
            return None;
        }
        let (tx, rx) = mpsc::channel::<RpcEvent>();
        let worker_id = client_id.clone();
        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let worker_alive = alive.clone();
        let handle = thread::Builder::new()
            .name("leaf-discord-rpc".to_owned())
            .spawn(move || run_worker(worker_id, rx, worker_alive))
            .ok()?;

        Some(Self {
            tx,
            handle: Some(handle),
            client_id,
            alive,
        })
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn update(&self, payload: PresencePayload) {
        let _ = self.tx.send(RpcEvent::Update(payload));
    }

    pub fn clear(&self) {
        let _ = self.tx.send(RpcEvent::Clear);
    }

    pub fn shutdown(&mut self) {
        self.alive.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = self.tx.send(RpcEvent::Clear);
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(RpcEvent::Shutdown(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(SHUTDOWN_JOIN_TIMEOUT);
        }
        if let Some(h) = self.handle.take()
            && h.is_finished()
        {
            let _ = h.join();
        }
    }
}

impl Drop for DiscordWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker(
    client_id: String,
    rx: Receiver<RpcEvent>,
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    let mut client: Option<DiscordIpcClient> = None;
    let mut last_connect_fail: Option<Instant> = None;
    // Latest presence seen while disconnected/cooldown: retained and
    // applied on reconnect instead of dropped (the engine's debounce
    // fires once, so a dropped update was lost permanently).
    let mut pending: Option<PresencePayload> = None;

    fn apply(c: &mut DiscordIpcClient, payload: &PresencePayload) -> bool {
        let mut act = Activity::new().details(&payload.details);
        if let Some(st) = payload.state.as_deref() {
            act = act.state(st);
        }
        if let Some(ts) = payload.start_timestamp {
            act = act.timestamps(Timestamps::new().start(ts));
        }
        match c.set_activity(act) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(%e, "discord set_activity failed; dropping IPC handle");
                let _ = c.close();
                false
            }
        }
    }

    loop {
        if !alive.load(Ordering::SeqCst) {
            break;
        }
        // When a presence is pending reconnect, poll with a timeout so
        // the retry happens after cooldown even without new events.
        let ev = if pending.is_some() && client.is_none() {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(ev) => Some(ev),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(ev) => Some(ev),
                Err(_) => break,
            }
        };
        let Some(ev) = ev else {
            // Timeout tick: retry connecting and flush pending.
            if !alive.load(Ordering::SeqCst) {
                break;
            }
            let in_cooldown = last_connect_fail.is_some_and(|t| t.elapsed() < RECONNECT_COOLDOWN);
            if in_cooldown {
                continue;
            }
            let mut c = DiscordIpcClient::new(&client_id);
            match c.connect() {
                Ok(()) => {
                    if !alive.load(Ordering::SeqCst) {
                        let _ = c.close();
                        break;
                    }
                    client = Some(c);
                    last_connect_fail = None;
                    if let Some(payload) = pending.take()
                        && let Some(cli) = client.as_mut()
                        && !apply(cli, &payload)
                    {
                        client = None;
                        last_connect_fail = Some(Instant::now());
                        pending = Some(payload);
                    }
                }
                Err(_) => {
                    last_connect_fail = Some(Instant::now());
                }
            }
            continue;
        };
        if !alive.load(Ordering::SeqCst) {
            break;
        }
        match ev {
            RpcEvent::Update(payload) => {
                if client.is_none() {
                    let in_cooldown =
                        last_connect_fail.is_some_and(|t| t.elapsed() < RECONNECT_COOLDOWN);
                    if in_cooldown {
                        pending = Some(payload);
                        continue;
                    }
                    let mut c = DiscordIpcClient::new(&client_id);
                    match c.connect() {
                        Ok(()) => {
                            client = Some(c);
                            last_connect_fail = None;
                        }
                        Err(e) => {
                            tracing::debug!(%e, "discord IPC unavailable; entering 60s cooldown");
                            last_connect_fail = Some(Instant::now());
                            pending = Some(payload);
                            continue;
                        }
                    }
                }
                if !alive.load(Ordering::SeqCst) {
                    break;
                }
                pending = None;
                if let Some(c) = client.as_mut()
                    && !apply(c, &payload)
                {
                    client = None;
                    last_connect_fail = Some(Instant::now());
                    pending = Some(payload);
                }
            }
            RpcEvent::Clear => {
                pending = None;
                if let Some(c) = client.as_mut()
                    && let Err(e) = c.clear_activity()
                {
                    tracing::debug!(%e, "discord clear_activity failed; dropping IPC handle");
                    let _ = c.close();
                    client = None;
                    last_connect_fail = Some(Instant::now());
                }
            }
            RpcEvent::Shutdown(ack) => {
                if let Some(mut c) = client.take() {
                    let _ = c.clear_activity();
                    let _ = c.close();
                }
                let _ = ack.send(());
                break;
            }
        }
    }
}
