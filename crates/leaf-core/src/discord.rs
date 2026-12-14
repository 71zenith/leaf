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
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(250);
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
}

impl DiscordWorker {
    pub fn spawn(client_id: impl Into<String>) -> Option<Self> {
        let client_id = client_id.into().trim().to_owned();
        if client_id.is_empty() {
            return None;
        }
        let (tx, rx) = mpsc::channel::<RpcEvent>();
        let worker_id = client_id.clone();
        let handle = thread::Builder::new()
            .name("leaf-discord-rpc".to_owned())
            .spawn(move || run_worker(worker_id, rx))
            .ok()?;

        Some(Self {
            tx,
            handle: Some(handle),
            client_id,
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

fn run_worker(client_id: String, rx: Receiver<RpcEvent>) {
    let mut client: Option<DiscordIpcClient> = None;
    let mut last_connect_fail: Option<Instant> = None;

    while let Ok(ev) = rx.recv() {
        match ev {
            RpcEvent::Update(payload) => {
                if client.is_none() {
                    let in_cooldown = last_connect_fail
                        .is_some_and(|t| t.elapsed() < RECONNECT_COOLDOWN);
                    if in_cooldown {
                        continue;
                    }
                    match DiscordIpcClient::new(&client_id) {
                        Ok(mut c) => match c.connect() {
                            Ok(()) => {
                                client = Some(c);
                                last_connect_fail = None;
                            }
                            Err(e) => {
                                tracing::debug!(%e, "discord IPC unavailable; entering 60s cooldown");
                                last_connect_fail = Some(Instant::now());
                                continue;
                            }
                        },
                        Err(e) => {
                            tracing::debug!(%e, "discord IPC client init failed; entering 60s cooldown");
                            last_connect_fail = Some(Instant::now());
                            continue;
                        }
                    }
                }

                if let Some(c) = client.as_mut() {
                    let mut act = Activity::new().details(&payload.details);
                    if let Some(st) = payload.state.as_deref() {
                        act = act.state(st);
                    }
                    if let Some(ts) = payload.start_timestamp {
                        act = act.timestamps(Timestamps::new().start(ts));
                    }
                    if let Err(e) = c.set_activity(act) {
                        tracing::debug!(%e, "discord set_activity failed; dropping IPC handle");
                        let _ = c.close();
                        client = None;
                        last_connect_fail = Some(Instant::now());
                    }
                }
            }
            RpcEvent::Clear => {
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
