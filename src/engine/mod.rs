mod lsp;
mod status;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::config::{ConfigIssue, FimProvider, PluginConfig};
use crate::context::ContextEngine;
use crate::document::{parse_changes, DocumentState, DocumentStore};
use crate::fim::{FimClient, FimError, FimRequest, FimResponse, SessionStats};
use crate::i18n::UiLocale;
use crate::postprocess::{
    advance_position, clean_completion, clean_final_completion, normalize_lf, ActiveGhost,
    CompletionCache, GhostAdvance, DEFAULT_MAX_GHOST_BYTES, DEFAULT_MAX_GHOST_LINES,
};
use crate::rpc::{Position, RpcSender};
use crate::{log_debug, log_warn};

use lsp::{LspLookupBatch, LspServerLookup};

const STATUS_ID: &str = "ghost-tab";
const MIN_GHOST_PROTOCOL_REVISION: u64 = 47;
/// Maximum age for an unanswered JSON-RPC request before it is evicted from `pending_rpc`.
const PENDING_RPC_TTL: Duration = Duration::from_secs(10);
/// Cooldown after transient API/network errors before auto-triggers retry.
const TRANSIENT_ERROR_COOLDOWN: Duration = Duration::from_secs(15);
/// Minimum interval between opportunistic `winc/getSecret` re-checks while missing/auth-failed.
const API_KEY_RECHECK_COOLDOWN: Duration = Duration::from_secs(2);
/// Background poll interval and bounded tick count so filling `apiKey` in Settings updates the
/// status bar automatically even when Winc does not emit `winc/settingsChanged` for secrets.
const API_KEY_POLL_INTERVAL: Duration = Duration::from_secs(5);
const API_KEY_POLL_MAX_TICKS: u8 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerPacing {
    Fast,
    Normal,
    SuppressForLsp,
}

#[derive(Debug, Clone)]
struct CursorState {
    document: u64,
    revision: u64,
    position: Position,
    has_selection: bool,
    multi_cursor: bool,
}

#[derive(Debug, Clone)]
struct PendingTrigger {
    document: u64,
    revision: u64,
    position: Position,
    manual: bool,
    deadline: Instant,
}

#[derive(Debug)]
struct PendingRpcEntry {
    sent_at: Instant,
    request: PendingRpcRequest,
}

#[derive(Debug)]
enum PendingRpcRequest {
    GetApiKey {
        provider: FimProvider,
        notify_if_still_missing: bool,
        retry_trigger: Option<PendingTrigger>,
    },
    ResyncEditor,
    LspServers {
        document: u64,
    },
    LspDefinition {
        batch_id: u64,
    },
    LspHover {
        symbol: String,
    },
}

#[derive(Debug, Clone)]
struct ErrorState {
    label: &'static str,
    detail: String,
    backoff: ErrorBackoff,
}

#[derive(Debug, Clone)]
enum ErrorBackoff {
    /// Auth / billing failure: suppress auto-triggers until settings change or manual retry.
    UntilReset,
    /// Rate limit / network hiccup: pause auto-triggers until this instant.
    CooldownUntil(Instant),
}

/// Events produced by background FIM streaming tasks and consumed by [`Engine`].
pub enum WorkerEvent {
    Partial {
        seq: u64,
        document: u64,
        revision: u64,
        position: Position,
        suffix: String,
        single_line: bool,
        raw: String,
    },
    Done {
        seq: u64,
        document: u64,
        revision: u64,
        position: Position,
        suffix: String,
        single_line: bool,
        cache_key: u64,
        result: Result<FimResponse, FimError>,
    },
}

/// Core plugin state machine coordinating Winc JSON-RPC notifications, LSP prefetching,
/// cross-file context retrieval, debounced FIM streaming, and ghost-text lifecycle.
pub struct Engine {
    rpc: RpcSender,
    fim: FimClient,
    config: PluginConfig,
    locale: UiLocale,
    runtime_paused: bool,
    should_exit: bool,
    ghost_supported: bool,
    max_ghost_bytes: usize,
    max_ghost_lines: usize,
    secret_api_key: Option<String>,
    api_key_loaded: bool,
    last_api_key_check: Option<Instant>,
    api_key_poll_deadline: Option<Instant>,
    api_key_poll_remaining: u8,
    next_rpc_id: u64,
    pending_rpc: HashMap<u64, PendingRpcEntry>,
    docs: DocumentStore,
    lsp_servers: HashMap<u64, LspServerLookup>,
    next_lsp_batch_id: u64,
    lsp_batches: HashMap<u64, LspLookupBatch>,
    last_lsp_query: Option<(u64, String, Position)>,
    context: ContextEngine,
    cursor: Option<CursorState>,
    active_ghost: Option<ActiveGhost>,
    pending_trigger: Option<PendingTrigger>,
    awaiting_selection_for: Option<(u64, u64)>,
    in_flight_seq: u64,
    in_flight_task: Option<JoinHandle<()>>,
    worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    cache: CompletionCache,
    stats: SessionStats,
    last_error: Option<ErrorState>,
    last_status: Option<(String, String)>,
}

