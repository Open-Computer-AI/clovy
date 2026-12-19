//! The built window, `dist/`, served to the packaged app at `http://127.0.0.1:<port>/` as
//! Agent Hub's `--static-dir` served it. A `GET` or `HEAD` outside `/api/`, `/oauth/` and
//! `/grok-viewer/` names a file under `dist/`: percent-decoded, every leading `/` dropped,
//! symlinks followed and `..` collapsed as Python's `Path.resolve()` does. It is served only
//! when it ends up inside `dist/`, is a file of at most 20 MiB and has a known suffix; any
//! other path falls through to the gate and the 404 (there is no fallback to `index.html`).
//!
//! The index (`/` or `/index.html`) sets the session cookie and the window's own CSP, whose
//! `frame-src` names the Grok computer viewer on `localhost:<port>`; `/assets/*` may be kept
//! for a year; anything else for five minutes. Every file asks for cross-origin isolation.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use hyper::body::Bytes;
use hyper::header::{HeaderValue, CONTENT_TYPE};
use serde_json::{json, Value};

use crate::dot::routes::{reply, Reply};

const LIMIT: u64 = 20 * 1024 * 1024;
/// Symlinks followed before a path counts as a loop.
const HOPS: usize = 40;
const INDEX: &str = "index.html";
pub(crate) const CONNECTOR: &str =
    "The connector could not complete this request. Check the conversation before retrying a send.";

/// Python's `STATIC_MIME`.
fn kind(suffix: &str) -> Option<&'static str> {
    Some(match suffix {
        ".html" => "text/html; charset=utf-8",
        ".js" | ".mjs" => "text/javascript; charset=utf-8",
        ".css" => "text/css; charset=utf-8",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".webp" => "image/webp",
        ".ico" => "image/x-icon",
        ".woff2" => "font/woff2",
        ".wav" => "audio/wav",
        ".mp3" => "audio/mpeg",
        ".json" => "application/json; charset=utf-8",
        ".wasm" => "application/wasm",
        _ => return None,
    })
}

/// `PurePath.suffix`: from the last `.` of the name, unless the name starts or ends there.
fn suffix(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.rfind('.') {
        Some(at) if at > 0 && at < name.len() - 1 => name[at..].to_lowercase(),
        _ => String::new(),
    }
}

/// `os.path.realpath(path)` without `strict`: each symlink is followed and each `..` drops
/// the last part resolved so far; a part that does not exist is kept as it is. None on a
/// symlink loop.
pub(crate) fn resolve(path: &Path) -> Option<PathBuf> {
    let mut pending: Vec<OsString> = Vec::new();
    let mut resolved = PathBuf::from("/");
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let push = |pending: &mut Vec<OsString>, path: &Path| {
        // Pending parts are kept last first.
        for part in path.components().rev() {
            match part {
                Component::Normal(name) => pending.push(name.to_os_string()),
                Component::ParentDir => pending.push("..".into()),
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
            }
        }
    };
    push(&mut pending, &absolute);
    let mut hops = 0;
    while let Some(part) = pending.pop() {
        if part == ".." {
            resolved.pop();
            continue;
        }
        let next = resolved.join(&part);
        let link = std::fs::symlink_metadata(&next).is_ok_and(|meta| meta.file_type().is_symlink());
        let target = link.then(|| std::fs::read_link(&next).ok()).flatten();
        let Some(target) = target else {
            resolved = next;
            continue;
        };
        hops += 1;
        if hops > HOPS {
            return None;
        }
        if target.is_absolute() {
            resolved = PathBuf::from("/");
        }
        push(&mut pending, &target);
    }
    Some(resolved)
}

/// `urllib.parse.unquote`: `%XX` as UTF-8 bytes, a bad sequence as U+FFFD, `+` kept.
fn unquote(path: &str) -> String {
    String::from_utf8_lossy(&crate::dot::routes::unescape(path.as_bytes(), false)).into_owned()
}

