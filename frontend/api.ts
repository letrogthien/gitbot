import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AcceptDraftInput,
  AcceptMetadataInput,
  ManualAction,
  NotificationPrefs,
  NotificationSnapshot,
  RunActionResult,
  SaveWorkspaceInput,
  UiSnapshot,
} from "./types";

export const api = {
  getSnapshot: () => invoke<UiSnapshot>("get_snapshot"),
  getPopupState: () => invoke<NotificationSnapshot>("get_popup_state"),
  selectWorkspace: (workspaceId: number) =>
    invoke<UiSnapshot>("select_workspace", { workspaceId }),
  selectTodo: (todoId: number) => invoke<UiSnapshot>("select_todo", { todoId }),
  refreshModels: () => invoke<UiSnapshot>("refresh_models"),
  selectModel: (model: string) => invoke<UiSnapshot>("select_model", { model }),
  pollWorkspaceNow: (workspaceId?: number | null) =>
    invoke<UiSnapshot>("poll_workspace_now", { workspaceId: workspaceId ?? null }),
  dismissError: () => invoke<UiSnapshot>("dismiss_error"),
  runItemAction: (action: ManualAction, acknowledgeAi: boolean) =>
    invoke<RunActionResult>("run_item_action", { action, acknowledgeAi }),
  acceptDraft: (input: AcceptDraftInput) => invoke<void>("accept_draft", { input }),
  acceptMetadata: (input: AcceptMetadataInput) =>
    invoke<void>("accept_metadata", { input }),
  saveWorkspace: (input: SaveWorkspaceInput) =>
    invoke<UiSnapshot>("save_workspace", { input }),
  deleteWorkspace: (workspaceId: number) =>
    invoke<UiSnapshot>("delete_workspace", { workspaceId }),
  openUrlInBrowser: (url: string) => invoke<void>("open_url_in_browser", { url }),
  dismissPopup: (id: string) => invoke<NotificationSnapshot>("dismiss_popup", { id }),
  dismissAllPopups: () => invoke<NotificationSnapshot>("dismiss_all_popups"),
  snoozeNotifications: (minutes: number) =>
    invoke<NotificationSnapshot>("snooze_notifications", { minutes }),
  updateNotificationPrefs: (prefs: NotificationPrefs) =>
    invoke<NotificationSnapshot>("update_notification_prefs", { prefs }),
  sendTestNotification: () => invoke<NotificationSnapshot>("send_test_notification"),
  markHistoryRead: () => invoke<NotificationSnapshot>("mark_history_read"),
  clearHistory: () => invoke<NotificationSnapshot>("clear_history"),
  openNotificationInInbox: (params: {
    workspaceId: number;
    accountBase: string;
    accountId: number;
    todoId: number;
    popupId?: string | null;
  }) =>
    invoke<UiSnapshot>("open_notification_in_inbox", {
      workspaceId: params.workspaceId,
      accountBase: params.accountBase,
      accountId: params.accountId,
      todoId: params.todoId,
      popupId: params.popupId ?? null,
    }),
  openNotificationInGitlab: (params: {
    workspaceId: number;
    accountBase: string;
    accountId: number;
    todoId: number;
    popupId?: string | null;
  }) =>
    invoke<void>("open_notification_in_gitlab", {
      workspaceId: params.workspaceId,
      accountBase: params.accountBase,
      accountId: params.accountId,
      todoId: params.todoId,
      popupId: params.popupId ?? null,
    }),
  onStateUpdated: (cb: (snapshot: UiSnapshot) => void): Promise<UnlistenFn> =>
    listen<UiSnapshot>("state://updated", (e) => cb(e.payload)),
  onNotificationsUpdated: (
    cb: (snapshot: NotificationSnapshot) => void
  ): Promise<UnlistenFn> =>
    listen<NotificationSnapshot>("notifications://updated", (e) => cb(e.payload)),
};

export function parseLabelList(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

export function extractMentionsText(text: string): string {
  const re = /(?:^|[^\w./-])@([A-Za-z0-9_.-]+)/g;
  const set = new Set<string>();
  let match: RegExpExecArray | null;
  while ((match = re.exec(text)) !== null) {
    const user = match[1].replace(/\.+$/, "");
    if (user.length > 0) {
      set.add(`@${user}`);
    }
  }
  if (set.size === 0) return "Detected mentions: (none)";
  return `Detected mentions: ${Array.from(set).sort().join(", ")}`;
}

export function formatRelativeMs(ms: number): string {
  const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diffSec < 15) return "just now";
  if (diffSec < 60) return `${diffSec}s ago`;
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}
