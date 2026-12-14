//! Pure decoding of what Messages stores: message text, dates, tapbacks and link previews
//! (`messages_mac.py`: `attributed_text`, `rich_link`, `fold_reactions`, `image_type`).

use std::collections::HashMap;
use std::io::Cursor;

use plist::Value;

pub const URL_BALLOON: &str = "com.apple.messages.URLBalloonProvider";

/// Python's `str.isspace` for one character (what `strip()` and `\s` use).
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// Python's `str.strip()`.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Python's `text[:n]`: the first `n` characters.
pub fn truncate_chars(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The text inside a `streamtyped` `attributedBody`, `""` for anything it cannot read.
pub fn attributed_text(body: &[u8]) -> String {
    if find(&body[..body.len().min(20)], b"streamtyped").is_none() {
        return String::new();
    }
    let Some(marker) = find(body, b"NSString") else {
        return String::new();
    };
    let from = marker + b"NSString".len();
    let to = (marker + 40).min(body.len());
    if from >= to {
        return String::new();
    }
    let Some(plus) = body[from..to].iter().position(|&b| b == b'+') else {
        return String::new();
    };
    let prefix = from + plus + 1;
    if prefix >= body.len() {
        return String::new();
    }
    let mut length = u64::from(body[prefix]);
    let mut start = prefix + 1;
    let size_bytes = match body[prefix] {
        0x81 => Some(2),
        0x82 => Some(4),
        0x83 => Some(8),
        _ => None,
    };
    if let Some(size) = size_bytes {
        let end = start + size;
        if end > body.len() {
            return String::new();
        }
        length = body[start..end]
            .iter()
            .rev()
            .fold(0u64, |value, &byte| (value << 8) | u64::from(byte));
        start = end;
    } else if body[prefix] >= 0x80 {
        return String::new();
    }
    if length > (body.len() - start) as u64 {
        return String::new();
    }
    std::str::from_utf8(&body[start..start + length as usize])
        .map(str::to_string)
        .unwrap_or_default()
}

/// A message's words: the `text` column when it has any, else the attributed body, with
/// object-replacement characters removed and the ends stripped.
pub fn clean_text(plain: Option<&str>, rich: &[u8]) -> String {
    let text = match plain {
        Some(plain) if !plain.is_empty() => plain.to_string(),
        _ => attributed_text(rich),
    };
    strip(&text.replace('\u{fffc}', "")).to_string()
}

/// The content type of a picture a browser can draw as it is, by its first bytes.
pub fn image_type(head: &[u8]) -> Option<&'static str> {
    let at = |from: usize, to: usize| head.get(from..to.min(head.len())).unwrap_or(&[]);
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if matches!(at(0, 6), b"GIF87a" | b"GIF89a") {
        Some("image/gif")
    } else if at(0, 4) == b"RIFF" && at(8, 12) == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// 2001-01-01T00:00:00Z as Unix seconds.
const APPLE_EPOCH: i128 = 978_307_200;
/// Python's `datetime` range, 0001-01-01 to 9999-12-31, as Unix seconds.
const FIRST: i128 = -62_135_596_800;
const LAST: i128 = 253_402_300_799;

/// A message `date` as Python's `isoformat()` of a UTC datetime. NULL and 0 are `None`;
/// `abs(date) >= 1e9` is nanoseconds, else seconds. A date outside years 1 to 9999 is
/// `None` (Python dropped the connection; contract D8).
pub fn apple_timestamp(date: Option<i64>) -> Option<String> {
    let date = i128::from(date.filter(|&d| d != 0)?);
    let (seconds, micros) = if date.abs() >= 1_000_000_000 {
        let micros = date.div_euclid(1000);
        (micros.div_euclid(1_000_000), micros.rem_euclid(1_000_000))
    } else {
        (date, 0)
    };
    let unix = seconds + APPLE_EPOCH;
    if !(FIRST..=LAST).contains(&unix) {
        return None;
    }
    let days = unix.div_euclid(86_400) as i64;
    let rest = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let fraction = if micros == 0 {
        String::new()
    } else {
        format!(".{micros:06}")
    };
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{fraction}+00:00",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    ))
}

/// The proleptic Gregorian date of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// `contact_id`: without an `@`, drop `(`, `)`, `.`, whitespace and `-`; with one, strip;
/// then lower-case.
pub fn contact_id(contact: &str) -> String {
    if contact.contains('@') {
        strip(contact).to_lowercase()
    } else {
        contact
            .chars()
            .filter(|&c| !matches!(c, '(' | ')' | '.' | '-') && !is_space(c))
            .collect::<String>()
            .to_lowercase()
    }
}

/// Whether a normalised contact fullmatches `\+[1-9][0-9]{6,14}|[^\s@]+@[^\s@]+\.[^\s@]+`.
pub fn valid_contact(contact: &str) -> bool {
    if let Some(digits) = contact.strip_prefix('+') {
        let bytes = digits.as_bytes();
        return (7..=15).contains(&bytes.len())
            && matches!(bytes[0], b'1'..=b'9')
            && bytes.iter().all(u8::is_ascii_digit);
    }
    let plain = |c: char| !is_space(c) && c != '@';
    let Some((local, domain)) = contact.split_once('@') else {
        return false;
    };
    if local.is_empty() || !local.chars().all(plain) || !domain.chars().all(plain) {
        return false;
    }
    let chars: Vec<char> = domain.chars().collect();
    (1..chars.len().saturating_sub(1)).any(|i| chars[i] == '.')
}

// Tapbacks: 2000-2006 add a reaction, 3000-3006 take the same kind back off. 2006 carries
// any emoji (iOS 18). Stickers (2007) sit beside a reaction and have no emoji, so they are
// skipped.

const TAPBACKS: [&str; 6] = ["❤️", "👍", "👎", "😂", "‼️", "❓"];

/// One tapback row, as the query returns it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tapback {
    pub kind: Option<i64>,
    pub target: Option<String>,
    pub emoji: Option<String>,
    pub outgoing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub emoji: String,
    pub is_self: bool,
}

