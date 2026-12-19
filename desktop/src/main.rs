use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::ipc::{InvokeBody, Request};
use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_updater::UpdaterExt;

mod alerts;
mod base;
mod core;
mod dot;
mod fo;
mod grok;
mod imessage;
#[cfg(target_os = "linux")]
mod linux_media;
mod slack;
mod tray;

/// Where the shell's sign-in steps reach Clovy's core: the window's port and the
/// process secret they carry.
struct CoreConfig {
    port: u16,
    key: String,
}

static CORE_CONFIG: OnceLock<CoreConfig> = OnceLock::new();

/// The core's port and native key: the packaged app's own, or in development the ones
/// the dev script names (`MOSS_HUB_PORT`, default 4391, and `MOSS_DOT_NATIVE_KEY`).
fn active_core() -> Option<(u16, String)> {
    if let Some(cfg) = CORE_CONFIG.get() {
        return Some((cfg.port, cfg.key.clone()));
    }
    let key = std::env::var("MOSS_DOT_NATIVE_KEY")
        .ok()
        .filter(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
    let port = std::env::var("MOSS_HUB_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|&port| port > 0)
        .unwrap_or(4391);
    Some((port, key))
}

fn generate_native_key() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    let mut file =
        std::fs::File::open("/dev/urandom").map_err(|_| "Could not initialize local key.")?;
    file.read_exact(&mut bytes)
        .map_err(|_| "Could not read random bytes for local key.")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Takes the address the window loads: 4391 when free, so the window keeps
/// its saved state, or any free loopback port.
fn bind_window_port() -> Result<TcpListener, String> {
    TcpListener::bind(("127.0.0.1", 4391))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .map_err(|e| format!("Could not open a local port for Clovy: {e}"))
}

/// Clovy's Dot data folder: the old Dots bridge's files, which the core imports
/// once, and the core's own.
fn dot_dir() -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    #[cfg(target_os = "macos")]
    let support = home.join("Library/Application Support/Mossline");
    #[cfg(not(target_os = "macos"))]
    let support = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("mossline");
    Some(support.join("dot"))
}

/// The core's Dot service: it imports the old bridge's Dot sign-ins once, then
/// owns them. `native_key` is the process secret the shell's sign-in steps carry, and
/// `session` the launch's session token the window's cookie carries.
fn dot_core(
    native_key: Option<String>,
    session: String,
) -> Result<std::sync::Arc<dot::routes::DotCore>, String> {
    use dot::accounts::{self, Accounts, Endpoints, Vault};
    const NO_HOME: &str = "Could not find your home folder for Clovy's data.";
    let dir = dot_dir().ok_or(NO_HOME)?;
    let mut folders = std::fs::DirBuilder::new();
    folders.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folders, 0o700);
    let _ = folders.create(&dir);
    let home = std::path::PathBuf::from(std::env::var_os("HOME").ok_or(NO_HOME)?);
    let accounts = std::sync::Arc::new(Accounts::new(
        Vault::new(accounts::system_secrets(&dir)),
        accounts::http_client(),
        Endpoints::live(home.join(".codex/auth.json")),
        accounts::system_clock(),
    ));
    let service = dot::service::Service::new(
        accounts,
        accounts::http_client(),
        dot::service::Config::live(dir),
        Box::new(|| core::events().publish("status")),
    );
    // The dev frontend (Vite) is the one other origin the core takes writes from.
    let origins = std::env::var("MOSS_FRONTEND_ORIGIN")
        .ok()
        .filter(|origin| {
            origin
                .strip_prefix("http://127.0.0.1:")
                .is_some_and(|port| port.parse::<u16>().is_ok_and(|port| port > 0))
        })
        .into_iter()
        .collect();
    tauri::async_runtime::spawn(service.clone().boot());
    Ok(dot::routes::DotCore::new(
        service, origins, native_key, session,
    ))
}

/// The core's Grok routes: Grok lives only in the core.
fn grok_core(
    dot: &std::sync::Arc<dot::routes::DotCore>,
) -> Option<std::sync::Arc<grok::routes::GrokCore>> {
    use grok::accounts::{self, AppKeychain, CliStore, ExtraStore, Refresher, TokenSource};
    use std::sync::Arc;
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let support = dot_dir()?.parent()?.to_path_buf();
    let mac = cfg!(target_os = "macos");
    let run: Arc<dyn dot::accounts::Run> = Arc::new(dot::accounts::System);
    let http = grok::wire::http_client();
    let refresher = Refresher::new(http.clone(), &accounts::auth_base(), &accounts::client_id());
    let primary = TokenSource::new(
        Arc::new(CliStore::new(run.clone(), mac, &home)),
        Some(Arc::new(AppKeychain::new(run.clone(), mac, &home))),
        refresher.clone(),
    );
    let (extra_run, extra_home) = (run.clone(), home.clone());
    let extra = Box::new(move |account: &str| {
        let store = ExtraStore::new(extra_run.clone(), mac, &extra_home, account)?;
        Some(TokenSource::new(Arc::new(store), None, refresher.clone()))
    });
    let config = grok::service::Config {
        selector: std::env::var("AGENT_HUB_GROK_AGENT")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Grok Bot".into()),
        cache_path: support.join("grok").join("history-cache.json"),
        accounts_path: support.join("grok").join("accounts.json"),
        timing: grok::service::Timing::live(),
        locale: grok::service::system_locale(),
        files_dir: support.join("grok").join("files"),
        home,
        mac,
        run,
        auth_base: accounts::auth_base(),
        website: accounts::website(),
        relay: None,
    };
    let service = grok::service::Grok::new(
        grok::wire::Wire::new(http, grok::wire::BACKEND),
        grok::service::Accounts::new(primary, extra),
        config,
        Box::new(|| core::events().publish("status")),
    );
    Some(grok::routes::GrokCore::new(service, dot.clone()))
}

