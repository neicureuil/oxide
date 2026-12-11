//! Other people's presence: UPS pushes it over the chat Trouter for those subscribed, `getpresence` polls the rest.
use super::*;

/// `presenceSyncIntervalInMs`: people without a subscription are polled this often.
const POLL_EVERY: Duration = Duration::from_secs(240);
/// `DEFAULT_SUBSCRIBE_INTERVAL_MS`: subscriptions are renewed from scratch this often.
const RENEW_EVERY: Duration = Duration::from_secs(55 * 60);
/// `reSubscribeOnActiveThrottleInterval`: back at the desk, subscriptions are renewed at most this often.
const RESUBSCRIBE_ON_ACTIVE: Duration = Duration::from_secs(3600);
/// UPS pushes a snapshot right after a subscription; without one the subscribed are polled again.
const SNAPSHOT_WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct PresenceSubscriptions {
    /// `trouterUri` while the chat push channel is connected.
    uri: Option<String>,
    /// People UPS pushes the presence of.
    subscribed: HashSet<String>,
    /// People asked for since the last renewal, subscribed or not: only others are added.
    asked: HashSet<String>,
    renew_at: Option<std::time::Instant>,
    renewed_on_active: Option<std::time::Instant>,
    /// Since when a snapshot is awaited, cleared by any push.
    snapshot_since: Option<std::time::Instant>,
    pending: bool,
}

