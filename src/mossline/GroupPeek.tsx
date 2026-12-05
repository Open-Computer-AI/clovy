import { type ReactNode, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

export type AgentActivity = "working" | "waiting" | "idle";

export const activityLabels: Record<AgentActivity, string> = {
  working: "Working",
  waiting: "Needs you",
  idle: "Idle",
};

const GAP = 8;
const MARGIN = 8;

/**
 * What a folded group is up to, beside its header: each member with its live
 * face and whether it is working, needs you, or idle. Opens on hover, so it
 * stays a glance: nothing in it is a control.
 */
export function GroupPeek({
  anchor,
  title,
  members,
}: {
  anchor: HTMLElement;
  title: string;
  members: {
    id: string;
    name: string;
    detail?: string;
    face: ReactNode;
    activity: AgentActivity;
  }[];
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    const card = ref.current;
    if (!card) return;
    // Beside the sidebar's edge, not over the rows you are pointing at.
    const sidebar = anchor.closest<HTMLElement>(".mossline-sidebar") ?? anchor;
    const edge = sidebar.getBoundingClientRect().right;
    const header = anchor.getBoundingClientRect();
    const height = card.getBoundingClientRect().height;
    setPlace({
      left: edge + GAP,
      top: Math.max(MARGIN, Math.min(header.top - 6, window.innerHeight - height - MARGIN)),
    });
  }, [anchor]);

  const busy = members.filter((member) => member.activity !== "idle").length;
  const waiting = members.filter((member) => member.activity === "waiting").length;
  const summary = waiting
    ? `${waiting} ${waiting === 1 ? "needs" : "need"} you`
    : busy
      ? `${busy} working`
      : "All idle";

  return createPortal(
    <div
      ref={ref}
      className="mossline-group-peek"
      role="status"
      aria-label={`${title}: ${summary}`}
      data-placed={place ? "" : undefined}
      style={place ? { left: place.left, top: place.top } : { left: 0, top: 0 }}
    >
      <div className="mossline-group-peek-title">
        <span>{title}</span>
        <span>{summary}</span>
      </div>
      <ul>
        {members.map((member) => (
          <li key={member.id} data-activity={member.activity}>
            {member.face}
            <span className="mossline-group-peek-name">
              {member.name}
              {member.detail && <span className="mossline-nav-detail"> {member.detail}</span>}
            </span>
            <span className="mossline-group-peek-state">{activityLabels[member.activity]}</span>
          </li>
        ))}
      </ul>
    </div>,
    document.body,
  );
}
