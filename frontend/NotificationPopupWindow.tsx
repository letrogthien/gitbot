import { isTauri } from "@tauri-apps/api/core";
import React, { useEffect, useMemo, useRef, useState } from "react";
import { api, formatRelativeMs } from "./api";
import type { NotificationSnapshot, PopupNotification } from "./types";

const MAX_VISIBLE_POPUPS = 4;

export const NotificationPopupWindow: React.FC = () => {
  const [snapshot, setSnapshot] = useState<NotificationSnapshot | null>(null);
  const [hovered, setHovered] = useState(false);
  const [remainingMs, setRemainingMs] = useState<number>(0);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const lastSignatureRef = useRef<string>("");

  useEffect(() => {
    if (!isTauri()) {
      setError("Tauri desktop runtime not detected.");
      return;
    }

    let active = true;
    void api
      .getPopupState()
      .then((data) => {
        if (active) setSnapshot(data);
      })
      .catch((err) => {
        if (active) setError(String(err));
      });

    let unlisten: (() => void) | undefined;
    void api
      .onNotificationsUpdated((data) => {
        if (active) setSnapshot(data);
      })
      .then((fn) => {
        unlisten = fn;
      })
      .catch((err) => {
        if (active) setError(String(err));
      });

    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  const autoDismissMs = (snapshot?.prefs.auto_dismiss_secs ?? 12) * 1000;
  const activeSignature = useMemo(() => {
    if (!snapshot) return "";
    return snapshot.active_popups.map((p) => p.id).join("|");
  }, [snapshot]);

  useEffect(() => {
    if (!snapshot || snapshot.active_popups.length === 0) {
      lastSignatureRef.current = "";
      setRemainingMs(0);
      return;
    }
    if (activeSignature !== lastSignatureRef.current) {
      lastSignatureRef.current = activeSignature;
      setRemainingMs(autoDismissMs);
    }
  }, [activeSignature, autoDismissMs, snapshot]);

  useEffect(() => {
    if (!snapshot || snapshot.active_popups.length === 0) return;
    if (autoDismissMs <= 0 || hovered) return;

    const timer = window.setInterval(() => {
      setRemainingMs((prev) => {
        const next = prev - 150;
        if (next <= 0) {
          void api.dismissAllPopups().catch(() => {});
          return 0;
        }
        return next;
      });
    }, 150);

    return () => window.clearInterval(timer);
  }, [autoDismissMs, hovered, snapshot]);

  if (!snapshot || snapshot.active_popups.length === 0) {
    return null;
  }

  const visible = snapshot.active_popups.slice(0, MAX_VISIBLE_POPUPS);
  const hiddenCount = Math.max(0, snapshot.active_popups.length - visible.length);
  const progressPct =
    autoDismissMs > 0 ? Math.max(0, Math.min(100, (remainingMs / autoDismissMs) * 100)) : 0;

  const handleOpenInInbox = async (item: PopupNotification) => {
    setBusyId(item.id);
    setError(null);
    try {
      await api.openNotificationInInbox({
        workspaceId: item.workspace_id,
        accountBase: item.account_base,
        accountId: item.account_id,
        todoId: item.todo.id,
        popupId: item.id,
      });
    } catch (err) {
      setError(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleOpenGitlab = async (item: PopupNotification) => {
    setBusyId(item.id);
    setError(null);
    try {
      await api.openNotificationInGitlab({
        workspaceId: item.workspace_id,
        accountBase: item.account_base,
        accountId: item.account_id,
        todoId: item.todo.id,
        popupId: item.id,
      });
    } catch (err) {
      setError(String(err));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div
      className="popup-shell"
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      <div className="popup-container">
        <div className="popup-header">
          <div className="popup-header-left">
            <span className="brand-dot" />
            <span>GitLab Alerts</span>
            <span className="badge badge-gitlab">{snapshot.active_popups.length}</span>
            {autoDismissMs > 0 && (
              <span className="badge badge-neutral">
                {hovered ? "Paused" : `${Math.ceil(remainingMs / 1000)}s`}
              </span>
            )}
          </div>
          <div className="popup-header-actions">
            <button
              className="btn btn-xs btn-ghost"
              title="Snooze alerts for 30 minutes"
              onClick={() => void api.snoozeNotifications(30)}
            >
              Snooze 30m
            </button>
            <button
              className="btn btn-xs"
              onClick={() => void api.dismissAllPopups()}
            >
              Dismiss all
            </button>
          </div>
        </div>

        {autoDismissMs > 0 && (
          <div className="popup-progress-track">
            <div className="popup-progress-bar" style={{ width: `${progressPct}%` }} />
          </div>
        )}

        {error && (
          <div className="inline-error" style={{ margin: "8px 9px 0" }}>
            {error}
          </div>
        )}

        <div className="popup-list">
          {visible.map((item) => {
            const busy = busyId === item.id;
            return (
              <div className="popup-card" key={item.id}>
                <div className="popup-card-top">
                  <div style={{ display: "flex", alignItems: "center", gap: 6, minWidth: 0 }}>
                    <span
                      className={`badge ${
                        item.todo.kind === "MergeRequest" ? "badge-accent" : "badge-gitlab"
                      }`}
                    >
                      {item.kind_label}
                    </span>
                    <span className="badge badge-neutral">{item.action_label}</span>
                    {item.is_test && <span className="badge badge-warning">Test</span>}
                    <span
                      style={{
                        overflow: "hidden",
                        textOverflow: "ellipsis",
                        whiteSpace: "nowrap",
                      }}
                    >
                      {item.workspace_name} · {item.locator}
                    </span>
                  </div>
                  <span style={{ flexShrink: 0 }}>{formatRelativeMs(item.created_at_ms)}</span>
                </div>

                <div className="popup-card-title" title={item.todo.title}>
                  {item.todo.title}
                </div>

                <div className="popup-card-actions">
                  <div style={{ display: "flex", gap: 6 }}>
                    <button
                      className="btn btn-xs btn-primary"
                      disabled={busy}
                      onClick={() => void handleOpenInInbox(item)}
                    >
                      Open in Inbox
                    </button>
                    <button
                      className="btn btn-xs"
                      disabled={busy || item.is_test}
                      title={
                        item.is_test
                          ? "Test notifications do not point to a real GitLab item"
                          : "Open in GitLab browser tab"
                      }
                      onClick={() => void handleOpenGitlab(item)}
                    >
                      Open GitLab
                    </button>
                  </div>
                  <button
                    className="btn btn-xs btn-ghost"
                    disabled={busy}
                    onClick={() => void api.dismissPopup(item.id)}
                  >
                    Dismiss
                  </button>
                </div>
              </div>
            );
          })}
        </div>

        {hiddenCount > 0 && (
          <div className="popup-overflow">
            <span>+{hiddenCount} more alert(s) waiting in Notification Center</span>
            <button
              className="btn btn-xs btn-ghost"
              onClick={() =>
                void api.openNotificationInInbox({
                  workspaceId: visible[0].workspace_id,
                  accountBase: visible[0].account_base,
                  accountId: visible[0].account_id,
                  todoId: visible[0].todo.id,
                })
              }
            >
              View Inbox
            </button>
          </div>
        )}
      </div>
    </div>
  );
};
