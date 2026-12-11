//! Our microphone in a call, as the web client keeps it: our own mute, the service's (`serverMuted`) and what the service heard.
use serde_json::Value;

use crate::payload;

/// What a mute or unmute asked here calls for (`muteUnmute`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteChange {
    /// Applied here; the service hears of it through the endpoint state.
    Local,
    /// The service mutes us: only it can lift the mute (`unmute`).
    AskUnmute,
}

/// What the service's mute changed here (`handleServerMutedState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerChange {
    Muted,
    /// `announce`: we had asked for it, so the service hears our new state.
    Lifted {
        announce: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Microphone {
    muted: bool,
    /// The service mutes our microphone (`serverMuted` on our audio stream).
    server_muted: bool,
    /// Muted by the service rather than by us: unmuted when it lifts the mute.
    muted_by_server: bool,
    /// We asked the service to lift its mute: unmuted, and told, once it does.
    unmute_requested: bool,
    /// State the service last heard of (`None`: unknown), and the `endpointStateSequenceNumber` it came with.
    announced: Option<bool>,
    sequence: u64,
    /// The join (or attach) was answered: endpoint state updates can go.
    joined: bool,
}

impl Microphone {
    pub fn new(muted: bool) -> Self {
        Self {
            muted,
            server_muted: false,
            muted_by_server: false,
            unmute_requested: false,
            // A new endpoint is unmuted for the service until it hears otherwise.
            announced: Some(false),
            sequence: 0,
            joined: false,
        }
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    /// `configureEndpointStateForStartOrJoin`: the join says at once that we join muted.
    pub fn join_state(&mut self) -> Option<Value> {
        self.announced = Some(self.muted);
        self.muted
            .then(|| payload::endpoint_state(true, self.sequence))
    }

    /// The join (or attach) was answered: changes made meanwhile can now be announced.
    pub fn joined(&mut self) {
        self.joined = true;
    }

    /// `muteUnmute`: unmuting while the service mutes us (outside the lobby) asks it instead.
    pub fn set(&mut self, muted: bool, in_lobby: bool) -> MuteChange {
        if !muted && self.server_muted && !in_lobby {
            self.unmute_requested = true;
            return MuteChange::AskUnmute;
        }
        self.muted = muted;
        self.muted_by_server = false;
        self.unmute_requested = false;
        MuteChange::Local
    }

    /// `serverMuted` of our audio streams.
    pub fn set_server_muted(&mut self, muted: bool) {
        self.server_muted = muted;
    }

    /// `handleServerMutedState`: follow the service muting us, and lifting it when it muted us or we asked.
    pub fn follow_server(&mut self) -> Option<ServerChange> {
        if self.server_muted && !self.muted {
            self.muted = true;
            self.muted_by_server = true;
            return Some(ServerChange::Muted);
        }
        if self.server_muted || !(self.muted_by_server || self.unmute_requested) {
            return None;
        }
        let announce = self.unmute_requested;
        self.muted = false;
        self.muted_by_server = false;
        self.unmute_requested = false;
        Some(ServerChange::Lifted { announce })
    }

    /// Joined, and the service has not heard of our current state.
    pub fn needs_announcing(&self) -> bool {
        self.joined && self.announced != Some(self.muted)
    }

    /// `updateEndpointState`: the next `endpointState`, taken as heard.
    pub fn announce(&mut self) -> Value {
        self.sequence += 1;
        self.announced = Some(self.muted);
        payload::endpoint_state(self.muted, self.sequence)
    }

    /// The update failed: the service may not know our state, the next change tells it again.
    pub fn announce_failed(&mut self) {
        self.announced = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn joined(muted: bool) -> Microphone {
        let mut mic = Microphone::new(muted);
        mic.join_state();
        mic.joined();
        mic
    }

    #[test]
    fn joining_muted_says_so_in_the_join() {
        let mut mic = Microphone::new(true);
        assert_eq!(
            mic.join_state(),
            Some(json!({"endpointStateSequenceNumber": 0, "state": {"isMuted": true}}))
        );
        assert_eq!(Microphone::new(false).join_state(), None);
        mic.joined();
        assert!(!mic.needs_announcing(), "the join already told the service");
    }

    #[test]
    fn a_change_before_the_join_answer_waits_for_it() {
        let mut mic = Microphone::new(true);
        mic.join_state();
        assert_eq!(mic.set(false, false), MuteChange::Local);
        assert!(!mic.needs_announcing());
        mic.joined();
        assert!(mic.needs_announcing());
        assert_eq!(
            mic.announce(),
            json!({"endpointStateSequenceNumber": 1, "state": {"isMuted": false}})
        );
        assert!(!mic.needs_announcing());
    }

    #[test]
    fn each_announcement_takes_the_next_sequence_number() {
        let mut mic = joined(false);
        mic.set(true, false);
        assert_eq!(mic.announce()["endpointStateSequenceNumber"], 1);
        mic.set(false, false);
        assert_eq!(mic.announce()["endpointStateSequenceNumber"], 2);
        mic.set(false, false);
        assert!(!mic.needs_announcing(), "nothing new to tell");
    }

    #[test]
    fn a_failed_announcement_is_repeated_on_the_next_change() {
        let mut mic = joined(false);
        mic.set(true, false);
        mic.announce();
        mic.announce_failed();
        assert!(mic.needs_announcing());
    }

    #[test]
    fn the_service_mute_applies_here_and_lifts_on_its_own() {
        let mut mic = joined(false);
        mic.set_server_muted(true);
        assert_eq!(mic.follow_server(), Some(ServerChange::Muted));
        assert!(mic.muted());
        assert_eq!(mic.follow_server(), None);
        mic.set_server_muted(false);
        assert_eq!(
            mic.follow_server(),
            Some(ServerChange::Lifted { announce: false })
        );
        assert!(!mic.muted());
    }

    #[test]
    fn unmuting_under_the_service_mute_asks_it_and_waits() {
        let mut mic = joined(true);
        mic.set_server_muted(true);
        assert_eq!(mic.follow_server(), None, "already muted by us");
        assert_eq!(
            mic.set(false, true),
            MuteChange::Local,
            "the lobby unmutes here"
        );
        mic.set(true, false);
        assert_eq!(mic.set(false, false), MuteChange::AskUnmute);
        assert!(mic.muted(), "still muted until the service lifts it");
        mic.set_server_muted(false);
        assert_eq!(
            mic.follow_server(),
            Some(ServerChange::Lifted { announce: true })
        );
        assert!(!mic.muted());
    }

    #[test]
    fn our_own_mute_stays_when_the_service_lifts_its_own() {
        let mut mic = joined(true);
        mic.set_server_muted(true);
        mic.follow_server();
        mic.set_server_muted(false);
        assert_eq!(mic.follow_server(), None);
        assert!(mic.muted());
    }
}
