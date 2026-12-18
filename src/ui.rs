use gitbot::{
    gitlab::{ResourceKind, Todo},
    store::{Detail, Draft, Workspace},
    workflow::{Action, App, MetadataEdit},
};
use gtk::{gdk, gio, glib, pango, prelude::*};
use regex::Regex;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
    sync::{LazyLock, mpsc},
    thread,
    time::{Duration, Instant},
};

const APP_ID: &str = "io.gitbot.Desktop";
const OPENCODE_DEFAULT_LABEL: &str = "OpenCode default";
const POLL_INTERVAL_SECS: u32 = 60;
const EVENT_DRAIN_MS: u64 = 80;
const MAX_BACKOFF_SHIFT: u32 = 4;

const CSS: &str = r#"
.sidebar-header {
    font-weight: 700;
    font-size: 13px;
}
.section-title {
    font-weight: 700;
    font-size: 13px;
}
.issue-title {
    font-weight: 700;
    font-size: 16px;
}
.dim-caption {
    opacity: 0.72;
    font-size: 12px;
}
.badge-error {
    color: #c01c28;
    font-weight: 700;
    font-size: 11px;
}
.badge-busy {
    color: #1c71d8;
    font-weight: 700;
    font-size: 11px;
}
.badge-paused {
    opacity: 0.65;
    font-size: 11px;
}
.badge-action {
    font-weight: 700;
    font-size: 11px;
}
.error-banner {
    background-color: rgba(192, 28, 40, 0.12);
    border: 1px solid rgba(192, 28, 40, 0.45);
    border-radius: 6px;
    padding: 8px 10px;
}
.status-banner {
    background-color: rgba(28, 113, 216, 0.10);
    border: 1px solid rgba(28, 113, 216, 0.35);
    border-radius: 6px;
    padding: 8px 10px;
}
.disclosure-banner {
    background-color: rgba(229, 165, 10, 0.14);
    border: 1px solid rgba(229, 165, 10, 0.55);
    border-radius: 6px;
    padding: 10px 12px;
}
.draft-view {
    font-family: monospace;
}
"#;

static MENTIONS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\w./-])@([A-Za-z0-9_.-]+)").expect("valid mention regex"));

type AccountKey = (String, u64);
type TargetKey = (u64, ResourceKind, u64);
type AccountTargetKey = (AccountKey, TargetKey);

