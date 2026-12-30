//! Native speech-to-text transcription for WhatsApp voice notes (Groq + Google Gemini).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use egui::{Align, CornerRadius, Id, Layout, Margin, RichText, Stroke, Ui};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::backend::Waker;
use crate::model::{Action, ChatId, Content, Message};
use crate::settings::{Settings, hex};
use crate::theme::{self, Icon, Palette};
use crate::ui::widgets;

const GROQ_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
const GROQ_MODELS_URL: &str = "https://api.groq.com/openai/v1/models";
const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";

pub const DEFAULT_GROQ_MODEL: &str = "whisper-large-v3-turbo";
pub const DEFAULT_LANGUAGE: &str = "it";
pub const AUTO_GOOGLE_MODEL: &str = "auto";
pub const NO_SPEECH_TEXT: &str = "(Nessun parlato rilevato)";

pub const GOOGLE_MODELS: &[&str] = &[
    "gemini-transcribe-1",
    "gemini-3.5-transcribe",
    "gemini-3.5-flash-lite",
    "gemini-3.1-flash-lite",
    "gemini-4-hydrogen",
];

const MAX_GOOGLE_MODELS: usize = 16;
const MAX_GOOGLE_CATALOG_PAGES: usize = 10;
const MAX_GROQ_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
const MAX_GOOGLE_INLINE_BYTES: usize = 14 * 1024 * 1024;
const API_CONCURRENCY: usize = 2;
const CACHE_MAX_ENTRIES: usize = 750;
const CACHE_MAX_AGE_SECS: u64 = 90 * 24 * 60 * 60;
const GROQ_MAX_ATTEMPTS: usize = 4;
const GEMINI_ATTEMPTS_PER_MODEL: usize = 2;
const HTTP_TIMEOUT_SECS: u64 = 90;
const KEY_TEST_TIMEOUT_SECS: u64 = 15;
const COPY_FEEDBACK_SECS: f32 = 1.6;
const TRANSCRIPT_MAX_WIDTH: f32 = 420.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SttProvider {
    Auto,
    Groq,
    Google,
}

