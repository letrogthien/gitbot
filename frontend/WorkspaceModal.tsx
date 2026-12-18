import React, { useState } from "react";
import { api } from "./api";
import type { SaveWorkspaceInput, WorkspaceDto } from "./types";

interface WorkspaceModalProps {
  workspace: WorkspaceDto | null;
  onClose: () => void;
}

export const WorkspaceModal: React.FC<WorkspaceModalProps> = ({ workspace, onClose }) => {
  const isNew = workspace === null;

  const [name, setName] = useState(workspace?.name ?? "");
  const [base, setBase] = useState(workspace?.base ?? "https://gitlab.com");
  const [token, setToken] = useState("");
  const [enabled, setEnabled] = useState(workspace?.enabled ?? true);
  const [autoRead, setAutoRead] = useState(workspace?.auto_read ?? false);
  const [autoSummary, setAutoSummary] = useState(workspace?.auto_summary ?? false);
  const [autoSource, setAutoSource] = useState(workspace?.auto_source ?? false);
  const [autoDraft, setAutoDraft] = useState(workspace?.auto_draft ?? false);
  const [aiAck, setAiAck] = useState(workspace?.global_ai_opt_in ?? false);
  const [remote, setRemote] = useState(workspace?.remote ?? "");
  const [branch, setBranch] = useState(workspace?.branch ?? "");
  const [exportDir, setExportDir] = useState(workspace?.export_dir ?? "");
  const [endpoint, setEndpoint] = useState(workspace?.endpoint ?? "");

  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const anyAi = autoSummary || autoSource || autoDraft;

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    setError(null);
    const input: SaveWorkspaceInput = {
      id: workspace?.id ?? 0,
      name,
      base,
      token: token.trim().length > 0 ? token : null,
      enabled,
      auto_read: autoRead,
      auto_summary: autoSummary,
      auto_source: autoSource,
      auto_draft: autoDraft,
      ai_acknowledged: aiAck,
      remote,
      branch,
      export_dir: exportDir,
      endpoint,
    };
    try {
      await api.saveWorkspace(input);
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    if (!workspace) return;
    setDeleting(true);
    setError(null);
    try {
      await api.deleteWorkspace(workspace.id);
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
      >
        <div className="modal-head">
          <h3 className="modal-title">
            {isNew ? "Add GitLab Account Profile" : `Edit Profile: ${workspace.name}`}
          </h3>
          <button className="btn btn-sm btn-ghost" onClick={onClose}>
            Close
          </button>
        </div>

        <form onSubmit={(e) => void handleSave(e)}>
          <div className="modal-body">
            {error && <div className="inline-error">{error}</div>}

            <div className="form-grid">
              <label className="field">
                <span className="field-label">Display Name</span>
                <input
                  className="text-input"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="Work GitLab"
                  required
                />
              </label>

              <label className="field">
                <span className="field-label">GitLab Instance URL</span>
                <input
                  className="text-input"
                  value={base}
                  onChange={(e) => setBase(e.target.value)}
                  placeholder="https://gitlab.com"
                  required
                />
              </label>

              <label className="field field-full">
                <span className="field-label">
                  Personal Access Token{" "}
                  {isNew ? "(stored in Secret Service)" : "(leave blank to keep current)"}
                </span>
                <input
                  className="text-input"
                  type="password"
                  value={token}
                  onChange={(e) => setToken(e.target.value)}
                  placeholder={isNew ? "glpat-..." : "•••••••• (unchanged)"}
                  required={isNew}
                />
              </label>

              <div className="field field-full">
                <span className="field-label">Monitoring &amp; Automation</span>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={enabled}
                    onChange={(e) => setEnabled(e.target.checked)}
                  />
                  <span>Enable background polling for this profile</span>
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={autoRead}
                    onChange={(e) => setAutoRead(e.target.checked)}
                  />
                  <span>Auto-load issue / MR details on new To-Do</span>
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={autoSummary}
                    onChange={(e) => setAutoSummary(e.target.checked)}
                  />
                  <span>Auto-generate AI summary on new To-Do</span>
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={autoSource}
                    onChange={(e) => setAutoSource(e.target.checked)}
                  />
                  <span>Auto-run AI source analysis on new To-Do</span>
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={autoDraft}
                    onChange={(e) => setAutoDraft(e.target.checked)}
                  />
                  <span>Auto-draft AI reply on new To-Do</span>
                </label>
              </div>

              {anyAi && (
                <div className="field field-full">
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={aiAck}
                      onChange={(e) => setAiAck(e.target.checked)}
                    />
                    <span>
                      I acknowledge that OpenCode sends issue/MR discussions and bounded
                      source snippets to the configured AI provider.
                    </span>
                  </label>
                </div>
              )}

              <label className="field">
                <span className="field-label">Git Remote / Repo Path (for Analyze Source)</span>
                <input
                  className="text-input"
                  value={remote}
                  onChange={(e) => setRemote(e.target.value)}
                  placeholder="git@gitlab.com:group/repo.git or /path/to/repo"
                />
              </label>

              <label className="field">
                <span className="field-label">Git Branch (default: main)</span>
                <input
                  className="text-input"
                  value={branch}
                  onChange={(e) => setBranch(e.target.value)}
                  placeholder="main"
                />
              </label>

              <label className="field">
                <span className="field-label">Markdown Export Directory</span>
                <input
                  className="text-input"
                  value={exportDir}
                  onChange={(e) => setExportDir(e.target.value)}
                  placeholder="Default (~/.local/share/gitbot/exports)"
                />
              </label>

              <label className="field">
                <span className="field-label">OpenCode Fallback Endpoint</span>
                <input
                  className="text-input"
                  value={endpoint}
                  onChange={(e) => setEndpoint(e.target.value)}
                  placeholder="http://127.0.0.1:4096"
                />
              </label>
            </div>
          </div>

          <div className="modal-foot">
            <div>
              {!isNew && !confirmDelete && (
                <button
                  type="button"
                  className="btn btn-danger btn-sm"
                  disabled={saving || deleting || workspace.busy}
                  onClick={() => setConfirmDelete(true)}
                >
                  Delete Profile
                </button>
              )}
              {!isNew && confirmDelete && (
                <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                  <span className="field-hint">Confirm delete local profile?</span>
                  <button
                    type="button"
                    className="btn btn-danger btn-xs"
                    disabled={deleting}
                    onClick={() => void handleDelete()}
                  >
                    {deleting ? "Deleting..." : "Yes, Delete"}
                  </button>
                  <button
                    type="button"
                    className="btn btn-xs"
                    onClick={() => setConfirmDelete(false)}
                  >
                    Cancel
                  </button>
                </div>
              )}
            </div>

            <div style={{ display: "flex", gap: 8 }}>
              <button type="button" className="btn" onClick={onClose}>
                Cancel
              </button>
              <button type="submit" className="btn btn-primary" disabled={saving || deleting}>
                {saving ? "Saving..." : "Save Profile"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
};
