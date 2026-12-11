//! Creating and joining teams through the middle tier's `teamsAndChannelsService`, as the web client does.
use http::{HeaderMap, Method};
use serde::Deserialize;
use serde_json::{Value, json};
use teams_auth::{Authenticator, Service};

use crate::client::ChatClient;
use crate::error::Error;
use crate::path::enc;
use crate::types::null_default;

/// Who can find and join a new team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TeamVisibility {
    #[default]
    Private,
    Public,
    /// Everyone in the organization is a member.
    OrgWide,
}
/// A team made from scratch: `POST beta/teams/create`.
#[derive(Debug, Clone, Default)]
pub struct NewTeam {
    /// The name typed, without the policy's prefix and suffix.
    pub name: String,
    pub description: String,
    pub visibility: TeamVisibility,
    pub prefix: String,
    pub suffix: String,
    /// The mail nickname `validateNaming` gave the name.
    pub alias: Option<String>,
    /// The sublabel's id, or else the label's.
    pub sensitivity_label: Option<String>,
    pub classification: Option<String>,
    pub validation_required: bool,
}
/// What the tenant asks of a new team (`groupsSettings`, sensitivity labels); empty without a policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamPolicy {
    pub prefix: String,
    pub suffix: String,
    pub mail_nickname_prefix: String,
    pub mail_nickname_suffix: String,
    /// The name goes through `validateNaming` before the team is created.
    pub validation_required: bool,
    /// Sensitivity labels, when the tenant has turned them on.
    pub labels: Vec<SensitivityLabel>,
    pub labels_mandatory: bool,
    /// Classifications, offered only when the tenant has no sensitivity labels.
    pub classifications: Vec<Classification>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SensitivityLabel {
    pub id: String,
    pub name: String,
    pub tooltip: String,
    pub is_default: bool,
    pub priority: Option<i64>,
    pub allow_private: bool,
    pub allow_public: bool,
    pub sub_labels: Vec<SensitivityLabel>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Classification {
    pub name: String,
    pub description: String,
    pub is_default: bool,
}
/// The answer of `beta/teams/validateNaming`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TeamNaming {
    /// Set when the name is valid.
    #[serde(deserialize_with = "null_default")]
    pub mail_nickname: String,
    /// `ContainsBlockedWord` or `MissingPrefixSuffix`.
    #[serde(deserialize_with = "null_default")]
    pub code: String,
    #[serde(deserialize_with = "null_default")]
    pub blocked_word: String,
    #[serde(deserialize_with = "null_default")]
    pub display_name_prefix: String,
    #[serde(deserialize_with = "null_default")]
    pub display_name_suffix: String,
    #[serde(deserialize_with = "null_default")]
    pub mail_nickname_prefix: String,
    #[serde(deserialize_with = "null_default")]
    pub mail_nickname_suffix: String,
}
/// A team of the "Join or create a team" gallery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryTeam {
    pub group_id: String,
    pub name: String,
    pub description: String,
    pub private: bool,
    /// People the user knows in the team: the web client's "member count".
    pub known_members: u32,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GalleryPage {
    pub teams: Vec<GalleryTeam>,
    pub skip_token: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GalleryEntry {
    #[serde(default)]
    group_id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    access_type: Value,
    #[serde(default)]
    is_dynamic: bool,
    #[serde(default)]
    relevant_members: Vec<Value>,
    #[serde(default)]
    join_state: Option<String>,
}
/// The first entry of `groupsSettings`.
struct GroupSettings {
    prefix_suffix_required: bool,
    validation_required: bool,
    labels_enabled: bool,
    classifications: Vec<Classification>,
}
/// A label of `beta/users/sensitivityLabels`.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LabelEntry {
    #[serde(deserialize_with = "null_default")]
    id: String,
    #[serde(deserialize_with = "null_default")]
    display_name: String,
    #[serde(deserialize_with = "null_default")]
    tool_tip: String,
    #[serde(deserialize_with = "null_default")]
    is_default: bool,
    priority: Option<i64>,
    #[serde(deserialize_with = "null_default")]
    label_actions: Vec<LabelAction>,
    // `Option`: null sublabels are skipped.
    #[serde(deserialize_with = "null_default")]
    sub_labels: Vec<Option<LabelEntry>>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct LabelAction {
    #[serde(deserialize_with = "null_default")]
    name: String,
    #[serde(deserialize_with = "null_default")]
    privacy: String,
}

/// Body of `beta/teams/create`: `accessType` 1 Private, 3 Public (also org-wide).
fn create_body(team: &NewTeam) -> Value {
    let mut body = json!({
        "displayNamePrefix": team.prefix,
        "displayNameSuffix": team.suffix,
        "displayName": team.name.trim(),
        "description": team.description.trim(),
        "accessType": if team.visibility == TeamVisibility::Private { 1 } else { 3 },
        "isTenantWide": team.visibility == TeamVisibility::OrgWide,
        "sensitivityLabelId": team.sensitivity_label,
        "validationRequired": team.validation_required,
    });
    if let Some(alias) = &team.alias {
        body["alias"] = json!(alias);
    }
    // A label replaces the classification, as in the web client.
    if team.sensitivity_label.is_none()
        && let Some(classification) = &team.classification
    {
        body["classification"] = json!(classification);
    }
    body
}
/// The first entry of `groupsSettings`: naming flags, labels turned on and classifications.
fn group_settings(v: &Value) -> GroupSettings {
    let settings = v.get(0).unwrap_or(&Value::Null);
    let flag = |key: &str| settings.get(key).and_then(Value::as_bool) == Some(true);
    // Real accounts answer `classifications` where the web client's query names `classificationSettings`.
    let classifications = settings
        .get("classificationSettings")
        .or_else(|| settings.get("classifications"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let text = |key: &str| c.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            let name = c.as_str().map(str::to_owned).unwrap_or_else(|| text("name"));
            (!name.is_empty()).then(|| Classification {
                name,
                description: text("description"),
                is_default: c.get("isDefault").and_then(Value::as_bool) == Some(true),
            })
        })
        .collect();
    GroupSettings {
        prefix_suffix_required: flag("isNamePrefixSuffixRequired"),
        validation_required: flag("isNameValidationRequired"),
        labels_enabled: flag("hasTenantEnabledSensitivityLabels"),
        classifications,
    }
}
/// The labels of `beta/users/sensitivityLabels`, null entries left out.
fn sensitivity_labels(v: Value) -> Vec<SensitivityLabel> {
    let entries: Vec<Option<LabelEntry>> = serde_json::from_value(v).unwrap_or_default();
    entries
        .into_iter()
        .flatten()
        .map(SensitivityLabel::from)
        .collect()
}
/// `ProtectGroup` actions forbid private or public teams.
impl From<LabelEntry> for SensitivityLabel {
    fn from(entry: LabelEntry) -> Self {
        let protect = |privacy: &str| {
            entry.label_actions.iter().any(|a| {
                a.name.eq_ignore_ascii_case("ProtectGroup")
                    && a.privacy.eq_ignore_ascii_case(privacy)
            })
        };
        let (allow_private, allow_public) = (!protect("public"), !protect("private"));
        SensitivityLabel {
            id: entry.id,
            name: entry.display_name,
            tooltip: entry.tool_tip,
            is_default: entry.is_default,
            // `priority || undefined` in the web client: 0 sorts with the labels without one.
            priority: entry.priority.filter(|p| *p != 0),
            allow_private,
            allow_public,
            sub_labels: entry
                .sub_labels
                .into_iter()
                .flatten()
                .map(SensitivityLabel::from)
                .collect(),
        }
    }
}
/// `{"value": …}` of a middle tier answer, or the answer itself.
fn value(v: Value) -> Value {
    match v {
        Value::Object(mut o) if o.contains_key("value") => o.remove("value").unwrap_or(Value::Null),
        other => other,
    }
}
fn gallery_page(v: Value) -> GalleryPage {
    let skip_token = v
        .get("skipToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let entries: Vec<GalleryEntry> = v
        .get("value")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let public = |a: &Value| a.as_str() == Some("Public") || a.as_i64() == Some(3);
    let private = |a: &Value| a.as_str() == Some("Private") || a.as_i64() == Some(1);
    GalleryPage {
        teams: entries
            .into_iter()
            .filter(|e| {
                !e.group_id.is_empty()
                    && !e.is_dynamic
                    && e.join_state.as_deref() != Some("Joined")
                    && (public(&e.access_type) || private(&e.access_type))
            })
            .map(|e| GalleryTeam {
                private: private(&e.access_type),
                group_id: e.group_id,
                name: e.display_name.unwrap_or_default(),
                description: e.description.unwrap_or_default(),
                known_members: e.relevant_members.len() as u32,
            })
            .collect(),
        skip_token,
    }
}
/// A middle tier error code from an answer that may carry one (`errorCode`, `errors[0]`).
fn error_code(v: &Value) -> Option<String> {
    v.get("errorCode")
        .or_else(|| v.get("errors")?.get(0)?.get("errorCode"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl<A: Authenticator> ChatClient<A> {
    pub(crate) async fn mt(
        &self,
        endpoint: &'static str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Error> {
        let response = self
            .service_request(
                Service::MiddleTier,
                endpoint,
                method,
                path,
                body,
                HeaderMap::new(),
            )
            .await?;
        let bytes = response.bytes().await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        // Some answers are a bare string, such as a join code.
        Ok(serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())))
    }
    /// Creates a team; returns its thread id (the team and General channel id).
    pub async fn create_team(&self, team: &NewTeam) -> Result<String, Error> {
        let v = value(
            self.mt(
                "createTeam",
                Method::POST,
                "beta/teams/create",
                Some(create_body(team)),
            )
            .await?,
        );
        v.get("skypeThreadId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| missing("createTeam"))
    }
    /// The tenant's rules for a new team; a failed call leaves its part out, as there is no policy then.
    pub async fn team_policy(&self, user_oid: &str) -> TeamPolicy {
        let (settings, labels, mandatory) = tokio::join!(
            self.mt(
                "userGroupSettings",
                Method::POST,
                "beta/users/groupsSettings",
                Some(json!([user_oid])),
            ),
            self.mt(
                "getSensitivityLabels",
                Method::GET,
                "beta/users/sensitivityLabels?includeUnscopedLabels=false",
                None,
            ),
            self.mt(
                "getSensitivityPolicySettings",
                Method::GET,
                "beta/users/sensitivityPolicySettings",
                None,
            ),
        );
        let settings = group_settings(&value(settings.unwrap_or_default()));
        let mut policy = TeamPolicy {
            validation_required: settings.validation_required,
            labels_mandatory: mandatory
                .ok()
                .and_then(|v| value(v).get("isMandatory").and_then(Value::as_bool))
                == Some(true),
            ..TeamPolicy::default()
        };
        if settings.labels_enabled {
            policy.labels = labels
                .map(value)
                .map(sensitivity_labels)
                .unwrap_or_default();
        } else {
            policy.classifications = settings.classifications;
        }
        if settings.prefix_suffix_required
            && let Ok(naming) = self.validate_team_name("", &policy).await
        {
            policy.prefix = naming.display_name_prefix;
            policy.suffix = naming.display_name_suffix;
            policy.mail_nickname_prefix = naming.mail_nickname_prefix;
            policy.mail_nickname_suffix = naming.mail_nickname_suffix;
        }
        policy
    }
    /// Checks `name` against the naming policy; an empty name only reads the prefix and suffix.
    pub async fn validate_team_name(
        &self,
        name: &str,
        policy: &TeamPolicy,
    ) -> Result<TeamNaming, Error> {
        let body = if name.is_empty() {
            json!({"displayName": ""})
        } else {
            json!({
                "displayName": name,
                "displayNamePrefix": policy.prefix,
                "displayNameSuffix": policy.suffix,
                "mailNickNamePrefix": policy.mail_nickname_prefix,
                "mailNickNameSuffix": policy.mail_nickname_suffix,
            })
        };
        let v = value(
            self.mt(
                "validateTeamName",
                Method::POST,
                "beta/teams/validateNaming",
                Some(body),
            )
            .await?,
        );
        Ok(serde_json::from_value(v).unwrap_or_default())
    }
    /// Creates a standard or private channel; returns its id.
    pub async fn create_channel(
        &self,
        team_thread: &str,
        group_id: &str,
        name: &str,
        description: &str,
        private: bool,
    ) -> Result<String, Error> {
        let mut body = json!({
            "displayName": name.trim(),
            "description": description.trim(),
            "groupId": group_id,
            "channelType": if private { "Private" } else { "Standard" },
        });
        if private {
            body["useOneDriveStorage"] = json!(false);
        }
        let v = value(
            self.mt(
                "createChannel",
                Method::POST,
                &format!("beta/teams/{}/channels", enc(team_thread)),
                Some(body),
            )
            .await?,
        );
        v.get("objectId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| missing("createChannel"))
    }
    /// "Show for everyone": the channel appears in every member's list.
    pub async fn set_default_channel(&self, channel: &str, on: bool) -> Result<(), Error> {
        self.mt(
            "setChannelShowForMember",
            if on { Method::PUT } else { Method::DELETE },
            &format!("beta/teams/{}/setDefaultChannel", enc(channel)),
            None,
        )
        .await
        .map(drop)
    }
    /// Joins with a team code; returns the team's thread id, `None` when the owner must approve first.
    pub async fn join_team_with_code(&self, code: &str) -> Result<Option<String>, Error> {
        let v = value(
            self.mt(
                "joinTeamWithCode",
                Method::POST,
                "beta/teams/joinByCode?restrictJoinToPublicTeam=false",
                Some(json!(code.trim())),
            )
            .await?,
        );
        if v.get("isTeamOwnerApprovalRequired")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Ok(None);
        }
        v.get("skypeThreadId")
            .and_then(Value::as_str)
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| missing("joinTeamWithCode"))
    }
    /// The team's join code, generated when `reset`.
    pub async fn team_join_code(&self, team_thread: &str, reset: bool) -> Result<String, Error> {
        let v = self
            .mt(
                "teamJoinCode",
                if reset { Method::PUT } else { Method::GET },
                &format!("beta/teams/{}/joinCode", enc(team_thread)),
                None,
            )
            .await?;
        let v = value(v);
        v.as_str()
            .or_else(|| v.get("joinCode").and_then(Value::as_str))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| missing("teamJoinCode"))
    }
    /// Teams suggested in the gallery.
    pub async fn suggested_teams(&self) -> Result<GalleryPage, Error> {
        self.mt(
            "getRecommendedTeams",
            Method::GET,
            "beta/teams/suggested?accessType=All&enableFallback=true",
            None,
        )
        .await
        .map(gallery_page)
    }
    /// Gallery search; the web client only searches past two characters.
    pub async fn find_teams(
        &self,
        keywords: &str,
        skip_token: Option<&str>,
    ) -> Result<GalleryPage, Error> {
        let path = format!(
            "beta/teams/find?keywords={}&accessType=All&enableKeywordSearch=false&top=100&skipToken={}",
            enc(keywords.trim()),
            skip_token.map(enc).unwrap_or_default()
        );
        self.mt("findTeams", Method::GET, &path, None)
            .await
            .map(gallery_page)
    }
    /// Joins a public team, or asks the owners of a private one.
    pub async fn join_team(&self, group_id: &str) -> Result<(), Error> {
        self.mt(
            "joinTeamById",
            Method::POST,
            &format!("beta/teams/joinRequest/{}", enc(group_id)),
            None,
        )
        .await
        .map(drop)
    }
    /// Leaves a team; a refusal is a middle tier error code such as `OperationDeniedAsMemberIsLastAdminInTeam`.
    pub async fn leave_team(
        &self,
        team_thread: &str,
        me: &str,
        group_id: &str,
    ) -> Result<Option<String>, Error> {
        let body = json!({"userMri": me, "updateType": "DemotedAndLeft", "groupId": group_id});
        match self
            .mt(
                "leaveTeamRequest",
                Method::PUT,
                &format!("beta/teams/{}/members", enc(team_thread)),
                Some(body),
            )
            .await
        {
            Ok(v) => Ok(error_code(&value(v.clone())).or_else(|| error_code(&v))),
            // 4xx answers are results for this call: their body names the reason.
            Err(Error::Status { status, body, .. }) if status.is_client_error() => {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                Ok(Some(error_code(&v).unwrap_or_else(|| status.to_string())))
            }
            Err(e) => Err(e),
        }
    }
}
fn missing(endpoint: &'static str) -> Error {
    Error::Decode {
        endpoint,
        source: serde::de::Error::custom("missing id"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn create_bodies_use_the_middle_tier_access_types() {
        let team = NewTeam {
            name: " Design ".into(),
            visibility: TeamVisibility::OrgWide,
            ..NewTeam::default()
        };
        let body = create_body(&team);
        assert_eq!(body["displayName"], "Design");
        assert_eq!(body["accessType"], 3);
        assert_eq!(body["isTenantWide"], true);
        assert_eq!(body["sensitivityLabelId"], Value::Null);
        assert_eq!(body["validationRequired"], false);
        assert!(body.get("alias").is_none() && body.get("classification").is_none());
    }
    #[test]
    fn create_bodies_carry_the_naming_policy_and_the_label() {
        let team = NewTeam {
            name: "Design".into(),
            prefix: "GRP-".into(),
            suffix: "-FR".into(),
            alias: Some("grp-design-fr".into()),
            sensitivity_label: Some("sub".into()),
            classification: Some("Interne".into()),
            validation_required: true,
            ..NewTeam::default()
        };
        let body = create_body(&team);
        assert_eq!(body["displayName"], "Design", "the prefix and suffix travel apart");
        assert_eq!(body["displayNamePrefix"], "GRP-");
        assert_eq!(body["displayNameSuffix"], "-FR");
        assert_eq!(body["alias"], "grp-design-fr");
        assert_eq!(body["sensitivityLabelId"], "sub");
        assert!(body.get("classification").is_none(), "a label replaces it");
        let body = create_body(&NewTeam {
            sensitivity_label: None,
            ..team
        });
        assert_eq!(body["classification"], "Interne");
    }
    #[test]
    fn group_settings_default_to_no_policy() {
        // As on a real account without a policy.
        let real = json!([{"classifications": [], "favDefaultChannelsLimit": 5, "guestAccess": {},
            "isUserAllowedToCreateTeam": true, "usageGuidelineUrl": "", "userId": "u", "verifiedDomains": []}]);
        let settings = group_settings(&real);
        assert!(!settings.prefix_suffix_required && !settings.validation_required && !settings.labels_enabled);
        assert!(settings.classifications.is_empty());
        let policy = json!([{"isNamePrefixSuffixRequired": true, "isNameValidationRequired": true,
            "hasTenantEnabledSensitivityLabels": true,
            "classificationSettings": [{"name": "Interne", "description": "Usage interne", "isDefault": true}]}]);
        let settings = group_settings(&policy);
        assert!(settings.prefix_suffix_required && settings.validation_required && settings.labels_enabled);
        assert_eq!(settings.classifications[0].name, "Interne");
        assert!(settings.classifications[0].is_default);
    }
    #[test]
    fn protect_group_actions_forbid_a_privacy() {
        let labels = sensitivity_labels(json!([null, {"id": "c", "displayName": "Confidentiel", "priority": 0,
            "toolTip": null, "labelActions": [{"name": "protectgroup", "privacy": "Private"}],
            "subLabels": [null, {"id": "s", "displayName": "Tous", "priority": 2,
                "labelActions": [{"name": "ProtectGroup", "privacy": "public"}]}]}]));
        assert_eq!(labels.len(), 1, "null entries are skipped");
        let label = &labels[0];
        assert!(label.allow_private && !label.allow_public);
        assert_eq!(label.priority, None, "0 counts as no priority");
        assert_eq!(label.sub_labels.len(), 1);
        let sub = &label.sub_labels[0];
        assert!(!sub.allow_private && sub.allow_public);
        assert_eq!(sub.priority, Some(2));
    }
    #[test]
    fn gallery_keeps_joinable_teams_only() {
        let page = gallery_page(json!({
            "value": [
                {"groupId":"a","displayName":"A","accessType":"Public","relevantMembers":[{},{}]},
                {"groupId":"b","displayName":"B","accessType":"Private"},
                {"groupId":"c","displayName":"C","accessType":"Public","isDynamic":true},
                {"groupId":"d","displayName":"D","accessType":"Public","joinState":"Joined"}
            ],
            "skipToken": "next"
        }));
        assert_eq!(page.skip_token.as_deref(), Some("next"));
        let ids: Vec<_> = page
            .teams
            .iter()
            .map(|t| (t.group_id.as_str(), t.private, t.known_members))
            .collect();
        assert_eq!(ids, [("a", false, 2), ("b", true, 0)]);
    }
}
