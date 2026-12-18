use crate::state::{
    AppState, DetailControls, ModelCatalogStatus, NotificationPrefs, PopupNotification,
    action_display_name, format_auto_flags, format_detected_mentions, format_discussion,
    format_model_catalog_status, format_source_config_label, format_todo_action,
    format_todo_locator, format_todo_target, format_workspace_heading, is_ai_action, now_millis,
    todo_target_key, workspace_account_key,
};
use gitbot::{
    gitlab::{Issue, Note, ResourceKind, Todo},
    store::{Detail, Draft, Workspace},
    workflow::Action,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceDto {
    pub id: i64,
    pub name: String,
    pub base: String,
    pub project: u64,
    pub account_id: u64,
    pub enabled: bool,
    pub auto_read: bool,
    pub auto_summary: bool,
    pub auto_source: bool,
    pub auto_draft: bool,
    pub global_ai_opt_in: bool,
    pub remote: String,
    pub branch: String,
    pub export_dir: String,
    pub endpoint: String,
    pub model: String,
    pub busy: bool,
    pub polling: bool,
    pub error: Option<String>,
    pub inbox_count: Option<usize>,
    pub heading: String,
    pub monitoring_summary: String,
    pub auto_flags: String,
    pub source_config_label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TodoDto {
    pub id: u64,
    pub project_id: u64,
    pub kind: ResourceKind,
    pub kind_label: String,
    pub iid: u64,
    pub title: String,
    pub action: String,
    pub action_label: String,
    pub locator: String,
    pub target_label: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetailDto {
    pub issue: Issue,
    pub notes: Vec<Note>,
    pub summary: String,
    pub source: String,
    pub draft: Option<Draft>,
    pub export_path: String,
    pub status: String,
    pub labels_pending: bool,
    pub draft_editable: bool,
    pub discussion_text: String,
    pub detected_mentions: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetailControlsDto {
    pub can_read: bool,
    pub can_summary: bool,
    pub can_source: bool,
    pub can_draft: bool,
    pub can_export: bool,
    pub can_retry_labels: bool,
    pub draft_inputs_enabled: bool,
    pub can_accept: bool,
}

impl From<DetailControls> for DetailControlsDto {
    fn from(c: DetailControls) -> Self {
        Self {
            can_read: c.can_read,
            can_summary: c.can_summary,
            can_source: c.can_source,
            can_draft: c.can_draft,
            can_export: c.can_export,
            can_retry_labels: c.can_retry_labels,
            draft_inputs_enabled: c.draft_inputs_enabled,
            can_accept: c.can_accept,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelCatalogDto {
    pub items: Vec<String>,
    pub selected_model: String,
    pub status_text: String,
    pub is_error: bool,
    pub is_loading: bool,
    pub can_select: bool,
    pub can_refresh: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NotificationSnapshot {
    pub prefs: NotificationPrefs,
    pub active_popups: Vec<PopupNotification>,
    pub history: Vec<PopupNotification>,
    pub unread_count: usize,
    pub muted_until_ms: Option<u64>,
    pub is_muted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiSnapshot {
    pub workspaces: Vec<WorkspaceDto>,
    pub selected_workspace_id: Option<i64>,
    pub selected_workspace_error: Option<String>,
    pub inbox: Vec<TodoDto>,
    pub selected_todo_id: Option<u64>,
    pub detail_loading: bool,
    pub selected_target_busy: bool,
    pub current_detail: Option<DetailDto>,
    pub controls: DetailControlsDto,
    pub model_catalog: ModelCatalogDto,
    pub busy_summary: Option<String>,
    pub startup_error: Option<String>,
    pub notifications: NotificationSnapshot,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveWorkspaceInput {
    pub id: i64,
    pub name: String,
    pub base: String,
    pub token: Option<String>,
    pub enabled: bool,
    pub auto_read: bool,
    pub auto_summary: bool,
    pub auto_source: bool,
    pub auto_draft: bool,
    pub ai_acknowledged: bool,
    pub remote: String,
    pub branch: String,
    pub export_dir: String,
    pub endpoint: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcceptDraftInput {
    pub comment: String,
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub expected_labels: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcceptMetadataInput {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub assign: Option<u64>,
    pub expected: Issue,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RunActionResult {
    Started,
    NeedsDisclosure {
        profile_name: String,
        target_label: String,
        action_name: String,
        disclosure_body: String,
    },
    Unavailable,
}

pub fn build_todo_dto(todo: &Todo) -> TodoDto {
    TodoDto {
        id: todo.id,
        project_id: todo.project_id,
        kind: todo.kind,
        kind_label: todo.kind.display().to_owned(),
        iid: todo.iid,
        title: todo.title.clone(),
        action: todo.action.clone(),
        action_label: format_todo_action(&todo.action).to_owned(),
        locator: format_todo_locator(todo),
        target_label: format_todo_target(todo),
        created_at: todo.created_at.clone(),
    }
}

pub fn build_detail_dto(detail: &Detail) -> DetailDto {
    let mentions = detail
        .draft
        .as_ref()
        .map(|d| format_detected_mentions(&d.comment))
        .unwrap_or_else(|| "Detected mentions: (none)".to_owned());
    DetailDto {
        issue: detail.issue.clone(),
        notes: detail.notes.clone(),
        summary: detail.summary.clone(),
        source: detail.source.clone(),
        draft: detail.draft.clone(),
        export_path: detail.export_path.clone(),
        status: detail.status.clone(),
        labels_pending: detail.labels_pending(),
        draft_editable: detail.draft_editable(),
        discussion_text: format_discussion(detail),
        detected_mentions: mentions,
    }
}

pub fn build_notification_snapshot(state: &AppState) -> NotificationSnapshot {
    let now = now_millis();
    NotificationSnapshot {
        prefs: state.notification_prefs.clone(),
        active_popups: state.active_popups.clone(),
        history: state.notification_history.clone(),
        unread_count: state.unread_history_count(),
        muted_until_ms: state.muted_until_ms,
        is_muted: state.is_muted_at(now),
    }
}

pub fn build_ui_snapshot(state: &AppState) -> UiSnapshot {
    let workspaces: Vec<WorkspaceDto> = state
        .workspaces
        .iter()
        .map(|ws| {
            let leader = state.poll_profile(ws);
            let monitoring_summary = leader.map_or_else(
                || "Paused".into(),
                |w| format!("Monitoring via {} · Auto: {}", w.name, format_auto_flags(w)),
            );
            let source_opt = (!ws.remote.trim().is_empty()).then_some(ws);
            WorkspaceDto {
                id: ws.id,
                name: ws.name.clone(),
                base: ws.base.clone(),
                project: ws.project,
                account_id: ws.account_id,
                enabled: ws.enabled,
                auto_read: ws.auto_read,
                auto_summary: ws.auto_summary,
                auto_source: ws.auto_source,
                auto_draft: ws.auto_draft,
                global_ai_opt_in: ws.global_ai_opt_in,
                remote: ws.remote.clone(),
                branch: ws.branch.clone(),
                export_dir: ws.export_dir.clone(),
                endpoint: ws.endpoint.clone(),
                model: ws.model.clone(),
                busy: state.is_workspace_busy(ws.id),
                polling: state.account_is_polling(ws),
                error: state.account_error(ws).map(str::to_owned),
                inbox_count: state.inbox_count_for(ws),
                heading: format_workspace_heading(ws),
                monitoring_summary,
                auto_flags: format_auto_flags(ws),
                source_config_label: format_source_config_label(source_opt),
            }
        })
        .collect();

    let selected_ws = state.selected_workspace_cloned();
    let selected_workspace_error = selected_ws
        .as_ref()
        .and_then(|ws| state.account_error(ws))
        .map(str::to_owned);
    let inbox = selected_ws
        .as_ref()
        .and_then(|ws| state.inbox_for(ws))
        .map(|todos| todos.iter().map(build_todo_dto).collect())
        .unwrap_or_default();

    let model_items = state.model_picker_items();
    let model_catalog = ModelCatalogDto {
        selected_model: state.snapshot_selected_model(),
        status_text: format_model_catalog_status(
            &state.model_catalog_status,
            model_items.len().saturating_sub(1),
        ),
        is_error: matches!(state.model_catalog_status, ModelCatalogStatus::Error(_)),
        is_loading: matches!(state.model_catalog_status, ModelCatalogStatus::Loading),
        can_select: state.can_select_model(),
        can_refresh: state.can_refresh_models(),
        items: model_items,
    };

    UiSnapshot {
        workspaces,
        selected_workspace_id: state.selected_workspace,
        selected_workspace_error,
        inbox,
        selected_todo_id: state.selected_todo.as_ref().map(|(_, t)| t.id),
        detail_loading: state.detail_loading,
        selected_target_busy: state.is_selected_target_busy(),
        current_detail: state.current_detail.as_ref().map(build_detail_dto),
        controls: state.detail_controls().into(),
        model_catalog,
        busy_summary: state.busy_summary(),
        startup_error: state.startup_error.clone(),
        notifications: build_notification_snapshot(state),
    }
}

pub fn make_disclosure_response(
    ws: &Workspace,
    todo: &Todo,
    action: Action,
    disclosure_body: String,
) -> RunActionResult {
    let _ = is_ai_action(action);
    let _ = (workspace_account_key(ws), todo_target_key(todo));
    RunActionResult::NeedsDisclosure {
        profile_name: ws.name.clone(),
        target_label: format_todo_target(todo),
        action_name: action_display_name(action).to_owned(),
        disclosure_body,
    }
}
