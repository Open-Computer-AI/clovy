import { IconFileText } from "central-icons/IconFileText";
import { IconPlusMedium } from "central-icons/IconPlusMedium";
import type { RefObject } from "react";

export function AgentComposerAttachButton({
  buttonRef,
  label,
  open,
  onClick,
}: {
  buttonRef?: RefObject<HTMLButtonElement>;
  label: string;
  open: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      ref={buttonRef}
      className="agent-composer-attach"
      aria-label={label}
      title="Add"
      aria-haspopup="menu"
      aria-expanded={open}
      data-open={open || undefined}
      onClick={onClick}
    >
      <IconPlusMedium size={18} />
    </button>
  );
}

export function AgentComposerAttachFiles({
  onClick,
  disabled,
}: {
  onClick: () => void;
  disabled?: boolean;
}) {
  return (
    <button type="button" role="menuitem" onClick={onClick} disabled={disabled}>
      <span className="agent-attach-menu-icon">
        <IconFileText size={16} aria-hidden />
      </span>
      <span className="agent-attach-menu-label">Attach files</span>
    </button>
  );
}
