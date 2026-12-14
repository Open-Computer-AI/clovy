//! Clovy's own log (D9): `clovy.log`, next to the old `agent-hub.log` in
//! `~/Library/Logs/Clovy/` (on Linux `~/.local/share/mossline/logs/`). Each open creates the
//! folder, empties a file over 2 MiB and keeps it readable by this user only (mode 0600,
//! also for a file an older version left at 0644). Lines read
//! `<YYYY-MM-DD HH:MM:SS UTC> Error <area>: <text>`, one per entry, so the bug report's
//! `Error` filter keeps them. Nothing here is given a token, a cookie, a request body or a
//! query; the bug report scrubs what it reads anyway.
//!
//! The log is written only once [`init`] has named it (the app does at start; tests name a
//! scratch file or none), and a panic is logged the same way by [`install_panic_hook`].

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub const FILE: &str = "clovy.log";
const LIMIT: u64 = 2 * 1024 * 1024;
/// The most of one entry's text that is kept.
const TEXT_MAX: usize = 2000;

static TARGET: OnceLock<PathBuf> = OnceLock::new();

/// The log's folder, under `$HOME`.
pub fn dir() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").filter(|home| !home.is_empty())?);
    #[cfg(target_os = "macos")]
    return Some(home.join("Library/Logs/Clovy"));
    #[cfg(not(target_os = "macos"))]
    return Some(home.join(".local/share/mossline/logs"));
}

/// `clovy.log` in [`dir`].
pub fn path() -> Option<PathBuf> {
    dir().map(|dir| dir.join(FILE))
}

/// Writes the core's log to `path` from now on, starting it as an open does (folder,
/// size, mode). Only the first call counts.
pub fn init(path: PathBuf) {
    let _ = open(&path);
    let _ = TARGET.set(path);
}

/// The file the core logs to, once [`init`] named it.
pub fn target() -> Option<&'static Path> {
    TARGET.get().map(PathBuf::as_path)
}

/// Opens `path` for appending: the folder is made, a file over 2 MiB is emptied first, and
/// the file is made `0600`.
pub fn open(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > LIMIT) {
        std::fs::write(path, b"")?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// `YYYY-MM-DD HH:MM:SS UTC`.
fn stamp(now: SystemTime) -> String {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let (year, month, day) = crate::slack::wire::civil(seconds.div_euclid(86_400));
    let time = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

/// One entry, on one line: every line break in `area` and `text` becomes a space.
pub fn line(now: SystemTime, area: &str, text: &str) -> String {
    let flat = |text: &str| -> String {
        let joined = crate::base::report::splitlines(text).join(" ");
        joined.chars().take(TEXT_MAX).collect()
    };
    format!("{} Error {}: {}\n", stamp(now), flat(area), flat(text))
}

/// Appends one entry to `path`.
pub fn write(path: &Path, area: &str, text: &str) -> std::io::Result<()> {
    open(path)?.write_all(line(SystemTime::now(), area, text).as_bytes())
}

/// Logs an error of the core's `area` (`dot`, `update`, `panic`, ...), to the log once it is
/// named and to stderr.
pub fn error(area: &str, text: &str) {
    eprintln!("{area}: {text}");
    if let Some(path) = target() {
        let _ = write(path, area, text);
    }
}

/// Logs every panic's message and place before the usual report.
pub fn install_panic_hook() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|text| text.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic without a message".into());
        let place = info
            .location()
            .map(|at| format!(" at {}:{}:{}", at.file(), at.line(), at.column()))
            .unwrap_or_default();
        if let Some(path) = target() {
            let _ = write(path, "panic", &format!("{message}{place}"));
        }
        usual(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("clovy-log-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_line_is_one_dated_error_entry() {
        let at = UNIX_EPOCH + Duration::from_secs(1_765_724_400 + 3 * 3600 + 4 * 60 + 5);
        assert_eq!(
            line(at, "dot", "could not read\nthe second line\r\nthird"),
            "2025-12-14 18:04:05 UTC Error dot: could not read the second line third\n"
        );
        assert_eq!(
            line(UNIX_EPOCH, "update", "x"),
            "1970-01-01 00:00:00 UTC Error update: x\n"
        );
        let long = line(UNIX_EPOCH, "a", &"y".repeat(5000));
        assert_eq!(
            long.len(),
            "1970-01-01 00:00:00 UTC Error a: \n".len() + TEXT_MAX
        );
    }

    #[cfg(unix)]
    #[test]
    fn it_makes_the_folder_keeps_the_file_private_and_empties_it_past_2_mib() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("rules");
        let path = dir.join("Logs/Clovy").join(FILE);
        write(&path, "dot", "first").unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        write(&path, "dot", "second").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("Error dot: first\n") && text.ends_with("Error dot: second\n"));
        // An older 0644 file is made private.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write(&path, "dot", "third").unwrap();
        assert_eq!(mode(&path), 0o600);
        // At 2 MiB it is kept; past it, emptied before the next entry.
        std::fs::write(&path, vec![b'x'; LIMIT as usize]).unwrap();
        write(&path, "dot", "kept").unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > LIMIT);
        write(&path, "dot", "fresh").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.ends_with("Error dot: fresh\n") && text.lines().count() == 1,
            "{text}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_panic_is_logged_with_its_place_once_the_log_is_named() {
        let dir = scratch("panic");
        let path = dir.join(FILE);
        init(path.clone());
        install_panic_hook();
        let caught = std::panic::catch_unwind(|| panic!("a test panic"));
        // Back to the usual hook for the other tests.
        let _ = std::panic::take_hook();
        assert!(caught.is_err());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("Error panic: a test panic at src/base/log.rs:"),
            "{text}"
        );
        error("dot", "an error of the core");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.ends_with("Error dot: an error of the core\n"),
            "{text}"
        );
        // The report reads both back as error lines, the place kept (Python's scrub too).
        let errors = crate::base::report::recent_errors(&path, None);
        assert!(errors
            .iter()
            .any(|line| line.contains("Error panic: a test panic at src/base/log.rs:")));
        assert!(errors
            .iter()
            .any(|line| line.ends_with("Error dot: an error of the core")));
        let _ = std::fs::remove_dir_all(dir);
    }
}
