//! `<support>/imessage.json`: which direct chat each agent is linked to (contract 3.1).
//! It holds phone numbers and emails, so nothing here logs its content.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::error::{MessagesError, LINKS_UNREADABLE};

/// One linked chat: the normalised handle and the chat's guid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub contact: String,
    pub guid: String,
}

pub type Linked = BTreeMap<String, Target>;

pub struct Links {
    path: PathBuf,
}

impl Links {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The links. Missing is none; unreadable or not JSON is an error; a JSON value that is
    /// not an object is none; an entry counts only with a string `contact` and `guid`.
    pub fn read(&self) -> Result<Linked, MessagesError> {
        let text = match std::fs::read(&self.path) {
            Ok(bytes) => {
                String::from_utf8(bytes).map_err(|_| MessagesError::new(LINKS_UNREADABLE))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Linked::new()),
            Err(_) => return Err(MessagesError::new(LINKS_UNREADABLE)),
        };
        let data: Value =
            serde_json::from_str(&text).map_err(|_| MessagesError::new(LINKS_UNREADABLE))?;
        let Some(entries) = data.as_object() else {
            return Ok(Linked::new());
        };
        Ok(entries
            .iter()
            .filter_map(|(agent, value)| {
                let contact = value.get("contact")?.as_str()?;
                let guid = value.get("guid")?.as_str()?;
                Some((
                    agent.clone(),
                    Target {
                        contact: contact.into(),
                        guid: guid.into(),
                    },
                ))
            })
            .collect())
    }

    /// Replaces the file: the folder is made 0700, the content goes to a 0600 temp file in
    /// the same folder and is renamed over the links; a failure leaves the old file.
    pub fn write(&self, linked: &Linked) -> std::io::Result<()> {
        let folder = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut dirs = std::fs::DirBuilder::new();
        dirs.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
        dirs.create(folder)?;
        let object: serde_json::Map<String, Value> = linked
            .iter()
            .map(|(agent, target)| {
                (
                    agent.clone(),
                    serde_json::json!({"contact": target.contact, "guid": target.guid}),
                )
            })
            .collect();
        let bytes = serde_json::to_vec(&Value::Object(object))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let temporary = folder.join(format!(".imessage-{}-{nanos}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let result = options
            .open(&temporary)
            .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
            .and_then(|()| std::fs::rename(&temporary, &self.path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clovy-imessage-links-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn target(contact: &str, guid: &str) -> Target {
        Target {
            contact: contact.into(),
            guid: guid.into(),
        }
    }

    #[test]
    fn a_missing_file_is_no_links() {
        let dir = temp("missing");
        assert!(Links::new(dir.join("imessage.json"))
            .read()
            .unwrap()
            .is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unreadable_or_bad_json_is_the_unreadable_error() {
        let dir = temp("bad");
        let path = dir.join("imessage.json");
        let links = Links::new(path.clone());
        for bad in [&b"{not json"[..], b"", b"\xff\xfe", b"{\"fo\": "] {
            std::fs::write(&path, bad).unwrap();
            let error = links.read().unwrap_err();
            assert_eq!(error.message, LINKS_UNREADABLE);
            assert!(!error.can_link && !error.needs_access);
        }
        // A directory where the file belongs cannot be read either.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(links.read().unwrap_err().message, LINKS_UNREADABLE);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_json_value_that_is_not_an_object_is_no_links() {
        let dir = temp("shape");
        let path = dir.join("imessage.json");
        let links = Links::new(path.clone());
        for text in ["[]", "null", "\"fo\"", "7", "true"] {
            std::fs::write(&path, text).unwrap();
            assert!(links.read().unwrap().is_empty(), "{text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_entries_with_a_string_contact_and_guid_count() {
        let dir = temp("entries");
        let path = dir.join("imessage.json");
        std::fs::write(
            &path,
            r#"{"fo": {"contact": "+15555550123", "guid": "fo-chat", "extra": 1},
                "boardy": {"contact": 5, "guid": "x"},
                "instinct": {"contact": "a@b.co"},
                "other": "text", "list": [1], "nothing": null}"#,
        )
        .unwrap();
        let linked = Links::new(path).read().unwrap();
        assert_eq!(linked.len(), 1);
        assert_eq!(linked["fo"], target("+15555550123", "fo-chat"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn writing_makes_a_private_folder_and_file_and_reads_back() {
        let dir = temp("write");
        let path = dir.join("Support").join("Mossline").join("imessage.json");
        let links = Links::new(path.clone());
        let mut linked = Linked::new();
        linked.insert("fo".into(), target("+15555550123", "fo-chat"));
        linked.insert("boardy".into(), target("zoë@example.com", "b"));
        links.write(&linked).unwrap();
        assert_eq!(links.read().unwrap(), linked);
        // Non-ASCII stays UTF-8 and the file is compact JSON Python reads too.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("zoë@example.com"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        // Nothing is left beside it.
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("imessage.json")]);
        // A second write replaces it.
        linked.remove("boardy");
        links.write(&linked).unwrap();
        assert_eq!(links.read().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_write_keeps_the_old_links_and_leaves_no_temp_file() {
        let dir = temp("fail");
        let path = dir.join("imessage.json");
        let links = Links::new(path.clone());
        let mut linked = Linked::new();
        linked.insert("fo".into(), target("+15555550123", "fo-chat"));
        links.write(&linked).unwrap();
        // A directory in the way of the rename makes the replace fail.
        let blocked = Links::new(dir.join("blocked"));
        std::fs::create_dir(dir.join("blocked")).unwrap();
        std::fs::write(dir.join("blocked").join("keep"), b"x").unwrap();
        assert!(blocked.write(&linked).is_err());
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
        assert_eq!(links.read().unwrap(), linked);
        let _ = std::fs::remove_dir_all(dir);
    }
}
