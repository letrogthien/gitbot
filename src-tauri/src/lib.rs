mod dto;
mod notifications;
mod state;

use crate::{
    dto::{
        AcceptDraftInput, AcceptMetadataInput, NotificationSnapshot, RunActionResult,
        SaveWorkspaceInput, UiSnapshot, build_notification_snapshot, build_ui_snapshot,
        make_disclosure_response,
    },
    state::{
        AccountKey, AppState, ManualPollPlan, NOTIFICATION_PREFS_SETTING_KEY, NotificationPrefs,
        POLL_INTERVAL_SECS, WorkspaceFormInput, action_display_name, build_saved_workspace,
        dedup_automatic_todos, format_ai_disclosure_body, format_todo_locator, format_todo_target,
        now_millis, todo_target_key, workspace_account_key,
    },
};
use gitbot::{
    gitlab::Todo,
    store::{Draft, Workspace},
    workflow::{Action, App, MetadataEdit},
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

struct Controller {
    core: Result<App, String>,
    state: Mutex<AppState>,
}

impl Controller {
    fn snapshot(&self) -> UiSnapshot {
        let state = self.state.lock().expect("state lock poisoned");
        build_ui_snapshot(&state)
    }

    fn notification_snapshot(&self) -> NotificationSnapshot {
        let state = self.state.lock().expect("state lock poisoned");
        build_notification_snapshot(&state)
    }
}

fn emit_state(app: &AppHandle, ctrl: &Controller) {
    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
}

fn emit_state_and_notifications(app: &AppHandle, ctrl: &Controller) {
    let snapshot = ctrl.snapshot();
    notifications::sync_popup_window(app, &snapshot.notifications);
    let _ = app.emit("state://updated", &snapshot);
}

fn parse_action(action: &str) -> Result<Action, String> {
    match action {
        "read" => Ok(Action::Read),
        "summary" => Ok(Action::Summary),
        "source" => Ok(Action::Source),
        "draft" => Ok(Action::Draft),
        "export" => Ok(Action::Export),
        "retry_labels" => Ok(Action::RetryLabels),
        other => Err(format!("Unknown action: {other}")),
    }
}

fn spawn_load_inbox(app: AppHandle, ctrl: Arc<Controller>, core: App, ws: Workspace) {
    let account_key = workspace_account_key(&ws);
    thread::spawn(move || {
        let result = core.inbox(&ws).map_err(|err| format!("{err:#}"));
        {
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            state.apply_inbox_loaded(account_key, result);
        }
        emit_state(&app, &ctrl);
    });
}

fn spawn_load_detail(
    app: AppHandle,
    ctrl: Arc<Controller>,
    core: App,
    ws: Workspace,
    todo: Todo,
    request_id: u64,
) {
    let account_key = workspace_account_key(&ws);
    let target_key = todo_target_key(&todo);
    let todo_id = todo.id;
    let workspace_id = ws.id;
    thread::spawn(move || {
        let result = core.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
        let applied = {
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            state.apply_detail_loaded(
                request_id,
                account_key,
                workspace_id,
                todo_id,
                target_key,
                result,
            )
        };
        if applied {
            emit_state(&app, &ctrl);
        }
    });
}

fn spawn_load_models(
    app: AppHandle,
    ctrl: Arc<Controller>,
    core: App,
    ws: Workspace,
    request_id: u64,
) {
    let workspace_id = ws.id;
    thread::spawn(move || {
        let result = core.opencode_models(&ws).map_err(|err| format!("{err:#}"));
        let cleared_model = {
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            let was_selected = state.selected_model.clone();
            let is_ok = result.is_ok();
            let applied = state.apply_models_loaded(request_id, workspace_id, result);
            if applied && is_ok && !was_selected.is_empty() && state.selected_model.is_empty() {
                Some(String::new())
            } else {
                None
            }
        };
        if let Some(empty) = cleared_model {
            let _ = core.set_ui_selected_model(&empty);
        }
        emit_state(&app, &ctrl);
    });
}

fn spawn_workspace_poll(app: AppHandle, ctrl: Arc<Controller>, core: App, ws: Workspace) {
    {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if !state.begin_poll(&ws) {
            return;
        }
    }
    emit_state(&app, &ctrl);

    let account_key = workspace_account_key(&ws);
    thread::spawn(move || {
        let poll = match core.poll(&ws) {
            Ok(poll) => poll,
            Err(err) => {
                {
                    let mut state = ctrl.state.lock().expect("state lock poisoned");
                    state.apply_poll_finished(
                        account_key,
                        Some(format!("{err:#}")),
                        None,
                        None,
                        &[],
                        &HashSet::new(),
                        Instant::now(),
                    );
                }
                emit_state(&app, &ctrl);
                return;
            }
        };

        let inbox_after_poll = core.inbox(&ws).ok();
        let new_events = poll.new;

        if poll.notify && !new_events.is_empty() {
            let (prefs, muted) = {
                let mut state = ctrl.state.lock().expect("state lock poisoned");
                let now = now_millis();
                state.push_discovered_notifications(&ws, &new_events, now);
                state.apply_poll_discovered(account_key.clone(), inbox_after_poll);
                (state.notification_prefs.clone(), state.is_muted_at(now))
            };
            notifications::send_os_notifications(&app, &prefs, &ws.name, &new_events, muted);
            emit_state_and_notifications(&app, &ctrl);
        } else {
            {
                let mut state = ctrl.state.lock().expect("state lock poisoned");
                state.apply_poll_discovered(account_key.clone(), inbox_after_poll);
            }
            emit_state(&app, &ctrl);
        }

        let mut updated_todo_ids = Vec::new();
        let mut updated_targets = HashSet::new();
        let mut auto_errors = Vec::new();
        for todo in dedup_automatic_todos(if poll.notify { &new_events } else { &[] }) {
            match core.action(&ws, todo.id, Action::Automatic) {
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

        let inbox_after_auto = core.inbox(&ws).ok();
        let refresh = {
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            state
                .apply_poll_finished(
                    account_key,
                    None,
                    (!auto_errors.is_empty()).then(|| auto_errors.join("\n")),
                    inbox_after_auto,
                    &updated_todo_ids,
                    &updated_targets,
                    Instant::now(),
                )
                .detail_to_refresh
        };
        emit_state(&app, &ctrl);

        if let Some((refresh_ws, refresh_todo, req_id)) = refresh {
            spawn_load_detail(app, ctrl, core, refresh_ws, refresh_todo, req_id);
        }
    });
}

fn spawn_item_action(
    app: AppHandle,
    ctrl: Arc<Controller>,
    core: App,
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
    {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if !state.begin_target_action(&ws, &todo, label) {
            return;
        }
    }
    emit_state(&app, &ctrl);

    thread::spawn(move || {
        let result = match selected_model.as_deref() {
            Some(model) => core.action_with_model(&ws, todo_id, action, model),
            None => core.action(&ws, todo_id, action),
        }
        .map_err(|err| format!("{err:#}"));
        let detail = core.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
        {
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            state.finish_target_action(account_key, target_key, result, detail);
        }
        emit_state(&app, &ctrl);
    });
}

fn poll_enabled_workspaces(app: &AppHandle, ctrl: &Arc<Controller>, core: &App, force: bool) {
    let due = {
        let state = ctrl.state.lock().expect("state lock poisoned");
        state.due_poll_profiles(force, Instant::now())
    };
    for ws in due {
        spawn_workspace_poll(app.clone(), Arc::clone(ctrl), core.clone(), ws);
    }
}

#[tauri::command]
fn get_snapshot(ctrl: State<'_, Arc<Controller>>) -> UiSnapshot {
    ctrl.snapshot()
}

#[tauri::command]
fn get_popup_state(ctrl: State<'_, Arc<Controller>>) -> NotificationSnapshot {
    ctrl.notification_snapshot()
}

#[tauri::command]
fn select_workspace(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    workspace_id: i64,
) -> UiSnapshot {
    let next_ws = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.select_workspace(workspace_id)
    };
    if let (Some(ws), Ok(core)) = (next_ws, &ctrl.core) {
        spawn_load_inbox(app.clone(), Arc::clone(&ctrl), core.clone(), ws);
    }
    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    snapshot
}

#[tauri::command]
fn select_todo(app: AppHandle, ctrl: State<'_, Arc<Controller>>, todo_id: u64) -> UiSnapshot {
    let selection = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        let sel = state.select_todo_by_id(todo_id);
        let model_req = sel
            .as_ref()
            .and_then(|_| state.begin_models_load().map(|(_, r)| r));
        (sel, model_req)
    };
    if let (Some((ws, todo, detail_req)), model_req) = selection
        && let Ok(core) = &ctrl.core
    {
        spawn_load_detail(
            app.clone(),
            Arc::clone(&ctrl),
            core.clone(),
            ws.clone(),
            todo,
            detail_req,
        );
        if let Some(req_id) = model_req {
            spawn_load_models(app.clone(), Arc::clone(&ctrl), core.clone(), ws, req_id);
        }
    }
    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    snapshot
}

#[tauri::command]
fn refresh_models(app: AppHandle, ctrl: State<'_, Arc<Controller>>) -> UiSnapshot {
    let load = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.begin_models_load()
    };
    if let (Some((ws, req_id)), Ok(core)) = (load, &ctrl.core) {
        spawn_load_models(app.clone(), Arc::clone(&ctrl), core.clone(), ws, req_id);
    }
    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    snapshot
}

