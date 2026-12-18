export type ResourceKind = "Issue" | "MergeRequest";

export type NotificationMode = "both" | "popup_only" | "os_only" | "off";
export type PopupPosition = "bottom_right" | "top_right";

export interface User {
  id: number;
  username: string;
}

export interface Issue {
  iid: number;
  project_id?: number | null;
  moved_to_id?: number | null;
  title: string;
  description: string;
  web_url: string;
  labels: string[];
  author: User;
  assignees: User[];
}

export interface Note {
  body: string;
  author: User;
}

export interface Draft {
  comment: string;
  add: string[];
  remove: string[];
  expected_labels: string[];
}

export interface WorkspaceDto {
  id: number;
  name: string;
  base: string;
  project: number;
  account_id: number;
  enabled: boolean;
  auto_read: boolean;
  auto_summary: boolean;
  auto_source: boolean;
  auto_draft: boolean;
  global_ai_opt_in: boolean;
  remote: string;
  branch: string;
  export_dir: string;
  endpoint: string;
  model: string;
  busy: boolean;
  polling: boolean;
  error: string | null;
  inbox_count: number | null;
  heading: string;
  monitoring_summary: string;
  auto_flags: string;
  source_config_label: string;
}

export interface TodoDto {
  id: number;
  project_id: number;
  kind: ResourceKind;
  kind_label: string;
  iid: number;
  title: string;
  action: string;
  action_label: string;
  locator: string;
  target_label: string;
  created_at: string;
}

export interface DetailDto {
  issue: Issue;
  notes: Note[];
  summary: string;
  source: string;
  draft: Draft | null;
  export_path: string;
  status: string;
  labels_pending: boolean;
  draft_editable: boolean;
  discussion_text: string;
  detected_mentions: string;
}

export interface DetailControlsDto {
  can_read: boolean;
  can_summary: boolean;
  can_source: boolean;
  can_draft: boolean;
  can_export: boolean;
  can_retry_labels: boolean;
  draft_inputs_enabled: boolean;
  can_accept: boolean;
}

export interface ModelCatalogDto {
  items: string[];
  selected_model: string;
  status_text: string;
  is_error: boolean;
  is_loading: boolean;
  can_select: boolean;
  can_refresh: boolean;
}

export interface NotificationPrefs {
  mode: NotificationMode;
  position: PopupPosition;
  auto_dismiss_secs: number;
}

export interface PopupNotification {
  id: string;
  workspace_id: number;
  workspace_name: string;
  account_base: string;
  account_id: number;
  todo: {
    id: number;
    project_id: number;
    kind: ResourceKind;
    iid: number;
    title: string;
    action: string;
    created_at: string;
  };
  kind_label: string;
  action_label: string;
  locator: string;
  created_at_ms: number;
  read: boolean;
  is_test: boolean;
}

export interface NotificationSnapshot {
  prefs: NotificationPrefs;
  active_popups: PopupNotification[];
  history: PopupNotification[];
  unread_count: number;
  muted_until_ms: number | null;
  is_muted: boolean;
}

export interface UiSnapshot {
  workspaces: WorkspaceDto[];
  selected_workspace_id: number | null;
  selected_workspace_error: string | null;
  inbox: TodoDto[];
  selected_todo_id: number | null;
  detail_loading: boolean;
  selected_target_busy: boolean;
  current_detail: DetailDto | null;
  controls: DetailControlsDto;
  model_catalog: ModelCatalogDto;
  busy_summary: string | null;
  startup_error: string | null;
  notifications: NotificationSnapshot;
}

export interface SaveWorkspaceInput {
  id: number;
  name: string;
  base: string;
  token: string | null;
  enabled: boolean;
  auto_read: boolean;
  auto_summary: boolean;
  auto_source: boolean;
  auto_draft: boolean;
  ai_acknowledged: boolean;
  remote: string;
  branch: string;
  export_dir: string;
  endpoint: string;
}

export interface AcceptDraftInput {
  comment: string;
  add: string[];
  remove: string[];
  expected_labels: string[];
}

export interface AcceptMetadataInput {
  add: string[];
  remove: string[];
  assign: number | null;
  expected: Issue;
}

export type ManualAction =
  | "read"
  | "summary"
  | "source"
  | "draft"
  | "export"
  | "retry_labels";

export type RunActionResult =
  | { status: "started" }
  | {
      status: "needs_disclosure";
      profile_name: string;
      target_label: string;
      action_name: string;
      disclosure_body: string;
    }
  | { status: "unavailable" };
