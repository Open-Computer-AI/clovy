import { IconArrowUndoUp } from "central-icons/IconArrowUndoUp";
import { IconCall } from "central-icons/IconCall";
import { IconClock } from "central-icons/IconClock";
import { IconCrossSmall } from "central-icons/IconCrossSmall";
import { IconFileText } from "central-icons/IconFileText";
import { IconGlobe } from "central-icons/IconGlobe";
import { IconMacbook } from "central-icons/IconMacbook";
import { IconPencil } from "central-icons/IconPencil";
import { IconPlusSmall } from "central-icons/IconPlusSmall";
import { IconStudioDisplay } from "central-icons/IconStudioDisplay";
import { IconTrashCan } from "central-icons/IconTrashCan";
import { type ReactNode, useCallback, useEffect, useMemo, useState } from "react";
import { Spinner } from "../components/ui/Spinner";
import {
  type AgentId,
  type Connection,
  type Entry,
  type FoState,
  isDot,
  isFoChat,
  isGrok,
} from "./model";
import { inboxRequest } from "./useInbox";

export type GrokRoutine = {
  automationId: string;
  id: string;
  name: string;
  prompt: string;
  trigger: string;
  schedule: string;
  enabled: boolean;
  nextRunAt: string | null;
};

export type GrokLibraryFile = {
  section: "team" | "only-you";
  name: string;
  path: string;
  sizeBytes: number;
  mimeType: string;
  updatedAt: string | null;
};

export type GrokComputerInfo = {
  id?: string;
  name?: string;
  status?: string;
  state?: string;
};

type GrokInspectorPayload = {
  routines: GrokRoutine[];
  files: GrokLibraryFile[];
  computers: GrokComputerInfo[];
  settings?: Record<string, unknown>;
  analytics?: Record<string, unknown>;
};

type DotInspectorPayload = {
  computerStatus: string;
  profile?: { name?: string; description?: string };
};

export type VoicePrefs = {
  voice: string;
  speed: string;
  language: string;
};

const VOICE_PREFS_KEY = "mossline:voicePrefs";
const DEFAULT_VOICE_PREFS: VoicePrefs = {
  voice: "Liora",
  speed: "1x",
  language: "auto",
};

export function loadVoicePrefs(agentId: string): VoicePrefs {
  try {
    const raw = JSON.parse(localStorage.getItem(VOICE_PREFS_KEY) || "{}") as Record<
      string,
      Partial<VoicePrefs>
    >;
    const entry = raw[agentId] || {};
    return {
      voice: entry.voice || DEFAULT_VOICE_PREFS.voice,
      speed: entry.speed || DEFAULT_VOICE_PREFS.speed,
      language: entry.language || DEFAULT_VOICE_PREFS.language,
    };
  } catch {
    return { ...DEFAULT_VOICE_PREFS };
  }
}

export function saveVoicePrefs(agentId: string, prefs: VoicePrefs) {
  try {
    const raw = JSON.parse(localStorage.getItem(VOICE_PREFS_KEY) || "{}") as Record<
      string,
      VoicePrefs
    >;
    raw[agentId] = prefs;
    localStorage.setItem(VOICE_PREFS_KEY, JSON.stringify(raw));
  } catch {
    // Ignore storage quota errors cleanly.
  }
}

function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return "";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function formatRoutineSubtitle(routine: GrokRoutine): string {
  if (routine.schedule) return routine.schedule;
  if (routine.trigger) return `Trigger: ${routine.trigger}`;
  if (routine.prompt) return routine.prompt;
  return "Scheduled routine";
}

function isComputerAwake(status?: string): boolean {
  const s = (status || "").toLowerCase();
  return s === "running" || s === "connected" || s === "active" || s === "online" || s === "ready";
}