enum UiEvent {
    WorkspacesLoaded {
        result: Result<Vec<Workspace>, String>,
        selected_model: String,
        initial_sync: bool,
    },
    InboxLoaded {
        account_key: AccountKey,
        result: Result<Vec<Todo>, String>,
    },
    DetailLoaded {
        request_id: u64,
        account_key: AccountKey,
        workspace_id: i64,
        todo_id: u64,
        target_key: TargetKey,
        result: Result<Option<Detail>, String>,
    },
    ModelsLoaded {
        request_id: u64,
        workspace_id: i64,
        result: Result<Vec<String>, String>,
    },
    PollDiscovered {
        account_key: AccountKey,
        workspace_id: i64,
        workspace_name: String,
        new: Vec<Todo>,
        notify: bool,
        inbox: Option<Vec<Todo>>,
    },
    PollFinished {
        account_key: AccountKey,
        poll_error: Option<String>,
        auto_error: Option<String>,
        inbox: Option<Vec<Todo>>,
        updated_todo_ids: Vec<u64>,
        updated_targets: HashSet<TargetKey>,
    },
    ItemActionFinished {
        account_key: AccountKey,
        target_key: TargetKey,
        result: Result<(), String>,
        detail: Result<Option<Detail>, String>,
    },
    AcceptFinished {
        account_key: AccountKey,
        target_key: TargetKey,
        result: Result<(), String>,
        detail: Result<Option<Detail>, String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DetailControls {
    can_read: bool,
    can_summary: bool,
    can_source: bool,
    can_draft: bool,
    can_export: bool,
    can_retry_labels: bool,
    draft_inputs_enabled: bool,
    can_accept: bool,
}

enum ManualPollPlan {
    Start(Workspace),
    Paused,
    AlreadyPolling,
}

struct PollFinishedOutcome {
    is_selected_account: bool,
    detail_to_refresh: Option<(Workspace, Todo, u64)>,
}

struct ActionFinishedOutcome {
    is_selected_account: bool,
    matches_selected_target: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum ModelCatalogStatus {
    #[default]
    Idle,
    Loading,
    Loaded,
    Error(String),
}

struct ManualActionPlan {
    workspace: Workspace,
    todo: Todo,
    action: Action,
    selected_model: Option<String>,
    needs_disclosure: bool,
}

struct WorkspaceFormInput {
    name: String,
    base: String,
    enabled: bool,
    auto_read: bool,
    auto_summary: bool,
    auto_source: bool,
    auto_draft: bool,
    ai_acknowledged: bool,
    remote: String,
    branch_raw: String,
    export_dir: String,
    endpoint: String,
}

#[derive(Default)]
struct AppState {
    workspaces: Vec<Workspace>,
    selected_workspace: Option<i64>,
    inboxes: HashMap<AccountKey, Vec<Todo>>,
    selected_todo: Option<(i64, Todo)>,
    current_detail: Option<Detail>,
    detail_loading: bool,
    detail_request_id: u64,
    model_request_id: u64,
    model_catalog_status: ModelCatalogStatus,
    available_models: Vec<String>,
    selected_model: String,
    polling_accounts: HashMap<AccountKey, i64>,
    busy_actions: HashMap<AccountTargetKey, String>,
    account_errors: HashMap<AccountKey, String>,
    poll_errors: HashMap<AccountKey, String>,
    backoff_until: HashMap<AccountKey, Instant>,
    consecutive_poll_failures: HashMap<AccountKey, u32>,
    ai_disclosed_workspaces: HashSet<i64>,
    deleting_profiles: HashSet<i64>,
}

impl AppState {
    fn account_profiles(&self, profile: &Workspace) -> impl Iterator<Item = &Workspace> {
        let base = profile.base.clone();
        let account_id = profile.account_id;
        self.workspaces
            .iter()
            .filter(move |w| w.base == base && w.account_id == account_id)
    }

    fn poll_profile(&self, profile: &Workspace) -> Option<&Workspace> {
        self.account_profiles(profile)
            .filter(|w| w.enabled)
            .min_by_key(|w| (w.project != 0, w.id))
    }

    fn account_is_polling(&self, profile: &Workspace) -> bool {
        self.polling_accounts
            .contains_key(&workspace_account_key(profile))
    }

    fn selected_workspace_cloned(&self) -> Option<Workspace> {
        let id = self.selected_workspace?;
        self.workspaces.iter().find(|w| w.id == id).cloned()
    }

    fn selected_account_key(&self) -> Option<AccountKey> {
        self.selected_workspace_cloned()
            .as_ref()
            .map(workspace_account_key)
    }

    fn selected_target_key(&self) -> Option<AccountTargetKey> {
        let (ws_id, todo) = self.selected_todo.as_ref()?;
        let ws = self.workspace_by_id(*ws_id)?;
        Some((workspace_account_key(&ws), todo_target_key(todo)))
    }

    fn workspace_by_id(&self, id: i64) -> Option<Workspace> {
        self.workspaces.iter().find(|w| w.id == id).cloned()
    }

    fn account_error(&self, profile: &Workspace) -> Option<&str> {
        let key = workspace_account_key(profile);
        self.account_errors
            .get(&key)
            .or_else(|| self.poll_errors.get(&key))
            .map(String::as_str)
    }

    fn inbox_for(&self, profile: &Workspace) -> Option<&Vec<Todo>> {
        self.inboxes.get(&workspace_account_key(profile))
    }

    fn inbox_count_for(&self, profile: &Workspace) -> Option<usize> {
        self.inbox_for(profile).map(Vec::len)
    }

    fn is_target_busy(&self, account: &AccountKey, target: TargetKey) -> bool {
        self.busy_actions
            .keys()
            .any(|(acct, tgt)| acct == account && *tgt == target)
    }

    fn is_account_busy(&self, account: &AccountKey) -> bool {
        self.polling_accounts.contains_key(account)
            || self.busy_actions.keys().any(|(acct, _)| acct == account)
    }

    fn is_workspace_busy(&self, workspace_id: i64) -> bool {
        self.deleting_profiles.contains(&workspace_id)
            || self
                .workspace_by_id(workspace_id)
                .is_some_and(|w| self.is_account_busy(&workspace_account_key(&w)))
    }

    fn is_selected_target_busy(&self) -> bool {
        self.selected_target_key()
            .is_some_and(|(account, target)| self.is_target_busy(&account, target))
    }

    fn detail_controls(&self) -> DetailControls {
        if self.selected_todo.is_none() || self.detail_loading {
            return DetailControls {
                can_read: false,
                can_summary: false,
                can_source: false,
                can_draft: false,
                can_export: false,
                can_retry_labels: false,
                draft_inputs_enabled: false,
                can_accept: false,
            };
        }
        let can_act = !self.is_selected_target_busy();
        let has_detail = self.current_detail.is_some();
        let labels_pending = self
            .current_detail
            .as_ref()
            .is_some_and(Detail::labels_pending);
        let draft_editable = self
            .current_detail
            .as_ref()
            .is_some_and(Detail::draft_editable);
        DetailControls {
            can_read: can_act,
            can_summary: can_act,
            can_source: can_act
                && self
                    .selected_workspace_cloned()
                    .is_some_and(|ws| !ws.remote.trim().is_empty()),
            can_draft: can_act,
            can_export: can_act && has_detail,
            can_retry_labels: can_act && labels_pending,
            draft_inputs_enabled: can_act && draft_editable,
            can_accept: can_act && draft_editable,
        }
    }

    fn bump_detail_request_id(&mut self) -> u64 {
        self.detail_request_id = self.detail_request_id.wrapping_add(1);
        self.detail_request_id
    }

    fn bump_model_request_id(&mut self) -> u64 {
        self.model_request_id = self.model_request_id.wrapping_add(1);
        self.model_request_id
    }

    fn reset_model_catalog(&mut self) {
        self.bump_model_request_id();
        self.model_catalog_status = ModelCatalogStatus::Idle;
        self.available_models.clear();
    }

    fn begin_models_load(&mut self) -> Option<(Workspace, u64)> {
        let ws = self.selected_workspace_cloned()?;
        let (todo_ws_id, _) = self.selected_todo.as_ref()?;
        if *todo_ws_id != ws.id {
            return None;
        }
        self.model_catalog_status = ModelCatalogStatus::Loading;
        let request_id = self.bump_model_request_id();
        Some((ws, request_id))
    }

    fn apply_models_loaded(
        &mut self,
        request_id: u64,
        workspace_id: i64,
        result: Result<Vec<String>, String>,
    ) -> bool {
        if request_id != self.model_request_id {
            return false;
        }
        let matches_selection = self.selected_workspace == Some(workspace_id)
            && self
                .selected_todo
                .as_ref()
                .is_some_and(|(ws_id, _)| *ws_id == workspace_id);
        if !matches_selection {
            return false;
        }
        match result {
            Ok(models) => {
                self.available_models = normalize_model_ids(models);
                if !self.selected_model.is_empty()
                    && !self.available_models.contains(&self.selected_model)
                {
                    self.selected_model.clear();
                }
                self.model_catalog_status = ModelCatalogStatus::Loaded;
            }
            Err(err) => {
                self.available_models.clear();
                self.model_catalog_status = ModelCatalogStatus::Error(err);
            }
        }
        true
    }

    fn model_picker_items(&self) -> Vec<String> {
        let mut items = Vec::with_capacity(self.available_models.len() + 1);
        items.push(OPENCODE_DEFAULT_LABEL.to_owned());
        items.extend(self.available_models.iter().cloned());
        items
    }

    fn selected_model_index(&self) -> u32 {
        if self.selected_model.is_empty() {
            return 0;
        }
        self.available_models
            .iter()
            .position(|m| m == &self.selected_model)
            .map_or(0, |idx| (idx + 1) as u32)
    }

    fn select_model_by_index(&mut self, idx: u32) -> bool {
        let next = if idx == 0 {
            String::new()
        } else {
            self.available_models
                .get((idx - 1) as usize)
                .cloned()
                .unwrap_or_default()
        };
        if self.selected_model == next {
            return false;
        }
        self.selected_model = next;
        true
    }

    fn snapshot_selected_model(&self) -> String {
        if self.selected_model.is_empty() || !self.available_models.contains(&self.selected_model) {
            String::new()
        } else {
            self.selected_model.clone()
        }
    }

    fn can_select_model(&self) -> bool {
        self.selected_todo.is_some() && !self.detail_loading && !self.is_selected_target_busy()
    }

    fn can_refresh_models(&self) -> bool {
        self.selected_todo.is_some()
            && !matches!(self.model_catalog_status, ModelCatalogStatus::Loading)
    }

    fn plan_manual_action(&self, action: Action) -> Option<ManualActionPlan> {
        let ws = self.selected_workspace_cloned()?;
        let (todo_ws_id, todo) = self.selected_todo.as_ref()?;
        if *todo_ws_id != ws.id
            || self.detail_loading
            || self.is_target_busy(&workspace_account_key(&ws), todo_target_key(todo))
        {
            return None;
        }
        let ai = is_ai_action(action);
        let selected_model = ai.then(|| self.snapshot_selected_model());
        let needs_disclosure = ai && !self.ai_disclosed_workspaces.contains(&ws.id);
        Some(ManualActionPlan {
            workspace: ws,
            todo: todo.clone(),
            action,
            selected_model,
            needs_disclosure,
        })
    }

    fn clear_selected_todo(&mut self) {
        self.selected_todo = None;
        self.current_detail = None;
        self.detail_loading = false;
        self.bump_detail_request_id();
        self.reset_model_catalog();
    }

    fn select_workspace(&mut self, workspace_id: i64) -> Option<Workspace> {
        let ws = self.workspace_by_id(workspace_id)?;
        if self.selected_workspace == Some(ws.id) {
            return None;
        }
        self.selected_workspace = Some(ws.id);
        self.clear_selected_todo();
        Some(ws)
    }

    fn select_todo(&mut self, idx: usize) -> Option<(Workspace, Todo, u64)> {
        let ws = self.selected_workspace_cloned()?;
        let todo = self.inbox_for(&ws)?.get(idx)?.clone();
        self.selected_todo = Some((ws.id, todo.clone()));
        self.current_detail = None;
        self.detail_loading = true;
        let request_id = self.bump_detail_request_id();
        Some((ws, todo, request_id))
    }

    fn dismiss_selected_error(&mut self) -> bool {
        let Some(key) = self.selected_account_key() else {
            return false;
        };
        let action_error = self.account_errors.remove(&key);
        let poll_error = self.poll_errors.remove(&key);
        action_error.is_some() || poll_error.is_some()
    }

    fn due_poll_profiles(&self, force: bool, now: Instant) -> Vec<Workspace> {
        self.workspaces
            .iter()
            .filter(|ws| {
                self.poll_profile(ws)
                    .is_some_and(|leader| leader.id == ws.id)
            })
            .filter(|ws| !self.account_is_polling(ws))
            .filter(|ws| {
                force
                    || self
                        .backoff_until
                        .get(&workspace_account_key(ws))
                        .is_none_or(|until| now >= *until)
            })
            .cloned()
            .collect()
    }

    fn prepare_manual_poll(&mut self, ws: &Workspace) -> ManualPollPlan {
        let key = workspace_account_key(ws);
        let Some(leader) = self.poll_profile(ws).cloned() else {
            self.poll_errors.insert(
                key,
                "Account monitoring is paused. Enable background sync in Settings to poll."
                    .to_owned(),
            );
            return ManualPollPlan::Paused;
        };
        if self.account_is_polling(&leader) {
            return ManualPollPlan::AlreadyPolling;
        }
        self.backoff_until.remove(&key);
        ManualPollPlan::Start(leader)
    }

    fn begin_poll(&mut self, ws: &Workspace) -> bool {
        if self.deleting_profiles.contains(&ws.id) {
            return false;
        }
        let key = workspace_account_key(ws);
        if self.polling_accounts.contains_key(&key) {
            return false;
        }
        self.polling_accounts.insert(key, ws.id);
        true
    }

    fn begin_target_action(&mut self, ws: &Workspace, todo: &Todo, label: String) -> bool {
        let key = (workspace_account_key(ws), todo_target_key(todo));
        if self.busy_actions.contains_key(&key) {
            return false;
        }
        self.busy_actions.insert(key, label);
        true
    }

    fn apply_workspaces_loaded(&mut self, workspaces: Vec<Workspace>) -> Option<Workspace> {
        let prev_selected = self.selected_workspace;
        self.workspaces = workspaces;
        let keep_selected = self
            .selected_workspace
            .filter(|id| self.workspaces.iter().any(|w| w.id == *id));
        self.selected_workspace = keep_selected.or_else(|| self.workspaces.first().map(|w| w.id));
        if self.selected_workspace != prev_selected {
            self.clear_selected_todo();
        }
        self.selected_workspace_cloned()
    }

    fn apply_inbox_loaded(
        &mut self,
        account_key: AccountKey,
        result: Result<Vec<Todo>, String>,
    ) -> bool {
        match result {
            Ok(todos) => {
                self.inboxes.insert(account_key.clone(), todos);
            }
            Err(err) => {
                self.account_errors.insert(account_key.clone(), err);
            }
        }
        self.selected_account_key().as_ref() == Some(&account_key)
    }

    fn apply_detail_loaded(
        &mut self,
        request_id: u64,
        account_key: AccountKey,
        workspace_id: i64,
        todo_id: u64,
        target_key: TargetKey,
        result: Result<Option<Detail>, String>,
    ) -> bool {
        if request_id != self.detail_request_id {
            return false;
        }
        let matches = self
            .selected_todo
            .as_ref()
            .is_some_and(|(ws_id, sel)| *ws_id == workspace_id && sel.id == todo_id)
            && self
                .selected_target_key()
                .is_some_and(|(acct, tgt)| acct == account_key && tgt == target_key);
        if !matches {
            return false;
        }
        self.detail_loading = false;
        match result {
            Ok(detail) => self.current_detail = detail,
            Err(err) => {
                self.account_errors.insert(account_key, err);
            }
        }
        true
    }

    fn apply_poll_discovered(&mut self, account_key: AccountKey, inbox: Option<Vec<Todo>>) -> bool {
        if let Some(todos) = inbox {
            self.inboxes.insert(account_key.clone(), todos);
        }
        self.selected_account_key().as_ref() == Some(&account_key)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_poll_finished(
        &mut self,
        account_key: AccountKey,
        poll_error: Option<String>,
        auto_error: Option<String>,
        inbox: Option<Vec<Todo>>,
        updated_todo_ids: &[u64],
        updated_targets: &HashSet<TargetKey>,
        now: Instant,
    ) -> PollFinishedOutcome {
        self.polling_accounts.remove(&account_key);

        if let Some(todos) = inbox {
            self.inboxes.insert(account_key.clone(), todos);
        }

        if let Some(err) = poll_error {
            let failures = self
                .consecutive_poll_failures
                .entry(account_key.clone())
                .and_modify(|n| *n = n.saturating_add(1))
                .or_insert(1);
            let backoff = compute_backoff(*failures);
            self.backoff_until
                .insert(account_key.clone(), now + backoff);
            self.poll_errors.insert(
                account_key.clone(),
                format!("{err} (backing off {}s)", backoff.as_secs()),
            );
        } else {
            self.consecutive_poll_failures.remove(&account_key);
            self.backoff_until.remove(&account_key);
            if let Some(err) = auto_error {
                self.poll_errors.insert(account_key.clone(), err);
            } else {
                self.poll_errors.remove(&account_key);
            }
        }

        let is_selected_account = self.selected_account_key().as_ref() == Some(&account_key);
        let refresh = if is_selected_account {
            self.selected_todo
                .as_ref()
                .filter(|(ws_id, sel)| {
                    Some(*ws_id) == self.selected_workspace
                        && !self.is_target_busy(&account_key, todo_target_key(sel))
                        && (updated_todo_ids.contains(&sel.id)
                            || updated_targets.contains(&todo_target_key(sel)))
                })
                .and_then(|(id, sel)| self.workspace_by_id(*id).map(|ws| (ws, sel.clone())))
        } else {
            None
        };
        let detail_to_refresh = refresh.map(|(ws, todo)| {
            let request_id = self.bump_detail_request_id();
            (ws, todo, request_id)
        });
        PollFinishedOutcome {
            is_selected_account,
            detail_to_refresh,
        }
    }

    fn finish_target_action(
        &mut self,
        account_key: AccountKey,
        target_key: TargetKey,
        result: Result<(), String>,
        detail: Result<Option<Detail>, String>,
    ) -> ActionFinishedOutcome {
        self.busy_actions.remove(&(account_key.clone(), target_key));
        let action_failed = match result {
            Ok(()) => {
                self.account_errors.remove(&account_key);
                false
            }
            Err(err) => {
                self.account_errors.insert(account_key.clone(), err);
                true
            }
        };
        let matches_selected_target = self
            .selected_target_key()
            .is_some_and(|(acct, tgt)| acct == account_key && tgt == target_key);
        if matches_selected_target {
            self.bump_detail_request_id();
            self.detail_loading = false;
            match detail {
                Ok(loaded) => self.current_detail = loaded,
                Err(err) => {
                    // An old Ready draft is not trustworthy after a write or failed refresh.
                    self.current_detail = None;
                    if !action_failed {
                        self.account_errors.insert(account_key.clone(), err);
                    }
                }
            }
        }
        let is_selected_account = self.selected_account_key().as_ref() == Some(&account_key);
        ActionFinishedOutcome {
            is_selected_account,
            matches_selected_target,
        }
    }

    fn apply_workspace_saved(&mut self, saved: Workspace, ai_acknowledged: bool) -> bool {
        let account_key = workspace_account_key(&saved);
        let prev_endpoint = self.workspace_by_id(saved.id).map(|w| w.endpoint);
        if let Some(existing) = self.workspaces.iter_mut().find(|w| w.id == saved.id) {
            *existing = saved.clone();
        } else {
            self.workspaces.push(saved.clone());
        }
        let changed_ws = self.selected_workspace != Some(saved.id);
        self.selected_workspace = Some(saved.id);
        let reload_models = if changed_ws {
            self.clear_selected_todo();
            false
        } else if prev_endpoint.as_deref() != Some(saved.endpoint.as_str()) {
            self.reset_model_catalog();
            self.selected_todo.is_some()
        } else {
            false
        };
        if saved.enabled {
            self.account_errors.remove(&account_key);
            self.poll_errors.remove(&account_key);
            self.backoff_until.remove(&account_key);
            self.consecutive_poll_failures.remove(&account_key);
        }
        if ai_acknowledged {
            self.ai_disclosed_workspaces.insert(saved.id);
        }
        reload_models
    }

    fn apply_profile_deleted(&mut self, id: i64) -> Option<Workspace> {
        self.deleting_profiles.remove(&id);
        self.ai_disclosed_workspaces.remove(&id);
        let removed_account = self.workspace_by_id(id).map(|w| workspace_account_key(&w));
        self.workspaces.retain(|w| w.id != id);
        if let Some(account_key) = removed_account
            && !self
                .workspaces
                .iter()
                .any(|w| workspace_account_key(w) == account_key)
        {
            self.account_errors.remove(&account_key);
            self.poll_errors.remove(&account_key);
            self.backoff_until.remove(&account_key);
            self.consecutive_poll_failures.remove(&account_key);
            self.inboxes.remove(&account_key);
        }
        let prev_selected = self.selected_workspace;
        let keep_selected = self
            .selected_workspace
            .filter(|selected| self.workspaces.iter().any(|w| w.id == *selected));
        self.selected_workspace = keep_selected.or_else(|| self.workspaces.first().map(|w| w.id));
        if self.selected_workspace != prev_selected {
            self.clear_selected_todo();
        }
        self.selected_workspace_cloned()
    }
}

struct Widgets {
    settings_button: gtk::Button,
    sync_button: gtk::Button,
    busy_spinner: gtk::Spinner,
    busy_label: gtk::Label,

    workspace_list: gtk::ListBox,

    workspace_title: gtk::Label,
    workspace_meta: gtk::Label,
    error_box: gtk::Box,
    error_label: gtk::Label,
    inbox_list: gtk::ListBox,

    detail_empty: gtk::Label,
    detail_container: gtk::Box,
    issue_title: gtk::Label,
    issue_link: gtk::LinkButton,
    issue_labels: gtk::Label,
    status_box: gtk::Box,
    status_label: gtk::Label,

    model_dropdown: gtk::DropDown,
    btn_refresh_models: gtk::Button,
    model_status_label: gtk::Label,

    btn_read: gtk::Button,
    btn_summary: gtk::Button,
    btn_source: gtk::Button,
    source_config_label: gtk::Label,
    btn_metadata: gtk::Button,
    btn_draft: gtk::Button,
    btn_export: gtk::Button,
    btn_retry_labels: gtk::Button,

    export_path_label: gtk::Label,
    summary_label: gtk::Label,
    copy_summary: gtk::Button,
    source_label: gtk::Label,
    copy_source: gtk::Button,
    discussion_label: gtk::Label,

    draft_hint_label: gtk::Label,
    draft_comment_view: gtk::TextView,
    draft_mentions_label: gtk::Label,
    draft_add_entry: gtk::Entry,
    draft_remove_entry: gtk::Entry,
    draft_baseline_label: gtk::Label,
    accept_button: gtk::Button,
}

struct UiContext {
    app: App,
    gtk_app: gtk::Application,
    window: gtk::ApplicationWindow,
    tx: mpsc::Sender<UiEvent>,
    model_save_tx: mpsc::Sender<String>,
    widgets: Widgets,
    state: RefCell<AppState>,
    suppress_selection: Cell<bool>,
    suppress_model_selection: Cell<bool>,
}

pub fn run() -> glib::ExitCode {
    let core_app = match App::open() {
        Ok(app) => app,
        Err(err) => {
            eprintln!("gitbot: failed to initialize local store: {err:#}");
            return glib::ExitCode::FAILURE;
        }
    };

    let gtk_app = gtk::Application::builder().application_id(APP_ID).build();

    gtk_app.connect_activate(move |application| {
        if let Some(existing) = application.active_window() {
            existing.present();
            return;
        }
        install_css();
        build_ui(application, core_app.clone());
    });

    gtk_app.run()
}

fn install_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_data(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn build_ui(gtk_app: &gtk::Application, app: App) {
    let window = gtk::ApplicationWindow::builder()
        .application(gtk_app)
        .title("GitLab Inbox")
        .default_width(1320)
        .default_height(820)
        .build();

    let header = gtk::HeaderBar::new();
    let add_button = gtk::Button::with_label("+ Profile");
    add_button.set_tooltip_text(Some(
        "Connect a GitLab account or configure a source repository for analysis",
    ));
    let settings_button = gtk::Button::with_label("Settings");
    settings_button.set_sensitive(false);
    let sync_button = gtk::Button::with_label("Sync");
    sync_button.set_tooltip_text(Some("Poll the selected GitLab account inbox now"));
    sync_button.set_sensitive(false);

    header.pack_start(&add_button);
    header.pack_start(&settings_button);
    header.pack_start(&sync_button);

    let busy_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    busy_box.set_valign(gtk::Align::Center);
    let busy_spinner = gtk::Spinner::new();
    busy_spinner.set_visible(false);
    let busy_label = gtk::Label::new(Some("Idle"));
    busy_label.add_css_class("dim-caption");
    busy_box.append(&busy_spinner);
    busy_box.append(&busy_label);
    header.pack_end(&busy_box);

    window.set_titlebar(Some(&header));

    // Left pane: Account / source profile sidebar
    let sidebar_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    sidebar_box.set_margin_top(8);
    sidebar_box.set_margin_bottom(8);
    sidebar_box.set_margin_start(8);
    sidebar_box.set_margin_end(8);
    sidebar_box.set_size_request(230, -1);

    let sidebar_heading = gtk::Label::new(Some("Accounts & Sources"));
    sidebar_heading.set_xalign(0.0);
    sidebar_heading.add_css_class("sidebar-header");
    sidebar_box.append(&sidebar_heading);

    let workspace_list = gtk::ListBox::new();
    workspace_list.set_selection_mode(gtk::SelectionMode::Single);
    workspace_list.set_show_separators(true);
    let ws_placeholder = gtk::Label::new(Some(
        "No accounts yet.\nClick '+ Profile' to connect a GitLab account.",
    ));
    ws_placeholder.set_wrap(true);
    ws_placeholder.add_css_class("dim-caption");
    ws_placeholder.set_margin_top(16);
    ws_placeholder.set_margin_start(8);
    ws_placeholder.set_margin_end(8);
    workspace_list.set_placeholder(Some(&ws_placeholder));

    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&workspace_list)
        .build();
    sidebar_box.append(&sidebar_scroll);

    // Middle pane: Account inbox header + isolated error banner + Inbox list
    let inbox_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    inbox_box.set_margin_top(8);
    inbox_box.set_margin_bottom(8);
    inbox_box.set_margin_start(8);
    inbox_box.set_margin_end(8);
    inbox_box.set_size_request(310, -1);

    let workspace_title = gtk::Label::new(Some("Select an account profile"));
    workspace_title.set_xalign(0.0);
    workspace_title.set_wrap(true);
    workspace_title.add_css_class("section-title");
    inbox_box.append(&workspace_title);

    let workspace_meta = gtk::Label::new(Some(""));
    workspace_meta.set_xalign(0.0);
    workspace_meta.set_wrap(true);
    workspace_meta.add_css_class("dim-caption");
    inbox_box.append(&workspace_meta);

    let error_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    error_box.add_css_class("error-banner");
    error_box.set_visible(false);
    let error_label = gtk::Label::new(None);
    error_label.set_xalign(0.0);
    error_label.set_wrap(true);
    error_label.set_selectable(true);
    error_label.set_hexpand(true);
    let dismiss_error_button = gtk::Button::with_label("Dismiss");
    dismiss_error_button.set_valign(gtk::Align::Start);
    error_box.append(&error_label);
    error_box.append(&dismiss_error_button);
    inbox_box.append(&error_box);

    let inbox_list = gtk::ListBox::new();
    inbox_list.set_selection_mode(gtk::SelectionMode::Single);
    inbox_list.set_show_separators(true);
    let inbox_placeholder = gtk::Label::new(Some(
        "No pending account To-Dos yet (issue assignments/mentions or MR mentions).",
    ));
    inbox_placeholder.set_wrap(true);
    inbox_placeholder.add_css_class("dim-caption");
    inbox_placeholder.set_margin_top(16);
    inbox_list.set_placeholder(Some(&inbox_placeholder));

    let inbox_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&inbox_list)
        .build();
    inbox_box.append(&inbox_scroll);

    // Right pane: Target discussion detail & Draft approval
    let detail_outer = gtk::Box::new(gtk::Orientation::Vertical, 10);
    detail_outer.set_margin_top(10);
    detail_outer.set_margin_bottom(12);
    detail_outer.set_margin_start(12);
    detail_outer.set_margin_end(12);

    let detail_empty = gtk::Label::new(Some(
        "Select a To-Do item from the Inbox to inspect details, run manual actions, or review a reply draft.",
    ));
    detail_empty.set_wrap(true);
    detail_empty.set_xalign(0.0);
    detail_empty.add_css_class("dim-caption");
    detail_empty.set_margin_top(24);
    detail_outer.append(&detail_empty);

    let detail_container = gtk::Box::new(gtk::Orientation::Vertical, 10);
    detail_container.set_visible(false);

    let issue_title = gtk::Label::new(None);
    issue_title.set_xalign(0.0);
    issue_title.set_wrap(true);
    issue_title.set_selectable(true);
    issue_title.add_css_class("issue-title");
    detail_container.append(&issue_title);

    let meta_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let issue_link = gtk::LinkButton::with_label("", "Open in GitLab");
    issue_link.set_halign(gtk::Align::Start);
    issue_link.set_visible(false);
    let issue_labels = gtk::Label::new(None);
    issue_labels.set_xalign(0.0);
    issue_labels.set_wrap(true);
    issue_labels.set_selectable(true);
    issue_labels.set_hexpand(true);
    issue_labels.add_css_class("dim-caption");
    meta_row.append(&issue_link);
    meta_row.append(&issue_labels);
    detail_container.append(&meta_row);

    let status_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_box.add_css_class("status-banner");
    status_box.set_visible(false);
    let status_label = gtk::Label::new(None);
    status_label.set_xalign(0.0);
    status_label.set_wrap(true);
    status_label.set_selectable(true);
    status_label.set_hexpand(true);
    status_box.append(&status_label);
    detail_container.append(&status_box);

    // Per-item OpenCode model picker (applies only to manual Summary / Source / Draft)
    let model_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let model_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let model_label = gtk::Label::new(Some("AI model:"));
    model_label.set_xalign(0.0);
    let model_dropdown = gtk::DropDown::from_strings(&[OPENCODE_DEFAULT_LABEL]);
    model_dropdown.set_hexpand(true);
    model_dropdown.set_tooltip_text(Some(
        "Model for manual Summary, Source, and Draft actions on this item. 'OpenCode default' uses the local OpenCode service default.",
    ));
    let btn_refresh_models = gtk::Button::with_label("Refresh models");
    btn_refresh_models.set_tooltip_text(Some(
        "Detect running local OpenCode service and reload available text models",
    ));
    model_row.append(&model_label);
    model_row.append(&model_dropdown);
    model_row.append(&btn_refresh_models);
    model_box.append(&model_row);

    let model_status_label = gtk::Label::new(Some(
        "OpenCode models not loaded yet. Click Refresh models to detect local OpenCode.",
    ));
    model_status_label.set_xalign(0.0);
    model_status_label.set_wrap(true);
    model_status_label.set_selectable(true);
    model_status_label.add_css_class("dim-caption");
    model_box.append(&model_status_label);
    detail_container.append(&model_box);

    // Manual action buttons (two clean rows so narrow windows stay usable)
    let actions_row_1 = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let btn_read = gtk::Button::with_label("Load Details");
    let btn_summary = gtk::Button::with_label("Summarize (AI)");
    let btn_source = gtk::Button::with_label("Analyze Source (AI)");
    btn_source.set_tooltip_text(Some(
        "Analyze the repository and branch set on the selected profile (even if the item is in another GitLab project)",
    ));
    let btn_draft = gtk::Button::with_label("Draft Reply (AI)");
    actions_row_1.append(&btn_read);
    actions_row_1.append(&btn_summary);
    actions_row_1.append(&btn_source);
    actions_row_1.append(&btn_draft);
    detail_container.append(&actions_row_1);
    let source_config_label = make_body_label("");
    detail_container.append(&source_config_label);

    let actions_row_2 = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let btn_export = gtk::Button::with_label("Export Markdown");
    let btn_retry_labels = gtk::Button::with_label("Retry Labels");
    btn_retry_labels.set_tooltip_text(Some(
        "Retry only pending label updates without resending the comment",
    ));
    actions_row_2.append(&btn_export);
    actions_row_2.append(&btn_retry_labels);
    let btn_metadata = gtk::Button::with_label("Labels & Assign");
    actions_row_2.append(&btn_metadata);
    detail_container.append(&actions_row_2);

    // Export path
    let export_path_label = gtk::Label::new(Some("Markdown export: not exported yet."));
    export_path_label.set_xalign(0.0);
    export_path_label.set_wrap(true);
    export_path_label.set_selectable(true);
    export_path_label.add_css_class("dim-caption");
    detail_container.append(&export_path_label);

    // Summary section
    let summary_label = make_body_label("No summary yet.");
    let (summary_frame, copy_summary) = make_generated_frame("Summary", &summary_label);
    detail_container.append(&summary_frame);

    // Source analysis section
    let source_label = make_body_label("No source analysis yet.");
    let (source_frame, copy_source) = make_generated_frame("Source Analysis", &source_label);
    detail_container.append(&source_frame);

    // Discussion section
    let discussion_label = make_body_label("Target content has not been loaded yet.");
    detail_container.append(&make_section_frame(
        "Description & Discussion",
        &discussion_label,
    ));

    // Draft & Approval section
    let draft_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    draft_box.set_margin_top(8);
    draft_box.set_margin_bottom(8);
    draft_box.set_margin_start(8);
    draft_box.set_margin_end(8);

    let draft_hint_label = gtk::Label::new(Some(
        "Local dry run only. Nothing is sent to GitLab until you click Accept & Send.",
    ));
    draft_hint_label.set_xalign(0.0);
    draft_hint_label.set_wrap(true);
    draft_hint_label.add_css_class("dim-caption");
    draft_box.append(&draft_hint_label);

    let draft_comment_view = gtk::TextView::new();
    draft_comment_view.set_wrap_mode(gtk::WrapMode::WordChar);
    draft_comment_view.set_top_margin(6);
    draft_comment_view.set_bottom_margin(6);
    draft_comment_view.set_left_margin(6);
    draft_comment_view.set_right_margin(6);
    draft_comment_view.add_css_class("draft-view");

    let draft_scroll = gtk::ScrolledWindow::builder()
        .has_frame(true)
        .min_content_height(130)
        .hexpand(true)
        .child(&draft_comment_view)
        .build();
    draft_box.append(&draft_scroll);
    let copy_draft = gtk::Button::with_label("Copy");
    copy_draft.set_halign(gtk::Align::End);
    copy_draft.set_sensitive(false);
    draft_box.append(&copy_draft);
    {
        let buffer = draft_comment_view.buffer();
        let button = copy_draft.clone();
        buffer.connect_changed(move |buffer| {
            let (start, end) = buffer.bounds();
            button.set_sensitive(!buffer.text(&start, &end, false).trim().is_empty());
        });
        copy_draft.connect_clicked(move |button| {
            let (start, end) = buffer.bounds();
            button
                .clipboard()
                .set_text(&buffer.text(&start, &end, false));
        });
    }

    let draft_mentions_label = gtk::Label::new(Some("Detected mentions: (none)"));
    draft_mentions_label.set_xalign(0.0);
    draft_mentions_label.set_wrap(true);
    draft_mentions_label.add_css_class("dim-caption");
    draft_box.append(&draft_mentions_label);

    let labels_grid = gtk::Grid::new();
    labels_grid.set_row_spacing(6);
    labels_grid.set_column_spacing(8);

    let add_lbl = gtk::Label::new(Some("Add labels:"));
    add_lbl.set_xalign(0.0);
    let draft_add_entry = gtk::Entry::new();
    draft_add_entry.set_hexpand(true);
    draft_add_entry.set_placeholder_text(Some("Comma-separated existing target project labels"));

    let remove_lbl = gtk::Label::new(Some("Remove labels:"));
    remove_lbl.set_xalign(0.0);
    let draft_remove_entry = gtk::Entry::new();
    draft_remove_entry.set_hexpand(true);
    draft_remove_entry.set_placeholder_text(Some("Comma-separated current labels to remove"));

    let baseline_lbl = gtk::Label::new(Some("Expected baseline:"));
    baseline_lbl.set_xalign(0.0);
    let draft_baseline_label = gtk::Label::new(Some("(none)"));
    draft_baseline_label.set_xalign(0.0);
    draft_baseline_label.set_wrap(true);
    draft_baseline_label.set_selectable(true);
    draft_baseline_label.add_css_class("dim-caption");

    labels_grid.attach(&add_lbl, 0, 0, 1, 1);
    labels_grid.attach(&draft_add_entry, 1, 0, 1, 1);
    labels_grid.attach(&remove_lbl, 0, 1, 1, 1);
    labels_grid.attach(&draft_remove_entry, 1, 1, 1, 1);
    labels_grid.attach(&baseline_lbl, 0, 2, 1, 1);
    labels_grid.attach(&draft_baseline_label, 1, 2, 1, 1);
    draft_box.append(&labels_grid);

    let accept_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let accept_note = gtk::Label::new(Some("Quick actions (lines starting with '/') are blocked."));
    accept_note.set_xalign(0.0);
    accept_note.set_hexpand(true);
    accept_note.set_wrap(true);
    accept_note.add_css_class("dim-caption");
    let accept_button = gtk::Button::with_label("Accept & Send");
    accept_button.add_css_class("suggested-action");
    accept_button.set_sensitive(false);
    accept_row.append(&accept_note);
    accept_row.append(&accept_button);
    draft_box.append(&accept_row);

    let draft_frame = gtk::Frame::new(Some("Reply Draft & Approval"));
    draft_frame.set_child(Some(&draft_box));
    detail_container.append(&draft_frame);

    detail_outer.append(&detail_container);

    let detail_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .vexpand(true)
        .child(&detail_outer)
        .build();

    // 3-pane layout: Sidebar | (Inbox | Detail)
    let right_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    right_paned.set_start_child(Some(&inbox_box));
    right_paned.set_end_child(Some(&detail_scroll));
    right_paned.set_resize_start_child(false);
    right_paned.set_shrink_start_child(false);
    right_paned.set_position(340);

    let main_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    main_paned.set_start_child(Some(&sidebar_box));
    main_paned.set_end_child(Some(&right_paned));
    main_paned.set_resize_start_child(false);
    main_paned.set_shrink_start_child(false);
    main_paned.set_position(250);

    window.set_child(Some(&main_paned));

    // Update detected @mentions whenever the user edits the draft comment buffer
    {
        let mentions_label = draft_mentions_label.clone();
        draft_comment_view.buffer().connect_changed(move |buffer| {
            let (start, end) = buffer.bounds();
            let text = buffer.text(&start, &end, false);
            mentions_label.set_text(&format_detected_mentions(&text));
        });
    }

    let (tx, rx) = mpsc::channel::<UiEvent>();
    let (model_save_tx, model_save_rx) = mpsc::channel::<String>();
    {
        let app = app.clone();
        thread::spawn(move || {
            while let Ok(mut model) = model_save_rx.recv() {
                while let Ok(newer) = model_save_rx.try_recv() {
                    model = newer;
                }
                let _ = app.set_ui_selected_model(&model);
            }
        });
    }

    let ctx = Rc::new(UiContext {
        app,
        gtk_app: gtk_app.clone(),
        window: window.clone(),
        tx,
        model_save_tx,
        widgets: Widgets {
            settings_button: settings_button.clone(),
            sync_button: sync_button.clone(),
            busy_spinner,
            busy_label,
            workspace_list: workspace_list.clone(),
            workspace_title,
            workspace_meta,
            error_box,
            error_label,
            inbox_list: inbox_list.clone(),
            detail_empty,
            detail_container,
            issue_title,
            issue_link,
            issue_labels,
            status_box,
            status_label,
            model_dropdown: model_dropdown.clone(),
            btn_refresh_models: btn_refresh_models.clone(),
            model_status_label,
            btn_read: btn_read.clone(),
            btn_summary: btn_summary.clone(),
            btn_source: btn_source.clone(),
            source_config_label,
            btn_metadata: btn_metadata.clone(),
            btn_draft: btn_draft.clone(),
            btn_export: btn_export.clone(),
            btn_retry_labels: btn_retry_labels.clone(),
            export_path_label,
            summary_label,
            copy_summary,
            source_label,
            copy_source,
            discussion_label,
            draft_hint_label,
            draft_comment_view,
            draft_mentions_label,
            draft_add_entry,
            draft_remove_entry,
            draft_baseline_label,
            accept_button: accept_button.clone(),
        },
        state: RefCell::new(AppState::default()),
        suppress_selection: Cell::new(false),
        suppress_model_selection: Cell::new(false),
    });

    // Wire header actions
    {
        let ctx = Rc::clone(&ctx);
        add_button.connect_clicked(move |_| {
            ctx.open_workspace_dialog(Workspace::default());
        });
    }
    {
        let ctx = Rc::clone(&ctx);
        settings_button.connect_clicked(move |_| {
            let selected = ctx.state.borrow().selected_workspace_cloned();
            if let Some(ws) = selected {
                ctx.open_workspace_dialog(ws);
            }
        });
    }
    {
        let ctx = Rc::clone(&ctx);
        sync_button.connect_clicked(move |_| {
            let selected = ctx.state.borrow().selected_workspace_cloned();
            if let Some(ws) = selected {
                ctx.poll_workspace_now(ws);
            }
        });
    }
    {
        let ctx = Rc::clone(&ctx);
        dismiss_error_button.connect_clicked(move |_| {
            if ctx.state.borrow_mut().dismiss_selected_error() {
                ctx.render_workspace_header_and_error();
                ctx.render_sidebar();
            }
        });
    }

    // Wire workspace sidebar selection
    {
        let ctx = Rc::clone(&ctx);
        workspace_list.connect_row_selected(move |_, row| {
            if ctx.suppress_selection.get() {
                return;
            }
            let Some(row) = row else {
                return;
            };
            let idx = row.index();
            if idx < 0 {
                return;
            }
            let next_ws = {
                let mut state = ctx.state.borrow_mut();
                let Some(ws_id) = state.workspaces.get(idx as usize).map(|w| w.id) else {
                    return;
                };
                let Some(ws) = state.select_workspace(ws_id) else {
                    return;
                };
                ws
            };
            ctx.render_workspace_header_and_error();
            ctx.render_inbox();
            ctx.render_detail();
            ctx.load_inbox_async(next_ws);
        });
    }

    // Wire inbox row selection
    {
        let ctx = Rc::clone(&ctx);
        inbox_list.connect_row_selected(move |_, row| {
            if ctx.suppress_selection.get() {
                return;
            }
            let Some(row) = row else {
                return;
            };
            let idx = row.index();
            if idx < 0 {
                return;
            }
            let (ws, todo, request_id, model_request_id) = {
                let mut state = ctx.state.borrow_mut();
                let Some((ws, todo, request_id)) = state.select_todo(idx as usize) else {
                    return;
                };
                let model_request_id = state.begin_models_load().map(|(_, req_id)| req_id);
                (ws, todo, request_id, model_request_id)
            };
            ctx.render_detail();
            ctx.load_detail_async(ws.clone(), todo, request_id);
            if let Some(model_req_id) = model_request_id {
                ctx.load_models_async(ws, model_req_id);
            }
        });
    }

    // Wire per-item OpenCode model selection and manual refresh
    {
        let ctx = Rc::clone(&ctx);
        model_dropdown.connect_selected_notify(move |dd| {
            if ctx.suppress_model_selection.get() {
                return;
            }
            let selected = dd.selected();
            if selected == gtk::INVALID_LIST_POSITION {
                return;
            }
            let changed = {
                let mut state = ctx.state.borrow_mut();
                if state.select_model_by_index(selected) {
                    Some(state.selected_model.clone())
                } else {
                    None
                }
            };
            if let Some(model) = changed {
                let _ = ctx.model_save_tx.send(model);
            }
        });
    }
    {
        let ctx = Rc::clone(&ctx);
        btn_refresh_models.connect_clicked(move |_| {
            let load = ctx.state.borrow_mut().begin_models_load();
            if let Some((ws, request_id)) = load {
                ctx.render_model_picker();
                ctx.load_models_async(ws, request_id);
            }
        });
    }

    // Wire manual item actions
    for (button, action) in [
        (btn_read, Action::Read),
        (btn_summary, Action::Summary),
        (btn_source, Action::Source),
        (btn_draft, Action::Draft),
        (btn_export, Action::Export),
        (btn_retry_labels, Action::RetryLabels),
    ] {
        let ctx = Rc::clone(&ctx);
        button.connect_clicked(move |_| {
            ctx.trigger_item_action(action);
        });
    }

    // Wire Accept & Send button
    {
        let ctx = Rc::clone(&ctx);
        btn_metadata.connect_clicked(move |_| ctx.open_metadata_dialog());
    }
    {
        let ctx = Rc::clone(&ctx);
        accept_button.connect_clicked(move |_| {
            ctx.trigger_accept_draft();
        });
    }

    // Drain background worker results on GLib main loop
    {
        let ctx = Rc::clone(&ctx);
        glib::timeout_add_local(Duration::from_millis(EVENT_DRAIN_MS), move || {
            loop {
                match rx.try_recv() {
                    Ok(event) => ctx.handle_event(event),
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => return glib::ControlFlow::Break,
                }
            }
        });
    }

    // Periodic non-overlapping per-workspace polling every 60 seconds
    {
        let ctx = Rc::clone(&ctx);
        glib::timeout_add_seconds_local(POLL_INTERVAL_SECS, move || {
            ctx.poll_enabled_workspaces(false);
            glib::ControlFlow::Continue
        });
    }

    // Load workspaces in background on startup and trigger initial sync
    ctx.load_workspaces_async(true);

    window.present();
}

impl UiContext {
    fn load_workspaces_async(self: &Rc<Self>, initial_sync: bool) {
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app.workspaces().map_err(|err| format!("{err:#}"));
            let selected_model = if initial_sync {
                app.ui_selected_model().unwrap_or_default()
            } else {
                String::new()
            };
            let _ = tx.send(UiEvent::WorkspacesLoaded {
                result,
                selected_model,
                initial_sync,
            });
        });
    }

    fn load_inbox_async(self: &Rc<Self>, ws: Workspace) {
        let account_key = workspace_account_key(&ws);
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app.inbox(&ws).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::InboxLoaded {
                account_key,
                result,
            });
        });
    }

    fn load_detail_async(self: &Rc<Self>, ws: Workspace, todo: Todo, request_id: u64) {
        let account_key = workspace_account_key(&ws);
        let target_key = todo_target_key(&todo);
        let todo_id = todo.id;
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::DetailLoaded {
                request_id,
                account_key,
                workspace_id: ws.id,
                todo_id,
                target_key,
                result,
            });
        });
    }

    fn load_models_async(self: &Rc<Self>, ws: Workspace, request_id: u64) {
        let workspace_id = ws.id;
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app.opencode_models(&ws).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::ModelsLoaded {
                request_id,
                workspace_id,
                result,
            });
        });
    }

    fn poll_enabled_workspaces(self: &Rc<Self>, force: bool) {
        let due = self.state.borrow().due_poll_profiles(force, Instant::now());
        for ws in due {
            self.spawn_workspace_poll(ws);
        }
    }

    fn poll_workspace_now(self: &Rc<Self>, ws: Workspace) {
        let plan = self.state.borrow_mut().prepare_manual_poll(&ws);
        match plan {
            ManualPollPlan::Paused => {
                self.render_workspace_header_and_error();
                self.render_sidebar();
            }
            ManualPollPlan::AlreadyPolling => {}
            ManualPollPlan::Start(leader) => self.spawn_workspace_poll(leader),
        }
    }

    fn spawn_workspace_poll(self: &Rc<Self>, ws: Workspace) {
        if !self.state.borrow_mut().begin_poll(&ws) {
            return;
        }
        self.render_busy_indicator();
        self.render_sidebar();

        let account_key = workspace_account_key(&ws);
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let poll = match app.poll(&ws) {
                Ok(poll) => poll,
                Err(err) => {
                    let _ = tx.send(UiEvent::PollFinished {
                        account_key,
                        poll_error: Some(format!("{err:#}")),
                        auto_error: None,
                        inbox: None,
                        updated_todo_ids: Vec::new(),
                        updated_targets: HashSet::new(),
                    });
                    return;
                }
            };

            let inbox_after_poll = app.inbox(&ws).ok();
            let new_events = poll.new;
            let _ = tx.send(UiEvent::PollDiscovered {
                account_key: account_key.clone(),
                workspace_id: ws.id,
                workspace_name: ws.name.clone(),
                new: new_events.clone(),
                notify: poll.notify,
                inbox: inbox_after_poll,
            });

            // Run Automatic once per distinct target (project_id, kind, iid), routed by stored todo.id.
            let mut updated_todo_ids = Vec::new();
            let mut updated_targets = HashSet::new();
            let mut auto_errors = Vec::new();
            for todo in dedup_automatic_todos(if poll.notify { &new_events } else { &[] }) {
                match app.action(&ws, todo.id, Action::Automatic) {
                    Ok(()) => {
                        updated_todo_ids.push(todo.id);
                        updated_targets.insert(todo_target_key(todo));
                    }
                    Err(err) => {
                        updated_todo_ids.push(todo.id);
                        updated_targets.insert(todo_target_key(todo));
                        auto_errors.push(format!("{}: {err:#}", format_todo_target(todo)));
                    }
                }
            }

            let inbox_after_auto = app.inbox(&ws).ok();
            let _ = tx.send(UiEvent::PollFinished {
                account_key,
                poll_error: None,
                auto_error: (!auto_errors.is_empty()).then(|| auto_errors.join("\n")),
                inbox: inbox_after_auto,
                updated_todo_ids,
                updated_targets,
            });
        });
    }

    fn trigger_item_action(self: &Rc<Self>, action: Action) {
        let Some(plan) = self.state.borrow().plan_manual_action(action) else {
            return;
        };

        if plan.needs_disclosure {
            let model = plan.selected_model.unwrap_or_default();
            self.open_ai_disclosure_dialog(plan.workspace, plan.todo, plan.action, model);
        } else {
            self.spawn_item_action(plan.workspace, plan.todo, plan.action, plan.selected_model);
        }
    }

    fn spawn_item_action(
        self: &Rc<Self>,
        ws: Workspace,
        todo: Todo,
        action: Action,
        selected_model: Option<String>,
    ) {
        let todo_id = todo.id;
        let account_key = workspace_account_key(&ws);
        let target_key = todo_target_key(&todo);
        let label = format!(
            "{} {}...",
            action_display_name(action),
            format_todo_locator(&todo)
        );
        if !self
            .state
            .borrow_mut()
            .begin_target_action(&ws, &todo, label)
        {
            return;
        }
        self.render_busy_indicator();
        self.render_sidebar();
        self.render_detail();

        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = match selected_model.as_deref() {
                Some(model) => app.action_with_model(&ws, todo_id, action, model),
                None => app.action(&ws, todo_id, action),
            }
            .map_err(|err| format!("{err:#}"));
            let detail = app.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::ItemActionFinished {
                account_key,
                target_key,
                result,
                detail,
            });
        });
    }

    fn trigger_accept_draft(self: &Rc<Self>) {
        let (ws, todo, expected_labels) = {
            let state = self.state.borrow();
            let Some(ws) = state.selected_workspace_cloned() else {
                return;
            };
            let Some((todo_ws_id, todo)) = state.selected_todo.as_ref() else {
                return;
            };
            if *todo_ws_id != ws.id
                || state.detail_loading
                || state.is_target_busy(&workspace_account_key(&ws), todo_target_key(todo))
            {
                return;
            }
            let Some(detail) = state.current_detail.as_ref() else {
                return;
            };
            if !detail.draft_editable() {
                return;
            }
            let Some(draft) = detail.draft.as_ref() else {
                return;
            };
            (ws, todo.clone(), draft.expected_labels.clone())
        };

        let buffer = self.widgets.draft_comment_view.buffer();
        let (start, end) = buffer.bounds();
        let comment = buffer.text(&start, &end, false).to_string();
        let add = parse_label_list(&self.widgets.draft_add_entry.text());
        let remove = parse_label_list(&self.widgets.draft_remove_entry.text());

        let draft = Draft {
            comment,
            add,
            remove,
            expected_labels,
        };

        self.spawn_accept_draft(ws, todo, draft);
    }

    fn spawn_accept_draft(self: &Rc<Self>, ws: Workspace, todo: Todo, draft: Draft) {
        let todo_id = todo.id;
        let account_key = workspace_account_key(&ws);
        let target_key = todo_target_key(&todo);
        let label = format!(
            "Sending approved reply for {}...",
            format_todo_locator(&todo)
        );
        if !self
            .state
            .borrow_mut()
            .begin_target_action(&ws, &todo, label)
        {
            return;
        }
        self.render_busy_indicator();
        self.render_sidebar();
        self.render_detail();

        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app
                .accept(&ws, todo_id, draft)
                .map_err(|err| format!("{err:#}"));
            let detail = app.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::AcceptFinished {
                account_key,
                target_key,
                result,
                detail,
            });
        });
    }

    fn open_metadata_dialog(self: &Rc<Self>) {
        let Some((ws, todo, detail)) = ({
            let state = self.state.borrow();
            state
                .plan_manual_action(Action::Read)
                .and_then(|plan| Some((plan.workspace, plan.todo, state.current_detail.clone()?)))
        }) else {
            return;
        };
        let expected = detail.issue.clone();
        let dialog = gtk::Dialog::builder()
            .title("Edit labels and assignees")
            .transient_for(&self.window)
            .modal(true)
            .default_width(500)
            .build();
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Preview", gtk::ResponseType::Apply);
        let body = dialog.content_area();
        body.set_spacing(8);
        body.set_margin_top(12);
        body.set_margin_bottom(12);
        body.set_margin_start(12);
        body.set_margin_end(12);

        let labels_display = if expected.labels.is_empty() {
            "(none)".to_owned()
        } else {
            expected.labels.join(", ")
        };
        let assignees_display = if expected.assignees.is_empty() {
            "(none)".to_owned()
        } else {
            expected
                .assignees
                .iter()
                .map(|u| format!("@{} ({})", u.username, u.id))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let info = format!(
            "{} — {}\nLabels: {}\nAssignees: {}",
            format_todo_target(&todo),
            expected.title,
            labels_display,
            assignees_display,
        );
        body.append(&make_body_label(&info));

        let mut known_users: Vec<(u64, String)> = Vec::new();
        let mut push_user = |id: u64, username: &str| {
            if id > 0
                && !username.is_empty()
                && !known_users.iter().any(|(existing, _)| *existing == id)
            {
                known_users.push((id, username.to_owned()));
            }
        };
        push_user(expected.author.id, &expected.author.username);
        for user in &expected.assignees {
            push_user(user.id, &user.username);
        }
        for note in &detail.notes {
            push_user(note.author.id, &note.author.username);
        }
        if !known_users.is_empty() {
            let participants = known_users
                .iter()
                .take(8)
                .map(|(id, name)| format!("@{name} ({id})"))
                .collect::<Vec<_>>()
                .join(", ");
            let hint = gtk::Label::new(Some(&format!("Thread users: {participants}")));
            hint.set_xalign(0.0);
            hint.set_wrap(true);
            hint.set_selectable(true);
            hint.add_css_class("dim-caption");
            body.append(&hint);
        }

        let add = make_entry("", "Add labels (comma-separated)");
        let remove = make_entry("", "Remove labels (comma-separated)");
        let assign = make_entry("", "Assign: GitLab user ID (keeps current assignees)");
        let error = make_body_label("");
        error.add_css_class("badge-error");
        error.set_visible(false);
        for entry in [&add, &remove, &assign] {
            body.append(entry);
        }
        body.append(&error);

        let ctx = Rc::clone(self);
        dialog.connect_response(move |dialog, response| {
            if response != gtk::ResponseType::Apply {
                dialog.close();
                return;
            }
            let add = parse_label_list(&add.text());
            let remove = parse_label_list(&remove.text());
            let raw = assign.text();
            let assign = if raw.trim().is_empty() {
                None
            } else {
                let Some(id) = raw.trim().parse::<u64>().ok().filter(|id| *id > 0) else {
                    show_dialog_error(&error, "Enter a positive GitLab user ID.");
                    return;
                };
                Some(id)
            };
            if (add.is_empty() && remove.is_empty() && assign.is_none())
                || add.iter().any(|name| remove.contains(name))
            {
                show_dialog_error(
                    &error,
                    "Enter at least one change. Do not add and remove the same label.",
                );
                return;
            }
            if add.is_empty()
                && remove.is_empty()
                && assign.is_some_and(|id| expected.assignees.iter().any(|u| u.id == id))
            {
                show_dialog_error(&error, "That user is already assigned to this item.");
                return;
            }
            error.set_visible(false);

            let confirmation = gtk::Dialog::builder()
                .title("Confirm GitLab changes")
                .transient_for(dialog)
                .modal(true)
                .build();
            confirmation.add_button("Back", gtk::ResponseType::Cancel);
            confirmation.add_button("Accept", gtk::ResponseType::Accept);
            let add_text = if add.is_empty() {
                "(none)".to_owned()
            } else {
                add.join(", ")
            };
            let remove_text = if remove.is_empty() {
                "(none)".to_owned()
            } else {
                remove.join(", ")
            };
            let assign_text = assign.map_or_else(
                || "no change".to_owned(),
                |id| {
                    known_users
                        .iter()
                        .find(|(known_id, _)| *known_id == id)
                        .map_or_else(|| id.to_string(), |(_, name)| format!("@{name} ({id})"))
                },
            );
            let changes = format!(
                "{info}\n\nAdd labels: {add_text}\nRemove labels: {remove_text}\nAssign user (retaining existing): {assign_text}"
            );
            let confirm_body = confirmation.content_area();
            confirm_body.set_margin_top(12);
            confirm_body.set_margin_bottom(12);
            confirm_body.set_margin_start(12);
            confirm_body.set_margin_end(12);
            confirm_body.append(&make_body_label(&changes));
            let (ctx, ws, todo, expected, parent) = (
                ctx.clone(),
                ws.clone(),
                todo.clone(),
                expected.clone(),
                dialog.clone(),
            );
            confirmation.connect_response(move |confirm, response| {
                confirm.close();
                if response == gtk::ResponseType::Accept {
                    parent.close();
                    ctx.spawn_metadata_edit(
                        ws.clone(),
                        todo.clone(),
                        MetadataEdit {
                            add: add.clone(),
                            remove: remove.clone(),
                            assign,
                            expected: expected.clone(),
                        },
                    );
                }
            });
            confirmation.present();
        });
        dialog.present();
    }

    fn spawn_metadata_edit(self: &Rc<Self>, ws: Workspace, todo: Todo, edit: MetadataEdit) {
        let account_key = workspace_account_key(&ws);
        let target_key = todo_target_key(&todo);
        if !self.state.borrow_mut().begin_target_action(
            &ws,
            &todo,
            "Applying approved GitLab changes…".into(),
        ) {
            return;
        }
        self.render_busy_indicator();
        self.render_detail();
        let (app, tx) = (self.app.clone(), self.tx.clone());
        thread::spawn(move || {
            let result = app
                .accept_metadata(&ws, todo.id, edit)
                .map_err(|err| format!("{err:#}"));
            let detail = app.details(&ws, todo.id).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::ItemActionFinished {
                account_key,
                target_key,
                result,
                detail,
            });
        });
    }

    fn handle_event(self: &Rc<Self>, event: UiEvent) {
        match event {
            UiEvent::WorkspacesLoaded {
                result,
                selected_model,
                initial_sync,
            } => match result {
                Ok(workspaces) => {
                    let selected_ws = {
                        let mut state = self.state.borrow_mut();
                        if initial_sync
                            && state.selected_model.is_empty()
                            && !selected_model.is_empty()
                        {
                            state.selected_model = selected_model;
                        }
                        state.apply_workspaces_loaded(workspaces)
                    };
                    self.render_sidebar();
                    self.render_workspace_header_and_error();
                    self.render_inbox();
                    self.render_detail();
                    if let Some(ws) = selected_ws {
                        self.load_inbox_async(ws);
                    }
                    if initial_sync {
                        self.poll_enabled_workspaces(true);
                    }
                }
                Err(err) => {
                    self.widgets
                        .workspace_title
                        .set_text("Error loading profiles");
                    self.widgets.error_label.set_text(&err);
                    self.widgets.error_box.set_visible(true);
                }
            },

            UiEvent::InboxLoaded {
                account_key,
                result,
            } => {
                let is_selected = self
                    .state
                    .borrow_mut()
                    .apply_inbox_loaded(account_key, result);
                self.render_sidebar();
                if is_selected {
                    self.render_workspace_header_and_error();
                    self.render_inbox();
                }
            }

            UiEvent::DetailLoaded {
                request_id,
                account_key,
                workspace_id,
                todo_id,
                target_key,
                result,
            } => {
                let applied = self.state.borrow_mut().apply_detail_loaded(
                    request_id,
                    account_key,
                    workspace_id,
                    todo_id,
                    target_key,
                    result,
                );
                if applied {
                    self.render_workspace_header_and_error();
                    self.render_detail();
                }
            }

            UiEvent::ModelsLoaded {
                request_id,
                workspace_id,
                result,
            } => {
                let (applied, invalidated_model) = {
                    let mut state = self.state.borrow_mut();
                    let was_selected = state.selected_model.clone();
                    let is_ok = result.is_ok();
                    let applied = state.apply_models_loaded(request_id, workspace_id, result);
                    let cleared = applied
                        && is_ok
                        && !was_selected.is_empty()
                        && state.selected_model.is_empty();
                    (applied, cleared)
                };
                if invalidated_model {
                    let _ = self.model_save_tx.send(String::new());
                }
                if applied {
                    self.render_model_picker();
                }
            }

            UiEvent::PollDiscovered {
                account_key,
                workspace_id,
                workspace_name,
                new,
                notify,
                inbox,
            } => {
                if notify {
                    for todo in &new {
                        self.send_todo_notification(workspace_id, &workspace_name, todo);
                    }
                }
                let is_selected = self
                    .state
                    .borrow_mut()
                    .apply_poll_discovered(account_key, inbox);
                self.render_sidebar();
                if is_selected {
                    self.render_inbox();
                }
            }

            UiEvent::PollFinished {
                account_key,
                poll_error,
                auto_error,
                inbox,
                updated_todo_ids,
                updated_targets,
            } => {
                let outcome = self.state.borrow_mut().apply_poll_finished(
                    account_key,
                    poll_error,
                    auto_error,
                    inbox,
                    &updated_todo_ids,
                    &updated_targets,
                    Instant::now(),
                );

                self.render_busy_indicator();
                self.render_sidebar();
                if outcome.is_selected_account {
                    self.render_workspace_header_and_error();
                    self.render_inbox();
                }
                if let Some((ws, todo, request_id)) = outcome.detail_to_refresh {
                    self.load_detail_async(ws, todo, request_id);
                }
            }

            UiEvent::ItemActionFinished {
                account_key,
                target_key,
                result,
                detail,
            }
            | UiEvent::AcceptFinished {
                account_key,
                target_key,
                result,
                detail,
            } => {
                let outcome = self.state.borrow_mut().finish_target_action(
                    account_key,
                    target_key,
                    result,
                    detail,
                );

                self.render_busy_indicator();
                self.render_sidebar();
                if outcome.is_selected_account {
                    self.render_workspace_header_and_error();
                }
                if outcome.matches_selected_target {
                    self.render_detail();
                }
            }
        }
    }

    fn send_todo_notification(&self, workspace_id: i64, workspace_name: &str, todo: &Todo) {
        let (title, body) = format_notification(workspace_name, todo);
        let notification = gio::Notification::new(&title);
        notification.set_body(Some(&body));
        let notification_id = format!("gitbot-ws-{workspace_id}-todo-{}", todo.id);
        self.gtk_app
            .send_notification(Some(&notification_id), &notification);
    }

    fn on_profile_deleted(self: &Rc<Self>, id: i64) {
        let selected_ws = self.state.borrow_mut().apply_profile_deleted(id);
        self.render_busy_indicator();
        self.render_sidebar();
        self.render_workspace_header_and_error();
        self.render_inbox();
        self.render_detail();
        if let Some(ws) = selected_ws {
            self.load_inbox_async(ws);
        }
    }

    fn on_workspace_saved(self: &Rc<Self>, saved: Workspace, ai_acknowledged: bool) {
        let model_load = {
            let mut state = self.state.borrow_mut();
            let reload_models = state.apply_workspace_saved(saved.clone(), ai_acknowledged);
            if reload_models {
                state.begin_models_load()
            } else {
                None
            }
        };
        self.render_sidebar();
        self.render_workspace_header_and_error();
        self.render_inbox();
        self.render_detail();
        self.load_inbox_async(saved.clone());
        if let Some((ws, request_id)) = model_load {
            self.load_models_async(ws, request_id);
        }
        if saved.enabled {
            self.poll_workspace_now(saved);
        }
    }

    fn render_busy_indicator(&self) {
        let summary = {
            let state = self.state.borrow();
            if let Some(label) = state.busy_actions.values().next() {
                Some(label.clone())
            } else if !state.polling_accounts.is_empty() {
                let count = state.polling_accounts.len();
                if count == 1 {
                    let ws_id = *state.polling_accounts.values().next().unwrap();
                    let name = state
                        .workspace_by_id(ws_id)
                        .map(|w| w.name)
                        .unwrap_or_else(|| format!("Profile #{ws_id}"));
                    Some(format!("Syncing {name}..."))
                } else {
                    Some(format!("Syncing {count} profiles..."))
                }
            } else {
                None
            }
        };

        if let Some(text) = summary {
            self.widgets.busy_spinner.set_visible(true);
            self.widgets.busy_spinner.start();
            self.widgets.busy_label.set_text(&text);
        } else {
            self.widgets.busy_spinner.stop();
            self.widgets.busy_spinner.set_visible(false);
            self.widgets.busy_label.set_text("Idle");
        }
    }

    fn render_sidebar(&self) {
        struct RowData {
            id: i64,
            name: String,
            enabled: bool,
            busy: bool,
            error: Option<String>,
            event_count: Option<usize>,
        }

        let (rows, selected_id) = {
            let state = self.state.borrow();
            let rows: Vec<RowData> = state
                .workspaces
                .iter()
                .map(|ws| RowData {
                    id: ws.id,
                    name: ws.name.clone(),
                    enabled: ws.enabled,
                    busy: state.is_workspace_busy(ws.id),
                    error: state.account_error(ws).map(str::to_owned),
                    event_count: state.inbox_count_for(ws),
                })
                .collect();
            (rows, state.selected_workspace)
        };

        self.suppress_selection.set(true);
        clear_list_box(&self.widgets.workspace_list);

        let mut row_to_select = None;
        for item in rows {
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
            vbox.set_margin_top(6);
            vbox.set_margin_bottom(6);
            vbox.set_margin_start(6);
            vbox.set_margin_end(6);

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let title = gtk::Label::new(Some(&item.name));
            title.set_xalign(0.0);
            title.set_hexpand(true);
            title.set_ellipsize(pango::EllipsizeMode::End);
            top.append(&title);

            if !item.enabled {
                let paused = gtk::Label::new(Some("Paused"));
                paused.add_css_class("badge-paused");
                top.append(&paused);
            }
            vbox.append(&top);

            let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let proj = gtk::Label::new(Some("Account Inbox"));
            proj.set_xalign(0.0);
            proj.set_hexpand(true);
            proj.set_ellipsize(pango::EllipsizeMode::End);
            proj.add_css_class("dim-caption");
            bottom.append(&proj);

            if item.busy {
                let busy = gtk::Label::new(Some("Busy"));
                busy.add_css_class("badge-busy");
                bottom.append(&busy);
            } else if let Some(err) = &item.error {
                let err_badge = gtk::Label::new(Some("Error"));
                err_badge.add_css_class("badge-error");
                err_badge.set_tooltip_text(Some(err));
                bottom.append(&err_badge);
            } else if let Some(count) = item.event_count {
                let count_label = gtk::Label::new(Some(&format!("{count}")));
                count_label.add_css_class("dim-caption");
                bottom.append(&count_label);
            }
            vbox.append(&bottom);

            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&vbox));
            if let Some(err) = &item.error {
                row.set_tooltip_text(Some(err));
            }
            self.widgets.workspace_list.append(&row);
            if selected_id == Some(item.id) {
                row_to_select = Some(row);
            }
        }

        if let Some(row) = row_to_select {
            self.widgets.workspace_list.select_row(Some(&row));
        }
        self.suppress_selection.set(false);
    }

    fn render_workspace_header_and_error(&self) {
        let (ws, leader, error) = {
            let state = self.state.borrow();
            let ws = state.selected_workspace_cloned();
            let leader = ws.as_ref().and_then(|w| state.poll_profile(w)).cloned();
            let error = ws
                .as_ref()
                .and_then(|w| state.account_error(w))
                .map(str::to_owned);
            (ws, leader, error)
        };

        if let Some(ws) = ws {
            self.widgets.settings_button.set_sensitive(true);
            self.widgets.sync_button.set_sensitive(true);
            self.widgets
                .workspace_title
                .set_text(&format_workspace_heading(&ws));
            let state_text = leader.as_ref().map_or_else(
                || "Paused".into(),
                |w| format!("Monitoring via {} · Auto: {}", w.name, format_auto_flags(w)),
            );
            self.widgets.workspace_meta.set_text(&format!(
                "{} · {}\nAccount-wide inbox (issues & MR mentions). Profiles on the same account share this inbox without duplicate alerts.",
                ws.base, state_text
            ));
        } else {
            self.widgets.settings_button.set_sensitive(false);
            self.widgets.sync_button.set_sensitive(false);
            self.widgets
                .workspace_title
                .set_text("Select an account profile");
            self.widgets.workspace_meta.set_text("");
        }

        if let Some(err) = error {
            self.widgets.error_label.set_text(&err);
            self.widgets.error_box.set_visible(true);
        } else {
            self.widgets.error_label.set_text("");
            self.widgets.error_box.set_visible(false);
        }
    }

    fn render_inbox(&self) {
        let (todos, selected_todo_id) = {
            let state = self.state.borrow();
            let todos = state
                .selected_workspace_cloned()
                .and_then(|ws| state.inbox_for(&ws).cloned())
                .unwrap_or_default();
            let selected_todo_id = state.selected_todo.as_ref().map(|(_, todo)| todo.id);
            (todos, selected_todo_id)
        };

        self.suppress_selection.set(true);
        clear_list_box(&self.widgets.inbox_list);

        let mut row_to_select = None;
        for todo in todos {
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 3);
            vbox.set_margin_top(6);
            vbox.set_margin_bottom(6);
            vbox.set_margin_start(6);
            vbox.set_margin_end(6);

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let badge = gtk::Label::new(Some(&format!(
                "{} · {}",
                format_todo_action(&todo.action),
                todo.kind.display()
            )));
            badge.set_xalign(0.0);
            badge.set_hexpand(true);
            badge.set_ellipsize(pango::EllipsizeMode::End);
            badge.add_css_class("badge-action");
            top.append(&badge);

            let ts = gtk::Label::new(Some(&todo.created_at));
            ts.add_css_class("dim-caption");
            top.append(&ts);
            vbox.append(&top);

            let target = gtk::Label::new(Some(&format_todo_locator(&todo)));
            target.set_xalign(0.0);
            target.set_ellipsize(pango::EllipsizeMode::End);
            target.add_css_class("dim-caption");
            vbox.append(&target);

            let title = gtk::Label::new(Some(&todo.title));
            title.set_xalign(0.0);
            title.set_wrap(true);
            title.set_ellipsize(pango::EllipsizeMode::End);
            vbox.append(&title);

            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&vbox));
            self.widgets.inbox_list.append(&row);

            if selected_todo_id == Some(todo.id) {
                row_to_select = Some(row);
            }
        }

        if let Some(row) = row_to_select {
            self.widgets.inbox_list.select_row(Some(&row));
        }
        self.suppress_selection.set(false);
    }

    fn render_model_picker(&self) {
        let (items, selected_idx, status, can_select, can_refresh) = {
            let state = self.state.borrow();
            (
                state.model_picker_items(),
                state.selected_model_index(),
                state.model_catalog_status.clone(),
                state.can_select_model(),
                state.can_refresh_models(),
            )
        };

        let needs_model_update = self
            .widgets
            .model_dropdown
            .model()
            .and_then(|m| m.downcast::<gtk::StringList>().ok())
            .is_none_or(|list| {
                list.n_items() as usize != items.len()
                    || items.iter().enumerate().any(|(i, expected)| {
                        list.string(i as u32).as_deref() != Some(expected.as_str())
                    })
            });

        self.suppress_model_selection.set(true);
        if needs_model_update {
            let refs: Vec<&str> = items.iter().map(String::as_str).collect();
            let string_list = gtk::StringList::new(&refs);
            self.widgets.model_dropdown.set_model(Some(&string_list));
        }
        if self.widgets.model_dropdown.selected() != selected_idx {
            self.widgets.model_dropdown.set_selected(selected_idx);
        }
        self.suppress_model_selection.set(false);

        self.widgets.model_dropdown.set_sensitive(can_select);
        self.widgets.btn_refresh_models.set_sensitive(can_refresh);
        self.widgets
            .model_status_label
            .set_text(&format_model_catalog_status(
                &status,
                items.len().saturating_sub(1),
            ));
        if matches!(status, ModelCatalogStatus::Error(_)) {
            self.widgets
                .model_status_label
                .remove_css_class("dim-caption");
            self.widgets.model_status_label.add_css_class("badge-error");
        } else {
            self.widgets
                .model_status_label
                .remove_css_class("badge-error");
            self.widgets.model_status_label.add_css_class("dim-caption");
        }
    }

    fn render_detail(&self) {
        let (selected, detail, loading, target_busy, controls) = {
            let state = self.state.borrow();
            (
                state.selected_todo.clone(),
                state.current_detail.clone(),
                state.detail_loading,
                state.is_selected_target_busy(),
                state.detail_controls(),
            )
        };

        let Some((_, todo)) = selected else {
            self.widgets.detail_empty.set_visible(true);
            self.widgets.detail_container.set_visible(false);
            return;
        };

        self.widgets.detail_empty.set_visible(false);
        self.widgets.detail_container.set_visible(true);

        self.render_model_picker();

        self.widgets.btn_read.set_sensitive(controls.can_read);
        self.widgets.btn_summary.set_sensitive(controls.can_summary);
        self.widgets.btn_source.set_sensitive(controls.can_source);
        self.widgets
            .btn_metadata
            .set_sensitive(controls.can_read && detail.is_some());
        let source = self
            .state
            .borrow()
            .selected_workspace_cloned()
            .filter(|ws| !ws.remote.trim().is_empty());
        self.widgets
            .source_config_label
            .set_text(&format_source_config_label(source.as_ref()));
        self.widgets.btn_draft.set_sensitive(controls.can_draft);
        self.widgets.btn_export.set_sensitive(controls.can_export);
        self.widgets
            .btn_retry_labels
            .set_sensitive(controls.can_retry_labels);
        self.widgets
            .draft_comment_view
            .set_editable(controls.draft_inputs_enabled);
        self.widgets
            .draft_add_entry
            .set_sensitive(controls.draft_inputs_enabled);
        self.widgets
            .draft_remove_entry
            .set_sensitive(controls.draft_inputs_enabled);
        self.widgets
            .accept_button
            .set_sensitive(controls.can_accept);

        let target_label = format_todo_target(&todo);

        if loading {
            self.widgets
                .issue_title
                .set_text(&format!("{target_label} — {} (Loading...)", todo.title));
            self.widgets.issue_link.set_visible(false);
            self.widgets.issue_labels.set_text("");
            self.widgets.status_box.set_visible(false);
            self.widgets
                .btn_retry_labels
                .remove_css_class("suggested-action");
            self.widgets.draft_comment_view.buffer().set_text("");
            self.widgets
                .draft_mentions_label
                .set_text("Detected mentions: (none)");
            self.widgets.draft_add_entry.set_text("");
            self.widgets.draft_remove_entry.set_text("");
            self.widgets.draft_baseline_label.set_text("(none)");
            self.widgets.copy_summary.set_sensitive(false);
            self.widgets.copy_source.set_sensitive(false);
            return;
        }

        if let Some(detail) = detail {
            self.widgets
                .issue_title
                .set_text(&format!("{target_label} — {}", detail.issue.title));

            if detail.issue.web_url.is_empty() {
                self.widgets.issue_link.set_visible(false);
            } else {
                self.widgets.issue_link.set_uri(&detail.issue.web_url);
                self.widgets.issue_link.set_visible(true);
            }

            let labels_text = if detail.issue.labels.is_empty() {
                "(none)".to_owned()
            } else {
                detail.issue.labels.join(", ")
            };
            let assignees_text = if detail.issue.assignees.is_empty() {
                "(none)".to_owned()
            } else {
                detail
                    .issue
                    .assignees
                    .iter()
                    .map(|u| format!("@{}", u.username))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            self.widgets.issue_labels.set_text(&format!(
                "Labels: {labels_text} · Assignees: {assignees_text}"
            ));

            if detail.status.is_empty() {
                self.widgets.status_box.set_visible(false);
            } else {
                self.widgets.status_label.set_text(&detail.status);
                self.widgets.status_box.set_visible(true);
            }

            let labels_pending = detail.labels_pending();
            if labels_pending {
                self.widgets
                    .btn_retry_labels
                    .add_css_class("suggested-action");
            } else {
                self.widgets
                    .btn_retry_labels
                    .remove_css_class("suggested-action");
            }

            if detail.export_path.is_empty() {
                self.widgets
                    .export_path_label
                    .set_text("Markdown export: not exported yet.");
            } else {
                self.widgets
                    .export_path_label
                    .set_text(&format!("Markdown export: {}", detail.export_path));
            }

            if detail.summary.is_empty() {
                self.widgets
                    .summary_label
                    .set_text("No summary yet. Click 'Summarize (AI)' to generate one.");
                self.widgets.copy_summary.set_sensitive(false);
            } else {
                self.widgets.summary_label.set_text(&detail.summary);
                self.widgets
                    .copy_summary
                    .set_sensitive(!detail.summary.trim().is_empty());
            }

            if detail.source.is_empty() {
                self.widgets
                    .source_label
                    .set_text("No source analysis yet.");
                self.widgets.copy_source.set_sensitive(false);
            } else {
                self.widgets.source_label.set_text(&detail.source);
                self.widgets
                    .copy_source
                    .set_sensitive(!detail.source.trim().is_empty());
            }

            self.widgets
                .discussion_label
                .set_text(&format_discussion(&detail));

            if let Some(draft) = &detail.draft {
                self.widgets
                    .draft_comment_view
                    .buffer()
                    .set_text(&draft.comment);
                self.widgets
                    .draft_mentions_label
                    .set_text(&format_detected_mentions(&draft.comment));
                self.widgets.draft_add_entry.set_text(&draft.add.join(", "));
                self.widgets
                    .draft_remove_entry
                    .set_text(&draft.remove.join(", "));
                if draft.expected_labels.is_empty() {
                    self.widgets.draft_baseline_label.set_text("(none)");
                } else {
                    self.widgets
                        .draft_baseline_label
                        .set_text(&draft.expected_labels.join(", "));
                }

                if !detail.draft_editable() {
                    self.widgets
                        .draft_hint_label
                        .set_text(&format!("Draft delivery status: {}", detail.status));
                } else if target_busy {
                    self.widgets.draft_hint_label.set_text(
                        "Action in progress for this target. Editing and sending are disabled until it finishes.",
                    );
                } else {
                    self.widgets.draft_hint_label.set_text(
                        "Local dry run only. Edit comment or labels below, then click Accept & Send to publish to GitLab.",
                    );
                }
            } else {
                self.widgets.draft_comment_view.buffer().set_text("");
                self.widgets
                    .draft_mentions_label
                    .set_text("Detected mentions: (none)");
                self.widgets.draft_add_entry.set_text("");
                self.widgets.draft_remove_entry.set_text("");
                self.widgets.draft_baseline_label.set_text("(none)");
                self.widgets.draft_hint_label.set_text(
                    "No reply draft yet. Click 'Draft Reply (AI)' to prepare a local preview before accepting.",
                );
            }
        } else {
            self.widgets
                .issue_title
                .set_text(&format!("{target_label} — {}", todo.title));
            self.widgets.issue_link.set_visible(false);
            self.widgets
                .issue_labels
                .set_text("Target details not loaded yet.");
            self.widgets.status_box.set_visible(false);
            self.widgets
                .btn_retry_labels
                .remove_css_class("suggested-action");
            self.widgets
                .export_path_label
                .set_text("Markdown export: load details first.");
            self.widgets
                .summary_label
                .set_text("Not run yet. Click 'Summarize (AI)' to fetch and summarize.");
            self.widgets.copy_summary.set_sensitive(false);
            self.widgets
                .source_label
                .set_text("Not run yet. Analyze Source uses the selected profile's repository.");
            self.widgets.copy_source.set_sensitive(false);
            self.widgets.discussion_label.set_text(
                "Only To-Do metadata is stored locally. Click 'Load Details' to fetch the target description and discussion.",
            );
            self.widgets.draft_comment_view.buffer().set_text("");
            self.widgets
                .draft_mentions_label
                .set_text("Detected mentions: (none)");
            self.widgets.draft_add_entry.set_text("");
            self.widgets.draft_remove_entry.set_text("");
            self.widgets.draft_baseline_label.set_text("(none)");
            self.widgets.draft_hint_label.set_text(
                "No reply draft yet. Click 'Draft Reply (AI)' to prepare a local preview before accepting.",
            );
        }
    }

    fn open_ai_disclosure_dialog(
        self: &Rc<Self>,
        ws: Workspace,
        todo: Todo,
        action: Action,
        selected_model: String,
    ) {
        let dialog = gtk::Window::builder()
            .title("AI Data Disclosure")
            .transient_for(&self.window)
            .modal(true)
            .default_width(500)
            .resizable(false)
            .build();

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);

        let heading = gtk::Label::new(Some(&format!(
            "Run {} with local OpenCode?",
            action_display_name(action)
        )));
        heading.set_xalign(0.0);
        heading.add_css_class("section-title");
        content.append(&heading);

        let notice_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        notice_box.add_css_class("disclosure-banner");
        let body = gtk::Label::new(Some(&format_ai_disclosure_body(
            &ws,
            &todo,
            action,
            &selected_model,
        )));
        body.set_xalign(0.0);
        body.set_wrap(true);
        notice_box.append(&body);
        content.append(&notice_box);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let cancel_btn = gtk::Button::with_label("Cancel");
        let confirm_btn = gtk::Button::with_label("Understand & Run");
        confirm_btn.add_css_class("suggested-action");
        buttons.append(&cancel_btn);
        buttons.append(&confirm_btn);
        content.append(&buttons);

        dialog.set_child(Some(&content));

        {
            let dialog = dialog.clone();
            cancel_btn.connect_clicked(move |_| dialog.close());
        }
        {
            let ctx = Rc::clone(self);
            let dialog = dialog.clone();
            confirm_btn.connect_clicked(move |_| {
                ctx.state.borrow_mut().ai_disclosed_workspaces.insert(ws.id);
                dialog.close();
                ctx.spawn_item_action(
                    ws.clone(),
                    todo.clone(),
                    action,
                    Some(selected_model.clone()),
                );
            });
        }

        dialog.present();
    }

    fn open_workspace_dialog(self: &Rc<Self>, initial: Workspace) {
        let is_new = initial.id == 0;
        let initial_had_ai = initial.auto_summary || initial.auto_source || initial.auto_draft;
        let dialog = gtk::Window::builder()
            .title(if is_new {
                "New Account / Source Profile"
            } else {
                "Account / Source Settings"
            })
            .transient_for(&self.window)
            .modal(true)
            .default_width(580)
            .default_height(680)
            .build();

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.set_margin_top(14);
        root.set_margin_bottom(14);
        root.set_margin_start(14);
        root.set_margin_end(14);

        let intro = gtk::Label::new(Some(
            "Monitors all pending To-Dos for the GitLab account (issue assignments/mentions and MR mentions across all projects). \
             Source Analysis reads the optional repository and branch set on this profile. \
             Multiple profiles for the same account share one Inbox without duplicate desktop alerts.",
        ));
        intro.set_xalign(0.0);
        intro.set_wrap(true);
        intro.add_css_class("dim-caption");
        root.append(&intro);

        let form = gtk::Grid::new();
        form.set_row_spacing(8);
        form.set_column_spacing(10);

        let name_entry = make_entry(&initial.name, "e.g. Work GitLab or Backend Source");
        let base_entry = make_entry(&initial.base, "https://gitlab.com");
        if !is_new {
            base_entry.set_sensitive(false);
            base_entry.set_tooltip_text(Some(
                "GitLab instance is fixed once created; add another profile for a different instance.",
            ));
        }

        let token_entry = gtk::PasswordEntry::new();
        token_entry.set_show_peek_icon(true);
        token_entry.set_hexpand(true);
        token_entry.set_placeholder_text(Some(if is_new {
            "GitLab personal access token (stored in Linux Secret Service)"
        } else {
            "Leave blank to keep existing keyring token"
        }));

        let enabled_switch = gtk::Switch::new();
        enabled_switch.set_active(initial.enabled);
        enabled_switch.set_halign(gtk::Align::Start);

        let remote_entry = make_entry(
            &initial.remote,
            "Optional: Git remote URL or local repository path",
        );
        let initial_branch_text = if is_new && initial.remote.is_empty() {
            ""
        } else {
            initial.branch.as_str()
        };
        let branch_entry = make_entry(
            initial_branch_text,
            "Optional: branch name when source remote is set (default: main)",
        );

        let export_entry = make_entry(
            &initial.export_dir,
            "Optional: absolute directory path (default: local app data)",
        );

        let rows: [(&str, gtk::Widget); 7] = [
            ("Display name:", name_entry.clone().upcast()),
            ("GitLab URL:", base_entry.clone().upcast()),
            ("GitLab token:", token_entry.clone().upcast()),
            ("Background sync:", enabled_switch.clone().upcast()),
            ("Source remote (optional):", remote_entry.clone().upcast()),
            ("Remote branch (optional):", branch_entry.clone().upcast()),
            ("Export directory:", export_entry.clone().upcast()),
        ];

        for (idx, (label_text, widget)) in rows.into_iter().enumerate() {
            let label = gtk::Label::new(Some(label_text));
            label.set_xalign(0.0);
            form.attach(&label, 0, idx as i32, 1, 1);
            form.attach(&widget, 1, idx as i32, 1, 1);
        }

        root.append(&form);

        // Advanced optional OpenCode loopback fallback (auto-discovery is the default;
        // manual AI models are chosen per item in the detail view).
        let initial_endpoint_text = initial_fallback_endpoint(&initial, is_new);
        let endpoint_entry = make_entry(
            initial_endpoint_text,
            "Optional: http://127.0.0.1:4096 (standalone OpenCode fallback)",
        );
        let advanced_expander =
            gtk::Expander::new(Some("Advanced: OpenCode loopback fallback (optional)"));
        advanced_expander.set_expanded(!initial_endpoint_text.is_empty());
        let advanced_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        advanced_box.set_margin_top(6);
        advanced_box.set_margin_bottom(4);
        advanced_box.set_margin_start(12);
        advanced_box.set_margin_end(4);
        let advanced_hint = gtk::Label::new(Some(
            "Gitbot discovers the local OpenCode V2 service automatically. Only set a numeric loopback URL here as a fallback for a standalone OpenCode server. Manual AI models are selected per issue or MR in the detail view.",
        ));
        advanced_hint.set_xalign(0.0);
        advanced_hint.set_wrap(true);
        advanced_hint.add_css_class("dim-caption");
        advanced_box.append(&advanced_hint);

        let fallback_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let fallback_label = gtk::Label::new(Some("Fallback endpoint:"));
        fallback_label.set_xalign(0.0);
        fallback_row.append(&fallback_label);
        fallback_row.append(&endpoint_entry);
        advanced_box.append(&fallback_row);
        advanced_expander.set_child(Some(&advanced_box));
        root.append(&advanced_expander);

        let auto_frame = gtk::Frame::new(Some(
            "Account automation (account-only profile takes priority)",
        ));
        let auto_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        auto_box.set_margin_top(8);
        auto_box.set_margin_bottom(8);
        auto_box.set_margin_start(8);
        auto_box.set_margin_end(8);

        let auto_read = gtk::CheckButton::with_label("Auto-load target details");
        auto_read.set_active(initial.auto_read);
        let auto_summary = gtk::CheckButton::with_label("Auto-summarize target (AI / OpenCode)");
        auto_summary.set_active(initial.auto_summary);
        let auto_source = gtk::CheckButton::with_label(
            "Auto-analyze items from any project using this profile’s source (AI / OpenCode)",
        );
        auto_source.set_active(initial.auto_source);
        let auto_draft = gtk::CheckButton::with_label(
            "Auto-draft local reply (AI / OpenCode; never auto-sends)",
        );
        auto_draft.set_active(initial.auto_draft);

        auto_box.append(&auto_read);
        auto_box.append(&auto_summary);
        auto_box.append(&auto_source);
        auto_box.append(&auto_draft);

        let auto_model_note = gtk::Label::new(Some(&if initial.model.trim().is_empty() {
            "Manual AI actions use the model picker in each item detail. Automatic AI only runs when a legacy pinned model is present.".to_owned()
        } else {
            format!(
                "Legacy pinned automation model preserved: {} (manual AI actions use the item detail picker).",
                initial.model.trim()
            )
        }));
        auto_model_note.set_xalign(0.0);
        auto_model_note.set_wrap(true);
        auto_model_note.add_css_class("dim-caption");
        auto_box.append(&auto_model_note);

        auto_frame.set_child(Some(&auto_box));
        root.append(&auto_frame);

        // AI Data Disclosure section (visible whenever any AI toggle is active)
        let disclosure_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        disclosure_box.add_css_class("disclosure-banner");
        let disclosure_text = gtk::Label::new(Some(
            "AI Data Disclosure: Local OpenCode may connect to a remote model provider. \
             When AI automation is enabled, descriptions and comments from any project in this account inbox, plus bounded read-only snippets of this profile's repository, may be sent to the configured provider. GitLab tokens are never sent to OpenCode.",
        ));
        disclosure_text.set_xalign(0.0);
        disclosure_text.set_wrap(true);
        let disclosure_check =
            gtk::CheckButton::with_label("I understand and acknowledge this AI data disclosure");
        disclosure_check.set_active(initial_had_ai && initial.global_ai_opt_in);
        disclosure_box.append(&disclosure_text);
        disclosure_box.append(&disclosure_check);
        disclosure_box.set_visible(initial_had_ai);
        root.append(&disclosure_box);

        {
            let auto_summary_c = auto_summary.clone();
            let auto_source_c = auto_source.clone();
            let auto_draft_c = auto_draft.clone();
            let disclosure_box_c = disclosure_box.clone();
            let disclosure_check_c = disclosure_check.clone();
            let init_summary = initial.auto_summary;
            let init_source = initial.auto_source;
            let init_draft = initial.auto_draft;

            let update_disclosure = move || {
                let any_ai = auto_summary_c.is_active()
                    || auto_source_c.is_active()
                    || auto_draft_c.is_active();
                disclosure_box_c.set_visible(any_ai);
                let newly_enabled = (auto_summary_c.is_active() && !init_summary)
                    || (auto_source_c.is_active() && !init_source)
                    || (auto_draft_c.is_active() && !init_draft);
                if newly_enabled {
                    disclosure_check_c.set_active(false);
                }
            };

            let u1 = update_disclosure.clone();
            auto_summary.connect_toggled(move |_| u1());
            let u2 = update_disclosure.clone();
            auto_source.connect_toggled(move |_| u2());
            let u3 = update_disclosure;
            auto_draft.connect_toggled(move |_| u3());
        }

        let dialog_error = gtk::Label::new(None);
        dialog_error.set_xalign(0.0);
        dialog_error.set_wrap(true);
        dialog_error.add_css_class("badge-error");
        dialog_error.set_visible(false);
        root.append(&dialog_error);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let save_spinner = gtk::Spinner::new();
        save_spinner.set_visible(false);
        let cancel_btn = gtk::Button::with_label("Cancel");
        let save_btn = gtk::Button::with_label("Save");
        let delete_btn = if !is_new {
            let delete = gtk::Button::with_label("Delete profile");
            delete.add_css_class("destructive-action");
            footer.append(&delete);
            let (ctx, parent, ws, error) = (
                self.clone(),
                dialog.clone(),
                initial.clone(),
                dialog_error.clone(),
            );
            let (save_c, cancel_c, spinner_c) =
                (save_btn.clone(), cancel_btn.clone(), save_spinner.clone());
            delete.connect_clicked(move |delete_btn| {
                let confirm = gtk::Dialog::builder()
                    .title("Delete local profile?")
                    .transient_for(&parent)
                    .modal(true)
                    .build();
                confirm.add_button("Cancel", gtk::ResponseType::Cancel);
                confirm.add_button("Delete", gtk::ResponseType::Accept);
                let confirm_body = confirm.content_area();
                confirm_body.set_margin_top(12);
                confirm_body.set_margin_bottom(12);
                confirm_body.set_margin_start(12);
                confirm_body.set_margin_end(12);
                confirm_body.append(&make_body_label(&format!(
                    "Remove '{}' and its stored token? Shared Inbox history, drafts, exports, source repositories, and GitLab items will not be deleted.",
                    ws.name
                )));
                let (ctx, parent, error, id) =
                    (ctx.clone(), parent.clone(), error.clone(), ws.id);
                let (delete_c, save_c, cancel_c, spinner_c) = (
                    delete_btn.clone(),
                    save_c.clone(),
                    cancel_c.clone(),
                    spinner_c.clone(),
                );
                confirm.connect_response(move |confirm, response| {
                    confirm.close();
                    if response != gtk::ResponseType::Accept {
                        return;
                    }
                    {
                        let mut state = ctx.state.borrow_mut();
                        if state.is_workspace_busy(id) {
                            show_dialog_error(
                                &error,
                                "Wait for running profile operations to finish, then try again.",
                            );
                            return;
                        }
                        state.deleting_profiles.insert(id);
                    }
                    error.set_visible(false);
                    delete_c.set_sensitive(false);
                    save_c.set_sensitive(false);
                    cancel_c.set_sensitive(false);
                    spinner_c.set_visible(true);
                    spinner_c.start();

                    let (del_tx, del_rx) = mpsc::channel::<Result<(), String>>();
                    let app = ctx.app.clone();
                    thread::spawn(move || {
                        let res = app.delete_profile(id).map_err(|err| format!("{err:#}"));
                        let _ = del_tx.send(res);
                    });

                    let (ctx_d, parent_d, error_d) =
                        (ctx.clone(), parent.clone(), error.clone());
                    let (delete_d, save_d, cancel_d, spinner_d) = (
                        delete_c.clone(),
                        save_c.clone(),
                        cancel_c.clone(),
                        spinner_c.clone(),
                    );
                    glib::timeout_add_local(Duration::from_millis(50), move || {
                        match del_rx.try_recv() {
                            Ok(Ok(())) => {
                                spinner_d.stop();
                                spinner_d.set_visible(false);
                                parent_d.close();
                                ctx_d.on_profile_deleted(id);
                                glib::ControlFlow::Break
                            }
                            Ok(Err(err)) => {
                                ctx_d.state.borrow_mut().deleting_profiles.remove(&id);
                                spinner_d.stop();
                                spinner_d.set_visible(false);
                                delete_d.set_sensitive(true);
                                save_d.set_sensitive(true);
                                cancel_d.set_sensitive(true);
                                show_dialog_error(&error_d, &err);
                                glib::ControlFlow::Break
                            }
                            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                ctx_d.state.borrow_mut().deleting_profiles.remove(&id);
                                spinner_d.stop();
                                spinner_d.set_visible(false);
                                delete_d.set_sensitive(true);
                                save_d.set_sensitive(true);
                                cancel_d.set_sensitive(true);
                                show_dialog_error(
                                    &error_d,
                                    "Profile delete worker terminated unexpectedly.",
                                );
                                glib::ControlFlow::Break
                            }
                        }
                    });
                });
                confirm.present();
            });
            Some(delete)
        } else {
            None
        };
        save_btn.add_css_class("suggested-action");
        footer.append(&save_spinner);
        footer.append(&cancel_btn);
        footer.append(&save_btn);
        root.append(&footer);

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&root)
            .build();
        dialog.set_child(Some(&scroller));

        {
            let dialog = dialog.clone();
            cancel_btn.connect_clicked(move |_| dialog.close());
        }

        {
            let ctx = Rc::clone(self);
            let dialog = dialog.clone();
            let initial_workspace = initial.clone();
            save_btn.connect_clicked(move |btn| {
                let name = name_entry.text().trim().to_owned();
                let base = base_entry.text().trim().to_owned();
                let token_raw = token_entry.text().to_string();
                let remote = remote_entry.text().trim().to_owned();
                let branch_raw = branch_entry.text().trim().to_owned();

                if name.is_empty() {
                    show_dialog_error(&dialog_error, "Display name is required.");
                    return;
                }
                if base.is_empty() {
                    show_dialog_error(&dialog_error, "GitLab instance URL is required.");
                    return;
                }
                if initial_workspace.id == 0 && token_raw.trim().is_empty() {
                    show_dialog_error(
                        &dialog_error,
                        "A GitLab personal access token is required to add an account profile.",
                    );
                    return;
                }

                let any_ai =
                    auto_summary.is_active() || auto_source.is_active() || auto_draft.is_active();
                if any_ai && !disclosure_check.is_active() {
                    show_dialog_error(
                        &dialog_error,
                        "Please acknowledge the AI data disclosure before enabling AI automation.",
                    );
                    return;
                }

                let workspace = build_saved_workspace(
                    &initial_workspace,
                    WorkspaceFormInput {
                        name,
                        base,
                        enabled: enabled_switch.is_active(),
                        auto_read: auto_read.is_active(),
                        auto_summary: auto_summary.is_active(),
                        auto_source: auto_source.is_active(),
                        auto_draft: auto_draft.is_active(),
                        ai_acknowledged: disclosure_check.is_active(),
                        remote,
                        branch_raw,
                        export_dir: export_entry.text().trim().to_owned(),
                        endpoint: endpoint_entry.text().trim().to_owned(),
                    },
                );
                let token = (!token_raw.trim().is_empty()).then_some(token_raw);

                dialog_error.set_visible(false);
                btn.set_sensitive(false);
                cancel_btn.set_sensitive(false);
                if let Some(delete_btn) = &delete_btn {
                    delete_btn.set_sensitive(false);
                }
                save_spinner.set_visible(true);
                save_spinner.start();

                let (save_tx, save_rx) = mpsc::channel::<Result<Workspace, String>>();
                let app = ctx.app.clone();
                thread::spawn(move || {
                    let res = app.save(workspace, token).map_err(|err| format!("{err:#}"));
                    let _ = save_tx.send(res);
                });

                let ctx_c = Rc::clone(&ctx);
                let dialog_c = dialog.clone();
                let save_btn_c = btn.clone();
                let cancel_btn_c = cancel_btn.clone();
                let delete_btn_c = delete_btn.clone();
                let spinner_c = save_spinner.clone();
                let error_lbl_c = dialog_error.clone();
                let ai_acknowledged = any_ai && disclosure_check.is_active();

                glib::timeout_add_local(Duration::from_millis(50), move || {
                    match save_rx.try_recv() {
                        Ok(Ok(saved)) => {
                            spinner_c.stop();
                            spinner_c.set_visible(false);
                            dialog_c.close();
                            ctx_c.on_workspace_saved(saved, ai_acknowledged);
                            glib::ControlFlow::Break
                        }
                        Ok(Err(err)) => {
                            spinner_c.stop();
                            spinner_c.set_visible(false);
                            save_btn_c.set_sensitive(true);
                            cancel_btn_c.set_sensitive(true);
                            if let Some(delete_btn) = &delete_btn_c {
                                delete_btn.set_sensitive(true);
                            }
                            show_dialog_error(&error_lbl_c, &err);
                            glib::ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            spinner_c.stop();
                            spinner_c.set_visible(false);
                            save_btn_c.set_sensitive(true);
                            cancel_btn_c.set_sensitive(true);
                            if let Some(delete_btn) = &delete_btn_c {
                                delete_btn.set_sensitive(true);
                            }
                            show_dialog_error(
                                &error_lbl_c,
                                "Profile save worker terminated unexpectedly.",
                            );
                            glib::ControlFlow::Break
                        }
                    }
                });
            });
        }

        dialog.present();
    }
}