impl SttProvider {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Groq, Self::Google];

    pub fn from_str_lossy(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "groq" => Self::Groq,
            "google" | "gemini" => Self::Google,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Groq => "groq",
            Self::Google => "google",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Groq -> Google)",
            Self::Groq => "Solo Groq (Whisper)",
            Self::Google => "Solo Google Gemini",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Groq,
    Google,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyTestState {
    Idle,
    Testing,
    Ok(String),
    Err(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedTranscript {
    pub text: String,
    pub provider: String,
    pub model: String,
    pub language: String,
    pub updated_at_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptState {
    Idle,
    WaitingDownload,
    Pending,
    Done(CachedTranscript),
    Error(String),
}

#[derive(Clone, Debug, Default)]
pub struct BulkState {
    pub active: bool,
    pub chat_id: String,
    pub generation: u64,
    pub total: usize,
    pub done: usize,
    pub failed: usize,
}

#[derive(Clone, Debug)]
pub struct SttConfig {
    pub groq_api_key: String,
    pub google_api_key: String,
    pub provider: SttProvider,
    pub language: String,
    pub model: String,
    pub google_model: String,
    pub google_models: Vec<String>,
    pub debug: bool,
    pub proxy: Result<Option<reqwest::Proxy>, String>,
}

impl SttConfig {
    pub fn from_settings(settings: &Settings) -> Self {
        let model = settings.stt_model.trim();
        let google_model = normalize_google_model(&settings.stt_google_model);
        let language = settings.stt_language.trim();
        Self {
            groq_api_key: settings.stt_groq_api_key.trim().to_owned(),
            google_api_key: settings.stt_google_api_key.trim().to_owned(),
            provider: SttProvider::from_str_lossy(&settings.stt_provider),
            language: if language.is_empty() {
                DEFAULT_LANGUAGE.to_owned()
            } else {
                language.to_owned()
            },
            model: if model.is_empty() {
                DEFAULT_GROQ_MODEL.to_owned()
            } else {
                model.to_owned()
            },
            google_model,
            google_models: configured_google_models(&settings.stt_google_models),
            debug: settings.stt_debug,
            proxy: crate::proxy::reqwest_proxy(),
        }
    }
}

/// Accept a model ID (or the resource name returned by Google), not a URL.
pub fn parse_google_model(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let model = raw.strip_prefix("models/").unwrap_or(raw);
    if model.is_empty()
        || model.len() > 128
        || !model.starts_with("gemini-")
        || !model.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_')
        })
        || model
            .split('-')
            .any(|part| matches!(part, "live" | "tts" | "image" | "embedding"))
    {
        return None;
    }
    Some(model.to_owned())
}

pub fn normalize_google_model(raw: &str) -> String {
    parse_google_model(raw).unwrap_or_else(|| AUTO_GOOGLE_MODEL.to_owned())
}

pub fn default_google_models() -> Vec<String> {
    GOOGLE_MODELS
        .iter()
        .map(|model| (*model).to_owned())
        .collect()
}

/// Preserve the user's order, removing duplicates and unsupported ID shapes.
pub fn configured_google_models(configured: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let models: Vec<_> = configured
        .iter()
        .filter_map(|model| parse_google_model(model))
        .filter(|model| seen.insert(model.clone()))
        .take(MAX_GOOGLE_MODELS)
        .collect();
    if models.is_empty() {
        default_google_models()
    } else {
        models
    }
}

pub fn is_dedicated_google_transcribe(model: &str) -> bool {
    model.starts_with("gemini-transcribe-") || model.split('-').any(|part| part == "transcribe")
}

/// A selected primary takes precedence over the configured fallback order.
pub fn google_model_order(preferred: &str, configured: &[String]) -> Vec<String> {
    let normalized = normalize_google_model(preferred);
    let mut order = configured_google_models(configured);
    if normalized != AUTO_GOOGLE_MODEL {
        order.retain(|model| model != &normalized);
        order.insert(0, normalized);
    }
    order
}

pub fn format_google_ladder(preferred: &str, configured: &[String]) -> String {
    google_model_order(preferred, configured)
        .into_iter()
        .enumerate()
        .map(|(index, model)| format!("{}. {model}", index + 1))
        .collect::<Vec<_>>()
        .join(" → ")
}

fn is_placeholder_transcript(text: &str) -> bool {
    text.trim() == NO_SPEECH_TEXT
}

#[derive(Clone, Debug, Default)]
pub struct PendingKeyEdit {
    pub groq: Option<String>,
    pub google: Option<String>,
    pub reveal_groq: bool,
    pub reveal_google: bool,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct MsgKey {
    pub chat_id: String,
    pub message_id: String,
}

impl MsgKey {
    pub fn new(chat_id: &str, message_id: &str) -> Self {
        Self {
            chat_id: chat_id.to_owned(),
            message_id: message_id.to_owned(),
        }
    }

    fn cache_key(&self) -> String {
        format!("{}\n{}", self.chat_id, self.message_id)
    }

    fn from_cache_key(raw: &str) -> Option<Self> {
        let (chat_id, message_id) = raw.split_once('\n')?;
        Some(Self {
            chat_id: chat_id.to_owned(),
            message_id: message_id.to_owned(),
        })
    }
}

#[derive(Clone, Debug)]
struct QueuedJob {
    key: MsgKey,
    path: PathBuf,
    mime: String,
    config: SttConfig,
    generation: Option<u64>,
}

enum SttEvent {
    Transcribed {
        key: MsgKey,
        generation: Option<u64>,
        result: Result<CachedTranscript, String>,
    },
    KeyTested {
        kind: KeyKind,
        result: Result<String, String>,
    },
    GoogleCatalog {
        result: Result<Vec<String>, String>,
    },
}

struct PoolState {
    queue: VecDeque<QueuedJob>,
    cancelled_generations: HashSet<u64>,
    shutdown: bool,
}

struct WorkerPool {
    shared: Arc<(Mutex<PoolState>, Condvar)>,
    handles: Vec<thread::JoinHandle<()>>,
}

impl WorkerPool {
    fn new(tx: Sender<SttEvent>, waker: Waker) -> Self {
        let shared = Arc::new((
            Mutex::new(PoolState {
                queue: VecDeque::new(),
                cancelled_generations: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let mut handles = Vec::with_capacity(API_CONCURRENCY);
        for index in 0..API_CONCURRENCY {
            let shared_worker = Arc::clone(&shared);
            let tx_worker = tx.clone();
            let waker_worker = waker.clone();
            let builder = thread::Builder::new().name(format!("stt-worker-{index}"));
            if let Ok(handle) = builder.spawn(move || {
                worker_loop(&shared_worker, &tx_worker, &waker_worker);
            }) {
                handles.push(handle);
            }
        }
        Self { shared, handles }
    }

    fn push(&self, job: QueuedJob) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            if let Some(gen_id) = job.generation {
                guard.cancelled_generations.remove(&gen_id);
            }
            guard.queue.push_back(job);
            cvar.notify_one();
        }
    }

    fn cancel_generation(&self, generation: u64) -> Vec<MsgKey> {
        let (lock, _) = &*self.shared;
        let mut cancelled = Vec::new();
        if let Ok(mut guard) = lock.lock() {
            guard.cancelled_generations.insert(generation);
            let mut kept = VecDeque::with_capacity(guard.queue.len());
            while let Some(job) = guard.queue.pop_front() {
                if job.generation == Some(generation) {
                    cancelled.push(job.key);
                } else {
                    kept.push_back(job);
                }
            }
            guard.queue = kept;
        }
        cancelled
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            cvar.notify_all();
        }
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(shared: &Arc<(Mutex<PoolState>, Condvar)>, tx: &Sender<SttEvent>, waker: &Waker) {
    let (lock, cvar) = &**shared;
    loop {
        let job = {
            let mut guard = match lock.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            while guard.queue.is_empty() && !guard.shutdown {
                guard = match cvar.wait(guard) {
                    Ok(guard) => guard,
                    Err(_) => return,
                };
            }
            if guard.shutdown && guard.queue.is_empty() {
                return;
            }
            let Some(job) = guard.queue.pop_front() else {
                continue;
            };
            if let Some(gen_id) = job.generation
                && guard.cancelled_generations.contains(&gen_id)
            {
                let _ = tx.send(SttEvent::Transcribed {
                    key: job.key,
                    generation: job.generation,
                    result: Err("Trascrizione annullata.".to_owned()),
                });
                waker.wake();
                continue;
            }
            job
        };

        let result = run_transcription(&job.path, &job.mime, &job.config);
        let _ = tx.send(SttEvent::Transcribed {
            key: job.key,
            generation: job.generation,
            result,
        });
        waker.wake();
    }
}

#[derive(Serialize, Deserialize, Default)]
struct DiskCacheFile {
    version: u32,
    entries: HashMap<String, CachedTranscript>,
}

pub struct SttEngine {
    cache_path: PathBuf,
    states: HashMap<MsgKey, TranscriptState>,
    waiting_download: HashMap<MsgKey, (SttConfig, Option<u64>)>,
    bulk: BulkState,
    next_generation: u64,
    last_copied: Option<(MsgKey, Instant)>,
    pub groq_test: KeyTestState,
    pub google_test: KeyTestState,
    google_catalog: Vec<String>,
    google_model_draft: String,
    pub settings_draft: PendingKeyEdit,
    tx: Sender<SttEvent>,
    rx: Receiver<SttEvent>,
    waker: Waker,
    pool: WorkerPool,
}

impl SttEngine {
    pub fn new(cache_path: PathBuf, waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let pool = WorkerPool::new(tx.clone(), waker.clone());
        let mut engine = Self {
            cache_path,
            states: HashMap::new(),
            waiting_download: HashMap::new(),
            bulk: BulkState::default(),
            next_generation: 1,
            last_copied: None,
            groq_test: KeyTestState::Idle,
            google_test: KeyTestState::Idle,
            google_catalog: Vec::new(),
            google_model_draft: String::new(),
            settings_draft: PendingKeyEdit::default(),
            tx,
            rx,
            waker,
            pool,
        };
        engine.load_cache();
        engine
    }

    pub fn state(&self, chat_id: &str, message_id: &str) -> &TranscriptState {
        let key = MsgKey::new(chat_id, message_id);
        self.states.get(&key).unwrap_or(&TranscriptState::Idle)
    }

    pub fn cached_text(&self, chat_id: &str, message_id: &str) -> Option<&str> {
        match self.state(chat_id, message_id) {
            TranscriptState::Done(entry) => Some(&entry.text),
            _ => None,
        }
    }

    pub fn bulk(&self) -> &BulkState {
        &self.bulk
    }

    pub fn cache_count(&self) -> usize {
        self.states
            .values()
            .filter(|state| matches!(state, TranscriptState::Done(_)))
            .count()
    }

    pub fn was_just_copied(&self, chat_id: &str, message_id: &str, ctx: &egui::Context) -> bool {
        let Some((key, at)) = &self.last_copied else {
            return false;
        };
        if key.chat_id != chat_id || key.message_id != message_id {
            return false;
        }
        let elapsed = at.elapsed().as_secs_f32();
        if elapsed < COPY_FEEDBACK_SECS {
            let remaining = Duration::from_secs_f32((COPY_FEEDBACK_SECS - elapsed).max(0.05));
            ctx.request_repaint_after(remaining);
            true
        } else {
            false
        }
    }

    pub fn mark_copied(&mut self, chat_id: &str, message_id: &str) {
        self.last_copied = Some((MsgKey::new(chat_id, message_id), Instant::now()));
    }

    pub fn start_single(
        &mut self,
        chat_id: &str,
        message_id: &str,
        path: Option<&Path>,
        mime: &str,
        config: SttConfig,
        force: bool,
    ) -> bool {
        let key = MsgKey::new(chat_id, message_id);
        if !force {
            match self.states.get(&key) {
                Some(TranscriptState::Done(_))
                | Some(TranscriptState::Pending)
                | Some(TranscriptState::WaitingDownload) => return false,
                _ => {}
            }
        }
        if let Some(local_path) = path.filter(|candidate| candidate.is_file()) {
            self.states.insert(key.clone(), TranscriptState::Pending);
            self.pool.push(QueuedJob {
                key,
                path: local_path.to_path_buf(),
                mime: mime.to_owned(),
                config,
                generation: None,
            });
            false
        } else {
            self.states
                .insert(key.clone(), TranscriptState::WaitingDownload);
            self.waiting_download.insert(key, (config, None));
            true
        }
    }

    pub fn start_bulk(
        &mut self,
        chat_id: &str,
        items: Vec<(String, Option<PathBuf>, String)>,
        config: SttConfig,
    ) -> Vec<String> {
        self.stop_bulk();
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);

        let mut to_enqueue = Vec::new();
        let mut need_download = Vec::new();
        for (message_id, path, mime) in items {
            let key = MsgKey::new(chat_id, &message_id);
            match self.states.get(&key) {
                Some(TranscriptState::Done(_))
                | Some(TranscriptState::Pending)
                | Some(TranscriptState::WaitingDownload) => continue,
                _ => {}
            }
            if let Some(local_path) = path.filter(|candidate| candidate.is_file()) {
                self.states.insert(key.clone(), TranscriptState::Pending);
                to_enqueue.push(QueuedJob {
                    key,
                    path: local_path,
                    mime,
                    config: config.clone(),
                    generation: Some(generation),
                });
            } else {
                self.states
                    .insert(key.clone(), TranscriptState::WaitingDownload);
                self.waiting_download
                    .insert(key, (config.clone(), Some(generation)));
                need_download.push(message_id);
            }
        }

        let total = to_enqueue.len() + need_download.len();
        if total == 0 {
            return Vec::new();
        }
        self.bulk = BulkState {
            active: true,
            chat_id: chat_id.to_owned(),
            generation,
            total,
            done: 0,
            failed: 0,
        };
        for job in to_enqueue {
            self.pool.push(job);
        }
        need_download
    }

    pub fn stop_bulk(&mut self) {
        if !self.bulk.active {
            return;
        }
        let gen_id = self.bulk.generation;
        self.bulk.active = false;
        let cancelled = self.pool.cancel_generation(gen_id);
        for key in cancelled {
            if matches!(
                self.states.get(&key),
                Some(TranscriptState::Pending | TranscriptState::WaitingDownload)
            ) {
                self.states.insert(key, TranscriptState::Idle);
            }
        }
        let mut waiting_cancelled = Vec::new();
        self.waiting_download.retain(|key, (_, maybe_gen)| {
            if *maybe_gen == Some(gen_id) {
                waiting_cancelled.push(key.clone());
                false
            } else {
                true
            }
        });
        for key in waiting_cancelled {
            if matches!(
                self.states.get(&key),
                Some(TranscriptState::Pending | TranscriptState::WaitingDownload)
            ) {
                self.states.insert(key, TranscriptState::Idle);
            }
        }
    }

    pub fn has_waiting_download(&self, chat_id: &str, message_id: &str) -> bool {
        self.waiting_download
            .contains_key(&MsgKey::new(chat_id, message_id))
    }

    pub fn finish_waiting_download(
        &mut self,
        chat_id: &str,
        message_id: &str,
        mime: &str,
        result: Result<&PathBuf, String>,
    ) {
        let key = MsgKey::new(chat_id, message_id);
        let Some((config, generation)) = self.waiting_download.remove(&key) else {
            return;
        };
        if let Some(gen_id) = generation
            && (!self.bulk.active || self.bulk.generation != gen_id)
        {
            self.states.insert(key, TranscriptState::Idle);
            return;
        }
        match result {
            Ok(path) => {
                self.states.insert(key.clone(), TranscriptState::Pending);
                self.pool.push(QueuedJob {
                    key,
                    path: path.clone(),
                    mime: mime.to_owned(),
                    config,
                    generation,
                });
            }
            Err(error) => {
                self.states.insert(key, TranscriptState::Error(error));
                self.advance_bulk(generation, false);
            }
        }
    }

    pub fn test_key(&mut self, kind: KeyKind, key: String, config: SttConfig) {
        let trimmed = key.trim().to_owned();
        let state_slot = match kind {
            KeyKind::Groq => &mut self.groq_test,
            KeyKind::Google => &mut self.google_test,
        };
        if trimmed.is_empty() {
            *state_slot = KeyTestState::Err("Inserisci prima una chiave API.".to_owned());
            return;
        }
        *state_slot = KeyTestState::Testing;
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        let builder = thread::Builder::new().name("stt-key-test".to_owned());
        let _ = builder.spawn(move || {
            let event = match kind {
                KeyKind::Groq => SttEvent::KeyTested {
                    kind,
                    result: match &config.proxy {
                        Ok(proxy) => verify_groq_key(&trimmed, &config.model, proxy.as_ref()),
                        Err(err) => Err(err.clone()),
                    },
                },
                KeyKind::Google => SttEvent::GoogleCatalog {
                    result: match &config.proxy {
                        Ok(proxy) => fetch_google_catalog(&trimmed, proxy.as_ref()),
                        Err(err) => Err(err.clone()),
                    },
                },
            };
            let _ = tx.send(event);
            waker.wake();
        });
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut cache_dirty = false;
        while let Ok(event) = self.rx.try_recv() {
            changed = true;
            match event {
                SttEvent::Transcribed {
                    key,
                    generation,
                    result,
                } => match result {
                    Ok(transcript) => {
                        let cacheable = !is_placeholder_transcript(&transcript.text);
                        self.states.insert(key, TranscriptState::Done(transcript));
                        if cacheable {
                            cache_dirty = true;
                        }
                        self.advance_bulk(generation, true);
                    }
                    Err(error) => {
                        self.states.insert(key, TranscriptState::Error(error));
                        self.advance_bulk(generation, false);
                    }
                },
                SttEvent::KeyTested { kind, result } => {
                    let state = match result {
                        Ok(msg) => KeyTestState::Ok(msg),
                        Err(err) => KeyTestState::Err(err),
                    };
                    match kind {
                        KeyKind::Groq => self.groq_test = state,
                        KeyKind::Google => self.google_test = state,
                    }
                }
                SttEvent::GoogleCatalog { result } => match result {
                    Ok(models) => {
                        self.google_test = KeyTestState::Ok(format!(
                            "Chiave valida · {} modelli candidati",
                            models.len()
                        ));
                        self.google_catalog = models;
                    }
                    Err(error) => {
                        self.google_catalog.clear();
                        self.google_test = KeyTestState::Err(error);
                    }
                },
            }
        }
        if cache_dirty {
            self.prune_and_save_cache();
        }
        changed
    }

    pub fn clear_cache(&mut self) {
        let mut removed_any = false;
        for state in self.states.values_mut() {
            if matches!(state, TranscriptState::Done(_)) {
                *state = TranscriptState::Idle;
                removed_any = true;
            }
        }
        if self.cache_path.exists() {
            let _ = fs::remove_file(&self.cache_path);
        }
        if removed_any {
            log::info!("stt cache cleared");
        }
    }

    fn advance_bulk(&mut self, generation: Option<u64>, ok: bool) {
        let Some(gen_id) = generation else {
            return;
        };
        if !self.bulk.active || self.bulk.generation != gen_id {
            return;
        }
        self.bulk.done = self.bulk.done.saturating_add(1);
        if !ok {
            self.bulk.failed = self.bulk.failed.saturating_add(1);
        }
        if self.bulk.done >= self.bulk.total {
            self.bulk.active = false;
        }
    }

    fn load_cache(&mut self) {
        let Ok(bytes) = fs::read(&self.cache_path) else {
            return;
        };
        let Ok(disk) = serde_json::from_slice::<DiskCacheFile>(&bytes) else {
            log::warn!("stt cache unreadable; ignoring");
            return;
        };
        let now = unix_now_secs();
        let mut entries: Vec<(MsgKey, CachedTranscript)> = disk
            .entries
            .into_iter()
            .filter_map(|(raw_key, entry)| {
                if is_placeholder_transcript(&entry.text) {
                    return None;
                }
                let age = now.saturating_sub(entry.updated_at_secs);
                if age > CACHE_MAX_AGE_SECS {
                    return None;
                }
                let key = MsgKey::from_cache_key(&raw_key)?;
                Some((key, entry))
            })
            .collect();
        prune_entries(&mut entries, CACHE_MAX_ENTRIES, CACHE_MAX_AGE_SECS, now);
        for (key, entry) in entries {
            self.states.insert(key, TranscriptState::Done(entry));
        }
    }

    fn prune_and_save_cache(&mut self) {
        let now = unix_now_secs();
        let mut entries: Vec<(MsgKey, CachedTranscript)> = self
            .states
            .iter()
            .filter_map(|(key, state)| match state {
                TranscriptState::Done(entry) if !is_placeholder_transcript(&entry.text) => {
                    Some((key.clone(), entry.clone()))
                }
                _ => None,
            })
            .collect();
        let before = entries.len();
        prune_entries(&mut entries, CACHE_MAX_ENTRIES, CACHE_MAX_AGE_SECS, now);
        if entries.len() < before {
            let kept: HashSet<MsgKey> = entries.iter().map(|(k, _)| k.clone()).collect();
            self.states.retain(|key, state| {
                !matches!(state, TranscriptState::Done(_)) || kept.contains(key)
            });
        }

        let mut map = HashMap::with_capacity(entries.len());
        for (key, entry) in entries {
            map.insert(key.cache_key(), entry);
        }
        let file = DiskCacheFile {
            version: 1,
            entries: map,
        };
        let Ok(payload) = serde_json::to_vec(&file) else {
            return;
        };
        let path = self.cache_path.clone();
        let _ = thread::Builder::new()
            .name("stt-cache-save".to_owned())
            .spawn(move || {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let tmp = path.with_extension("json.tmp");
                if fs::write(&tmp, &payload).is_ok() && fs::rename(&tmp, &path).is_err() {
                    let _ = fs::write(&path, &payload);
                    let _ = fs::remove_file(&tmp);
                }
            });
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn prune_entries<K: Clone>(
    entries: &mut Vec<(K, CachedTranscript)>,
    max_entries: usize,
    max_age_secs: u64,
    now_secs: u64,
) {
    entries.retain(|(_, entry)| now_secs.saturating_sub(entry.updated_at_secs) <= max_age_secs);
    if entries.len() > max_entries {
        entries.sort_by_key(|(_, a)| std::cmp::Reverse(a.updated_at_secs));
        entries.truncate(max_entries);
    }
}

#[derive(Debug)]
struct ApiError {
    message: String,
    auth_failed: bool,
}

impl ApiError {
    fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            auth_failed: false,
        }
    }

    fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            auth_failed: false,
        }
    }
}

fn build_http_client(
    proxy: Option<&reqwest::Proxy>,
    timeout_secs: u64,
) -> Result<reqwest::blocking::Client, String> {
    crate::proxy::https_ready();
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent("zapfast-stt/1.0");
    if let Some(proxy) = proxy {
        builder = builder.proxy(proxy.clone());
    }
    builder
        .build()
        .map_err(|err| format!("Errore client HTTP: {err}"))
}

fn run_transcription(
    path: &Path,
    mime: &str,
    config: &SttConfig,
) -> Result<CachedTranscript, String> {
    let metadata =
        fs::metadata(path).map_err(|err| format!("Impossibile leggere il file audio: {err}"))?;
    let file_len = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
    if file_len == 0 {
        return Err("File audio vuoto (0 byte).".to_owned());
    }

    let bytes =
        fs::read(path).map_err(|err| format!("Impossibile leggere il file audio: {err}"))?;
    let clean_mime = sanitize_audio_mime(mime, path);
    let filename = audio_filename(path, &clean_mime);
    let proxy = config.proxy.as_ref().map_err(Clone::clone)?;
    let client = build_http_client(proxy.as_ref(), HTTP_TIMEOUT_SECS)?;

    let has_groq = !config.groq_api_key.is_empty();
    let has_google = !config.google_api_key.is_empty();

    if config.debug {
        log::info!(
            "stt start provider={} model={} lang={} mime={} bytes={}",
            config.provider.as_str(),
            config.model,
            config.language,
            clean_mime,
            bytes.len()
        );
    }

    match config.provider {
        SttProvider::Groq => {
            if !has_groq {
                return Err("Chiave API Groq mancante nelle Impostazioni.".to_owned());
            }
            transcribe_groq(&client, &bytes, &filename, &clean_mime, config)
                .map_err(|err| err.message)
        }
        SttProvider::Google => {
            if !has_google {
                return Err("Chiave API Google Gemini mancante nelle Impostazioni.".to_owned());
            }
            transcribe_google(&client, &bytes, &clean_mime, config).map_err(|err| err.message)
        }
        SttProvider::Auto => {
            if !has_groq && !has_google {
                return Err(
                    "Configura almeno una chiave API (Groq o Google Gemini) in Impostazioni -> Trascrizione vocale."
                        .to_owned(),
                );
            }
            if has_groq {
                match transcribe_groq(&client, &bytes, &filename, &clean_mime, config) {
                    Ok(transcript) => return Ok(transcript),
                    Err(groq_err) => {
                        if config.debug {
                            log::warn!("stt groq failed, trying fallback: {}", groq_err.message);
                        }
                        if has_google {
                            match transcribe_google(&client, &bytes, &clean_mime, config) {
                                Ok(mut transcript) => {
                                    transcript.provider = "Google (fallback)".to_owned();
                                    return Ok(transcript);
                                }
                                Err(google_err) => {
                                    return Err(format!(
                                        "Groq fallito ({}) · Google fallito ({})",
                                        groq_err.message, google_err.message
                                    ));
                                }
                            }
                        }
                        return Err(groq_err.message);
                    }
                }
            }
            transcribe_google(&client, &bytes, &clean_mime, config).map_err(|err| err.message)
        }
    }
}

fn transcribe_groq(
    client: &reqwest::blocking::Client,
    bytes: &[u8],
    filename: &str,
    mime: &str,
    config: &SttConfig,
) -> Result<CachedTranscript, ApiError> {
    if bytes.len() > MAX_GROQ_UPLOAD_BYTES {
        return Err(ApiError::fatal(format!(
            "Audio troppo grande per Groq ({:.1} MB > 25 MB).",
            bytes.len() as f64 / (1024.0 * 1024.0)
        )));
    }

    let boundary = random_boundary();
    let lang = if config.language.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(config.language.as_str())
    };
    let body = build_groq_multipart_body(&boundary, bytes, filename, mime, &config.model, lang);
    let content_type = format!("multipart/form-data; boundary={boundary}");

    let mut last_err = ApiError::fatal("Errore sconosciuto Groq.");
    for attempt in 0..GROQ_MAX_ATTEMPTS {
        let response = client
            .post(GROQ_URL)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", config.groq_api_key),
            )
            .header(reqwest::header::CONTENT_TYPE, &content_type)
            .body(body.clone())
            .send();

        match response {
            Ok(resp) => {
                let status = resp.status();
                let retry_after = parse_retry_after(resp.headers());
                let raw_body = resp.text().unwrap_or_default();
                if status.is_success() {
                    let parsed: GroqResponse = serde_json::from_str(&raw_body).map_err(|err| {
                        ApiError::fatal(format!("Risposta Groq non valida: {err}"))
                    })?;
                    let text = normalize_transcript_text(&parsed.text);
                    if config.debug {
                        log::info!("stt groq ok chars={}", text.len());
                    }
                    return Ok(CachedTranscript {
                        text,
                        provider: "Groq".to_owned(),
                        model: config.model.clone(),
                        language: config.language.clone(),
                        updated_at_secs: unix_now_secs(),
                    });
                }

                let detail = extract_api_error_message(&raw_body);
                let code = status.as_u16();
                if code == 401 || code == 403 {
                    return Err(ApiError {
                        message: format!(
                            "Chiave API Groq non valida o autorizzazione negata (HTTP {code})."
                        ),
                        auth_failed: true,
                    });
                }
                let retryable = code == 429 || code >= 500;
                last_err = ApiError {
                    message: format!("Groq HTTP {code}: {detail}"),
                    auth_failed: false,
                };
                if retryable && attempt + 1 < GROQ_MAX_ATTEMPTS {
                    let delay = retry_after.unwrap_or_else(|| 1u64 << attempt).min(20);
                    thread::sleep(Duration::from_secs(delay));
                    continue;
                }
                return Err(last_err);
            }
            Err(err) => {
                last_err = ApiError::retryable(format!("Errore rete Groq: {err}"));
                if attempt + 1 < GROQ_MAX_ATTEMPTS {
                    let delay = (1u64 << attempt).min(16);
                    thread::sleep(Duration::from_secs(delay));
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

fn transcribe_google(
    client: &reqwest::blocking::Client,
    bytes: &[u8],
    mime: &str,
    config: &SttConfig,
) -> Result<CachedTranscript, ApiError> {
    transcribe_google_with_base_url(GEMINI_BASE_URL, client, bytes, mime, config)
}

fn transcribe_google_with_base_url(
    base_url: &str,
    client: &reqwest::blocking::Client,
    bytes: &[u8],
    mime: &str,
    config: &SttConfig,
) -> Result<CachedTranscript, ApiError> {
    if bytes.len() > MAX_GOOGLE_INLINE_BYTES {
        return Err(ApiError::fatal(format!(
            "Audio troppo grande per Google inline ({:.1} MB > 14 MB).",
            bytes.len() as f64 / (1024.0 * 1024.0)
        )));
    }

    let encoded_audio = BASE64_STANDARD.encode(bytes);
    let models = google_model_order(&config.google_model, &config.google_models);
    let clean_base = base_url.trim_end_matches('/');
    let mut last_err = ApiError::fatal("Nessun modello Google Gemini disponibile.");
    let mut last_empty_model: Option<String> = None;
    let mut all_attempts_empty = true;

    for model in models {
        let payload = match build_google_payload(&model, mime, &encoded_audio, &config.language) {
            Ok(payload) => payload,
            Err(err) => {
                all_attempts_empty = false;
                last_err = err;
                continue;
            }
        };
        if config.debug {
            log::info!("stt google try model={model}");
        }
        let url = format!("{clean_base}/{model}:generateContent");
        for attempt in 0..GEMINI_ATTEMPTS_PER_MODEL {
            let response = client
                .post(&url)
                .header("x-goog-api-key", &config.google_api_key)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(payload.clone())
                .send();

            match response {
                Ok(resp) => {
                    let status = resp.status();
                    let retry_after = parse_retry_after(resp.headers());
                    let raw_body = resp.text().unwrap_or_default();
                    if status.is_success() {
                        match extract_gemini_raw_text(&raw_body) {
                            Ok(Some(text)) => {
                                if config.debug {
                                    log::info!(
                                        "stt google ok model={} chars={}",
                                        model,
                                        text.len()
                                    );
                                }
                                return Ok(CachedTranscript {
                                    text,
                                    provider: "Google".to_owned(),
                                    model: model.clone(),
                                    language: config.language.clone(),
                                    updated_at_secs: unix_now_secs(),
                                });
                            }
                            Ok(None) => {
                                // Empty/no-speech from one Gemini model must fall back to the next.
                                if config.debug {
                                    log::warn!(
                                        "stt google empty model={} body_len={}; falling back",
                                        model,
                                        raw_body.len()
                                    );
                                }
                                last_empty_model = Some(model.clone());
                                last_err = ApiError::fatal(format!(
                                    "Google ({model}) non ha rilevato parlato."
                                ));
                                break;
                            }
                            Err(err) => {
                                if config.debug {
                                    log::warn!(
                                        "stt google unparseable model={}: {}; falling back",
                                        model,
                                        err.message
                                    );
                                }
                                all_attempts_empty = false;
                                last_err =
                                    ApiError::fatal(format!("Google ({model}): {}", err.message));
                                break;
                            }
                        }
                    }

                    let code = status.as_u16();
                    let detail = extract_api_error_message(&raw_body);
                    let auth_failed = code == 401
                        || code == 403
                        || (code == 400
                            && detail.to_ascii_lowercase().contains("api key not valid"));
                    if auth_failed {
                        return Err(ApiError {
                            message: format!(
                                "Chiave API Google Gemini non valida (HTTP {code}): {detail}"
                            ),
                            auth_failed: true,
                        });
                    }

                    let retryable = code == 429 || code >= 500;
                    all_attempts_empty = false;
                    last_err = ApiError {
                        message: format!("Google ({model}) HTTP {code}: {detail}"),
                        auth_failed: false,
                    };
                    if retryable && attempt + 1 < GEMINI_ATTEMPTS_PER_MODEL {
                        let delay = retry_after.unwrap_or(2).min(10);
                        thread::sleep(Duration::from_secs(delay));
                        continue;
                    }
                    // On 400/404/429/5xx for a single model, fall through to try the next Gemini model.
                    break;
                }
                Err(err) => {
                    all_attempts_empty = false;
                    last_err = ApiError::retryable(format!("Errore rete Google ({model}): {err}"));
                    if attempt + 1 < GEMINI_ATTEMPTS_PER_MODEL {
                        thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                    break;
                }
            }
        }
        if last_err.auth_failed {
            return Err(last_err);
        }
    }

    if all_attempts_empty && let Some(model) = last_empty_model {
        return Ok(CachedTranscript {
            text: NO_SPEECH_TEXT.to_owned(),
            provider: "Google".to_owned(),
            model,
            language: config.language.clone(),
            updated_at_secs: unix_now_secs(),
        });
    }

    Err(last_err)
}

fn verify_groq_key(
    api_key: &str,
    model: &str,
    proxy: Option<&reqwest::Proxy>,
) -> Result<String, String> {
    let client = build_http_client(proxy, KEY_TEST_TIMEOUT_SECS)?;
    let resp = client
        .get(GROQ_MODELS_URL)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {api_key}"))
        .send()
        .map_err(|err| format!("Connessione Groq fallita: {err}"))?;
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    if !status.is_success() {
        let msg = extract_api_error_message(&body);
        return Err(format!("Groq HTTP {}: {msg}", status.as_u16()));
    }
    let parsed: serde_json::Value =
        serde_json::from_str(&body).map_err(|err| format!("Risposta Groq non valida: {err}"))?;
    let count = parsed
        .get("data")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let has_model = parsed
        .get("data")
        .and_then(|v| v.as_array())
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get("id").and_then(|id| id.as_str()) == Some(model))
        });
    if has_model {
        Ok(format!("Chiave valida ({count} modelli · {model} pronto)"))
    } else {
        Ok(format!("Chiave valida ({count} modelli disponibili)"))
    }
}

fn google_catalog_page(body: &str) -> Result<(Vec<String>, Option<String>), String> {
    let parsed: serde_json::Value =
        serde_json::from_str(body).map_err(|err| format!("Risposta Google non valida: {err}"))?;
    let items = parsed
        .get("models")
        .and_then(|value| value.as_array())
        .ok_or_else(|| "Risposta Google priva di elenco modelli.".to_owned())?;
    let models = items
        .iter()
        .filter(|item| {
            item.get("supportedGenerationMethods")
                .and_then(|methods| methods.as_array())
                .is_some_and(|methods| {
                    methods
                        .iter()
                        .any(|method| method.as_str() == Some("generateContent"))
                })
        })
        .filter_map(|item| item.get("name").and_then(|name| name.as_str()))
        .filter_map(parse_google_model)
        .collect();
    let next = parsed
        .get("nextPageToken")
        .and_then(|token| token.as_str())
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    Ok((models, next))
}

/// Listing confirms API visibility and generation support, not audio capability.
fn fetch_google_catalog(
    api_key: &str,
    proxy: Option<&reqwest::Proxy>,
) -> Result<Vec<String>, String> {
    let client = build_http_client(proxy, KEY_TEST_TIMEOUT_SECS)?;
    let mut models = Vec::new();
    let mut next: Option<String> = None;
    let mut seen_tokens = HashSet::new();
    for _ in 0..MAX_GOOGLE_CATALOG_PAGES {
        let mut url = reqwest::Url::parse(GEMINI_BASE_URL)
            .map_err(|err| format!("URL Google non valido: {err}"))?;
        url.query_pairs_mut().append_pair("pageSize", "100");
        if let Some(token) = next.as_deref() {
            url.query_pairs_mut().append_pair("pageToken", token);
        }
        let response = client
            .get(url)
            .header("x-goog-api-key", api_key)
            .send()
            .map_err(|err| format!("Connessione Google fallita: {err}"))?;
        let status = response.status();
        let body = response.text().unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "Google HTTP {}: {}",
                status.as_u16(),
                extract_api_error_message(&body)
            ));
        }
        let (page, token) = google_catalog_page(&body)?;
        models.extend(page);
        let Some(token) = token else {
            models.sort_unstable();
            models.dedup();
            return Ok(models);
        };
        if !seen_tokens.insert(token.clone()) {
            return Err("Paginazione Google non valida.".to_owned());
        }
        next = Some(token);
    }
    Err("Elenco Google troppo esteso; aggiungi il modello manualmente.".to_owned())
}

