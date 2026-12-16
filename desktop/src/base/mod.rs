//! Agent Hub's plumbing, answered by the core: the per-launch session (`/api/session`),
//! the packaged window's own files (`dist/`), the idle `/api/events` stream, the base of
//! `/api/status`, the bug report, the Microphone settings opener and the 404 for
//! everything else, in Agent Hub's order. With this module no request reaches Agent Hub.
//!
//! - [`report`]: the bug report (`bug_report.py`): scrubbed log lines, the details, the link.
//! - [`files`]: the built window, `dist/`, with its headers.
//! - [`log`]: the core's own log, `clovy.log`, and its panic hook.
//! - [`routes`]: the routes, behind the gate Agent Hub applied.

pub mod files;
pub mod host;
pub mod log;
pub mod report;
pub mod routes;

/// A new session token for one launch: 32 random bytes as unpadded base64url, the 43
/// characters of Python's `secrets.token_urlsafe(32)`. It is kept in memory only.
pub fn new_session() -> Option<String> {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_session_is_43_url_safe_characters_and_new_each_time() {
        let first = super::new_session().unwrap();
        let second = super::new_session().unwrap();
        assert_eq!(first.len(), 43);
        assert!(first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_ne!(first, second);
    }
}