fn make_entry(value: &str, placeholder: &str) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_text(value);
    entry.set_placeholder_text(Some(placeholder));
    entry.set_hexpand(true);
    entry
}

fn make_body_label(initial: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(initial));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    label.set_margin_start(8);
    label.set_margin_end(8);
    label
}

fn make_section_frame(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Frame {
    let frame = gtk::Frame::new(Some(title));
    frame.set_child(Some(child));
    frame
}

fn make_generated_frame(title: &str, label: &gtk::Label) -> (gtk::Frame, gtk::Button) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_margin_top(4);
    content.set_margin_bottom(4);
    content.set_margin_start(4);
    content.set_margin_end(4);
    let copy = gtk::Button::with_label("Copy");
    copy.set_halign(gtk::Align::End);
    copy.set_sensitive(false);
    let label_for_copy = label.clone();
    copy.connect_clicked(move |button| button.clipboard().set_text(&label_for_copy.text()));
    content.append(&copy);
    content.append(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(125)
            .child(label)
            .build(),
    );
    (make_section_frame(title, &content), copy)
}

fn format_source_config_label(source: Option<&Workspace>) -> String {
    match source {
        Some(ws) => format!(
            "Source checked: {} (branch {}) — profile repository (may differ from this item's GitLab project)",
            ws.remote, ws.branch
        ),
        None => "No source repository configured on this profile (Analyze Source unavailable)."
            .to_owned(),
    }
}