#[tauri::command]
fn select_model(app: AppHandle, ctrl: State<'_, Arc<Controller>>, model: String) -> UiSnapshot {
    let changed = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if state.select_model_by_id(&model) {
            Some(state.selected_model.clone())
        } else {
            None
        }
    };
    if let (Some(model_to_save), Ok(core)) = (changed, &ctrl.core) {
        let core = core.clone();
        thread::spawn(move || {
            let _ = core.set_ui_selected_model(&model_to_save);
        });
    }
    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    snapshot
}

#[tauri::command]
fn poll_workspace_now(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    workspace_id: Option<i64>,
) -> UiSnapshot {
    let plan = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        let target = workspace_id
            .and_then(|id| state.workspace_by_id(id))
            .or_else(|| state.selected_workspace_cloned());
        target.map(|ws| state.prepare_manual_poll(&ws))
    };
    if let (Some(ManualPollPlan::Start(leader)), Ok(core)) = (plan, &ctrl.core) {
        spawn_workspace_poll(app.clone(), Arc::clone(&ctrl), core.clone(), leader);
    }
    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    snapshot
}

#[tauri::command]
fn dismiss_error(app: AppHandle, ctrl: State<'_, Arc<Controller>>) -> UiSnapshot {
    {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.dismiss_selected_error();
    }
    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    snapshot
}

