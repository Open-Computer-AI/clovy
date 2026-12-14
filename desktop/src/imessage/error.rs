//! The errors the inbox shows for Apple Messages, with the exact texts of
//! `messages_mac.py` (contract 1.1).

use std::fmt;

pub const NOT_FOUND: &str =
    "Messages history was not found on this Mac. Open Messages once and check again.";
pub const ONLY_MACOS: &str = "Apple Messages is only available on macOS.";
pub const NEEDS_ACCESS: &str =
    "Allow Full Disk Access for the app that launched Clovy in System Settings, then check again.";
pub const UNAVAILABLE: &str = "Messages history is temporarily unavailable. Check again shortly.";
pub const LINKS_UNREADABLE: &str = "Clovy could not read its linked Messages chats.";
pub const NOT_LINKED: &str = "Link the existing iMessage chat in Connections.";
pub const NO_DIRECT_CHAT: &str =
    "Open the existing direct chat in Messages and enter its exact phone number or email.";
pub const CHAT_CHANGED: &str = "The Messages chat changed. Link it again in Connections.";
pub const ALREADY_LINKED: &str = "This iMessage chat is already linked to the other agent.";
pub const NOT_IN_CHAT: &str = "That attachment is not in this chat.";

/// A local connection error safe to show in the inbox (`MessagesError`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessagesError {
    pub message: String,
    pub can_link: bool,
    /// macOS keeps Messages history from Clovy (Full Disk Access).
    pub needs_access: bool,
}

impl MessagesError {
    pub fn new(message: &str) -> Self {
        Self {
            message: message.into(),
            can_link: false,
            needs_access: false,
        }
    }

    /// An error the user fixes by linking the chat again.
    pub fn linkable(message: &str) -> Self {
        Self {
            can_link: true,
            ..Self::new(message)
        }
    }

    pub fn access() -> Self {
        Self {
            needs_access: true,
            ..Self::new(NEEDS_ACCESS)
        }
    }

    pub fn unavailable() -> Self {
        Self::new(UNAVAILABLE)
    }
}

impl fmt::Display for MessagesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MessagesError {}