fn show_dialog_error(label: &gtk::Label, message: &str) {
    label.set_text(message);
    label.set_visible(true);
}

fn clear_list_box(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn is_ai_action(action: Action) -> bool {
    matches!(action, Action::Summary | Action::Source | Action::Draft)
}

fn action_display_name(action: Action) -> &'static str {
    match action {
        Action::Automatic => "Auto processing",
        Action::Read => "Loading discussion",
        Action::Summary => "Summarizing",
        Action::Source => "Analyzing source",
        Action::Draft => "Drafting reply",
        Action::Export => "Exporting Markdown",
        Action::RetryLabels => "Retrying labels",
    }
}

fn workspace_account_key(ws: &Workspace) -> AccountKey {
    (ws.base.clone(), ws.account_id)
}

fn todo_target_key(todo: &Todo) -> TargetKey {
    (todo.project_id, todo.kind, todo.iid)
}

fn dedup_automatic_todos(todos: &[Todo]) -> impl Iterator<Item = &Todo> {
    let mut seen = HashSet::new();
    todos
        .iter()
        .filter(move |todo| seen.insert(todo_target_key(todo)))
}

fn format_todo_locator(todo: &Todo) -> String {
    let prefix = match todo.kind {
        ResourceKind::Issue => '#',
        ResourceKind::MergeRequest => '!',
    };
    format!("Project {} · {prefix}{}", todo.project_id, todo.iid)
}

