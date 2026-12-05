import { AnimatePresence, motion, useReducedMotion } from "framer-motion";

// Framer transforms require same-shape numeric values, so this mirrors the
// 2px --sp-px token rather than passing that CSS variable into the mixer.
const AGENT_THINKING_OFFSET_PX = 2;

/**
 * Bottom-of-timeline responding affordance. The presence host stays mounted
 * while runtime events have no visible output, preserving the shimmer phase;
 * once output arrives, the label gets a brief handoff instead of disappearing.
 */
export function AgentThinking({
  visible,
  variant = "label",
  label = "Clovy is typing",
  status,
  animate = true,
}: {
  visible: boolean;
  variant?: "label" | "typing-bubble";
  label?: string;
  /** What the agent says it is doing ("🔍 Searching the web"), shown in place of the dots. */
  status?: string;
  animate?: boolean;
}) {
  const reduceMotion = useReducedMotion();

  return (
    <AnimatePresence initial={false} mode="popLayout">
      {visible ? (
        <motion.div
          key="agent-thinking"
          className="agent-thinking"
          data-variant={variant}
          data-static={animate ? undefined : "true"}
          role="status"
          aria-live="polite"
          aria-atomic="true"
          initial={reduceMotion ? { opacity: 0 } : { opacity: 0, y: AGENT_THINKING_OFFSET_PX }}
          animate={{ opacity: 1, y: 0 }}
          exit={reduceMotion ? { opacity: 0 } : { opacity: 0, y: -AGENT_THINKING_OFFSET_PX }}
          transition={{
            // Framer Motion takes seconds; these mirror --t-fast/--t-med. The
            // Home typing dots drift in slowly — ephemeral presence, not a
            // status flip.
            duration: !animate ? 0 : reduceMotion ? 0.1 : variant === "typing-bubble" ? 0.55 : 0.16,
            ease: [0.22, 1, 0.36, 1],
          }}
        >
          {variant === "typing-bubble" && status ? (
            <span className="text-shimmer shimmer agent-thinking-status">{status}</span>
          ) : variant === "typing-bubble" ? (
            <>
              <span className="visually-hidden">{label}</span>
              <span className="agent-typing-dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </span>
            </>
          ) : (
            <span className="text-shimmer shimmer agent-thinking-label">Thinking…</span>
          )}
        </motion.div>
      ) : null}
    </AnimatePresence>
  );
}
