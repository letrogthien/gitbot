use gitbot::{
    gitlab::{ResourceKind, Todo},
    store::{Detail, Workspace},
    workflow::Action,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const OPENCODE_DEFAULT_LABEL: &str = "OpenCode default";
pub const POLL_INTERVAL_SECS: u32 = 60;
pub const MAX_BACKOFF_SHIFT: u32 = 4;
pub const MAX_NOTIFICATION_HISTORY: usize = 50;
pub const MAX_VISIBLE_POPUPS: usize = 3;
pub const NOTIFICATION_PREFS_SETTING_KEY: &str = "ui_notification_prefs";

static MENTIONS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\w./-])@([A-Za-z0-9_.-]+)").expect("valid mention regex"));

pub type AccountKey = (String, u64);
pub type TargetKey = (u64, ResourceKind, u64);
pub type AccountTargetKey = (AccountKey, TargetKey);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailControls {
    pub can_read: bool,
    pub can_summary: bool,
    pub can_source: bool,
    pub can_draft: bool,
    pub can_export: bool,
    pub can_retry_labels: bool,
    pub draft_inputs_enabled: bool,
    pub can_accept: bool,
}

pub enum ManualPollPlan {
    Start(Workspace),
    Paused,
    AlreadyPolling,
}

pub struct PollFinishedOutcome {
    #[cfg_attr(not(test), allow(dead_code))]
    pub is_selected_account: bool,
    pub detail_to_refresh: Option<(Workspace, Todo, u64)>,
}

pub struct ActionFinishedOutcome {
    #[cfg_attr(not(test), allow(dead_code))]
    pub is_selected_account: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub matches_selected_target: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum ModelCatalogStatus {
    #[default]
    Idle,
    Loading,
    Loaded,
    Error(String),
}

pub struct ManualActionPlan {
    pub workspace: Workspace,
    pub todo: Todo,
    pub action: Action,
    pub selected_model: Option<String>,
    pub needs_disclosure: bool,
}

pub struct WorkspaceFormInput {
    pub name: String,
    pub base: String,
    pub enabled: bool,
    pub auto_read: bool,
    pub auto_summary: bool,
    pub auto_source: bool,
    pub auto_draft: bool,
    pub ai_acknowledged: bool,
    pub remote: String,
    pub branch_raw: String,
    pub export_dir: String,
    pub endpoint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationMode {
    #[default]
    Both,
    PopupOnly,
    OsOnly,
    Off,
}

impl NotificationMode {
    pub fn shows_popup(self) -> bool {
        matches!(self, Self::Both | Self::PopupOnly)
    }

