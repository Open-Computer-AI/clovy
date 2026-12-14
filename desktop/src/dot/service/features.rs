//! Dot's features beyond the chat: its cloud browser, voice calls, working status, the
//! inspector, pausing, its name and character, its pictures, and speech to text.
//!
//! Ports `DotChatGPT.{activity, computer, browser_session, environment_status, inspector,
//! set_paused, voice, profile, character_manifest, look, picture, transcribe}` from
//! the removed `agent-hub/dot_chatgpt.py` together with the `DotConversation` wrappers in
//! the removed `agent-hub/dot_matrix.py` that turn their failures into the texts the window shows.

use super::*;
use crate::dot::accounts::escape;
use crate::dot::characters::Catalog;
use crate::dot::chatgpt::{call_id, Multipart, MAX_SDP};
use crate::dot::picture;
use base64::Engine;
use reqwest::Method;

/// How often Dot's name and picture are read again from ChatGPT while the window asks.
pub(super) const LOOK_REFRESH: Duration = Duration::from_secs(20);
const PROFILE_FRESH: Duration = Duration::from_secs(120);
const KEPT_CHARACTERS: &str = "clovy-kept-characters.json";

const AVATARS: [&str; 12] = [
    "sunglasses",
    "bow-tie",
    "balancing-ball",
    "cowboy",
    "beanie",
    "mustache",
    "pirate",
    "feather",
    "monocle",
    "party-hat",
    "bowler",
    "headphones",
];
const RENDERED: &str = "rendered-interactive";
const NAME_LIMIT: usize = 40;
const RESOURCE_BUNDLE: &str = "b0c8e5cd46036005caeb910fb296863b7f9d79761438d95e0828e06522dcc614";
const APPEARANCE_LIMIT: usize = 16 << 10;

pub const CONNECT_BROWSER: &str = "Connect your Dot to open its cloud browser.";
pub const BROWSER_OFFER: &str = "A browser video offer is required.";
pub const BROWSER_FAILED: &str = "Could not connect to Dot\u{2019}s cloud browser.";
pub const DOT_SWITCHED: &str = "The linked Dot changed.";
pub const BAD_VIDEO: &str = "Dot returned an invalid video answer.";
pub const CONNECT_CALL: &str = "Connect your Dot to call it.";
pub const CALL_OFFER: &str = "A microphone offer is required to call Dot.";
pub const BAD_CALL: &str = "That Dot call is not valid.";
pub const CALL_ACTION: &str = "That Dot call action is not supported.";
pub const CALL_FAILED: &str = "Could not connect the call to Dot.";
pub const BAD_CALL_ANSWER: &str = "Dot returned an invalid call answer.";
pub const CONNECT_PAUSE: &str = "Connect Dot before pausing or resuming it.";
pub const PAUSE_FAILED: &str = "Could not update Dot pause state.";
pub const CONNECT_EDIT: &str = "Connect your Dot to edit it.";
pub const NAME_OR_CHARACTER: &str = "Send a name or a character.";
pub const KEPT_GONE: &str = "Your own character is no longer available.";
pub const NO_PRESET: &str = "That character is not available in your ChatGPT app.";
pub const CANNOT_KEEP: &str =
    "Clovy can't keep a copy of this character to switch back to, so change it in the ChatGPT app.";
pub const BAD_PROFILE: &str = "ChatGPT returned an unexpected Dot profile.";
pub const PROFILE_FAILED: &str = "Could not reach ChatGPT to update Dot.";
pub const NEEDS_ACCOUNT: &str = "ChatGPT transcription requires a signed-in Dot account.";
pub const NOT_TRANSCRIBED: &str = "ChatGPT could not transcribe that audio.";

/// What the core read of each route's Dot besides its room.
#[derive(Default)]
pub(super) struct Looks {
    /// Route to (login, room, appearance): the character ChatGPT draws, once read.
    appearance: HashMap<String, (String, String, Option<Value>)>,
    fetching: HashSet<String>,
    /// Route to (login, room, when, `project_profile`).
    profile: HashMap<String, (String, String, Instant, Value)>,
    /// Route to (avatar id, type, bytes) of the last picture downloaded.
    picture: HashMap<String, (String, &'static str, Vec<u8>)>,
}

/// An edit made by Clovy: a new name and/or a character with its picture.
struct Edit {
    name: Option<String>,
    character: Option<(Value, Vec<u8>, String)>,
}

/// Why a profile call failed, before it is put in words.
enum Stage {
    Invalid(String),
    Call(Error),
}

impl From<Error> for Stage {
    fn from(error: Error) -> Self {
        Stage::Call(error)
    }
}

fn deadline_passed() -> Error {
    Error::Failed("context deadline exceeded".into())
}

async fn within<T>(
    deadline: Instant,
    work: impl std::future::Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::time::timeout_at(deadline, work)
        .await
        .unwrap_or_else(|_| Err(deadline_passed()))
}

/// Python truthiness.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_none_or(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// The first truthy value of `keys`, or None.
fn first<'a>(item: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|key| item.get(*key))
        .find(|value| truthy(Some(value)))
}

/// `str(value)` for what ChatGPT sends: text as it is, anything else as JSON.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn is_int(value: Option<&Value>) -> bool {
    value.is_some_and(|v| v.is_i64() || v.is_u64())
}

/// `' '.join(fields(text))` with `SANITIZE` applied and cut to 120 characters.
fn sanitize(text: &str) -> String {
    text.split(|c| history::GO_WS.contains(c))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " _.,:;()/-".contains(*c))
        .take(120)
        .collect()
}

/// `voice_error`: the bridge's text for a failed call step.
fn voice_error(error: &Error, action: &str) -> String {
    if let Error::Upstream { status, detail } = error {
        let detail = sanitize(detail);
        return if detail.is_empty() {
            format!("ChatGPT rejected the Dot voice {action} request (HTTP {status})")
        } else {
            format!("ChatGPT rejected the Dot voice {action} request (HTTP {status}: {detail})")
        };
    }
    let detail = sanitize(&error.to_string());
    if detail.is_empty() {
        "ChatGPT could not complete the Dot voice request".into()
    } else {
        format!("ChatGPT could not complete the Dot voice {action} request ({detail})")
    }
}

/// `DotConversation.voice`'s reading of that text: ChatGPT's reason when it gave one.
fn call_problem(text: &str) -> String {
    let detail: String = text.chars().take(240).collect();
    let detail = detail.trim();
    let inner = [
        "ChatGPT rejected the Dot voice ",
        "ChatGPT could not complete the Dot voice ",
    ]
    .iter()
    .find_map(|start| detail.strip_prefix(start))
    .and_then(|rest| {
        let (action, rest) = rest.split_once(' ')?;
        let word = !action.is_empty() && action.chars().all(|c| c.is_alphanumeric() || c == '_');
        let inner = rest.strip_prefix("request (")?.strip_suffix(')')?;
        let count = inner.chars().count();
        (word && (1..=160).contains(&count) && !inner.contains(')')).then_some(inner)
    });
    match inner {
        Some(inner) => format!("ChatGPT could not connect the call ({inner})."),
        None => CALL_FAILED.into(),
    }
}

/// `clean_name`: trimmed, inner spaces collapsed, 1 to 40 characters, no control characters.
fn clean_name(name: &str) -> Option<String> {
    let name = name
        .split(|c| history::GO_WS.contains(c))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let count = name.chars().count();
    if count == 0 || count > NAME_LIMIT {
        return None;
    }
    if name
        .chars()
        .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
    {
        return None;
    }
    Some(name)
}