#[derive(Deserialize)]
struct GroqResponse {
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRequest {
    contents: Vec<GeminiContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<GeminiGenerationConfig>,
}

#[derive(Serialize)]
struct GeminiContent {
    parts: Vec<GeminiPart>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum GeminiPart {
    Text {
        text: String,
    },
    InlineData {
        #[serde(rename = "inlineData")]
        inline_data: GeminiInlineData,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiInlineData {
    mime_type: String,
    data: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiGenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_transcription_config: Option<GeminiAudioTranscriptionConfig>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiAudioTranscriptionConfig {
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    language_codes: Option<Vec<&'static str>>,
}

fn google_bcp47_language(language: &str) -> Option<&'static str> {
    match language.trim().to_ascii_lowercase().as_str() {
        "it" => Some("it-IT"),
        "en" => Some("en-US"),
        "es" => Some("es-ES"),
        "fr" => Some("fr-FR"),
        "de" => Some("de-DE"),
        "pt" => Some("pt-PT"),
        _ => None,
    }
}

fn build_google_payload(
    model: &str,
    mime: &str,
    encoded_audio: &str,
    language: &str,
) -> Result<Vec<u8>, ApiError> {
    let inline = GeminiPart::InlineData {
        inline_data: GeminiInlineData {
            mime_type: mime.to_owned(),
            data: encoded_audio.to_owned(),
        },
    };
    let request_json = if is_dedicated_google_transcribe(model) {
        // Dedicated STT model: send raw audio + audioTranscriptionConfig without prompt text.
        GeminiRequest {
            contents: vec![GeminiContent {
                parts: vec![inline],
            }],
            generation_config: Some(GeminiGenerationConfig {
                temperature: None,
                audio_transcription_config: Some(GeminiAudioTranscriptionConfig {
                    mode: if model == "gemini-3.5-transcribe" {
                        "SMART"
                    } else {
                        "VERBATIM"
                    },
                    language_codes: google_bcp47_language(language).map(|code| vec![code]),
                }),
            }),
        }
    } else {
        let prompt = build_google_prompt(language);
        let generation_config =
            (!model.starts_with("gemini-4-")).then_some(GeminiGenerationConfig {
                temperature: Some(0.0),
                audio_transcription_config: None,
            });
        GeminiRequest {
            contents: vec![GeminiContent {
                parts: vec![GeminiPart::Text { text: prompt }, inline],
            }],
            generation_config,
        }
    };
    serde_json::to_vec(&request_json)
        .map_err(|err| ApiError::fatal(format!("Serializzazione JSON Gemini fallita: {err}")))
}

fn build_google_prompt(language: &str) -> String {
    let trimmed = language.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        "Trascrivi fedelmente questo messaggio vocale WhatsApp. Restituisci esclusivamente la trascrizione, senza commenti, titoli o prefissi."
            .to_owned()
    } else {
        let lang_hint = match trimmed.to_ascii_lowercase().as_str() {
            "it" => "italiano (it)",
            "en" => "inglese (en)",
            "es" => "spagnolo (es)",
            "fr" => "francese (fr)",
            "de" => "tedesco (de)",
            "pt" => "portoghese (pt)",
            _ => trimmed,
        };
        format!(
            "Trascrivi fedelmente questo messaggio vocale WhatsApp. Lingua attesa: {lang_hint}. Restituisci esclusivamente la trascrizione, senza commenti, titoli o prefissi."
        )
    }
}

fn append_text_piece(joined: &mut String, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if !joined.is_empty() && !piece.starts_with(char::is_whitespace) {
        joined.push(' ');
    }
    joined.push_str(piece);
}

fn extract_gemini_raw_text(raw_body: &str) -> Result<Option<String>, ApiError> {
    let value: serde_json::Value = serde_json::from_str(raw_body)
        .map_err(|err| ApiError::fatal(format!("Risposta Gemini non valida: {err}")))?;
    let candidates = value
        .get("candidates")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            if let Some(reason) = value
                .get("promptFeedback")
                .and_then(|f| f.get("blockReason"))
                .and_then(|r| r.as_str())
            {
                ApiError::fatal(format!("Richiesta Gemini bloccata ({reason})."))
            } else {
                ApiError::fatal("Risposta Gemini priva di trascrizione (nessun candidato).")
            }
        })?;
    let Some(first) = candidates.first() else {
        return Err(ApiError::fatal(
            "Risposta Gemini priva di trascrizione (candidati vuoti).",
        ));
    };

