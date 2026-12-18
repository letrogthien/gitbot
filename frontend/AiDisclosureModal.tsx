import React from "react";
import type { ManualAction } from "./types";

export interface DisclosurePromptState {
  action: ManualAction;
  profile_name: string;
  target_label: string;
  action_name: string;
  disclosure_body: string;
}

interface AiDisclosureModalProps {
  prompt: DisclosurePromptState;
  onCancel: () => void;
  onConfirm: () => void;
}

export const AiDisclosureModal: React.FC<AiDisclosureModalProps> = ({
  prompt,
  onCancel,
  onConfirm,
}) => {
  return (
    <div className="modal-backdrop" onClick={onCancel}>
      <div
        className="modal-card"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
      >
        <div className="modal-head">
          <h3 className="modal-title">AI Data Disclosure — {prompt.action_name}</h3>
          <button className="btn btn-sm btn-ghost" onClick={onCancel}>
            Close
          </button>
        </div>

        <div className="modal-body">
          <div style={{ whiteSpace: "pre-wrap", fontSize: 13 }}>{prompt.disclosure_body}</div>
        </div>

        <div className="modal-foot">
          <span className="field-hint">
            Profile: {prompt.profile_name} · {prompt.target_label}
          </span>
          <div style={{ display: "flex", gap: 8 }}>
            <button className="btn" onClick={onCancel}>
              Cancel
            </button>
            <button className="btn btn-primary" onClick={onConfirm}>
              Acknowledge &amp; Run {prompt.action_name}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
