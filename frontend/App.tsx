import { isTauri } from "@tauri-apps/api/core";
import React, { useEffect, useMemo, useRef, useState } from "react";
import { AiDisclosureModal, type DisclosurePromptState } from "./AiDisclosureModal";
import { api, formatRelativeMs } from "./api";
import { DetailPane } from "./DetailPane";
import { NotificationCenter } from "./NotificationCenter";
import type { ManualAction, UiSnapshot, WorkspaceDto } from "./types";
import { WorkspaceModal } from "./WorkspaceModal";

export const App: React.FC = () => {
  const [snapshot, setSnapshot] = useState<UiSnapshot | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [workspaceModalTarget, setWorkspaceModalTarget] = useState<
    WorkspaceDto | "new" | null
  >(null);
  const [disclosurePrompt, setDisclosurePrompt] =
    useState<DisclosurePromptState | null>(null);
  const [showNotifCenter, setShowNotifCenter] = useState(false);
  const bellWrapperRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!isTauri()) {
      setLoadError(
        "Tauri desktop runtime not detected. Please launch the app window with `npm run tauri dev` instead of opening http://localhost:1420 in a standalone web browser."
      );
      return;
    }

    let active = true;
    void api
      .getSnapshot()
      .then((snap) => {
        if (active) setSnapshot(snap);
      })
      .catch((err) => {
        if (active) setLoadError(String(err));
      });

    let unlisten: (() => void) | undefined;
    void api
      .onStateUpdated((snap) => {
        if (active) setSnapshot(snap);
      })
      .then((fn) => {
        unlisten = fn;
      })
      .catch((err) => {
        if (active) setLoadError(String(err));
      });

    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!showNotifCenter) return;
    const onDocClick = (e: MouseEvent) => {
      if (
        bellWrapperRef.current &&
        !bellWrapperRef.current.contains(e.target as Node)
      ) {
        setShowNotifCenter(false);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    return () => document.removeEventListener("mousedown", onDocClick);
  }, [showNotifCenter]);

  const selectedWorkspace = useMemo(() => {
    if (!snapshot || snapshot.selected_workspace_id === null) return null;
    return (
      snapshot.workspaces.find((w) => w.id === snapshot.selected_workspace_id) ?? null
    );
  }, [snapshot]);

  const selectedTodo = useMemo(() => {
    if (!snapshot || snapshot.selected_todo_id === null) return null;
    return snapshot.inbox.find((t) => t.id === snapshot.selected_todo_id) ?? null;
  }, [snapshot]);

  const runAction = async (action: ManualAction, acknowledgeAi = false) => {
    try {
      const res = await api.runItemAction(action, acknowledgeAi);
      if (res.status === "needs_disclosure") {
        setDisclosurePrompt({
          action,
          profile_name: res.profile_name,
          target_label: res.target_label,
          action_name: res.action_name,
          disclosure_body: res.disclosure_body,
        });
      }
    } catch (err) {
      setLoadError(String(err));
    }
  };

  if (!snapshot) {
    return (
      <div className="empty-state" style={{ height: "100vh" }}>
        {loadError ? (
          <div className="inline-error">{loadError}</div>
        ) : (
          <>
            <span className="spinner" />
            <span>Loading GitLab Inbox…</span>
          </>
        )}
      </div>
    );
  }

  const notif = snapshot.notifications;

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="topbar-left">
          <div className="app-brand">
            <span className="brand-dot" />
            <span>GitLab Inbox</span>
          </div>
          {snapshot.busy_summary && (
            <span className="busy-pill" title={snapshot.busy_summary}>
              <span className="spinner" />
              <span>{snapshot.busy_summary}</span>
            </span>
          )}
        </div>

        <div className="topbar-actions">
          <button
            className="btn btn-sm"
            disabled={!selectedWorkspace || selectedWorkspace.polling}
            onClick={() => void api.pollWorkspaceNow(selectedWorkspace?.id ?? null)}
          >
            {selectedWorkspace?.polling ? "Polling…" : "Poll Now"}
          </button>

          <div ref={bellWrapperRef} style={{ position: "relative" }}>
            <button
              className="btn btn-sm bell-btn"
              onClick={() => setShowNotifCenter((v) => !v)}
            >
              <span>{notif.is_muted ? "Alerts (Snoozed)" : "Alerts"}</span>
              {notif.unread_count > 0 && (
                <span className="bell-count">{notif.unread_count}</span>
              )}
            </button>
            {showNotifCenter && (
              <NotificationCenter
                snapshot={notif}
                onClose={() => setShowNotifCenter(false)}
              />
            )}
          </div>

          <button
            className="btn btn-sm btn-primary"
            onClick={() => setWorkspaceModalTarget("new")}
          >
            + Add Profile
          </button>
        </div>
      </header>

      {loadError && (
        <div className="banner banner-danger">
          <div className="banner-text">{loadError}</div>
          <button className="btn btn-xs" onClick={() => setLoadError(null)}>
            Dismiss
          </button>
        </div>
      )}

      {snapshot.startup_error && (
        <div className="banner banner-danger">
          <div className="banner-text">{snapshot.startup_error}</div>
        </div>
      )}

      {snapshot.selected_workspace_error && (
        <div className="banner banner-danger">
          <div className="banner-text">{snapshot.selected_workspace_error}</div>
          <button className="btn btn-xs" onClick={() => void api.dismissError()}>
            Dismiss
          </button>
        </div>
      )}

      <main className="workspace-grid">
        {/* Left: Profiles */}
        <section className="pane">
          <div className="pane-header">
            <span className="pane-title">Profiles ({snapshot.workspaces.length})</span>
          </div>
          <div className="pane-scroll">
            {snapshot.workspaces.length === 0 ? (
              <div className="empty-state">
                <div>No GitLab profiles configured.</div>
                <button
                  className="btn btn-sm btn-primary"
                  onClick={() => setWorkspaceModalTarget("new")}
                >
                  Add Profile
                </button>
              </div>
            ) : (
              snapshot.workspaces.map((ws) => {
                const isSelected = ws.id === snapshot.selected_workspace_id;
                return (
                  <div
                    key={ws.id}
                    className={`profile-card ${isSelected ? "selected" : ""}`}
                    onClick={() => void api.selectWorkspace(ws.id)}
                  >
                    <div className="profile-top">
                      <div className="profile-name">{ws.name}</div>
                      {ws.inbox_count !== null && (
                        <span className="badge badge-neutral">{ws.inbox_count}</span>
                      )}
                    </div>
                    <div className="profile-meta">{ws.heading}</div>
                    <div className="profile-meta">{ws.monitoring_summary}</div>
                    {ws.auto_flags && <div className="profile-meta">{ws.auto_flags}</div>}
                    <div className="profile-meta">{ws.source_config_label}</div>
                    {ws.error && <div className="profile-error">{ws.error}</div>}
                    <div
                      className="profile-actions"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <button
                        className="btn btn-xs"
                        disabled={ws.polling}
                        onClick={() => void api.pollWorkspaceNow(ws.id)}
                      >
                        {ws.polling ? "Polling…" : "Poll"}
                      </button>
                      <button
                        className="btn btn-xs"
                        onClick={() => setWorkspaceModalTarget(ws)}
                      >
                        Edit
                      </button>
                      {ws.busy && <span className="badge badge-accent">Busy</span>}
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </section>

        {/* Middle: Inbox To-Dos */}
        <section className="pane">
          <div className="pane-header">
            <span className="pane-title">Inbox ({snapshot.inbox.length})</span>
            {selectedWorkspace && (
              <span className="field-hint">{selectedWorkspace.name}</span>
            )}
          </div>
          <div className="pane-scroll">
            {!selectedWorkspace ? (
              <div className="empty-state">Select a profile to view its Inbox.</div>
            ) : snapshot.inbox.length === 0 ? (
              <div className="empty-state">
                <div>No tracked To-Dos in this account Inbox.</div>
                <div className="field-hint">
                  Tracked: assigned issues and @mentions on issues or merge requests.
                </div>
              </div>
            ) : (
              snapshot.inbox.map((item) => {
                const isSelected = item.id === snapshot.selected_todo_id;
                const ts = Date.parse(item.created_at);
                return (
                  <div
                    key={item.id}
                    className={`todo-card ${isSelected ? "selected" : ""}`}
                    onClick={() => void api.selectTodo(item.id)}
                  >
                    <div className="todo-top">
                      <span className="todo-locator">
                        {item.kind_label} {item.locator}
                      </span>
                      <span
                        className={`badge ${
                          item.kind === "MergeRequest" ? "badge-accent" : "badge-gitlab"
                        }`}
                      >
                        {item.action_label}
                      </span>
                    </div>
                    <div className="todo-title" title={item.title}>
                      {item.title}
                    </div>
                    <div className="todo-footer">
                      <span>Project #{item.project_id}</span>
                      <span>
                        {Number.isFinite(ts) ? formatRelativeMs(ts) : item.created_at}
                      </span>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </section>

        {/* Right: Detail & AI */}
        <DetailPane
          workspace={selectedWorkspace}
          todo={selectedTodo}
          detail={snapshot.current_detail}
          detailLoading={snapshot.detail_loading}
          targetBusy={snapshot.selected_target_busy}
          controls={snapshot.controls}
          modelCatalog={snapshot.model_catalog}
          onRunAction={(action) => void runAction(action, false)}
        />
      </main>

      {workspaceModalTarget !== null && (
        <WorkspaceModal
          workspace={workspaceModalTarget === "new" ? null : workspaceModalTarget}
          onClose={() => setWorkspaceModalTarget(null)}
        />
      )}

      {disclosurePrompt && (
        <AiDisclosureModal
          prompt={disclosurePrompt}
          onCancel={() => setDisclosurePrompt(null)}
          onConfirm={() => {
            const action = disclosurePrompt.action;
            setDisclosurePrompt(null);
            void runAction(action, true);
          }}
        />
      )}
    </div>
  );
};