/// Whether a `GET` or `HEAD` of `path` may be a file of the window.
pub fn applies(path: &str) -> bool {
    !["/api/", "/oauth/", "/grok-viewer/"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

/// A file of the window that may be served.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    /// The path as asked for, decoded: what decides the index and the cache rule.
    pub rel: String,
    pub file: PathBuf,
    pub kind: &'static str,
}

/// The window's files, under the resolved `dist/`.
pub struct Dist {
    root: PathBuf,
}

impl Dist {
    pub fn new(dir: &Path) -> Option<Self> {
        Some(Self {
            root: resolve(dir)?,
        })
    }

    /// The file `path` (a request's path, without its query) names, if it may be served.
    pub fn find(&self, path: &str) -> Option<Found> {
        let rel = if path.is_empty() || path == "/" {
            INDEX.to_string()
        } else {
            unquote(path).trim_start_matches('/').to_string()
        };
        // A NUL makes Python's resolve() fail: no such file.
        if rel.contains('\0') {
            return None;
        }
        let file = resolve(&self.root.join(&rel))?;
        if !file.starts_with(&self.root) {
            return None;
        }
        let meta = std::fs::metadata(&file).ok()?;
        if !meta.is_file() || meta.len() > LIMIT {
            return None;
        }
        let kind = kind(&suffix(&file))?;
        Some(Found { rel, file, kind })
    }

    /// The reply for `path`, or None to fall through. `public` is the window's port and
    /// `session` the cookie's token.
    pub fn answer(&self, path: &str, public: u16, session: &str) -> Option<Reply> {
        let found = self.find(path)?;
        Some(match std::fs::read(&found.file) {
            Ok(data) => served(&found, data, public, session),
            Err(_) => reply(502, &json!({ "error": CONNECTOR })),
        })
    }
}

/// The index's CSP: the window's own origin, inline scripts and styles, Grok's voice
/// socket, and the Grok computer viewer on `localhost:<public>` in frames.
pub fn index_csp(public: u16) -> String {
    format!(
        "default-src 'self'; script-src 'self' 'unsafe-inline'; \
         style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
         media-src 'self' data: blob:; worker-src 'self' blob:; \
         font-src 'self'; connect-src 'self' wss://api.x.ai; \
         frame-src 'self' http://localhost:{public}; object-src 'none'; base-uri 'none'; \
         frame-ancestors 'none'"
    )
}

/// `inbox_session=<token>; HttpOnly; SameSite=Lax; Path=/`: a browser-session cookie.
pub fn session_cookie(session: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!(
        "inbox_session={session}; HttpOnly; SameSite=Lax; Path=/"
    ))
    .ok()
}