fn format_todo_target(todo: &Todo) -> String {
    format!("{} ({})", format_todo_locator(todo), todo.kind.display())
}

fn format_notification(workspace_name: &str, todo: &Todo) -> (String, String) {
    (
        format!("{} · {}", workspace_name, format_todo_target(todo)),
        format!("{}: {}", format_todo_action(&todo.action), todo.title),
    )
}

fn format_workspace_heading(ws: &Workspace) -> String {
    format!("{} · Account Inbox", ws.name)
}

fn resolve_branch(remote: &str, branch: &str) -> String {
    if !remote.is_empty() && branch.trim().is_empty() {
        "main".into()
    } else {
        branch.trim().into()
    }
}

fn format_todo_action(action: &str) -> &str {
    match action {
        "assigned" => "Assigned",
        "mentioned" => "Mentioned",
        "directly_addressed" => "Directly addressed",
        other => other,
    }
}

fn normalize_model_ids(models: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in models {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == OPENCODE_DEFAULT_LABEL {
            continue;
        }
        let owned = trimmed.to_owned();
        if seen.insert(owned.clone()) {
            out.push(owned);
        }
    }
    out
}

fn format_model_catalog_status(status: &ModelCatalogStatus, model_count: usize) -> String {
    match status {
        ModelCatalogStatus::Idle => {
            "OpenCode default available. Click Refresh models to discover local OpenCode models."
                .to_owned()
        }
        ModelCatalogStatus::Loading => "Discovering local OpenCode V2 models...".to_owned(),
        ModelCatalogStatus::Loaded => match model_count {
            0 => "Local OpenCode V2 connected · using OpenCode default (no models listed)."
                .to_owned(),
            1 => "Local OpenCode V2 connected · 1 model available.".to_owned(),
            n => format!("Local OpenCode V2 connected · {n} models available."),
        },
        ModelCatalogStatus::Error(err) => {
            let trimmed = err.trim().trim_end_matches('.');
            if trimmed.is_empty() {
                "Local OpenCode V2 unavailable. Open OpenCode V2 and click Refresh models."
                    .to_owned()
            } else {
                format!("{trimmed}. Click Refresh models to retry.")
            }
        }
    }
}