/// The core's Fo account routes (Wajo), Fo's only path. Sign-ins are read where the old
/// Agent Hub kept them.
fn fo_core(
    dot: &std::sync::Arc<dot::routes::DotCore>,
) -> Option<std::sync::Arc<fo::routes::FoCore>> {
    let dir = dot_dir()?.parent()?.join("fo");
    let run: std::sync::Arc<dyn dot::accounts::Run> = std::sync::Arc::new(dot::accounts::System);
    let stores = fo::accounts::system_stores(run, cfg!(target_os = "macos"), dir.clone());
    let service = fo::service::Fo::new(
        fo::service::Config::live(dir),
        fo::service::http_client(),
        fo::service::system_clock(),
        stores,
        Box::new(|| core::events().publish("status")),
    );
    let warm = service.clone();
    tauri::async_runtime::spawn(async move { warm.ready().await });
    Some(fo::routes::FoCore::new(service, dot.clone()))
}

/// The core's Apple Messages routes, the only iMessage path. Linked chats are read where
/// the old Agent Hub kept them (`imessage.json`), and Messages' own database is only ever
/// opened read-only.
fn imessage_core(
    dot: &std::sync::Arc<dot::routes::DotCore>,
) -> Option<std::sync::Arc<imessage::routes::ImessageRoutes>> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let support = dot_dir()?.parent()?.to_path_buf();
    let config = imessage::service::Config::live(&home, support, cfg!(target_os = "macos"));
    let service = imessage::service::Imessage::new(
        config,
        std::sync::Arc::new(dot::accounts::System),
        std::sync::Arc::new(imessage::service::SystemPrograms),
    );
    Some(imessage::routes::ImessageRoutes::new(service, dot.clone()))
}

/// The core's Slack routes. The connection is read from where the old Agent Hub kept it (the
/// Keychain item, or its file off macOS) and followed from launch.
fn slack_routes(
    dot: &std::sync::Arc<dot::routes::DotCore>,
) -> std::sync::Arc<slack::routes::SlackRoutes> {
    let http = grok::wire::http_client();
    let service = slack::service::Slack::new(
        slack::api::Api::live(http.clone()),
        slack::store::Store::system(),
        slack::feed::Feed::new(slack::feed::WAIT),
        http,
        slack::Endpoints::live(),
        slack::Timing::live(),
    );
    let launch = service.clone();
    tauri::async_runtime::spawn(async move { launch.start().await });
    slack::routes::SlackRoutes::new(service, dot.clone())
}

/// Every route owner, built around one launch's session and native key, then the core
/// itself on `listener`. `dist` is the packaged window's own files; `None` in development,
/// where Vite serves them.
fn start_core(
    listener: TcpListener,
    native_key: Option<String>,
    dist: Option<PathBuf>,
) -> Result<(), String> {
    let session = base::new_session().ok_or("Could not make Clovy's local session.")?;
    let dot = dot_core(native_key, session)?;
    let grok = grok_core(&dot);
    let fo = fo_core(&dot);
    let imessage = imessage_core(&dot);
    let slack = slack_routes(&dot);
    let base = base::routes::Base::live(dot.clone(), dist);
    core::start_with(listener, dot, grok, fo, imessage, slack, base)
        .map_err(|e| format!("Could not start Clovy's core: {e}"))
}

/// In development the dev script names the window's port (`MOSS_HUB_PORT`) and the core
/// takes it; Vite on its own port proxies the window's requests to it.
fn start_dev_core() -> Result<(), String> {
    let Some(window) = std::env::var("MOSS_HUB_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|&port| port > 0)
    else {
        return Ok(());
    };
    let listener = TcpListener::bind(("127.0.0.1", window))
        .map_err(|e| format!("Could not open Clovy's port {window}: {e}"))?;
    // The dev script gives the shell its process secret.
    let native_key = active_core().map(|(_, key)| key);
    start_core(listener, native_key, None)
}

/// The packaged window's files, `<Resources>/dist`, and nothing else: Clovy runs no
/// second process, so a packaged app needs only these. `None` when the folder is missing.
fn packaged_dist(resources: &Path) -> Option<PathBuf> {
    let dist = resources.join("dist");
    dist.is_dir().then_some(dist)
}

/// The packaged app: the core takes the window's port, serves `dist` and every API, and
/// the window loads it from there. `None` in development, where the dev core starts.
fn start_packaged_core(app: &AppHandle) -> Result<Option<Url>, String> {
    // Development: the dev script names a native key and the dev core starts instead.
    if std::env::var("MOSS_DOT_NATIVE_KEY").is_ok() {
        return Ok(None);
    }
    let resources = app
        .path()
        .resource_dir()
        .map_err(|e| format!("Missing app resources directory: {e}"))?;
    let Some(dist) = packaged_dist(&resources) else {
        return Ok(None);
    };
    let key = generate_native_key()?;
    let window = bind_window_port()?;
    let port = window
        .local_addr()
        .map_err(|e| format!("Could not read Clovy's local port: {e}"))?
        .port();
    // The listener is bound already, so the window's first request waits for the core
    // rather than failing.
    start_core(window, Some(key.clone()), Some(dist))?;
    let _ = CORE_CONFIG.set(CoreConfig { port, key });
    let url = format!("http://127.0.0.1:{port}/")
        .parse::<Url>()
        .map_err(|e| format!("Invalid local URL: {e}"))?;
    Ok(Some(url))
}

async fn dot_request(endpoint: &'static str, body: String) -> Result<(), String> {
    core_request(
        "dot",
        endpoint,
        body,
        "Dot",
        "Clovy could not finish this Dot sign-in step.",
    )
    .await
    .map(|_| ())
}

/// One sign-in step sent to Clovy's core with the process secret. On success it
/// gives back the reply's headers and body; on failure, the core's reason.
async fn core_request(
    service: &'static str,
    endpoint: &'static str,
    body: String,
    name: &'static str,
    fallback: &'static str,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let unavailable = format!("The local {name} service is unavailable.");
        let unreachable = format!("Could not reach the local {name} service.");
        let (port, key) = active_core().ok_or(unavailable.clone())?;
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        let mut socket = TcpStream::connect_timeout(&address, Duration::from_secs(3))
            .map_err(|_| unavailable.clone())?;
        socket
            .set_read_timeout(Some(Duration::from_secs(60)))
            .and_then(|_| socket.set_write_timeout(Some(Duration::from_secs(5))))
            .map_err(|_| unreachable.clone())?;
        write!(
            socket,
            "POST /api/{service}/native/{endpoint} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Mossline-Native: {key}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .map_err(|_| unreachable.clone())?;
        let mut reader = BufReader::new(socket);
        let mut status = String::new();
        reader
            .read_line(&mut status)
            .map_err(|_| format!("The local {name} service did not respond."))?;
        // The core says why in its JSON reply, in words meant for the person.
        let mut rest = String::new();
        let _ = reader.take(65536).read_to_string(&mut rest);
        if status.split_whitespace().nth(1) == Some("200") {
            return Ok(rest);
        }
        Err(error_text(&rest).unwrap_or_else(|| fallback.into()))
    })
    .await
    .map_err(|_| format!("The local {name} service is unavailable."))?
}

