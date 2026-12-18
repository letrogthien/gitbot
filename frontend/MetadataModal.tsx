import React, { useMemo, useState } from "react";
import { api, parseLabelList } from "./api";
import type { Issue } from "./types";

interface MetadataModalProps {
  issue: Issue;
  targetLabel: string;
  onClose: () => void;
}

export const MetadataModal: React.FC<MetadataModalProps> = ({
  issue,
  targetLabel,
  onClose,
}) => {
  const [addRaw, setAddRaw] = useState("");
  const [removeRaw, setRemoveRaw] = useState("");
  const [assignRaw, setAssignRaw] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const addList = useMemo(() => parseLabelList(addRaw), [addRaw]);
  const removeList = useMemo(() => parseLabelList(removeRaw), [removeRaw]);

  const parsedAssign = useMemo(() => {
    const trimmed = assignRaw.trim();
    if (!trimmed) return { valid: true, value: null as number | null };
    if (!/^\d+$/.test(trimmed)) return { valid: false, value: null };
    const id = Number(trimmed);
    return Number.isSafeInteger(id) && id > 0
      ? { valid: true, value: id }
      : { valid: false, value: null };
  }, [assignRaw]);

  const previewLabels = useMemo(() => {
    const removeSet = new Set(removeList);
    const merged = issue.labels.filter((l) => !removeSet.has(l));
    for (const lbl of addList) {
      if (!merged.includes(lbl)) merged.push(lbl);
    }
    return merged;
  }, [issue.labels, addList, removeList]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!parsedAssign.valid) {
      setError("Assign User ID must be a positive integer.");
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      await api.acceptMetadata({
        add: addList,
        remove: removeList,
        assign: parsedAssign.value,
        expected: issue,
      });
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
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
          <h3 className="modal-title">Labels &amp; Assign — {targetLabel}</h3>
          <button className="btn btn-sm btn-ghost" onClick={onClose}>
            Close
          </button>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)}>
          <div className="modal-body">
            {error && <div className="inline-error">{error}</div>}

            <div className="field">
              <span className="field-label">Current Labels</span>
              <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                {issue.labels.length === 0 ? (
                  <span className="field-hint">(none)</span>
                ) : (
                  issue.labels.map((l) => (
                    <span className="badge badge-neutral" key={l}>
                      {l}
                    </span>
                  ))
                )}
              </div>
            </div>

            <div className="field">
              <span className="field-label">Current Assignees</span>
              <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                {issue.assignees.length === 0 ? (
                  <span className="field-hint">(unassigned)</span>
                ) : (
                  issue.assignees.map((u) => (
                    <span className="badge badge-accent" key={u.id}>
                      @{u.username} (#{u.id})
                    </span>
                  ))
                )}
              </div>
            </div>

            <label className="field">
              <span className="field-label">Add Labels (comma-separated)</span>
              <input
                className="text-input"
                value={addRaw}
                onChange={(e) => setAddRaw(e.target.value)}
                placeholder="triage, bug"
              />
            </label>

            <label className="field">
              <span className="field-label">Remove Labels (comma-separated)</span>
              <input
                className="text-input"
                value={removeRaw}
                onChange={(e) => setRemoveRaw(e.target.value)}
                placeholder="needs-info"
              />
            </label>

            <label className="field">
              <span className="field-label">
                Add Assignee by GitLab User ID (keeps existing assignees)
              </span>
              <input
                className="text-input"
                value={assignRaw}
                onChange={(e) => setAssignRaw(e.target.value)}
                placeholder="e.g. 42"
              />
            </label>

            <div className="field">
              <span className="field-label">Resulting Labels Preview</span>
              <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                {previewLabels.length === 0 ? (
                  <span className="field-hint">(none)</span>
                ) : (
                  previewLabels.map((l) => (
                    <span className="badge badge-success" key={l}>
                      {l}
                    </span>
                  ))
                )}
              </div>
            </div>
          </div>

          <div className="modal-foot">
            <span className="field-hint">
              Draft reply is not modified by metadata updates.
            </span>
            <div style={{ display: "flex", gap: 8 }}>
              <button type="button" className="btn" onClick={onClose}>
                Cancel
              </button>
              <button
                type="submit"
                className="btn btn-primary"
                disabled={submitting || !parsedAssign.valid}
              >
                {submitting ? "Applying..." : "Accept"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
};