fn bundle_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `appearance_character`: checks a character's appearance; the preset it names, or "".
fn appearance_character(appearance: &Value) -> Result<String, String> {
    let unknown = || "Unknown character".to_string();
    let Some(fields) = appearance.as_object() else {
        return Err(unknown());
    };
    let size = appearance.to_string().len();
    let version = fields.get("schemaVersion");
    let version_ok = version.is_some_and(|v| v.as_f64().is_some_and(|v| (1.0..=9.0).contains(&v)));
    let shape_ok = fields
        .get("shape")
        .and_then(Value::as_str)
        .is_some_and(|shape| !shape.is_empty());
    if !(2..=APPEARANCE_LIMIT).contains(&size) || !version_ok || !shape_ok {
        return Err(unknown());
    }
    let mut found = Vec::new();
    for key in ["hereCharacter", "sourceCharacter"] {
        match fields.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::Object(value)) => match value.get("id") {
                None | Some(Value::Null) => found.push(String::new()),
                Some(Value::String(id)) => found.push(id.clone()),
                Some(_) => return Err(unknown()),
            },
            Some(_) => return Err(unknown()),
        }
    }
    Ok(found.into_iter().next().unwrap_or_default())
}

/// `manifest_appearance`: the appearance and resource bundle of a saved character.
fn manifest_appearance(manifest: Option<&Value>) -> (Option<Value>, String) {
    let Some(fields) = manifest.and_then(Value::as_object) else {
        return (None, String::new());
    };
    if manifest.map_or(0, |m| m.to_string().len()) > 64 << 10 {
        return (None, String::new());
    }
    let appearance = fields.get("appearance").filter(|a| a.is_object());
    let bundle = fields.get("resource_bundle_id");
    let Some(appearance) = appearance else {
        return (None, String::new());
    };
    let bundle = match bundle {
        None | Some(Value::Null) => "",
        Some(Value::String(bundle)) => bundle.as_str(),
        Some(_) => return (None, String::new()),
    };
    let bundle = if bundle_id(bundle) { bundle } else { "" };
    (Some(appearance.clone()), bundle.to_string())
}

/// `project_profile`: what Clovy keeps of `GET /tbo/<dot>`.
fn project_profile(current: &Value) -> Value {
    let rendered = current.get("avatar_type").and_then(Value::as_str) == Some(RENDERED);
    let mut out = Map::new();
    out.insert(
        "name".into(),
        json!(current
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or("")),
    );
    if let Some(avatar) = current
        .get("avatar")
        .and_then(Value::as_str)
        .filter(|a| AVATARS.contains(a))
    {
        out.insert("avatar".into(), json!(avatar));
    }
    out.insert("avatars".into(), json!(AVATARS));
    out.insert("rendered".into(), json!(rendered));
    let mut restorable = false;
    if rendered {
        let (appearance, bundle) = manifest_appearance(current.get("avatar_manifest"));
        if let Some(appearance) = appearance {
            if let Ok(character) = appearance_character(&appearance) {
                restorable = true;
                if !character.is_empty() {
                    out.insert("character".into(), json!(character));
                }
            }
            out.insert("appearance".into(), appearance);
        }
        if !bundle.is_empty() {
            out.insert("bundle".into(), json!(bundle));
        }
    }
    out.insert("restorable".into(), json!(restorable));
    Value::Object(out)
}

/// `profile_change`: the PATCH to send for an edit and, for a new character, its appearance.
fn profile_change(
    edit: &Edit,
    current: &Value,
) -> Result<(Map<String, Value>, Option<Value>), String> {
    let mut change = Map::new();
    if let Some(name) = &edit.name {
        let clean = clean_name(name).ok_or("Use a name of 1 to 40 characters")?;
        if current.get("display_name").and_then(Value::as_str) != Some(clean.as_str()) {
            change.insert("display_name".into(), json!(clean));
        }
    }
    let Some((appearance, picture, bundle)) = &edit.character else {
        return Ok((change, None));
    };
    appearance_character(appearance)?;
    if !bundle.is_empty() && !bundle_id(bundle) {
        return Err("Unknown character".into());
    }
    picture::check_snapshot(picture).map_err(String::from)?;
    if current.get("avatar_type").and_then(Value::as_str) == Some(RENDERED) {
        let (wearing, _) = manifest_appearance(current.get("avatar_manifest"));
        if wearing.as_ref() == Some(appearance) {
            return Ok((change, None));
        }
    }
    Ok((change, Some(appearance.clone())))
}

/// `own_character`: the Dot wears a character of the person's own, not a preset as ChatGPT
/// ships it (a preset with a changed color counts as their own).
fn own_character(profile: &Value, presets: &Map<String, Value>) -> bool {
    if profile.get("rendered") != Some(&Value::Bool(true)) {
        return false;
    }
    let preset = profile
        .get("character")
        .and_then(Value::as_str)
        .and_then(|id| presets.get(id));
    preset.is_none_or(|preset| Some(preset) != profile.get("appearance"))
}

/// `browser_offer`: a browser offer with an inactive microphone and receive-only video.
pub fn browser_offer(offer: &str) -> bool {
    if offer.len() > MAX_SDP || !offer.starts_with("v=0\r\n") {
        return false;
    }
    let (mut section, mut audio, mut video) = ("", "", "");
    for line in offer.split("\r\n") {
        if let Some(media) = line.strip_prefix("m=") {
            section = media.split(' ').next().unwrap_or("");
        }
        if line == "a=sendonly" || line == "a=sendrecv" {
            return false;
        }
        if line == "a=recvonly" || line == "a=inactive" {
            match section {
                "audio" => audio = line,
                "video" => video = line,
                _ => {}
            }
        }
    }
    audio == "a=inactive" && video == "a=recvonly"
}

/// `voice_offer`: exactly one two-way audio track plus an optional data channel.
pub fn voice_offer(offer: &str) -> bool {
    if offer.len() > MAX_SDP || !offer.starts_with("v=0\r\n") {
        return false;
    }
    let (mut section, mut session, mut audio, mut count) =
        (String::new(), "sendrecv".to_string(), String::new(), 0);
    for line in offer.split("\r\n") {
        if let Some(media) = line.strip_prefix("m=") {
            let parts: Vec<&str> = media
                .split(|c| history::GO_WS.contains(c))
                .filter(|part| !part.is_empty())
                .collect();
            if parts.len() < 4 {
                return false;
            }
            section = parts[0].into();
            if section == "audio" {
                count += 1;
                if parts[1] == "0" {
                    return false;
                }
                audio = session.clone();
            } else if section != "application" {
                return false;
            }
        }
        if matches!(
            line,
            "a=sendrecv" | "a=sendonly" | "a=recvonly" | "a=inactive"
        ) {
            if section.is_empty() {
                session = line[2..].into();
            } else if section == "audio" {
                audio = line[2..].into();
            }
        }
    }
    count == 1 && audio == "sendrecv"
}