    pub fn shows_os(self) -> bool {
        matches!(self, Self::Both | Self::OsOnly)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PopupPosition {
    #[default]
    BottomRight,
    TopRight,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPrefs {
    pub mode: NotificationMode,
    pub position: PopupPosition,
    pub auto_dismiss_secs: u32,
}

impl Default for NotificationPrefs {
    fn default() -> Self {
        Self {
            mode: NotificationMode::Both,
            position: PopupPosition::BottomRight,
            auto_dismiss_secs: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupNotification {
    pub id: String,
    pub workspace_id: i64,
    pub workspace_name: String,
    pub account_base: String,
    pub account_id: u64,
    pub todo: Todo,
    pub kind_label: String,
    pub action_label: String,
    pub locator: String,
    pub created_at_ms: u64,
    pub read: bool,
    pub is_test: bool,
}

#[derive(Default)]
pub struct AppState {
    pub workspaces: Vec<Workspace>,
    pub selected_workspace: Option<i64>,
    pub inboxes: HashMap<AccountKey, Vec<Todo>>,
    pub selected_todo: Option<(i64, Todo)>,
    pub current_detail: Option<Detail>,
    pub detail_loading: bool,
    pub detail_request_id: u64,
    pub model_request_id: u64,
    pub model_catalog_status: ModelCatalogStatus,
    pub available_models: Vec<String>,
    pub selected_model: String,
    pub polling_accounts: HashMap<AccountKey, i64>,
    pub busy_actions: HashMap<AccountTargetKey, String>,
    pub account_errors: HashMap<AccountKey, String>,
    pub poll_errors: HashMap<AccountKey, String>,
    pub backoff_until: HashMap<AccountKey, Instant>,
    pub consecutive_poll_failures: HashMap<AccountKey, u32>,
    pub ai_disclosed_workspaces: HashSet<i64>,
    pub deleting_profiles: HashSet<i64>,
    pub notification_prefs: NotificationPrefs,
    pub active_popups: Vec<PopupNotification>,
    pub notification_history: Vec<PopupNotification>,
    pub muted_until_ms: Option<u64>,
    pub popup_seq: u64,
    pub startup_error: Option<String>,
}

impl AppState {
    pub fn account_profiles<'a>(
        &'a self,
        profile: &Workspace,
    ) -> impl Iterator<Item = &'a Workspace> + 'a {
        let base = profile.base.clone();
        let account_id = profile.account_id;
        self.workspaces
            .iter()
            .filter(move |w| w.base == base && w.account_id == account_id)
    }

    pub fn poll_profile(&self, profile: &Workspace) -> Option<&Workspace> {
        self.account_profiles(profile)
            .filter(|w| w.enabled)
            .min_by_key(|w| (w.project != 0, w.id))
    }

    pub fn account_is_polling(&self, profile: &Workspace) -> bool {
        self.polling_accounts
            .contains_key(&workspace_account_key(profile))
    }

    pub fn selected_workspace_cloned(&self) -> Option<Workspace> {
        let id = self.selected_workspace?;
        self.workspaces.iter().find(|w| w.id == id).cloned()
    }

    pub fn selected_account_key(&self) -> Option<AccountKey> {
        self.selected_workspace_cloned()
            .as_ref()
            .map(workspace_account_key)
    }

    pub fn selected_target_key(&self) -> Option<AccountTargetKey> {
        let (ws_id, todo) = self.selected_todo.as_ref()?;
        let ws = self.workspace_by_id(*ws_id)?;
        Some((workspace_account_key(&ws), todo_target_key(todo)))
    }

    pub fn workspace_by_id(&self, id: i64) -> Option<Workspace> {
        self.workspaces.iter().find(|w| w.id == id).cloned()
    }

    pub fn account_error(&self, profile: &Workspace) -> Option<&str> {
        let key = workspace_account_key(profile);
        self.account_errors
            .get(&key)
            .or_else(|| self.poll_errors.get(&key))
            .map(String::as_str)
    }

    pub fn inbox_for(&self, profile: &Workspace) -> Option<&Vec<Todo>> {
        self.inboxes.get(&workspace_account_key(profile))
    }

    pub fn inbox_count_for(&self, profile: &Workspace) -> Option<usize> {
        self.inbox_for(profile).map(Vec::len)
    }

    pub fn is_target_busy(&self, account: &AccountKey, target: TargetKey) -> bool {
        self.busy_actions
            .keys()
            .any(|(acct, tgt)| acct == account && *tgt == target)
    }

    pub fn is_account_busy(&self, account: &AccountKey) -> bool {
        self.polling_accounts.contains_key(account)
            || self.busy_actions.keys().any(|(acct, _)| acct == account)
    }

    pub fn is_workspace_busy(&self, workspace_id: i64) -> bool {
        self.deleting_profiles.contains(&workspace_id)
            || self
                .workspace_by_id(workspace_id)
                .is_some_and(|w| self.is_account_busy(&workspace_account_key(&w)))
    }

    pub fn is_selected_target_busy(&self) -> bool {
        self.selected_target_key()
            .is_some_and(|(account, target)| self.is_target_busy(&account, target))
    }

    pub fn busy_summary(&self) -> Option<String> {
        if let Some(label) = self.busy_actions.values().next() {
            Some(label.clone())
        } else if !self.polling_accounts.is_empty() {
            let count = self.polling_accounts.len();
            if count == 1 {
                let ws_id = *self.polling_accounts.values().next().unwrap();
                let name = self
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
    }

    pub fn detail_controls(&self) -> DetailControls {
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

    pub fn bump_detail_request_id(&mut self) -> u64 {
        self.detail_request_id = self.detail_request_id.wrapping_add(1);
        self.detail_request_id
    }

    pub fn bump_model_request_id(&mut self) -> u64 {
        self.model_request_id = self.model_request_id.wrapping_add(1);
        self.model_request_id
    }

    pub fn reset_model_catalog(&mut self) {
        self.bump_model_request_id();
        self.model_catalog_status = ModelCatalogStatus::Idle;
        self.available_models.clear();
    }

    pub fn begin_models_load(&mut self) -> Option<(Workspace, u64)> {
        let ws = self.selected_workspace_cloned()?;
        let (todo_ws_id, _) = self.selected_todo.as_ref()?;
        if *todo_ws_id != ws.id {
            return None;
        }
        self.model_catalog_status = ModelCatalogStatus::Loading;
        let request_id = self.bump_model_request_id();
        Some((ws, request_id))
    }

    pub fn apply_models_loaded(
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

    pub fn model_picker_items(&self) -> Vec<String> {
        let mut items = Vec::with_capacity(self.available_models.len() + 1);
        items.push(OPENCODE_DEFAULT_LABEL.to_owned());
        items.extend(self.available_models.iter().cloned());
        items
    }

    pub fn select_model_by_id(&mut self, model: &str) -> bool {
        let trimmed = model.trim();
        let next = if trimmed.is_empty() || trimmed == OPENCODE_DEFAULT_LABEL {
            String::new()
        } else if self.available_models.iter().any(|m| m == trimmed) {
            trimmed.to_owned()
        } else {
            return false;
        };
        if self.selected_model == next {
            return false;
        }
        self.selected_model = next;
        true
    }

    pub fn snapshot_selected_model(&self) -> String {
        if self.selected_model.is_empty() || !self.available_models.contains(&self.selected_model) {
            String::new()
        } else {
            self.selected_model.clone()
        }
    }

    pub fn can_select_model(&self) -> bool {
        self.selected_todo.is_some() && !self.detail_loading && !self.is_selected_target_busy()
    }

    pub fn can_refresh_models(&self) -> bool {
        self.selected_todo.is_some()
            && !matches!(self.model_catalog_status, ModelCatalogStatus::Loading)
    }

    pub fn plan_manual_action(&self, action: Action) -> Option<ManualActionPlan> {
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

    pub fn clear_selected_todo(&mut self) {
        self.selected_todo = None;
        self.current_detail = None;
        self.detail_loading = false;
        self.bump_detail_request_id();
        self.reset_model_catalog();
    }

    pub fn select_workspace(&mut self, workspace_id: i64) -> Option<Workspace> {
        let ws = self.workspace_by_id(workspace_id)?;
        if self.selected_workspace == Some(ws.id) {
            return None;
        }
        self.selected_workspace = Some(ws.id);
        self.clear_selected_todo();
        Some(ws)
    }

    #[cfg(test)]
    pub fn select_todo(&mut self, idx: usize) -> Option<(Workspace, Todo, u64)> {
        let ws = self.selected_workspace_cloned()?;
        let todo = self.inbox_for(&ws)?.get(idx)?.clone();
        self.selected_todo = Some((ws.id, todo.clone()));
        self.current_detail = None;
        self.detail_loading = true;
        let request_id = self.bump_detail_request_id();
        Some((ws, todo, request_id))
    }

    pub fn select_todo_by_id(&mut self, todo_id: u64) -> Option<(Workspace, Todo, u64)> {
        let ws = self.selected_workspace_cloned()?;
        let todo = self
            .inbox_for(&ws)?
            .iter()
            .find(|t| t.id == todo_id)?
            .clone();
        self.selected_todo = Some((ws.id, todo.clone()));
        self.current_detail = None;
        self.detail_loading = true;
        let request_id = self.bump_detail_request_id();
        Some((ws, todo, request_id))
    }

    pub fn find_workspace_for_notification(
        &self,
        workspace_id: i64,
        account_base: &str,
        account_id: u64,
    ) -> Option<Workspace> {
        self.workspace_by_id(workspace_id).or_else(|| {
            self.workspaces
                .iter()
                .find(|w| w.base == account_base && w.account_id == account_id)
                .cloned()
        })
    }

    pub fn dismiss_selected_error(&mut self) -> bool {
        let Some(key) = self.selected_account_key() else {
            return false;
        };
        let action_error = self.account_errors.remove(&key);
        let poll_error = self.poll_errors.remove(&key);
        action_error.is_some() || poll_error.is_some()
    }

    pub fn due_poll_profiles(&self, force: bool, now: Instant) -> Vec<Workspace> {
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

    pub fn prepare_manual_poll(&mut self, ws: &Workspace) -> ManualPollPlan {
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

    pub fn begin_poll(&mut self, ws: &Workspace) -> bool {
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

    pub fn begin_target_action(&mut self, ws: &Workspace, todo: &Todo, label: String) -> bool {
        let key = (workspace_account_key(ws), todo_target_key(todo));
        if self.busy_actions.contains_key(&key) {
            return false;
        }
        self.busy_actions.insert(key, label);
        true
    }

    pub fn apply_workspaces_loaded(&mut self, workspaces: Vec<Workspace>) -> Option<Workspace> {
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

    pub fn apply_inbox_loaded(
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

    pub fn apply_detail_loaded(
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

    pub fn apply_poll_discovered(
        &mut self,
        account_key: AccountKey,
        inbox: Option<Vec<Todo>>,
    ) -> bool {
        if let Some(todos) = inbox {
            self.inboxes.insert(account_key.clone(), todos);
        }
        self.selected_account_key().as_ref() == Some(&account_key)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_poll_finished(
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

    pub fn finish_target_action(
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

    pub fn apply_workspace_saved(&mut self, saved: Workspace, ai_acknowledged: bool) -> bool {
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

    pub fn apply_profile_deleted(&mut self, id: i64) -> Option<Workspace> {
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

    pub fn is_muted_at(&self, now_ms: u64) -> bool {
        self.muted_until_ms.is_some_and(|until| now_ms < until)
    }

    pub fn snooze_for_minutes(&mut self, minutes: u64, now_ms: u64) {
        self.muted_until_ms = Some(now_ms.saturating_add(minutes.saturating_mul(60_000)));
        self.active_popups.clear();
    }

    pub fn clear_snooze(&mut self) {
        self.muted_until_ms = None;
    }

    pub fn push_discovered_notifications(
        &mut self,
        workspace: &Workspace,
        todos: &[Todo],
        now_ms: u64,
    ) -> Vec<PopupNotification> {
        let mut created = Vec::with_capacity(todos.len());
        for todo in todos {
            let item = build_popup_notification(workspace, todo, now_ms, false, None);
            self.insert_notification_item(item.clone(), !self.is_muted_at(now_ms));
            created.push(item);
        }
        created
    }

    pub fn push_test_notification(&mut self, now_ms: u64) -> PopupNotification {
        self.popup_seq = self.popup_seq.wrapping_add(1);
        let seq = self.popup_seq;
        let ws = self
            .selected_workspace_cloned()
            .unwrap_or_else(|| Workspace {
                id: 0,
                name: "Demo GitLab".into(),
                base: "https://gitlab.com".into(),
                ..Workspace::default()
            });
        let sample_todo = self
            .selected_todo
            .as_ref()
            .map(|(_, t)| t.clone())
            .or_else(|| self.inbox_for(&ws).and_then(|list| list.first().cloned()))
            .unwrap_or_else(|| Todo {
                id: 900_000 + seq,
                project_id: 42,
                kind: if seq.is_multiple_of(2) {
                    ResourceKind::MergeRequest
                } else {
                    ResourceKind::Issue
                },
                iid: 100 + seq,
                title: "Preview: Notification popup with quick actions and snooze".into(),
                action: if seq.is_multiple_of(2) {
                    "mentioned".into()
                } else {
                    "assigned".into()
                },
                created_at: "just now".into(),
            });
        let item = build_popup_notification(
            &ws,
            &sample_todo,
            now_ms,
            true,
            Some(format!("gitbot-test-{seq}")),
        );
        self.insert_notification_item(item.clone(), self.notification_prefs.mode.shows_popup());
        item
    }

    fn insert_notification_item(&mut self, item: PopupNotification, show_in_popup: bool) {
        if show_in_popup && self.notification_prefs.mode.shows_popup() {
            self.active_popups.retain(|existing| existing.id != item.id);
            self.active_popups.insert(0, item.clone());
        }
        if !item.is_test {
            self.notification_history
                .retain(|existing| existing.id != item.id);
            self.notification_history.insert(0, item);
            if self.notification_history.len() > MAX_NOTIFICATION_HISTORY {
                self.notification_history.truncate(MAX_NOTIFICATION_HISTORY);
            }
        }
    }

    pub fn dismiss_popup(&mut self, id: &str) -> bool {
        let before = self.active_popups.len();
        self.active_popups.retain(|p| p.id != id);
        self.active_popups.len() != before
    }

    pub fn dismiss_all_popups(&mut self) {
        self.active_popups.clear();
    }

    pub fn mark_history_read(&mut self) {
        for item in &mut self.notification_history {
            item.read = true;
        }
    }

    pub fn mark_notification_read(&mut self, id: &str) {
        for item in &mut self.notification_history {
            if item.id == id {
                item.read = true;
            }
        }
    }

    pub fn clear_history(&mut self) {
        self.notification_history.clear();
    }

    pub fn unread_history_count(&self) -> usize {
        self.notification_history.iter().filter(|n| !n.read).count()
    }
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub fn build_popup_notification(
    workspace: &Workspace,
    todo: &Todo,
    created_at_ms: u64,
    is_test: bool,
    override_id: Option<String>,
) -> PopupNotification {
    let id = override_id.unwrap_or_else(|| format!("gitbot-ws-{}-todo-{}", workspace.id, todo.id));
    PopupNotification {
        id,
        workspace_id: workspace.id,
        workspace_name: workspace.name.clone(),
        account_base: workspace.base.clone(),
        account_id: workspace.account_id,
        todo: todo.clone(),
        kind_label: match todo.kind {
            ResourceKind::Issue => "Issue".to_owned(),
            ResourceKind::MergeRequest => "MR".to_owned(),
        },
        action_label: format_todo_action(&todo.action).to_owned(),
        locator: format_todo_locator(todo),
        created_at_ms,
        read: false,
        is_test,
    }
}

pub fn format_os_notification_batch(workspace_name: &str, todos: &[Todo]) -> Vec<(String, String)> {
    if todos.is_empty() {
        return Vec::new();
    }
    if todos.len() <= 2 {
        return todos
            .iter()
            .map(|todo| format_notification(workspace_name, todo))
            .collect();
    }
    let count = todos.len();
    let preview = todos
        .iter()
        .take(2)
        .map(|todo| {
            format!(
                "• {} ({}): {}",
                format_todo_locator(todo),
                format_todo_action(&todo.action),
                todo.title
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let remaining = count - 2;
    vec![(
        format!("{workspace_name} · {count} new To-Dos"),
        format!("{preview}\n… and {remaining} more in GitLab Inbox"),
    )]
}

pub fn format_source_config_label(source: Option<&Workspace>) -> String {
    match source {
        Some(ws) => format!(
            "Source checked: {} (branch {}) — profile repository (may differ from this item's GitLab project)",
            ws.remote, ws.branch
        ),
        None => "No source repository configured on this profile (Analyze Source unavailable)."
            .to_owned(),
    }
}

pub fn is_ai_action(action: Action) -> bool {
    matches!(action, Action::Summary | Action::Source | Action::Draft)
}

pub fn action_display_name(action: Action) -> &'static str {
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

pub fn workspace_account_key(ws: &Workspace) -> AccountKey {
    (ws.base.clone(), ws.account_id)
}

pub fn todo_target_key(todo: &Todo) -> TargetKey {
    (todo.project_id, todo.kind, todo.iid)
}

pub fn dedup_automatic_todos(todos: &[Todo]) -> impl Iterator<Item = &Todo> {
    let mut seen = HashSet::new();
    todos
        .iter()
        .filter(move |todo| seen.insert(todo_target_key(todo)))
}

pub fn format_todo_locator(todo: &Todo) -> String {
    let prefix = match todo.kind {
        ResourceKind::Issue => '#',
        ResourceKind::MergeRequest => '!',
    };
    format!("Project {} · {prefix}{}", todo.project_id, todo.iid)
}

pub fn format_todo_target(todo: &Todo) -> String {
    format!("{} ({})", format_todo_locator(todo), todo.kind.display())
}

pub fn format_notification(workspace_name: &str, todo: &Todo) -> (String, String) {
    (
        format!("{} · {}", workspace_name, format_todo_target(todo)),
        format!("{}: {}", format_todo_action(&todo.action), todo.title),
    )
}

pub fn format_workspace_heading(ws: &Workspace) -> String {
    format!("{} · Account Inbox", ws.name)
}

pub fn resolve_branch(remote: &str, branch: &str) -> String {
    if !remote.is_empty() && branch.trim().is_empty() {
        "main".into()
    } else {
        branch.trim().into()
    }
}

pub fn format_todo_action(action: &str) -> &str {
    match action {
        "assigned" => "Assigned",
        "mentioned" => "Mentioned",
        "directly_addressed" => "Directly addressed",
        other => other,
    }
}

pub fn normalize_model_ids(models: Vec<String>) -> Vec<String> {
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

pub fn format_model_catalog_status(status: &ModelCatalogStatus, model_count: usize) -> String {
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

pub fn format_ai_disclosure_body(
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

pub fn build_saved_workspace(initial: &Workspace, form: WorkspaceFormInput) -> Workspace {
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

pub fn format_auto_flags(ws: &Workspace) -> String {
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

pub fn format_discussion(detail: &Detail) -> String {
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

pub fn extract_mentions(text: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for cap in MENTIONS.captures_iter(text) {
        let user = cap[1].trim_end_matches('.');
        if !user.is_empty() {
            set.insert(format!("@{user}"));
        }
    }
    set.into_iter().collect()
}

pub fn format_detected_mentions(text: &str) -> String {
    let mentions = extract_mentions(text);
    if mentions.is_empty() {
        "Detected mentions: (none)".to_owned()
    } else {
        format!("Detected mentions: {}", mentions.join(", "))
    }
}

pub fn compute_backoff(failures: u32) -> Duration {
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

        assert!(state.select_workspace(sibling.id).is_some());
        assert!(state.dismiss_selected_error());
        assert_eq!(state.account_error(&leader), None);
        assert_eq!(state.account_error(&sibling), None);
        assert!(!state.dismiss_selected_error());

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
        assert!(!state.apply_detail_loaded(
            req_sibling_stale,
            workspace_account_key(&p2),
            p2.id,
            todo_a2.id,
            todo_target_key(&todo_a2),
            Ok(Some(stale_ready)),
        ));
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

        let (_, _, detail_req) = state.select_todo(0).unwrap();
        let (_, req1) = state.begin_models_load().unwrap();
        let (_, req2) = state.begin_models_load().unwrap();
        assert!(!state.apply_models_loaded(req1, ws1.id, Ok(vec!["stale/model".into()])));
        assert!(state.apply_models_loaded(
            req2,
            ws1.id,
            Ok(vec![
                "anthropic/claude-sonnet-4".into(),
                "openai/gpt-5".into()
            ]),
        ));
        assert!(state.apply_detail_loaded(
            detail_req,
            workspace_account_key(&ws1),
            ws1.id,
            todo.id,
            todo_target_key(&todo),
            Ok(Some(ready_detail)),
        ));
        assert!(state.select_model_by_id("openai/gpt-5"));
        assert_eq!(state.snapshot_selected_model(), "openai/gpt-5");
    }

    #[test]
    fn notifications_group_snooze_and_track_history() {
        let ws = sample_workspace(1, "https://gitlab.com", 7, 0);
        let t1 = sample_todo(1, 10, ResourceKind::Issue, 5, "assigned");
        let t2 = sample_todo(2, 10, ResourceKind::MergeRequest, 9, "mentioned");
        let t3 = sample_todo(3, 11, ResourceKind::Issue, 12, "directly_addressed");

        // OS notification batching: <= 2 items are individual, > 2 are grouped into 1 summary.
        assert_eq!(
            format_os_notification_batch(&ws.name, &[t1.clone(), t2.clone()]).len(),
            2
        );
        let grouped = format_os_notification_batch(&ws.name, &[t1.clone(), t2.clone(), t3.clone()]);
        assert_eq!(grouped.len(), 1);
        assert!(grouped[0].0.contains("3 new To-Dos"));
        assert!(grouped[0].1.contains("and 1 more"));

        // Pushing notifications populates active popups and unread history.
        let mut state = AppState::default();
        state.push_discovered_notifications(&ws, &[t1.clone(), t2.clone()], 1_000);
        assert_eq!(state.active_popups.len(), 2);
        assert_eq!(state.notification_history.len(), 2);
        assert_eq!(state.unread_history_count(), 2);

        // Snooze clears active popups and suppresses popup queueing while muted,
        // but still records items in inbox history and allows manual test popups.
        state.snooze_for_minutes(15, 2_000);
        assert!(state.is_muted_at(2_000 + 60_000));
        assert!(state.active_popups.is_empty());
        state.push_discovered_notifications(&ws, &[t3], 3_000);
        assert!(state.active_popups.is_empty());
        assert_eq!(state.notification_history.len(), 3);

        let test_item = state.push_test_notification(4_000);
        assert_eq!(state.active_popups.len(), 1);
        assert!(test_item.is_test);
        // Test notifications do not clutter persistent unread history.
        assert_eq!(state.notification_history.len(), 3);

        assert!(state.dismiss_popup(&test_item.id));
        assert!(state.active_popups.is_empty());
        state.mark_history_read();
        assert_eq!(state.unread_history_count(), 0);
    }

    #[test]
    fn deleting_profiles_updates_selection_and_clears_last() {
        let p1 = sample_workspace(1, "https://gitlab.example", 7, 0);
        let p2 = sample_workspace(2, "https://gitlab.example", 7, 0);
        let todo = sample_todo(99, 50, ResourceKind::Issue, 4, "assigned");
        let acct = workspace_account_key(&p1);

        let mut state = AppState::default();
        state.apply_workspaces_loaded(vec![p1.clone(), p2.clone()]);
        state.apply_inbox_loaded(acct.clone(), Ok(vec![todo]));

        let next = state.apply_profile_deleted(p1.id).unwrap();
        assert_eq!(next.id, p2.id);
        assert!(state.inbox_for(&p2).is_some());

        state.poll_errors.insert(acct, "transient".into());
        assert!(state.apply_profile_deleted(p2.id).is_none());
        assert!(state.workspaces.is_empty());
        assert!(state.inboxes.is_empty());
        assert!(state.poll_errors.is_empty());
    }
}