    let mut joined = String::new();
    if let Some(parts) = first
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.as_array())
    {
        for part in parts {
            // Skip explicit reasoning blocks so thinking traces never leak into transcripts.
            if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
                continue;
            }
            if let Some(piece) = part.get("text").and_then(|t| t.as_str()) {
                append_text_piece(&mut joined, piece);
                continue;
            }
            // Dedicated ASR models can return structured audioTranscription objects.
            if let Some(transcribe) = part.get("audioTranscription") {
                if let Some(piece) = transcribe.get("text").and_then(|t| t.as_str()) {
                    append_text_piece(&mut joined, piece);
                } else if let Some(segments) = transcribe.get("segments").and_then(|s| s.as_array())
                {
                    for segment in segments {
                        if let Some(seg_text) = segment.get("text").and_then(|t| t.as_str()) {
                            append_text_piece(&mut joined, seg_text);
                        }
                    }
                }
            }
        }
    }

    if let Some(reason) = first.get("finishReason").and_then(|r| r.as_str())
        && !reason.eq_ignore_ascii_case("STOP")
    {
        return Err(ApiError::fatal(format!(
            "Trascrizione Gemini incompleta ({reason})."
        )));
    }
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed.to_owned()))
}

#[cfg(test)]
fn extract_gemini_text(raw_body: &str) -> Result<String, ApiError> {
    Ok(match extract_gemini_raw_text(raw_body)? {
        Some(text) => text,
        None => NO_SPEECH_TEXT.to_owned(),
    })
}

