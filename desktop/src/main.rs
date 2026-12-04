use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::ipc::{InvokeBody, Request};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

async fn dot_request(endpoint: &'static str, body: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let key = std::env::var("MOSS_DOT_NATIVE_KEY")
            .ok()
            .filter(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("The local Dot service is unavailable.")?;
        let address = SocketAddr::from(([127, 0, 0, 1], 4391));
        let mut socket = TcpStream::connect_timeout(&address, Duration::from_secs(3))
            .map_err(|_| "The local Dot service is unavailable.")?;
        socket
            .set_read_timeout(Some(Duration::from_secs(60)))
            .and_then(|_| socket.set_write_timeout(Some(Duration::from_secs(5))))
            .map_err(|_| "Could not reach the local Dot service.")?;
        write!(
            socket,
            "POST /api/dot/native/{endpoint} HTTP/1.1\r\nHost: 127.0.0.1:4391\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Mossline-Native: {key}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .map_err(|_| "Could not reach the local Dot service.")?;
        let mut reader = BufReader::new(socket);
        let mut status = String::new();
        reader
            .read_line(&mut status)
            .map_err(|_| "The local Dot service did not respond.")?;
        if status.split_whitespace().nth(1) == Some("200") {
            return Ok(());
        }
        // Agent Hub says why in its JSON reply, in words meant for the person.
        let mut rest = String::new();
        let _ = reader.take(16384).read_to_string(&mut rest);
        Err(error_text(&rest)
            .unwrap_or_else(|| "The local Dots bridge could not finish this sign-in step.".into()))
    })
    .await
    .map_err(|_| "The local Dot service is unavailable.".to_string())?
}

/// The `error` text of an Agent Hub JSON reply, from its headers and body.
fn error_text(response: &str) -> Option<String> {
    let body = response.split_once("\r\n\r\n")?.1;
    let start = body.find("\"error\": \"")? + "\"error\": \"".len();
    let mut text = String::new();
    let mut chars = body[start..].chars();
    while let Some(next) = chars.next() {
        match next {
            '"' => {
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                return (!text.is_empty()).then(|| text.chars().take(300).collect());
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

#[tauri::command]
async fn open_dot_login(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Start Dot sign-in from Clovy Settings.".into());
    }
    if let Some(dialog) = app.get_webview_window("dot-login") {
        return dialog.set_focus().map_err(|error| error.to_string());
    }
    dot_request("start", "{}".into()).await?;
    WebviewWindowBuilder::new(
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
    .map_err(|_| "Could not open the ChatGPT sign-in window.".to_string())?;
    Ok(())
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
        let _ = std::process::Command::new("/usr/bin/open").arg(url.as_str()).spawn();
    }
    NewWindowResponse::Deny
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            // The main window is built here rather than from the config alone,
            // so it can hand outside links to the browser.
            let config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .cloned()
                .ok_or("The Clovy window is missing from the config")?;
            let window = WebviewWindowBuilder::from_config(app.handle(), &config)?
                .on_new_window(|url, _| open_outside(url))
                .build()?;
            #[cfg(target_os = "macos")]
            enable_media_capture(&window);
            #[cfg(not(target_os = "macos"))]
            let _ = window;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_dot_login,
            finish_dot_login,
            open_slack_composer,
            close_slack_composer
        ])
        .run(tauri::generate_context!())
        .expect("Clovy desktop window should open");
}

#[cfg(test)]
mod tests {
    use super::error_text;

    #[test]
    fn reads_the_reason_agent_hub_gives() {
        let reply = "Content-Type: application/json\r\nContent-Length: 99\r\n\r\n{\"error\": \"No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then \\\"connect\\\" again.\"}";
        assert_eq!(
            error_text(reply).as_deref(),
            Some("No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then \"connect\" again.")
        );
        let curly = "\r\n\r\n{\"error\": \"Could not connect to Dot\\u2019s cloud browser.\"}";
        assert_eq!(error_text(curly).as_deref(), Some("Could not connect to Dot\u{2019}s cloud browser."));
        assert_eq!(error_text("\r\n\r\n{\"ok\": true}"), None);
        assert_eq!(error_text("\r\n\r\n{\"error\": \"   \"}"), None);
        assert_eq!(error_text("no body"), None);
    }
}