#[tauri::command]
fn run_item_action(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    action: String,
    acknowledge_ai: bool,
) -> Result<RunActionResult, String> {
    let parsed_action = parse_action(&action)?;
    let core = ctrl.core.as_ref().map_err(Clone::clone)?.clone();

    let plan = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if acknowledge_ai && let Some(ws_id) = state.selected_workspace {
            state.ai_disclosed_workspaces.insert(ws_id);
        }
        state.plan_manual_action(parsed_action)
    };

    let Some(plan) = plan else {
        return Ok(RunActionResult::Unavailable);
    };

    if plan.needs_disclosure {
        let selected_model = plan.selected_model.as_deref().unwrap_or("");
        let body =
            format_ai_disclosure_body(&plan.workspace, &plan.todo, plan.action, selected_model);
        return Ok(make_disclosure_response(
            &plan.workspace,
            &plan.todo,
            plan.action,
            body,
        ));
    }

    spawn_item_action(
        app,
        Arc::clone(&ctrl),
        core,
        plan.workspace,
        plan.todo,
        plan.action,
        plan.selected_model,
    );
    Ok(RunActionResult::Started)
}

#[tauri::command]
fn accept_draft(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    input: AcceptDraftInput,
) -> Result<(), String> {
    let core = ctrl.core.as_ref().map_err(Clone::clone)?.clone();
    let (ws, todo, account_key, target_key) = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        let Some(ws) = state.selected_workspace_cloned() else {
            return Err("No profile selected".into());
        };
        let Some((todo_ws_id, todo)) = state.selected_todo.clone() else {
            return Err("No To-Do selected".into());
        };
        if todo_ws_id != ws.id || state.detail_loading {
            return Err("Item details are still loading".into());
        }
        let Some(detail) = state.current_detail.as_ref() else {
            return Err("Load Details before sending".into());
        };
        if !detail.draft_editable() {
            return Err("Draft is not editable".into());
        }
        let label = format!(
            "Sending approved reply for {}...",
            format_todo_locator(&todo)
        );
        if !state.begin_target_action(&ws, &todo, label) {
            return Err("An action is already running for this item".into());
        }
        let account_key = workspace_account_key(&ws);
        let target_key = todo_target_key(&todo);
        (ws, todo, account_key, target_key)
    };

    emit_state(&app, &ctrl);

    let draft = Draft {
        comment: input.comment,
        add: input.add,
        remove: input.remove,
        expected_labels: input.expected_labels,
    };

    let ctrl_ref = Arc::clone(&ctrl);
    thread::spawn(move || {
        let result = core
            .accept(&ws, todo.id, draft)
            .map_err(|err| format!("{err:#}"));
        let detail = core.details(&ws, todo.id).map_err(|err| format!("{err:#}"));
        {
            let mut state = ctrl_ref.state.lock().expect("state lock poisoned");
            state.finish_target_action(account_key, target_key, result, detail);
        }
        emit_state(&app, &ctrl_ref);
    });
    Ok(())
}