fn normalize_transcript_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        NO_SPEECH_TEXT.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn extract_api_error_message(raw_body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw_body)
        && let Some(message) = value
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
    {
        let trimmed = message.trim();
        if !trimmed.is_empty() {
            return trimmed.chars().take(180).collect();
        }
    }
    let snippet: String = raw_body.trim().chars().take(140).collect();
    if snippet.is_empty() {
        "nessun dettaglio".to_owned()
    } else {
        snippet
    }
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    raw.trim().parse::<u64>().ok()
}

pub fn sanitize_audio_mime(raw_mime: &str, path: &Path) -> String {
    let base = raw_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/opus" => "audio/ogg".to_owned(),
        "audio/x-wav" => "audio/wav".to_owned(),
        m if m.starts_with("audio/") => m.to_owned(),
        _ => match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("ogg") | Some("oga") | Some("opus") => "audio/ogg".to_owned(),
            Some("mp3") => "audio/mpeg".to_owned(),
            Some("m4a") | Some("mp4") => "audio/mp4".to_owned(),
            Some("wav") => "audio/wav".to_owned(),
            Some("webm") => "audio/webm".to_owned(),
            Some("aac") => "audio/aac".to_owned(),
            Some("flac") => "audio/flac".to_owned(),
            _ => "audio/ogg".to_owned(),
        },
    }
}

fn audio_filename(path: &Path, mime: &str) -> String {
    let ext = match mime {
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/wav" => "wav",
        "audio/webm" => "webm",
        "audio/aac" => "aac",
        "audio/flac" => "flac",
        _ => "ogg",
    };
    if let Some(stem) = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(32)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
    {
        format!("{stem}.{ext}")
    } else {
        format!("voice.{ext}")
    }
}

fn random_boundary() -> String {
    let mut bytes = [0u8; 16];
    let rng = SystemRandom::new();
    if rng.fill(&mut bytes).is_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        return format!("----ZapFastSttBoundary{nanos:032x}");
    }
    format!("----ZapFastSttBoundary{}", hex(&bytes))
}

pub fn build_groq_multipart_body(
    boundary: &str,
    audio_bytes: &[u8],
    filename: &str,
    mime: &str,
    model: &str,
    language: Option<&str>,
) -> Vec<u8> {
    let safe_filename = filename.replace(['"', '\r', '\n'], "_");
    let safe_mime = mime.replace(['"', '\r', '\n'], "");
    let mut body = Vec::with_capacity(audio_bytes.len() + 1024);

    push_multipart_file_header(&mut body, boundary, "file", &safe_filename, &safe_mime);
    body.extend_from_slice(audio_bytes);
    body.extend_from_slice(b"\r\n");

    push_multipart_text(&mut body, boundary, "model", model);
    push_multipart_text(&mut body, boundary, "temperature", "0");
    push_multipart_text(&mut body, boundary, "response_format", "json");
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        push_multipart_text(&mut body, boundary, "language", lang);
    }

    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    body
}

fn push_multipart_file_header(
    out: &mut Vec<u8>,
    boundary: &str,
    field: &str,
    filename: &str,
    mime: &str,
) {
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    out.extend_from_slice(field.as_bytes());
    out.extend_from_slice(b"\"; filename=\"");
    out.extend_from_slice(filename.as_bytes());
    out.extend_from_slice(b"\"\r\nContent-Type: ");
    out.extend_from_slice(mime.as_bytes());
    out.extend_from_slice(b"\r\n\r\n");
}

fn push_multipart_text(out: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b"\"\r\n\r\n");
    out.extend_from_slice(value.as_bytes());
    out.extend_from_slice(b"\r\n");
}

pub fn count_audio_messages(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|m| matches!(m.content, Content::Audio { .. }))
        .count()
}

pub fn ui_header_width(ui: &Ui, stt: &SttEngine, chat_id: &str, has_audio: bool) -> f32 {
    if !has_audio {
        return 0.0;
    }
    let bulk = stt.bulk();
    let pill_label = if bulk.active && bulk.chat_id == chat_id {
        format!("Stop ({}/{})", bulk.done, bulk.total)
    } else {
        "Trascrivi tutti".to_owned()
    };
    let pill = theme::soft_button_width(ui, &pill_label, true);
    let gear = 16.0 + theme::ICON_BUTTON_PAD;
    let gap = ui.spacing().item_spacing.x;
    pill + gear + gap * 2.0
}

pub fn ui_header_controls(
    ui: &mut Ui,
    stt: &SttEngine,
    chat_id: &str,
    has_audio: bool,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    if !has_audio {
        return;
    }
    let gear = theme::icon_button(
        ui,
        Icon::Settings,
        16.0,
        palette.secondary,
        palette.text,
        "Impostazioni trascrizione vocale",
    );
    if gear.clicked() {
        actions.push(Action::OpenSttSettings);
    }

    let bulk = stt.bulk();
    let is_this_chat = bulk.active && bulk.chat_id == chat_id;
    let label = if is_this_chat {
        format!("Stop ({}/{})", bulk.done, bulk.total)
    } else {
        "Trascrivi tutti".to_owned()
    };
    let pill = theme::soft_button(
        ui,
        palette,
        Some(if is_this_chat { Icon::X } else { Icon::Mic }),
        &label,
        is_this_chat,
    );
    if pill.clicked() {
        if is_this_chat {
            actions.push(Action::StopBulkTranscribe);
        } else {
            actions.push(Action::TranscribeAllVoices(chat_id.to_owned()));
        }
    }
}

