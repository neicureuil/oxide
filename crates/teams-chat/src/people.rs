//! Middle tier people: profiles, people picker and profile pictures.
use crate::path::enc;
use crate::service::{decode_csa, decode_value_list};
use crate::{ChatClient, Error};
use http::{HeaderMap, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use teams_auth::{Authenticator, Service};
use teams_i18n::t;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub mri: String,
    pub display_name: String,
    pub friendly_name: String,
    pub email: String,
    pub role: Option<String>,
    /// Resolved through `fetchFederated`: another tenant (`isFederated`).
    pub federated: bool,
    /// `userType: "Guest"`.
    pub guest: bool,
}
impl<'de> Deserialize<'de> for Person {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Profile {
            mri: Option<String>,
            id: Option<String>,
            object_id: Option<String>,
            #[serde(alias = "displayname")]
            display_name: Option<String>,
            friendly_name: Option<String>,
            given_name: Option<String>,
            surname: Option<String>,
            email: Option<String>,
            mail: Option<String>,
            user_principal_name: Option<String>,
            #[serde(default, deserialize_with = "csa_role")]
            role: Option<String>,
            #[serde(alias = "federated")]
            is_federated: Option<bool>,
            user_type: Option<String>,
            guest: Option<bool>,
        }
        let profile = Profile::deserialize(deserializer)?;
        let id = profile
            .mri
            .filter(|s| !s.is_empty())
            .or(profile.id)
            .or(profile.object_id)
            .unwrap_or_default();
        let mri = if uuid::Uuid::parse_str(&id).is_ok() {
            format!("8:orgid:{id}")
        } else {
            id
        };
        Ok(Self {
            mri,
            display_name: profile
                .display_name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    [profile.given_name, profile.surname]
                        .into_iter()
                        .flatten()
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                }),
            friendly_name: profile.friendly_name.unwrap_or_default(),
            email: [profile.email, profile.mail, profile.user_principal_name]
                .into_iter()
                .flatten()
                .find(|s| !s.trim().is_empty())
                .unwrap_or_default(),
            role: profile.role,
            federated: profile.is_federated.unwrap_or_default(),
            guest: profile.guest.unwrap_or_default()
                || profile.user_type.as_deref() == Some("Guest"),
        })
    }
}
impl Person {
    pub fn known_name(&self) -> Option<&str> {
        [
            self.display_name.as_str(),
            self.friendly_name.as_str(),
            self.email.as_str(),
        ]
        .into_iter()
        .map(str::trim)
        .find(|s| !s.is_empty() && !crate::is_placeholder_name(&self.mri, s))
    }
    pub fn name(&self) -> &str {
        if !self.display_name.is_empty() {
            &self.display_name
        } else if !self.friendly_name.is_empty() {
            &self.friendly_name
        } else {
            &self.mri
        }
    }
}

/// The web client's people pickers that search on 3S (`disabledPickersFromSearchV2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeoplePicker {
    NewChat,
    AddToChat,
    AddToMeeting,
    SearchPeopleFilter,
}
impl PeoplePicker {
    /// Only `addToChat` has its own scenario; the others use `default3SScenarioName`.
    fn scenario(self) -> &'static str {
        match self {
            Self::AddToChat => "peoplepicker.addToChat",
            _ => "peoplepicker.newChat",
        }
    }
}
const SUGGESTIONS: &str = "search/api/v1/suggestions";
/// `default3SSearchResultsCount`.
const SUGGESTED_PEOPLE: u32 = 25;
const SUGGESTION_FIELDS: [&str; 17] = [
    "Id",
    "MRI",
    "DisplayName",
    "EmailAddresses",
    "PeopleType",
    "PeopleSubtype",
    "Phones",
    "UserPrincipalName",
    "GivenName",
    "Surname",
    "Cid",
    "CompanyName",
    "JobTitle",
    "ImAddress",
    "ExternalDirectoryObjectId",
    "ConcatenatedId",
    "Department",
];

