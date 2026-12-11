//! Meeting links: `…/l/meetup-join/{thread}/{message}?context=` names the thread; `…/meet/{code}?p=` is joined by its code.
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use url::{Url, form_urlencoded};

const HOSTS: [&str; 10] = [
    "teams.microsoft.com",
    "teams.cloud.microsoft",
    "gov.teams.microsoft.us",
    "dod.teams.microsoft.us",
    "teams.live.com",
    "teams.microsoftonline.cn",
    "teams.sovcloud.fr",
    "teams.sovcloud.de",
    "teams.eaglex.ic.gov",
    "teams.microsoft.scloud",
];

/// `meetingIdPrefixToCloud` and `cloudToDomain`: the host of the cloud a numeric code's key names.
const CLOUD_HOSTS: [(&str, &str); 19] = [
    ("2", "teams.microsoft.com"),
    ("3", "teams.microsoft.com"),
    ("4", "teams.microsoft.com"),
    ("90", "teams.microsoft.com"),
    ("91", "teams.microsoft.com"),
    ("92", "teams.microsoft.com"),
    ("93", "teams.live.com"),
    ("94", "teams.live.com"),
    ("95", "teams.live.com"),
    ("990", "teams.microsoft.com"),
    ("991", "teams.microsoft.com"),
    ("992", "gov.teams.microsoft.us"),
    ("993", "dod.teams.microsoft.us"),
    ("994", "teams.microsoft.com"),
    ("995", "teams.microsoft.com"),
    ("996", "teams.microsoft.com"),
    ("997", "teams.microsoftonline.cn"),
    ("9994", "teams.sovcloud.fr"),
    ("9995", "teams.sovcloud.de"),
];
/// `deeplinkBaseUrl`, for a code whose cloud is unknown.
const DEFAULT_HOST: &str = "teams.microsoft.com";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeetingCoordinates {
    /// `19:meeting_…@thread.v2`; a meeting joined by its code learns it from the conversation.
    pub thread_id: Option<String>,
    /// `0` for a private meeting, the post id for a channel meeting.
    pub message_id: String,
    pub tenant_id: Option<String>,
    pub organizer_id: Option<String>,
    pub code: Option<MeetingCode>,
}

/// A `/meet/` link's code and passcode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingCode {
    pub code: String,
    pub passcode: Option<String>,
}

impl MeetingCode {
    /// `populateMeetingData`: the code, its passcode and the link rebuilt on the cloud the code names.
    pub fn meeting_data(&self) -> Value {
        let url = format!("https://{}/meet/{}", cloud_host(&self.code), self.code);
        let Some(passcode) = &self.passcode else {
            return json!({"meetingCode": self.code, "meetingUrl": url});
        };
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("p", passcode)
            .finish();
        json!({"meetingCode": self.code, "passcode": passcode, "meetingUrl": format!("{url}?{query}")})
    }
}

/// `getMeetingCloudDomain`: a numeric code starts with a key, `[1-8]` or `9+[0-8]`, then `[1-9][0-9]*`.
fn cloud_host(code: &str) -> &'static str {
    let nines = code.bytes().take_while(|&b| b == b'9').count();
    let (key, rest) = code.split_at(code.len().min(nines + 1));
    let well_formed = code.bytes().all(|b| b.is_ascii_digit())
        && key != "0"
        && !rest.is_empty()
        && !rest.starts_with('0');
    CLOUD_HOSTS
        .iter()
        .find(|(prefix, _)| well_formed && *prefix == key)
        .map_or(DEFAULT_HOST, |(_, host)| host)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeetingLink {
    Coordinates(MeetingCoordinates),
    Code(MeetingCode),
}

impl MeetingLink {
    /// What a call joins: the thread of a `meetup-join` link, or a code the thread follows from.
    pub fn into_coordinates(self) -> MeetingCoordinates {
        match self {
            Self::Coordinates(meeting) => meeting,
            Self::Code(code) => MeetingCoordinates {
                code: Some(code),
                ..Default::default()
            },
        }
    }