#[tauri::command]
fn accept_metadata(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    input: AcceptMetadataInput,
) -> Result<(), String> {
    let core = ctrl.core.as_ref().map_err(Clone::clone)?.clone();
    let (ws, todo, account_key, target_key) = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        let Some(plan) = state.plan_manual_action(Action::Read) else {
            return Err("Item is busy or not ready".into());
        };
        if state.current_detail.is_none() {
            return Err("Load Details before editing labels or assignees".into());
        }
        if !state.begin_target_action(
            &plan.workspace,
            &plan.todo,
            "Applying approved GitLab changes…".into(),
        ) {
            return Err("An action is already running for this item".into());
        }
        let account_key = workspace_account_key(&plan.workspace);
        let target_key = todo_target_key(&plan.todo);
        (plan.workspace, plan.todo, account_key, target_key)
    };

    emit_state(&app, &ctrl);

    let edit = MetadataEdit {
        add: input.add,
        remove: input.remove,
        assign: input.assign,
        expected: input.expected,
    };

    let ctrl_ref = Arc::clone(&ctrl);
    thread::spawn(move || {
        let result = core
            .accept_metadata(&ws, todo.id, edit)
            .map_err(|err| format!("{err:#}"));
        let detail = core.details(&ws, todo.id).map_err(|err| format!("{err:#}"));
        {
            let mut state = ctrl_ref.state.lock().expect("state lock poisoned");
            state.finish_target_action(account_key, target_key, result, detail);
        }
        emit_state(&app, &ctrl_ref);
    });
    Ok(())
}