impl Engine {
    /// Creates a new [`Engine`] wired to the JSON-RPC sender, HTTP FIM client, and worker channel.
    pub fn new(
        rpc: RpcSender,
        fim: FimClient,
        worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    ) -> Self {
        Self {
            rpc,
            fim,
            config: PluginConfig::default(),
            locale: UiLocale::En,
            runtime_paused: false,
            should_exit: false,
            ghost_supported: false,
            max_ghost_bytes: DEFAULT_MAX_GHOST_BYTES,
            max_ghost_lines: DEFAULT_MAX_GHOST_LINES,
            secret_api_key: None,
            api_key_loaded: false,
            last_api_key_check: None,
            api_key_poll_deadline: None,
            api_key_poll_remaining: 0,
            next_rpc_id: 1,
            pending_rpc: HashMap::new(),
            docs: DocumentStore::default(),
            lsp_servers: HashMap::new(),
            next_lsp_batch_id: 1,
            lsp_batches: HashMap::new(),
            last_lsp_query: None,
            context: ContextEngine::default(),
            cursor: None,
            active_ghost: None,
            pending_trigger: None,
            awaiting_selection_for: None,
            in_flight_seq: 0,
            in_flight_task: None,
            worker_tx,
            cache: CompletionCache::new(64),
            stats: SessionStats::default(),
            last_error: None,
            last_status: None,
        }
    }

    /// Returns `true` once a `winc/exit` notification has requested graceful shutdown.
    pub fn should_exit(&self) -> bool {
        self.should_exit
    }

    /// Returns the deadline of the currently scheduled debounced trigger, if any.
    pub fn next_trigger_deadline(&self) -> Option<Instant> {
        self.pending_trigger.as_ref().map(|t| t.deadline)
    }

