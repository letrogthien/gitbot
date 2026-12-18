import React from "react";
import { api, formatRelativeMs } from "./api";
import type { NotificationMode, NotificationSnapshot, PopupPosition } from "./types";

interface NotificationCenterProps {
  snapshot: NotificationSnapshot;
  onClose: () => void;
}

export const NotificationCenter: React.FC<NotificationCenterProps> = ({
  snapshot,
  onClose,
}) => {
  const { prefs, history, is_muted, muted_until_ms } = snapshot;

  const updatePrefs = (patch: Partial<typeof prefs>) => {
    void api.updateNotificationPrefs({
      ...prefs,
      ...patch,
    });
  };

  const mutedText =
    is_muted && muted_until_ms
      ? `Muted until ${new Date(muted_until_ms).toLocaleTimeString([], {
          hour: "2-digit",
          minute: "2-digit",
        })}`
      : null;

  return (
    <div className="notif-popover" role="dialog" aria-label="Notification Center">
      <div className="notif-popover-head">
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <strong>Notifications</strong>
          {snapshot.unread_count > 0 && (
            <span className="badge badge-gitlab">{snapshot.unread_count} unread</span>
          )}
          {is_muted && <span className="badge badge-warning">Snoozed</span>}
        </div>
        <div style={{ display: "flex", gap: 6 }}>
          <button
            className="btn btn-xs"
            onClick={() => void api.sendTestNotification()}
            title="Preview floating popup & OS notification"
          >
            Test Popup
          </button>
          <button className="btn btn-xs btn-ghost" onClick={onClose}>
            Close
          </button>
        </div>
      </div>

      <div className="notif-popover-body">
        <div className="notif-prefs-box">
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
            }}
          >
            <span className="field-label">Snooze / Do Not Disturb</span>
            {mutedText && <span className="field-hint">{mutedText}</span>}
          </div>
          <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
            <button
              className={`btn btn-xs ${!is_muted ? "btn-primary" : ""}`}
              onClick={() => void api.snoozeNotifications(0)}
            >
              Active
            </button>
            <button
              className="btn btn-xs"
              onClick={() => void api.snoozeNotifications(15)}
            >
              15m
            </button>
            <button
              className="btn btn-xs"
              onClick={() => void api.snoozeNotifications(30)}
            >
              30m
            </button>
            <button
              className="btn btn-xs"
              onClick={() => void api.snoozeNotifications(60)}
            >
              1h
            </button>
            <button
              className="btn btn-xs"
              onClick={() => void api.snoozeNotifications(240)}
            >
              4h
            </button>
          </div>

          <div className="form-grid" style={{ marginTop: 4 }}>
            <label className="field">
              <span className="field-label">Delivery Mode</span>
              <select
                className="select-input"
                value={prefs.mode}
                onChange={(e) => updatePrefs({ mode: e.target.value as NotificationMode })}
              >
                <option value="both">Popup + OS Notification</option>
                <option value="popup_only">Floating Popup Only</option>
                <option value="os_only">OS Notification Only</option>
                <option value="off">Off</option>
              </select>
            </label>

            <label className="field">
              <span className="field-label">Popup Corner</span>
              <select
                className="select-input"
                value={prefs.position}
                onChange={(e) => updatePrefs({ position: e.target.value as PopupPosition })}
              >
                <option value="bottom_right">Bottom Right</option>
                <option value="top_right">Top Right</option>
              </select>
            </label>

            <label className="field field-full">
              <span className="field-label">Popup Auto-dismiss</span>
              <select
                className="select-input"
                value={prefs.auto_dismiss_secs}
                onChange={(e) =>
                  updatePrefs({ auto_dismiss_secs: Number(e.target.value) })
                }
              >
                <option value={0}>Keep until dismissed</option>
                <option value={8}>8 seconds (pauses on hover)</option>
                <option value={12}>12 seconds (pauses on hover)</option>
                <option value={20}>20 seconds (pauses on hover)</option>
                <option value={30}>30 seconds (pauses on hover)</option>
              </select>
            </label>
          </div>
        </div>

        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
          }}
        >
          <span className="section-title">Recent Alerts ({history.length})</span>
          <div style={{ display: "flex", gap: 6 }}>
            <button
              className="btn btn-xs btn-ghost"
              disabled={history.length === 0}
              onClick={() => void api.markHistoryRead()}
            >
              Mark read
            </button>
            <button
              className="btn btn-xs btn-ghost"
              disabled={history.length === 0}
              onClick={() => void api.clearHistory()}
            >
              Clear
            </button>
          </div>
        </div>

        {history.length === 0 ? (
          <div className="field-hint" style={{ padding: "12px 0", textAlign: "center" }}>
            No notifications recorded yet in this session.
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 7 }}>
            {history.map((item) => (
              <div
                key={item.id}
                className={`notif-history-item ${item.read ? "" : "unread"}`}
              >
                <div
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 6,
                    fontSize: 11.5,
                    color: "var(--text-muted)",
                  }}
                >
                  <span>
                    <strong style={{ color: "var(--text)" }}>{item.workspace_name}</strong> ·{" "}
                    {item.kind_label} {item.locator} · {item.action_label}
                  </span>
                  <span>{formatRelativeMs(item.created_at_ms)}</span>
                </div>
                <div style={{ fontSize: 12.5, fontWeight: 600 }}>{item.todo.title}</div>
                <div style={{ display: "flex", gap: 6 }}>
                  <button
                    className="btn btn-xs btn-primary"
                    onClick={() => {
                      void api.openNotificationInInbox({
                        workspaceId: item.workspace_id,
                        accountBase: item.account_base,
                        accountId: item.account_id,
                        todoId: item.todo.id,
                        popupId: item.id,
                      });
                      onClose();
                    }}
                  >
                    Open in Inbox
                  </button>
                  {!item.is_test && (
                    <button
                      className="btn btn-xs"
                      onClick={() =>
                        void api.openNotificationInGitlab({
                          workspaceId: item.workspace_id,
                          accountBase: item.account_base,
                          accountId: item.account_id,
                          todoId: item.todo.id,
                          popupId: item.id,
                        })
                      }
                    >
                      Open GitLab
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
};