#[tauri::command]
fn save_workspace(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    input: SaveWorkspaceInput,
) -> Result<UiSnapshot, String> {
    let core = ctrl.core.as_ref().map_err(Clone::clone)?.clone();

    let name = input.name.trim().to_owned();
    let base = input.base.trim().to_owned();
    if name.is_empty() {
        return Err("Display name is required.".into());
    }
    if base.is_empty() {
        return Err("GitLab instance URL is required.".into());
    }
    let token_trimmed = input
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    if input.id == 0 && token_trimmed.is_none() {
        return Err("A GitLab personal access token is required to add an account profile.".into());
    }
    let any_ai = input.auto_summary || input.auto_source || input.auto_draft;
    if any_ai && !input.ai_acknowledged {
        return Err(
            "Please acknowledge the AI data disclosure before enabling AI automation.".into(),
        );
    }

    let initial = {
        let state = ctrl.state.lock().expect("state lock poisoned");
        if input.id == 0 {
            Workspace::default()
        } else {
            state
                .workspace_by_id(input.id)
                .ok_or_else(|| "Profile no longer exists".to_owned())?
        }
    };

    let workspace = build_saved_workspace(
        &initial,
        WorkspaceFormInput {
            name,
            base,
            enabled: input.enabled,
            auto_read: input.auto_read,
            auto_summary: input.auto_summary,
            auto_source: input.auto_source,
            auto_draft: input.auto_draft,
            ai_acknowledged: input.ai_acknowledged,
            remote: input.remote.trim().to_owned(),
            branch_raw: input.branch.trim().to_owned(),
            export_dir: input.export_dir.trim().to_owned(),
            endpoint: input.endpoint.trim().to_owned(),
        },
    );

    let saved = core
        .save(workspace, token_trimmed)
        .map_err(|err| format!("{err:#}"))?;

    let ai_ack = any_ai && input.ai_acknowledged;
    let model_load = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        let reload_models = state.apply_workspace_saved(saved.clone(), ai_ack);
        if reload_models {
            state.begin_models_load()
        } else {
            None
        }
    };

    spawn_load_inbox(app.clone(), Arc::clone(&ctrl), core.clone(), saved.clone());
    if let Some((ws, req_id)) = model_load {
        spawn_load_models(app.clone(), Arc::clone(&ctrl), core.clone(), ws, req_id);
    }
    if saved.enabled {
        let plan = {
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            state.prepare_manual_poll(&saved)
        };
        if let ManualPollPlan::Start(leader) = plan {
            spawn_workspace_poll(app.clone(), Arc::clone(&ctrl), core, leader);
        }
    }

    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn delete_workspace(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    workspace_id: i64,
) -> Result<UiSnapshot, String> {
    let core = ctrl.core.as_ref().map_err(Clone::clone)?.clone();
    {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if state.is_workspace_busy(workspace_id) {
            return Err("Wait for running profile operations to finish, then try again.".into());
        }
        state.deleting_profiles.insert(workspace_id);
    }

    let delete_result = core
        .delete_profile(workspace_id)
        .map_err(|err| format!("{err:#}"));

    if let Err(err) = delete_result {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.deleting_profiles.remove(&workspace_id);
        return Err(err);
    }

    let selected_ws = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.apply_profile_deleted(workspace_id)
    };
    if let Some(ws) = selected_ws {
        spawn_load_inbox(app.clone(), Arc::clone(&ctrl), core, ws);
    }

    let snapshot = ctrl.snapshot();
    let _ = app.emit("state://updated", &snapshot);
    Ok(snapshot)
}

#[tauri::command]
fn open_url_in_browser(app: AppHandle, url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err("Only HTTP(S) URLs can be opened".into());
    }
    app.opener()
        .open_url(trimmed, None::<&str>)
        .map_err(|err| format!("Failed to open URL: {err}"))
}

#[tauri::command]
fn dismiss_popup(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    id: String,
) -> NotificationSnapshot {
    let notif_snapshot = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.dismiss_popup(&id);
        state.mark_notification_read(&id);
        build_notification_snapshot(&state)
    };
    notifications::sync_popup_window(&app, &notif_snapshot);
    emit_state(&app, &ctrl);
    notif_snapshot
}

#[tauri::command]
fn dismiss_all_popups(app: AppHandle, ctrl: State<'_, Arc<Controller>>) -> NotificationSnapshot {
    let notif_snapshot = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.dismiss_all_popups();
        build_notification_snapshot(&state)
    };
    notifications::sync_popup_window(&app, &notif_snapshot);
    emit_state(&app, &ctrl);
    notif_snapshot
}

#[tauri::command]
fn snooze_notifications(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    minutes: u64,
) -> NotificationSnapshot {
    let notif_snapshot = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if minutes == 0 {
            state.clear_snooze();
        } else {
            state.snooze_for_minutes(minutes, now_millis());
        }
        build_notification_snapshot(&state)
    };
    notifications::sync_popup_window(&app, &notif_snapshot);
    emit_state(&app, &ctrl);
    notif_snapshot
}

#[tauri::command]
fn update_notification_prefs(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    prefs: NotificationPrefs,
) -> Result<NotificationSnapshot, String> {
    if let Ok(core) = &ctrl.core {
        let encoded = serde_json::to_string(&prefs).map_err(|err| err.to_string())?;
        core.set_ui_setting(NOTIFICATION_PREFS_SETTING_KEY, &encoded)
            .map_err(|err| format!("{err:#}"))?;
    }
    let notif_snapshot = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.notification_prefs = prefs;
        build_notification_snapshot(&state)
    };
    notifications::sync_popup_window(&app, &notif_snapshot);
    emit_state(&app, &ctrl);
    Ok(notif_snapshot)
}