/// The target guid without a leading `p:<digits>/` or `bp:` (the `\d` is ASCII here).
fn reaction_target(target: &str) -> &str {
    if let Some(rest) = target.strip_prefix("bp:") {
        return rest;
    }
    if let Some(rest) = target.strip_prefix("p:") {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && rest[digits..].starts_with('/') {
            return &rest[digits + 1..];
        }
    }
    target
}

/// Each sender's current reaction per message, from tapback rows in order. Others' reactions
/// come before the user's own for one message.
pub fn fold_reactions(rows: &[Tapback]) -> HashMap<String, Vec<Reaction>> {
    // An insertion-ordered map, like Python's dict: re-setting a key keeps its place.
    let mut current: Vec<((String, bool), String)> = Vec::new();
    for row in rows {
        let kind = row.kind.unwrap_or(0);
        let Some(target) = row.target.as_deref().filter(|t| !t.is_empty()) else {
            continue;
        };
        if !(2000..=2006).contains(&kind) && !(3000..=3006).contains(&kind) {
            continue;
        }
        let key = (reaction_target(target).to_string(), row.outgoing);
        let face = match kind % 1000 {
            n @ 0..=5 => Some(TAPBACKS[n as usize].to_string()),
            6 => row.emoji.clone().filter(|e| !e.is_empty()),
            _ => None,
        };
        let at = current.iter().position(|(k, _)| *k == key);
        if kind < 3000 {
            match (face, at) {
                (Some(face), Some(at)) => current[at].1 = face,
                (Some(face), None) => current.push((key, face)),
                (None, Some(at)) => {
                    current.remove(at);
                }
                (None, None) => {}
            }
        } else if let Some(at) = at {
            if face.is_none() || face.as_deref() == Some(current[at].1.as_str()) {
                current.remove(at);
            }
        }
    }
    let mut reactions: HashMap<String, Vec<Reaction>> = HashMap::new();
    for ((guid, is_self), emoji) in current {
        reactions
            .entry(guid)
            .or_default()
            .push(Reaction { emoji, is_self });
    }
    for faces in reactions.values_mut() {
        faces.sort_by_key(|reaction| reaction.is_self);
    }
    reactions
}

