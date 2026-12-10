import { IconArrowCornerDownRight } from "central-icons/IconArrowCornerDownRight";
import { IconCrossLarge } from "central-icons/IconCrossLarge";
import { useEffect, useRef, useState } from "react";
import { FileTypeIcon } from "../components/agent/FileTypeIcon";
import type { LinkPreview, ReplyQuote, SharedFile } from "./model";
import { inboxRequest } from "./useInbox";

/**
 * What an iMessage carries besides its words, drawn the way Messages draws it:
 * photos inline, files as a card you open on the Mac, and a link as its preview
 * card (picture, title and site) instead of a bare address.
 */

function fileUrl(agent: string, id: string) {
  return `/api/messages/${encodeURIComponent(agent)}/attachments/${encodeURIComponent(id)}`;
}

function siteOf(link: LinkPreview) {
  if (link.site) return link.site;
  try {
    return new URL(link.url).hostname.replace(/^www\./, "");
  } catch {
    return link.url;
  }
}

/** Only web addresses become a link; anything else would run in Clovy's window. */
function webAddress(url: string) {
  try {
    const parsed = new URL(url);
    return parsed.protocol === "https:" || parsed.protocol === "http:" ? parsed.href : undefined;
  } catch {
    return undefined;
  }
}

function sizeOf(bytes?: number) {
  if (!bytes) return "";
  const units = ["bytes", "KB", "MB", "GB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return `${unit === 0 ? value : value.toFixed(value < 10 ? 1 : 0)} ${units[unit]}`;
}

function kindOf(file: SharedFile) {
  if (file.mime === "application/pdf") return "PDF document";
  if (/vcard/.test(file.mime) || /\.vcf$/i.test(file.name)) return "Contact card";
  if (/\.pkpass$/i.test(file.name)) return "Wallet pass";
  if (file.mime.startsWith("audio/")) return "Audio";
  const extension = file.name.match(/\.([a-z0-9]{1,6})$/i)?.[1];
  return extension ? `${extension.toUpperCase()} file` : "File";
}

function Photo({
  agent,
  file,
  onPreview,
  onOpen,
}: {
  agent: string;
  file: SharedFile;
  onPreview: (file: SharedFile) => void;
  onOpen: (file: SharedFile) => void;
}) {
  const [state, setState] = useState<"loading" | "shown" | "failed">("loading");
  if (state === "failed") return <FileCard file={file} onOpen={onOpen} />;
  return (
    <button
      type="button"
      className="mossline-photo"
      data-state={state}
      aria-label={`Open ${file.name}`}
      title={file.name}
      onClick={() => onPreview(file)}
    >
      <img
        src={fileUrl(agent, file.id)}
        alt=""
        draggable={false}
        decoding="async"
        onLoad={() => setState("shown")}
        onError={() => setState("failed")}
      />
    </button>
  );
}

function ImageLightbox({
  agent,
  file,
  onOpenExternal,
  onClose,
}: {
  agent: string;
  file: SharedFile;
  onOpenExternal: (file: SharedFile) => void;
  onClose: () => void;
}) {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);
  return (
    <div
      className="mossline-lightbox"
      role="dialog"
      aria-modal="true"
      aria-label={file.name}
      onKeyDown={(event) => {
        if (event.key === "Escape") onClose();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="mossline-lightbox-bar">
        <span className="mossline-lightbox-name">{file.name}</span>
        <div className="mossline-lightbox-actions">
          <button
            type="button"
            className="mossline-lightbox-btn"
            onClick={() => onOpenExternal(file)}
          >
            Open externally
          </button>
          <button
            type="button"
            className="mossline-lightbox-close"
            aria-label="Close image preview"
            onClick={onClose}
          >
            <IconCrossLarge size={16} />
          </button>
        </div>
      </div>
      <img className="mossline-lightbox-img" src={fileUrl(agent, file.id)} alt={file.name} />
    </div>
  );
}

function FileCard({ file, onOpen }: { file: SharedFile; onOpen: (file: SharedFile) => void }) {
  const detail = [kindOf(file), sizeOf(file.size)].filter(Boolean).join(", ");
  return (
    <button
      type="button"
      className="mossline-file-card"
      aria-label={`Open ${file.name}, ${detail}`}
      title={file.name}
      onClick={() => onOpen(file)}
    >
      <span className="mossline-file-icon" aria-hidden="true">
        <FileTypeIcon name={file.name} size={22} />
      </span>
      <span className="mossline-card-text">
        <span className="mossline-card-title">{file.name}</span>
        <span className="mossline-card-detail">{detail}</span>
      </span>
    </button>
  );
}

function LinkCard({ agent, link }: { agent: string; link: LinkPreview }) {
  const [picture, setPicture] = useState(Boolean(link.image));
  const [icon, setIcon] = useState(Boolean(link.icon));
  const site = siteOf(link);
  const href = webAddress(link.url);
  if (!href) return null;
  return (
    <a
      className="mossline-link-card"
      href={href}
      target="_blank"
      rel="noreferrer"
      title={link.url}
      data-picture={picture || undefined}
    >
      {picture && link.image ? (
        <img
          className="mossline-link-picture"
          src={fileUrl(agent, link.image)}
          alt=""
          draggable={false}
          decoding="async"
          onError={() => setPicture(false)}
        />
      ) : null}
      <span className="mossline-link-foot">
        {!picture && icon && link.icon ? (
          <img
            className="mossline-link-icon"
            src={fileUrl(agent, link.icon)}
            alt=""
            draggable={false}
            onError={() => setIcon(false)}
          />
        ) : null}
        <span className="mossline-card-text">
          <span className="mossline-card-title">{link.title || site}</span>
          {link.summary ? <span className="mossline-card-summary">{link.summary}</span> : null}
          <span className="mossline-card-detail">{site}</span>
        </span>
      </span>
    </a>
  );
}

export function MessageMedia({
  agent,
  link,
  files,
}: {
  agent: string;
  link?: LinkPreview;
  files?: SharedFile[];
}) {
  const [error, setError] = useState<string>();
  const [lightbox, setLightbox] = useState<SharedFile | null>(null);
  const openingRef = useRef(new Set<string>());
  if (!link && !files?.length) return null;
  const open = (file: SharedFile) => {
    if (openingRef.current.has(file.id)) return;
    openingRef.current.add(file.id);
    setError(undefined);
    inboxRequest(`${fileUrl(agent, file.id)}/open`, {})
      .catch((reason) =>
        setError(
          reason instanceof Error && reason.message ? reason.message : `${file.name} did not open.`,
        ),
      )
      .finally(() => {
        openingRef.current.delete(file.id);
      });
  };
  return (
    <div className="mossline-media">
      {files?.map((file) =>
        file.mime.startsWith("image/") ? (
          <Photo
            key={`${file.id}:${file.name}`}
            agent={agent}
            file={file}
            onPreview={setLightbox}
            onOpen={open}
          />
        ) : (
          <FileCard key={file.id} file={file} onOpen={open} />
        ),
      )}
      {link ? (
        <LinkCard
          key={`${link.url}:${link.image ?? ""}:${link.icon ?? ""}`}
          agent={agent}
          link={link}
        />
      ) : null}
      {error ? (
        <p className="mossline-media-error" role="alert">
          {error}
        </p>
      ) : null}
      {lightbox ? (
        <ImageLightbox
          agent={agent}
          file={lightbox}
          onOpenExternal={open}
          onClose={() => setLightbox(null)}
        />
      ) : null}
    </div>
  );
}

/**
 * The message an inline reply answers, as a faded quote above it. When that
 * message is loaded, clicking the quote takes you to it.
 */
export function ReplyQuoteRow({
  quote,
  name,
  onJump,
}: {
  quote: ReplyQuote;
  name: string;
  onJump?: () => void;
}) {
  const text = quote.text.replace(/\s+/g, " ").trim();
  const label = `Replying to ${quote.self ? "you" : name}: ${text}`;
  const content = (
    <>
      <IconArrowCornerDownRight size={14} className="mossline-reply-glyph" aria-hidden />
      <span className="mossline-reply-text">{text}</span>
    </>
  );
  return (
    <div className="mossline-reply">
      {onJump ? (
        <button
          type="button"
          className="mossline-reply-quote"
          aria-label={`${label}. Show that message`}
          title="Show that message"
          onClick={onJump}
        >
          {content}
        </button>
      ) : (
        <div className="mossline-reply-quote" role="note" aria-label={label}>
          {content}
        </div>
      )}
    </div>
  );
}