#[tauri::command]
fn send_test_notification(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
) -> NotificationSnapshot {
    let (item, prefs, notif_snapshot) = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        let item = state.push_test_notification(now_millis());
        let prefs = state.notification_prefs.clone();
        let snap = build_notification_snapshot(&state);
        (item, prefs, snap)
    };
    notifications::send_test_os_notification(
        &app,
        &prefs,
        &format!("{} · {}", item.workspace_name, item.locator),
        &format!("{}: {}", item.action_label, item.todo.title),
    );
    notifications::sync_popup_window(&app, &notif_snapshot);
    emit_state(&app, &ctrl);
    notif_snapshot
}

#[tauri::command]
fn mark_history_read(app: AppHandle, ctrl: State<'_, Arc<Controller>>) -> NotificationSnapshot {
    let notif_snapshot = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.mark_history_read();
        build_notification_snapshot(&state)
    };
    emit_state(&app, &ctrl);
    notif_snapshot
}

#[tauri::command]
fn clear_history(app: AppHandle, ctrl: State<'_, Arc<Controller>>) -> NotificationSnapshot {
    let notif_snapshot = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        state.clear_history();
        build_notification_snapshot(&state)
    };
    emit_state(&app, &ctrl);
    notif_snapshot
}

#[tauri::command]
fn open_notification_in_inbox(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    workspace_id: i64,
    account_base: String,
    account_id: u64,
    todo_id: u64,
    popup_id: Option<String>,
) -> UiSnapshot {
    let core_opt = ctrl.core.as_ref().ok().cloned();

    let target_ws = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if let Some(id) = popup_id.as_deref() {
            state.dismiss_popup(id);
            state.mark_notification_read(id);
        }
        let ws = state.find_workspace_for_notification(workspace_id, &account_base, account_id);
        if let Some(ref w) = ws
            && state.selected_workspace != Some(w.id)
        {
            state.select_workspace(w.id);
        }
        ws
    };

    if let (Some(ws), Some(core)) = (target_ws.clone(), core_opt.clone()) {
        let account_key: AccountKey = workspace_account_key(&ws);
        let need_inbox = {
            let state = ctrl.state.lock().expect("state lock poisoned");
            state.inbox_for(&ws).is_none()
        };
        if need_inbox {
            let result = core.inbox(&ws).map_err(|err| format!("{err:#}"));
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            state.apply_inbox_loaded(account_key, result);
        }

        let selection = {
            let mut state = ctrl.state.lock().expect("state lock poisoned");
            let sel = state.select_todo_by_id(todo_id);
            let model_req = sel
                .as_ref()
                .and_then(|_| state.begin_models_load().map(|(_, r)| r));
            (sel, model_req)
        };
        if let (Some((sel_ws, todo, detail_req)), model_req) = selection {
            spawn_load_detail(
                app.clone(),
                Arc::clone(&ctrl),
                core.clone(),
                sel_ws.clone(),
                todo,
                detail_req,
            );
            if let Some(req_id) = model_req {
                spawn_load_models(app.clone(), Arc::clone(&ctrl), core, sel_ws, req_id);
            }
        }
    }

    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.unminimize();
        let _ = main_win.show();
        let _ = main_win.set_focus();
    }

    emit_state_and_notifications(&app, &ctrl);
    ctrl.snapshot()
}

