//! ChatGPT's preset Dot characters, read from the ChatGPT app installed on this Mac.
//!
//! A port of `read_catalog` and the catalog half of `Characters` in
//! `agent-hub/dot_characters.py`, which is the reference. Clovy reads the characters from
//! the installed app instead of shipping copies, so it offers exactly the characters that
//! ChatGPT version knows, and a character's portrait becomes its saved picture. The 3D
//! engine files stay with Agent Hub, which still serves `/api/dot-character/*`.

use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const ASAR_CANDIDATES: [&str; 4] = [
    "/Applications/ChatGPT.app/Contents/Resources/webview.asar",
    "/usr/lib/chatgpt/resources/webview.asar",
    "/opt/chatgpt/resources/webview.asar",
    "/usr/share/chatgpt/resources/webview.asar",
];
const SCRIPT_LIMIT: u64 = 256 << 10;
const CATALOG_START: &str = "{\"schemaVersion\":1,\"characters\":";
const HEADER_LIMIT: u64 = 64 << 20;
const DATA_LIMIT: u64 = 16 << 20;
const PORTRAIT_LIMIT: u64 = 2 << 20;

#[derive(Debug, Clone, PartialEq)]
pub struct Character {
    pub id: String,
    pub title: String,
    pub appearance: Map<String, Value>,
}

/// What the ChatGPT app offers: its characters in the editor's order, their portraits, and
/// the resource bundle its editor stamps on a saved character (when exactly one is found).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    pub characters: Vec<Character>,
    pub portraits: HashMap<String, Vec<u8>>,
    pub bundle: Option<String>,
}

impl Catalog {
    pub fn get(&self, name: &str) -> Option<(&Character, &[u8])> {
        let item = self.characters.iter().find(|item| item.id == name)?;
        Some((item, self.portraits.get(name)?.as_slice()))
    }

    pub fn list(&self) -> Vec<Value> {
        self.characters
            .iter()
            .map(|item| serde_json::json!({"id": item.id, "title": item.title}))
            .collect()
    }

    pub fn appearances(&self) -> Map<String, Value> {
        self.characters
            .iter()
            .map(|item| (item.id.clone(), Value::Object(item.appearance.clone())))
            .collect()
    }
}

/// `resolve_asar`: CHATGPT_WEBVIEW_ASAR, else the first installed candidate.
pub fn resolve_asar() -> PathBuf {
    if let Ok(path) = std::env::var("CHATGPT_WEBVIEW_ASAR") {
        if !path.trim().is_empty() {
            return PathBuf::from(path.trim());
        }
    }
    ASAR_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(ASAR_CANDIDATES[0]))
}

