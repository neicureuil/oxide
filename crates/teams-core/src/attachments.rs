//! Normalize the legacy and v2 file schemas used by Teams' toFiles mapper (524454).
use crate::cards;
use crate::html::{self, Block, InlineImage};
use serde_json::Value;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use teams_chat::Message;
use scraper::{ElementRef, Html};
use teams_i18n::{t, tf, tp};
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    /// Where the file opens in the browser.
    pub url: Option<String>,
    pub preview: Option<String>,
    pub deleted: bool,
    /// `id` (v2) / `itemid`: the list item GUID, or the driveItem id.
    pub id: String,
    /// `fileInfo.itemId`.
    pub item_id: Option<String>,
    /// `baseUrl` / `fileInfo.siteUrl`.
    pub site_url: Option<String>,
    /// `objectUrl` / `fileInfo.fileUrl`.
    pub object_url: Option<String>,
    /// `fileInfo.shareUrl`: the sharing link, the one to redeem first.
    pub share_url: Option<String>,
    /// Lower-case extension (`type` / `fileType`).
    pub file_type: String,
    /// SharePoint thumbnail, for files without an AMS preview.
    pub thumbnail: Option<String>,
}
impl Attachment {
    /// Stable identity in views and actions.
    pub fn key(&self) -> String {
        let id = if self.id.is_empty() {
            self.object_url
                .as_deref()
                .or(self.url.as_deref())
                .unwrap_or(&self.name)
        } else {
            &self.id
        };
        format!("att:{id}")
    }
    /// The link redeemed into a download URL: the sharing link, else the object URL.
    pub fn link(&self) -> Option<&str> {
        self.share_url.as_deref().or(self.object_url.as_deref())
    }
}
/// File types SharePoint renders a thumbnail for.
const THUMBNAILS: [&str; 20] = [
    "png", "jpg", "jpeg", "gif", "bmp", "heic", "webp", "tif", "tiff", "pdf", "doc", "docx", "xls",
    "xlsx", "ppt", "pptx", "mp4", "mov", "m4v", "vsdx",
];
pub(crate) fn sharepoint(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some_and(|h| {
                [
                    ".sharepoint.com",
                    ".sharepoint.us",
                    ".sharepoint.cn",
                    ".sharepoint.de",
                ]
                .iter()
                .any(|s| h.ends_with(s))
            })
    })
}
fn string(value: &Value, paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .filter_map(|path| value.pointer(path).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())
        .map(str::to_owned)
}
fn json(value: &Value) -> Value {
    let mut v = value.clone();
    for _ in 0..2 {
        if let Some(s) = v.as_str() {
            v = serde_json::from_str(s).unwrap_or(Value::Null);
        } else {
            break;
        }
    }
    v
}
pub fn files(message: &Message) -> Vec<Attachment> {
    let Some(raw) = raw_files(message) else {
        return vec![];
    };
    let value = json(raw);
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| {
            let state = string(file, &["/state", "/fileChicletState/state"]).unwrap_or_default();
            if state == "hidden"
                || string(file, &["/fileType", "/type"]).as_deref() == Some("deeplink")
            {
                return None;
            }
            let name = string(file, &["/title", "/fileName", "/name"])
                .unwrap_or_else(|| t("core.attachments.shared_file").into());
            let url = string(
                file,
                &[
                    "/openUrl",
                    "/fileInfo/shareUrl",
                    "/objectUrl",
                    "/fileInfo/fileUrl",
                    "/botFileProperties/url",
                ],
            )
            .and_then(|u| html::safe_link(&u));
            let preview = string(file, &["/filePreview/previewUrl", "/previewUrl"]);
            let web = |paths: &[&str]| string(file, paths).and_then(|u| html::safe_link(&u));
            let share_url = web(&["/fileInfo/shareUrl"]);
            let object_url = web(&["/objectUrl", "/fileInfo/fileUrl"]);
            let file_type = string(file, &["/type", "/fileType"])
                .map(|t| t.to_ascii_lowercase())
                .unwrap_or_else(|| teams_files::extension(&name));
            let link = share_url.as_deref().or(object_url.as_deref());
            let thumbnail = link
                .filter(|l| {
                    preview.is_none()
                        && state != "deleted"
                        && THUMBNAILS.contains(&file_type.as_str())
                        && sharepoint(l)
                })
                .and_then(|l| teams_files::thumbnail_url(l, "c400x225"));
            Some(Attachment {
                url,
                preview,
                deleted: state == "deleted",
                id: string(file, &["/id", "/itemid"]).unwrap_or_default(),
                item_id: string(file, &["/fileInfo/itemId"]),
                site_url: web(&["/baseUrl", "/fileInfo/siteUrl"]),
                share_url,
                object_url,
                file_type,
                thumbnail,
                name,
            })
        })
        .collect()
}
/// A message's parsed body and attachments, built once instead of on every frame.
pub struct Rendered {
    /// Hash of what it was rendered from, rather than a second copy of the message.
    source: u64,
    pub blocks: Vec<Block>,
    pub runs: Vec<html::Run>,
    pub images: Vec<InlineImage>,
    /// Images drawn inside cards: loaded like previews, not listed after the body.
    pub card_images: Vec<InlineImage>,
    pub files: Vec<Attachment>,
    /// The preview card of the message's first link.
    pub link: Option<crate::app::link_preview::LinkPreview>,
}
fn raw_files(message: &Message) -> Option<&Value> {
    message
        .properties
        .get("files")
        .or_else(|| message.extra.get("files"))
}
/// What a rendering depends on: the body, its files and its cards.
fn source(message: &Message) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    message.content.hash(&mut hasher);
    hash_value(raw_files(message), &mut hasher);
    hash_value(message.properties.get("cards"), &mut hasher);
    hash_value(message.properties.get("links"), &mut hasher);
    hash_value(message.properties.get("urlpreviews"), &mut hasher);
    hasher.finish()
}
fn hash_value(value: Option<&Value>, hasher: &mut impl Hasher) {
    let Some(value) = value else {
        return 0u8.hash(hasher);
    };
    match value {
        Value::Null => 1u8.hash(hasher),
        Value::Bool(b) => (2u8, b).hash(hasher),
        Value::Number(n) => (3u8, n.to_string()).hash(hasher),
        Value::String(s) => (4u8, s).hash(hasher),
        Value::Array(items) => {
            (5u8, items.len()).hash(hasher);
            for item in items {
                hash_value(Some(item), hasher);
            }
        }
        Value::Object(map) => {
            (6u8, map.len()).hash(hasher);
            for (key, item) in map {
                key.hash(hasher);
                hash_value(Some(item), hasher);
            }
        }
    }
}
/// Keyed by message id and checked against the source, so edits re-render.
#[derive(Default)]
pub struct Cache(Mutex<HashMap<String, Arc<Rendered>>>);
impl Cache {
    pub fn get(&self, message: &Message) -> Arc<Rendered> {
        let mut map = self.0.lock().unwrap();
        let source = source(message);
        if let Some(r) = map.get(&message.id)
            && r.source == source
        {
            return r.clone();
        }
        let doc = body(message);
        let files = files(message);
        let card_images = doc
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Card(card) => Some(card.images().cloned()),
                _ => None,
            })
            .flatten()
            .collect();
        let rendered = Arc::new(Rendered {
            source,
            blocks: doc.blocks,
            runs: doc.runs,
            images: with_previews(doc.images, &files),
            card_images,
            files,
            link: crate::app::link_preview::from_message(message),
        });
        map.insert(message.id.clone(), rendered.clone());
        rendered
    }
    pub fn clear(&self) {
        *self.0.lock().unwrap() = HashMap::new();
    }
    /// Forgets the renderings of messages no longer loaded.
    pub fn retain(&self, mut keep: impl FnMut(&str) -> bool) {
        self.0.lock().unwrap().retain(|id, _| keep(id));
    }
}
/// The body as blocks, by message type: HTML, plain text or a system event, plus cards.
fn body(message: &Message) -> html::Document {
    let mut doc = if message.messagetype == "Text" {
        html::plain(&message.content)
    } else if let Some(summary) = system_summary(
        message,
        &Context {
            me: "",
            meeting: false,
            name: &Context::bare,
        },
    ) {
        html::Document::new(
            vec![Block::Text {
                runs: vec![html::Run {
                    text: summary,
                    italic: true,
                    ..Default::default()
                }],
            }],
            vec![],
        )
    } else {
        html::parse(&message.content)
    };
    let cards = cards::from_message(message);
    if !cards.is_empty() {
        let mut blocks = std::mem::take(&mut doc.blocks);
        blocks.extend(cards.into_iter().map(Block::Card));
        doc = html::Document::new(blocks, std::mem::take(&mut doc.images));
    }
    doc
}
/// What a system message's sentence needs from the app.
pub(crate) struct Context<'a> {
    pub me: &'a str,
    /// A meeting chat: its calls are meetings, never missed.
    pub meeting: bool,
    /// A person's name from their MRI, given the name the event itself carries.
    pub name: &'a dyn Fn(&str, Option<&str>) -> String,
}
impl Context<'_> {
    /// Without the app: the names the events carry.
    fn bare(_: &str, friendly: Option<&str>) -> String {
        friendly.unwrap_or(t("core.attachments.participant")).to_owned()
    }
}
/// Conversation events carry XML, not a body: a short sentence instead.
pub(crate) fn system_summary(message: &Message, ctx: &Context<'_>) -> Option<String> {
    let kind = &message.messagetype;
    // A meeting's recording and transcript: their content is a JSON or XML record, not a body.
    match kind.as_str() {
        "RichText/Media_CallRecording" => return Some(t("core.attachments.recording_available").into()),
        "RichText/Media_CallTranscript" => return Some(t("core.attachments.transcript_available").into()),
        _ => {}
    }
    let event = kind
        .strip_prefix("ThreadActivity/")
        .or_else(|| kind.strip_prefix("Event/"))?;
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let start = message.content.find(&open)? + open.len();
        let end = message.content[start..].find(&format!("</{name}>"))?;
        Some(html::to_text(&message.content[start..start + end]))
    };
    Some(match event {
        "AddMember" => added(message, ctx)
            .unwrap_or_else(|| t("core.attachments.participants_were_added").into()),
        "DeleteMember" => removed(message, ctx)
            .unwrap_or_else(|| t("core.attachments.a_participant_left_the_conversation").into()),
        "MemberJoined" | "MemberLeft" => joined_or_left(message, ctx).unwrap_or_else(|| {
            if event == "MemberJoined" {
                t("core.attachments.participants_were_added").into()
            } else {
                t("core.attachments.a_participant_left_the_conversation").into()
            }
        }),
        "TopicUpdate" => match tag("value").filter(|v| !v.is_empty()) {
            Some(topic) => tf!("core.attachments.conversation_renamed", topic = topic),
            None => t("core.attachments.conversation_renamed_2").into(),
        },
        "PictureUpdate" => t("core.attachments.conversation_picture_changed").into(),
        "HistoryDisclosedUpdate" => t("core.attachments.history_visibility_changed").into(),
        "Call" if message.content.contains("type=\"ended\"") => call_ended(message, ctx),
        "Call" => t("core.attachments.call_started").into(),
        _ => t("core.attachments.conversation_activity").into(),
    })
}
/// The XML leaves of a roster event, in order: `initiator`, `target`, `id`, `friendlyname`…
fn leaves(content: &str) -> Vec<(String, String)> {
    let doc = Html::parse_fragment(content);
    doc.root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
        .filter(|e| !e.children().any(|c| c.value().is_element()))
        .map(|e| {
            let text: String = e.text().collect();
            (e.value().name().to_owned(), text.trim().to_owned())
        })
        .collect()
}
/// A roster event's initiator, targets (without the initiator) and the names it carries, as the web client reads them.
struct Roster {
    initiator: Option<String>,
    targets: Vec<String>,
    names: HashMap<String, String>,
    event_time: i64,
    share_history_time: i64,
}
impl Roster {
    fn of(message: &Message) -> Self {
        let mut roster = Roster {
            initiator: None,
            targets: vec![],
            names: HashMap::new(),
            event_time: -1,
            share_history_time: -1,
        };
        let mut id = String::new();
        for (tag, text) in leaves(&message.content) {
            match tag.as_str() {
                "initiator" => roster.initiator = Some(text),
                "target" => {
                    id.clear();
                    if roster.initiator.as_deref() != Some(text.as_str()) {
                        roster.targets.push(text);
                    }
                }
                "eventtime" => roster.event_time = text.parse().unwrap_or(-1),
                "sharehistorytime" => roster.share_history_time = text.parse().unwrap_or(-1),
                "id" => id = text,
                "friendlyname" if !id.is_empty() => {
                    roster.names.insert(std::mem::take(&mut id), text);
                }
                _ => {}
            }
        }
        roster
    }
    fn name(&self, ctx: &Context<'_>, mri: &str) -> String {
        (ctx.name)(mri, self.names.get(mri).map(String::as_str).filter(|n| !n.is_empty()))
    }
}
/// « Alice », « Alice et Bob » or « Alice et 2 autres », as the web client lists people.
fn people(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => tf!("core.attachments.two_people", first = first, second = second),
        [first, rest @ ..] => format!("{first}{}", tp!("core.app.and_others", rest.len())),
    }
}
fn added(message: &Message, ctx: &Context<'_>) -> Option<String> {
    let roster = Roster::of(message);
    let initiator = roster.initiator.as_deref()?;
    if roster.targets.is_empty() {
        let people = roster.name(ctx, initiator);
        return Some(tf!("core.attachments.member_joined_one", people = people));
    }
    let initiator = roster.name(ctx, initiator);
    let names: Vec<_> = roster.targets.iter().map(|m| roster.name(ctx, m)).collect();
    let targets = people(&names);
    let share = roster.share_history_time;
    Some(if share < 0 {
        tf!("core.attachments.member_added", initiator = initiator, targets = targets)
    } else if share == 0 {
        tf!("core.attachments.member_added_all_history", initiator = initiator, targets = targets)
    } else {
        let days = ((roster.event_time - share) as f64 / 86_400_000.0).round() as i64;
        tp!("core.attachments.member_added_history_days", days.max(1), initiator = initiator, targets = targets)
    })
}
/// Left on one's own, removed by someone, or removed by the service (the conversation as initiator).
fn removed(message: &Message, ctx: &Context<'_>) -> Option<String> {
    let roster = Roster::of(message);
    let initiator = roster.initiator.as_deref()?;
    let names: Vec<_> = roster.targets.iter().map(|m| roster.name(ctx, m)).collect();
    let by_system = message.conversation_id() == Some(initiator);
    Some(match (names.len(), by_system) {
        (0, _) => tf!("core.attachments.member_left", person = roster.name(ctx, initiator)),
        (1, true) => tf!("core.attachments.member_removed_by_system_one", people = people(&names)),
        (_, true) => tf!("core.attachments.member_removed_by_system_many", people = people(&names)),
        _ => tf!(
            "core.attachments.member_removed",
            initiator = roster.name(ctx, initiator),
            targets = people(&names)
        ),
    })
}
/// Meeting roster changes carry JSON: `{"members":[{"id","friendlyname"}]}`.
fn joined_or_left(message: &Message, ctx: &Context<'_>) -> Option<String> {
    let value: Value = serde_json::from_str(&message.content).ok()?;
    let names: Vec<_> = value["members"]
        .as_array()?
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            Some((ctx.name)(id, m["friendlyname"].as_str().filter(|n| !n.is_empty())))
        })
        .collect();
    let people = people(&names);
    Some(match (message.messagetype.ends_with("MemberJoined"), names.len()) {
        (_, 0) => return None,
        (true, 1) => tf!("core.attachments.member_joined_one", people = people),
        (true, _) => tf!("core.attachments.member_joined_many", people = people),
        (false, 1) => tf!("core.attachments.no_access_one", people = people),
        (false, _) => tf!("core.attachments.no_access_many", people = people),
    })
}
/// « Appel terminé 1 min 5 s », or « Appel manqué » for a 1:1 call nobody else joined that I did not start.
fn call_ended(message: &Message, ctx: &Context<'_>) -> String {
    let leaves = leaves(&message.content);
    let participants = leaves.iter().filter(|(tag, _)| tag == "name").count();
    let duration = leaves
        .iter()
        .rev()
        .find(|(tag, _)| tag == "duration")
        .and_then(|(_, d)| d.parse::<u64>().ok())
        .filter(|d| *d > 0);
    let Some(duration) = duration.filter(|_| participants > 0) else {
        return t("core.attachments.call_ended").into();
    };
    if !ctx.meeting && participants < 2 && message.sender_mri() != ctx.me {
        return t("core.attachments.call_missed").into();
    }
    let duration = call_duration(duration);
    if ctx.meeting {
        tf!("core.attachments.meeting_ended_after", duration = duration)
    } else {
        tf!("core.attachments.call_ended_after", duration = duration)
    }
}
/// « 1 h 2 min 5 s » (« 1h 2m 5s » in English), without the zero parts.
fn call_duration(seconds: u64) -> String {
    [
        (seconds / 3600, "core.attachments.duration_hours"),
        (seconds / 60 % 60, "core.attachments.duration_minutes"),
        (seconds % 60, "core.attachments.duration_seconds"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, key)| teams_i18n::fill(t(key), &[("n", n.to_string())]))
    .collect::<Vec<_>>()
    .join(" ")
}
fn with_previews(mut images: Vec<InlineImage>, files: &[Attachment]) -> Vec<InlineImage> {
    for file in files.iter().filter(|f| !f.deleted).cloned() {
        if let Some(src) = file.preview
            && !images.iter().any(|i| i.src == src)
        {
            images.push(InlineImage {
                src,
                alt: file.name,
                ..Default::default()
            });
        }
    }
    images
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn recordings_and_transcripts_are_a_sentence_not_their_record() {
        let message = |kind: &str, content: &str| Message {
            messagetype: kind.into(),
            content: content.into(),
            ..Default::default()
        };
        let transcript = message(
            "RichText/Media_CallTranscript",
            r#"{"scopeId":"a","callId":"b","originatorParticipantId":"c"}"#,
        );
        let ctx = context(false);
        assert_eq!(
            system_summary(&transcript, &ctx).as_deref(),
            Some(t("core.attachments.transcript_available"))
        );
        let recording = message("RichText/Media_CallRecording", "<URIObject/>");
        assert_eq!(
            system_summary(&recording, &ctx).as_deref(),
            Some(t("core.attachments.recording_available"))
        );
        assert_eq!(system_summary(&message("RichText/Html", "<p>x</p>"), &ctx), None);
    }
    fn context(meeting: bool) -> Context<'static> {
        fn name(mri: &str, carried: Option<&str>) -> String {
            match mri {
                "8:orgid:me" => "Vous".into(),
                "8:orgid:alice" => "Alice".into(),
                _ => carried.unwrap_or("Participant").into(),
            }
        }
        Context {
            me: "8:orgid:me",
            meeting,
            name: &name,
        }
    }
    fn event(kind: &str, from: &str, content: &str) -> Message {
        serde_json::from_value(json!({
            "messagetype": kind, "from": from, "content": content,
            "conversationLink": "https://x/v1/users/ME/conversations/19:chat@thread.v2",
        }))
        .unwrap()
    }
    #[test]
    fn roster_events_name_who_added_left_or_was_removed() {
        let ctx = context(false);
        let summary = |kind: &str, content: &str| {
            system_summary(&event(kind, "", content), &ctx).unwrap()
        };
        assert_eq!(
            summary("ThreadActivity/AddMember", "<addmember><eventtime>1</eventtime><initiator>8:orgid:alice</initiator><target>8:orgid:bob</target><detailedtargetinfo><id>8:orgid:bob</id><friendlyName>Bob</friendlyName></detailedtargetinfo></addmember>"),
            "Alice a ajouté Bob à la conversation."
        );
        assert_eq!(
            summary("ThreadActivity/AddMember", "<addmember><eventtime>172800000</eventtime><initiator>8:orgid:alice</initiator><sharehistorytime>1</sharehistorytime><target>8:orgid:me</target><target>8:orgid:x</target><target>8:orgid:y</target></addmember>"),
            "Alice a ajouté Vous et 2 autres à la conversation et a partagé l’historique des conversations depuis les 2 derniers jours."
        );
        assert_eq!(
            summary("ThreadActivity/AddMember", "<addmember><initiator>8:orgid:alice</initiator></addmember>"),
            "Alice a rejoint la conversation."
        );
        assert_eq!(
            summary("ThreadActivity/DeleteMember", "<deletemember><initiator>8:orgid:alice</initiator><target>8:orgid:alice</target></deletemember>"),
            "Alice a quitté la conversation."
        );
        assert_eq!(
            summary("ThreadActivity/DeleteMember", "<deletemember><initiator>8:orgid:alice</initiator><target>8:orgid:me</target><target>8:orgid:z</target></deletemember>"),
            "Alice a supprimé Vous et Participant de la conversation."
        );
        assert_eq!(
            summary("ThreadActivity/DeleteMember", "<deletemember><initiator>19:chat@thread.v2</initiator><target>8:orgid:alice</target></deletemember>"),
            "Alice a été supprimé de la conversation."
        );
        assert_eq!(
            summary("ThreadActivity/MemberLeft", r#"{"members":[{"id":"8:orgid:q","friendlyname":"Quentin"}]}"#),
            "Quentin n’a plus accès à la conversation."
        );
    }
    #[test]
    fn ended_calls_show_their_duration_or_that_they_were_missed() {
        let ended = |from: &str, parts: &str, meeting: bool| {
            let content = format!(r#"<partlist type="ended" alt="">{parts}</partlist>"#);
            system_summary(&event("Event/Call", from, &content), &context(meeting)).unwrap()
        };
        let one = r#"<part identity="8:orgid:alice"><name>8:orgid:alice</name><duration>65</duration></part>"#;
        let two = format!(r#"{one}<part identity="8:orgid:me"><name>8:orgid:me</name><duration>3725</duration></part>"#);
        assert_eq!(ended("8:orgid:alice", one, false), "Appel manqué");
        assert_eq!(ended("8:orgid:me", one, false), "Appel terminé 1 min 5 s");
        assert_eq!(ended("8:orgid:alice", &two, false), "Appel terminé 1 h 2 min 5 s");
        assert_eq!(ended("8:orgid:alice", one, true), "La réunion est terminée : 1 min 5 s");
        assert_eq!(ended("8:orgid:alice", "", false), "Appel terminé.");
    }

    #[test]
    fn renderings_are_reused_until_the_body_files_or_cards_change() {
        let cache = Cache::default();
        let mut m = Message {
            id: "m".into(),
            content: "<p>Bonjour</p>".into(),
            ..Default::default()
        };
        let first = cache.get(&m);
        assert!(Arc::ptr_eq(&first, &cache.get(&m.clone())));
        m.properties
            .insert("files".into(), json!([{"fileName": "a.pdf"}]));
        let with_file = cache.get(&m);
        assert!(!Arc::ptr_eq(&first, &with_file));
        assert_eq!(with_file.files.len(), 1);
        m.content = "<p>Modifié</p>".into();
        assert_eq!(cache.get(&m).runs[0].text, "Modifié");
        let kept = cache.get(&m);
        cache.retain(|id| id != "m");
        assert!(
            !Arc::ptr_eq(&kept, &cache.get(&m)),
            "forgotten, so rendered again"
        );
    }
    #[test]
    fn reads_legacy_and_v2_with_null_fields_and_retains_deleted_files() {
        let mut m = Message::default();
        m.properties.insert("files".into(),json!(json!([
        {"version":2,"id":"new","title":"Budget.xlsx","openUrl":null,"objectUrl":"https://tenant.sharepoint.com/budget","fileInfo":{"shareUrl":null},"state":"active"},
        {"itemid":"old","fileName":"Notes.docx","fileInfo":{"fileUrl":"https://tenant.sharepoint.com/notes"}},
        {"id":"deleted","title":"Ancien.pdf","state":"deleted"},
        {"id":"hidden","title":"Masqué","state":"hidden"}
    ]).to_string()));
        let f = files(&m);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].name, "Budget.xlsx");
        assert_eq!(
            f[0].url.as_deref(),
            Some("https://tenant.sharepoint.com/budget")
        );
        assert_eq!(f[1].name, "Notes.docx");
        assert!(f[2].deleted);
        // Identity and redeem link survive for downloads.
        assert_eq!(f[0].key(), "att:new");
        assert_eq!(f[0].link(), Some("https://tenant.sharepoint.com/budget"));
        assert_eq!(f[0].file_type, "xlsx");
        assert!(f[0].thumbnail.as_deref().is_some_and(|t| t.starts_with(
            "https://tenant.sharepoint.com/_api/v2.1/shares/u!"
        )));
        assert_eq!(f[1].key(), "att:old");
        assert!(f[2].thumbnail.is_none());
    }
    #[test]
    fn cache_reuses_parse_until_message_changes() {
        let cache = Cache::default();
        let mut m = Message {
            id: "1".into(),
            content: "<p>avant</p>".into(),
            ..Default::default()
        };
        let first = cache.get(&m);
        assert!(Arc::ptr_eq(&first, &cache.get(&m)));
        m.content = "<p>après</p><img src=\"https://x.test/a.png\">".into();
        let edited = cache.get(&m);
        assert_eq!(edited.runs[0].text, "après");
        assert_eq!(edited.images.len(), 1);
    }
}