    /// Returns the earliest deadline that requires waking the event loop (debounced completion
    /// trigger or bounded API key secret refresh).
    pub fn next_wake_deadline(&self) -> Option<Instant> {
        match (self.next_trigger_deadline(), self.api_key_poll_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Handles timer wakeups from [`Engine::next_wake_deadline`].
    pub fn on_timer_tick(&mut self) {
        let now = Instant::now();
        if self
            .pending_trigger
            .as_ref()
            .is_some_and(|t| t.deadline <= now)
        {
            self.fire_pending_trigger();
        }
        if self.api_key_poll_deadline.is_some_and(|d| d <= now) {
            self.api_key_poll_deadline = None;
            if self.needs_api_key_watch() && self.api_key_poll_remaining > 0 {
                self.api_key_poll_remaining -= 1;
                if !self.has_pending_api_key_query() {
                    self.request_api_key(false, None);
                }
                if self.api_key_poll_remaining > 0 {
                    self.api_key_poll_deadline = Some(now + API_KEY_POLL_INTERVAL);
                }
            } else {
                self.api_key_poll_remaining = 0;
            }
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        id
    }

    fn insert_pending_rpc(&mut self, id: u64, request: PendingRpcRequest) {
        self.pending_rpc.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                request,
            },
        );
    }

    /// Removes unanswered JSON-RPC entries older than `PENDING_RPC_TTL` so a stalled
    /// server cannot permanently exhaust the in-flight RPC budget.
    fn evict_stale_pending_rpc(&mut self) {
        let now = Instant::now();
        self.pending_rpc
            .retain(|_, entry| now.duration_since(entry.sent_at) < PENDING_RPC_TTL);
        self.lsp_batches
            .retain(|_, batch| now.duration_since(batch.sent_at) < PENDING_RPC_TTL);
    }

    fn effective_api_key(&self) -> Option<String> {
        // Ollama never uses or transmits an API key.
        self.config.provider.api_key_secret_key()?;
        let key = self.secret_api_key.as_deref()?.trim();
        (!key.is_empty()).then(|| key.to_owned())
    }

    fn is_auto_enabled(&self) -> bool {
        !self.runtime_paused
    }

    pub(super) fn sync_ignore_rules(&mut self, force: bool) -> bool {
        if self.context.refresh_ignore_rules(force) {
            self.cache.clear();
            true
        } else {
            false
        }
    }

    fn is_doc_sensitive(&mut self, doc_id: u64) -> bool {
        self.sync_ignore_rules(false);
        let Some(path) = self.docs.get(doc_id).and_then(|d| d.path.clone()) else {
            return false;
        };
        self.context.is_path_sensitive(&path)
    }

    pub(super) fn prune_expired_error(&mut self) {
        if matches!(
            self.last_error,
            Some(ErrorState {
                backoff: ErrorBackoff::CooldownUntil(until),
                ..
            }) if Instant::now() >= until
        ) {
            self.last_error = None;
        }
    }

    fn is_auto_backed_off(&mut self) -> bool {
        self.prune_expired_error();
        let Some(ref err) = self.last_error else {
            return false;
        };
        match err.backoff {
            ErrorBackoff::UntilReset => true,
            ErrorBackoff::CooldownUntil(until) => Instant::now() < until,
        }
    }

    /// Aborts any active FIM streaming request and advances the sequence counter so stale
    /// worker events are discarded.
    pub fn cancel_in_flight(&mut self) {
        self.in_flight_seq += 1;
        if let Some(handle) = self.in_flight_task.take() {
            handle.abort();
        }
    }

    fn clear_ghost(&mut self, notify_editor: bool) {
        if let Some(ghost) = self.active_ghost.take() {
            if notify_editor {
                if let Some(doc) = self.docs.get(ghost.document) {
                    self.rpc
                        .set_ghost_text(doc.id, doc.revision, ghost.position, "");
                }
            }
        }
    }

    fn has_pending_api_key_query(&self) -> bool {
        let active = self.config.provider;
        self.pending_rpc.values().any(|entry| {
            matches!(
                entry.request,
                PendingRpcRequest::GetApiKey { provider, .. } if provider == active
            )
        })
    }

    fn needs_api_key_watch(&self) -> bool {
        if !self.ghost_supported || !self.is_auto_enabled() {
            return false;
        }
        if self.config.provider.api_key_secret_key().is_none() {
            return false;
        }
        let missing_required_key =
            self.config.provider.requires_api_key() && self.effective_api_key().is_none();
        let auth_or_billing_error = matches!(
            self.last_error,
            Some(ErrorState {
                backoff: ErrorBackoff::UntilReset,
                ..
            })
        );
        missing_required_key || auth_or_billing_error
    }

    fn arm_api_key_poll(&mut self) {
        if self.needs_api_key_watch() {
            self.api_key_poll_remaining = API_KEY_POLL_MAX_TICKS;
            self.api_key_poll_deadline = Some(Instant::now() + API_KEY_POLL_INTERVAL);
        } else {
            self.api_key_poll_remaining = 0;
            self.api_key_poll_deadline = None;
        }
    }

    fn maybe_refresh_api_key(&mut self) {
        if !self.needs_api_key_watch() || self.has_pending_api_key_query() {
            return;
        }
        if self
            .last_api_key_check
            .is_some_and(|t| t.elapsed() < API_KEY_RECHECK_COOLDOWN)
        {
            return;
        }
        self.request_api_key(false, None);
    }

    fn request_api_key(
        &mut self,
        notify_if_still_missing: bool,
        retry_trigger: Option<PendingTrigger>,
    ) {
        let Some(secret_key) = self.config.provider.api_key_secret_key() else {
            // Ollama never reads or transmits an API key.
            self.secret_api_key = None;
            self.api_key_loaded = true;
            self.api_key_poll_deadline = None;
            self.api_key_poll_remaining = 0;
            return;
        };
        self.last_api_key_check = Some(Instant::now());
        let id = self.alloc_id();
        self.insert_pending_rpc(
            id,
            PendingRpcRequest::GetApiKey {
                provider: self.config.provider,
                notify_if_still_missing,
                retry_trigger,
            },
        );
        self.rpc.get_secret(id, secret_key);
    }

    fn request_resync_editor(&mut self) {
        let id = self.alloc_id();
        self.insert_pending_rpc(id, PendingRpcRequest::ResyncEditor);
        self.rpc.get_editor(id, true);
    }

    /// Dispatches an inbound JSON-RPC notification or response message from Winc.
    pub fn handle_message(&mut self, msg: Value) {
        self.evict_stale_pending_rpc();
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            self.handle_notification(method, &params);
        } else if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            self.handle_response(id, &msg);
        }
    }

    fn handle_response(&mut self, id: u64, msg: &Value) {
        let Some(entry) = self.pending_rpc.remove(&id) else {
            return;
        };
        match entry.request {
            PendingRpcRequest::GetApiKey {
                provider,
                notify_if_still_missing,
                retry_trigger,
            } => self.on_api_key_response(provider, msg, notify_if_still_missing, retry_trigger),
            PendingRpcRequest::ResyncEditor => {
                if let Some(result) = msg.get("result").filter(|r| r.is_object()) {
                    self.docs.open_from_params(result);
                }
            }
            PendingRpcRequest::LspServers { document } => {
                self.on_lsp_servers_response(document, msg);
            }
            PendingRpcRequest::LspDefinition { batch_id } => {
                self.on_lsp_definition_response(batch_id, msg);
            }
            PendingRpcRequest::LspHover { symbol } => {
                self.on_lsp_hover_response(symbol, msg);
            }
        }
    }

    fn on_api_key_response(
        &mut self,
        provider: FimProvider,
        msg: &Value,
        notify_if_still_missing: bool,
        retry_trigger: Option<PendingTrigger>,
    ) {
        // Ignore stale replies from a previously active provider so credentials never cross providers.
        if provider != self.config.provider {
            return;
        }
        let first_load = !self.api_key_loaded;
        let old_key = self.effective_api_key();
        self.api_key_loaded = true;
        self.secret_api_key = msg
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let new_key = self.effective_api_key();

        let key_changed = new_key != old_key;
        if key_changed && new_key.is_some() {
            self.last_error = None;
            self.api_key_poll_deadline = None;
            self.api_key_poll_remaining = 0;
        } else if first_load && new_key.is_none() && self.needs_api_key_watch() {
            self.arm_api_key_poll();
        }

        let key_src = if new_key.is_some() {
            "keychain"
        } else if !self.config.provider.requires_api_key() {
            "not-required"
        } else {
            "missing"
        };
        if first_load || key_changed {
            log_debug!(
                "apiKey ({}) loaded: {key_src}",
                self.config.provider.as_str()
            );
        }
        self.update_status();

        if new_key.is_some() || !self.config.provider.requires_api_key() {
            if let Some(mut trigger) = retry_trigger {
                trigger.deadline = Instant::now();
                self.pending_trigger = Some(trigger);
                self.fire_pending_trigger();
            }
        } else if notify_if_still_missing && self.config.provider.requires_api_key() {
            let notice = self.locale.notice_config_issue(
                ConfigIssue::MissingApiKey,
                self.config.provider.display_name(),
            );
            self.rpc.show_notice(&notice);
        }
    }

    fn handle_notification(&mut self, method: &str, params: &Value) {
        match method {
            "winc/initialize" => self.on_initialize(params),
            "winc/workspaceChanged" | "winc/foldersChanged" => self.on_workspace_changed(params),
            "winc/settingsChanged" => self.on_settings_changed(params),
            "winc/secretChanged" | "winc/secretsChanged" => {
                self.last_error = None;
                self.request_api_key(false, None);
            }
            "winc/documentOpened" => self.on_document_opened(params),
            "winc/documentChanged" => self.on_document_changed(params),
            "winc/documentClosed" => self.on_document_closed(params),
            "winc/selectionChanged" => self.on_selection_changed(params),
            "winc/ghostTextAccepted" => self.on_ghost_accepted(),
            "winc/ghostTextDismissed" => self.on_ghost_dismissed(params),
            "winc/action" => self.on_action(params),
            "winc/statusClicked" => self.on_status_clicked(params),
            "winc/exit" => {
                self.cancel_in_flight();
                self.should_exit = true;
            }
            _ => {}
        }
    }

    fn on_initialize(&mut self, params: &Value) {
        if let Some(locale_tag) = params.get("locale").and_then(Value::as_str) {
            self.locale = UiLocale::from_tag(locale_tag);
        }
        if let Some(settings) = params.get("settings") {
            self.config = PluginConfig::from_settings(settings);
        }

        let workspace_root = extract_workspace_root(params);
        self.context.set_workspace_root(workspace_root.clone());

        let caps = params.get("capabilities");
        let revision = caps
            .and_then(|c| c.get("revision"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let has_ghost_method = caps
            .and_then(|c| c.get("notifications"))
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("winc/setGhostText")));

        self.ghost_supported = revision >= MIN_GHOST_PROTOCOL_REVISION || has_ghost_method;

        if let Some(limits) = caps.and_then(|c| c.get("limits")) {
            if let Some(b) = limits.get("ghostBytes").and_then(Value::as_u64) {
                self.max_ghost_bytes = (b as usize).clamp(512, DEFAULT_MAX_GHOST_BYTES);
            }
            if let Some(l) = limits.get("ghostLines").and_then(Value::as_u64) {
                self.max_ghost_lines = (l as usize).clamp(1, DEFAULT_MAX_GHOST_LINES);
            }
        }

        log_debug!(
            "initialized: protocol_rev={revision} ghost={} provider={} model={} has_root={}",
            self.ghost_supported,
            self.config.provider.as_str(),
            self.config.effective_model().unwrap_or("<unset>"),
            workspace_root.is_some(),
        );

        self.rpc.watch_selection(true);
        self.request_api_key(false, None);
        self.update_status();

        if !self.ghost_supported {
            self.rpc.show_notice(self.locale.status_upgrade_tooltip());
        }
    }

    fn on_workspace_changed(&mut self, params: &Value) {
        let root = extract_workspace_root(params);
        self.context.set_workspace_root(root);
        self.cache.clear();
        self.update_status();
    }

    fn on_settings_changed(&mut self, params: &Value) {
        if let Some(settings) = params.get("settings") {
            let new_cfg = PluginConfig::from_settings(settings);
            let provider_changed = new_cfg.provider != self.config.provider;
            let provider_or_model_changed = provider_changed
                || new_cfg.effective_model() != self.config.effective_model()
                || new_cfg.base_url != self.config.base_url;
            if provider_or_model_changed || new_cfg.context_size != self.config.context_size {
                self.cache.clear();
                self.context.bump_epoch();
            }
            if provider_or_model_changed {
                self.stats.reset();
                self.cancel_in_flight();
            }
            if provider_changed {
                // Immediately drop the previous provider's secret so it can never be sent
                // to a newly selected provider before the new secret finishes loading.
                self.secret_api_key = None;
                self.api_key_loaded = new_cfg.provider.api_key_secret_key().is_none();
                self.api_key_poll_deadline = None;
                self.api_key_poll_remaining = 0;
                self.pending_trigger = None;
            }
            self.config = new_cfg;
        }
        self.last_error = None;
        self.request_api_key(false, None);
        self.arm_api_key_poll();
        self.update_status();
    }

    fn on_document_opened(&mut self, params: &Value) {
        if let Some(id) = self.docs.open_from_params(params) {
            self.context.bump_epoch();
            if !self.is_doc_sensitive(id) {
                self.request_lsp_servers(id);
            }
            if let Some(doc) = self.docs.get(id) {
                log_debug!(
                    "document opened: id={} rev={} lang={} chars={}",
                    doc.id,
                    doc.revision,
                    doc.language,
                    doc.rope.len_chars()
                );
            }
            self.update_status();
            self.maybe_refresh_api_key();
        }
    }

    fn on_document_closed(&mut self, params: &Value) {
        let Some(doc_id) = params.get("document").and_then(Value::as_u64) else {
            return;
        };
        self.docs.close(doc_id);
        self.lsp_servers.remove(&doc_id);
        self.context.bump_epoch();
        if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| g.document == doc_id)
        {
            self.active_ghost = None;
        }
        if self
            .pending_trigger
            .as_ref()
            .is_some_and(|p| p.document == doc_id)
        {
            self.pending_trigger = None;
        }
        if self.cursor.as_ref().is_some_and(|c| c.document == doc_id) {
            self.cursor = None;
            self.cancel_in_flight();
            self.update_status();
            self.maybe_refresh_api_key();
        }
    }

    fn on_document_changed(&mut self, params: &Value) {
        let Some(doc_id) = params.get("document").and_then(Value::as_u64) else {
            return;
        };
        let Some(revision) = params.get("revision").and_then(Value::as_u64) else {
            return;
        };

        let mut single_insert: Option<(Position, String)> = None;
        let mut inserted_any = false;
        let mut synced = false;

        if let Some(doc) = self.docs.get_mut(doc_id) {
            if let Some(full_text) = params.get("text").and_then(Value::as_str) {
                doc.apply_full_text(revision, full_text);
                inserted_any = !full_text.is_empty();
                synced = true;
            } else if let Some(changes_val) = params.get("changes") {
                if let Some(changes) = parse_changes(changes_val) {
                    inserted_any = changes.iter().any(|c| !c.text.is_empty());
                    if changes.len() == 1
                        && changes[0].start == changes[0].end
                        && !changes[0].text.is_empty()
                    {
                        single_insert = Some((changes[0].start, changes[0].text.clone()));
                    }
                    let base = params.get("baseRevision").and_then(Value::as_u64);
                    synced = doc.apply_changes(revision, base, &changes);
                }
            }
        }

        if !synced {
            self.active_ghost = None;
            self.cancel_in_flight();
            self.request_resync_editor();
            return;
        }

        if self.sync_ignore_rules(false) {
            self.update_status();
        }

        let single_insert_info = single_insert.map(|(insert_pos, inserted)| {
            let normalized = normalize_lf(&inserted);
            let new_pos = advance_position(insert_pos, &normalized);
            let pacing = self.classify_trigger_pacing(doc_id, new_pos, &normalized);
            (insert_pos, inserted, new_pos, pacing)
        });

        // Keep prefix-eating in lockstep with Winc's native Document::follow_ghost,
        // except when yielding to an active LSP completion point (where any leftover ghost
        // text must be cleared so it does not steal Tab from the LSP popup).
        if let Some((insert_pos, ref inserted, new_pos, pacing)) = single_insert_info {
            if pacing == TriggerPacing::SuppressForLsp {
                if self
                    .active_ghost
                    .as_ref()
                    .is_some_and(|g| g.document == doc_id)
                {
                    self.active_ghost = None;
                    self.rpc.set_ghost_text(doc_id, revision, new_pos, "");
                }
            } else if let Some(ghost) = self.active_ghost.as_ref() {
                match ghost.follow_single_insert(doc_id, revision, insert_pos, inserted) {
                    GhostAdvance::MatchedRemaining(next_ghost) => {
                        let next_pos = next_ghost.position;
                        self.active_ghost = Some(next_ghost);
                        self.cursor = Some(CursorState {
                            document: doc_id,
                            revision,
                            position: next_pos,
                            has_selection: false,
                            multi_cursor: false,
                        });
                        self.pending_trigger = None;
                        return;
                    }
                    GhostAdvance::Completed | GhostAdvance::Mismatch => {
                        self.active_ghost = None;
                    }
                }
            }
        } else if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| g.document == doc_id)
        {
            self.active_ghost = None;
        }

        self.cancel_in_flight();

        if let Some((_, _, new_pos, pacing)) = single_insert_info {
            self.cursor = Some(CursorState {
                document: doc_id,
                revision,
                position: new_pos,
                has_selection: false,
                multi_cursor: false,
            });
            self.awaiting_selection_for = None;
            self.maybe_refresh_api_key();
            self.schedule_trigger(doc_id, revision, new_pos, false, pacing);
        } else if inserted_any {
            self.pending_trigger = None;
            self.awaiting_selection_for = Some((doc_id, revision));
        } else {
            // Pure deletion (e.g. Backspace/Delete): clear pending auto-trigger so we don't
            // immediately re-suggest code the user just deleted.
            self.pending_trigger = None;
            self.awaiting_selection_for = None;
        }
    }

    fn on_selection_changed(&mut self, params: &Value) {
        if params.get("document").is_none_or(Value::is_null) {
            self.cursor = None;
            self.pending_trigger = None;
            self.awaiting_selection_for = None;
            self.active_ghost = None;
            self.cancel_in_flight();
            self.update_status();
            return;
        }
        let Some(doc_id) = params.get("document").and_then(Value::as_u64) else {
            return;
        };
        let Some(revision) = params.get("revision").and_then(Value::as_u64) else {
            return;
        };
        let Some(selections) = params.get("selections").and_then(Value::as_array) else {
            return;
        };
        let Some(primary) = selections.first() else {
            return;
        };
        let Some(start) = primary.get("start").and_then(Position::from_json) else {
            return;
        };
        let Some(end) = primary.get("end").and_then(Position::from_json) else {
            return;
        };
        let reversed = primary
            .get("reversed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let head = if reversed { start } else { end };
        let has_selection = start != end;
        let multi_cursor = selections.len() > 1;

        let new_cursor = CursorState {
            document: doc_id,
            revision,
            position: head,
            has_selection,
            multi_cursor,
        };

        let doc_switched = self
            .cursor
            .as_ref()
            .is_none_or(|prev| prev.document != doc_id);
        let same_spot = self.cursor.as_ref().is_some_and(|prev| {
            prev.document == new_cursor.document
                && prev.revision == new_cursor.revision
                && prev.position == new_cursor.position
                && prev.has_selection == new_cursor.has_selection
                && prev.multi_cursor == new_cursor.multi_cursor
        });
        self.cursor = Some(new_cursor);

        if doc_switched {
            self.update_status();
        }
        self.maybe_refresh_api_key();

        if self.awaiting_selection_for == Some((doc_id, revision)) {
            self.awaiting_selection_for = None;
            if !has_selection && !multi_cursor {
                self.schedule_trigger(doc_id, revision, head, false, TriggerPacing::Normal);
            }
            return;
        }

        if let Some(ref mut pending) = self.pending_trigger {
            if pending.document == doc_id && pending.revision == revision {
                if has_selection || multi_cursor {
                    self.pending_trigger = None;
                } else {
                    pending.position = head;
                }
            }
        }

        if same_spot {
            return;
        }

        if let Some(ref ghost) = self.active_ghost {
            if ghost.document != doc_id
                || ghost.revision != revision
                || ghost.position != head
                || has_selection
                || multi_cursor
            {
                self.active_ghost = None;
                self.cancel_in_flight();
                self.pending_trigger = None;
            }
        }
    }

    fn on_ghost_accepted(&mut self) {
        self.active_ghost = None;
        self.pending_trigger = None;
        self.awaiting_selection_for = None;
        self.cancel_in_flight();
        self.last_error = None;
        self.update_status();
    }

    fn on_ghost_dismissed(&mut self, params: &Value) {
        let doc_id = params.get("document").and_then(Value::as_u64);
        if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| doc_id.is_none_or(|id| id == g.document))
        {
            self.active_ghost = None;
        }
        let reason = params.get("reason").and_then(Value::as_str).unwrap_or("");
        if reason == "escape" {
            self.pending_trigger = None;
            self.cancel_in_flight();
        }
    }

    fn on_action(&mut self, params: &Value) {
        let Some(action) = params.get("action").and_then(Value::as_str) else {
            return;
        };
        match action {
            "trigger" => {
                if let Some(c) = self.cursor.clone() {
                    if !c.has_selection && !c.multi_cursor {
                        self.last_error = None;
                        self.schedule_trigger(
                            c.document,
                            c.revision,
                            c.position,
                            true,
                            TriggerPacing::Fast,
                        );
                    }
                }
            }
            "toggle" => self.toggle_paused(),
            _ => {}
        }
    }

    fn toggle_paused(&mut self) {
        self.runtime_paused = !self.runtime_paused;
        if !self.is_auto_enabled() {
            self.pending_trigger = None;
            self.cancel_in_flight();
            self.clear_ghost(true);
        }
        self.update_status();
    }

    fn has_attached_lsp(&self, document: u64) -> bool {
        matches!(
            self.lsp_servers.get(&document),
            Some(LspServerLookup::Attached(_))
        )
    }

    fn classify_trigger_pacing(
        &self,
        document: u64,
        position: Position,
        inserted: &str,
    ) -> TriggerPacing {
        if is_fast_trigger(inserted) {
            return TriggerPacing::Fast;
        }
        if self.has_attached_lsp(document)
            && self
                .docs
                .get(document)
                .is_some_and(|doc| is_lsp_yield_trigger(doc, position, inserted))
        {
            return TriggerPacing::SuppressForLsp;
        }
        TriggerPacing::Normal
    }

    fn schedule_trigger(
        &mut self,
        document: u64,
        revision: u64,
        position: Position,
        manual: bool,
        pacing: TriggerPacing,
    ) {
        if !self.ghost_supported {
            return;
        }
        if !manual && !self.is_auto_enabled() {
            return;
        }
        if self.is_doc_sensitive(document) {
            self.pending_trigger = None;
            if manual {
                self.rpc.show_notice(self.locale.notice_protected_file());
            }
            self.update_status();
            return;
        }
        if !manual && self.is_auto_backed_off() {
            return;
        }
        let Some(doc) = self.docs.get(document) else {
            return;
        };
        if doc.read_only || doc.desynced {
            return;
        }
        if !manual && self.config.is_language_disabled(&doc.language) {
            return;
        }
        if !manual && pacing == TriggerPacing::SuppressForLsp {
            self.pending_trigger = None;
            log_debug!(
                "auto-trigger suppressed (lsp): doc={} rev={} pos={}:{}",
                document,
                revision,
                position.line,
                position.column,
            );
            self.prefetch_lsp_context(document, revision, position);
            return;
        }
        let delay_ms = if manual {
            0
        } else {
            match pacing {
                TriggerPacing::Fast => (self.config.debounce_ms * 3 / 4).max(120),
                TriggerPacing::Normal | TriggerPacing::SuppressForLsp => self.config.debounce_ms,
            }
        };
        self.pending_trigger = Some(PendingTrigger {
            document,
            revision,
            position,
            manual,
            deadline: Instant::now() + Duration::from_millis(delay_ms),
        });

        // Overlap LSP typeDefinition / definition lookup with the typing debounce window
        // so precise cross-file type definitions arrive with zero extra latency.
        self.prefetch_lsp_context(document, revision, position);
    }

    /// Fires the currently pending debounced trigger if the cursor, document revision,
    /// sensitivity policy, and provider configuration are all valid.
    pub fn fire_pending_trigger(&mut self) {
        self.evict_stale_pending_rpc();
        let Some(trigger) = self.pending_trigger.take() else {
            return;
        };
        if self.is_doc_sensitive(trigger.document) {
            if trigger.manual {
                self.rpc.show_notice(self.locale.notice_protected_file());
            }
            self.update_status();
            return;
        }
        if !trigger.manual && self.is_auto_backed_off() {
            return;
        }
        let Some(doc) = self.docs.get(trigger.document).cloned() else {
            return;
        };
        if doc.revision != trigger.revision || doc.read_only || doc.desynced {
            return;
        }
        if let Some(ref c) = self.cursor {
            if c.document != trigger.document
                || c.position != trigger.position
                || c.has_selection
                || c.multi_cursor
            {
                return;
            }
        }

        if self.config.provider.api_key_secret_key().is_some()
            && !self.api_key_loaded
            && self.config.config_issue(true).is_none()
        {
            if !self.has_pending_api_key_query() {
                self.request_api_key(trigger.manual, Some(trigger));
            }
            self.update_status();
            return;
        }

        let api_key = self.effective_api_key().unwrap_or_default();
        if let Some(issue) = self.config.config_issue(!api_key.is_empty()) {
            if issue == ConfigIssue::MissingApiKey {
                // Re-query keychain in case the user filled in the provider's API key after startup
                // (Winc may not emit `winc/settingsChanged` when only a secret is saved).
                self.arm_api_key_poll();
                if !self.has_pending_api_key_query() {
                    self.request_api_key(trigger.manual, Some(trigger));
                }
                self.update_status();
                return;
            }
            if trigger.manual {
                let notice = self
                    .locale
                    .notice_config_issue(issue, self.config.provider.display_name());
                self.rpc.show_notice(&notice);
            }
            self.update_status();
            return;
        }
        let (Some(base_url), Some(model_name)) = (
            self.config.effective_base_url().map(ToOwned::to_owned),
            self.config.effective_model().map(ToOwned::to_owned),
        ) else {
            self.update_status();
            return;
        };

        let Some(ctx) = doc.extract_fim_context(
            trigger.position,
            self.config.prefix_chars(),
            self.config.suffix_chars(),
            self.config.multiline,
        ) else {
            return;
        };

        if !trigger.manual && ctx.prefix.trim().is_empty() && ctx.suffix.trim().is_empty() {
            return;
        }

        // Prepend KV-cache-pinned cross-file context.
        let cross_budget = self.config.cross_file_chars();
        let cross_header = if cross_budget >= 128 {
            self.context.build_pinned_header(
                &doc,
                trigger.position,
                &self.docs,
                cross_budget,
                trigger.manual,
            )
        } else {
            String::new()
        };

        let full_prompt = if cross_header.is_empty() {
            ctx.prefix.clone()
        } else {
            let mut combined = String::with_capacity(cross_header.len() + ctx.prefix.len());
            combined.push_str(&cross_header);
            combined.push_str(&ctx.prefix);
            combined
        };

        let cache_key = CompletionCache::make_key(
            self.config.provider.as_str(),
            &base_url,
            &model_name,
            &cross_header,
            &ctx.prefix,
            &ctx.suffix,
            ctx.single_line,
        );
        if !trigger.manual {
            if let Some(cached) = self.cache.get(cache_key) {
                self.stats.cache_served_local += 1;
                self.publish_ghost(trigger.document, trigger.revision, trigger.position, cached);
                self.update_status();
                return;
            }
        }

        self.cancel_in_flight();
        let seq = self.in_flight_seq;
        let fim_req = FimRequest {
            provider: self.config.provider,
            base_url,
            api_key,
            model: model_name,
            prompt: full_prompt,
            suffix: ctx.suffix.clone(),
            max_tokens: self.config.max_tokens(),
            single_line: ctx.single_line,
            max_bytes: self.max_ghost_bytes,
            max_lines: self.max_ghost_lines,
        };

        self.last_error = None;
        self.update_status();
        log_debug!(
            "req #{seq}: doc={} rev={} pos={}:{} model={} single_line={} xfile_bytes={} prompt_bytes={} suffix_bytes={}",
            trigger.document,
            trigger.revision,
            trigger.position.line,
            trigger.position.column,
            fim_req.model,
            fim_req.single_line,
            cross_header.len(),
            fim_req.prompt.len(),
            fim_req.suffix.len(),
        );

        let client = self.fim.clone();
        let worker_tx = self.worker_tx.clone();
        let suffix_for_done = ctx.suffix;
        let single_line = ctx.single_line;

        let handle = tokio::spawn(async move {
            let result = client
                .complete_streaming(&fim_req, |partial| {
                    let _ = worker_tx.send(WorkerEvent::Partial {
                        seq,
                        document: trigger.document,
                        revision: trigger.revision,
                        position: trigger.position,
                        suffix: fim_req.suffix.clone(),
                        single_line,
                        raw: partial.to_owned(),
                    });
                })
                .await;

            let _ = worker_tx.send(WorkerEvent::Done {
                seq,
                document: trigger.document,
                revision: trigger.revision,
                position: trigger.position,
                suffix: suffix_for_done,
                single_line,
                cache_key,
                result,
            });
        });

        self.in_flight_task = Some(handle);
    }

    /// Applies a partial or final completion event emitted by the background FIM task.
    pub fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Partial {
                seq,
                document,
                revision,
                position,
                suffix,
                single_line,
                raw,
            } => {
                if seq != self.in_flight_seq {
                    return;
                }
                if !self.is_cursor_still_at(document, revision, position) {
                    return;
                }
                if let Some(cleaned) = clean_completion(
                    &raw,
                    &suffix,
                    single_line,
                    self.max_ghost_bytes,
                    self.max_ghost_lines,
                ) {
                    self.publish_ghost(document, revision, position, cleaned);
                }
            }
            WorkerEvent::Done {
                seq,
                document,
                revision,
                position,
                suffix,
                single_line,
                cache_key,
                result,
            } => {
                if seq != self.in_flight_seq {
                    return;
                }
                self.in_flight_task = None;

                match result {
                    Ok(resp) => {
                        if let Some(ref u) = resp.usage {
                            self.stats.record(u);
                            log_debug!(
                                "usage #{seq}: prompt={} (hit={} miss={}) out={} ttft={}ms total={}ms",
                                u.prompt_tokens,
                                u.cache_hit_tokens,
                                u.cache_miss_tokens,
                                u.completion_tokens,
                                resp.ttft_ms.unwrap_or(resp.total_ms),
                                resp.total_ms,
                            );
                        } else {
                            self.stats.requests += 1;
                        }
                        self.last_error = None;
                        self.update_status();
                        if let Some(cleaned) = clean_final_completion(
                            &resp.text,
                            &suffix,
                            single_line,
                            self.max_ghost_bytes,
                            self.max_ghost_lines,
                        ) {
                            log_debug!(
                                "done #{seq}: ghost {} bytes ({} lines) in {}ms",
                                cleaned.len(),
                                cleaned.split('\n').count(),
                                resp.total_ms,
                            );
                            self.cache.insert(cache_key, cleaned.clone());
                            if self.is_cursor_still_at(document, revision, position) {
                                self.publish_ghost(document, revision, position, cleaned);
                            }
                        } else {
                            log_debug!("done #{seq}: empty completion");
                            // Clear any stale partial ghost emitted before final cleanup/truncation.
                            if self.active_ghost.as_ref().is_some_and(|g| {
                                g.document == document
                                    && g.revision == revision
                                    && g.position == position
                            }) {
                                self.clear_ghost(true);
                            }
                        }
                    }
                    Err(err) => {
                        let detail = err.detail();
                        log_warn!("error #{seq} ({}): {detail}", err.short_label());
                        let arm_key_watch = matches!(
                            err,
                            FimError::Unauthorized(_) | FimError::HttpStatus(402, _)
                        );
                        let backoff = if arm_key_watch {
                            ErrorBackoff::UntilReset
                        } else {
                            ErrorBackoff::CooldownUntil(Instant::now() + TRANSIENT_ERROR_COOLDOWN)
                        };
                        self.last_error = Some(ErrorState {
                            label: self.locale.error_label(&err),
                            detail,
                            backoff,
                        });
                        if arm_key_watch {
                            self.arm_api_key_poll();
                        }
                        self.update_status();
                    }
                }
            }
        }
    }

    fn is_cursor_still_at(&self, document: u64, revision: u64, position: Position) -> bool {
        let Some(doc) = self.docs.get(document) else {
            return false;
        };
        if doc.revision != revision || doc.read_only {
            return false;
        }
        self.cursor.as_ref().is_none_or(|c| {
            c.document == document && c.position == position && !c.has_selection && !c.multi_cursor
        })
    }

    fn publish_ghost(&mut self, document: u64, revision: u64, position: Position, text: String) {
        if self.active_ghost.as_ref().is_some_and(|g| {
            g.document == document
                && g.revision == revision
                && g.position == position
                && g.text == text
        }) {
            return;
        }
        self.active_ghost = Some(ActiveGhost {
            document,
            revision,
            position,
            text: text.clone(),
        });
        self.rpc.set_ghost_text(document, revision, position, &text);
    }
}