impl<A: Authenticator> ChatClient<A> {
    /// The web client's picker search: 3S suggestions, then `searchV2` for an email address,
    /// when 3S fails (guests have no mailbox) or finds no one.
    pub async fn search_people_for(
        &self,
        query: &str,
        picker: PeoplePicker,
    ) -> Result<Vec<Person>, Error> {
        if !query.contains('@')
            && let Ok(people) = self.suggest_people(query, picker).await
            && !people.is_empty()
        {
            return Ok(people);
        }
        self.search_people(query).await
    }
    /// 3S people suggestions, filtered to organisation users and guests, the people a chat can hold.
    pub async fn suggest_people(
        &self,
        query: &str,
        picker: PeoplePicker,
    ) -> Result<Vec<Person>, Error> {
        let term = |field: &str, value: &str| json!({"Term": {field: value}});
        let body = json!({
            "EntityRequests": [{
                "Query": {"QueryString": query, "DisplayQueryString": query},
                "EntityType": "People",
                "Size": SUGGESTED_PEOPLE,
                "Fields": SUGGESTION_FIELDS,
                "Filter": {"And": [
                    {"Or": [term("PeopleType", "Person"), term("PeopleType", "Other")]},
                    {"Or": [term("PeopleSubtype", "OrganizationUser"), term("PeopleSubtype", "Guest")]},
                ]},
                "Provenances": ["Mailbox", "Directory"],
                "From": 0,
            }],
            "Scenario": {"Name": picker.scenario()},
            "Cvid": uuid::Uuid::new_v4().to_string(),
            "AppName": "Microsoft Teams",
            "LogicalId": uuid::Uuid::new_v4().to_string(),
        });
        let id = uuid::Uuid::new_v4().to_string();
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (
                "x-client-flights",
                "EnableSelfSuggestion,TeamsHiddenPeopleDirectorySearch".to_owned(),
            ),
            ("x-client-localtime", chrono::Utc::now().to_rfc3339()),
            ("client-request-id", id.clone()),
            ("x-ms-request-id", id),
            ("x-cafelatencyheaderenabled", "1".to_owned()),
        ] {
            if let Ok(value) = HeaderValue::from_str(&value) {
                headers.insert(name, value);
            }
        }
        let response: Value = self
            .service_json(
                Service::SubstrateSearch,
                "people suggestions",
                Method::POST,
                &format!("{SUGGESTIONS}?scenario={}", picker.scenario()),
                Some(body),
                headers,
            )
            .await?;
        suggested_people(&response).map_err(|shape| Error::Decode {
            endpoint: "people suggestions",
            source: serde::de::Error::custom(shape),
        })
    }
    pub async fn search_people(&self, query: &str) -> Result<Vec<Person>, Error> {
        let response: Value = self.service_json(Service::MiddleTier, "people", Method::POST,
            "beta/users/searchV2?includeDLs=false&includeBots=false&enableGuest=true&source=newChat", Some(json!(query)), HeaderMap::new()).await?;
        decode_value_list("people", response)
    }
    pub async fn profile_picture(&self, mri: &str, name: &str) -> Result<Vec<u8>, Error> {
        self.picture(&format!(
            "beta/users/{}/profilepicturev2?displayname={}&size=HR96x96",
            enc(mri),
            enc(name)
        ))
        .await
    }
    /// A team's picture by its Microsoft 365 group, as the web client's team list asks for it.
    pub async fn team_picture(
        &self,
        group_id: &str,
        etag: &str,
        name: &str,
    ) -> Result<Vec<u8>, Error> {
        self.picture(&format!(
            "beta/teams/{}/profilepicturev2?etag={}&displayName={}&voidCache=true",
            enc(group_id),
            enc(etag),
            enc(name)
        ))
        .await
    }
    async fn picture(&self, path: &str) -> Result<Vec<u8>, Error> {
        let mut response = self
            .service_request(
                Service::ProfileImages,
                "profile picture",
                Method::GET,
                path,
                None,
                HeaderMap::new(),
            )
            .await?;
        let limit = 2 * 1024 * 1024;
        if response
            .content_length()
            .is_some_and(|size| size > limit as u64)
        {
            return Err(Error::Media(t("chat.csa.profile_picture_is_too_large")));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len() + chunk.len() > limit {
                return Err(Error::Media(t("chat.csa.profile_picture_is_too_large")));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    pub async fn my_profile(&self) -> Result<Person, Error> {
        let response: Value = self.service_json(Service::MiddleTier, "my profile", Method::GET,
            "beta/users/me/?skypeTeamsInfo=true&forceRefresh=false&ephemeralMeProfile=false&ggEnabled=false",
            None, HeaderMap::new()).await?;
        let value = response.get("value").cloned().unwrap_or(response);
        decode_csa("my profile", value)
    }
    pub async fn people_profiles(&self, mris: &[String]) -> Result<Vec<Person>, Error> {
        let regular = self.short_people_profiles(mris).await;
        let mut profiles = regular.as_ref().ok().cloned().unwrap_or_default();
        let unresolved: Vec<_> = mris
            .iter()
            .filter(|mri| {
                !profiles
                    .iter()
                    .any(|p| p.mri.eq_ignore_ascii_case(mri) && p.known_name().is_some())
            })
            .cloned()
            .collect();
        if unresolved.is_empty() {
            return Ok(profiles);
        }
        // Teams resolves external tenant users, absent from the local directory, via the federated service.
        let federated = self.federated_people_profiles(&unresolved).await;
        if let Ok(federated) = &federated {
            for person in federated.iter().filter(|p| p.known_name().is_some()) {
                if let Some(existing) = profiles
                    .iter_mut()
                    .find(|p| p.mri.eq_ignore_ascii_case(&person.mri))
                {
                    *existing = person.clone();
                } else {
                    profiles.push(person.clone());
                }
            }
        }
        if profiles.iter().any(|p| p.known_name().is_some()) || regular.is_ok() {
            Ok(profiles)
        } else {
            federated
        }
    }
    async fn short_people_profiles(&self, mris: &[String]) -> Result<Vec<Person>, Error> {
        let response:Value=self.service_json(Service::MiddleTier,"profiles",Method::POST,
            "beta/users/fetchShortProfile?isMailAddress=false&enableGuest=true&skypeTeamsInfo=true&canBeSmtpAddress=false&includeIBBarredUsers=true&includeDisabledAccounts=true",Some(json!(mris)),HeaderMap::new()).await?;
        decode_value_list("profiles", response)
    }
    async fn federated_people_profiles(&self, mris: &[String]) -> Result<Vec<Person>, Error> {
        let response: Value = self
            .service_json(
                Service::MiddleTier,
                "federated profiles",
                Method::POST,
                "beta/users/fetchFederated?edEnabled=false&includeDisabledAccounts=true",
                Some(json!(mris)),
                HeaderMap::new(),
            )
            .await?;
        let people: Vec<Person> = decode_value_list("federated profiles", response)?;
        Ok(people
            .into_iter()
            .map(|p| Person {
                federated: true,
                ..p
            })
            .collect())
    }
}

/// People of a 3S answer (`Groups[].Suggestions[]`); else the answer's shape.
fn suggested_people(response: &Value) -> Result<Vec<Person>, String> {
    let groups = response
        .get("Groups")
        .and_then(Value::as_array)
        .ok_or_else(|| crate::fun::shape(response))?;
    let text = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    Ok(groups
        .iter()
        .filter_map(|group| group.get("Suggestions")?.as_array())
        .flatten()
        .filter(|item| text(item, "EntityType").is_none_or(|kind| kind == "People"))
        .filter_map(|item| {
            let mri = text(item, "MRI").or_else(|| {
                text(item, "ExternalDirectoryObjectId").map(|id| format!("8:orgid:{id}"))
            })?;
            Some(Person {
                mri,
                display_name: text(item, "DisplayName").unwrap_or_default(),
                email: item
                    .pointer("/EmailAddresses/0")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| text(item, "UserPrincipalName"))
                    .unwrap_or_default(),
                ..Default::default()
            })
        })
        .collect())
}

fn csa_role<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        Value::Number(n) => Ok(Some(match n.as_i64() {
            Some(0) => "Undefined".into(),
            Some(1) => "User".into(),
            Some(2) => "Admin".into(),
            Some(3) => "Guest".into(),
            Some(4) => "Shadow".into(),
            _ => format!("Unknown({n})"),
        })),
        _ => Err(serde::de::Error::custom(
            "role doit être un entier ou un libellé",
        )),
    }
}