/// The link preview Messages saved with a message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RichLink {
    pub url: String,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub site: Option<String>,
    /// Indexes into the message's preview pictures, before they are swapped for ids.
    pub image: Option<i128>,
    pub icon: Option<i128>,
}

/// A UID: binary plists have them natively; XML spells one `{CF$UID: n}`, which Python's
/// reader turns into a UID too.
fn uid_of(value: &Value) -> Option<u64> {
    match value {
        Value::Uid(uid) => Some(uid.get()),
        Value::Dictionary(dict) if dict.len() == 1 => match dict.get("CF$UID")? {
            Value::Integer(n) => n.as_unsigned(),
            _ => None,
        },
        _ => None,
    }
}

/// Follows UIDs into `$objects`, at most 8 hops; out of range is none.
fn deref<'a>(objects: &'a [Value], value: Option<&'a Value>) -> Option<&'a Value> {
    let mut value = value?;
    let mut depth = 0;
    while let Some(uid) = uid_of(value) {
        if depth >= 8 {
            break;
        }
        value = objects.get(usize::try_from(uid).ok()?)?;
        depth += 1;
    }
    Some(value)
}

fn lookup<'a>(objects: &'a [Value]) -> impl Fn(Option<&'a Value>) -> Option<&'a Value> + 'a {
    move |value| deref(objects, value)
}

/// The address, title, summary, site and picture indexes of an NSKeyedArchiver link preview
/// payload; none for anything else, including a corrupt payload.
pub fn rich_link(payload: &[u8]) -> Option<RichLink> {
    std::panic::catch_unwind(|| parse_rich_link(payload))
        .ok()
        .flatten()
}

fn parse_rich_link(payload: &[u8]) -> Option<RichLink> {
    let archive = Value::from_reader(Cursor::new(payload)).ok()?;
    let archive = archive.as_dictionary()?;
    let objects = archive.get("$objects")?.as_array()?;
    let get = lookup(objects);
    let top = archive.get("$top").and_then(Value::as_dictionary);
    let root = get(top.and_then(|top| top.get("root")))?.as_dictionary()?;
    if matches!(
        get(root.get("richLinkIsPlaceholder")),
        Some(Value::Boolean(true))
    ) {
        return None;
    }
    let meta = get(root.get("richLinkMetadata"))?.as_dictionary()?;
    let address = |key: &str| {
        let value = get(meta.get(key))?.as_dictionary()?;
        get(value.get("NS.relative"))?
            .as_string()
            .map(str::to_string)
    };
    let words = |key: &str| {
        let text = strip(get(meta.get(key))?.as_string()?);
        (!text.is_empty()).then(|| truncate_chars(text, 300))
    };
    let picture = |key: &str| {
        let value = get(meta.get(key))?.as_dictionary()?;
        match get(value.get("richLinkImageAttachmentSubstituteIndex"))? {
            Value::Integer(n) => n
                .as_signed()
                .map(i128::from)
                .or_else(|| n.as_unsigned().map(i128::from)),
            _ => None,
        }
    };
    let url = address("URL")
        .filter(|url| !url.is_empty())
        .or_else(|| address("originalURL"))
        .filter(|url| !url.is_empty())?;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    Some(RichLink {
        url,
        title: words("title"),
        summary: words("summary"),
        site: words("siteName"),
        image: picture("image"),
        icon: picture("icon"),
    })
}

