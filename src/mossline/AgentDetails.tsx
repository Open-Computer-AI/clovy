import { IconCrossSmall } from "central-icons/IconCrossSmall";
import { IconGlobe } from "central-icons/IconGlobe";
import { type ReactNode, useState } from "react";

export function AgentDetails({
  name,
  providerName,
  channel,
  activity,
  avatar,
  alias,
  viewerLabel,
  onOpenViewer,
  onClose,
  onRename,
}: {
  name: string;
  providerName: string;
  channel: string;
  activity?: string;
  avatar: ReactNode;
  alias: string;
  viewerLabel?: string;
  onOpenViewer: () => void;
  onClose: () => void;
  onRename: (label: string) => void;
}) {
  const [draft, setDraft] = useState(alias);
  const dirty = draft.trim() !== alias;

  return (
    <section
      className="sidebar-identity-menu mossline-profile"
      id="mossline-profile"
      aria-label={`${name} details`}
    >
      <div className="mossline-profile-heading">
        {avatar}
        <div>
          <strong>{name}</strong>
          <p>{activity || channel}</p>
        </div>
        <button
          type="button"
          className="icon-button mossline-profile-close"
          onClick={onClose}
          aria-label="Close agent details"
        >
          <IconCrossSmall size={16} />
        </button>
      </div>
      {viewerLabel && (
        <button type="button" className="mossline-profile-viewer" onClick={onOpenViewer}>
          <IconGlobe size={16} />
          {viewerLabel}
        </button>
      )}
      <form
        className="mossline-profile-name"
        onSubmit={(event) => {
          event.preventDefault();
          if (dirty) onRename(draft.trim());
        }}
      >
        <label htmlFor="mossline-agent-name">Display name in Clovy</label>
        <div>
          <input
            className="dialog-input"
            id="mossline-agent-name"
            value={draft}
            placeholder={providerName}
            maxLength={80}
            onChange={(event) => setDraft(event.currentTarget.value)}
          />
          <button type="submit" disabled={!dirty}>
            Save
          </button>
        </div>
        {alias && providerName !== alias && <p>Provider name · {providerName}</p>}
      </form>
    </section>
  );
}