pub fn ui_voice_bubble(
    ui: &mut Ui,
    stt: &SttEngine,
    palette: &Palette,
    chat_id: &ChatId,
    message: &Message,
    width: f32,
    actions: &mut Vec<Action>,
) {
    let state = stt.state(chat_id, &message.id);
    let box_width = width.clamp(160.0, TRANSCRIPT_MAX_WIDTH);
    let accent = palette.accent;
    let subtle_border = palette.outline;
    let card_bg = palette.surface.lerp_to_gamma(palette.surface_active, 0.25);

    ui.allocate_ui_with_layout(
        egui::vec2(box_width, 0.0),
        Layout::top_down(Align::Min),
        |ui| {
            ui.set_max_width(box_width);
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                match state {
                    TranscriptState::Idle => {
                        if theme::soft_button(ui, palette, Some(Icon::Mic), "Trascrivi", false)
                            .clicked()
                        {
                            actions.push(Action::TranscribeVoice {
                                chat: chat_id.clone(),
                                message: message.id.clone(),
                                force: false,
                            });
                        }
                    }
                    TranscriptState::WaitingDownload | TranscriptState::Pending => {
                        let status_label = if matches!(state, TranscriptState::WaitingDownload) {
                            "Scarico…"
                        } else {
                            "In corso…"
                        };
                        ui.add_enabled_ui(false, |ui| {
                            let _ = theme::soft_button(ui, palette, None, status_label, true);
                        });
                        theme::spinner(ui, 13.0, accent);
                    }
                    TranscriptState::Done(entry) => {
                        if theme::soft_button(ui, palette, Some(Icon::Refresh), "Riprova", false)
                            .clicked()
                        {
                            actions.push(Action::TranscribeVoice {
                                chat: chat_id.clone(),
                                message: message.id.clone(),
                                force: true,
                            });
                        }
                        let copied = stt.was_just_copied(chat_id, &message.id, ui.ctx());
                        let copy_label = if copied { "Copiato ✓" } else { "Copia" };
                        let copy_icon = if copied { Icon::Check } else { Icon::Copy };
                        if theme::soft_button(ui, palette, Some(copy_icon), copy_label, copied)
                            .clicked()
                        {
                            actions.push(Action::CopySttTranscript {
                                chat: chat_id.clone(),
                                message: message.id.clone(),
                                text: entry.text.clone(),
                            });
                        }
                        crate::bidi::label(
                            ui,
                            RichText::new(format!("{} · {}", entry.provider, entry.model))
                                .font(theme::regular(10.5))
                                .color(palette.secondary),
                        );
                    }
                    TranscriptState::Error(_) => {
                        if theme::soft_button(ui, palette, Some(Icon::Refresh), "Riprova", false)
                            .clicked()
                        {
                            actions.push(Action::TranscribeVoice {
                                chat: chat_id.clone(),
                                message: message.id.clone(),
                                force: true,
                            });
                        }
                    }
                }
            });

            match state {
                TranscriptState::Done(entry) => {
                    ui.add_space(4.0);
                    transcript_card(
                        ui,
                        palette,
                        card_bg,
                        subtle_border,
                        accent,
                        &entry.text,
                        false,
                    );
                }
                TranscriptState::Error(error) => {
                    ui.add_space(4.0);
                    transcript_card(
                        ui,
                        palette,
                        card_bg,
                        subtle_border,
                        palette.danger,
                        error,
                        true,
                    );
                }
                TranscriptState::Idle
                | TranscriptState::WaitingDownload
                | TranscriptState::Pending => {}
            }
        },
    );
}

fn transcript_card(
    ui: &mut Ui,
    palette: &Palette,
    bg: egui::Color32,
    border: egui::Color32,
    bar_color: egui::Color32,
    text: &str,
    is_error: bool,
) {
    let frame = egui::Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8));
    let response = frame.show(ui, |ui| {
        ui.set_min_width((ui.available_width() - 4.0).max(120.0));
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let color = if is_error {
                palette.danger
            } else {
                palette.text
            };
            let label = crate::bidi::label_widget(
                ui,
                RichText::new(text).font(theme::regular(13.0)).color(color),
                egui::TextWrapMode::Wrap,
            )
            .selectable(true)
            .sense(egui::Sense::click());
            ui.add(label);
        });
    });

    let rect = response.response.rect;
    let bar_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.top() + 2.0),
        egui::pos2(rect.left() + 3.0, rect.bottom() - 2.0),
    );
    ui.painter()
        .rect_filled(bar_rect, CornerRadius::same(2), bar_color);
}

pub fn ui_voice_context_menu(
    ui: &mut Ui,
    stt: &SttEngine,
    palette: &Palette,
    chat_id: &ChatId,
    message: &Message,
    actions: &mut Vec<Action>,
) {
    let state = stt.state(chat_id, &message.id);
    let busy = matches!(
        state,
        TranscriptState::Pending | TranscriptState::WaitingDownload
    );
    let label = match state {
        TranscriptState::Idle => "Trascrivi vocale",
        TranscriptState::Done(_) | TranscriptState::Error(_) => "Ritrascrivi vocale",
        TranscriptState::WaitingDownload | TranscriptState::Pending => "Trascrizione in corso…",
    };
    if widgets::menu_item_enabled(ui, palette, Some(Icon::Mic), label, !busy) {
        actions.push(Action::TranscribeVoice {
            chat: chat_id.clone(),
            message: message.id.clone(),
            force: !matches!(state, TranscriptState::Idle),
        });
        ui.close();
    }
    if let TranscriptState::Done(entry) = state
        && widgets::menu_item(ui, palette, Some(Icon::Copy), "Copia trascrizione")
    {
        actions.push(Action::CopySttTranscript {
            chat: chat_id.clone(),
            message: message.id.clone(),
            text: entry.text.clone(),
        });
        ui.close();
    }
}

pub fn ui_settings_keys_block(
    ui: &mut Ui,
    stt: &mut SttEngine,
    settings: &mut Settings,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    ui.spacing_mut().item_spacing.y = 10.0;

    key_editor_row(
        ui,
        palette,
        KeyEditorSpec {
            kind: KeyKind::Groq,
            title: "Chiave API Groq (gratuita su console.groq.com)",
            hint: "gsk_...",
        },
        KeyRowState {
            saved_key: &mut settings.stt_groq_api_key,
            draft_slot: &mut stt.settings_draft.groq,
            reveal: &mut stt.settings_draft.reveal_groq,
            test_state: &stt.groq_test,
        },
        actions,
    );

    ui.separator();

    key_editor_row(
        ui,
        palette,
        KeyEditorSpec {
            kind: KeyKind::Google,
            title: "Chiave API Google Gemini (fallback gratuito su aistudio.google.com)",
            hint: "AIza...",
        },
        KeyRowState {
            saved_key: &mut settings.stt_google_api_key,
            draft_slot: &mut stt.settings_draft.google,
            reveal: &mut stt.settings_draft.reveal_google,
            test_state: &stt.google_test,
        },
        actions,
    );

    ui.separator();

    let count = stt.cache_count();
    let cache_text = format!("Trascrizioni in cache: {count} / {CACHE_MAX_ENTRIES} (TTL 90 gg)");
    let mut draw_clear = |ui: &mut Ui| {
        ui.add_enabled_ui(count > 0, |ui| {
            if theme::soft_button(ui, palette, Some(Icon::X), "Svuota cache", false).clicked() {
                actions.push(Action::ClearSttCache);
            }
        });
    };
    if ui.available_width() >= 420.0 {
        ui.horizontal(|ui| {
            theme::paragraph(ui, cache_text, theme::regular(13.0), palette.secondary);
            ui.add_space(8.0);
            draw_clear(ui);
        });
    } else {
        theme::paragraph(ui, cache_text, theme::regular(13.0), palette.secondary);
        ui.add_space(4.0);
        draw_clear(ui);
    }
}