impl App {
    /// The chat Trouter connected at `surl`: subscriptions start over there, as `updateTrouterUri`.
    pub(crate) fn presence_connected(&mut self, surl: &str) -> Task<Msg> {
        self.presence_subscriptions = PresenceSubscriptions {
            uri: Some(format!("{surl}{}", teams_realtime::PRESENCE_PATH)),
            renewed_on_active: self.presence_subscriptions.renewed_on_active,
            ..Default::default()
        };
        self.subscribe_presence(true, &self.presence_targets())
    }
    /// The chat Trouter is down: pushes are lost, everyone is polled until it is back.
    pub(crate) fn presence_disconnected(&mut self) {
        let renewed_on_active = self.presence_subscriptions.renewed_on_active;
        self.presence_subscriptions = PresenceSubscriptions {
            renewed_on_active,
            ..Default::default()
        };
    }
    /// Pushes were dropped: a renewal brings a new snapshot.
    pub(crate) fn presence_lost(&mut self) -> Task<Msg> {
        self.subscribe_presence(true, &self.presence_targets())
    }
    /// Back at the desk, as `processAppStateChange` does once an hour.
    pub(crate) fn resubscribe_on_active(&mut self) -> Task<Msg> {
        let subs = &mut self.presence_subscriptions;
        if subs.uri.is_none()
            || subs.renewed_on_active.is_some_and(|at| at.elapsed() < RESUBSCRIBE_ON_ACTIVE)
        {
            return Task::none();
        }
        subs.renewed_on_active = Some(std::time::Instant::now());
        self.subscribe_presence(true, &self.presence_targets())
    }
    /// Subscribes the people newly shown, renews when due, and polls those without a subscription.
    pub(crate) fn sync_presence(&mut self) -> Task<Msg> {
        let targets = self.presence_targets();
        let subs = &mut self.presence_subscriptions;
        if subs.snapshot_since.is_some_and(|at| at.elapsed() > SNAPSHOT_WAIT) {
            eprintln!("teams-core: no presence pushed after subscribing, polling instead");
            subs.subscribed.clear();
            subs.snapshot_since = None;
        }
        let renew = subs.renew_at.is_some_and(|at| at <= std::time::Instant::now());
        let subscribe = self.subscribe_presence(renew, &targets);
        Task::batch([subscribe, self.poll_presence(targets)])
    }
    /// `addPresenceSubscriptions`: `purge` renews them all, otherwise only people not asked for yet are added.
    fn subscribe_presence(&mut self, purge: bool, targets: &[String]) -> Task<Msg> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let subs = &mut self.presence_subscriptions;
        let Some(uri) = subs.uri.clone() else {
            return Task::none();
        };
        if subs.pending && !purge {
            return Task::none();
        }
        let add: Vec<String> = targets
            .iter()
            .filter(|m| purge || !subs.asked.contains(*m))
            .cloned()
            .collect();
        if add.is_empty() && !purge {
            return Task::none();
        }
        if purge {
            subs.asked.clear();
            subs.renew_at = Some(std::time::Instant::now() + RENEW_EVERY);
        }
        subs.asked.extend(add.iter().cloned());
        subs.pending = true;
        let endpoint = self.presence_endpoint_id();
        let generation = self.generation;
        Task::perform(
            async move {
                let result = client
                    .subscribe_presences(&endpoint, &uri, purge, &add)
                    .await
                    .map_err(|e| e.to_string());
                (uri, purge, result)
            },
            move |(uri, purge, result)| Msg::PresenceSubscribed {
                generation,
                uri,
                purge,
                result,
            },
        )
    }
    pub(crate) fn presence_subscribed(
        &mut self,
        uri: String,
        purge: bool,
        result: Result<Vec<String>, String>,
    ) -> Task<Msg> {
        let subs = &mut self.presence_subscriptions;
        if subs.uri.as_ref() != Some(&uri) {
            return Task::none();
        }
        subs.pending = false;
        if purge {
            subs.subscribed.clear();
        }
        match result {
            Ok(subscribed) => {
                if !subscribed.is_empty() {
                    subs.snapshot_since.get_or_insert_with(std::time::Instant::now);
                }
                subs.subscribed.extend(subscribed);
            }
            // Those asked for stay polled until the next renewal.
            Err(e) => eprintln!("teams-core: presence subscription failed: {e}"),
        }
        Task::none()
    }
    /// A `POST /unifiedPresenceService` from UPS.
    pub(crate) fn presence_pushed(&mut self, body: &str) -> Task<Msg> {
        self.presence_subscriptions.snapshot_since = None;
        match teams_chat::pushed_presences(body) {
            Ok(found) => self.apply_presences(found, false),
            Err(e) => eprintln!("teams-core: {e}"),
        }
        Task::none()
    }
    /// Polls `getpresence` for the people without a subscription; those not asked for last time are asked for at once.
    fn poll_presence(&mut self, targets: Vec<String>) -> Task<Msg> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let subscribed = &self.presence_subscriptions.subscribed;
        let mris: Vec<String> = targets
            .into_iter()
            .filter(|m| !subscribed.contains(m))
            .collect();
        let recent = self.presence_asked.is_some_and(|at| at.elapsed() < POLL_EVERY);
        if mris.is_empty() || recent && mris.iter().all(|m| self.presence_asked_for.contains(m)) {
            return Task::none();
        }
        self.presence_asked = Some(std::time::Instant::now());
        self.presence_asked_for = mris.iter().cloned().collect();
        let generation = self.generation;
        Task::perform(
            async move { client.presences(&mris).await.map_err(|e| e.to_string()) },
            move |result| Msg::PresenceLoaded(generation, result),
        )
    }
    /// Stores presences: a poll replaces all but the pushed ones, a push only updates its people.
    pub(crate) fn apply_presences(&mut self, found: Vec<Presence>, polled: bool) {
        let me = self.me.to_ascii_lowercase();
        if let Some(mine) = found.iter().find(|p| p.mri.eq_ignore_ascii_case(&me)) {
            let mine = mine.clone();
            let _ = self.update_me(MeMsg::Loaded(self.generation, Ok(Some(mine))));
        }
        let mut presence = (*self.presence).clone();
        if polled {
            let subscribed = &self.presence_subscriptions.subscribed;
            presence.retain(|mri, _| subscribed.contains(mri));
        }
        presence.extend(found.into_iter().map(|p| (p.mri.to_ascii_lowercase(), p)));
        if *self.presence != presence {
            *self.presence = presence;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn presence(mri: &str, availability: &str) -> Presence {
        Presence {
            mri: mri.into(),
            availability: availability.into(),
            ..Default::default()
        }
    }
    #[test]
    fn polls_replace_all_but_the_pushed_and_pushes_update_their_people() {
        let mut app = App::empty();
        app.presence_subscriptions.uri = Some("https://t/unifiedPresenceService".into());
        let _ = app.presence_subscribed(
            "https://t/unifiedPresenceService".into(),
            true,
            Ok(vec!["8:b".into()]),
        );
        // An answer for a Trouter connection that is gone changes nothing.
        let _ = app.presence_subscribed("https://old/x".into(), false, Ok(vec!["8:a".into()]));
        assert_eq!(app.presence_subscriptions.subscribed, HashSet::from(["8:b".to_owned()]));
        assert!(app.presence_subscriptions.snapshot_since.is_some());

        app.apply_presences(vec![presence("8:a", "Away"), presence("8:b", "Busy")], true);
        app.apply_presences(vec![presence("8:c", "Available")], true);
        let mut known: Vec<_> = app.presence.keys().cloned().collect();
        known.sort();
        assert_eq!(known, ["8:b", "8:c"]);

        let _ = app.presence_pushed(r#"{"presence":[{"mri":"8:b","presence":{"availability":"DoNotDisturb"}}]}"#);
        assert_eq!(app.presence["8:b"].availability, "DoNotDisturb");
        assert_eq!(app.presence.len(), 2);
        assert!(app.presence_subscriptions.snapshot_since.is_none());
    }
}