/// The `error` text of a core JSON reply, from its headers and body.
fn error_text(response: &str) -> Option<String> {
    json_text(response, "error").map(|text| text.chars().take(300).collect())
}

/// One string field of a core JSON reply, from its headers and body.
/// Supports both compact (`"k":"v"`) and spaced (`"k": "v"`) JSON without truncating URLs.
fn json_text(response: &str, field: &str) -> Option<String> {
    let body = response.split_once("\r\n\r\n")?.1;
    let needle = format!("\"{field}\"");
    let mut offset = 0;
    let start = loop {
        let pos = body[offset..].find(&needle)? + offset;
        let after = body[pos + needle.len()..].trim_start();
        if let Some(after_colon) = after.strip_prefix(':') {
            let after_val = after_colon.trim_start();
            if let Some(quoted) = after_val.strip_prefix('"') {
                break body.len() - quoted.len();
            }
        }
        offset = pos + needle.len();
    };
    let mut text = String::new();
    let mut chars = body[start..].chars();
    while let Some(next) = chars.next() {
        match next {
            '"' => {
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                return (!text.is_empty()).then(|| text.chars().take(8192).collect());
            }
            '\\' => match chars.next()? {
                'n' | 'r' | 't' => text.push(' '),
                'u' => {
                    let code: String = chars.by_ref().take(4).collect();
                    let decoded = u32::from_str_radix(&code, 16).ok().and_then(char::from_u32);
                    text.push(decoded.unwrap_or('\u{fffd}'));
                }
                other => text.push(other),
            },
            other => text.push(other),
        }
    }
    None
}

/// Whether this copy of Clovy can replace itself. Dev builds never update, and
/// on Linux only the AppImage can (a .deb belongs to the package manager).
fn can_self_update() -> bool {
    if cfg!(debug_assertions) {
        return false;
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPIMAGE").is_none() {
        return false;
    }
    true
}

/// A newer release, downloaded and signature-checked, waiting to be installed.
struct ReadyUpdate {
    update: tauri_plugin_updater::Update,
    file: std::path::PathBuf,
}

static READY_UPDATE: Mutex<Option<ReadyUpdate>> = Mutex::new(None);
static DOWNLOADING_UPDATE: AtomicBool = AtomicBool::new(false);

/// Look for a newer release and download it in the background. Returns its
/// version once it is downloaded and ready to install, so Clovy only offers
/// a restart that is instant.
#[tauri::command]
async fn prepare_update(app: AppHandle) -> Result<Option<String>, String> {
    if !can_self_update() {
        return Ok(None);
    }
    if let Some(ready) = READY_UPDATE.lock().map_err(|e| e.to_string())?.as_ref() {
        return Ok(Some(ready.update.version.clone()));
    }
    if DOWNLOADING_UPDATE.swap(true, Ordering::SeqCst) {
        return Ok(None);
    }
    let result = download_update(&app).await;
    DOWNLOADING_UPDATE.store(false, Ordering::SeqCst);
    if let Err(error) = &result {
        log_update_error("download", error);
    }
    result
}

async fn download_update(app: &AppHandle) -> Result<Option<String>, String> {
    let Some(update) = app
        .updater()
        .map_err(|error| error.to_string())?
        .check()
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    // download() checks the release signature before it returns the bytes.
    let bytes = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|error| error.to_string())?;
    // Kept on disk rather than in memory: Clovy may run for days before a restart.
    let dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join("pending-update");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&file)
        .and_then(|mut out| out.write_all(&bytes))
        .map_err(|e| e.to_string())?;
    let version = update.version.clone();
    *READY_UPDATE.lock().map_err(|e| e.to_string())? = Some(ReadyUpdate { update, file });
    Ok(Some(version))
}

/// Note an update problem in the Clovy log: nothing else shows it, since the
/// sidebar only offers updates that are ready.
fn log_update_error(what: &str, error: &str) {
    base::log::error("update", &format!("{what} failed: {error}"));
}

/// Install the waiting update, if any. True when one was installed.
fn install_ready_update() -> Result<bool, String> {
    let Some(ready) = READY_UPDATE.lock().map_err(|e| e.to_string())?.take() else {
        return Ok(false);
    };
    let bytes = std::fs::read(&ready.file).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&ready.file);
    ready.update.install(bytes).map_err(|e| e.to_string())?;
    Ok(true)
}

static QUITTING_TO_INSTALL: AtomicBool = AtomicBool::new(false);