fn served(found: &Found, data: Vec<u8>, public: u16, session: &str) -> Reply {
    let index = found.rel == INDEX;
    let mut response = reply(200, &Value::Null);
    *response.body_mut() = http_body_util::Full::new(Bytes::from(data));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(found.kind));
    let cache = if index {
        "no-store"
    } else if found.rel.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "private, max-age=300"
    };
    headers.insert("cache-control", HeaderValue::from_static(cache));
    for (name, value) in [
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-embedder-policy", "require-corp"),
        ("cross-origin-resource-policy", "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if index {
        // The viewer iframe uses a different origin and must not inherit microphone access.
        headers.insert(
            "permissions-policy",
            HeaderValue::from_static("microphone=(self), camera=(), display-capture=()"),
        );
        if let Ok(csp) = HeaderValue::from_str(&index_csp(public)) {
            headers.insert("content-security-policy", csp);
        }
        if let Some(cookie) = session_cookie(session) {
            headers.insert("set-cookie", cookie);
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A `dist/` with an index, an asset, a picture and a few traps, inside a scratch folder
    /// that also holds a file outside `dist/`.
    fn dist(name: &str) -> (Folder, PathBuf) {
        let top = std::env::temp_dir().join(format!(
            "clovy-dist-{}-{name}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&top);
        let dist = top.join("dist");
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::create_dir_all(dist.join("folder.js")).unwrap();
        std::fs::write(
            dist.join("index.html"),
            r#"<!doctype html><div id="root"></div>"#,
        )
        .unwrap();
        std::fs::write(dist.join("assets/app.js"), "console.log(1)").unwrap();
        std::fs::write(dist.join("logo.svg"), "<svg/>").unwrap();
        std::fs::write(dist.join("notes.txt"), "no").unwrap();
        std::fs::write(dist.join("UPPER.PNG"), "png").unwrap();
        std::fs::write(dist.join(".html"), "dot file").unwrap();
        std::fs::write(top.join("secret.html"), "outside").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(top.join("secret.html"), dist.join("out.html")).unwrap();
            symlink("../secret.html", dist.join("relative-out.html")).unwrap();
            symlink("logo.svg", dist.join("in.svg")).unwrap();
            symlink("notes.txt", dist.join("renamed.css")).unwrap();
            symlink("loop-b.js", dist.join("loop-a.js")).unwrap();
            symlink("loop-a.js", dist.join("loop-b.js")).unwrap();
        }
        let big = std::fs::File::create(dist.join("big.wasm")).unwrap();
        big.set_len(LIMIT + 1).unwrap();
        let fits = std::fs::File::create(dist.join("fits.wasm")).unwrap();
        fits.set_len(LIMIT).unwrap();
        (Folder(top), dist)
    }

    fn rel(found: Option<Found>) -> Option<String> {
        found.map(|found| found.rel)
    }

    #[test]
    fn it_serves_the_index_and_known_files_inside_dist() {
        let (_folder, dir) = dist("inside");
        let dist = Dist::new(&dir).unwrap();
        for path in ["/", "", "/index.html", "//index.html", "/%69ndex.html"] {
            let found = dist.find(path).unwrap();
            assert_eq!(
                (found.rel.as_str(), found.kind),
                ("index.html", "text/html; charset=utf-8"),
                "{path}"
            );
        }
        assert_eq!(
            dist.find("/assets/app.js").unwrap().kind,
            "text/javascript; charset=utf-8"
        );
        assert_eq!(dist.find("/logo.svg").unwrap().kind, "image/svg+xml");
        assert_eq!(dist.find("/UPPER.PNG").unwrap().kind, "image/png");
        assert!(dist.find("/fits.wasm").is_some());
        // `..` that stays inside, even through a folder that does not exist.
        assert_eq!(
            dist.find("/assets/../logo.svg").unwrap().file,
            dist.root.join("logo.svg")
        );
        assert!(dist.find("/missing/../logo.svg").is_some());
    }

    #[test]
    fn it_refuses_what_python_refused() {
        let (_folder, dir) = dist("refused");
        let dist = Dist::new(&dir).unwrap();
        for path in [
            "/notes.txt",
            "/.html",
            "/folder.js",
            "/assets",
            "/big.wasm",
            "/missing.js",
            "/../secret.html",
            "/%2e%2e/secret.html",
            "/assets/%2E%2E/%2e%2e/secret.html",
            "/%2fetc/passwd",
            "/index.html%00.js",
            "/%00",
            "/app",
        ] {
            assert_eq!(rel(dist.find(path)), None, "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_followed_and_must_end_inside() {
        let (_folder, dir) = dist("links");
        let dist = Dist::new(&dir).unwrap();
        assert_eq!(
            dist.find("/in.svg").unwrap().file,
            dist.root.join("logo.svg")
        );
        for path in ["/out.html", "/relative-out.html", "/loop-a.js"] {
            assert_eq!(rel(dist.find(path)), None, "{path}");
        }
        // The resolved file's own suffix decides its type.
        assert_eq!(rel(dist.find("/renamed.css")), None);
        // A dist/ reached through a symlink is resolved first.
        let linked = dir.with_file_name("linked-dist");
        std::os::unix::fs::symlink(&dir, &linked).unwrap();
        let through = Dist::new(&linked).unwrap();
        assert!(through.find("/index.html").is_some());
        assert_eq!(rel(through.find("/../secret.html")), None);
    }

    fn header(reply: &Reply, name: &str) -> String {
        reply
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_string())
            .unwrap_or_default()
    }

    #[test]
    fn each_file_gets_agent_hubs_headers() {
        let (_folder, dir) = dist("headers");
        let dist = Dist::new(&dir).unwrap();
        let index = dist.answer("/", 4391, "tok").unwrap();
        assert_eq!(index.status(), 200);
        assert_eq!(header(&index, "cache-control"), "no-store");
        assert_eq!(
            header(&index, "permissions-policy"),
            "microphone=(self), camera=(), display-capture=()"
        );
        assert_eq!(
            header(&index, "content-security-policy"),
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; worker-src 'self' blob:; font-src 'self'; connect-src 'self' wss://api.x.ai; frame-src 'self' http://localhost:4391; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
        );
        assert_eq!(
            header(&index, "set-cookie"),
            "inbox_session=tok; HttpOnly; SameSite=Lax; Path=/"
        );
        let asset = dist.answer("/assets/app.js", 4391, "tok").unwrap();
        let picture = dist.answer("/logo.svg", 4391, "tok").unwrap();
        // Not the index by its name: the default CSP, no cookie, five minutes.
        let other = dist.answer("/./index.html", 4391, "tok").unwrap();
        assert_eq!(
            header(&asset, "cache-control"),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(header(&picture, "cache-control"), "private, max-age=300");
        assert_eq!(header(&other, "cache-control"), "private, max-age=300");
        for reply in [&asset, &picture, &other] {
            assert_eq!(header(reply, "set-cookie"), "");
            assert_eq!(
                header(reply, "content-security-policy"),
                "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'"
            );
        }
        for reply in [&index, &asset, &picture, &other] {
            assert_eq!(header(reply, "cross-origin-opener-policy"), "same-origin");
            assert_eq!(
                header(reply, "cross-origin-embedder-policy"),
                "require-corp"
            );
            assert_eq!(header(reply, "cross-origin-resource-policy"), "same-origin");
            assert_eq!(header(reply, "referrer-policy"), "no-referrer");
            assert_eq!(header(reply, "x-content-type-options"), "nosniff");
        }
    }

    #[test]
    fn the_index_csp_names_the_windows_own_port() {
        assert!(index_csp(50123).contains("frame-src 'self' http://localhost:50123;"));
    }
}