#[tauri::command]
fn open_notification_in_gitlab(
    app: AppHandle,
    ctrl: State<'_, Arc<Controller>>,
    workspace_id: i64,
    account_base: String,
    account_id: u64,
    todo_id: u64,
    popup_id: Option<String>,
) -> Result<(), String> {
    let core = ctrl.core.as_ref().map_err(Clone::clone)?.clone();
    let ws = {
        let mut state = ctrl.state.lock().expect("state lock poisoned");
        if let Some(id) = popup_id.as_deref() {
            state.dismiss_popup(id);
            state.mark_notification_read(id);
        }
        state.find_workspace_for_notification(workspace_id, &account_base, account_id)
    };
    emit_state_and_notifications(&app, &ctrl);

    let Some(ws) = ws else {
        return Err("No matching local profile for this notification".into());
    };
    let account_key = workspace_account_key(&ws);
    let ctrl_ref = Arc::clone(&ctrl);
    thread::spawn(move || match core.resolve_target_web_url(&ws, todo_id) {
        Ok(url) => {
            if let Err(err) = app.opener().open_url(&url, None::<&str>) {
                let mut state = ctrl_ref.state.lock().expect("state lock poisoned");
                state
                    .account_errors
                    .insert(account_key, format!("Could not open URL: {err}"));
                drop(state);
                emit_state(&app, &ctrl_ref);
            }
        }
        Err(err) => {
            let mut state = ctrl_ref.state.lock().expect("state lock poisoned");
            state.account_errors.insert(account_key, format!("{err:#}"));
            drop(state);
            emit_state(&app, &ctrl_ref);
        }
    });
    Ok(())
}

pub fn run() {
    let core_result = App::open().map_err(|err| format!("{err:#}"));
    let startup_error = core_result.as_ref().err().cloned();
    let controller = Arc::new(Controller {
        core: core_result,
        state: Mutex::new(AppState {
            startup_error,
            ..AppState::default()
        }),
    });

    let ctrl_for_setup = Arc::clone(&controller);

    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .manage(controller)
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            get_popup_state,
            select_workspace,
            select_todo,
            refresh_models,
            select_model,
            poll_workspace_now,
            dismiss_error,
            run_item_action,
            accept_draft,
            accept_metadata,
            save_workspace,
            delete_workspace,
            open_url_in_browser,
            dismiss_popup,
            dismiss_all_popups,
            snooze_notifications,
            update_notification_prefs,
            send_test_notification,
            mark_history_read,
            clear_history,
            open_notification_in_inbox,
            open_notification_in_gitlab,
        ])
        .setup(move |app| {
            let app_handle = app.handle().clone();
            let ctrl = Arc::clone(&ctrl_for_setup);

            if let Ok(core) = ctrl.core.as_ref().cloned() {
                // Startup load & initial sync
                let app_init = app_handle.clone();
                let ctrl_init = Arc::clone(&ctrl);
                let core_init = core.clone();
                thread::spawn(move || {
                    let workspaces_res = core_init.workspaces().map_err(|err| format!("{err:#}"));
                    let selected_model = core_init.ui_selected_model().unwrap_or_default();
                    let saved_prefs = core_init
                        .ui_setting(NOTIFICATION_PREFS_SETTING_KEY)
                        .ok()
                        .filter(|raw| !raw.trim().is_empty())
                        .and_then(|raw| serde_json::from_str::<NotificationPrefs>(&raw).ok());

                    let selected_ws = {
                        let mut state = ctrl_init.state.lock().expect("state lock poisoned");
                        if let Some(prefs) = saved_prefs {
                            state.notification_prefs = prefs;
                        }
                        if state.selected_model.is_empty() && !selected_model.is_empty() {
                            state.selected_model = selected_model;
                        }
                        match workspaces_res {
                            Ok(workspaces) => state.apply_workspaces_loaded(workspaces),
                            Err(err) => {
                                state.startup_error = Some(err);
                                None
                            }
                        }
                    };
                    emit_state(&app_init, &ctrl_init);

                    if let Some(ws) = selected_ws {
                        spawn_load_inbox(
                            app_init.clone(),
                            Arc::clone(&ctrl_init),
                            core_init.clone(),
                            ws,
                        );
                    }
                    poll_enabled_workspaces(&app_init, &ctrl_init, &core_init, true);

                    // Periodic non-overlapping polling every 60 seconds
                    loop {
                        thread::sleep(Duration::from_secs(u64::from(POLL_INTERVAL_SECS)));
                        poll_enabled_workspaces(&app_init, &ctrl_init, &core_init, false);
                    }
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the main window exits the app cleanly (since popup is auxiliary).
            if window.label() == "main"
                && matches!(event, tauri::WindowEvent::CloseRequested { .. })
            {
                window.app_handle().exit(0);
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