/// Quitting with a downloaded update installs it, which takes a while for an
/// app this size. Keep the window up saying so, install, then quit for real.
/// False when there is nothing to install, so the quit goes ahead as usual.
fn quit_and_install(app: &AppHandle) -> bool {
    let ready = READY_UPDATE
        .lock()
        .map(|slot| slot.is_some())
        .unwrap_or(false);
    if !ready || QUITTING_TO_INSTALL.swap(true, Ordering::SeqCst) {
        return false;
    }
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.show();
        if let Some(version) = READY_UPDATE
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|ready| ready.update.version.clone()))
        {
            let _ = main.emit("update-installing", version);
        }
    }
    let app = app.clone();
    std::thread::spawn(move || {
        // Give the window a moment to show the message.
        std::thread::sleep(Duration::from_millis(400));
        // The core keeps running meanwhile: it serves the window, and the window
        // must keep showing the message. Moving the new app into place leaves
        // running files alone.
        if let Err(error) = install_ready_update() {
            log_update_error("install on quit", &error);
        }
        app.exit(0);
    });
    true
}

const QUIT_ITEM: &str = "clovy-quit";

/// The standard menu, except Quit is Clovy's own item. The built-in one tells
/// macOS to end the app at once, which leaves no time to show that a
/// downloaded update is being installed.
#[cfg(target_os = "macos")]
fn use_own_quit_item(app: &AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, MenuItemKind};
    let menu = Menu::default(app)?;
    if let Some(MenuItemKind::Submenu(app_menu)) = menu.items()?.into_iter().next() {
        let items = app_menu.items()?;
        if let Some(MenuItemKind::Predefined(last)) = items.last() {
            if last.text()?.starts_with("Quit") {
                app_menu.remove_at(items.len() - 1)?;
                let name = format!("Quit {}", app.package_info().name);
                app_menu.append(&MenuItem::with_id(
                    app,
                    QUIT_ITEM,
                    name,
                    true,
                    Some("CmdOrCtrl+Q"),
                )?)?;
            }
        }
    }
    app.set_menu(menu)?;
    Ok(())
}

/// Install the downloaded update and restart into it.
#[tauri::command]
fn restart_to_update(app: AppHandle) -> Result<(), String> {
    match install_ready_update() {
        Ok(true) => {}
        Ok(false) => return Err("No update is ready yet.".into()),
        Err(error) => {
            log_update_error("install", &error);
            return Err(error);
        }
    }
    app.restart()
}

#[tauri::command]
async fn open_dot_login(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Start Dot sign-in from Clovy Settings.".into());
    }
    if let Some(dialog) = app.get_webview_window("dot-login") {
        return dialog.set_focus().map_err(|error| error.to_string());
    }
    dot_request("start", "{}".into()).await?;
    let dialog = match WebviewWindowBuilder::new(
        &app,
        "dot-login",
        WebviewUrl::External(
            "https://chatgpt.com/auth/login"
                .parse()
                .expect("valid ChatGPT sign-in URL"),
        ),
    )
    .title("Sign in to ChatGPT")
    .inner_size(570.0, 740.0)
    .incognito(true)
    .initialization_script(include_str!("dot-login.js"))
    .build()
    {
        Ok(window) => window,
        Err(_) => {
            let _ = core_request("dot", "window/closed", "{}".into(), "Dot", "").await;
            return Err("Could not open the ChatGPT sign-in window.".to_string());
        }
    };
    // A window closed without finishing must not keep holding off the other
    // ways to link a Dot, so tell the core it is gone.
    dialog.on_window_event(|event| {
        if matches!(event, WindowEvent::Destroyed) {
            tauri::async_runtime::spawn(async {
                let _ = core_request("dot", "window/closed", "{}".into(), "Dot", "").await;
            });
        }
    });
    Ok(())
}

/// The JSON body of a core reply, for the web view. Never holds a token:
/// the Dot sign-in routes answer with emails, codes and states only.
fn reply_body(response: &str) -> String {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.trim().to_string())
        .filter(|body| !body.is_empty())
        .unwrap_or_else(|| "{}".into())
}

/// One Dot sign-in step (the account on this Mac or ChatGPT device sign-in),
/// asked from Settings in the main window only.
async fn dot_sign_in(window: &WebviewWindow, endpoint: &'static str) -> Result<String, String> {
    if window.label() != "main" {
        return Err("Start Dot sign-in from Clovy Settings.".into());
    }
    let reply = core_request(
        "dot",
        endpoint,
        "{}".into(),
        "Dot",
        "Could not link the Dot. Try again.",
    )
    .await?;
    Ok(reply_body(&reply))
}

#[tauri::command]
async fn dot_local_account(window: WebviewWindow) -> Result<String, String> {
    dot_sign_in(&window, "local").await
}

#[tauri::command]
async fn dot_import(window: WebviewWindow) -> Result<String, String> {
    dot_sign_in(&window, "import").await
}

#[tauri::command]
async fn dot_device_start(window: WebviewWindow) -> Result<String, String> {
    dot_sign_in(&window, "device/start").await
}

#[tauri::command]
async fn dot_device_status(window: WebviewWindow) -> Result<String, String> {
    dot_sign_in(&window, "device/status").await
}

#[tauri::command]
async fn dot_device_open(window: WebviewWindow) -> Result<String, String> {
    dot_sign_in(&window, "device/open").await
}

#[tauri::command]
async fn dot_device_cancel(window: WebviewWindow) -> Result<String, String> {
    dot_sign_in(&window, "device/cancel").await
}

#[tauri::command]
async fn finish_dot_login(window: WebviewWindow, request: Request<'_>) -> Result<(), String> {
    if window.label() != "dot-login"
        || window
            .url()
            .ok()
            .is_none_or(|url| url.scheme() != "https" || url.host_str() != Some("chatgpt.com"))
    {
        return Err("Finish sign-in in the ChatGPT window.".into());
    }
    let InvokeBody::Json(body) = request.body() else {
        return Err("ChatGPT did not return a complete sign-in.".into());
    };
    let payload = body.to_string();
    if payload.len() > 50000 {
        return Err("ChatGPT returned an unexpected sign-in response.".into());
    }
    dot_request("finish", payload).await?;
    // Back to Clovy, which checks its connections again as it comes forward.
    if let Some(main) = window.app_handle().get_webview_window("main") {
        let _ = main.set_focus();
    }
    let _ = window.close();
    Ok(())
}