/// `avatar_id`: what identifies Dot's picture (the bridge's `RoomMember.AvatarID`).
pub(super) fn avatar_id(member: &Value) -> String {
    if let Some(file) = member.get("avatar_file_id").filter(|v| truthy(Some(v))) {
        return text_of(file);
    }
    let Some(url) = member.get("avatar_url").and_then(Value::as_str) else {
        return String::new();
    };
    let (rest, _) = url.split_once('#').unwrap_or((url, ""));
    let Some((scheme, after)) = rest.split_once("://") else {
        return rest.to_string();
    };
    let (before_query, query) = after.split_once('?').unwrap_or((after, ""));
    let netloc = before_query.split('/').next().unwrap_or("");
    let host = netloc
        .rsplit_once('@')
        .map_or(netloc, |(_, host)| host)
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let query = if host.ends_with(".oaiusercontent.com") {
        String::new()
    } else if host == "chatgpt.com" {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
            .filter(|(key, value)| *key == "id" && !value.is_empty())
            .map(|(_, value)| format!("id={value}"))
            .collect::<Vec<_>>()
            .join("&")
    } else {
        query.to_string()
    };
    if query.is_empty() {
        format!("{scheme}://{before_query}")
    } else {
        format!("{scheme}://{before_query}?{query}")
    }
}

fn kept_entry(entry: Option<&Value>) -> Option<&Map<String, Value>> {
    entry
        .and_then(Value::as_object)
        .filter(|entry| entry.get("appearance").is_some_and(Value::is_object))
}

impl Service {
    fn kept_path(&self) -> PathBuf {
        self.config.dir.join(KEPT_CHARACTERS)
    }

