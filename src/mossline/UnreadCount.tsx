export function unreadLabel(count: number) {
  return count === 1 ? "1 new reply" : `${count} new replies`;
}

/**
 * The count of replies waiting in a chat or thread, as a small pill where the
 * unread dot used to be. The number is keyed so a new reply rolls it up instead
 * of swapping silently.
 */
export function UnreadCount({ count }: { count: number }) {
  const text = count > 99 ? "99+" : String(count);
  return (
    <span
      className="mossline-nav-status mossline-unread"
      data-status="unread"
      data-wide={text.length > 1 || undefined}
      aria-hidden="true"
    >
      <span key={text}>{text}</span>
    </span>
  );
}