const FO_LOGIN: &str = "fo-login";

/// A JSON string for `value`, quotes included.
fn json_string(value: &str) -> String {
    let mut out = String::from("\"");
    for next in value.chars() {
        match next {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            next if (next as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", next as u32)),
            next => out.push(next),
        }
    }
    out.push('"');
    out
}

/// Fo's sign-in page in its own window. Fo ends sign-in by sending the page
/// to `wajo://auth?code=…`; the window stops there and hands that address to
/// the core, which holds the matching verifier. Resolves once you are signed
/// in, or with the reason you are not (including closing the window).
#[tauri::command]
async fn open_fo_login(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Start Fo sign-in from Clovy Settings.".into());
    }
    if let Some(dialog) = app.get_webview_window(FO_LOGIN) {
        let _ = dialog.set_focus();
        return Err("Finish signing in to Fo in the open window.".into());
    }
    let reply = core_request(
        "fo",
        "start",
        "{}".into(),
        "Fo",
        "Fo sign-in could not start.",
    )
    .await?;
    let start = json_text(&reply, "url")
        .and_then(|address| Url::parse(&address).ok())
        .filter(|url| url.scheme() == "https" && url.host_str() == Some("login.wajo.ai"))
        .ok_or("Fo sign-in could not start.")?;
    let (sender, outcome) = std::sync::mpsc::channel::<Option<String>>();
    let finished = sender.clone();
    let popups = app.clone();
    let dialog = WebviewWindowBuilder::new(&app, FO_LOGIN, WebviewUrl::External(start))
        .title("Sign in to Fo")
        .inner_size(480.0, 720.0)
        .incognito(true)
        .on_navigation(move |url| {
            if url.scheme() != "wajo" {
                return true;
            }
            let _ = finished.send(Some(url.to_string()));
            false
        })
        .on_new_window(move |url, features| fo_login_popup(&popups, &url, features))
        .build()
        .map_err(|_| "Could not open the Fo sign-in window.".to_string())?;
    let leftovers = app.clone();
    dialog.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            let _ = sender.send(None);
        }
        if matches!(event, WindowEvent::Destroyed) {
            close_fo_login(&leftovers);
        }
    });
    let callback = tauri::async_runtime::spawn_blocking(move || outcome.recv().ok().flatten())
        .await
        .ok()
        .flatten();
    let Some(callback) = callback else {
        return Err("Fo sign-in was closed before it finished.".into());
    };
    let result = core_request(
        "fo",
        "finish",
        format!("{{\"callback\": {}}}", json_string(&callback)),
        "Fo",
        "Clovy could not finish Fo sign-in.",
    )
    .await
    .map(|_| ());
    close_fo_login(&app);
    let _ = window.set_focus();
    result
}

/// Every Fo sign-in window, Google's popup included. A finished popup asks to
/// close itself, which a Tauri window does not do, so Clovy closes them all.
fn close_fo_login(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if label.starts_with(FO_LOGIN) {
            let _ = window.close();
        }
    }
}

/// "Continue with Google" on Fo's sign-in page opens Google in a popup that
/// reports back to the page that opened it. The popup shares that page's web
/// view setup (the window features carry it), so it can.
fn fo_login_popup(
    app: &AppHandle,
    url: &Url,
    features: tauri::webview::NewWindowFeatures,
) -> NewWindowResponse<tauri::Wry> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    if !matches!(url.scheme(), "https" | "about") {
        return NewWindowResponse::Deny;
    }
    let label = format!(
        "{FO_LOGIN}-popup-{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let blank = "about:blank".parse().expect("valid blank page URL");
    match WebviewWindowBuilder::new(app, label, WebviewUrl::External(blank))
        .window_features(features)
        .title("Sign in to Fo")
        .build()
    {
        Ok(window) => NewWindowResponse::Create { window },
        Err(_) => NewWindowResponse::Deny,
    }
}

const SLACK_COMPOSER: &str = "slack-composer";

#[cfg(target_os = "macos")]
fn slack_webkit_user_agent() -> Option<String> {
    let version = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    if !version.status.success() {
        return None;
    }
    let mut numbers = std::str::from_utf8(&version.stdout).ok()?.trim().split('.');
    let major: u32 = numbers.next()?.parse().ok()?;
    let minor: u32 = numbers.next()?.parse().ok()?;
    (major >= 26).then(|| {
        format!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/{major}.{minor} Safari/605.1.15")
    })
}

