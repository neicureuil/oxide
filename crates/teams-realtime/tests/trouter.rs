use std::sync::Arc;
use std::time::Duration;

use http::{HeaderName, HeaderValue};
use serde_json::{Value, json};
use teams_auth::{Service, StaticAuthenticator};
use teams_realtime::fake::FakeTrouter;
use teams_realtime::{RealtimeConfig, RealtimeEvent, Timing};
use tokio::sync::{mpsc, watch};

struct Harness {
    fake: FakeTrouter,
    in_call: Arc<teams_realtime::CallFlag>,
    wake: Arc<tokio::sync::Notify>,
    events: mpsc::UnboundedReceiver<RealtimeEvent>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

async fn start(timing: Timing) -> Harness {
    start_with(timing, false).await
}

async fn start_with(timing: Timing, polling_only: bool) -> Harness {
    let config = RealtimeConfig::calling("endpoint-1".into(), "session-1".into());
    start_config(RealtimeConfig { timing, ..config }, polling_only).await
}

async fn start_messaging(timing: Timing, polling_only: bool) -> Harness {
    let config = RealtimeConfig::messaging("endpoint-1".into(), "session-1".into());
    start_config(RealtimeConfig { timing, ..config }, polling_only).await
}

async fn start_config(config: RealtimeConfig, polling_only: bool) -> Harness {
    let fake = FakeTrouter::start().await;
    fake.polling_only(polling_only);
    let auth = StaticAuthenticator::new()
        .with_service(Service::Trouter, fake.trouter_url())
        .with_service(Service::Registrar, fake.registrar_url())
        .with_header(
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer ic3"),
        );
    let in_call = config.in_call.clone();
    let wake = config.wake.clone();
    let (tx, events) = mpsc::unbounded_channel();
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(teams_realtime::run(
        Arc::new(auth),
        config,
        Arc::new(move |event| {
            let _ = tx.send(event);
        }),
        stopped,
    ));
    Harness {
        fake,
        in_call,
        wake,
        events,
        stop,
        task,
    }
}

fn fast() -> Timing {
    Timing {
        ping_interval: Duration::from_millis(150),
        pong_timeout: Duration::from_millis(150),
        max_backoff: Duration::from_millis(50),
        connect_timeout: Duration::from_secs(2),
        ..Timing::default()
    }
}

/// The `userActivity` of a query, if any.
fn query_activity(query: &str) -> Option<Value> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == "userActivity")
        .and_then(|(_, value)| serde_json::from_str::<Value>(&value).ok())
}

/// The activity's correlation vector, after asserting it is active.
fn active_cv(activity: Option<Value>) -> String {
    assert_eq!(
        activity.as_ref().and_then(|a| a.get("state")),
        Some(&json!("active")),
        "{activity:?} is not an active user activity"
    );
    activity.unwrap()["cv"].as_str().unwrap().to_owned()
}

/// `args[0]` of a `user.activity` frame.
fn frame_activity(frame: &str) -> Option<Value> {
    let packet = teams_realtime::sio::Packet::decode(frame)?;
    let (name, args) = packet.event_parts()?;
    (name == "user.activity").then(|| args[0].clone())
}

