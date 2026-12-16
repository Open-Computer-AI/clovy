//! Programs Clovy starts for the person, such as their browser, run with the host's own
//! environment rather than the AppImage's.
//!
//! The AppImage runtime points library, GTK, GStreamer and Python paths into its own
//! bundle so Clovy finds its libraries. A host program that inherits them loads Clovy's
//! libraries in place of its own and can crash: the system browser stopped with a symbol
//! lookup error, so "Sign in with Grok" and every other link opened nothing.

use std::process::Command;

/// Starts `command` with the AppImage's own entries taken out of its environment. Does
/// nothing outside an AppImage.
pub fn host_environment(command: &mut Command) {
    let Some(appdir) = std::env::var_os("APPDIR") else {
        return;
    };
    let vars = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    for (name, value) in host_changes(&appdir.to_string_lossy(), vars) {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
}

/// The variables to change: each that names a path inside `appdir` keeps only its other
/// entries, and goes away when none remain. None for a variable means remove it.
fn host_changes(
    appdir: &str,
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, Option<String>)> {
    let appdir = appdir.trim_end_matches('/');
    if appdir.is_empty() {
        return Vec::new();
    }
    let inside = |entry: &str| {
        entry == appdir
            || entry
                .strip_prefix(appdir)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    vars.into_iter()
        .filter(|(_, value)| value.split(':').any(inside))
        .map(|(name, value)| {
            let kept: Vec<&str> = value
                .split(':')
                .filter(|entry| !entry.is_empty() && !inside(entry))
                .collect();
            (name, (!kept.is_empty()).then(|| kept.join(":")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(vars: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        let vars = vars.iter().map(|(n, v)| (n.to_string(), v.to_string()));
        let mut changed = host_changes("/tmp/.mount_Clovy-x", vars);
        changed.sort();
        changed
    }

    #[test]
    fn a_host_program_gets_the_hosts_paths_back() {
        assert_eq!(
            changes(&[
                ("APPDIR", "/tmp/.mount_Clovy-x"),
                (
                    "LD_LIBRARY_PATH",
                    "/tmp/.mount_Clovy-x/usr/lib/:/tmp/.mount_Clovy-x/usr/lib/x86_64-linux-gnu/"
                ),
                (
                    "PATH",
                    "/tmp/.mount_Clovy-x/usr/bin/:/usr/local/bin:/usr/bin"
                ),
                (
                    "XDG_DATA_DIRS",
                    "/tmp/.mount_Clovy-x/usr/share/:/usr/share:"
                ),
                ("GTK_PATH", "/tmp/.mount_Clovy-x//usr/lib/gtk-3.0"),
                ("HOME", "/root"),
                ("APPIMAGE", "/root/clovy/Clovy.AppImage"),
            ]),
            [
                ("APPDIR".to_string(), None),
                ("GTK_PATH".to_string(), None),
                ("LD_LIBRARY_PATH".to_string(), None),
                (
                    "PATH".to_string(),
                    Some("/usr/local/bin:/usr/bin".to_string())
                ),
                ("XDG_DATA_DIRS".to_string(), Some("/usr/share".to_string())),
            ]
        );
    }

    #[test]
    fn nothing_changes_for_a_path_that_only_starts_like_the_bundle() {
        assert_eq!(
            changes(&[("PATH", "/tmp/.mount_Clovy-xyz/bin:/usr/bin")]),
            []
        );
    }
}