fn slack_id(value: &str, prefix: char) -> bool {
    value.starts_with(prefix)
        && (2..=16).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

fn slack_thread_url(address: &str, channel: &str, root: &str) -> Option<Url> {
    let (seconds, micros) = root.split_once('.')?;
    if !slack_id(channel, 'D')
        || seconds.is_empty()
        || seconds.len() > 12
        || micros.len() != 6
        || !seconds
            .bytes()
            .chain(micros.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let url = Url::parse(address).ok()?;
    let query = format!("thread_ts={root}");
    if url.scheme() != "https"
        || !url.host_str()?.ends_with(".slack.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
        || url.path() != format!("/messages/{channel}/p{seconds}{micros}")
        || url.query() != Some(query.as_str())
    {
        return None;
    }
    Some(url)
}

#[tauri::command]
async fn open_slack_composer(
    app: AppHandle,
    window: WebviewWindow,
    request: Request<'_>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Open Slack from the Clovy inbox.".into());
    }
    let invalid = || "Clovy could not verify that Slack thread.".to_string();
    let InvokeBody::Json(body) = request.body() else {
        return Err(invalid());
    };
    let field = |key| {
        body.get(key)
            .and_then(|value| value.as_str())
            .ok_or_else(invalid)
    };
    let team = field("team")?;
    let channel = field("channel")?;
    let root = field("root")?;
    let url = slack_thread_url(field("url")?, channel, root).ok_or_else(invalid)?;
    if !slack_id(team, 'T') {
        return Err(invalid());
    }
    let text = body.get("text").filter(|value| !value.is_null());
    if text.is_some_and(|value| {
        value
            .as_str()
            .is_none_or(|text| text.trim().is_empty() || text.chars().count() > 10_000)
    }) {
        return Err("Enter a reply between 1 and 10,000 characters.".into());
    }
    if let Some(slack) = app.get_webview_window(SLACK_COMPOSER) {
        let _ = slack.set_focus();
        return if text.is_some() {
            Err("Finish or close the Slack window, then send again in Clovy.".into())
        } else {
            Ok(())
        };
    }
    let mut builder = WebviewWindowBuilder::new(&app, SLACK_COMPOSER, WebviewUrl::External(url))
        .title("Instinct · Slack")
        .inner_size(1040.0, 740.0);
    #[cfg(target_os = "macos")]
    {
        builder = builder.data_store_identifier(*b"ClovySlackData01");
        if let Some(user_agent) = slack_webkit_user_agent() {
            builder = builder.user_agent(&user_agent);
        }
    }
    if let Some(text) = text {
        let deadline = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_millis()
            + 35_000;
        let script = format!(
            "({})({{path:\"/client/{team}/{channel}\", item:\"{channel}-{root}-thread-list-Thread_input\", text:{text}, deadline:{deadline}}})",
            include_str!("slack-send.js"),
        );
        builder = builder.initialization_script(script);
    }
    builder
        .build()
        .map_err(|_| "Could not open the Slack window.".to_string())?;
    Ok(())
}

#[tauri::command]
async fn close_slack_composer(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Close Slack from the Clovy inbox.".into());
    }
    if let Some(slack) = app.get_webview_window(SLACK_COMPOSER) {
        slack
            .close()
            .map_err(|_| "Could not close the Slack window.".to_string())?;
    }
    let _ = window.set_focus();
    Ok(())
}

/// Triggers macOS native AVFoundation TCC microphone prompt from the host app process
/// so macOS shows the real "Clovy would like to access the microphone" dialog and
/// registers Clovy inside System Settings > Privacy & Security > Microphone.
#[tauri::command]
async fn request_microphone_access() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "AVFoundation", kind = "framework")]
        extern "C" {}

        use block2::RcBlock;
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, Bool};
        use objc2_foundation::ns_string;
        use std::sync::{Arc, Mutex};

        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        {
            let cls = AnyClass::get(c"AVCaptureDevice")
                .ok_or_else(|| "AVCaptureDevice class unavailable".to_string())?;
            let media_type = ns_string!("soun");
            // AVAuthorizationStatus: 0 = NotDetermined, 1 = Restricted, 2 = Denied, 3 = Authorized
            let status: isize =
                unsafe { msg_send![cls, authorizationStatusForMediaType: media_type] };
            if status == 3 {
                return Ok("authorized".to_string());
            }
            if status == 1 || status == 2 {
                return Ok("denied".to_string());
            }

            let tx = Arc::new(Mutex::new(Some(tx)));
            let block = RcBlock::new(move |granted: Bool| {
                if let Ok(mut guard) = tx.lock() {
                    if let Some(sender) = guard.take() {
                        let _ = sender.send(granted.as_bool());
                    }
                }
            });
            unsafe {
                let _: () = msg_send![
                    cls,
                    requestAccessForMediaType: media_type,
                    completionHandler: &*block
                ];
            }
        }
        let granted = tauri::async_runtime::spawn_blocking(move || {
            rx.recv_timeout(std::time::Duration::from_secs(60))
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false);
        return Ok(if granted { "authorized" } else { "denied" }.to_string());
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok("authorized".to_string())
    }
}

/// WKWebView hides `navigator.mediaDevices` unless the embedding app turns it
/// on, so Grok voice calls could never reach the microphone. Only the main
/// window gets it: it loads nothing but Clovy's own page on the loopback dev
/// server, and macOS still asks for microphone access the first time.
#[cfg(target_os = "macos")]
fn enable_media_capture(window: &WebviewWindow) {
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};

    let _ = window.with_webview(|webview| unsafe {
        let view = webview.inner() as *mut AnyObject;
        if view.is_null() {
            return;
        }
        let configuration: *mut AnyObject = msg_send![view, configuration];
        if configuration.is_null() {
            return;
        }
        let preferences: *mut AnyObject = msg_send![configuration, preferences];
        if preferences.is_null() {
            return;
        }
        let enable: bool =
            msg_send![preferences, respondsToSelector: sel!(_setMediaDevicesEnabled:)];
        if enable {
            let _: () = msg_send![preferences, _setMediaDevicesEnabled: true];
        }
        // The page is plain http on 127.0.0.1, which WebKit otherwise refuses
        // for capture even though it counts as a secure context.
        let relax: bool = msg_send![
            preferences,
            respondsToSelector: sel!(_setMediaCaptureRequiresSecureConnection:)
        ];
        if relax {
            let _: () = msg_send![preferences, _setMediaCaptureRequiresSecureConnection: false];
        }
    });
    // A page that loaded before the switch keeps its old navigator; reload it once.
    let _ = window
        .eval("if (!navigator.mediaDevices && location.protocol !== 'about:') location.reload();");
}

/// A link that asks for a new window (`target="_blank"`) opens in the default
/// browser. Without this the web view drops the click and nothing happens.
/// Only web and mail addresses leave the app; anything else is ignored.
fn open_outside(url: Url) -> NewWindowResponse<tauri::Wry> {
    if matches!(url.scheme(), "https" | "http" | "mailto") {
        #[cfg(target_os = "macos")]
        let opener = "/usr/bin/open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        let mut command = std::process::Command::new(opener);
        base::host::host_environment(&mut command);
        let _ = command.arg(url.as_str()).spawn();
    }
    NewWindowResponse::Deny
}