impl Harness {
    async fn next(&mut self, wanted: impl Fn(&RealtimeEvent) -> bool) -> RealtimeEvent {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = self.events.recv().await.expect("run loop ended");
                if wanted(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("event did not arrive")
    }

    async fn frame(&self, wanted: impl Fn(&str) -> bool) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(frame) = self.fake.seen().frames.into_iter().find(|f| wanted(f)) {
                    return frame;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("frame not sent")
    }
}

#[tokio::test]
async fn connects_registers_and_answers_pushed_requests() {
    let mut h = start(Timing::default()).await;
    let connected = h
        .next(|e| matches!(e, RealtimeEvent::Connected { .. }))
        .await;
    assert_eq!(
        connected,
        RealtimeEvent::Connected {
            surl: h.fake.surl().trim_end_matches('/').to_owned()
        }
    );
    assert_eq!(
        h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
            .await,
        RealtimeEvent::Registered { ttl: 3600 }
    );

    let seen = h.fake.seen();
    let allocation = &seen.allocations[0];
    for part in [
        "cor_id=session-1",
        "epid=endpoint-1",
        "con_num=",
        "tc=%7B%22cv%22",
    ] {
        assert!(allocation.contains(part), "{allocation} lacks {part}");
    }
    assert!(seen.credentials.iter().all(|c| c == "Bearer ic3"));
    let registration = &seen.registrations[0];
    assert_eq!(registration["registrationId"], "endpoint-1");
    assert_eq!(registration["clientDescription"]["appId"], "SkypeSpacesWeb");
    assert_eq!(
        registration["clientDescription"]["templateKey"],
        "SkypeSpacesWeb_2.6"
    );
    assert_eq!(
        registration["transports"]["TROUTER"][0]["path"],
        h.fake.surl()
    );
    assert_eq!(registration["transports"]["TROUTER"][0]["ttl"], 3600);
    // The web calling stack never reports an activity on its Trouter.
    assert_eq!(query_activity(&seen.handshakes[0]), None);
    assert!(seen.frames.iter().all(|f| !f.contains("user.activity")));

    let id = h.fake.push(
        "POST",
        "/callAgent/s1/u1/call/progress/",
        json!({"MS-CV": "abc", "Content-Type": "application/json"}),
        "{\"callNotification\":{}}",
    );
    let RealtimeEvent::Request(request) = h.next(|e| matches!(e, RealtimeEvent::Request(_))).await
    else {
        unreachable!()
    };
    assert_eq!(request.path, "/callAgent/s1/u1/call/progress/");
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(request.body, "{\"callNotification\":{}}");
    let answer = h
        .frame(|f| f.starts_with("3:::") && f.contains("\"status\""))
        .await;
    let answer: Value = serde_json::from_str(&answer[4..]).unwrap();
    assert_eq!(answer["id"], id);
    assert_eq!(answer["status"], 200);
    assert_eq!(answer["headers"]["MS-CV"], "abc.0");

    h.stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), h.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.fake.seen().unregistrations, ["endpoint-1"]);
}