fn is_fast_trigger(inserted: &str) -> bool {
    inserted.ends_with('\n')
        || inserted.ends_with('(')
        || inserted.ends_with('{')
        || inserted.ends_with('=')
        || inserted.ends_with(',')
        || matches!(inserted, "{}" | "()")
}

fn is_lsp_yield_trigger(doc: &DocumentState, position: Position, inserted: &str) -> bool {
    if inserted.ends_with('.') || inserted.ends_with(':') || inserted.ends_with("->") {
        return true;
    }
    if inserted.ends_with('>') && line_prefix_ends_with(doc, position, "->") {
        return true;
    }
    let mut chars = inserted.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if c.is_alphanumeric() || c == '_')
}

fn line_prefix_ends_with(doc: &DocumentState, position: Position, suffix: &str) -> bool {
    let suffix_chars = suffix.chars().count();
    let Some(cursor) = doc.position_to_char(position) else {
        return false;
    };
    let line_idx = position.line.saturating_sub(1);
    if line_idx >= doc.rope.len_lines() {
        return false;
    }
    let line_start = doc.rope.line_to_char(line_idx);
    if cursor < line_start + suffix_chars {
        return false;
    }
    doc.rope
        .slice(cursor - suffix_chars..cursor)
        .chars()
        .eq(suffix.chars())
}

fn extract_workspace_root(params: &Value) -> Option<PathBuf> {
    if let Some(ws) = params.get("workspace") {
        if let Some(s) = ws.as_str().filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(s));
        }
        if let Some(s) = ws
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(s));
        }
    }
    if let Some(folders) = params.get("folders").and_then(Value::as_array) {
        if let Some(first) = folders.first() {
            if let Some(s) = first.as_str().filter(|s| !s.is_empty()) {
                return Some(PathBuf::from(s));
            }
            if let Some(s) = first
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}