/// A quoted original's text (inline replies): a link's title replaces the words, then empty
/// words with files read "Photo" or the first file's name; at most 280 characters.
pub fn quote_text(
    text: &str,
    link_title: Option<&str>,
    first_file: Option<(&str, &str)>,
) -> String {
    let mut text = text.to_string();
    if let Some(title) = link_title.filter(|t| !t.is_empty()) {
        text = title.to_string();
    }
    if text.is_empty() {
        if let Some((mime, name)) = first_file {
            text = if mime.starts_with("image/") {
                "Photo"
            } else {
                name
            }
            .to_string();
        }
    }
    let text = truncate_chars(&text, 280);
    if text.is_empty() {
        "Attachment".into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "62706c6973743030d401020304050626295924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572aa07080d1a1d1e1f20232555246e756c6cd2090a0b0c5f1015726963684c696e6b4973506c616365686f6c6465725f1010726963684c696e6b4d65746164617461088002d60e0f101112131415161718195355524c5469636f6e55696d61676558736974654e616d655773756d6d617279557469746c65800380088007800680098005d11b1c5b4e532e72656c617469766580045f101868747470733a2f2f6578616d706c652e636f6d2f74616c6b5f1011202054616c6b20737472756374757265205647656d696e69d121225f1026726963684c696e6b496d6167654174746163686d656e7453756273746974757465496e6465781000d1212410015f11019078787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878d1272854726f6f74800112000186a000080011001b0024002900320044004f0055005a007200850086008800950099009e00a400ad00b500bb00bd00bf00c100c300c500c700ca00d600d800f30107010e0111013a013c013f014102d502d802dd02df0000000000000201000000000000002a000000000000000000000000000002e4";
    const ORIGINAL_URL: &str = "62706c6973743030d401020304050612155924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572a507080b0e1155246e756c6cd1090a5f1010726963684c696e6b4d657461646174618002d10c0d5b6f726967696e616c55524c8003d10f105b4e532e72656c617469766580045f1014687474703a2f2f6578616d706c652e6f72672f61d1131454726f6f74800112000186a008111b242932444a505366686b77797c888aa1a4a9ab00000000000001010000000000000016000000000000000000000000000000b0";
    const PLACEHOLDER: &str = "62706c6973743030d401020304050614175924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572a507080d101355246e756c6cd2090a0b0c5f1015726963684c696e6b4973506c616365686f6c6465725f1010726963684c696e6b4d65746164617461098002d10e0f5355524c8003d111125b4e532e72656c617469766580045f101368747470733a2f2f6578616d706c652e636f6dd1151654726f6f74800112000186a008111b242932444a50556d808183868a8c8f9b9db3b6bbbd00000000000001010000000000000018000000000000000000000000000000c2";
    const FTP: &str = "62706c6973743030d401020304050612155924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572a507080b0e1155246e756c6cd1090a5f1010726963684c696e6b4d657461646174618002d10c0d5355524c8003d10f105b4e532e72656c617469766580045f10116674703a2f2f6578616d706c652e636f6dd1131454726f6f74800112000186a008111b242932444a505366686b6f7174808296999ea000000000000001010000000000000016000000000000000000000000000000a5";
    const LOOP: &str = "62706c6973743030d4010203040506090c5924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572a2070855246e756c6c8001d10a0b54726f6f74800112000186a008111b24293244474d4f5257590000000000000101000000000000000d0000000000000000000000000000005e";
    const OUT_OF_RANGE: &str = "62706c6973743030d40102030405060b0e5924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572a2070855246e756c6cd1090a5f1010726963684c696e6b4d657461646174618063d10c0d54726f6f74800112000186a008111b24293244474d506365686d6f0000000000000101000000000000000f00000000000000000000000000000074";
    const BOOL_INDEX: &str = "62706c6973743030d4010203040506171a5924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572a607080b10131455246e756c6cd1090a5f1010726963684c696e6b4d657461646174618002d20c0d0e0f5355524c55696d61676580038005d111125b4e532e72656c617469766580045d68747470733a2f2f652e636f6dd115165f1026726963684c696e6b496d6167654174746163686d656e7453756273746974757465496e64657809d1181954726f6f74800112000186a008111b242932444b515467696e72787a7c7f8b8d9b9ec7c8cbd0d20000000000000101000000000000001b000000000000000000000000000000d7";
    const NOT_A_DICT: &str = "62706c6973743030a2010210011002080b0d000000000000010100000000000000030000000000000000000000000000000f";
    const NO_OBJECTS: &str = "62706c6973743030d101025424746f70d0080b100000000000000101000000000000000300000000000000000000000000000011";

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    fn typed(length: &[u8], text: &[u8]) -> Vec<u8> {
        let mut body = b"streamtyped\x00NSString\x01+".to_vec();
        body.extend_from_slice(length);
        body.extend_from_slice(text);
        body.extend_from_slice(b"\x86\x84");
        body
    }

    #[test]
    fn attributed_text_reads_the_short_form_from_the_fixture() {
        let body = b"\x04\x0bstreamtyped\x81\x84\x08NSString\x01+\x05Hello";
        assert_eq!(attributed_text(body), "Hello");
        assert_eq!(attributed_text(&typed(&[6], "héllo".as_bytes())), "héllo");
    }

    #[test]
    fn attributed_text_accepts_long_lengths() {
        // 260 bytes through 0x81 and two bytes (Foundation's NSArchiver form).
        let text = "Hello Clovy! ".repeat(20);
        let mut length = vec![0x81];
        length.extend_from_slice(&(text.len() as u16).to_le_bytes());
        assert_eq!(attributed_text(&typed(&length, text.as_bytes())), text);
        // 70,000 bytes through 0x82 and four.
        let text = "A".repeat(70_000);
        let mut length = vec![0x82];
        length.extend_from_slice(&(text.len() as u32).to_le_bytes());
        assert_eq!(attributed_text(&typed(&length, text.as_bytes())), text);
        // 0x83 and eight.
        let mut length = vec![0x83];
        length.extend_from_slice(&3u64.to_le_bytes());
        assert_eq!(attributed_text(&typed(&length, b"abc")), "abc");
    }

    #[test]
    fn attributed_text_gives_nothing_for_anything_it_cannot_read() {
        assert_eq!(attributed_text(b""), "");
        assert_eq!(attributed_text(b"not streamtyped at all"), "");
        // `streamtyped` must sit in the first 20 bytes.
        let mut late = vec![b' '; 9];
        late.extend_from_slice(&typed(&[2], b"hi"));
        assert_eq!(attributed_text(&late), "hi");
        let mut later = vec![b' '; 10];
        later.extend_from_slice(&typed(&[2], b"hi"));
        assert_eq!(attributed_text(&later), "");
        // No NSString, no plus within 40 bytes, plus as the last byte.
        assert_eq!(attributed_text(b"streamtyped\x00nothing"), "");
        let mut far = b"streamtyped\x00NSString".to_vec();
        far.extend_from_slice(&[b'.'; 40]);
        far.extend_from_slice(b"+\x02hi");
        assert_eq!(attributed_text(&far), "");
        assert_eq!(attributed_text(b"streamtyped\x00NSString\x01+"), "");
        // A length byte at 0x80 or above that is not 0x81 to 0x83, a truncated size, a
        // length past the end, and bytes that are not UTF-8.
        assert_eq!(attributed_text(&typed(&[0x85], b"hello")), "");
        assert_eq!(
            attributed_text(b"streamtyped\x00NSString\x01+\x82\x01\x00"),
            ""
        );
        assert_eq!(attributed_text(b"streamtyped\x00NSString\x01+\x09abc"), "");
        let mut huge = vec![0x83];
        huge.extend_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(attributed_text(&typed(&huge, b"abc")), "");
        assert_eq!(attributed_text(&typed(&[2], b"\xff\xfe")), "");
    }

    #[test]
    fn clean_text_prefers_the_text_column_and_strips() {
        let rich = typed(&[5], b"rich!");
        assert_eq!(clean_text(Some("  plain \u{fffc}\n"), &rich), "plain");
        assert_eq!(clean_text(Some(""), &rich), "rich!");
        assert_eq!(clean_text(None, &rich), "rich!");
        assert_eq!(clean_text(None, b""), "");
        assert_eq!(clean_text(Some("\u{a0}\u{3000}x\u{85}"), b""), "x");
        assert_eq!(clean_text(Some("\u{fffc}\u{fffc}"), &rich), "");
    }

    #[test]
    fn image_type_sniffs_the_first_bytes() {
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\n0000"), Some("image/png"));
        assert_eq!(image_type(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(image_type(b"GIF87a.."), Some("image/gif"));
        assert_eq!(image_type(b"GIF89a"), Some("image/gif"));
        assert_eq!(
            image_type(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(image_type(b"RIFF\x00\x00\x00\x00WAVEfmt "), None);
        assert_eq!(image_type(b"RIFF"), None);
        assert_eq!(image_type(b"GIF8"), None);
        assert_eq!(image_type(b"\x89PNG"), None);
        assert_eq!(image_type(b"%PDF-1.4"), None);
        assert_eq!(image_type(b""), None);
    }

    #[test]
    fn timestamps_match_pythons_isoformat() {
        let at = |date: i64| apple_timestamp(Some(date));
        assert_eq!(
            at(3_000_000_000).as_deref(),
            Some("2001-01-01T00:00:03+00:00")
        );
        assert_eq!(apple_timestamp(None), None);
        assert_eq!(at(0), None);
        // Legacy rows count seconds; 1e9 and up count nanoseconds.
        assert_eq!(
            at(999_999_999).as_deref(),
            Some("2032-09-09T01:46:39+00:00")
        );
        assert_eq!(
            at(1_000_000_000).as_deref(),
            Some("2001-01-01T00:00:01+00:00")
        );
        assert_eq!(
            at(-999_999_999).as_deref(),
            Some("1969-04-24T22:13:21+00:00")
        );
        assert_eq!(at(86_400).as_deref(), Some("2001-01-02T00:00:00+00:00"));
        // Floor division makes negative nanoseconds land before the second.
        assert_eq!(
            at(-1_500_000_000).as_deref(),
            Some("2000-12-31T23:59:58.500000+00:00")
        );
        assert_eq!(
            at(123_456_789_012_345_678).as_deref(),
            Some("2004-11-29T21:33:09.012345+00:00")
        );
        assert_eq!(
            at(1_500_000_000_123_456_789).as_deref(),
            Some("2048-07-14T02:40:00.123456+00:00")
        );
        // The extremes of a 64-bit date are still real dates, and never panic.
        assert_eq!(
            at(i64::MAX).as_deref(),
            Some("2293-04-11T23:47:16.854775+00:00")
        );
        assert_eq!(
            at(i64::MIN).as_deref(),
            Some("1708-09-22T00:12:43.145224+00:00")
        );
    }

    #[test]
    fn contacts_are_normalised_and_checked() {
        assert_eq!(contact_id("+1 (555) 555-0125"), "+15555550125");
        assert_eq!(contact_id(" +1.555.555.0125\t"), "+15555550125");
        assert_eq!(contact_id("  Zoë.Q@Example.COM \n"), "zoë.q@example.com");
        assert_eq!(contact_id(""), "");
        for good in [
            "+15555550123",
            "+1234567",
            "+123456789012345",
            "a@b.co",
            "zoë@exämple.com",
            "a.b@c.d.e",
            "a@.b.c",
        ] {
            assert!(valid_contact(good), "{good}");
        }
        for bad in [
            "",
            "+",
            "5555550123",
            "+0555555012",
            "+123456",
            "+1234567890123456",
            "+1555555a123",
            "+1 555 555 0123",
            "a@b",
            "a@b.",
            "a@.b",
            "@b.co",
            "a@@b.co",
            "a@b@c.co",
            "a b@c.co",
            "a@b .co",
            "a@b.co\n",
            "user",
            "+٣٣٣٣٣٣٣٣",
        ] {
            assert!(!valid_contact(bad), "{bad:?}");
        }
    }

    fn tap(kind: i64, target: &str, emoji: Option<&str>, outgoing: bool) -> Tapback {
        Tapback {
            kind: Some(kind),
            target: Some(target.into()),
            emoji: emoji.map(Into::into),
            outgoing,
        }
    }

    fn faces(found: &HashMap<String, Vec<Reaction>>, guid: &str) -> Vec<(String, bool)> {
        found
            .get(guid)
            .map(|list| list.iter().map(|r| (r.emoji.clone(), r.is_self)).collect())
            .unwrap_or_default()
    }

    #[test]
    fn tapbacks_attach_replace_and_remove() {
        // The fixture of the tapback test: the last emoji wins, a sticker is skipped, a like
        // from each side is taken back off by its own sender only, others come before own.
        let found = fold_reactions(&[
            tap(2006, "p:0/test", Some("👀"), false),
            tap(2006, "p:0/test", Some("✅"), false),
            tap(2001, "p:0/second", None, false),
            tap(2000, "p:0/second", None, true),
            tap(3001, "p:0/second", None, false),
            tap(2007, "p:0/test", None, false),
        ]);
        assert_eq!(faces(&found, "test"), vec![("✅".into(), false)]);
        assert_eq!(faces(&found, "second"), vec![("❤️".into(), true)]);
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn tapback_edge_cases() {
        // A removal of another face leaves the current one; a faceless removal drops it.
        let found = fold_reactions(&[
            tap(2000, "a", None, false),
            tap(3001, "a", None, false),
            tap(2002, "b", None, true),
            tap(3006, "b", None, true),
        ]);
        assert_eq!(faces(&found, "a"), vec![("❤️".into(), false)]);
        assert!(!found.contains_key("b"));
        // 2006 without an emoji removes; all six faces; a custom face can be taken back.
        let found = fold_reactions(&[
            tap(2003, "c", None, false),
            tap(2006, "c", None, false),
            tap(2004, "d", None, false),
            tap(2005, "e", None, false),
            tap(2006, "f", Some("🙂"), false),
            tap(3006, "f", Some("🙂"), false),
            tap(2006, "g", Some(""), false),
        ]);
        assert!(!found.contains_key("c"));
        assert_eq!(faces(&found, "d"), vec![("‼️".into(), false)]);
        assert_eq!(faces(&found, "e"), vec![("❓".into(), false)]);
        assert!(!found.contains_key("f") && !found.contains_key("g"));
        // `p:<n>/` and `bp:` prefixes are removed; out of range kinds, no kind and no target
        // are ignored; a NULL kind counts as 0 and so is ignored too.
        let found = fold_reactions(&[
            tap(2001, "p:12/m", None, false),
            tap(2001, "bp:n", None, false),
            tap(1999, "x", None, false),
            tap(3007, "x", None, false),
            tap(2001, "", None, false),
            Tapback {
                kind: None,
                target: Some("y".into()),
                ..Tapback::default()
            },
            Tapback {
                kind: Some(2001),
                target: None,
                ..Tapback::default()
            },
            tap(2001, "p:/zero", None, false),
        ]);
        assert_eq!(faces(&found, "m"), vec![("👍".into(), false)]);
        assert_eq!(faces(&found, "n"), vec![("👍".into(), false)]);
        assert_eq!(faces(&found, "p:/zero"), vec![("👍".into(), false)]);
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn a_rich_link_comes_out_of_a_keyed_archive() {
        let link = rich_link(&bytes(GOOD)).unwrap();
        assert_eq!(link.url, "https://example.com/talk");
        assert_eq!(link.title.as_deref(), Some("Talk structure"));
        assert_eq!(link.site.as_deref(), Some("Gemini"));
        assert_eq!(link.summary.as_deref(), Some("x".repeat(300).as_str()));
        assert_eq!((link.image, link.icon), (Some(0), Some(1)));
        let link = rich_link(&bytes(ORIGINAL_URL)).unwrap();
        assert_eq!(link.url, "http://example.org/a");
        assert_eq!(
            link,
            RichLink {
                url: "http://example.org/a".into(),
                ..RichLink::default()
            }
        );
    }

    #[test]
    fn xml_archives_parse_too() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>$top</key><dict><key>root</key><dict><key>CF$UID</key><integer>1</integer></dict></dict>
<key>$objects</key><array><string>$null</string>
<dict><key>richLinkMetadata</key><dict><key>CF$UID</key><integer>2</integer></dict></dict>
<dict><key>URL</key><dict><key>CF$UID</key><integer>3</integer></dict>
<key>title</key><dict><key>CF$UID</key><integer>5</integer></dict></dict>
<dict><key>NS.relative</key><dict><key>CF$UID</key><integer>4</integer></dict></dict>
<string>https://example.com/x</string><string>Hi</string></array></dict></plist>"#;
        let link = rich_link(xml.as_bytes()).unwrap();
        assert_eq!(link.url, "https://example.com/x");
        assert_eq!(link.title.as_deref(), Some("Hi"));
    }

    #[test]
    fn a_rich_link_that_is_not_one_is_none() {
        for (name, payload) in [
            ("placeholder", PLACEHOLDER),
            ("ftp", FTP),
            ("loop", LOOP),
            ("out of range", OUT_OF_RANGE),
            ("not a dict", NOT_A_DICT),
            ("no objects", NO_OBJECTS),
        ] {
            assert_eq!(rich_link(&bytes(payload)), None, "{name}");
        }
        // A boolean is not a picture index.
        let link = rich_link(&bytes(BOOL_INDEX)).unwrap();
        assert_eq!((link.url.as_str(), link.image), ("https://e.com", None));
    }

    #[test]
    fn corrupt_payloads_never_panic() {
        let good = bytes(GOOD);
        assert_eq!(rich_link(b""), None);
        assert_eq!(rich_link(b"not a plist"), None);
        assert_eq!(rich_link(b"bplist00"), None);
        assert_eq!(rich_link(b"<plist><dict>"), None);
        assert_eq!(rich_link(&[0xff; 64]), None);
        for cut in 0..good.len() {
            let _ = rich_link(&good[..cut]);
        }
        // Flip each byte in turn: whatever comes out, it is a value or none.
        for at in 0..good.len() {
            let mut broken = good.clone();
            broken[at] ^= 0xa5;
            let _ = rich_link(&broken);
        }
    }

    #[test]
    fn quotes_follow_the_original_text_rule() {
        assert_eq!(
            quote_text("Recent Fo message", None, None),
            "Recent Fo message"
        );
        assert_eq!(quote_text("words", Some("Title"), None), "Title");
        assert_eq!(quote_text("words", Some(""), None), "words");
        assert_eq!(
            quote_text("", None, Some(("image/heic", "IMG.heic"))),
            "Photo"
        );
        assert_eq!(
            quote_text("", None, Some(("application/pdf", "deck.pdf"))),
            "deck.pdf"
        );
        assert_eq!(
            quote_text("kept", None, Some(("image/png", "p.png"))),
            "kept"
        );
        assert_eq!(quote_text("", None, None), "Attachment");
        assert_eq!(quote_text("", None, Some(("", ""))), "Attachment");
        assert_eq!(quote_text(&"é".repeat(300), None, None), "é".repeat(280));
    }
}
