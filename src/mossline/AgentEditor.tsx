import { IconCheckmark1Small } from "central-icons/IconCheckmark1Small";
import { type FormEvent, type ReactNode, useEffect, useState } from "react";
import { Dialog } from "../components/ui/Dialog";
import { Spinner } from "../components/ui/Spinner";
import {
  type EditableProfile,
  type GrokAvatarColor,
  type GrokProfile,
  grokAvatarColors,
  grokAvatarShapes,
} from "./model";
import { inboxRequest } from "./useInbox";

/** Where a name change lands: the provider itself, or only Clovy. */
export type EditorTarget =
  | { kind: "dot"; route: string }
  | { kind: "grok"; route: string }
  | { kind: "local" };

const nameLimit = 40;
const clean = (value: string) => value.trim().replace(/\s+/gu, " ");

export function AgentEditor({
  target,
  name,
  providerName,
  channel,
  alias,
  renderAvatar,
  onRename,
  onSaved,
  onClose,
  closing,
}: {
  target: EditorTarget;
  /** The name Clovy shows now (an alias wins over the provider's name). */
  name: string;
  /** The provider's own name, which a local rename falls back to. */
  providerName: string;
  channel: string;
  alias: string;
  renderAvatar: (preview?: GrokProfile) => ReactNode;
  onRename: (label: string) => void;
  onSaved: () => void;
  onClose: () => void;
  /** True while the sheet animates out. */
  closing?: boolean;
}) {
  const remote = target.kind !== "local";
  const [initial, setInitial] = useState<EditableProfile | null>(
    remote ? null : { name: alias || providerName },
  );
  const [draft, setDraft] = useState(alias || providerName);
  const [shape, setShape] = useState<string | null>(null);
  const [color, setColor] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);

  // Keyed on the path, not the target object, which the parent rebuilds each render.
  const source = target.kind === "local" ? "" : `/api/${target.route}/profile`;
  useEffect(() => {
    if (!source) return;
    const abort = new AbortController();
    inboxRequest<EditableProfile>(source, undefined, abort.signal)
      .then((profile) => {
        setInitial(profile);
        setDraft(profile.name);
        setShape(profile.avatarShape ?? null);
        setColor(profile.avatarColor ?? null);
      })
      .catch((reason: unknown) => {
        if (!abort.signal.aborted) {
          setError(reason instanceof Error ? reason.message : "Could not load this agent.");
        }
      });
    return () => abort.abort();
  }, [source]);

  const next = clean(draft);
  const valid = next.length > 0 && [...next].length <= nameLimit;
  const nameChanged = initial !== null && next !== clean(initial.name);
  const avatarChanged =
    target.kind === "grok" &&
    initial !== null &&
    (shape !== (initial.avatarShape ?? null) || color !== (initial.avatarColor ?? null));
  const dirty = nameChanged || avatarChanged || (target.kind === "local" && next !== name);
  const loading = remote && initial === null && !error;
  const preview: GrokProfile | undefined =
    target.kind === "grok" && shape && color
      ? { shape, color: grokAvatarColors[color as GrokAvatarColor] ?? color }
      : undefined;

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!dirty || !valid || saving) return;
    if (target.kind === "local") {
      // Back to the provider's own name clears the alias instead of storing a copy of it.
      onRename(next === providerName ? "" : next);
      onClose();
      return;
    }
    setSaving(true);
    setError("");
    try {
      await inboxRequest(source, {
        ...(nameChanged && { name: next }),
        ...(avatarChanged && { avatarShape: shape, avatarColor: color }),
      });
      // A real rename replaces any Clovy-only name, so both apps show the same one.
      if (nameChanged && alias) onRename("");
      onSaved();
      onClose();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Could not save the change.");
      setSaving(false);
    }
  }

  const scope =
    target.kind === "dot"
      ? "Renames your Dot in ChatGPT too."
      : target.kind === "grok"
        ? "Changes this bot in Grok too."
        : `Only in Clovy. ${providerName} keeps its name in ${channel}.`;

  return (
    <Dialog
      open
      onClose={onClose}
      closing={closing}
      closeDisabled={saving}
      title={<span className="mossline-sr">Edit {name}</span>}
      className="mossline-editor"
      initialFocusSelector="#mossline-editor-name"
      width={440}
    >
      <form className="mossline-editor-body" onSubmit={save}>
        <div className="mossline-editor-hero" data-kind={target.kind}>
          {renderAvatar(preview)}
        </div>
        <label className="mossline-sr" htmlFor="mossline-editor-name">
          Name
        </label>
        <input
          id="mossline-editor-name"
          className="mossline-editor-name"
          value={draft}
          placeholder={providerName}
          maxLength={nameLimit + 20}
          spellCheck={false}
          autoComplete="off"
          disabled={loading || saving}
          aria-invalid={!valid || undefined}
          onChange={(event) => setDraft(event.currentTarget.value)}
        />
        <p className="mossline-editor-scope">{loading ? "Loading…" : scope}</p>

        {target.kind === "grok" && initial && (
          <fieldset className="mossline-editor-section" disabled={saving}>
            <legend>Avatar</legend>
            <div className="mossline-editor-shapes">
              {grokAvatarShapes.map((option) => (
                <label key={option} className="mossline-editor-tile">
                  <input
                    type="radio"
                    name="mossline-editor-shape"
                    className="mossline-sr"
                    checked={shape === option}
                    onChange={() => setShape(option)}
                  />
                  <span className="mossline-sr">Shape {option}</span>
                  {renderAvatar({
                    shape: option,
                    color: grokAvatarColors[(color as GrokAvatarColor) ?? "black"] ?? "#000",
                  })}
                </label>
              ))}
            </div>
            <div className="mossline-editor-colors">
              {Object.entries(grokAvatarColors).map(([option, hex]) => (
                <label key={option} className="mossline-editor-swatch" style={{ color: hex }}>
                  <input
                    type="radio"
                    name="mossline-editor-color"
                    className="mossline-sr"
                    checked={color === option}
                    onChange={() => setColor(option)}
                  />
                  <span className="mossline-sr">Color {option}</span>
                  {color === option && <IconCheckmark1Small size={14} />}
                </label>
              ))}
            </div>
          </fieldset>
        )}
        {target.kind === "dot" && initial?.rendered && (
          <p className="mossline-editor-note">
            This Dot is a ChatGPT character. Change how it looks in the ChatGPT app.
          </p>
        )}

        {error && (
          <p className="mossline-editor-error" role="alert">
            {error}
          </p>
        )}
        <footer className="mossline-editor-actions">
          <button type="button" className="btn btn-secondary" onClick={onClose} disabled={saving}>
            Cancel
          </button>
          <button type="submit" className="btn btn-primary" disabled={!dirty || !valid || saving}>
            {saving ? <Spinner size="sm" aria-hidden /> : null}
            Save
          </button>
        </footer>
      </form>
    </Dialog>
  );
}
