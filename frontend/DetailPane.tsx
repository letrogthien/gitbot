import React, { useEffect, useState } from "react";
import { api, parseLabelList } from "./api";
import { MetadataModal } from "./MetadataModal";
import type {
  DetailControlsDto,
  DetailDto,
  ManualAction,
  ModelCatalogDto,
  TodoDto,
  WorkspaceDto,
} from "./types";

interface DetailPaneProps {
  workspace: WorkspaceDto | null;
  todo: TodoDto | null;
  detail: DetailDto | null;
  detailLoading: boolean;
  targetBusy: boolean;
  controls: DetailControlsDto;
  modelCatalog: ModelCatalogDto;
  onRunAction: (action: ManualAction) => void;
}

export const DetailPane: React.FC<DetailPaneProps> = ({
  workspace,
  todo,
  detail,
  detailLoading,
  targetBusy,
  controls,
  modelCatalog,
  onRunAction,
}) => {
  const [comment, setComment] = useState("");
  const [addLabels, setAddLabels] = useState("");
  const [removeLabels, setRemoveLabels] = useState("");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [showMetadataModal, setShowMetadataModal] = useState(false);
  const [accepting, setAccepting] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  const syncKey = `${todo?.id ?? "none"}|${detail?.status ?? ""}|${detail?.draft?.comment ?? ""}|${detail?.draft?.add.join(",") ?? ""}|${detail?.draft?.remove.join(",") ?? ""}`;

  useEffect(() => {
    setComment(detail?.draft?.comment ?? "");
    setAddLabels(detail?.draft?.add.join(", ") ?? "");
    setRemoveLabels(detail?.draft?.remove.join(", ") ?? "");
    setLocalError(null);
  }, [syncKey]);

  const copyText = async (key: string, text: string) => {
    if (!text.trim()) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? null : prev));
      }, 1600);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  };

  const handleOpenGitlab = async () => {
    setLocalError(null);
    try {
      if (detail?.issue.web_url) {
        await api.openUrlInBrowser(detail.issue.web_url);
      } else if (workspace && todo) {
        await api.openNotificationInGitlab({
          workspaceId: workspace.id,
          accountBase: workspace.base,
          accountId: workspace.account_id,
          todoId: todo.id,
        });
      }
    } catch (err) {
      setLocalError(String(err));
    }
  };

  const handleAcceptDraft = async () => {
    setAccepting(true);
    setLocalError(null);
    try {
      await api.acceptDraft({
        comment,
        add: parseLabelList(addLabels),
        remove: parseLabelList(removeLabels),
        expected_labels: detail?.draft?.expected_labels ?? detail?.issue.labels ?? [],
      });
    } catch (err) {
      setLocalError(String(err));
    } finally {
      setAccepting(false);
    }
  };

  if (!workspace) {
    return (
      <div className="detail-pane">
        <div className="empty-state">
          <div style={{ fontSize: 16, fontWeight: 700, color: "var(--text)" }}>
            Welcome to GitLab Inbox
          </div>
          <div>Add a GitLab account profile to start monitoring To-Dos.</div>
        </div>
      </div>
    );
  }

  if (!todo) {
    return (
      <div className="detail-pane">
        <div className="empty-state">
          <div style={{ fontSize: 15, fontWeight: 700, color: "var(--text)" }}>
            Select a To-Do from the Inbox
          </div>
          <div>
            Choose an Issue or Merge Request on the left to inspect discussion, run AI
            analysis, edit labels/assignees, or send a reply.
          </div>
        </div>
      </div>
    );
  }

  const issue = detail?.issue;

  return (
    <div className="detail-pane">
      <div className="detail-header">
        <div className="detail-title-row">
          <div style={{ minWidth: 0 }}>
            <h2 className="detail-title">{issue?.title ?? todo.title}</h2>
            <div className="detail-sub" style={{ marginTop: 6 }}>
              <span
                className={`badge ${
                  todo.kind === "MergeRequest" ? "badge-accent" : "badge-gitlab"
                }`}
              >
                {todo.target_label}
              </span>
              <span className="badge badge-neutral">{todo.action_label}</span>
              {detail?.status && (
                <span
                  className={`badge ${
                    detail.labels_pending ? "badge-warning" : "badge-success"
                  }`}
                >
                  {detail.status}
                </span>
              )}
              {(detailLoading || targetBusy) && (
                <span className="badge badge-accent">
                  <span className="spinner" /> Working…
                </span>
              )}
              {issue && (
                <span>
                  Author: <strong>@{issue.author.username}</strong>
                </span>
              )}
            </div>
          </div>

          <div style={{ display: "flex", gap: 7, flexShrink: 0 }}>
            <button
              className="btn btn-sm"
              disabled={!issue || targetBusy || detailLoading}
              onClick={() => setShowMetadataModal(true)}
            >
              Labels &amp; Assign
            </button>
            <button className="btn btn-sm" onClick={() => void handleOpenGitlab()}>
              Open in GitLab
            </button>
          </div>
        </div>

        {issue && (
          <div style={{ display: "flex", flexWrap: "wrap", gap: 6, alignItems: "center" }}>
            <span className="field-hint">Labels:</span>
            {issue.labels.length === 0 ? (
              <span className="field-hint">(none)</span>
            ) : (
              issue.labels.map((lbl) => (
                <span className="badge badge-neutral" key={lbl}>
                  {lbl}
                </span>
              ))
            )}
            <span className="field-hint" style={{ marginLeft: 8 }}>
              Assignees:
            </span>
            {issue.assignees.length === 0 ? (
              <span className="field-hint">(none)</span>
            ) : (
              issue.assignees.map((u) => (
                <span className="badge badge-accent" key={u.id}>
                  @{u.username}
                </span>
              ))
            )}
          </div>
        )}

        <div className="toolbar">
          <button
            className="btn btn-sm"
            disabled={!controls.can_read}
            onClick={() => onRunAction("read")}
          >
            Load Details
          </button>
          <button
            className="btn btn-sm"
            disabled={!controls.can_summary}
            onClick={() => onRunAction("summary")}
          >
            Summarize (AI)
          </button>
          <button
            className="btn btn-sm"
            disabled={!controls.can_source}
            onClick={() => onRunAction("source")}
          >
            Analyze Source (AI)
          </button>
          <button
            className="btn btn-sm"
            disabled={!controls.can_draft}
            onClick={() => onRunAction("draft")}
          >
            Draft Reply (AI)
          </button>
          <button
            className="btn btn-sm"
            disabled={!controls.can_export}
            onClick={() => onRunAction("export")}
          >
            Export Markdown
          </button>
        </div>

        <div className="model-bar">
          <span className="field-label">OpenCode Model:</span>
          <select
            className="select-input model-select"
            disabled={!modelCatalog.can_select}
            value={modelCatalog.selected_model}
            onChange={(e) => void api.selectModel(e.target.value)}
          >
            <option value="">OpenCode default</option>
            {modelCatalog.items.map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </select>
          <button
            className="btn btn-sm"
            disabled={!modelCatalog.can_refresh}
            onClick={() => void api.refreshModels()}
          >
            {modelCatalog.is_loading ? "Refreshing..." : "Refresh models"}
          </button>
          <span className={`model-status ${modelCatalog.is_error ? "error" : ""}`}>
            {modelCatalog.status_text}
          </span>
        </div>
      </div>

      <div className="detail-scroll">
        {localError && (
          <div className="inline-error" style={{ marginBottom: 12 }}>
            {localError}
          </div>
        )}

        <div className="section-card">
          <div className="section-head">
            <span className="section-title">Discussion</span>
            {detail?.discussion_text && (
              <button
                className="btn btn-xs"
                onClick={() => void copyText("discussion", detail.discussion_text)}
              >
                {copiedKey === "discussion" ? "Copied!" : "Copy"}
              </button>
            )}
          </div>
          <div className={`scroll-box ${detail?.discussion_text ? "" : "muted"}`}>
            {detailLoading
              ? "Loading details from local store…"
              : detail?.discussion_text ||
                "No cached discussion yet. Click Load Details to fetch this item from GitLab."}
          </div>
          {detail?.detected_mentions && (
            <div className="mentions-line">{detail.detected_mentions}</div>
          )}
        </div>

        <div className="section-card">
          <div className="section-head">
            <span className="section-title">Summary</span>
            <button
              className="btn btn-xs"
              disabled={!detail?.summary.trim()}
              onClick={() => void copyText("summary", detail?.summary ?? "")}
            >
              {copiedKey === "summary" ? "Copied!" : "Copy"}
            </button>
          </div>
          <div className={`scroll-box ${detail?.summary.trim() ? "" : "muted"}`}>
            {detail?.summary.trim()
              ? detail.summary
              : "No summary yet. Click Summarize (AI) to generate one."}
          </div>
        </div>

        <div className="section-card">
          <div className="section-head">
            <span className="section-title">Source Analysis</span>
            <button
              className="btn btn-xs"
              disabled={!detail?.source.trim()}
              onClick={() => void copyText("source", detail?.source ?? "")}
            >
              {copiedKey === "source" ? "Copied!" : "Copy"}
            </button>
          </div>
          <div className={`scroll-box ${detail?.source.trim() ? "" : "muted"}`}>
            {detail?.source.trim()
              ? detail.source
              : "No source analysis yet. Configure a Git remote/repo on the profile and click Analyze Source (AI)."}
          </div>
        </div>

        <div className="section-card">
          <div className="section-head">
            <span className="section-title">Draft Reply &amp; Labels</span>
            <button
              className="btn btn-xs"
              disabled={!comment.trim()}
              onClick={() => void copyText("draft", comment)}
            >
              {copiedKey === "draft" ? "Copied!" : "Copy"}
            </button>
          </div>

          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <label className="field">
              <span className="field-label">Reply Comment</span>
              <textarea
                className="textarea-input"
                rows={6}
                disabled={!controls.draft_inputs_enabled || accepting}
                value={comment}
                onChange={(e) => setComment(e.target.value)}
                placeholder="Write a reply or click Draft Reply (AI)..."
              />
            </label>

            <div className="form-grid">
              <label className="field">
                <span className="field-label">Add Labels (comma-separated)</span>
                <input
                  className="text-input"
                  disabled={!controls.draft_inputs_enabled || accepting}
                  value={addLabels}
                  onChange={(e) => setAddLabels(e.target.value)}
                  placeholder="triaged, confirmed"
                />
              </label>

              <label className="field">
                <span className="field-label">Remove Labels (comma-separated)</span>
                <input
                  className="text-input"
                  disabled={!controls.draft_inputs_enabled || accepting}
                  value={removeLabels}
                  onChange={(e) => setRemoveLabels(e.target.value)}
                  placeholder="needs-triage"
                />
              </label>
            </div>

            <div className="draft-actions">
              <span className="field-hint">
                {detail?.export_path
                  ? `Last export: ${detail.export_path}`
                  : "Nothing is posted to GitLab until you click Accept & Send."}
              </span>
              <div style={{ display: "flex", gap: 8 }}>
                {controls.can_retry_labels && (
                  <button
                    className="btn btn-sm"
                    disabled={accepting}
                    onClick={() => onRunAction("retry_labels")}
                  >
                    Retry Labels
                  </button>
                )}
                <button
                  className="btn btn-sm btn-success"
                  disabled={!controls.can_accept || accepting}
                  onClick={() => void handleAcceptDraft()}
                >
                  {accepting ? "Sending..." : "Accept & Send"}
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>

      {showMetadataModal && issue && (
        <MetadataModal
          issue={issue}
          targetLabel={todo.target_label}
          onClose={() => setShowMetadataModal(false)}
        />
      )}
    </div>
  );
};
