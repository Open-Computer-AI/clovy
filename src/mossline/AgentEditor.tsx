import { IconCheckmark1Small } from "central-icons/IconCheckmark1Small";
import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { Dialog } from "../components/ui/Dialog";
import { Spinner } from "../components/ui/Spinner";
import { useOrbitCharacterEntry } from "./DotCharacter";
import {
  type DotProfile,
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

export type AvatarPreview =
  | { kind: "grok"; profile: GrokProfile; static?: boolean }
  | { kind: "dot"; appearance?: Record<string, unknown> | null; avatar?: string };

const nameLimit = 40;
const clean = (value: string) => value.trim().replace(/\s+/gu, " ");
const editorProfileCache = new Map<string, EditableProfile>();
const useEditorCache = import.meta.env.MODE !== "test";
const skeletonTileKeys = ["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8"];

export function clearEditorProfileCache(route?: string) {
  if (!route) editorProfileCache.clear();
  else editorProfileCache.delete(`/api/${route}/profile`);
}

function normalizeHex(hex: string): string {
  const lower = hex.trim().toLowerCase();
  if (/^#[0-9a-f]{3}$/.test(lower)) {
    return `#${lower[1]}${lower[1]}${lower[2]}${lower[2]}${lower[3]}${lower[3]}`;
  }
  return lower;
}

function grokColorName(hex?: string): string | null {
  if (!hex) return null;
  const normalized = normalizeHex(hex);
  for (const [name, value] of Object.entries(grokAvatarColors)) {
    if (normalizeHex(value) === normalized) return name;
  }
  return null;
}

export function AgentEditor({
  target,
  name,
  providerName,
  channel,
  alias,
  grokHint,
  dotHint,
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
  /** Known live Grok shape/color so Grok's picker renders immediately with no skeleton. */
  grokHint?: GrokProfile;
  /** Known live Dot profile/appearance so Dot's picker renders immediately with no skeleton. */
  dotHint?: DotProfile;
  renderAvatar: (preview?: AvatarPreview) => ReactNode;
  onRename: (label: string) => void;
  onSaved: () => void;
  onClose: () => void;
  /** True while the sheet animates out. */
  closing?: boolean;
}) {
  const remote = target.kind !== "local";
  // Keyed on the path, not the target object, which the parent rebuilds each render.
  const source = target.kind === "local" ? "" : `/api/${target.route}/profile`;
  const cached = useEditorCache && source ? (editorProfileCache.get(source) ?? null) : null;
  const orbitEntry = useOrbitCharacterEntry();
  const hintedShape = target.kind === "grok" ? (grokHint?.shape ?? null) : null;
  const hintedColor = target.kind === "grok" ? grokColorName(grokHint?.color) : null;
  const hintedDotCharacter = (() => {
    if (target.kind !== "dot" || !dotHint?.appearance) return null;
    const raw = JSON.stringify(dotHint.appearance);
    for (const [id, preset] of Object.entries(orbitEntry.appearances)) {
      if (JSON.stringify(preset) === raw) return id;
    }
    return null;
  })();
  const [initial, setInitial] = useState<EditableProfile | null>(
    remote ? cached : { name: alias || providerName },
  );
  const [draft, setDraft] = useState(cached ? cached.name : alias || providerName);
  const [shape, setShape] = useState<string | null>(cached?.avatarShape ?? hintedShape);
  const [color, setColor] = useState<string | null>(cached?.avatarColor ?? hintedColor);
  const [character, setCharacter] = useState<string | null>(
    cached?.character ?? hintedDotCharacter,
  );
  const touchedRef = useRef(false);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!source) return;
    const abort = new AbortController();
    inboxRequest<EditableProfile>(source, undefined, abort.signal)
      .then((profile) => {
        if (abort.signal.aborted) return;
        if (useEditorCache) editorProfileCache.set(source, profile);
        setInitial(profile);
        if (!touchedRef.current) {
          setDraft(profile.name);
          setShape(profile.avatarShape ?? hintedShape);
          setColor(profile.avatarColor ?? hintedColor);
          setCharacter(profile.character ?? null);
        }
      })
      .catch((reason: unknown) => {
        if (!abort.signal.aborted && !cached) {
          setError(reason instanceof Error ? reason.message : "Could not load this agent.");
        }
      });
    return () => abort.abort();
  }, [source, cached, hintedShape, hintedColor]);

  const next = clean(draft);
  const nameChanged = initial !== null && next !== clean(initial.name);
  const nameValid = next.length > 0 && [...next].length <= nameLimit;
  const grokAvatarChanged =
    target.kind === "grok" &&
    initial !== null &&
    (shape !== (initial.avatarShape ?? null) || color !== (initial.avatarColor ?? null));
  const dotCharacterChanged =
    target.kind === "dot" &&
    initial !== null &&
    !initial.locked &&
    character !== null &&
    character !== (initial.character ?? null);
  const dirty =
    nameChanged ||
    grokAvatarChanged ||
    dotCharacterChanged ||
    (target.kind === "local" && next !== name);
  // Only require a non-empty name when the user is changing the name (or editing a local alias),
  // so Dots whose default ChatGPT name is empty can still save a character change.
  const valid = target.kind === "local" || nameChanged ? nameValid : true;
  const loading = remote && initial === null && !error;
  const preview: AvatarPreview | undefined =
    target.kind === "grok" && shape && color
      ? {
          kind: "grok",
          profile: { shape, color: grokAvatarColors[color as GrokAvatarColor] ?? color },
        }
      : target.kind === "dot" && (initial || dotHint?.appearance || character)
        ? character === "kept"
          ? {
              kind: "dot",
              appearance: initial?.keptAppearance ?? initial?.appearance ?? dotHint?.appearance,
              avatar: `/api/${target.route}/kept-character`,
            }
          : character
            ? {
                kind: "dot",
                appearance:
                  orbitEntry.appearances[character] ?? initial?.appearance ?? dotHint?.appearance,
                avatar: `/api/dot-characters/${character}.png`,
              }
            : { kind: "dot", appearance: initial?.appearance ?? dotHint?.appearance }
        : undefined;
  const dotCharacters =
    target.kind === "dot"
      ? (initial?.characters ?? (orbitEntry.characters.length ? orbitEntry.characters : null))
      : null;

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
      const saved = await inboxRequest<EditableProfile>(source, {
        ...(nameChanged && { name: next }),
        ...(grokAvatarChanged && { avatarShape: shape, avatarColor: color }),
        ...(dotCharacterChanged && { character }),
      });
      if (useEditorCache && saved && typeof saved === "object") {
        editorProfileCache.set(source, saved);
      }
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
      ? "Changes your Dot in ChatGPT too."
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
          onChange={(event) => {
            touchedRef.current = true;
            setDraft(event.currentTarget.value);
          }}
        />
        <p className="mossline-editor-scope">{scope}</p>

        {loading && target.kind === "dot" && !dotCharacters && (
          <fieldset className="mossline-editor-section mossline-editor-skeleton" aria-hidden="true">
            <legend>Character</legend>
            <div className="mossline-editor-shapes">
              {skeletonTileKeys.map((key) => (
                <span key={key} className="mossline-editor-tile mossline-skeleton" />
              ))}
            </div>
          </fieldset>
        )}

        {target.kind === "grok" && (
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
                    onChange={() => {
                      touchedRef.current = true;
                      setShape(option);
                    }}
                  />
                  <span className="mossline-sr">Shape {option}</span>
                  {renderAvatar({
                    kind: "grok",
                    static: true,
                    profile: {
                      shape: option,
                      color: grokAvatarColors[(color as GrokAvatarColor) ?? "black"] ?? "#000",
                    },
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
                    onChange={() => {
                      touchedRef.current = true;
                      setColor(option);
                    }}
                  />
                  <span className="mossline-sr">Color {option}</span>
                  {color === option && <IconCheckmark1Small size={14} />}
                </label>
              ))}
            </div>
          </fieldset>
        )}
        {target.kind === "dot" && !initial?.locked && (dotCharacters?.length ?? 0) > 0 && (
          <fieldset className="mossline-editor-section" disabled={saving}>
            <legend>Character</legend>
            <div className="mossline-editor-shapes mossline-editor-characters">
              {initial?.kept && (
                <label className="mossline-editor-tile" title="Your character">
                  <input
                    type="radio"
                    name="mossline-editor-character"
                    className="mossline-sr"
                    checked={character === "kept"}
                    onChange={() => {
                      touchedRef.current = true;
                      setCharacter("kept");
                    }}
                  />
                  <span className="mossline-sr">Your character</span>
                  <img
                    className="mossline-avatar"
                    src={`/api/${target.route}/kept-character`}
                    alt=""
                    draggable={false}
                  />
                </label>
              )}
              {dotCharacters?.map((item) => (
                <label key={item.id} className="mossline-editor-tile" title={item.title}>
                  <input
                    type="radio"
                    name="mossline-editor-character"
                    className="mossline-sr"
                    checked={character === item.id}
                    onChange={() => {
                      touchedRef.current = true;
                      setCharacter(item.id);
                    }}
                  />
                  <span className="mossline-sr">{item.title}</span>
                  <img
                    className="mossline-avatar"
                    src={`/api/dot-characters/${item.id}.png`}
                    alt=""
                    draggable={false}
                  />
                </label>
              ))}
            </div>
          </fieldset>
        )}
        {target.kind === "dot" &&
          initial?.rendered &&
          (initial.locked || (initial.characters?.length ?? 0) === 0) && (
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