fn format_ai_disclosure_body(
    ws: &Workspace,
    todo: &Todo,
    action: Action,
    selected_model: &str,
) -> String {
    let model_display = if selected_model.trim().is_empty() {
        OPENCODE_DEFAULT_LABEL
    } else {
        selected_model.trim()
    };
    let service_display = if ws.endpoint.trim().is_empty() {
        "Auto-discovered local OpenCode V2".to_owned()
    } else {
        format!(
            "Auto-discovered local OpenCode V2 (fallback: {})",
            ws.endpoint.trim()
        )
    };
    let extra = if matches!(action, Action::Source) {
        format!(
            "Selected read-only snippets from {} (branch {}) will also be included.",
            ws.remote, ws.branch
        )
    } else {
        "No repository source code is fetched or sent for this step.".to_owned()
    };

    format!(
        "Profile: {}\nTarget: {}\nOpenCode service: {}\nSelected model: {}\n\n\
         Although OpenCode runs locally on loopback, your selected model provider may be remote. \
         Target descriptions and discussion notes may be transmitted to that provider. {extra}\n\n\
         GitLab tokens are never sent to OpenCode, and the agent runs read-only without shell, file-write, or GitLab write access.",
        ws.name,
        format_todo_target(todo),
        service_display,
        model_display
    )
}

fn initial_fallback_endpoint(initial: &Workspace, is_new: bool) -> &str {
    if is_new { "" } else { initial.endpoint.trim() }
}

fn build_saved_workspace(initial: &Workspace, form: WorkspaceFormInput) -> Workspace {
    let any_ai = form.auto_summary || form.auto_source || form.auto_draft;
    let branch = resolve_branch(&form.remote, &form.branch_raw);
    Workspace {
        id: initial.id,
        name: form.name,
        base: form.base,
        project: initial.project,
        account_id: 0,
        enabled: form.enabled,
        auto_read: form.auto_read,
        auto_summary: form.auto_summary,
        auto_source: form.auto_source,
        auto_draft: form.auto_draft,
        global_ai_opt_in: any_ai && form.ai_acknowledged,
        remote: form.remote,
        branch,
        export_dir: form.export_dir.trim().to_owned(),
        endpoint: form.endpoint.trim().to_owned(),
        model: initial.model.clone(),
    }
}

fn format_auto_flags(ws: &Workspace) -> String {
    let mut flags = Vec::new();
    let auto_ai = ws.global_ai_opt_in && !ws.model.trim().is_empty();
    if ws.auto_read {
        flags.push("Read");
    }
    if auto_ai && ws.auto_summary {
        flags.push("Summary");
    }
    if auto_ai && ws.auto_source {
        flags.push("Source");
    }
    if auto_ai && ws.auto_draft {
        flags.push("Draft");
    }
    if flags.is_empty() {
        "Off".to_owned()
    } else {
        flags.join(", ")
    }
}

fn format_discussion(detail: &Detail) -> String {
    let mut out = String::new();
    if detail.issue.description.trim().is_empty() {
        out.push_str("(No description)");
    } else {
        out.push_str(detail.issue.description.trim());
    }

    if detail.notes.is_empty() {
        out.push_str("\n\n— No discussion comments —");
    } else {
        for note in &detail.notes {
            out.push_str(&format!(
                "\n\n@{}:\n{}",
                note.author.username,
                note.body.trim()
            ));
        }
    }
    out
}

fn parse_label_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn extract_mentions(text: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for cap in MENTIONS.captures_iter(text) {
        let user = cap[1].trim_end_matches('.');
        if !user.is_empty() {
            set.insert(format!("@{user}"));
        }
    }
    set.into_iter().collect()
}

fn format_detected_mentions(text: &str) -> String {
    let mentions = extract_mentions(text);
    if mentions.is_empty() {
        "Detected mentions: (none)".to_owned()
    } else {
        format!("Detected mentions: {}", mentions.join(", "))
    }
}