    fn kept_all(&self) -> Map<String, Value> {
        std::fs::read(self.kept_path())
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|kept| match kept {
                Value::Object(kept) => Some(kept),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// `kept_character`: the person's own character Clovy kept for this Dot.
    fn kept_character(&self, key: &str) -> Option<Map<String, Value>> {
        let _held = lock(&self.kept_lock);
        kept_entry(self.kept_all().get(key)).cloned()
    }

    /// Where a route's Dot is: its login and saved room key, without asking ChatGPT.
    fn place(&self, route: &str) -> Option<(String, String)> {
        let state = lock(&self.state);
        let conv = state.convs.get(route)?;
        Some((conv.login.clone(), conv.room.clone()?))
    }

    /// Whether a route has a Dot the features can use (`computer_available`): a room whose
    /// saved state names the Dot's profile.
    fn has_dot(&self, route: &str) -> bool {
        let state = lock(&self.state);
        state.convs.get(route).is_some_and(|conv| {
            conv.room.is_some()
                && conv
                    .saved
                    .pointer("/profile/id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.is_empty())
        })
    }

    /// The checked room of a Dot the features can use; `connect` when there is none,
    /// `failure` when ChatGPT did not confirm it.
    async fn dot_room(
        &self,
        route: &str,
        connect: &str,
        failure: &str,
    ) -> Result<(String, String, Room), DotError> {
        let place = self.place(route).filter(|_| self.has_dot(route));
        let Some((_, key)) = place else {
            return Err(refuse(connect));
        };
        let (login, room) = self
            .ready(route, failure)
            .await
            .map_err(|_| refuse(failure))?;
        if room.dot.is_empty() {
            return Err(refuse(connect));
        }
        Ok((login, key, room))
    }

    fn still(&self, route: &str, login: &str, key: &str) -> bool {
        self.place(route)
            .is_some_and(|(now, room)| now == login && room == key)
    }

    /// The key Clovy keeps a route's own character under: Agent Hub's, sha256 of
    /// `<login>\0<Matrix room>` (the ChatGPT room when the bridge never showed it).
    fn kept_key(&self, route: &str) -> Option<String> {
        lock(&self.state).convs.get(route).and_then(archive_key)
    }

    /// The key of a route's avatar URL: sha256 of `<room>\0<avatar id>`.
    pub(super) fn avatar_key(conv: &Conv, room: &Room) -> Option<String> {
        if room.avatar_url.is_empty() || room.avatar_id.is_empty() {
            return None;
        }
        let view = conv
            .saved
            .get("matrix_room")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .or(conv.room.as_deref())?;
        Some(sha256_hex(&format!("{view}\0{}", room.avatar_id)))
    }

    /// The appearance read for `route`, when it is still this login's and room's.
    pub(super) fn appearance_of(&self, route: &str, conv: &Conv) -> Option<Option<Value>> {
        let looks = lock(&self.looks);
        let (login, room, appearance) = looks.appearance.get(route)?;
        (Some(login) == Some(&conv.login) && Some(room) == conv.room.as_ref())
            .then(|| appearance.clone())
    }

    /// What `statuses` starts in the background: a fresh look at Dot's name and picture
    /// every 20 seconds, and its character once. Called with the state lock held.
    pub(super) fn looks_due(&self, state: &State) -> (Vec<String>, Vec<String>) {
        let mut look = Vec::new();
        let mut appearance = Vec::new();
        for (route, conv) in &state.convs {
            let Some(good) = &conv.good else {
                continue;
            };
            if good.dot.is_empty() {
                continue;
            }
            if !conv.checking
                && matches!(conv.check, Some(Check::Ok))
                && conv
                    .checked_at
                    .is_none_or(|at| at.elapsed() >= LOOK_REFRESH)
            {
                look.push(route.clone());
            }
            let fetching = lock(&self.looks).fetching.contains(route);
            if !fetching && self.appearance_of(route, conv).is_none() {
                appearance.push(route.clone());
            }
        }
        (look, appearance)
    }

    pub(super) fn start_looks(&self, look: Vec<String>, appearance: Vec<String>) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        for route in look {
            let me = me.clone();
            tokio::spawn(async move { me.verify(&route).await });
        }
        for route in appearance {
            lock(&self.looks).fetching.insert(route.clone());
            let me = me.clone();
            tokio::spawn(async move { me.fetch_appearance(&route).await });
        }
    }

    /// `_fetch_appearance`: reads the character ChatGPT draws for this Dot.
    async fn fetch_appearance(&self, route: &str) {
        let found = {
            let state = lock(&self.state);
            state
                .convs
                .get(route)
                .and_then(|conv| Some((conv.login.clone(), conv.room.clone()?, conv.good.clone()?)))
        };
        let mut appearance = None;
        let mut profile = None;
        if let Some((login, _, room)) = &found {
            if let Ok(result) = self.provision_profile(route, login, room, None).await {
                appearance = result.get("appearance").filter(|a| a.is_object()).cloned();
                profile = Some(result);
            }
        }
        // Ask `still` (which takes the state lock) before taking the looks lock:
        // elsewhere state is locked first, so holding looks here while taking state
        // could deadlock.
        let current = found.filter(|(login, key, _)| self.still(route, login, key));
        let mut looks = lock(&self.looks);
        looks.fetching.remove(route);
        if let Some((login, key, _)) = current {
            {
                looks
                    .appearance
                    .insert(route.into(), (login.clone(), key.clone(), appearance));
                if let Some(profile) = profile {
                    looks
                        .profile
                        .insert(route.into(), (login, key, Instant::now(), profile));
                }
            }
        }
    }

    /// `stale_look`: read Dot's name and picture again soon, after Clovy changed them.
    fn stale_look(&self, route: &str) {
        let mut state = lock(&self.state);
        if let Some(conv) = state.convs.get_mut(route) {
            conv.checked_at = Instant::now().checked_sub(LOOK_REFRESH).or(conv.checked_at);
        }
    }

    /// Forgets what the core read of a route's Dot (after a new sign-in or removal).
    pub(super) fn forget_looks(&self, route: &str) {
        let mut looks = lock(&self.looks);
        looks.appearance.remove(route);
        looks.profile.remove(route);
        looks.picture.remove(route);
    }

    // Working status, inspector, waking, pausing.

    /// `GET /api/<route>/working-status`: Dot's header status; `{}` on any failure.
    pub async fn working_status(&self, route: &str) -> Value {
        let Ok((login, _, room)) = self.dot_room(route, "", "").await else {
            return json!({});
        };
        let path = format!("/tbo/{}/activity/header", escape(&room.dot));
        let deadline = Instant::now() + Duration::from_secs(8);
        let client = self.client(&login);
        let Ok(Value::Object(activity)) =
            within(deadline, client.call(Method::GET, &path, None)).await
        else {
            return json!({});
        };
        let mut out = Map::new();
        for (from, to) in [("text", "text"), ("short_text", "shortText")] {
            if let Some(text) = activity
                .get(from)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                out.insert(to.into(), json!(text));
            }
        }
        if activity.get("should_shimmer_dot_name") == Some(&Value::Bool(true)) {
            out.insert("shimmer".into(), json!(true));
        }
        let revision = activity.get("revision").filter(|v| is_int(Some(v)));
        out.insert("revision".into(), revision.cloned().unwrap_or(json!(0)));
        Value::Object(out)
    }

    /// `GET /api/<route>/inspector`.
    pub async fn inspector(&self, route: &str) -> Value {
        let empty = |status: &str| {
            json!({"computerStatus": status, "activityItems": [], "paused": false,
                   "devices": [], "profile": {}})
        };
        if !self.has_dot(route) {
            return empty("unavailable");
        }
        let Ok((login, _, room)) = self.dot_room(route, "", "").await else {
            return empty("unknown");
        };
        let client = self.client(&login);
        let deadline = Instant::now() + Duration::from_secs(12);
        let dot = escape(&room.dot);
        let get = |path: String| {
            let client = &client;
            async move { within(deadline, client.call(Method::GET, &path, None)).await }
        };
        let status = match get(format!("/tbo/{dot}/environment/status")).await {
            Ok(Value::Object(env)) => env
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            _ => "unknown".into(),
        };
        let tbo = match get(format!("/tbo/{dot}")).await {
            Ok(Value::Object(tbo)) => tbo,
            _ => Map::new(),
        };
        let mut items: Vec<Value> = Vec::new();
        for path in [format!("/tbo/{dot}/activity"), format!("/tbo/{dot}/tasks")] {
            let Ok(found) = get(path).await else {
                continue;
            };
            let rows = match &found {
                Value::Array(rows) => Some(rows.clone()),
                Value::Object(found) => ["items", "activities", "tasks", "runs", "events"]
                    .iter()
                    .find_map(|key| found.get(*key).and_then(Value::as_array).cloned()),
                _ => None,
            };
            let Some(rows) = rows.filter(|rows| !rows.is_empty()) else {
                continue;
            };
            for item in rows.iter().take(25).filter_map(Value::as_object) {
                let field = |keys: &[&str], default: &str| {
                    first(item, keys).map_or_else(|| default.to_string(), text_of)
                };
                let at = first(item, &["updated_at", "created_at"])
                    .cloned()
                    .unwrap_or(json!(""));
                items.push(json!({
                    "id": field(&["id", "task_id"], &items.len().to_string()),
                    "title": field(&["title", "name", "summary"], "Task"),
                    "status": field(&["status", "state"], "Completed"),
                    "detail": field(&["detail", "description", "subtitle"], ""),
                    "at": at,
                }));
            }
            break;
        }
        let mut devices: Vec<Value> = Vec::new();
        if let Some(listed) = tbo.get("devices").and_then(Value::as_array) {
            for device in listed.iter().take(10).filter_map(Value::as_object) {
                let status = match first(device, &["status"]) {
                    Some(status) => text_of(status),
                    None if truthy(device.get("connected")) => "Connected".into(),
                    None => "No access".into(),
                };
                devices.push(json!({
                    "id": first(device, &["id"]).map_or_else(|| devices.len().to_string(), text_of),
                    "name": first(device, &["name", "hostname"]).map_or_else(|| "Device".into(), text_of),
                    "status": status,
                }));
            }
        }
        let name = first(&tbo, &["name"]).cloned().unwrap_or_else(|| {
            if room.name.is_empty() {
                json!("Dot")
            } else {
                json!(room.name)
            }
        });
        let instructions = first(&tbo, &["instructions", "system_prompt"])
            .cloned()
            .unwrap_or(json!(""));
        json!({
            "computerStatus": status,
            "paused": truthy(tbo.get("paused")) || truthy(tbo.get("is_paused")),
            "activityItems": items,
            "devices": devices,
            "profile": {"name": name, "instructions": instructions},
        })
    }

    /// `POST /api/<route>/computer/wake`: the cloud browser's status, waking it when off.
    pub async fn wake(&self, route: &str) -> Value {
        if !self.has_dot(route) {
            return json!({"status": "unavailable"});
        }
        let Ok((login, _, room)) = self.dot_room(route, "", "").await else {
            return json!({"status": "unknown"});
        };
        let client = self.client(&login);
        let deadline = Instant::now() + Duration::from_secs(10);
        let base = format!("/tbo/{}/environment", escape(&room.dot));
        let status = within(
            deadline,
            client.call(Method::GET, &format!("{base}/status"), None),
        )
        .await;
        let state = match status {
            Ok(Value::Object(found)) => found.get("status").cloned().unwrap_or(Value::Null),
            Ok(_) => json!("unknown"),
            Err(_) => return json!({"status": "unknown"}),
        };
        if state == json!("offline") {
            let woke = within(
                deadline,
                client.call_empty(Method::POST, &format!("{base}/wake"), None),
            )
            .await;
            return json!({"status": if woke.is_ok() { "waking" } else { "unknown" }});
        }
        match state {
            Value::String(state) => json!({ "status": state }),
            _ => json!({"status": "unknown"}),
        }
    }

    /// `POST /api/<route>/pause`: pauses or resumes Dot.
    pub async fn set_paused(&self, route: &str, paused: bool) -> Result<Value, DotError> {
        if self.place(route).is_none() {
            return Err(refuse(CONNECT_PAUSE));
        }
        let (login, _, room) = self.dot_room(route, PAUSE_FAILED, PAUSE_FAILED).await?;
        let client = self.client(&login);
        let deadline = Instant::now() + Duration::from_secs(10);
        let dot = escape(&room.dot);
        let action = if paused { "pause" } else { "resume" };
        let posted = within(
            deadline,
            client.call(
                Method::POST,
                &format!("/tbo/{dot}/{action}"),
                Some(&json!({})),
            ),
        )
        .await;
        if posted.is_ok() {
            return Ok(json!({ "paused": paused }));
        }
        let patched = within(
            deadline,
            client.call(
                Method::PATCH,
                &format!("/tbo/{dot}"),
                Some(&json!({ "is_paused": paused })),
            ),
        )
        .await;
        match patched {
            Ok(_) => Ok(json!({ "paused": paused })),
            Err(_) => Err(refuse(PAUSE_FAILED)),
        }
    }

    /// The Dot's thread, which the cloud browser and calls belong to: `GET /tbo/primary`,
    /// which must still name this Dot.
    async fn thread(
        &self,
        client: &ChatGpt,
        room: &Room,
        deadline: Instant,
        kind: &str,
    ) -> Result<String, Error> {
        let profile = within(deadline, client.primary()).await?;
        if profile.id != room.dot || profile.active_root_thread_id.is_empty() {
            return Err(Error::Failed(format!("unverified Dot {kind} session")));
        }
        Ok(profile.active_root_thread_id)
    }

    // The cloud browser.

    /// `POST /api/<route>/computer`: a video answer from Dot's cloud browser.
    pub async fn computer(&self, route: &str, offer: Option<&Value>) -> Result<Value, DotError> {
        if !self.has_dot(route) {
            return Err(refuse(CONNECT_BROWSER));
        }
        let offer = match offer {
            Some(Value::String(offer)) if offer.starts_with("v=0\r\n") && offer.len() <= 65_536 => {
                offer.clone()
            }
            _ => return Err(refuse(BROWSER_OFFER)),
        };
        if !browser_offer(&offer) {
            return Err(refuse(BROWSER_FAILED));
        }
        let (login, key, room) = self
            .dot_room(route, CONNECT_BROWSER, BROWSER_FAILED)
            .await?;
        let client = self.client(&login);
        let deadline = Instant::now() + Duration::from_secs(45);
        let answer = match self.browser(&client, &room, &offer, deadline).await {
            Ok(answer) => answer,
            Err(Error::Upstream { status, .. }) if (100..600).contains(&status) => {
                return Err(refuse(&format!(
                    "ChatGPT rejected the Dot viewer request (HTTP {status})."
                )))
            }
            Err(_) => return Err(refuse(BROWSER_FAILED)),
        };
        if !self.still(route, &login, &key) {
            return Err(refuse(DOT_SWITCHED));
        }
        if !answer.starts_with("v=0") {
            return Err(refuse(BAD_VIDEO));
        }
        Ok(json!({ "answer": answer }))
    }

    /// `browser_session`: wakes the cloud browser, waits for it, then asks for its video.
    async fn browser(
        &self,
        client: &ChatGpt,
        room: &Room,
        offer: &str,
        deadline: Instant,
    ) -> Result<String, Error> {
        let thread = self.thread(client, room, deadline, "screen").await?;
        let base = format!("/tbo/{}/environment", escape(&room.dot));
        let status = || async {
            let found = within(
                deadline,
                client.call(Method::GET, &format!("{base}/status"), None),
            )
            .await?;
            Ok::<_, Error>(
                found
                    .get("status")
                    .and_then(Value::as_str)
                    .map(String::from),
            )
        };
        let mut current = status().await?;
        if current.as_deref() == Some("offline") {
            within(
                deadline,
                client.call_empty(Method::POST, &format!("{base}/wake"), None),
            )
            .await?;
            current = status().await?;
        }
        let waits = [400, 700, 1000];
        let mut step = 0;
        while current.as_deref() != Some("connected") {
            if deadline.saturating_duration_since(Instant::now()) <= Duration::from_millis(1500) {
                return Err(deadline_passed());
            }
            tokio::time::sleep(Duration::from_millis(waits[step.min(waits.len() - 1)])).await;
            step += 1;
            current = status().await?;
        }
        within(deadline, client.browser_answer(&room.dot, &thread, offer)).await
    }

    // Voice calls.

    /// `POST /api/<route>/voice/<action>`: one step of a call with Dot.
    pub async fn voice(
        &self,
        route: &str,
        action: &str,
        body: &Map<String, Value>,
    ) -> Result<Value, DotError> {
        if !self.has_dot(route) {
            return Err(refuse(CONNECT_CALL));
        }
        let mut offer = String::new();
        let mut call = String::new();
        let mut duration = 0i64;
        match action {
            "start" => match body.get("offer") {
                Some(Value::String(found))
                    if found.starts_with("v=0\r\n") && found.len() <= 65_536 =>
                {
                    offer = found.clone()
                }
                _ => return Err(refuse(CALL_OFFER)),
            },
            "attach" | "stop" => {
                match body.get("callId") {
                    Some(Value::String(found)) if call_id(found) => call = found.clone(),
                    _ => return Err(refuse(BAD_CALL)),
                }
                if action == "stop" {
                    match body.get("durationMs") {
                        None | Some(Value::Null) => {}
                        Some(Value::Number(n))
                            if n.as_i64().is_some_and(|d| (0..86_400_000).contains(&d)) =>
                        {
                            duration = n.as_i64().unwrap_or(0)
                        }
                        Some(_) => return Err(refuse(BAD_CALL)),
                    }
                }
            }
            _ => return Err(refuse(CALL_ACTION)),
        }
        let (login, key, room) = self.dot_room(route, CONNECT_CALL, CALL_FAILED).await?;
        let client = self.client(&login);
        let deadline = Instant::now() + Duration::from_secs(45);
        let result = async {
            self.thread(&client, &room, deadline, "voice").await?;
            let path = format!("/tbo/{}/voice/calls", escape(&room.dot));
            match action {
                "start" => {
                    if !voice_offer(&offer) {
                        return Err(Error::Failed("a two-way audio offer is required".into()));
                    }
                    within(deadline, client.voice_start(&path, &offer))
                        .await
                        .map(Some)
                }
                _ => {
                    let path = format!("{path}/{}/{action}", escape(&call));
                    let body = (duration > 0).then(|| json!({ "client_duration_ms": duration }));
                    within(
                        deadline,
                        client.call_empty(Method::POST, &path, body.as_ref()),
                    )
                    .await
                    .map(|()| None)
                }
            }
        }
        .await;
        let result = result.map_err(|error| refuse(&call_problem(&voice_error(&error, action))))?;
        if !self.still(route, &login, &key) {
            return Err(refuse(DOT_SWITCHED));
        }
        let Some(started) = result else {
            return Ok(json!({"ok": true}));
        };
        if !started.answer.starts_with("v=0") || !started.call_id.starts_with("rtc_") {
            return Err(refuse(BAD_CALL_ANSWER));
        }
        Ok(json!({
            "answer": started.answer,
            "callId": started.call_id,
            "attachmentOwner": started.attachment_owner,
        }))
    }

    // Name and character.

    fn catalog(&self) -> Arc<Catalog> {
        self.characters.load()
    }

    /// `GET /api/dot-character/entry`: the 3D engine's frame and the preset characters.
    pub fn character_entry(&self) -> Value {
        let entry = self.characters.engine_entry();
        let catalog = self.catalog();
        json!({
            "available": entry.is_some(),
            "frameUrl": entry.map(|entry| format!("/api/dot-character/{entry}")),
            "characters": catalog.list(),
            "appearances": catalog.appearances(),
        })
    }

    /// `GET /api/dot-character/<rel>`: one of the 3D engine's files.
    pub fn engine_file(&self, rel: &str) -> Option<(&'static str, Vec<u8>)> {
        self.characters.engine_file(rel)
    }

    /// `GET /api/dot-characters/<name>.png`: a preset character's portrait.
    pub fn portrait(&self, name: &str) -> Option<Vec<u8>> {
        self.catalog().portraits.get(name).cloned()
    }

    /// `DotChatGPT.profile` with `provision_profile`'s texts: reads Dot's profile, changes
    /// it first when there is an edit, and answers `project_profile`.
    async fn provision_profile(
        &self,
        route: &str,
        login: &str,
        room: &Room,
        edit: Option<&Edit>,
    ) -> Result<Value, DotError> {
        let client = self.client(login);
        let deadline = Instant::now() + Duration::from_secs(60);
        let dot = escape(&room.dot);
        let path = format!("/tbo/{dot}");
        let work = async {
            let found = within(deadline, client.call(Method::GET, &path, None)).await?;
            let mut current = if found.is_object() { found } else { json!({}) };
            if let Some(edit) = edit {
                let (mut change, character) =
                    profile_change(edit, &current).map_err(Stage::Invalid)?;
                if let (Some(appearance), Some((_, picture, bundle))) = (character, &edit.character)
                {
                    let manifest = within(
                        deadline,
                        self.character_manifest(&client, appearance, bundle, picture),
                    )
                    .await?;
                    change.insert("avatar_type".into(), json!(RENDERED));
                    change.insert("avatar_manifest".into(), manifest);
                }
                if ["display_name", "avatar", "avatar_type"]
                    .iter()
                    .any(|key| change.contains_key(*key))
                {
                    if change.contains_key("avatar") {
                        change.insert("only_if_default_avatar".into(), json!(false));
                    }
                    let changed = within(
                        deadline,
                        client.call(Method::PATCH, &path, Some(&Value::Object(change))),
                    )
                    .await?;
                    current = if changed.is_object() {
                        changed
                    } else {
                        json!({})
                    };
                }
            }
            Ok::<_, Stage>(current)
        };
        let current = match work.await {
            Ok(current) => current,
            Err(Stage::Invalid(detail)) => {
                let detail: String = detail.chars().take(180).collect();
                let detail = detail.trim();
                if !detail.is_empty() && detail.chars().count() < 120 {
                    return Err(refuse(&format!("{}.", detail.trim_end_matches('.'))));
                }
                return Err(refuse(PROFILE_FAILED));
            }
            Err(Stage::Call(Error::Upstream { status, .. })) if (100..600).contains(&status) => {
                return Err(refuse(&format!(
                    "ChatGPT rejected the Dot profile request (HTTP {status})."
                )))
            }
            Err(Stage::Call(_)) => return Err(refuse(PROFILE_FAILED)),
        };
        if edit.is_some() {
            self.stale_look(route);
        }
        Ok(project_profile(&current))
    }

    /// `character_manifest`: uploads a character's picture as ChatGPT's editor does and
    /// answers the `avatar_manifest` to save.
    async fn character_manifest(
        &self,
        client: &ChatGpt,
        appearance: Value,
        bundle: &str,
        picture: &[u8],
    ) -> Result<Value, Error> {
        let picture = picture::snapshot_png(picture).map_err(|text| Error::Failed(text.into()))?;
        let bundle = if bundle.is_empty() {
            RESOURCE_BUNDLE
        } else {
            bundle
        };
        let mut manifest = json!({
            "schema_version": 1,
            "resource_bundle_id": bundle,
            "appearance": appearance,
        });
        let mut upload = Multipart::new();
        upload.file("file", "avatar.png", "image/png", &picture);
        upload.field("avatar_manifest", &manifest.to_string());
        let answer = client
            .post_form("/cloud-aeons/avatar-snapshots", upload)
            .await?;
        let snapshot = answer
            .get("snapshot")
            .filter(|s| s.is_object())
            .cloned()
            .ok_or_else(|| Error::Failed("ChatGPT returned no character picture".into()))?;
        manifest["snapshot"] = snapshot;
        Ok(manifest)
    }

    /// `keep_character`: keeps the person's own character and its picture; true if kept.
    async fn keep_character(&self, route: &str, key: &str, profile: &Value) -> bool {
        let Some(appearance) = profile.get("appearance").filter(|a| a.is_object()) else {
            return false;
        };
        if profile.get("restorable") != Some(&Value::Bool(true)) {
            return false;
        }
        let bundle = profile.get("bundle").and_then(Value::as_str).unwrap_or("");
        if let Some(entry) = self.kept_character(key) {
            if entry.get("appearance") == Some(appearance) && truthy(entry.get("picture")) {
                return true;
            }
        }
        let Some((kind, image)) = self.current_picture(route).await else {
            return false;
        };
        if kind != "image/png" {
            return false;
        }
        let _held = lock(&self.kept_lock);
        let mut kept = self.kept_all();
        kept.insert(
            key.into(),
            json!({
                "appearance": appearance,
                "bundle": bundle,
                "type": kind,
                "picture": base64::engine::general_purpose::STANDARD.encode(&image),
            }),
        );
        accounts::write_private(
            &self.kept_path(),
            Value::Object(kept).to_string().as_bytes(),
        )
        .is_ok()
    }

    /// `GET`/`POST /api/<route>/profile`: Dot's name and character, changed first for a
    /// POST. A character is a preset from the installed ChatGPT app or the person's own,
    /// which Clovy keeps with its picture before replacing it, so it can be put back.
    pub async fn editable_profile(
        &self,
        route: &str,
        change: Option<&Map<String, Value>>,
    ) -> Result<Value, DotError> {
        if !self.has_dot(route) {
            return Err(refuse(CONNECT_EDIT));
        }
        let (login, room_key, room) = self.dot_room(route, CONNECT_EDIT, PROFILE_FAILED).await?;
        let kept_key = self.kept_key(route).ok_or_else(|| refuse(CONNECT_EDIT))?;
        let catalog = self.catalog();
        let presets = catalog.appearances();
        let mut edit = None;
        let wanted = change.map(|change| {
            let pick = |key: &str| change.get(key).filter(|v| !v.is_null());
            (pick("name").cloned(), pick("character").cloned())
        });
        if let Some((name, character)) = &wanted {
            let name = match name {
                None => None,
                Some(Value::String(name)) => Some(name.clone()),
                Some(_) => return Err(refuse(NAME_OR_CHARACTER)),
            };
            let character = match character {
                None => None,
                Some(Value::String(character)) => Some(character.clone()),
                Some(_) => return Err(refuse(NAME_OR_CHARACTER)),
            };
            if name.is_none() && character.is_none() {
                return Err(refuse(NAME_OR_CHARACTER));
            }
            let character = match character.as_deref() {
                None => None,
                Some("kept") => {
                    let kept = self
                        .kept_character(&kept_key)
                        .ok_or_else(|| refuse(KEPT_GONE))?;
                    let picture = kept
                        .get("picture")
                        .and_then(Value::as_str)
                        .filter(|p| !p.is_empty())
                        .and_then(|p| base64::engine::general_purpose::STANDARD.decode(p).ok())
                        .ok_or_else(|| refuse(KEPT_GONE))?;
                    let bundle = kept.get("bundle").and_then(Value::as_str).unwrap_or("");
                    Some((kept["appearance"].clone(), picture, bundle.to_string()))
                }
                Some(id) => {
                    let (preset, picture) = catalog.get(id).ok_or_else(|| refuse(NO_PRESET))?;
                    Some((
                        Value::Object(preset.appearance.clone()),
                        picture.to_vec(),
                        catalog.bundle.clone().unwrap_or_default(),
                    ))
                }
            };
            edit = Some(Edit { name, character });
        }
        let restoring = wanted
            .as_ref()
            .is_some_and(|(_, character)| character == &Some(json!("kept")));
        if edit.as_ref().is_some_and(|e| e.character.is_some()) && !restoring {
            // Never replace the person's own design unless Clovy holds a copy to put back.
            let current = self.provision_profile(route, &login, &room, None).await?;
            if own_character(&current, &presets)
                && !self.keep_character(route, &kept_key, &current).await
            {
                return Err(refuse(CANNOT_KEEP));
            }
        }
        let mut result = None;
        if edit.is_none() {
            let looks = lock(&self.looks);
            if let Some((who, at_room, at, profile)) = looks.profile.get(route) {
                if *who == login && *at_room == room_key && at.elapsed() < PROFILE_FRESH {
                    result = Some(profile.clone());
                }
            }
        }
        let result = match result {
            Some(result) => result,
            None => {
                self.provision_profile(route, &login, &room, edit.as_ref())
                    .await?
            }
        };
        if !self.still(route, &login, &room_key) {
            return Err(refuse(DOT_SWITCHED));
        }
        lock(&self.looks).profile.insert(
            route.into(),
            (
                login.clone(),
                room_key.clone(),
                Instant::now(),
                result.clone(),
            ),
        );
        let avatars: Vec<String> = match result.get("avatars") {
            Some(Value::Array(items)) if items.iter().all(Value::is_string) => items
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            _ => return Err(refuse(BAD_PROFILE)),
        };
        let own = own_character(&result, &presets);
        let mut current = if own {
            None
        } else {
            result
                .get("character")
                .and_then(Value::as_str)
                .filter(|id| presets.contains_key(*id))
                .map(String::from)
        };
        if own && edit.is_none() {
            self.keep_character(route, &kept_key, &result).await;
        }
        let kept = self.kept_character(&kept_key);
        let restorable = kept.as_ref().is_some_and(|k| truthy(k.get("picture")));
        if own
            && restorable
            && kept.as_ref().and_then(|k| k.get("appearance")) == result.get("appearance")
        {
            current = Some("kept".into());
        }
        let appearance = result.get("appearance").filter(|a| a.is_object()).cloned();
        if self.still(route, &login, &room_key) {
            lock(&self.looks)
                .appearance
                .insert(route.into(), (login, room_key, appearance.clone()));
        }
        let avatar = result
            .get("avatar")
            .and_then(Value::as_str)
            .filter(|a| avatars.iter().any(|known| known == a));
        let kept_appearance = if restorable {
            kept.and_then(|k| k.get("appearance").cloned())
        } else {
            None
        };
        Ok(json!({
            "name": result.get("name").map(text_of).unwrap_or_default(),
            "avatar": avatar,
            "avatars": avatars,
            "rendered": result.get("rendered") == Some(&Value::Bool(true)),
            "character": current,
            "characters": catalog.list(),
            "kept": restorable,
            "appearance": appearance,
            "keptAppearance": kept_appearance,
            // A design Clovy cannot save back is left alone.
            "locked": own && current.as_deref() != Some("kept"),
        }))
    }

    // Pictures.

    /// Dot's current picture, from the last look at its room.
    async fn current_picture(&self, route: &str) -> Option<(&'static str, Vec<u8>)> {
        let (login, room) = {
            let state = lock(&self.state);
            let conv = state.convs.get(route)?;
            (conv.login.clone(), conv.good.clone()?)
        };
        if room.avatar_url.is_empty() {
            return None;
        }
        if let Some((id, kind, image)) = lock(&self.looks).picture.get(route) {
            if *id == room.avatar_id {
                return Some((kind, image.clone()));
            }
        }
        let (kind, image) = self.client(&login).picture(&room.avatar_url).await.ok()?;
        let unchanged = lock(&self.state)
            .convs
            .get(route)
            .and_then(|conv| conv.good.as_ref())
            .is_some_and(|now| now.avatar_id == room.avatar_id);
        if !unchanged {
            return None;
        }
        lock(&self.looks)
            .picture
            .insert(route.into(), (room.avatar_id.clone(), kind, image.clone()));
        Some((kind, image))
    }

    /// `GET /api/<route>/avatar/<key>`: Dot's picture, when `key` is still its picture's.
    pub async fn avatar(&self, route: &str, key: &str) -> Option<(&'static str, Vec<u8>)> {
        let current = {
            let state = lock(&self.state);
            let conv = state.convs.get(route)?;
            Self::avatar_key(conv, conv.good.as_ref()?)?
        };
        if current != key {
            return None;
        }
        self.current_picture(route).await
    }

    /// `GET /api/<route>/kept-character`: the picture of the person's own character.
    pub fn kept_picture(&self, route: &str) -> Option<(&'static str, Vec<u8>)> {
        let key = self.kept_key(route)?;
        let entry = self.kept_character(&key)?;
        let kind = match entry.get("type").and_then(Value::as_str)? {
            "image/png" => "image/png",
            "image/jpeg" => "image/jpeg",
            "image/gif" => "image/gif",
            _ => return None,
        };
        let picture = entry.get("picture").and_then(Value::as_str)?;
        let image = base64::engine::general_purpose::STANDARD
            .decode(picture)
            .ok()?;
        Some((kind, image))
    }

    // Speech to text.

    /// ChatGPT's speech to text with `route`'s account, or the first account's.
    pub async fn transcribe(
        &self,
        route: Option<&str>,
        wav: &[u8],
        language: &str,
    ) -> Result<Value, String> {
        let login = {
            let state = lock(&self.state);
            route
                .and_then(|route| state.convs.get(route))
                .or_else(|| state.convs.values().next())
                .map(|conv| conv.login.clone())
        };
        let login = login.ok_or_else(|| NEEDS_ACCOUNT.to_string())?;
        let client = self.client(&login);
        let deadline = Instant::now() + Duration::from_secs(30);
        match within(deadline, client.transcribe(wav, language)).await {
            Ok(text) => Ok(json!({"text": text, "provider": "chatgpt"})),
            Err(error) => {
                let text = error.to_string();
                Err(if text.is_empty() {
                    NOT_TRANSCRIBED.into()
                } else {
                    text
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_are_checked_as_the_bridge_checks_them() {
        let view = "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=inactive\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=recvonly\r\n";
        assert!(browser_offer(view));
        assert!(!browser_offer(&view.replace("a=inactive", "a=sendrecv")));
        assert!(!browser_offer(&view.replace("a=recvonly", "a=inactive")));
        assert!(!browser_offer(&view.replace("v=0\r\n", "v=1\r\n")));
        let call = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=sendrecv\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";
        assert!(voice_offer(call));
        assert!(voice_offer(
            "v=0\r\na=sendrecv\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"
        ));
        assert!(!voice_offer(&call.replace("a=sendrecv", "a=recvonly")));
        assert!(!voice_offer(&call.replace("audio 9", "audio 0")));
        assert!(!voice_offer(&format!(
            "{call}m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"
        )));
        assert!(!voice_offer(&format!(
            "{call}m=video 9 UDP/TLS/RTP/SAVPF 96\r\n"
        )));
    }

    #[test]
    fn names_are_kept_as_chatgpts_editor_keeps_them() {
        assert_eq!(
            clean_name("  Dot   the\tGreat "),
            Some("Dot the Great".into())
        );
        assert_eq!(clean_name("   "), None);
        assert_eq!(clean_name(&"a".repeat(41)), None);
        assert_eq!(clean_name(&"a".repeat(40)), Some("a".repeat(40)));
        assert_eq!(clean_name("Dot\u{7}"), None);
        assert_eq!(clean_name("Dot\u{1f}x"), None);
    }

    #[test]
    fn profiles_and_characters_project_as_python_does() {
        let appearance =
            json!({"schemaVersion": 1, "shape": "blob", "hereCharacter": {"id": "alfred"}});
        let current = json!({"display_name": "Dotty", "avatar": "cowboy", "avatar_type": RENDERED,
            "avatar_manifest": {"appearance": appearance, "resource_bundle_id": "b".repeat(64)}});
        assert_eq!(
            project_profile(&current),
            json!({"name": "Dotty", "avatar": "cowboy", "avatars": AVATARS, "rendered": true,
                   "character": "alfred", "appearance": appearance, "bundle": "b".repeat(64),
                   "restorable": true})
        );
        let plain = project_profile(&json!({"display_name": 5, "avatar": "hat"}));
        assert_eq!(
            plain,
            json!({"name": "", "avatars": AVATARS, "rendered": false, "restorable": false})
        );
        assert_eq!(
            appearance_character(&json!({"schemaVersion": 0, "shape": "x"})),
            Err("Unknown character".into())
        );
        assert_eq!(
            appearance_character(
                &json!({"schemaVersion": 2, "shape": "x", "sourceCharacter": {"id": 3}})
            ),
            Err("Unknown character".into())
        );
        assert_eq!(
            appearance_character(&json!({"schemaVersion": 2, "shape": "x", "sourceCharacter": {}})),
            Ok(String::new())
        );
        let presets = Map::from_iter([("alfred".to_string(), appearance.clone())]);
        let wearing = json!({"rendered": true, "character": "alfred", "appearance": appearance});
        assert!(!own_character(&wearing, &presets));
        let recolored =
            json!({"rendered": true, "character": "alfred", "appearance": {"shape": "blob"}});
        assert!(own_character(&recolored, &presets));
        assert!(!own_character(&json!({"rendered": false}), &presets));
    }

    #[test]
    fn avatar_ids_match_the_bridge() {
        let id = |member: Value| avatar_id(&member);
        assert_eq!(
            id(json!({"avatar_file_id": "file-1", "avatar_url": "x"})),
            "file-1"
        );
        assert_eq!(
            id(json!({"avatar_url": "https://a.oaiusercontent.com/p.png?sig=1&se=2#f"})),
            "https://a.oaiusercontent.com/p.png"
        );
        assert_eq!(
            id(
                json!({"avatar_url": "https://chatgpt.com/backend-api/estuary/content?id=file-9&ts=1"})
            ),
            "https://chatgpt.com/backend-api/estuary/content?id=file-9"
        );
        assert_eq!(
            id(json!({"avatar_url": "https://cdn.openai.com/a.png?x=1"})),
            "https://cdn.openai.com/a.png?x=1"
        );
        assert_eq!(id(json!({"avatar_url": "plain#frag"})), "plain");
        assert_eq!(id(json!({})), "");
    }

    #[test]
    fn call_failures_say_what_chatgpt_said() {
        let rejected = Error::Upstream {
            status: 409,
            detail: "Call  limit <reached>".into(),
        };
        let text = voice_error(&rejected, "start");
        assert_eq!(
            text,
            "ChatGPT rejected the Dot voice start request (HTTP 409: Call limit reached)"
        );
        assert_eq!(
            call_problem(&text),
            "ChatGPT could not connect the call (HTTP 409: Call limit reached)."
        );
        let bare = Error::Upstream {
            status: 500,
            detail: String::new(),
        };
        assert_eq!(
            call_problem(&voice_error(&bare, "stop")),
            "ChatGPT could not connect the call (HTTP 500)."
        );
        let failed = Error::Failed("invalid Dot voice call ID".into());
        assert_eq!(
            call_problem(&voice_error(&failed, "start")),
            "ChatGPT could not connect the call (invalid Dot voice call ID)."
        );
        let nested = Error::Upstream {
            status: 400,
            detail: "bad (very) bad".into(),
        };
        assert_eq!(call_problem(&voice_error(&nested, "start")), CALL_FAILED);
    }

    mod with_chatgpt {
        use super::*;
        use crate::dot::fake::Reply;
        use crate::dot::service::testing::{room_answer, runtime, world};

        const PICTURE: &str = "https://files.oaiusercontent.com/file-1.png?sig=abc&se=1";

        fn png() -> Vec<u8> {
            picture::encode_png(512, &vec![90; 512 * 512 * 4])
        }

        fn own() -> Value {
            json!({"schemaVersion": 1, "shape": "mine"})
        }

        #[test]
        fn the_avatar_and_the_kept_character_follow_dots_picture() {
            let current = Arc::new(Mutex::new(json!({"display_name": "Dotty",
                "avatar_type": RENDERED, "avatar_manifest": {"appearance": own()}})));
            let patches = Arc::new(Mutex::new(Vec::<Value>::new()));
            let (c, log) = (current.clone(), patches.clone());
            let world = world(false, move |seen| {
                match (seen.method.as_str(), seen.path()) {
                    ("GET", "/backend-api/messaging/rooms/room-A") => {
                        let mut room = room_answer("A", "U");
                        room["members"][0]["avatar_url"] = json!(PICTURE);
                        Some(Reply::json(200, room))
                    }
                    ("GET", "/backend-api/tbo/aeon-A") => Some(Reply::json(200, lock(&c).clone())),
                    ("PATCH", "/backend-api/tbo/aeon-A") => {
                        let change: Value = serde_json::from_str(&seen.body).unwrap();
                        lock(&log).push(change.clone());
                        let mut now = lock(&c);
                        for (key, value) in change.as_object().unwrap() {
                            now[key] = value.clone();
                        }
                        Some(Reply::json(200, now.clone()))
                    }
                    ("POST", "/backend-api/cloud-aeons/avatar-snapshots") => {
                        Some(Reply::json(200, json!({"snapshot": {"id": "snap-2"}})))
                    }
                    _ => None,
                }
            });
            let rt = runtime();
            let service = world.service.clone();
            let found = rt.block_on(service.statuses());
            let view = format!(
                "!matrix-A:mossline.localhost\0{}",
                "https://files.oaiusercontent.com/file-1.png"
            );
            let key = sha256_hex(&view);
            assert_eq!(
                found["dot"]["dotProfile"]["avatar"],
                json!(format!("/api/dot/avatar/{key}"))
            );
            // The picture itself comes from ChatGPT's file storage, which is not faked here.
            assert!(rt.block_on(service.avatar("dot", &key)).is_none());
            lock(&service.looks).picture.insert(
                "dot".into(),
                (
                    "https://files.oaiusercontent.com/file-1.png".into(),
                    "image/png",
                    png(),
                ),
            );
            assert_eq!(
                rt.block_on(service.avatar("dot", &key)),
                Some(("image/png", png()))
            );
            assert!(rt
                .block_on(service.avatar("dot", &"0".repeat(64)))
                .is_none());
            // Reading the profile keeps the person's own character with its picture.
            let read = rt.block_on(service.editable_profile("dot", None)).unwrap();
            assert_eq!(
                (
                    read["character"].clone(),
                    read["kept"].clone(),
                    read["locked"].clone()
                ),
                (json!("kept"), json!(true), json!(false))
            );
            assert_eq!(read["keptAppearance"], own());
            let kept: Value =
                serde_json::from_slice(&std::fs::read(world.dir.join(KEPT_CHARACTERS)).unwrap())
                    .unwrap();
            let entry = &kept[service.kept_key("dot").unwrap()];
            assert_eq!(
                entry.as_object().unwrap().keys().collect::<Vec<_>>(),
                ["appearance", "bundle", "picture", "type"]
            );
            assert_eq!(entry["type"], "image/png");
            assert_eq!(service.kept_picture("dot"), Some(("image/png", png())));
            // Wearing something else, the kept one can be put back.
            *lock(&current) = json!({"display_name": "Dotty", "avatar_type": "default"});
            let back = rt.block_on(service.editable_profile(
                "dot",
                Some(&Map::from_iter([("character".to_string(), json!("kept"))])),
            ));
            let back = back.unwrap();
            assert_eq!(back["character"], "kept");
            let sent = lock(&patches).clone();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["avatar_manifest"]["appearance"], own());
            assert_eq!(
                sent[0]["avatar_manifest"]["snapshot"],
                json!({"id": "snap-2"})
            );
        }
    }
}