/// WebKitGTK settings Clovy sets before its first webview, unless the person set them.
///
/// Without a GPU (software GL, VMs without a virtual GPU) WebKitGTK's DMA-BUF renderer holds the first
/// paint for about four seconds; skipping it took a VM's first paint from 5.6 s to 1.2 s.
/// With a GPU the same switch costs far more: WebKitGTK stops compositing, so every
/// frame is painted on the CPU and typing lags (issue 41, Clovy 0.2.11). So the switch
/// is only set where there is no GPU to lose. Anyone who sets it themself keeps theirs.
#[cfg(any(target_os = "linux", test))]
fn webkit_settings(
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
    has_gpu: bool,
) -> Vec<(&'static str, &'static str)> {
    [("WEBKIT_DISABLE_DMABUF_RENDERER", "1")]
        .into_iter()
        .filter(|(name, _)| !has_gpu && get(name).is_none())
        .collect()
}

/// Whether `dri` (normally /dev/dri) holds a GPU render node this user can open, which
/// WebKitGTK's GPU renderer draws through. A display card alone, or a node outside the
/// user's reach (not in the render group), cannot render for it.
#[cfg(any(target_os = "linux", test))]
fn has_render_node(dri: &std::path::Path) -> bool {
    std::fs::read_dir(dri).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry.file_name().to_string_lossy().starts_with("renderD")
                && std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(entry.path())
                    .is_ok()
        })
    })
}

/// The settings [`webkit_settings`] picks for the machine at `dri`: the process's own
/// environment, and whether that machine has a GPU render node this user can open.
#[cfg(any(target_os = "linux", test))]
fn webkit_settings_for_dri(
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
    dri: &std::path::Path,
) -> Vec<(&'static str, &'static str)> {
    webkit_settings(get, has_render_node(dri))
}