/// Model management stays local until the user explicitly refreshes the API catalog.
pub fn ui_google_models_block(
    ui: &mut Ui,
    stt: &mut SttEngine,
    settings: &mut Settings,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    theme::paragraph(
        ui,
        "Modelli Google · ordine di fallback",
        theme::medium(13.5),
        palette.text,
    );
    theme::paragraph(
        ui,
        "Auto segue questo ordine. Un modello primario scelto viene provato per primo.",
        theme::regular(12.0),
        palette.secondary,
    );

    let mut models = configured_google_models(&settings.stt_google_models);
    let preferred = normalize_google_model(&settings.stt_google_model);
    if preferred != AUTO_GOOGLE_MODEL && !models.contains(&preferred) {
        models.insert(0, preferred.clone());
        models.truncate(MAX_GOOGLE_MODELS);
    }
    let mut changed = false;
    let mut operation = None;
    for (index, model) in models.iter().enumerate() {
        ui.push_id(("stt-google-fallback", model), |ui| {
            ui.horizontal_wrapped(|ui| {
                crate::bidi::label(ui, format!("{}. {model}", index + 1));
                if ui.add_enabled(index > 0, egui::Button::new("↑")).clicked() {
                    operation = Some((index, 0));
                }
                if ui
                    .add_enabled(index + 1 < models.len(), egui::Button::new("↓"))
                    .clicked()
                {
                    operation = Some((index, 1));
                }
                if ui
                    .add_enabled(models.len() > 1, egui::Button::new("Rimuovi"))
                    .clicked()
                {
                    operation = Some((index, 2));
                }
            });
        });
    }
    if let Some((index, operation)) = operation {
        match operation {
            0 => models.swap(index, index - 1),
            1 => models.swap(index, index + 1),
            _ => {
                if models.remove(index) == preferred {
                    settings.stt_google_model = AUTO_GOOGLE_MODEL.to_owned();
                }
            }
        }
        changed = true;
    }

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        use crate::bidi::TextEditExt as _;
        let edit = ui.add(
            egui::TextEdit::singleline(&mut stt.google_model_draft)
                .id(Id::unique("stt-custom-google-model"))
                .bidi_hint_text(ui, "gemini-transcribe-…", egui::TextStyle::Body)
                .desired_width(220.0_f32.min(ui.available_width())),
        );
        theme::reveal_focus(&edit);
        let candidate = parse_google_model(&stt.google_model_draft);
        let can_add = models.len() < MAX_GOOGLE_MODELS
            && candidate
                .as_ref()
                .is_some_and(|model| !models.contains(model));
        let enter = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let add = ui
            .add_enabled(can_add, egui::Button::new("Aggiungi"))
            .clicked();
        if can_add
            && (add || enter)
            && let Some(candidate) = candidate
        {
            models.push(candidate);
            stt.google_model_draft.clear();
            changed = true;
        }
    });
    if !stt.google_model_draft.trim().is_empty() {
        match parse_google_model(&stt.google_model_draft) {
            None => {
                crate::bidi::label(
                    ui,
                    "ID Gemini non valido o modello Live/TTS non supportato.",
                );
            }
            Some(candidate) if models.contains(&candidate) => {
                crate::bidi::label(ui, "Modello già presente.");
            }
            Some(_) if models.len() >= MAX_GOOGLE_MODELS => {
                crate::bidi::label(ui, format!("Massimo {MAX_GOOGLE_MODELS} modelli."));
            }
            Some(_) => {}
        }
    }
    ui.horizontal_wrapped(|ui| {
        let busy = matches!(stt.google_test, KeyTestState::Testing);
        ui.add_enabled_ui(
            !busy && !settings.stt_google_api_key.trim().is_empty(),
            |ui| {
                if theme::soft_button(
                    ui,
                    palette,
                    Some(Icon::Refresh),
                    "Aggiorna elenco Google",
                    false,
                )
                .clicked()
                {
                    actions.push(Action::TestSttKey(KeyKind::Google));
                }
            },
        );
        if theme::soft_button(ui, palette, None, "Ripristina predefiniti", false).clicked() {
            models = default_google_models();
            settings.stt_google_model = AUTO_GOOGLE_MODEL.to_owned();
            changed = true;
        }
    });
    if !settings.stt_google_api_key.trim().is_empty() {
        match &stt.google_test {
            KeyTestState::Idle => {}
            KeyTestState::Testing => {
                ui.spinner();
            }
            KeyTestState::Ok(message) | KeyTestState::Err(message) => {
                theme::paragraph(ui, message, theme::regular(12.0), palette.secondary);
            }
        }
        if matches!(stt.google_test, KeyTestState::Ok(_)) {
            egui::ComboBox::from_id_salt("stt-google-catalog")
                .selected_text("Scegli dall'elenco Google")
                .width(220.0_f32.min(ui.available_width()))
                .show_ui(ui, |ui| {
                    for model in &stt.google_catalog {
                        if !models.contains(model) && ui.selectable_label(false, model).clicked() {
                            stt.google_model_draft = model.clone();
                        }
                    }
                });
            theme::paragraph(
                ui,
                "L'elenco indica disponibilità API, non garantisce il supporto audio. Aggiungi e prova su un vocale; sotto la trascrizione appare il modello realmente usato.",
                theme::regular(12.0),
                palette.secondary,
            );
        }
    }

    if changed {
        settings.stt_google_models = models;
        actions.push(Action::SettingsChanged);
    }
}

struct KeyEditorSpec<'a> {
    kind: KeyKind,
    title: &'a str,
    hint: &'a str,
}

struct KeyRowState<'a> {
    saved_key: &'a mut String,
    draft_slot: &'a mut Option<String>,
    reveal: &'a mut bool,
    test_state: &'a KeyTestState,
}

