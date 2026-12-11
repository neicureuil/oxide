//! `SharepointShareService.shareFiles`: grants the chat members access and gets the link the message carries.
use crate::upload::guid;
use crate::{Auth, Body, Error, FilesClient, api, origin, share_id, str_at};
use http::Method;
use serde_json::{Value, json};
use teams_auth::Authenticator;
use url::Url;

/// `deferRedeemHeaderLowerLimitOfRecipientCount`.
const DEFER_FROM: usize = 10;
/// `deferRedeemHeaderUpperLimitOfRecipientCount`.
const DEFER_UP_TO: usize = 100;
/// Addresses Teams gives people without a mailbox; never invited by email.
const UNKNOWN_EMAILS: [&str; 2] = [
    "unknown@af4716f4-406e-409b-acc1-b8bf9efe83fa.com",
    "unknown_email_address@invalid.teams.ms",
];

/// A chat member to grant access to, as `SharepointShareService` reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Invitee {
    pub object_id: Option<String>,
    pub email: String,
    pub federated: bool,
    pub guest: bool,
}

/// One entry of the invite's `recipients`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    ObjectId(String),
    Email(String),
}

/// `_shouldUseOId` and `getEmailOrOidRecipients`: object ids, or emails for all once a member is federated or lacks an object id.
pub fn recipients(members: &[Invitee], file_name: &str) -> Vec<Recipient> {
    let email = |m: &&Invitee| !m.email.is_empty() && !UNKNOWN_EMAILS.contains(&m.email.as_str());
    let image = matches!(
        crate::extension(file_name).as_str(),
        "jpg" | "jpeg" | "png" | "gif"
    );
    let invited: Vec<&Invitee> = members
        .iter()
        .filter(|m| email(m) || m.object_id.is_some())
        // `enableGuestUserRemovalForImageSharing`.
        .filter(|m| !image || (!m.guest && !m.federated))
        .collect();
    let by_object_id =
        !members.iter().any(|m| m.federated) && invited.iter().all(|m| m.object_id.is_some());
    invited
        .into_iter()
        .filter_map(|m| match &m.object_id {
            Some(oid) if by_object_id => Some(Recipient::ObjectId(oid.clone())),
            _ => email(&m).then(|| Recipient::Email(m.email.clone())),
        })
        .collect()
}

/// Result of an invite: the link the message carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared {
    pub share_url: Option<String>,
    pub share_id: Option<String>,
    pub permission_scope: Option<String>,
    /// `failedRecipientResults[].error.code`, when only some members got access.
    pub partial_error: Option<String>,
}

fn read(value: &Value, shared: &mut Shared) {
    for item in value
        .get("value")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(link) = item.get("link").or_else(|| item.get("mainLink")) else {
            continue;
        };
        if shared.share_url.is_none() {
            shared.share_url = str_at(link, &["/webUrl"]).map(str::to_owned);
            shared.share_id = str_at(item, &["/id"]).map(str::to_owned);
            shared.permission_scope = str_at(link, &["/scope"]).map(str::to_owned);
        }
    }
    if shared.partial_error.is_none() {
        shared.partial_error = value
            .get("failedRecipientResults")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find_map(|f| str_at(f, &["/error/code"]))
            .map(str::to_owned);
    }
}

impl<A: Authenticator> FilesClient<A> {
    /// Invites by file id when known, else through the `shareId` of its URL, in one call as the web client does.
    pub async fn invite(
        &self,
        site: &Url,
        file_id: Option<&str>,
        object_url: &str,
        recipients: &[Recipient],
    ) -> Result<Shared, Error> {
        let url = match file_id.filter(|id| !id.is_empty()) {
            Some(id) => api(
                site,
                &format!("_api/v2.0/sites/root/items/{}/driveItem/invite", guid(id)?),
            )?,
            None => {
                let file = Url::parse(object_url).map_err(|_| Error::Decode)?;
                api(
                    &origin(&file)?,
                    &format!("_api/v2.0/shares/{}/driveItem/invite", share_id(object_url)),
                )?
            }
        };
        let by_object_id = recipients
            .iter()
            .all(|r| matches!(r, Recipient::ObjectId(_)));
        let prefer = if by_object_id && (DEFER_FROM..=DEFER_UP_TO).contains(&recipients.len()) {
            "ReturnSpecificErrorCode,DeferRedeem,getDefaultLink"
        } else {
            "ReturnSpecificErrorCode,getDefaultLink"
        };
        let body = json!({
            "recipients": recipients.iter().map(|r| match r {
                Recipient::ObjectId(oid) => json!({"objectId": oid}),
                Recipient::Email(email) => json!({"email": email}),
            }).collect::<Vec<_>>()
        });
        let value = self
            .json(
                Auth::Resource,
                Method::POST,
                url,
                &[("prefer", prefer), ("scenario", "TeamsFiles")],
                Body::Json(body),
            )
            .await?;
        let mut shared = Shared::default();
        read(&value, &mut shared);
        Ok(shared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_first_link_and_partial_failures() {
        let mut shared = Shared::default();
        read(
            &json!({
                "value": [
                    {"id": "perm1", "grantedToIdentitiesV2": []},
                    {"id": "perm2", "link": {"webUrl": "https://c-my.sharepoint.com/:w:/g/personal/a/E1", "scope": "users"}}
                ],
                "failedRecipientResults": [{"error": {"code": "invalidRecipient"}}]
            }),
            &mut shared,
        );
        assert_eq!(shared.share_id.as_deref(), Some("perm2"));
        assert_eq!(shared.permission_scope.as_deref(), Some("users"));
        assert_eq!(shared.partial_error.as_deref(), Some("invalidRecipient"));
    }

    fn member(oid: Option<&str>, email: &str, federated: bool, guest: bool) -> Invitee {
        Invitee {
            object_id: oid.map(str::to_owned),
            email: email.into(),
            federated,
            guest,
        }
    }

    #[test]
    fn invites_by_object_id_unless_a_member_is_federated_or_lacks_one() {
        let alice = member(Some("oid-a"), "a@c.com", false, false);
        let bob = member(Some("oid-b"), "b@c.com", false, true);
        assert_eq!(
            recipients(&[alice.clone(), bob.clone()], "plan.docx"),
            [
                Recipient::ObjectId("oid-a".into()),
                Recipient::ObjectId("oid-b".into())
            ]
        );
        let external = member(Some("oid-x"), "x@other.com", true, false);
        assert_eq!(
            recipients(&[alice.clone(), external], "plan.docx"),
            [
                Recipient::Email("a@c.com".into()),
                Recipient::Email("x@other.com".into())
            ]
        );
        let consumer = member(None, "c@outlook.com", false, false);
        let nobody = member(None, UNKNOWN_EMAILS[1], false, false);
        assert_eq!(
            recipients(&[alice, consumer, nobody], "plan.docx"),
            [
                Recipient::Email("a@c.com".into()),
                Recipient::Email("c@outlook.com".into())
            ]
        );
    }

    #[test]
    fn images_leave_out_guests_and_federated_members() {
        let alice = member(Some("oid-a"), "a@c.com", false, false);
        let guest = member(Some("oid-g"), "g@c.com", false, true);
        let external = member(Some("oid-x"), "x@other.com", true, false);
        assert_eq!(
            recipients(&[alice, guest, external], "photo.PNG"),
            [Recipient::Email("a@c.com".into())]
        );
    }
}