export function AgentInspector({
  agentId,
  name,
  avatar,
  connection,
  entries,
  mode,
  fo,
  dotActivityText,
  grokActivity,
  canComputer,
  canEdit,
  canCall,
  onCall,
  onOpenComputer,
  onEdit,
  onClose,
  onOpenSettings,
  onNewFoChat,
  onOpenFoHistory,
  onOpenSlack,
  onOpenBotFile,
}: {
  agentId: AgentId;
  name: string;
  avatar: ReactNode;
  connection?: Connection;
  entries: Entry[];
  mode: "sample" | "live";
  fo?: FoState;
  dotActivityText?: string;
  grokActivity?: string | null;
  canComputer: boolean;
  canEdit: boolean;
  canCall?: boolean;
  onCall?: () => void;
  onOpenComputer: () => void;
  onEdit: () => void;
  onClose: () => void;
  onOpenSettings: () => void;
  onNewFoChat?: () => void;
  onOpenFoHistory?: () => void;
  onOpenSlack?: () => void;
  onOpenBotFile?: (entryId: string) => void;
}) {
  const [tab, setTab] = useState<"details" | "library">("details");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [grokData, setGrokData] = useState<GrokInspectorPayload | null>(null);
  const [dotData, setDotData] = useState<DotInspectorPayload | null>(null);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [waking, setWaking] = useState(false);
  const [interrupting, setInterrupting] = useState(false);
  const [voicePrefs, setVoicePrefs] = useState<VoicePrefs>(() => loadVoicePrefs(agentId));

  const grok = isGrok(agentId);
  const dot = isDot(agentId);
  const foChat = agentId === "fo" || isFoChat(agentId);

  useEffect(() => {
    setVoicePrefs(loadVoicePrefs(agentId));
    setError("");
  }, [agentId]);

  const loadInspector = useCallback(async () => {
    if (mode !== "live") return;
    if (grok) {
      setLoading(true);
      setError("");
      try {
        const res = await inboxRequest<GrokInspectorPayload>(
          `/api/grok/inspector?agent=${encodeURIComponent(agentId)}`,
        );
        setGrokData(res);
      } catch (err) {
        setError(err instanceof Error ? err.message : "Could not load bot details.");
      } finally {
        setLoading(false);
      }
    } else if (dot) {
      setLoading(true);
      setError("");
      try {
        const res = await inboxRequest<DotInspectorPayload>(`/api/${agentId}/inspector`);
        setDotData(res);
      } catch {
        setDotData(null);
      } finally {
        setLoading(false);
      }
    }
  }, [agentId, dot, grok, mode]);

  useEffect(() => {
    void loadInspector();
  }, [loadInspector]);

  const updateVoicePref = (patch: Partial<VoicePrefs>) => {
    const next = { ...voicePrefs, ...patch };
    setVoicePrefs(next);
    saveVoicePrefs(agentId, next);
  };

  const toggleRoutine = async (routine: GrokRoutine) => {
    if (togglingId) return;
    const nextEnabled = !routine.enabled;
    setTogglingId(routine.automationId);
    setError("");
    setGrokData((prev) =>
      prev
        ? {
            ...prev,
            routines: prev.routines.map((r) =>
              r.automationId === routine.automationId ? { ...r, enabled: nextEnabled } : r,
            ),
          }
        : prev,
    );
    try {
      await inboxRequest("/api/grok/routines/toggle", {
        agent: agentId,
        automationId: routine.automationId,
        enabled: nextEnabled,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not update routine.");
      setGrokData((prev) =>
        prev
          ? {
              ...prev,
              routines: prev.routines.map((r) =>
                r.automationId === routine.automationId ? { ...r, enabled: routine.enabled } : r,
              ),
            }
          : prev,
      );
    } finally {
      setTogglingId(null);
    }
  };

  const deleteLibraryFile = async (file: GrokLibraryFile) => {
    setError("");
    try {
      await inboxRequest("/api/grok/files/delete", {
        agent: agentId,
        section: file.section,
        name: file.name,
        path: file.path,
      });
      setGrokData((prev) =>
        prev
          ? {
              ...prev,
              files: prev.files.filter(
                (f) =>
                  !(f.section === file.section && f.name === file.name && f.path === file.path),
              ),
            }
          : prev,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not delete file.");
    }
  };

  const interruptRun = async () => {
    setInterrupting(true);
    setError("");
    try {
      await inboxRequest("/api/grok/interrupt", { agent: agentId });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not interrupt run.");
    } finally {
      setInterrupting(false);
    }
  };

  const wakeDotComputer = async () => {
    if (!dot) return;
    setWaking(true);
    try {
      const res = await inboxRequest<{ status: string }>(`/api/${agentId}/computer/wake`, {});
      setDotData((prev) => ({ ...(prev ?? {}), computerStatus: res.status || "waking" }));
    } catch {
      // Ignore wake errors; opening computer retries automatically.
    } finally {
      setWaking(false);
    }
  };

  // Collect all thread attachments/files so Library works across ALL 5 agents!
  const threadFiles = useMemo(() => {
    const items: Array<{ id: string; name: string; kind: string; canOpen: boolean }> = [];
    for (const entry of entries) {
      if ("attachments" in entry && Array.isArray(entry.attachments)) {
        for (const att of entry.attachments) {
          items.push({
            id: `${entry.id}:${att.id}`,
            name: att.name || "Attachment",
            kind: att.mime || "file",
            canOpen: false,
          });
        }
      }
      if ("event" in entry && entry.event?.type === "file" && entry.event.name) {
        items.push({
          id: entry.id,
          name: entry.event.name,
          kind: "file",
          canOpen: Boolean(onOpenBotFile),
        });
      }
    }
    return items.reverse();
  }, [entries, onOpenBotFile]);

  const grokComputerStatus = useMemo(() => {
    const first = grokData?.computers?.[0];
    const raw = first?.status || first?.state || "";
    if (!raw) return grokActivity && grokActivity !== "idle" ? "Running" : "Asleep";
    return isComputerAwake(raw) ? "Running" : "Asleep";
  }, [grokActivity, grokData]);

  const dotComputerStatus = useMemo(() => {
    const raw = dotData?.computerStatus || "";
    if (raw === "connected") return "Running";
    if (raw === "waking") return "Waking…";
    if (raw === "offline") return "Asleep";
    return "Ready";
  }, [dotData]);

  const totalLibraryCount = (grokData?.files?.length ?? 0) + threadFiles.length;

  return (
    <aside
      className="mossline-inspector"
      data-style={dot ? "dot-card" : "grok-drawer"}
      aria-label={`${name} details`}
    >
      <div className="mossline-inspector-top">
        <div className="mossline-inspector-top-actions">
          {(grok || dot) && mode === "live" && (
            <button
              type="button"
              className="mossline-inspector-icon-btn"
              aria-label="Refresh details"
              title="Refresh details"
              disabled={loading}
              onClick={() => void loadInspector()}
            >
              <IconArrowUndoUp size={15} />
            </button>
          )}
          {canEdit && !dot && (
            <button
              type="button"
              className="mossline-inspector-icon-btn"
              aria-label={`Edit ${name}`}
              title={`Edit ${name}`}
              onClick={onEdit}
            >
              <IconPencil size={15} />
            </button>
          )}
          <button
            type="button"
            className="mossline-inspector-icon-btn"
            aria-label="Close details panel"
            title="Close"
            onClick={onClose}
          >
            <IconCrossSmall size={16} />
          </button>
        </div>

        {dot ? (
          <>
            <div className="mossline-dot-card-hero">
              <div className="mossline-inspector-avatar">{avatar}</div>
              <div className="mossline-dot-card-who">
                <h2 className="mossline-inspector-name">{name}</h2>
                <p
                  className="mossline-inspector-sub"
                  data-connected={connection?.ready || undefined}
                >
                  <i aria-hidden="true" />
                  {dotActivityText || (connection?.ready ? "Active" : connection?.label || "Local")}
                </p>
              </div>
            </div>
            <div className="mossline-dot-card-actions">
              {canCall && onCall && (
                <button type="button" className="mossline-dot-pill-btn" onClick={onCall}>
                  <IconCall size={15} />
                  <span>Call</span>
                </button>
              )}
              {canEdit && (
                <button type="button" className="mossline-dot-pill-btn" onClick={onEdit}>
                  <IconPencil size={15} />
                  <span>Customize</span>
                </button>
              )}
            </div>
          </>
        ) : (
          <div className="mossline-inspector-hero">
            <div className="mossline-inspector-avatar">{avatar}</div>
            <h2 className="mossline-inspector-name">{name}</h2>
            <p className="mossline-inspector-sub" data-connected={connection?.ready || undefined}>
              <i aria-hidden="true" />
              {connection?.ready ? connection.label || "Connected" : connection?.label || "Local"}
            </p>
          </div>
        )}

        <div className="mossline-inspector-tabs" role="tablist" aria-label="Agent panel sections">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "details"}
            data-active={tab === "details" || undefined}
            onClick={() => setTab("details")}
          >
            Details
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "library"}
            data-active={tab === "library" || undefined}
            onClick={() => setTab("library")}
          >
            Library{totalLibraryCount > 0 ? ` (${totalLibraryCount})` : ""}
          </button>
        </div>
      </div>

      {error && (
        <p className="mossline-inspector-error" role="alert">
          {error}
        </p>
      )}

      <div className="mossline-inspector-scroll">
        {tab === "details" ? (
          <>
            {grok && grokActivity && grokActivity !== "idle" && mode === "live" && (
              <section className="mossline-inspector-section">
                <h3>Active run</h3>
                <div className="mossline-inspector-card">
                  <div className="mossline-inspector-row">
                    <span>Status: {grokActivity}</span>
                    <button
                      type="button"
                      className="primary-action"
                      disabled={interrupting}
                      onClick={() => void interruptRun()}
                    >
                      {interrupting ? "Stopping…" : "Stop run"}
                    </button>
                  </div>
                </div>
              </section>
            )}

            {grok && (
              <section className="mossline-inspector-section">
                <div className="mossline-inspector-section-head">
                  <h3>Routines</h3>
                  {loading && <Spinner size="sm" />}
                </div>
                {grokData?.routines && grokData.routines.length > 0 ? (
                  <ul className="mossline-routine-list">
                    {grokData.routines.map((routine) => (
                      <li key={routine.automationId} className="mossline-routine-row">
                        <span className="mossline-routine-icon" aria-hidden="true">
                          <IconClock size={15} />
                        </span>
                        <div className="mossline-routine-text">
                          <strong>{routine.name || "Untitled routine"}</strong>
                          <span>{formatRoutineSubtitle(routine)}</span>
                        </div>
                        <button
                          type="button"
                          role="switch"
                          aria-checked={routine.enabled}
                          aria-label={`Toggle ${routine.name || "routine"}`}
                          className="mossline-switch"
                          data-checked={routine.enabled || undefined}
                          disabled={togglingId === routine.automationId}
                          onClick={() => void toggleRoutine(routine)}
                        >
                          <span className="mossline-switch-thumb" />
                        </button>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <div className="mossline-inspector-card mossline-inspector-muted">
                    {loading
                      ? "Loading routines…"
                      : "No active routines yet. Ask Grok Bot to schedule a routine in chat."}
                  </div>
                )}
              </section>
            )}

            {dot && dotActivityText && (
              <section className="mossline-inspector-section">
                <h3>Activity</h3>
                <div className="mossline-inspector-card">{dotActivityText}</div>
              </section>
            )}

            {dot && (
              <section className="mossline-inspector-section">
                {canComputer && (
                  <button
                    type="button"
                    className="mossline-dot-browser-link"
                    onClick={onOpenComputer}
                  >
                    <IconGlobe size={16} />
                    <span>Your dot&rsquo;s browser</span>
                  </button>
                )}
                <h3>Devices</h3>
                <div className="mossline-computer-card">
                  {canComputer && (
                    <button
                      type="button"
                      className="mossline-computer-card-main"
                      onClick={onOpenComputer}
                    >
                      <div className="mossline-computer-card-text">
                        <strong>Dot&rsquo;s cloud browser</strong>
                        <span data-awake={dotComputerStatus === "Running" || undefined}>
                          {dotComputerStatus}
                        </span>
                      </div>
                      <span className="mossline-computer-thumb" aria-hidden="true">
                        <IconStudioDisplay size={20} />
                      </span>
                    </button>
                  )}
                  {dotData?.computerStatus === "offline" && (
                    <button
                      type="button"
                      className="mossline-computer-wake"
                      disabled={waking}
                      onClick={() => void wakeDotComputer()}
                    >
                      {waking ? "Waking computer…" : "Wake computer"}
                    </button>
                  )}
                  <div className="mossline-dot-device-row">
                    <IconMacbook size={16} aria-hidden />
                    <div className="mossline-computer-card-text">
                      <strong>This Mac</strong>
                      <span>Connected via Clovy</span>
                    </div>
                  </div>
                </div>
              </section>
            )}

            {grok && canComputer && (
              <section className="mossline-inspector-section">
                <h3>Computer</h3>
                <div className="mossline-computer-card">
                  <button
                    type="button"
                    className="mossline-computer-card-main"
                    onClick={onOpenComputer}
                  >
                    <div className="mossline-computer-card-text">
                      <strong>Bot’s computer</strong>
                      <span data-awake={grokComputerStatus === "Running" || undefined}>
                        {grokComputerStatus}
                      </span>
                    </div>
                    <span className="mossline-computer-thumb" aria-hidden="true">
                      <IconStudioDisplay size={20} />
                    </span>
                  </button>
                </div>
              </section>
            )}

            {agentId === "instinct" && onOpenSlack && (
              <section className="mossline-inspector-section">
                <h3>Slack Workspace</h3>
                <button type="button" className="mossline-inspector-add-btn" onClick={onOpenSlack}>
                  Open Instinct on Slack
                </button>
              </section>
            )}

            {foChat && (
              <section className="mossline-inspector-section">
                <h3>Fo Workspace</h3>
                <div className="mossline-inspector-card mossline-inspector-actions-stack">
                  <div className="mossline-inspector-row">
                    <span>Accounts connected</span>
                    <strong>{fo?.accounts?.length || (fo?.signedIn ? 1 : 0)}</strong>
                  </div>
                  {onNewFoChat && (
                    <button type="button" className="primary-action" onClick={onNewFoChat}>
                      <IconPlusSmall size={14} /> New Fo chat
                    </button>
                  )}
                  {onOpenFoHistory && (
                    <button type="button" className="primary-action" onClick={onOpenFoHistory}>
                      View all Fo history
                    </button>
                  )}
                </div>
              </section>
            )}

            <section className="mossline-inspector-section">
              <h3>Voice chat</h3>
              <div className="mossline-voice-prefs">
                {grok && (
                  <label className="mossline-pref-row">
                    <span>Voice</span>
                    <select
                      value={voicePrefs.voice}
                      onChange={(e) => updateVoicePref({ voice: e.currentTarget.value })}
                    >
                      <option value="Liora">Liora</option>
                      <option value="Ara">Ara</option>
                      <option value="Rex">Rex</option>
                      <option value="Sal">Sal</option>
                      <option value="Eve">Eve</option>
                      <option value="Leo">Leo</option>
                    </select>
                  </label>
                )}
                <label className="mossline-pref-row">
                  <span>Speed</span>
                  <select
                    value={voicePrefs.speed}
                    onChange={(e) => updateVoicePref({ speed: e.currentTarget.value })}
                  >
                    <option value="0.85x">0.85x</option>
                    <option value="1x">1x</option>
                    <option value="1.15x">1.15x</option>
                    <option value="1.25x">1.25x</option>
                  </select>
                </label>
                <label className="mossline-pref-row">
                  <span>Language</span>
                  <select
                    value={voicePrefs.language}
                    onChange={(e) => updateVoicePref({ language: e.currentTarget.value })}
                  >
                    <option value="auto">Auto-detect</option>
                    <option value="en">English</option>
                    <option value="hi">Hindi</option>
                    <option value="es">Spanish</option>
                    <option value="fr">French</option>
                    <option value="de">German</option>
                    <option value="ja">Japanese</option>
                  </select>
                </label>
              </div>
            </section>

            <section className="mossline-inspector-section">
              <h3>Accounts</h3>
              <button type="button" className="mossline-inspector-add-btn" onClick={onOpenSettings}>
                <IconPlusSmall size={15} />
                <span>
                  {grok
                    ? "Manage or add Grok accounts"
                    : dot
                      ? "Manage or add ChatGPT accounts"
                      : foChat
                        ? "Manage or add Fo accounts"
                        : "Manage connections"}
                </span>
              </button>
            </section>
          </>
        ) : (
          <section className="mossline-inspector-section">
            <div className="mossline-inspector-section-head">
              <h3>Files &amp; Library</h3>
              {loading && <Spinner size="sm" />}
            </div>
            {(grokData?.files?.length ?? 0) === 0 && threadFiles.length === 0 ? (
              <div className="mossline-inspector-card mossline-inspector-muted">
                No files shared in this conversation yet.
              </div>
            ) : (
              <ul className="mossline-library-list">
                {grokData?.files?.map((file) => (
                  <li
                    key={`${file.section}:${file.path}:${file.name}`}
                    className="mossline-library-row"
                  >
                    <span className="mossline-library-icon" aria-hidden="true">
                      <IconFileText size={16} />
                    </span>
                    <div className="mossline-library-text">
                      <strong title={file.path || file.name}>{file.name}</strong>
                      <span>
                        {file.section === "team" ? "Shared" : "Private"}
                        {file.sizeBytes ? ` · ${formatBytes(file.sizeBytes)}` : ""}
                      </span>
                    </div>
                    <button
                      type="button"
                      className="mossline-inspector-icon-btn"
                      aria-label={`Delete ${file.name}`}
                      title="Delete file"
                      onClick={() => void deleteLibraryFile(file)}
                    >
                      <IconTrashCan size={14} />
                    </button>
                  </li>
                ))}
                {threadFiles.map((item) => (
                  <li key={item.id} className="mossline-library-row">
                    <span className="mossline-library-icon" aria-hidden="true">
                      <IconFileText size={16} />
                    </span>
                    <div className="mossline-library-text">
                      <strong title={item.name}>{item.name}</strong>
                      <span>In chat · {item.kind}</span>
                    </div>
                    {item.canOpen && onOpenBotFile && (
                      <button
                        type="button"
                        className="primary-action"
                        onClick={() => onOpenBotFile(item.id)}
                      >
                        Open
                      </button>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </section>
        )}
      </div>
    </aside>
  );
}