fn key_editor_row(
    ui: &mut Ui,
    palette: &Palette,
    spec: KeyEditorSpec<'_>,
    state: KeyRowState<'_>,
    actions: &mut Vec<Action>,
) {
    let KeyRowState {
        saved_key,
        draft_slot,
        reveal,
        test_state,
    } = state;
    if draft_slot.is_none() {
        *draft_slot = Some(saved_key.clone());
    }
    let Some(draft) = draft_slot.as_mut() else {
        return;
    };

    theme::paragraph(ui, spec.title, theme::medium(13.5), palette.text);

    ui.horizontal_wrapped(|ui| {
        let avail = ui.available_width();
        let input_width = if avail >= 420.0 {
            (avail - 250.0).max(160.0)
        } else {
            (avail - 16.0).clamp(80.0, 260.0)
        };
        use crate::bidi::TextEditExt as _;
        let edit = egui::TextEdit::singleline(draft)
            .id(Id::unique(("stt-key-input", spec.kind as u8)))
            .password(!*reveal)
            .bidi_hint_text(ui, spec.hint, egui::TextStyle::Body)
            .desired_width(input_width);
        let response = ui.add(edit);
        theme::reveal_focus(&response);
        if response.changed() {
            *saved_key = draft.trim().to_owned();
            actions.push(Action::SettingsChanged);
        }

        let eye_icon = if *reveal { Icon::EyeOff } else { Icon::Eye };
        let eye_tip = if *reveal {
            "Nascondi chiave"
        } else {
            "Mostra chiave"
        };
        if theme::icon_button(ui, eye_icon, 16.0, palette.secondary, palette.text, eye_tip)
            .clicked()
        {
            *reveal = !*reveal;
        }

        let testing = matches!(test_state, KeyTestState::Testing);
        ui.add_enabled_ui(!testing && !draft.trim().is_empty(), |ui| {
            if theme::pill_button(ui, palette, "Test", true).clicked() {
                *saved_key = draft.trim().to_owned();
                actions.push(Action::SettingsChanged);
                actions.push(Action::TestSttKey(spec.kind));
            }
        });

        ui.add_enabled_ui(!draft.is_empty() || !saved_key.is_empty(), |ui| {
            if theme::soft_button(ui, palette, Some(Icon::X), "Cancella", false).clicked() {
                draft.clear();
                saved_key.clear();
                actions.push(Action::ClearSttKey(spec.kind));
                actions.push(Action::SettingsChanged);
            }
        });
    });

    match test_state {
        KeyTestState::Idle => {}
        KeyTestState::Testing => {
            ui.horizontal(|ui| {
                theme::spinner(ui, 13.0, palette.accent);
                theme::paragraph(
                    ui,
                    "Verifica chiave in corso…",
                    theme::regular(12.0),
                    palette.secondary,
                );
            });
        }
        KeyTestState::Ok(msg) => {
            theme::paragraph(ui, msg, theme::regular(12.0), palette.accent);
        }
        KeyTestState::Err(err) => {
            theme::paragraph(ui, err, theme::regular(12.0), palette.danger);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groq_multipart_contains_expected_parts() {
        let body = build_groq_multipart_body(
            "TESTBOUNDARY",
            b"OggS\x00\x02",
            "voice.ogg",
            "audio/ogg",
            "whisper-large-v3-turbo",
            Some("it"),
        );
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("--TESTBOUNDARY\r\n"));
        assert!(text.contains("name=\"file\"; filename=\"voice.ogg\""));
        assert!(text.contains("Content-Type: audio/ogg"));
        assert!(text.contains("name=\"model\"\r\n\r\nwhisper-large-v3-turbo"));
        assert!(text.contains("name=\"temperature\"\r\n\r\n0"));
        assert!(text.contains("name=\"response_format\"\r\n\r\njson"));
        assert!(text.contains("name=\"language\"\r\n\r\nit"));
        assert!(text.ends_with("--TESTBOUNDARY--\r\n"));
    }

    #[test]
    fn groq_multipart_omits_language_when_none() {
        let body = build_groq_multipart_body(
            "B1",
            b"abc",
            "clip.m4a",
            "audio/mp4",
            "whisper-large-v3-turbo",
            None,
        );
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("name=\"language\""));
    }

    #[test]
    fn sanitize_mime_strips_codec_parameters() {
        assert_eq!(
            sanitize_audio_mime("audio/ogg; codecs=opus", Path::new("voice.ogg")),
            "audio/ogg"
        );
        assert_eq!(
            sanitize_audio_mime("audio/opus; charset=binary", Path::new("note.opus")),
            "audio/ogg"
        );
        assert_eq!(
            sanitize_audio_mime("application/octet-stream", Path::new("voice.m4a")),
            "audio/mp4"
        );
    }

    #[test]
    fn gemini_text_extracts_parts_and_handles_empty() {
        let ok_json =
            r#"{"candidates":[{"content":{"parts":[{"text":"Ciao"},{"text":"come stai?"}]}}]}"#;
        assert_eq!(extract_gemini_text(ok_json).unwrap(), "Ciao come stai?");

        let blank_json = r#"{"candidates":[{"content":{"parts":[{"text":"   "}]}}]}"#;
        assert_eq!(
            extract_gemini_text(blank_json).unwrap(),
            "(Nessun parlato rilevato)"
        );
        assert_eq!(extract_gemini_raw_text(blank_json).unwrap(), None);

        // Dedicated gemini-3.5-transcribe responses embed transcript under parts[*].audioTranscription.text.
        let transcribe_json = r#"{"candidates":[{"content":{"parts":[{"audioTranscription":{"text":"Ciao Davide, prova uno due tre."}}]},"finishReason":"STOP"}]}"#;
        assert_eq!(
            extract_gemini_text(transcribe_json).unwrap(),
            "Ciao Davide, prova uno due tre."
        );

        // Reasoning/thought parts must not be merged into the visible transcript.
        let thought_json = r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"internal chain"},{"text":"Testo finale."}]},"finishReason":"STOP"}]}"#;
        assert_eq!(extract_gemini_text(thought_json).unwrap(), "Testo finale.");
    }

    fn spawn_mock_gemini_server(
        responses: Vec<(u16, &'static str)>,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        thread::JoinHandle<()>,
    ) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_clone = seen_paths.clone();

        let handle = thread::spawn(move || {
            for (status_code, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                seen_clone.lock().unwrap().push(path);

                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((name, val)) = line.split_once(':')
                        && name.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = val.trim().parse().unwrap_or(0);
                    }
                }
                if content_len > 0 {
                    let mut discard = vec![0u8; content_len];
                    reader.read_exact(&mut discard).unwrap();
                }

                let reason = match status_code {
                    200 => "OK",
                    400 => "Bad Request",
                    404 => "Not Found",
                    _ => "Error",
                };
                let reply = format!(
                    "HTTP/1.1 {status_code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(reply.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        (format!("http://{addr}"), seen_paths, handle)
    }

    #[test]
    fn google_empty_response_falls_back_to_next_model() {
        let (base_url, seen_paths, handle) = spawn_mock_gemini_server(vec![
            (
                200,
                r#"{"candidates":[{"content":{"parts":[{}]},"finishReason":"STOP"}]}"#,
            ),
            (
                200,
                r#"{"candidates":[{"content":{"parts":[{"text":"Trascrizione di riserva."}]},"finishReason":"STOP"}]}"#,
            ),
        ]);
        let client = build_http_client(None, 5).unwrap();
        let config = SttConfig {
            groq_api_key: String::new(),
            google_api_key: "test-key".to_owned(),
            provider: SttProvider::Google,
            language: "it".to_owned(),
            model: DEFAULT_GROQ_MODEL.to_owned(),
            google_model: AUTO_GOOGLE_MODEL.to_owned(),
            google_models: default_google_models(),
            debug: false,
            proxy: Ok(None),
        };

        let result =
            transcribe_google_with_base_url(&base_url, &client, b"OggSfake", "audio/ogg", &config)
                .unwrap();
        handle.join().unwrap();

        assert_eq!(result.text, "Trascrizione di riserva.");
        assert_eq!(result.model, "gemini-3.5-transcribe");
        let paths = seen_paths.lock().unwrap();
        assert_eq!(
            paths.as_slice(),
            &[
                "/gemini-transcribe-1:generateContent",
                "/gemini-3.5-transcribe:generateContent",
            ]
        );
    }

    #[test]
    fn google_model_order_and_ladder_formatting() {
        assert_eq!(
            google_model_order("auto", &[]),
            vec![
                "gemini-transcribe-1",
                "gemini-3.5-transcribe",
                "gemini-3.5-flash-lite",
                "gemini-3.1-flash-lite",
                "gemini-4-hydrogen",
            ]
        );
        assert_eq!(
            google_model_order("gemini-3.1-flash-lite", &[]),
            vec![
                "gemini-3.1-flash-lite",
                "gemini-transcribe-1",
                "gemini-3.5-transcribe",
                "gemini-3.5-flash-lite",
                "gemini-4-hydrogen",
            ]
        );
        assert!(
            format_google_ladder("gemini-3.5-flash-lite", &[])
                .starts_with("1. gemini-3.5-flash-lite → 2. gemini-transcribe-1")
        );
        assert!(is_placeholder_transcript(NO_SPEECH_TEXT));
        assert!(!is_placeholder_transcript("Ciao"));
    }

    #[test]
    fn google_custom_primary_model_runs_first() {
        let (base_url, seen_paths, handle) = spawn_mock_gemini_server(vec![(
            200,
            r#"{"candidates":[{"content":{"parts":[{"text":"Prima Flash Lite."}]},"finishReason":"STOP"}]}"#,
        )]);
        let client = build_http_client(None, 5).unwrap();
        let config = SttConfig {
            groq_api_key: String::new(),
            google_api_key: "test-key".to_owned(),
            provider: SttProvider::Google,
            language: "it".to_owned(),
            model: DEFAULT_GROQ_MODEL.to_owned(),
            google_model: "gemini-3.5-flash-lite".to_owned(),
            google_models: default_google_models(),
            debug: false,
            proxy: Ok(None),
        };

        let result =
            transcribe_google_with_base_url(&base_url, &client, b"OggSfake", "audio/ogg", &config)
                .unwrap();
        handle.join().unwrap();

        assert_eq!(result.model, "gemini-3.5-flash-lite");
        assert_eq!(result.text, "Prima Flash Lite.");
        assert_eq!(
            seen_paths.lock().unwrap().as_slice(),
            &["/gemini-3.5-flash-lite:generateContent"]
        );
    }

    #[test]
    fn prune_entries_enforces_ttl_and_max_count() {
        let now = 10_000_000;
        let mut entries = vec![
            (
                "expired".to_owned(),
                CachedTranscript {
                    text: "old".to_owned(),
                    provider: "Groq".to_owned(),
                    model: "m".to_owned(),
                    language: "it".to_owned(),
                    updated_at_secs: now - CACHE_MAX_AGE_SECS - 1,
                },
            ),
            (
                "older".to_owned(),
                CachedTranscript {
                    text: "1".to_owned(),
                    provider: "Groq".to_owned(),
                    model: "m".to_owned(),
                    language: "it".to_owned(),
                    updated_at_secs: now - 50,
                },
            ),
            (
                "newest".to_owned(),
                CachedTranscript {
                    text: "2".to_owned(),
                    provider: "Groq".to_owned(),
                    model: "m".to_owned(),
                    language: "it".to_owned(),
                    updated_at_secs: now - 10,
                },
            ),
        ];
        prune_entries(&mut entries, 1, CACHE_MAX_AGE_SECS, now);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "newest");
    }

    #[test]
    fn google_models_priority_order_and_payloads() {
        assert_eq!(
            GOOGLE_MODELS,
            &[
                "gemini-transcribe-1",
                "gemini-3.5-transcribe",
                "gemini-3.5-flash-lite",
                "gemini-3.1-flash-lite",
                "gemini-4-hydrogen",
            ]
        );

        let transcribe_json: serde_json::Value = serde_json::from_slice(
            &build_google_payload("gemini-3.5-transcribe", "audio/ogg", "AQID", "it").unwrap(),
        )
        .unwrap();
        assert_eq!(
            transcribe_json["contents"][0]["parts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            transcribe_json["contents"][0]["parts"][0]["inlineData"]["mimeType"],
            "audio/ogg"
        );
        assert_eq!(
            transcribe_json["generationConfig"]["audioTranscriptionConfig"]["mode"],
            "SMART"
        );
        assert_eq!(
            transcribe_json["generationConfig"]["audioTranscriptionConfig"]["languageCodes"][0],
            "it-IT"
        );

        let lite_json: serde_json::Value = serde_json::from_slice(
            &build_google_payload("gemini-3.5-flash-lite", "audio/ogg", "AQID", "auto").unwrap(),
        )
        .unwrap();
        assert_eq!(
            lite_json["contents"][0]["parts"].as_array().unwrap().len(),
            2
        );
        assert_eq!(lite_json["generationConfig"]["temperature"], 0.0);

        let hydrogen_json: serde_json::Value = serde_json::from_slice(
            &build_google_payload("gemini-4-hydrogen", "audio/ogg", "AQID", "it").unwrap(),
        )
        .unwrap();
        assert!(hydrogen_json.get("generationConfig").is_none());
    }

    #[test]
    fn custom_google_models_are_normalized_deduplicated_and_ordered() {
        let configured = vec![
            "models/gemini-transcribe-2".to_owned(),
            "gemini-transcribe-2".to_owned(),
            "gemini-transcribe-live-1".to_owned(),
            "gemini-3.5-flash-lite".to_owned(),
            "https://example.com/model".to_owned(),
        ];
        assert_eq!(
            google_model_order("auto", &configured),
            vec!["gemini-transcribe-2", "gemini-3.5-flash-lite"]
        );
        assert_eq!(
            google_model_order("models/gemini-3.5-flash-lite", &configured),
            vec!["gemini-3.5-flash-lite", "gemini-transcribe-2"]
        );
        assert!(parse_google_model("gemini-transcribe-1?key=x").is_none());
        assert!(parse_google_model("gemini-4-flash-tts").is_none());
        assert_eq!(
            configured_google_models(&["invalid".to_owned()]),
            default_google_models()
        );
    }

    #[test]
    fn google_catalog_filters_non_generate_content_and_streaming_models() {
        let body = r#"{"models":[{"name":"models/gemini-transcribe-1","supportedGenerationMethods":["generateContent"]},{"name":"models/gemini-transcribe-live-1","supportedGenerationMethods":["generateContent"]},{"name":"models/gemini-4-flash","supportedGenerationMethods":["generateContent"]},{"name":"models/gemini-4-other","supportedGenerationMethods":["embedContent"]}],"nextPageToken":"next"}"#;
        let (models, next) = google_catalog_page(body).unwrap();
        assert_eq!(models, vec!["gemini-transcribe-1", "gemini-4-flash"]);
        assert_eq!(next.as_deref(), Some("next"));
        assert!(google_catalog_page("{}").is_err());
    }

    #[test]
    fn new_google_transcribe_models_use_audio_only_verbatim_payload() {
        for model in [
            "gemini-transcribe-1",
            "gemini-transcribe-2",
            "gemini-4-transcribe",
        ] {
            let payload: serde_json::Value = serde_json::from_slice(
                &build_google_payload(model, "audio/ogg", "AQID", "it").unwrap(),
            )
            .unwrap();
            assert_eq!(payload["contents"][0]["parts"].as_array().unwrap().len(), 1);
            assert_eq!(
                payload["contents"][0]["parts"][0]["inlineData"]["mimeType"],
                "audio/ogg"
            );
            assert_eq!(
                payload["generationConfig"]["audioTranscriptionConfig"]["mode"],
                "VERBATIM"
            );
            assert_eq!(
                payload["generationConfig"]["audioTranscriptionConfig"]["languageCodes"][0],
                "it-IT"
            );
        }
    }

    #[test]
    fn google_transcribe_one_response_and_incomplete_result() {
        let raw = r#"{"candidates":[{"content":{"parts":[{"audioTranscription":{"text":"Ciao Davide."}}]},"finishReason":"STOP"}]}"#;
        assert_eq!(extract_gemini_text(raw).unwrap(), "Ciao Davide.");
        let partial = r#"{"candidates":[{"content":{"parts":[{"text":"Parziale"}]},"finishReason":"MAX_TOKENS"}]}"#;
        assert!(extract_gemini_raw_text(partial).is_err());
    }

    #[test]
    fn provider_parsing_handles_all_variants() {
        assert_eq!(SttProvider::from_str_lossy("auto"), SttProvider::Auto);
        assert_eq!(SttProvider::from_str_lossy("Groq"), SttProvider::Groq);
        assert_eq!(SttProvider::from_str_lossy("gemini"), SttProvider::Google);
        assert_eq!(SttProvider::from_str_lossy("unknown"), SttProvider::Auto);
    }
}