#[tokio::test]
async fn reconnects_with_cached_parameters_after_a_disconnect_or_a_lost_ping() {
    let mut h = start(fast()).await;
    h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
        .await;
    // Heartbeats are echoed and pings acknowledged: the session stays up.
    h.fake.send("2::");
    h.frame(|f| f == "2::").await;
    h.frame(|f| f.contains("\"ping\"")).await;

    h.fake.send("0::dup");
    let RealtimeEvent::Disconnected { reason, .. } = h
        .next(|e| matches!(e, RealtimeEvent::Disconnected { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("dup"), "{reason}");
    h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
        .await;
    let seen = h.fake.seen();
    assert_eq!(seen.allocations.len(), 2);
    // The second allocation replays the opaque connect parameters.
    assert!(seen.allocations[1].contains("se=9999999999999"));
    assert!(seen.allocations[1].contains("v=v4"));
    assert_eq!(seen.registrations.len(), 2);

    h.fake.ack_events(false);
    let RealtimeEvent::Disconnected { reason, .. } = h
        .next(|e| matches!(e, RealtimeEvent::Disconnected { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("Ping"), "{reason}");
    h.fake.ack_events(true);
    h.next(|e| matches!(e, RealtimeEvent::Connected { .. }))
        .await;
    h.stop.send(true).unwrap();
}

#[tokio::test]
async fn server_requested_reconnection_and_message_loss() {
    let mut h = start(fast()).await;
    h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
        .await;
    h.fake.send(format!(
        "5:::{}",
        json!({"name": "trouter.message_loss", "args": [{"droppedIndicators": [{"tag": "messaging", "etag": "e"}]}]})
    ));
    assert_eq!(
        h.next(|e| matches!(e, RealtimeEvent::MessageLoss { .. }))
            .await,
        RealtimeEvent::MessageLoss {
            tags: vec!["messaging".into()]
        }
    );
    h.frame(|f| f.contains("trouter.processed_message_loss"))
        .await;

    h.fake.send(format!(
        "5:::{}",
        json!({"name": "trouter.reconnect", "args": [{"target": "self"}]})
    ));
    let RealtimeEvent::Disconnected { retry_in, .. } = h
        .next(|e| matches!(e, RealtimeEvent::Disconnected { .. }))
        .await
    else {
        unreachable!()
    };
    assert_eq!(retry_in, Duration::ZERO);
    h.next(|e| matches!(e, RealtimeEvent::Connected { .. }))
        .await;
    assert_eq!(h.fake.seen().sockets, 2);

    h.fake.send("0::{\"reason\":\"skypetoken-deprecated\"}");
    assert!(matches!(
        h.next(|e| matches!(e, RealtimeEvent::Fatal(_))).await,
        RealtimeEvent::Fatal(_)
    ));
    tokio::time::timeout(Duration::from_secs(5), h.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn pings_every_few_seconds_while_a_call_is_active() {
    let mut h = start(Timing::default()).await;
    h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
        .await;
    // Default interval is 40 s: no ping yet.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!h.fake.seen().frames.iter().any(|f| f.contains("\"ping\"")));
    h.in_call.set(true);
    tokio::time::timeout(Duration::from_secs(7), h.frame(|f| f.contains("\"ping\"")))
        .await
        .expect("no ping within the in-call interval");
    h.stop.send(true).unwrap();
}

#[tokio::test]
async fn falls_back_to_xhr_polling_when_websocket_is_not_offered() {
    let mut h = start_messaging(Timing::default(), true).await;
    h.next(|e| matches!(e, RealtimeEvent::Connected { .. }))
        .await;
    h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
        .await;
    let seen = h.fake.seen();
    assert_eq!(seen.origins[0], "https://teams.microsoft.com");
    assert!(seen.polls >= 1);
    assert!(
        seen.frames.iter().all(|f| !f.contains("user.activity")),
        "no events over polling"
    );
    active_cv(query_activity(&seen.handshakes[0]));
    // The opening poll precedes `trouter.connected`; later ones say the session is up.
    assert!(!seen.poll_queries[0].contains("connected=true"));

    // Heartbeats are answered over POST, and pushed requests still arrive and get answered.
    h.fake.send("2::");
    h.frame(|f| f == "2::").await;
    let id = h.fake.push("POST", "/messaging", json!({}), "{}");
    let RealtimeEvent::Request(request) = h.next(|e| matches!(e, RealtimeEvent::Request(_))).await
    else {
        unreachable!()
    };
    assert_eq!(request.path, "/messaging");
    assert!(h.fake.seen().poll_queries.last().unwrap().contains("connected=true"));
    let answer = h
        .frame(|f| f.starts_with("3:::") && f.contains("\"status\""))
        .await;
    let answer: Value = serde_json::from_str(&answer[4..]).unwrap();
    assert_eq!(answer["id"], id);
    h.stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), h.task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        h.fake.seen().frames.iter().any(|f| f.starts_with("0::")),
        "disconnect sent on stop"
    );
}

#[tokio::test]
async fn reports_the_activity_twice_with_a_growing_correlation_vector_and_renews_an_unacknowledged_one() {
    let timing = Timing {
        user_activity_resend: Duration::from_millis(100),
        user_activity_timeout: Duration::from_millis(300),
        // Pings unanswered too would end the connection at the same moment.
        ping_interval: Duration::from_secs(5),
        ..fast()
    };
    let mut h = start_messaging(timing, false).await;
    h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
        .await;
    let query = active_cv(query_activity(&h.fake.seen().handshakes[0]));
    let (base, extension) = query.rsplit_once('.').unwrap();
    assert_eq!(base.len(), 22, "{query}");
    assert_eq!(extension, "1");
    // The second report follows the first's acknowledgement, the vector extended each time.
    h.frame(|f| frame_activity(f).is_some_and(|a| a["cv"] == format!("{base}.3")))
        .await;
    let sent: Vec<String> = h.fake.seen().frames.iter().filter_map(|f| frame_activity(f)).map(|a| a["cv"].as_str().unwrap().to_owned()).collect();
    assert_eq!(sent, [format!("{base}.2"), format!("{base}.3")]);

    // Without an acknowledgement the connection is renewed, with a new vector.
    h.fake.ack_events(false);
    h.fake.send("0::dup");
    h.next(|e| matches!(e, RealtimeEvent::Connected { .. })).await;
    let RealtimeEvent::Disconnected { reason, .. } = h
        .next(|e| matches!(e, RealtimeEvent::Disconnected { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("activit"), "{reason}");
    let renewed = active_cv(query_activity(&h.fake.seen().handshakes[1]));
    assert!(!renewed.starts_with(base), "{renewed}");
    h.stop.send(true).unwrap();
}

#[tokio::test]
async fn a_wake_up_checks_the_live_socket_at_once() {
    let mut h = start_messaging(Timing::default(), false).await;
    h.next(|e| matches!(e, RealtimeEvent::Registered { .. }))
        .await;
    assert!(!h.fake.seen().frames.iter().any(|f| f.contains("\"ping\"")));
    h.wake.notify_one();
    tokio::time::timeout(Duration::from_secs(2), h.frame(|f| f.contains("\"ping\"")))
        .await
        .expect("no ping after the wake-up");
    h.stop.send(true).unwrap();
}