    pub fn parse(link: &str) -> Option<Self> {
        let url = Url::parse(link.trim()).ok()?;
        if url.scheme() != "https" || !HOSTS.contains(&url.host_str()?) {
            return None;
        }
        let segments: Vec<String> = url
            .path_segments()?
            .filter(|s| !s.is_empty())
            .map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned())
            .collect();
        let query = |key: &str| {
            url.query_pairs()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into_owned())
                .filter(|v| !v.is_empty())
        };
        match segments.as_slice() {
            [l, join, thread, message, ..] if l == "l" && join == "meetup-join" => {
                if !thread.starts_with("19:") {
                    return None;
                }
                let context: Value = query("context")
                    .and_then(|c| serde_json::from_str(&c).ok())
                    .unwrap_or_default();
                let field = |key: &str| {
                    context
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                };
                Some(Self::Coordinates(MeetingCoordinates {
                    thread_id: Some(thread.clone()),
                    message_id: message.clone(),
                    tenant_id: field("Tid"),
                    organizer_id: field("Oid"),
                    code: None,
                }))
            }
            // `meetingIdFromLinkRegex`: `/meet/(?<meetingId>[a-zA-Z0-9-]+)`.
            [meet, code]
                if meet == "meet"
                    && !code.is_empty()
                    && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
            {
                Some(Self::Code(MeetingCode {
                    code: code.clone(),
                    passcode: query("p"),
                }))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_meetup_join_links_with_context() {
        let link = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc%40thread.v2/0?context=%7b%22Tid%22%3a%22t1%22%2c%22Oid%22%3a%22o1%22%7d";
        assert_eq!(
            MeetingLink::parse(link),
            Some(MeetingLink::Coordinates(MeetingCoordinates {
                thread_id: Some("19:meeting_abc@thread.v2".into()),
                message_id: "0".into(),
                tenant_id: Some("t1".into()),
                organizer_id: Some("o1".into()),
                code: None,
            }))
        );
    }

    #[test]
    fn parses_meeting_codes_and_rejects_foreign_or_malformed_links() {
        assert_eq!(
            MeetingLink::parse("https://teams.microsoft.com/meet/12345?p=secret"),
            Some(MeetingLink::Code(MeetingCode {
                code: "12345".into(),
                passcode: Some("secret".into())
            }))
        );
        for link in [
            "https://evil.example/l/meetup-join/19%3ameeting_abc%40thread.v2/0",
            "http://teams.microsoft.com/meet/1",
            "https://teams.microsoft.com/meet/1%2F2",
            "https://teams.microsoft.com/l/meetup-join/not-a-thread/0",
            "https://teams.microsoft.com/l/meetup-join/",
            "not a url",
        ] {
            assert_eq!(MeetingLink::parse(link), None, "{link}");
        }
    }

    #[test]
    fn meeting_data_rebuilds_the_link_on_the_cloud_its_code_names() {
        let data = |code: &str, passcode: Option<&str>| {
            MeetingCode {
                code: code.into(),
                passcode: passcode.map(str::to_owned),
            }
            .meeting_data()
        };
        assert_eq!(
            data("23456789", Some("a b&c")),
            json!({
                "meetingCode": "23456789",
                "passcode": "a b&c",
                "meetingUrl": "https://teams.microsoft.com/meet/23456789?p=a+b%26c",
            })
        );
        assert_eq!(
            data("9312345", None)["meetingUrl"],
            "https://teams.live.com/meet/9312345"
        );
        assert_eq!(
            data("999412", None)["meetingUrl"],
            "https://teams.sovcloud.fr/meet/999412"
        );
        assert!(data("9312345", None).get("passcode").is_none());
        for unknown in ["0123", "2012", "9999", "abc-12", "5"] {
            assert_eq!(
                data(unknown, None)["meetingUrl"],
                format!("https://teams.microsoft.com/meet/{unknown}")
            );
        }
    }
}