fn main() {
    // Before any thread or webview starts: set_var is only sound while single-threaded.
    #[cfg(target_os = "linux")]
    for (name, value) in webkit_settings_for_dri(
        |name| std::env::var_os(name),
        std::path::Path::new("/dev/dri"),
    ) {
        std::env::set_var(name, value);
    }
    // The core's own log, which a bug report reads, and every panic in it.
    if let Some(log) = base::log::path() {
        base::log::init(log);
    }
    base::log::install_panic_hook();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .on_menu_event(|app, event| {
            // Menu bar and app menu Quit both land here (tray menu events are global).
            let quit = event.id() == QUIT_ITEM || event.id() == tray::QUIT_ITEM;
            if quit && !quit_and_install(app) {
                app.exit(0);
            }
        })
        .setup(|app| {
            let packaged_url = start_packaged_core(app.handle())?;
            if packaged_url.is_none() {
                start_dev_core()?;
            }
            #[cfg(target_os = "macos")]
            core::watch_messages();
            core::heartbeat(core::events().clone(), Duration::from_secs(10));
            // The main window is built here rather than from the config alone,
            // so it can hand outside links to the browser.
            let mut config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .cloned()
                .ok_or("The Clovy window is missing from the config")?;
            #[cfg(target_os = "linux")]
            let media_origin = packaged_url
                .clone()
                .or_else(|| app.config().build.dev_url.clone());
            if let Some(url) = packaged_url {
                config.url = WebviewUrl::External(url);
            }
            // WebKit suspends a hidden window's page after about five minutes,
            // which would stop sync while Clovy sits in the menu bar. Throttle
            // keeps it running with slowed timers; the core's tick drives sync.
            let window = WebviewWindowBuilder::from_config(app.handle(), &config)?
                .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Throttle)
                .on_new_window(|url, _| open_outside(url))
                .build()?;
            // Closing the window hides it: Clovy keeps running in the menu bar
            // and keeps your agents in sync. Quit (menu bar, app menu or Cmd+Q)
            // ends it, and installs a downloaded update on the way out.
            let hiding = window.clone();
            window.on_window_event(move |event| {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = hiding.hide();
                }
            });
            tray::install(app.handle())?;
            #[cfg(target_os = "macos")]
            use_own_quit_item(app.handle())?;
            #[cfg(target_os = "macos")]
            enable_media_capture(&window);
            #[cfg(target_os = "linux")]
            if let Some(origin) = media_origin {
                linux_media::install(&window, origin)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_dot_login,
            finish_dot_login,
            dot_local_account,
            dot_import,
            dot_device_start,
            dot_device_status,
            dot_device_open,
            dot_device_cancel,
            open_fo_login,
            open_slack_composer,
            close_slack_composer,
            request_microphone_access,
            prepare_update,
            restart_to_update,
            alerts::set_unread_count,
            alerts::notify_reply
        ])
        .build(tauri::generate_context!())
        .expect("Clovy desktop window should build");

    app.run(|handle, event| {
        match event {
            RunEvent::ExitRequested { api, .. } => {
                if quit_and_install(handle) {
                    api.prevent_exit();
                }
            }
            RunEvent::Exit => {
                // An update downloaded but not yet installed goes in on quit,
                // so the next launch is already the new version.
                if let Err(error) = install_ready_update() {
                    log_update_error("install on quit", &error);
                }
            }
            #[cfg(target_os = "macos")]
            RunEvent::Reopen {
                has_visible_windows: false,
                ..
            } => tray::show_main(handle),
            _ => {
                let _ = handle;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        error_text, has_render_node, json_string, json_text, packaged_dist, reply_body,
        webkit_settings, webkit_settings_for_dri,
    };

    #[test]
    fn linux_webviews_skip_the_gpu_buffer_renderer_only_without_a_gpu() {
        // No GPU: the GPU buffer renderer only stalls the first paint, so skip it.
        assert_eq!(
            webkit_settings(|_| None, false),
            vec![("WEBKIT_DISABLE_DMABUF_RENDERER", "1")]
        );
        // A GPU: keep WebKitGTK's own renderer, which composites on the GPU.
        assert!(webkit_settings(|_| None, true).is_empty());
        // The person's own choice wins either way.
        let chosen = |name: &str| (name == "WEBKIT_DISABLE_DMABUF_RENDERER").then(|| "0".into());
        assert!(webkit_settings(chosen, false).is_empty());
    }

    #[test]
    fn a_machine_with_an_openable_render_node_keeps_gpu_compositing() {
        // The policy main() applies, end to end: the /dev/dri contents decide
        // whether the DMABUF renderer (and with it GPU compositing) stays on.
        let dri =
            std::env::temp_dir().join(format!("clovy-dri-{}", crate::dot::accounts::random_hex(8)));
        std::fs::create_dir_all(&dri).unwrap();
        // No render node at all: skip the GPU buffer renderer.
        assert_eq!(
            webkit_settings_for_dri(|_| None, &dri),
            vec![("WEBKIT_DISABLE_DMABUF_RENDERER", "1")]
        );
        // An openable render node: keep WebKitGTK's own renderer, or typing
        // lags on every field (issue 41).
        std::fs::write(dri.join("renderD128"), b"").unwrap();
        assert!(webkit_settings_for_dri(|_| None, &dri).is_empty());
        // The person's own setting still wins where there is no GPU.
        let chosen = |name: &str| (name == "WEBKIT_DISABLE_DMABUF_RENDERER").then(|| "0".into());
        let empty = dri.join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(webkit_settings_for_dri(chosen, &empty).is_empty());
        std::fs::remove_dir_all(&dri).unwrap();
    }

    #[test]
    fn a_gpu_is_a_render_node_under_dri() {
        let dri =
            std::env::temp_dir().join(format!("clovy-dri-{}", crate::dot::accounts::random_hex(8)));
        assert!(!has_render_node(&dri), "no folder: no GPU");
        std::fs::create_dir_all(&dri).unwrap();
        std::fs::write(dri.join("card0"), b"").unwrap();
        assert!(
            !has_render_node(&dri),
            "a display card alone cannot render for WebKit"
        );
        let node = dri.join("renderD128");
        std::fs::write(&node, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Outside the render group: the node is listed but cannot be opened.
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert!(
                !has_render_node(&dri),
                "a node this user cannot open is no GPU"
            );
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(has_render_node(&dri));
        std::fs::remove_dir_all(&dri).unwrap();
    }

    #[test]
    fn a_packaged_app_needs_only_its_window_files() {
        let resources = std::env::temp_dir().join(format!(
            "clovy-resources-{}",
            crate::dot::accounts::random_hex(8)
        ));
        // No folder, or a file where the folder should be: not a packaged app.
        std::fs::create_dir_all(&resources).unwrap();
        assert_eq!(packaged_dist(&resources), None);
        std::fs::write(resources.join("dist"), b"").unwrap();
        assert_eq!(packaged_dist(&resources), None);
        std::fs::remove_file(resources.join("dist")).unwrap();
        // `dist` alone is enough: no Python service, no runtime beside it.
        std::fs::create_dir_all(resources.join("dist")).unwrap();
        std::fs::write(
            resources.join("dist").join("index.html"),
            b"<!doctype html>",
        )
        .unwrap();
        assert_eq!(packaged_dist(&resources), Some(resources.join("dist")));
        assert!(!resources.join("agent-hub").exists());
        assert!(!resources.join("runtime").exists());
        std::fs::remove_dir_all(&resources).unwrap();
    }

    #[test]
    fn reads_and_writes_the_strings_the_core_trades() {
        let reply = "\r\n\r\n{\"url\": \"https://login.wajo.ai/?return_to=wajo%3A%2F%2Fauth\"}";
        assert_eq!(
            json_text(reply, "url").as_deref(),
            Some("https://login.wajo.ai/?return_to=wajo%3A%2F%2Fauth")
        );
        let long_url = format!(
            "https://login.wajo.ai/?return_to=wajo%3A%2F%2Fauth&state={}",
            "a".repeat(380)
        );
        let compact = format!("\r\n\r\n{{\"url\":\"{long_url}\"}}");
        assert_eq!(
            json_text(&compact, "url").as_deref(),
            Some(long_url.as_str())
        );
        assert_eq!(
            json_string("wajo://auth?code=a\"b\\c\n"),
            "\"wajo://auth?code=a\\\"b\\\\c\\u000a\""
        );
    }

    #[test]
    fn reads_the_reason_the_core_gives() {
        let reply = "Content-Type: application/json\r\nContent-Length: 99\r\n\r\n{\"error\": \"No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then \\\"connect\\\" again.\"}";
        assert_eq!(
            error_text(reply).as_deref(),
            Some("No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then \"connect\" again.")
        );
        let curly = "\r\n\r\n{\"error\": \"Could not connect to Dot\\u2019s cloud browser.\"}";
        assert_eq!(
            error_text(curly).as_deref(),
            Some("Could not connect to Dot\u{2019}s cloud browser.")
        );
        assert_eq!(error_text("\r\n\r\n{\"ok\": true}"), None);
        assert_eq!(error_text("\r\n\r\n{\"error\": \"   \"}"), None);
        assert_eq!(error_text("no body"), None);
    }

    #[test]
    fn hands_the_web_view_only_the_cores_json() {
        let reply = "Content-Type: application/json\r\nContent-Length: 40\r\n\r\n{\"email\": \"me@example.com\", \"linked\": false}";
        assert_eq!(
            reply_body(reply),
            "{\"email\": \"me@example.com\", \"linked\": false}"
        );
        assert_eq!(reply_body("no body"), "{}");
    }
}