fn number(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `_files`: every packed file in the header tree as (path, offset, size).
fn files(header: &Value, prefix: &str, out: &mut Vec<(String, u64, u64)>) -> Option<()> {
    let Some(entries) = header.get("files").and_then(Value::as_object) else {
        return Some(());
    };
    for (name, entry) in entries {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if entry.contains_key("files") {
            files(&Value::Object(entry.clone()), &path, out)?;
        } else if entry.contains_key("offset")
            && entry.contains_key("size")
            && !truthy(entry.get("unpacked"))
        {
            // Python's int() of anything else raises, which drops the whole catalog.
            let offset = number(&entry["offset"])?;
            let size = number(&entry["size"])?;
            if offset < 0 || size < 0 {
                continue;
            }
            out.push((path, offset as u64, size as u64));
        }
    }
    Some(())
}

fn hex(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_catalog(path: &str) -> bool {
    path.strip_prefix("webview/assets/orbit-character-")
        .and_then(|rest| rest.strip_suffix("/runtime/orbit-characters.data"))
        .is_some_and(hex)
}

fn portrait_name(path: &str) -> Option<&str> {
    let file = path.strip_prefix("webview/assets/")?.strip_suffix(".png")?;
    let (name, stamp) = file.rsplit_once('.')?;
    let good_name = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    (good_name && stamp.len() == 10 && hex(stamp)).then_some(name)
}

fn is_script(path: &str) -> bool {
    let Some(file) = path
        .strip_prefix("webview/assets/async/")
        .and_then(|rest| rest.strip_suffix(".js"))
    else {
        return false;
    };
    match file.split_once('.') {
        Some((digits, stamp)) => {
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && hex(stamp)
        }
        None => false,
    }
}

/// `BUNDLE_ID.findall`: every `"<64 lowercase hex>"` in a script.
fn bundle_ids(script: &[u8], into: &mut BTreeSet<String>) {
    let mut at = 0;
    while at + 66 <= script.len() {
        if script[at] == b'"'
            && script[at + 65] == b'"'
            && script[at + 1..at + 65]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        {
            into.insert(String::from_utf8_lossy(&script[at + 1..at + 65]).into_owned());
            at += 66;
        } else {
            at += 1;
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// `read_catalog`: the characters ChatGPT's app offers, or None when it has none readable.
pub fn read_catalog(asar: &Path) -> Option<Catalog> {
    let mut archive = File::open(asar).ok()?;
    let mut prefix = [0u8; 16];
    archive.read_exact(&mut prefix).ok()?;
    let data_start = 8 + u64::from(u32::from_le_bytes(prefix[4..8].try_into().ok()?));
    let header_size = u64::from(u32::from_le_bytes(prefix[12..16].try_into().ok()?));
    if header_size > HEADER_LIMIT {
        return None;
    }
    let mut header = vec![0u8; header_size as usize];
    let read_header = (&mut archive).take(header_size).read(&mut header).ok()?;
    header.truncate(read_header);
    let header: Value = serde_json::from_slice(&header).ok()?;
    let mut read = |offset: u64, size: u64, limit: u64| -> Option<Vec<u8>> {
        if size > limit {
            return None;
        }
        archive.seek(SeekFrom::Start(data_start + offset)).ok()?;
        let mut data = vec![0u8; size as usize];
        archive.read_exact(&mut data).ok()?;
        Some(data)
    };
    let mut entries = Vec::new();
    files(&header, "", &mut entries)?;
    let (mut catalog, mut portraits, mut bundles) = (None, HashMap::new(), BTreeSet::new());
    for (path, offset, size) in entries {
        if is_catalog(&path) {
            catalog = Some(read(offset, size, DATA_LIMIT)?);
        } else if let Some(name) = portrait_name(&path).filter(|_| size <= PORTRAIT_LIMIT) {
            portraits.insert(name.to_string(), (offset, size));
        } else if is_script(&path) && size <= SCRIPT_LIMIT {
            let script = read(offset, size, SCRIPT_LIMIT)?;
            if contains(&script, b"/cloud-aeons/avatar-snapshots")
                && contains(&script, b"resource_bundle_id")
            {
                bundle_ids(&script, &mut bundles);
            }
        }
    }
    let catalog = catalog?;
    let start = contains_at(&catalog, CATALOG_START.as_bytes())?;
    let text = String::from_utf8_lossy(&catalog[start..]);
    let document: Value = serde_json::Deserializer::from_str(&text)
        .into_iter::<Value>()
        .next()?
        .ok()?;
    let document = document.as_object()?;
    let list = |key: &str| -> Vec<Value> {
        match document.get(key) {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        }
    };
    let mut by_id: HashMap<String, Map<String, Value>> = HashMap::new();
    for entry in list("characters") {
        if let Value::Object(entry) = entry {
            if let Some(id) = entry.get("id").and_then(Value::as_str) {
                by_id.insert(id.to_string(), entry);
            }
        }
    }
    let mut out = Catalog::default();
    for name in list("studioGallery") {
        let Some(name) = name.as_str().filter(|name| portraits.contains_key(*name)) else {
            continue;
        };
        let entry = by_id.get(name).cloned().unwrap_or_default();
        let Some(appearance) = entry.get("appearance").and_then(Value::as_object) else {
            continue;
        };
        if !appearance.get("shape").is_some_and(Value::is_string) {
            continue;
        }
        let title = match entry.get("title") {
            Some(Value::String(title)) if !title.is_empty() => title.clone(),
            Some(value) if truthy(Some(value)) => value.to_string(),
            _ => name.to_string(),
        };
        let (offset, size) = portraits[name];
        out.portraits
            .insert(name.to_string(), read(offset, size, PORTRAIT_LIMIT)?);
        out.characters.push(Character {
            id: name.to_string(),
            title,
            appearance: appearance.clone(),
        });
    }
    if bundles.len() == 1 {
        out.bundle = bundles.into_iter().next();
    }
    Some(out)
}

fn contains_at(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

type Stamp = (PathBuf, Option<SystemTime>, u64);

/// `Characters`: the catalog, cached until the ChatGPT app is updated.
pub struct Characters {
    asar: Option<PathBuf>,
    cached: Mutex<Option<(Stamp, Arc<Catalog>)>>,
}

impl Characters {
    pub fn new(asar: Option<PathBuf>) -> Self {
        Characters {
            asar,
            cached: Mutex::new(None),
        }
    }

    pub fn load(&self) -> Arc<Catalog> {
        let path = self.asar.clone().unwrap_or_else(resolve_asar);
        let Ok(meta) = std::fs::metadata(&path) else {
            return Arc::new(Catalog::default());
        };
        let stamp = (path.clone(), meta.modified().ok(), meta.len());
        let mut cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, catalog)) = cached.as_ref() {
            if *seen == stamp {
                return catalog.clone();
            }
        }
        let catalog = Arc::new(read_catalog(&path).unwrap_or_default());
        *cached = Some((stamp, catalog.clone()));
        catalog
    }
}

#[cfg(test)]
pub mod testing {
    use serde_json::{json, Value};
    use std::path::Path;

    /// A webview.asar holding the given files, laid out as Electron's asar writes it.
    pub fn asar(path: &Path, entries: &[(&str, &[u8])]) {
        let mut tree = json!({"files": {}});
        let mut data = Vec::new();
        for (name, bytes) in entries {
            let mut node = &mut tree;
            let parts: Vec<&str> = name.split('/').collect();
            for part in &parts[..parts.len() - 1] {
                node = &mut node["files"];
                if node.get(*part).is_none() {
                    node[*part] = json!({"files": {}});
                }
                node = &mut node[*part];
            }
            node["files"][parts[parts.len() - 1]] =
                json!({"offset": data.len().to_string(), "size": bytes.len()});
            data.extend_from_slice(bytes);
        }
        let header = serde_json::to_vec(&tree).unwrap();
        let mut out = Vec::new();
        out.extend(4u32.to_le_bytes());
        out.extend((header.len() as u32 + 8).to_le_bytes());
        out.extend((header.len() as u32 + 4).to_le_bytes());
        out.extend((header.len() as u32).to_le_bytes());
        out.extend(&header);
        out.extend(data);
        std::fs::write(path, out).unwrap();
    }

    pub fn catalog_bytes(characters: Value, gallery: Value) -> Vec<u8> {
        let mut out = b"prefix bytes ".to_vec();
        out.extend(
            format!(
                "{{\"schemaVersion\":1,\"characters\":{},\"studioGallery\":{}}}",
                characters, gallery
            )
            .as_bytes(),
        );
        out.extend(b" trailing");
        out
    }

    pub fn appearance(shape: &str) -> Value {
        json!({"shape": shape, "eyes": "round", "colors": {"body": "#ffcc00"}})
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use serde_json::json;

    const BUNDLE: &str = "b0c8e5cd46036005caeb910fb296863b7f9d79761438d95e0828e06522dcc614";

    fn sample(dir: &Path, scripts: &[&[u8]]) -> PathBuf {
        let path = dir.join("webview.asar");
        let catalog = catalog_bytes(
            json!([
                {"id": "alfred", "title": "Alfred", "appearance": appearance("blob")},
                {"id": "jojo", "appearance": appearance("bean")},
                {"id": "flat", "title": "Flat", "appearance": {"shape": 3}},
                {"id": "lost", "title": "Lost", "appearance": appearance("blob")}
            ]),
            json!(["jojo", "alfred", "flat", "lost", "nobody"]),
        );
        let mut entries: Vec<(String, Vec<u8>)> = vec![
            (
                "webview/assets/orbit-character-abc123/runtime/orbit-characters.data".into(),
                catalog,
            ),
            (
                "webview/assets/alfred.0123456789.png".into(),
                b"alfred-png".to_vec(),
            ),
            (
                "webview/assets/jojo.abcdef0123.png".into(),
                b"jojo-png".to_vec(),
            ),
            (
                "webview/assets/flat.abcdef0123.png".into(),
                b"flat-png".to_vec(),
            ),
            (
                "webview/assets/Lost.abcdef0123.png".into(),
                b"bad name".to_vec(),
            ),
        ];
        for (at, script) in scripts.iter().enumerate() {
            entries.push((format!("webview/assets/async/{at}.abc.js"), script.to_vec()));
        }
        let borrowed: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        asar(&path, &borrowed);
        path
    }

    #[test]
    fn the_catalog_keeps_the_editor_order_and_needs_a_portrait_and_a_shape() {
        let dir = tempdir();
        let script =
            format!("fetch('/cloud-aeons/avatar-snapshots',{{resource_bundle_id:\"{BUNDLE}\"}})");
        let catalog = read_catalog(&sample(&dir, &[script.as_bytes()])).unwrap();
        assert_eq!(
            catalog.list(),
            vec![
                json!({"id": "jojo", "title": "jojo"}),
                json!({"id": "alfred", "title": "Alfred"})
            ]
        );
        let (alfred, picture) = catalog.get("alfred").unwrap();
        assert_eq!(picture, b"alfred-png");
        assert_eq!(Value::Object(alfred.appearance.clone()), appearance("blob"));
        assert_eq!(catalog.bundle.as_deref(), Some(BUNDLE));
        assert!(catalog.get("flat").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bundle_is_used_only_when_exactly_one_is_found() {
        let dir = tempdir();
        let other = "a".repeat(64);
        let two =
            format!("/cloud-aeons/avatar-snapshots resource_bundle_id \"{BUNDLE}\" \"{other}\"");
        let unrelated = format!("\"{BUNDLE}\" without the upload");
        let catalog = read_catalog(&sample(&dir, &[two.as_bytes()])).unwrap();
        assert_eq!(catalog.bundle, None);
        let catalog = read_catalog(&sample(&dir, &[unrelated.as_bytes()])).unwrap();
        assert_eq!(catalog.bundle, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_or_broken_app_offers_nothing() {
        let dir = tempdir();
        let missing = Characters::new(Some(dir.join("nothing.asar")));
        assert!(missing.load().characters.is_empty());
        let broken = dir.join("broken.asar");
        std::fs::write(&broken, b"short").unwrap();
        assert_eq!(read_catalog(&broken), None);
        let empty = dir.join("empty.asar");
        asar(&empty, &[("webview/assets/alfred.0123456789.png", b"x")]);
        assert_eq!(read_catalog(&empty), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_cache_rereads_when_the_app_changes() {
        let dir = tempdir();
        let path = sample(&dir, &[]);
        let characters = Characters::new(Some(path.clone()));
        assert_eq!(characters.load().characters.len(), 2);
        asar(
            &path,
            &[("webview/assets/alfred.0123456789.png", b"changed size")],
        );
        assert!(characters.load().characters.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clovy-characters-{}",
            crate::dot::accounts::random_hex(8)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