fn compute_backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(MAX_BACKOFF_SHIFT);
    Duration::from_secs(u64::from(POLL_INTERVAL_SECS) << shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_workspace(id: i64, base: &str, account_id: u64, project: u64) -> Workspace {
        Workspace {
            id,
            name: format!("ws-{id}"),
            base: base.into(),
            project,
            account_id,
            enabled: true,
            ..Workspace::default()
        }
    }

    fn sample_todo(id: u64, project_id: u64, kind: ResourceKind, iid: u64, action: &str) -> Todo {
        Todo {
            id,
            project_id,
            kind,
            iid,
            title: format!("{kind} {project_id}#{iid}"),
            action: action.into(),
            created_at: "2026-12-18T10:00:00Z".into(),
        }
    }

    fn sample_detail(
        project_id: u64,
        iid: u64,
        summary: &str,
        status: &str,
        draft_comment: Option<&str>,
        delivery: serde_json::Value,
    ) -> Detail {
        let draft = draft_comment.map(|comment| {
            serde_json::json!({
                "comment": comment,
                "add": ["triaged"],
                "remove": [],
                "expected_labels": ["bug"]
            })
        });
        serde_json::from_value(serde_json::json!({
            "issue": {
                "iid": iid,
                "project_id": project_id,
                "moved_to_id": null,
                "title": format!("Item {project_id}#{iid}"),
                "description": "Description",
                "web_url": format!("https://gitlab.example/p/{project_id}/-/{iid}"),
                "labels": ["bug"],
                "author": { "id": 1, "username": "alice" },
                "assignees": []
            },
            "notes": [],
            "summary": summary,
            "source": "",
            "draft": draft,
            "export_path": "",
            "status": status,
            "delivery": delivery
        }))
        .expect("valid test detail JSON")
    }

    #[test]
    fn profiles_share_one_poller_per_instance_and_account() {
        let profile = Workspace {
            id: 1,
            account_id: 7,
            project: 42,
            ..Workspace::default()
        };
        let connection = Workspace {
            id: 2,
            project: 0,
            ..profile.clone()
        };
        let other_user = Workspace {
            id: 3,
            account_id: 8,
            ..connection.clone()
        };
        let other_instance = Workspace {
            id: 4,
            base: "https://gitlab.example.test".into(),
            ..connection.clone()
        };
        let mut state = AppState {
            workspaces: vec![
                profile.clone(),
                connection.clone(),
                other_user.clone(),
                other_instance.clone(),
            ],
            ..AppState::default()
        };
        assert_eq!(state.poll_profile(&profile).unwrap().id, 2);
        assert_eq!(
            state
                .account_profiles(&profile)
                .map(|w| w.id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(state.poll_profile(&other_user).unwrap().id, 3);
        assert_eq!(state.poll_profile(&other_instance).unwrap().id, 4);
        assert!(state.begin_poll(&connection));
        assert!(!state.begin_poll(&profile));
        assert!(state.account_is_polling(&profile));
        assert!(!state.account_is_polling(&other_user));
        state.workspaces[1].enabled = false;
        assert_eq!(state.poll_profile(&profile).unwrap().id, 1);
    }

    #[test]
    fn polling_errors_and_backoff_are_keyed_by_account_and_dismissible_from_sibling() {
        let base = "https://gitlab.example";
        let leader = sample_workspace(1, base, 7, 0);
        let sibling = sample_workspace(2, base, 7, 42);
        let other_account = sample_workspace(3, base, 8, 0);
        let other_instance = sample_workspace(4, "https://gitlab.other", 7, 0);

        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![
            leader.clone(),
            sibling.clone(),
            other_account.clone(),
            other_instance.clone(),
        ]);

        let t0 = Instant::now();
        assert!(state.begin_poll(&leader));
        let outcome = state.apply_poll_finished(
            workspace_account_key(&leader),
            Some("HTTP 503".into()),
            None,
            None,
            &[],
            &HashSet::new(),
            t0,
        );
        assert!(outcome.is_selected_account);

        // Error is shared across sibling profiles of the same account and isolated from others.
        assert_eq!(
            state.account_error(&leader),
            Some("HTTP 503 (backing off 60s)")
        );
        assert_eq!(
            state.account_error(&sibling),
            Some("HTTP 503 (backing off 60s)")
        );
        assert_eq!(state.account_error(&other_account), None);
        assert_eq!(state.account_error(&other_instance), None);

        // Disabling the old leader promotes sibling, which must still obey the account backoff.
        let mut disabled_leader = leader.clone();
        disabled_leader.enabled = false;
        state.apply_workspace_saved(disabled_leader, false);
        assert_eq!(state.poll_profile(&sibling).unwrap().id, sibling.id);

        let due_before: Vec<i64> = state
            .due_poll_profiles(false, t0 + Duration::from_secs(30))
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(due_before, vec![other_account.id, other_instance.id]);

        // Once backoff elapses, sibling polls and a second failure escalates to 120s.
        let t1 = t0 + Duration::from_secs(60);
        let due_after: Vec<i64> = state
            .due_poll_profiles(false, t1)
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(
            due_after,
            vec![sibling.id, other_account.id, other_instance.id]
        );
        assert!(state.begin_poll(&sibling));
        state.apply_poll_finished(
            workspace_account_key(&sibling),
            Some("HTTP 503 again".into()),
            None,
            None,
            &[],
            &HashSet::new(),
            t1,
        );
        assert_eq!(
            state.account_error(&leader),
            Some("HTTP 503 again (backing off 120s)")
        );
        assert_eq!(
            state.account_error(&sibling),
            Some("HTTP 503 again (backing off 120s)")
        );

        // Dismissing from the sibling profile clears the error for every profile on that account.
        assert!(state.select_workspace(sibling.id).is_some());
        assert!(state.dismiss_selected_error());
        assert_eq!(state.account_error(&leader), None);
        assert_eq!(state.account_error(&sibling), None);
        assert!(!state.dismiss_selected_error());

        // Manual sync from a sibling clears backoff and starts the active account leader.
        match state.prepare_manual_poll(&leader) {
            ManualPollPlan::Start(chosen) => assert_eq!(chosen.id, sibling.id),
            _ => panic!("expected manual sync to start sibling leader"),
        }
        assert!(state.begin_poll(&sibling));
        let ok_outcome = state.apply_poll_finished(
            workspace_account_key(&sibling),
            None,
            None,
            Some(vec![]),
            &[],
            &HashSet::new(),
            t1 + Duration::from_secs(5),
        );
        assert!(ok_outcome.is_selected_account);
        assert!(
            !state
                .consecutive_poll_failures
                .contains_key(&workspace_account_key(&leader))
        );
        assert!(
            !state
                .backoff_until
                .contains_key(&workspace_account_key(&leader))
        );
    }

    #[test]
    fn busy_target_disables_controls_and_refreshes_draft_across_sibling_todos_and_profiles() {
        let base = "https://gitlab.example";
        let p1 = sample_workspace(1, base, 7, 0);
        let p2 = sample_workspace(2, base, 7, 42);
        let other_acct = sample_workspace(3, base, 8, 42);

        let todo_assigned = sample_todo(101, 42, ResourceKind::Issue, 10, "assigned");
        let todo_mentioned = sample_todo(102, 42, ResourceKind::Issue, 10, "mentioned");
        let todo_mr = sample_todo(103, 42, ResourceKind::MergeRequest, 10, "mentioned");

        let ready_detail = sample_detail(
            42,
            10,
            "Initial summary",
            "",
            Some("Draft reply"),
            serde_json::json!("Ready"),
        );
        let done_detail = sample_detail(
            42,
            10,
            "Initial summary",
            "Comment sent.",
            Some("Draft reply"),
            serde_json::json!("Done"),
        );
        let updated_draft_detail = sample_detail(
            42,
            10,
            "Refreshed summary",
            "",
            Some("Updated draft"),
            serde_json::json!("Ready"),
        );

        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![p1.clone(), p2.clone(), other_acct.clone()]);
        state.apply_inbox_loaded(
            workspace_account_key(&p1),
            Ok(vec![
                todo_assigned.clone(),
                todo_mentioned.clone(),
                todo_mr.clone(),
            ]),
        );
        state.apply_inbox_loaded(
            workspace_account_key(&other_acct),
            Ok(vec![todo_assigned.clone()]),
        );

        // Select Todo #101 on Profile 1 and start Accept on target (42, Issue, 10).
        let (_, _, req1) = state.select_todo(0).unwrap();
        assert!(state.apply_detail_loaded(
            req1,
            workspace_account_key(&p1),
            p1.id,
            todo_assigned.id,
            todo_target_key(&todo_assigned),
            Ok(Some(ready_detail.clone())),
        ));
        assert!(state.detail_controls().can_accept);
        assert!(state.detail_controls().draft_inputs_enabled);

        assert!(state.begin_target_action(&p1, &todo_assigned, "Sending...".into()));
        assert!(state.is_workspace_busy(p1.id));
        assert!(state.is_workspace_busy(p2.id));
        assert!(!state.is_workspace_busy(other_acct.id));

        // Duplicate starts on sibling Todo or sibling profile for the same target are blocked,
        // while a distinct target (MR !10) or distinct account is allowed.
        assert!(!state.begin_target_action(&p1, &todo_mentioned, "Dup".into()));
        assert!(!state.begin_target_action(&p2, &todo_assigned, "Dup".into()));
        assert!(!state.begin_target_action(&p2, &todo_mentioned, "Dup".into()));
        assert!(state.begin_target_action(&other_acct, &todo_assigned, "Other acct".into()));
        state.finish_target_action(
            workspace_account_key(&other_acct),
            todo_target_key(&todo_assigned),
            Ok(()),
            Ok(None),
        );

        // Selecting another Todo (#102) for the same target on Profile 1 keeps all controls disabled.
        let (_, _, req2) = state.select_todo(1).unwrap();
        assert!(state.apply_detail_loaded(
            req2,
            workspace_account_key(&p1),
            p1.id,
            todo_mentioned.id,
            todo_target_key(&todo_mentioned),
            Ok(Some(ready_detail.clone())),
        ));
        let disabled = DetailControls {
            can_read: false,
            can_summary: false,
            can_source: false,
            can_draft: false,
            can_export: false,
            can_retry_labels: false,
            draft_inputs_enabled: false,
            can_accept: false,
        };
        assert!(state.is_selected_target_busy());
        assert_eq!(state.detail_controls(), disabled);

        // Selecting a different target (MR !10) on the same account is NOT blocked.
        let (_, _, req_mr) = state.select_todo(2).unwrap();
        assert!(state.apply_detail_loaded(
            req_mr,
            workspace_account_key(&p1),
            p1.id,
            todo_mr.id,
            todo_target_key(&todo_mr),
            Ok(Some(ready_detail.clone())),
        ));
        assert!(!state.is_selected_target_busy());
        assert!(state.detail_controls().can_read);
        assert!(state.detail_controls().can_accept);

        // Switching to sibling Profile 2 and selecting Todo #102 (same busy target) disables all controls.
        assert!(state.select_workspace(p2.id).is_some());
        let (_, _, req_p2) = state.select_todo(1).unwrap();
        assert!(state.apply_detail_loaded(
            req_p2,
            workspace_account_key(&p2),
            p2.id,
            todo_mentioned.id,
            todo_target_key(&todo_mentioned),
            Ok(Some(ready_detail)),
        ));
        assert!(state.is_selected_target_busy());
        assert_eq!(state.detail_controls(), disabled);

        // Accept finishes on (acct, (42, Issue, 10)): Busy clears on both siblings and Profile 2's
        // Todo #102 refreshes to Delivery::Done instead of showing a stale editable draft.
        let finish = state.finish_target_action(
            workspace_account_key(&p1),
            todo_target_key(&todo_assigned),
            Ok(()),
            Ok(Some(done_detail)),
        );
        assert!(finish.is_selected_account);
        assert!(finish.matches_selected_target);
        assert!(!state.is_workspace_busy(p1.id));
        assert!(!state.is_workspace_busy(p2.id));
        assert!(!state.is_selected_target_busy());
        let detail = state.current_detail.as_ref().unwrap();
        assert_eq!(detail.status, "Comment sent.");
        assert!(!detail.draft_editable());
        let after_done = state.detail_controls();
        assert!(after_done.can_read);
        assert!(after_done.can_export);
        assert!(!after_done.draft_inputs_enabled);
        assert!(!after_done.can_accept);

        // Manual Draft action started on Todo #102 while user switches to Todo #101 also refreshes
        // the shared target and re-enables draft editing & Accept.
        assert!(state.begin_target_action(&p2, &todo_mentioned, "Drafting...".into()));
        let (_, _, _) = state.select_todo(0).unwrap();
        let draft_finish = state.finish_target_action(
            workspace_account_key(&p2),
            todo_target_key(&todo_mentioned),
            Ok(()),
            Ok(Some(updated_draft_detail)),
        );
        assert!(draft_finish.matches_selected_target);
        assert!(!state.detail_loading);
        assert_eq!(
            state
                .current_detail
                .as_ref()
                .unwrap()
                .draft
                .as_ref()
                .unwrap()
                .comment,
            "Updated draft"
        );
        assert!(state.detail_controls().draft_inputs_enabled);
        assert!(state.detail_controls().can_accept);

        assert!(state.begin_target_action(&p2, &todo_mentioned, "Sending...".into()));
        assert!(
            state
                .finish_target_action(
                    workspace_account_key(&p2),
                    todo_target_key(&todo_mentioned),
                    Ok(()),
                    Err("Could not reload saved delivery state".into()),
                )
                .matches_selected_target
        );
        assert!(state.current_detail.is_none());
        assert!(state.detail_controls().can_read);
        assert!(!state.detail_controls().can_accept);
    }

    #[test]
    fn stale_detail_loads_cannot_overwrite_newer_detail_or_action_results() {
        let base = "https://gitlab.example";
        let p1 = sample_workspace(1, base, 7, 0);
        let p2 = sample_workspace(2, base, 7, 42);
        let other = sample_workspace(3, base, 8, 0);

        let todo_a1 = sample_todo(101, 42, ResourceKind::Issue, 10, "assigned");
        let todo_a2 = sample_todo(102, 42, ResourceKind::Issue, 10, "mentioned");
        let todo_b = sample_todo(103, 42, ResourceKind::Issue, 11, "assigned");

        let stale_ready = sample_detail(
            42,
            10,
            "Stale summary",
            "",
            Some("Old draft"),
            serde_json::json!("Ready"),
        );
        let newer_ready = sample_detail(
            42,
            10,
            "Newer summary",
            "",
            Some("Fresh draft"),
            serde_json::json!("Ready"),
        );
        let done_detail = sample_detail(
            42,
            10,
            "Post-accept summary",
            "Comment sent.",
            Some("Fresh draft"),
            serde_json::json!("Done"),
        );

        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![p1.clone(), p2.clone(), other.clone()]);
        state.apply_inbox_loaded(
            workspace_account_key(&p1),
            Ok(vec![todo_a1.clone(), todo_a2.clone(), todo_b.clone()]),
        );

        // 1. Rapid A -> B -> A selection: slow first load cannot overwrite newer load for A.
        let (_, _, req_first) = state.select_todo(0).unwrap();
        let (_, _, _req_b) = state.select_todo(2).unwrap();
        let (_, _, req_latest) = state.select_todo(0).unwrap();

        assert!(state.apply_detail_loaded(
            req_latest,
            workspace_account_key(&p1),
            p1.id,
            todo_a1.id,
            todo_target_key(&todo_a1),
            Ok(Some(newer_ready)),
        ));
        assert!(!state.apply_detail_loaded(
            req_first,
            workspace_account_key(&p1),
            p1.id,
            todo_a1.id,
            todo_target_key(&todo_a1),
            Ok(Some(stale_ready.clone())),
        ));
        assert_eq!(
            state.current_detail.as_ref().unwrap().summary,
            "Newer summary"
        );

        // 2. Accept finishes on target before a sibling profile's in-flight DetailLoaded returns:
        //    the stale pre-Accept DetailLoaded cannot overwrite the post-Accept Done detail.
        assert!(state.begin_target_action(&p1, &todo_a1, "Sending...".into()));
        assert!(state.select_workspace(p2.id).is_some());
        let (_, _, req_sibling_stale) = state.select_todo(1).unwrap();
        assert!(state.detail_loading);

        let finish = state.finish_target_action(
            workspace_account_key(&p1),
            todo_target_key(&todo_a1),
            Ok(()),
            Ok(Some(done_detail)),
        );
        assert!(finish.matches_selected_target);
        assert!(!state.detail_loading);
        assert_eq!(
            state.current_detail.as_ref().unwrap().status,
            "Comment sent."
        );

        assert!(!state.apply_detail_loaded(
            req_sibling_stale,
            workspace_account_key(&p2),
            p2.id,
            todo_a2.id,
            todo_target_key(&todo_a2),
            Ok(Some(stale_ready.clone())),
        ));
        assert_eq!(
            state.current_detail.as_ref().unwrap().status,
            "Comment sent."
        );
        assert!(!state.current_detail.as_ref().unwrap().draft_editable());

        // 3. PollFinished detail refresh bumps request_id so older in-flight detail loads are ignored.
        let (_, _, req_before_poll) = state.select_todo(1).unwrap();
        let mut updated_targets = HashSet::new();
        updated_targets.insert(todo_target_key(&todo_a2));
        let poll_outcome = state.apply_poll_finished(
            workspace_account_key(&p1),
            None,
            None,
            None,
            &[],
            &updated_targets,
            Instant::now(),
        );
        let (refresh_ws, refresh_todo, req_from_poll) = poll_outcome.detail_to_refresh.unwrap();
        assert_eq!(refresh_ws.id, p2.id);
        assert_eq!(refresh_todo.id, todo_a2.id);
        assert_ne!(req_from_poll, req_before_poll);

        let auto_detail =
            sample_detail(42, 10, "Auto summary", "", None, serde_json::json!("Ready"));
        assert!(state.apply_detail_loaded(
            req_from_poll,
            workspace_account_key(&refresh_ws),
            refresh_ws.id,
            refresh_todo.id,
            todo_target_key(&refresh_todo),
            Ok(Some(auto_detail)),
        ));
        assert!(!state.apply_detail_loaded(
            req_before_poll,
            workspace_account_key(&p2),
            p2.id,
            todo_a2.id,
            todo_target_key(&todo_a2),
            Ok(Some(stale_ready)),
        ));
        assert_eq!(
            state.current_detail.as_ref().unwrap().summary,
            "Auto summary"
        );

        // 4. Stale DetailLoaded error after switching accounts does not pollute account errors.
        let (_, _, req_err) = state.select_todo(1).unwrap();
        assert!(state.select_workspace(other.id).is_some());
        assert!(!state.apply_detail_loaded(
            req_err,
            workspace_account_key(&p2),
            p2.id,
            todo_a2.id,
            todo_target_key(&todo_a2),
            Err("stale db error".into()),
        ));
        assert_eq!(state.account_error(&p2), None);
        assert_eq!(state.account_error(&other), None);
    }

    #[test]
    fn initial_inbox_loaded_shares_counts_and_items_with_sibling_profiles() {
        let base = "https://gitlab.example";
        let p1 = sample_workspace(1, base, 7, 0);
        let p2 = sample_workspace(2, base, 7, 42);
        let other_acct = sample_workspace(3, base, 8, 0);
        let other_base = sample_workspace(4, "https://gitlab.other", 7, 0);

        let todos = vec![
            sample_todo(101, 42, ResourceKind::Issue, 10, "assigned"),
            sample_todo(102, 99, ResourceKind::MergeRequest, 5, "mentioned"),
        ];

        let mut state = AppState::default();
        let selected = state.apply_workspaces_loaded(vec![
            p1.clone(),
            p2.clone(),
            other_acct.clone(),
            other_base.clone(),
        ]);
        assert_eq!(selected.unwrap().id, p1.id);

        assert!(state.apply_inbox_loaded(workspace_account_key(&p1), Ok(todos.clone())));
        assert_eq!(state.inbox_count_for(&p1), Some(2));
        assert_eq!(state.inbox_count_for(&p2), Some(2));
        assert_eq!(state.inbox_count_for(&other_acct), None);
        assert_eq!(state.inbox_count_for(&other_base), None);

        // Switching to the sibling profile immediately has the shared inbox ready for selection.
        assert!(state.select_workspace(p2.id).is_some());
        assert_eq!(state.inbox_for(&p2), Some(&todos));
        let (ws, todo, _) = state.select_todo(1).unwrap();
        assert_eq!(ws.id, p2.id);
        assert_eq!(todo.id, 102);
    }

    #[test]
    fn displays_and_deduplicates_targets_by_project_kind_and_iid() {
        let mr = Todo {
            id: 10,
            project_id: 99,
            kind: ResourceKind::MergeRequest,
            iid: 4,
            title: "Review".into(),
            action: "mentioned".into(),
            created_at: String::new(),
        };
        let feed = [
            mr.clone(),
            Todo {
                id: 11,
                ..mr.clone()
            },
            Todo {
                id: 12,
                kind: ResourceKind::Issue,
                ..mr.clone()
            },
            Todo {
                id: 13,
                project_id: 100,
                ..mr.clone()
            },
        ];
        assert_eq!(
            dedup_automatic_todos(&feed)
                .map(|todo| todo.id)
                .collect::<Vec<_>>(),
            vec![10, 12, 13]
        );
        assert!(
            format_notification("Account", &mr)
                .0
                .contains("Project 99 · !4")
        );
    }

    #[test]
    fn parses_labels_and_mentions() {
        assert_eq!(
            parse_label_list(" bug , priority::high ,, triage "),
            vec!["bug", "priority::high", "triage"]
        );
        assert!(parse_label_list(" ,  ").is_empty());

        assert_eq!(
            extract_mentions("Hi @alice, cc @bob. See email test@example.com and @alice again."),
            vec!["@alice", "@bob"]
        );
        assert_eq!(
            format_detected_mentions("No mentions here"),
            "Detected mentions: (none)"
        );
    }

    #[test]
    fn computes_bounded_backoff() {
        assert_eq!(compute_backoff(1), Duration::from_secs(60));
        assert_eq!(compute_backoff(2), Duration::from_secs(120));
        assert_eq!(compute_backoff(5), Duration::from_secs(960));
        assert_eq!(compute_backoff(20), Duration::from_secs(960));
    }

    #[test]
    fn model_catalog_loads_with_stale_guards_and_error_retry() {
        let base = "https://gitlab.example";
        let ws1 = sample_workspace(1, base, 7, 0);
        let ws2 = sample_workspace(2, base, 8, 0);
        let todo = sample_todo(101, 42, ResourceKind::Issue, 10, "assigned");
        let ready_detail = sample_detail(42, 10, "", "", None, serde_json::json!("Ready"));

        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![ws1.clone(), ws2.clone()]);
        state.apply_inbox_loaded(workspace_account_key(&ws1), Ok(vec![todo.clone()]));
        state.apply_inbox_loaded(workspace_account_key(&ws2), Ok(vec![todo.clone()]));

        // Before selecting any item, model catalog cannot load or refresh.
        assert!(state.begin_models_load().is_none());
        assert!(!state.can_select_model());
        assert!(!state.can_refresh_models());
        assert_eq!(
            state.model_picker_items(),
            vec![OPENCODE_DEFAULT_LABEL.to_owned()]
        );

        // Select item and start catalog discovery.
        let (_, _, detail_req) = state.select_todo(0).unwrap();
        let (load_ws, req1) = state.begin_models_load().unwrap();
        assert_eq!(load_ws.id, ws1.id);
        assert_eq!(state.model_catalog_status, ModelCatalogStatus::Loading);
        assert!(!state.can_refresh_models());

        // Start a second refresh before the first returns; first response is stale and ignored.
        let (_, req2) = state.begin_models_load().unwrap();
        assert_ne!(req1, req2);
        assert!(!state.apply_models_loaded(req1, ws1.id, Ok(vec!["stale/model".into()]),));
        assert_eq!(state.model_catalog_status, ModelCatalogStatus::Loading);

        // Latest response populates deduplicated models while keeping "OpenCode default" at index 0.
        assert!(state.apply_models_loaded(
            req2,
            ws1.id,
            Ok(vec![
                " ".into(),
                OPENCODE_DEFAULT_LABEL.into(),
                "anthropic/claude-sonnet-4".into(),
                "openai/gpt-5".into(),
                "anthropic/claude-sonnet-4".into(),
            ]),
        ));
        assert_eq!(state.model_catalog_status, ModelCatalogStatus::Loaded);
        assert!(state.can_refresh_models());
        assert_eq!(
            state.model_picker_items(),
            vec![
                OPENCODE_DEFAULT_LABEL.to_owned(),
                "anthropic/claude-sonnet-4".to_owned(),
                "openai/gpt-5".to_owned(),
            ]
        );
        assert_eq!(state.selected_model_index(), 0);
        assert_eq!(state.snapshot_selected_model(), "");

        // Finish detail loading so picker becomes interactive, then select a model.
        assert!(state.apply_detail_loaded(
            detail_req,
            workspace_account_key(&ws1),
            ws1.id,
            todo.id,
            todo_target_key(&todo),
            Ok(Some(ready_detail)),
        ));
        assert!(state.can_select_model());
        assert!(state.select_model_by_index(2));
        assert_eq!(state.selected_model_index(), 2);
        assert_eq!(state.snapshot_selected_model(), "openai/gpt-5");
        assert!(!state.select_model_by_index(2));

        // Refreshing preserves the selected model when still returned by OpenCode,
        // and falls back to OpenCode default when removed or when OpenCode is unavailable.
        let (_, req3) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(
            req3,
            ws1.id,
            Ok(vec!["openai/gpt-5".into(), "google/gemini-2.5".into()]),
        ));
        assert_eq!(state.selected_model_index(), 1);
        assert_eq!(state.snapshot_selected_model(), "openai/gpt-5");

        let (_, req4) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(
            req4,
            ws1.id,
            Err("No compatible local OpenCode server found. Open OpenCode V2 and retry".into()),
        ));
        assert!(matches!(
            state.model_catalog_status,
            ModelCatalogStatus::Error(_)
        ));
        assert!(state.can_refresh_models());
        assert_eq!(state.selected_model_index(), 0);
        assert_eq!(state.snapshot_selected_model(), "");
        assert_eq!(
            state.model_picker_items(),
            vec![OPENCODE_DEFAULT_LABEL.to_owned()]
        );
        assert!(
            format_model_catalog_status(&state.model_catalog_status, 0)
                .contains("Click Refresh models to retry.")
        );

        // Switching workspaces invalidates in-flight model loads for the old workspace.
        let (_, req5) = state.begin_models_load().unwrap();
        assert!(state.select_workspace(ws2.id).is_some());
        assert_eq!(state.model_catalog_status, ModelCatalogStatus::Idle);
        assert!(!state.apply_models_loaded(req5, ws1.id, Ok(vec!["openai/gpt-5".into()])));
    }

    #[test]
    fn manual_action_plan_snapshots_selected_model_only_for_ai_actions() {
        let ws = sample_workspace(1, "https://gitlab.example", 7, 42);
        let todo = sample_todo(101, 42, ResourceKind::MergeRequest, 9, "mentioned");
        let other = sample_todo(102, 42, ResourceKind::Issue, 10, "assigned");
        let ready_detail = sample_detail(42, 9, "", "", None, serde_json::json!("Ready"));

        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![ws.clone()]);
        state.apply_inbox_loaded(workspace_account_key(&ws), Ok(vec![todo.clone(), other]));
        let (_, _, detail_req) = state.select_todo(0).unwrap();

        // While detail is still loading, manual actions cannot start.
        assert!(state.plan_manual_action(Action::Summary).is_none());

        assert!(state.apply_detail_loaded(
            detail_req,
            workspace_account_key(&ws),
            ws.id,
            todo.id,
            todo_target_key(&todo),
            Ok(Some(ready_detail)),
        ));

        let (_, model_req) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(
            model_req,
            ws.id,
            Ok(vec![
                "anthropic/claude-sonnet-4".into(),
                "openai/gpt-5".into(),
            ]),
        ));

        // Default selection snapshots empty string "" and requires AI disclosure on first use.
        let default_plan = state.plan_manual_action(Action::Summary).unwrap();
        assert_eq!(default_plan.selected_model.as_deref(), Some(""));
        assert!(default_plan.needs_disclosure);

        // Choosing a specific model snapshots that model across Summary/Source/Draft, even if the
        // picker is changed afterwards before the action finishes.
        assert!(state.select_model_by_index(1));
        let source_plan = state.plan_manual_action(Action::Source).unwrap();
        assert_eq!(
            source_plan.selected_model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );
        assert!(source_plan.needs_disclosure);

        assert!(state.select_model_by_index(2));
        assert_eq!(
            source_plan.selected_model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );

        state.ai_disclosed_workspaces.insert(ws.id);
        let draft_plan = state.plan_manual_action(Action::Draft).unwrap();
        assert_eq!(draft_plan.selected_model.as_deref(), Some("openai/gpt-5"));
        assert!(!draft_plan.needs_disclosure);

        // Non-AI manual actions keep selected_model = None and never require AI disclosure.
        for non_ai in [Action::Read, Action::Export, Action::RetryLabels] {
            let plan = state.plan_manual_action(non_ai).unwrap();
            assert_eq!(plan.selected_model, None);
            assert!(!plan.needs_disclosure);
        }

        // Busy target blocks both model selection and new manual actions.
        assert!(state.begin_target_action(&ws, &todo, "Summarizing...".into()));
        assert!(!state.can_select_model());
        assert!(state.plan_manual_action(Action::Summary).is_none());

        // Switching to another inbox item preserves the selected model.
        let (_, _, other_detail_req) = state.select_todo(1).unwrap();
        assert_eq!(state.selected_model_index(), 2);
        assert_eq!(state.snapshot_selected_model(), "openai/gpt-5");
        assert_eq!(draft_plan.selected_model.as_deref(), Some("openai/gpt-5"));

        assert!(state.apply_detail_loaded(
            other_detail_req,
            workspace_account_key(&ws),
            ws.id,
            102,
            (42, ResourceKind::Issue, 10),
            Ok(Some(sample_detail(
                42,
                10,
                "",
                "",
                None,
                serde_json::json!("Ready")
            ))),
        ));
        let next_item_plan = state.plan_manual_action(Action::Summary).unwrap();
        assert_eq!(
            next_item_plan.selected_model.as_deref(),
            Some("openai/gpt-5")
        );
    }

    #[test]
    fn selected_model_persists_across_items_profiles_and_transient_errors() {
        let base = "https://gitlab.example";
        let ws1 = sample_workspace(1, base, 7, 0);
        let ws2 = sample_workspace(2, base, 8, 0);
        let t1 = sample_todo(101, 42, ResourceKind::Issue, 10, "assigned");
        let t2 = sample_todo(102, 42, ResourceKind::Issue, 11, "mentioned");

        let mut state = AppState {
            selected_model: "openai/gpt-5".into(),
            ..AppState::default()
        };
        state.apply_workspaces_loaded(vec![ws1.clone(), ws2.clone()]);
        state.apply_inbox_loaded(
            workspace_account_key(&ws1),
            Ok(vec![t1.clone(), t2.clone()]),
        );
        state.apply_inbox_loaded(workspace_account_key(&ws2), Ok(vec![t1.clone()]));

        // Startup pre-loaded selected_model is restored once catalog loads.
        state.select_todo(0).unwrap();
        let (_, req1) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(
            req1,
            ws1.id,
            Ok(vec![
                "anthropic/claude-sonnet-4".into(),
                "openai/gpt-5".into(),
            ]),
        ));
        assert_eq!(state.selected_model_index(), 2);
        assert_eq!(state.snapshot_selected_model(), "openai/gpt-5");

        // Switching to another inbox item and experiencing a transient OpenCode error keeps the
        // remembered selection so a retry restores it.
        state.select_todo(1).unwrap();
        assert_eq!(state.selected_model_index(), 2);
        let (_, req2) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(req2, ws1.id, Err("temporarily down".into())));
        assert_eq!(state.selected_model, "openai/gpt-5");
        assert_eq!(state.selected_model_index(), 0);
        assert_eq!(state.snapshot_selected_model(), "");

        let (_, req3) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(
            req3,
            ws1.id,
            Ok(vec![
                "anthropic/claude-sonnet-4".into(),
                "openai/gpt-5".into(),
            ]),
        ));
        assert_eq!(state.selected_model_index(), 2);
        assert_eq!(state.snapshot_selected_model(), "openai/gpt-5");

        // Switching profiles resets the catalog, keeps selected_model, and restores it on load.
        assert!(state.select_workspace(ws2.id).is_some());
        assert_eq!(state.selected_model, "openai/gpt-5");
        state.select_todo(0).unwrap();
        let (_, req4) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(req4, ws2.id, Ok(vec!["openai/gpt-5".into()])));
        assert_eq!(state.selected_model_index(), 1);
        assert_eq!(state.snapshot_selected_model(), "openai/gpt-5");

        // If a successful catalog load no longer contains the model, it clears back to default.
        let (_, req5) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(
            req5,
            ws2.id,
            Ok(vec!["anthropic/claude-sonnet-4".into()]),
        ));
        assert_eq!(state.selected_model, "");
        assert_eq!(state.selected_model_index(), 0);
    }

    #[test]
    fn ai_disclosure_shows_selected_model_and_local_service_language() {
        let mut ws = sample_workspace(1, "https://gitlab.example", 7, 42);
        ws.endpoint = String::new();
        let todo = sample_todo(101, 42, ResourceKind::Issue, 12, "assigned");

        let default_body = format_ai_disclosure_body(&ws, &todo, Action::Summary, "");
        assert!(default_body.contains("OpenCode service: Auto-discovered local OpenCode V2\n"));
        assert!(default_body.contains("Selected model: OpenCode default\n"));
        assert!(default_body.contains("No repository source code is fetched or sent"));
        assert!(default_body.contains("GitLab tokens are never sent to OpenCode"));

        ws.endpoint = "http://127.0.0.1:4096".into();
        ws.remote = "/tmp/repo-a".into();
        ws.branch = "release".into();
        let source_body =
            format_ai_disclosure_body(&ws, &todo, Action::Source, "anthropic/claude-sonnet-4");
        assert!(source_body.contains(
            "OpenCode service: Auto-discovered local OpenCode V2 (fallback: http://127.0.0.1:4096)"
        ));
        assert!(source_body.contains("Selected model: anthropic/claude-sonnet-4"));
        assert!(
            source_body.contains("Selected read-only snippets from /tmp/repo-a (branch release)")
        );
    }

    #[test]
    fn settings_save_preserves_legacy_model_and_optional_fallback_endpoint() {
        let fresh = Workspace::default();
        assert_eq!(initial_fallback_endpoint(&fresh, true), "");

        let legacy = Workspace {
            id: 5,
            name: "Work".into(),
            base: "https://gitlab.example".into(),
            project: 0,
            account_id: 9,
            enabled: true,
            auto_read: true,
            auto_summary: true,
            auto_source: false,
            auto_draft: false,
            global_ai_opt_in: true,
            remote: String::new(),
            branch: "main".into(),
            export_dir: "/tmp/exports".into(),
            endpoint: "http://127.0.0.1:4096".into(),
            model: "anthropic/claude-legacy".into(),
        };
        assert_eq!(
            initial_fallback_endpoint(&legacy, false),
            "http://127.0.0.1:4096"
        );
        assert_eq!(format_auto_flags(&legacy), "Read, Summary");

        let saved = build_saved_workspace(
            &legacy,
            WorkspaceFormInput {
                name: "Work Updated".into(),
                base: "https://gitlab.example".into(),
                enabled: true,
                auto_read: true,
                auto_summary: true,
                auto_source: false,
                auto_draft: false,
                ai_acknowledged: true,
                remote: String::new(),
                branch_raw: String::new(),
                export_dir: " /tmp/exports ".into(),
                endpoint: "  ".into(),
            },
        );
        assert_eq!(saved.id, 5);
        assert_eq!(saved.model, "anthropic/claude-legacy");
        assert_eq!(saved.endpoint, "");
        assert!(saved.global_ai_opt_in);

        // Without a legacy pinned model, automatic AI flags are not advertised as active.
        let mut without_legacy_model = saved.clone();
        without_legacy_model.model.clear();
        assert_eq!(format_auto_flags(&without_legacy_model), "Read");

        // Changing the fallback endpoint on the selected profile with an open item requests a model reload.
        let todo = sample_todo(201, 42, ResourceKind::Issue, 1, "assigned");
        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![legacy.clone()]);
        state.apply_inbox_loaded(workspace_account_key(&legacy), Ok(vec![todo]));
        let _ = state.select_todo(0).unwrap();
        let (_, req) = state.begin_models_load().unwrap();
        assert!(state.apply_models_loaded(req, legacy.id, Ok(vec!["openai/gpt-5".into()])));
        assert!(state.select_model_by_index(1));

        assert!(state.apply_workspace_saved(saved.clone(), true));
        assert_eq!(state.model_catalog_status, ModelCatalogStatus::Idle);
        assert_eq!(state.snapshot_selected_model(), "");

        // Saving again with the same endpoint does not force a model reload.
        assert!(!state.apply_workspace_saved(saved, true));
    }

    #[test]
    fn deleting_profiles_updates_selection_preserves_sibling_inbox_and_clears_last() {
        let mut p1 = sample_workspace(1, "https://gitlab.example", 7, 0);
        p1.remote = "/tmp/repo-a".into();
        p1.branch = "main".into();
        let mut p2 = sample_workspace(2, "https://gitlab.example", 7, 0);
        p2.remote = "/tmp/repo-b".into();
        p2.branch = "release".into();
        let todo = sample_todo(99, 50, ResourceKind::Issue, 4, "assigned");
        let acct = workspace_account_key(&p1);

        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![p1.clone(), p2.clone()]);
        state.apply_inbox_loaded(acct.clone(), Ok(vec![todo.clone()]));
        let (sel_ws, sel_todo, req_id) = state.select_todo(0).unwrap();
        assert!(state.apply_detail_loaded(
            req_id,
            acct.clone(),
            sel_ws.id,
            sel_todo.id,
            todo_target_key(&sel_todo),
            Ok(None),
        ));
        assert!(state.detail_controls().can_source);
        assert!(format_source_config_label(Some(&p1)).contains("/tmp/repo-a"));
        assert!(
            format_source_config_label(Some(&p1))
                .contains("may differ from this item's GitLab project")
        );

        // While deletion is in flight, busy/poll guards block concurrent actions.
        state.deleting_profiles.insert(p1.id);
        assert!(state.is_workspace_busy(p1.id));
        assert!(!state.begin_poll(&p1));

        // Deleting p1 promotes p2 and keeps the shared account inbox intact.
        let next = state.apply_profile_deleted(p1.id).unwrap();
        assert_eq!(next.id, p2.id);
        assert_eq!(state.selected_workspace, Some(p2.id));
        assert!(state.inbox_for(&p2).is_some());
        assert_eq!(state.poll_profile(&p2).unwrap().id, p2.id);

        // Deleting the last profile clears selection, inbox, and errors cleanly.
        state.poll_errors.insert(acct, "transient".into());
        assert!(state.apply_profile_deleted(p2.id).is_none());
        assert_eq!(state.selected_workspace, None);
        assert!(state.workspaces.is_empty());
        assert!(state.inboxes.is_empty());
        assert!(state.poll_errors.is_empty());
        assert!(!state.detail_controls().can_source);
        assert!(format_source_config_label(None).contains("Analyze Source unavailable"));
    }
}
