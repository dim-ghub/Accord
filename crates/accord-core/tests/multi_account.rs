//! Two accounts on two mock homeservers, signed in at the same time.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use accord_core::{
    store::MemorySecretStore, AccountManager, AccountState, BackendConfig, DisplayNotification, Error, InboxFilter,
    NotificationSink, Paths, RoomKey, SyncPreference,
};
use matrix_sdk::{
    ruma::{event_id, room_id, user_id, MilliSecondsSinceUnixEpoch, UInt},
    test_utils::mocks::MatrixMockServer,
};
use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder};
use serde_json::json;
use wiremock::{
    matchers::{method, path},
    Mock, ResponseTemplate,
};

#[derive(Default)]
struct Sink(Mutex<Vec<DisplayNotification>>, Mutex<Vec<RoomKey>>);

impl NotificationSink for Sink {
    fn show(&self, n: &DisplayNotification) {
        self.0.lock().unwrap().push(n.clone());
    }
    fn dismiss(&self, key: &RoomKey, _id: u32) {
        self.1.lock().unwrap().push(key.clone());
    }
}

fn now() -> MilliSecondsSinceUnixEpoch {
    MilliSecondsSinceUnixEpoch::now()
}

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        if start.elapsed() > Duration::from_secs(20) {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A mock homeserver for `user`, whose first sync contains `rooms`.
async fn homeserver(user: &str, rooms: Vec<JoinedRoomBuilder>) -> MatrixMockServer {
    let server = MatrixMockServer::new().await;
    server.mock_versions().ok().mount().await;
    server.mock_get_login_types().ok().mount().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/client/v3/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": user,
            "access_token": format!("token-{user}"),
            "device_id": "ACCORDDEV",
        })))
        .mount(server.server())
        .await;
    Mock::given(method("POST"))
        .and(path("/_matrix/client/v3/logout"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(server.server())
        .await;
    server
        .mock_sync()
        .ok(move |b| {
            for r in rooms {
                b.add_joined_room(r);
            }
        })
        .up_to_n_times(1)
        .with_priority(1)
        .mount()
        .await;
    // Afterwards: empty long-poll responses.
    Mock::given(method("GET"))
        .and(path("/_matrix/client/v3/sync"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "next_batch": "later" }))
                .set_delay(Duration::from_millis(300)),
        )
        .with_priority(10)
        .mount(server.server())
        .await;
    server
}

fn config(dir: &std::path::Path, secrets: Arc<MemorySecretStore>) -> BackendConfig {
    let mut c = BackendConfig::new(Paths::under(dir), secrets);
    c.sync = SyncPreference::ForceClassic;
    c.notification_coalesce = Duration::from_millis(300);
    c
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_accounts_sync_notify_restore_and_remove() {
    let _ = tracing_subscriber::fmt().with_env_filter("accord_core=debug,warn").with_test_writer().try_init();
    let f = EventFactory::new();
    let ts = now();
    let bob = user_id!("@bob:example.org");

    // The same public room is joined from both accounts; the same event arrives twice.
    let me_a = user_id!("@me:beeper.test");
    let me_b = user_id!("@me:matrix.test");
    let shared = |me: &matrix_sdk::ruma::UserId| {
        JoinedRoomBuilder::new(room_id!("!shared:example.org"))
            .add_state_event(f.member(me).display_name("Me"))
            .add_state_event(f.member(bob).display_name("Bob"))
            .add_timeline_event(
                f.text_msg("hello both of you").sender(bob).event_id(event_id!("$shared1")).server_ts(ts),
            )
    };
    let wa = JoinedRoomBuilder::new(room_id!("!wa:beeper.local"))
        .add_state_event(f.member(me_a).display_name("Me"))
        .add_state_event(
            f.event(
                serde_json::from_value::<matrix_sdk::ruma::events::room::name::RoomNameEventContent>(
                    json!({"name": "Mum"}),
                )
                .unwrap(),
            )
            .sender(user_id!("@whatsappbot:beeper.local"))
            .state_key(""),
        )
        .add_timeline_event(
            f.text_msg("dinner at 7?")
                .sender(user_id!("@whatsapp_123:beeper.local"))
                .event_id(event_id!("$wa1"))
                .server_ts(MilliSecondsSinceUnixEpoch(ts.0 + UInt::from(1u32))),
        );

    let hs_a = homeserver("@me:beeper.test", vec![wa, shared(me_a)]).await;
    let hs_b = homeserver("@me:matrix.test", vec![shared(me_b)]).await;

    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::default());
    let mgr = AccountManager::new(config(dir.path(), secrets.clone())).unwrap();
    let sink = Arc::new(Sink::default());
    mgr.set_notification_sink(sink.clone());

    // --- sign in to both --------------------------------------------------------------------
    let login_a = mgr.begin_login(&hs_a.uri()).await.unwrap();
    assert!(login_a.methods.password && !login_a.methods.oauth);
    login_a.login_password("me", "pw").await.unwrap();
    let a = mgr.finish_login(login_a).await.unwrap();

    let t = Instant::now();
    let login_b = mgr.begin_login(&hs_b.uri()).await.unwrap();
    eprintln!("begin_login took {:?}", t.elapsed());
    login_b.login_password("me", "pw").await.unwrap();
    let b = mgr.finish_login(login_b).await.unwrap();
    assert_eq!(mgr.accounts().len(), 2);

    wait_for("both accounts syncing", || mgr.accounts().iter().all(|acc| acc.state() == AccountState::Syncing)).await;

    // --- unified inbox ----------------------------------------------------------------------
    wait_for("3 rooms in the inbox", || mgr.inbox().snapshot(&InboxFilter::default()).len() == 3).await;
    let rooms = mgr.inbox().snapshot(&InboxFilter::default());
    let shared_rows: Vec<_> = rooms.iter().filter(|r| r.key.room == "!shared:example.org").collect();
    assert_eq!(shared_rows.len(), 2, "one row per account");
    assert!(shared_rows.iter().all(|r| r.shared_with.len() == 1));
    let wa_row = rooms.iter().find(|r| r.key.room == "!wa:beeper.local").unwrap();
    assert_eq!(wa_row.key.account, a);
    assert_eq!(wa_row.name, "Mum");
    assert_eq!(wa_row.preview.as_ref().unwrap().body, "dinner at 7?");
    assert_eq!(rooms[0].key.room, "!wa:beeper.local", "most recent first");
    let only_b = mgr.inbox().snapshot(&InboxFilter { accounts: Some(vec![b]), ..Default::default() });
    assert_eq!(only_b.len(), 1);

    // --- notifications: shared event shows once ---------------------------------------------
    wait_for("2 notifications", || sink.0.lock().unwrap().len() >= 2).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let shown = sink.0.lock().unwrap().clone();
    assert_eq!(shown.len(), 2, "{shown:#?}");
    let shared_n = shown.iter().find(|n| n.key.room == "!shared:example.org").unwrap();
    assert_eq!(shared_n.key.account, a, "tie → first account in the rail");
    assert_eq!(shared_n.lines[0].body, "hello both of you");
    let wa_n = shown.iter().find(|n| n.key.room == "!wa:beeper.local").unwrap();
    assert_eq!(wa_n.title, "Mum");

    // --- same user twice is refused ---------------------------------------------------------
    let again = mgr.begin_login(&hs_b.uri()).await.unwrap();
    again.login_password("me", "pw").await.unwrap();
    assert!(matches!(mgr.finish_login(again).await, Err(Error::AlreadySignedIn { existing, .. }) if existing == b));

    // --- disable / enable -------------------------------------------------------------------
    mgr.set_enabled(&b, false).await.unwrap();
    assert_eq!(mgr.account(&b).unwrap().state(), AccountState::Disabled);
    assert!(mgr.inbox().snapshot(&InboxFilter { accounts: Some(vec![b]), ..Default::default() }).is_empty());
    mgr.update_meta(&a, |m| m.label = "Beeper".into()).await.unwrap();

    // --- restart: everything comes back from disk + secret store ----------------------------
    mgr.shutdown().await;
    drop(mgr);
    let mgr = AccountManager::new(config(dir.path(), secrets.clone())).unwrap();
    mgr.restore_all().await.unwrap();
    let accounts = mgr.summaries();
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0].meta.label, "Beeper");
    assert_eq!(accounts.iter().find(|s| s.meta.id == b).unwrap().state, AccountState::Disabled);
    wait_for("restored rooms", || {
        mgr.inbox().snapshot(&InboxFilter { accounts: Some(vec![a]), ..Default::default() }).len() == 2
    })
    .await;
    mgr.set_enabled(&b, true).await.unwrap();

    // --- remove: no data left behind --------------------------------------------------------
    let store_dir = mgr.config().paths.account_store_dir(&a);
    assert!(store_dir.exists());
    mgr.remove(&a, true).await.unwrap();
    assert!(!store_dir.exists());
    assert!(mgr.account(&a).is_err());
    assert!(accord_core::store::SecretStore::get(&*secrets, &a).unwrap().is_none());
    assert!(mgr.inbox().snapshot(&InboxFilter { accounts: Some(vec![a]), ..Default::default() }).is_empty());
    drop(mgr);
    let mgr = AccountManager::new(config(dir.path(), secrets)).unwrap();
    mgr.restore_all().await.unwrap();
    assert_eq!(mgr.accounts().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_token_moves_only_that_account_to_reauth() {
    let hs = MatrixMockServer::new().await;
    hs.mock_versions().ok().mount().await;
    hs.mock_get_login_types().ok().mount().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/client/v3/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": "@me:x.test", "access_token": "t", "device_id": "D"
        })))
        .mount(hs.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/_matrix/client/v3/sync"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "errcode": "M_UNKNOWN_TOKEN", "error": "revoked", "soft_logout": true
        })))
        .mount(hs.server())
        .await;
    let good = homeserver("@me:ok.test", vec![]).await;

    let dir = tempfile::tempdir().unwrap();
    let mgr = AccountManager::new(config(dir.path(), Arc::new(MemorySecretStore::default()))).unwrap();
    let p = mgr.begin_login(&hs.uri()).await.unwrap();
    p.login_password("me", "pw").await.unwrap();
    let bad = mgr.finish_login(p).await.unwrap();
    let p = mgr.begin_login(&good.uri()).await.unwrap();
    p.login_password("me", "pw").await.unwrap();
    let ok = mgr.finish_login(p).await.unwrap();

    wait_for("needs reauth", || {
        matches!(mgr.account(&bad).unwrap().state(), AccountState::NeedsReauth { soft_logout: true })
    })
    .await;
    wait_for("other account unaffected", || mgr.account(&ok).unwrap().state() == AccountState::Syncing).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn beeper_email_code_login_through_manager() {
    let api = wiremock::MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/user/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"request": "r1"})))
        .mount(&api)
        .await;
    Mock::given(method("POST"))
        .and(path("/user/login/email"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&api)
        .await;
    Mock::given(method("POST"))
        .and(path("/user/login/response"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"token": "the-jwt"})))
        .mount(&api)
        .await;

    let hs = homeserver("@me:beeper.com", vec![]).await;
    // The homeserver must receive a JWT login with Beeper's token.
    Mock::given(method("POST"))
        .and(path("/_matrix/client/v3/login"))
        .and(wiremock::matchers::body_partial_json(json!({"type": "org.matrix.login.jwt", "token": "the-jwt"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": "@me:beeper.com", "access_token": "bt", "device_id": "BD"
        })))
        .with_priority(1)
        .expect(1)
        .mount(hs.server())
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path(), Arc::new(MemorySecretStore::default()));
    cfg.beeper_api = api.uri();
    cfg.beeper_homeserver = hs.uri();
    let mgr = AccountManager::new(cfg).unwrap();

    let login = mgr.begin_login("beeper.com").await.unwrap();
    assert!(login.methods.beeper_email_code);
    assert_eq!(login.methods.kind, accord_core::AccountKind::Beeper);
    login.beeper_request_code("me@example.com").await.unwrap();
    login.beeper_submit_code("123456").await.unwrap();
    let id = mgr.finish_login(login).await.unwrap();
    let meta = mgr.account(&id).unwrap().meta();
    assert_eq!(meta.kind, accord_core::AccountKind::Beeper);
    assert_eq!(meta.label, "Beeper");
    assert_eq!(meta.user_id, "@me:beeper.com");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notification_reply_is_sent_from_the_right_account() {
    let f = EventFactory::new();
    let room = room_id!("!shared:example.org");
    let mk = |me: &'static str| {
        JoinedRoomBuilder::new(room)
            .add_state_event(f.member(<&matrix_sdk::ruma::UserId>::try_from(me).unwrap()))
            .add_timeline_event(
                f.text_msg("ping").sender(user_id!("@bob:example.org")).event_id(event_id!("$p")).server_ts(now()),
            )
    };
    let hs_a = homeserver("@me:a.test", vec![mk("@me:a.test")]).await;
    let hs_b = homeserver("@me:b.test", vec![mk("@me:b.test")]).await;
    hs_a.mock_room_send().ok(event_id!("$never")).never().mount().await;
    hs_b.mock_room_send().ok(event_id!("$reply")).mock_once().mount().await;
    for hs in [&hs_a, &hs_b] {
        // Unencrypted room: the server answers M_NOT_FOUND for the encryption state event.
        Mock::given(method("GET"))
            .and(wiremock::matchers::path_regex(r"^/_matrix/client/v3/rooms/.*/state/m.room.encryption/?$"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"errcode": "M_NOT_FOUND", "error": "none"})))
            .mount(hs.server())
            .await;
    }

    let dir = tempfile::tempdir().unwrap();
    let mgr = AccountManager::new(config(dir.path(), Arc::new(MemorySecretStore::default()))).unwrap();
    let mut ids = vec![];
    for hs in [&hs_a, &hs_b] {
        let p = mgr.begin_login(&hs.uri()).await.unwrap();
        p.login_password("me", "pw").await.unwrap();
        ids.push(mgr.finish_login(p).await.unwrap());
    }
    let b = ids[1];
    wait_for("room synced on b", || mgr.inbox().get(&RoomKey::new(b, room.to_owned())).is_some()).await;

    let res = mgr
        .handle_notification_response(accord_core::NotificationResponse::Reply {
            key: RoomKey::new(b, room.to_owned()),
            text: "pong".into(),
            in_reply_to: None,
        })
        .await;
    res.unwrap();
    // Sending goes through the send queue; give it a moment, then the mocks verify on drop.
    tokio::time::sleep(Duration::from_secs(2)).await;
    hs_a.verify().await;
    hs_b.verify().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removed_device_is_reported_and_reauth_signs_in_as_new_device() {
    use wiremock::matchers::header;
    let hs = MatrixMockServer::new().await;
    hs.mock_versions().ok().mount().await;
    hs.mock_get_login_types().ok().mount().await;
    // First login → token "old" on device OLD; second login → token "new" on device NEW.
    Mock::given(method("POST"))
        .and(path("/_matrix/client/v3/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": "@me:x.test", "access_token": "old", "device_id": "OLD"
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(hs.server())
        .await;
    Mock::given(method("POST"))
        .and(path("/_matrix/client/v3/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user_id": "@me:x.test", "access_token": "new", "device_id": "NEW"
        })))
        .with_priority(2)
        .mount(hs.server())
        .await;
    // The old device was deleted: its token is rejected with a hard logout.
    Mock::given(method("GET"))
        .and(path("/_matrix/client/v3/sync"))
        .and(header("authorization", "Bearer old"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "errcode": "M_UNKNOWN_TOKEN", "error": "Invalid access token", "soft_logout": false
        })))
        .mount(hs.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/_matrix/client/v3/sync"))
        .and(header("authorization", "Bearer new"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"next_batch": "s1"})).set_delay(Duration::from_millis(200)),
        )
        .mount(hs.server())
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mgr = AccountManager::new(config(dir.path(), Arc::new(MemorySecretStore::default()))).unwrap();
    let p = mgr.begin_login(&hs.uri()).await.unwrap();
    p.login_password("me", "pw").await.unwrap();
    let id = mgr.finish_login(p).await.unwrap();
    mgr.update_meta(&id, |m| m.label = "Work".into()).await.unwrap();

    let account = mgr.account(&id).unwrap();
    assert!(matches!(account.wait_ready(Duration::from_secs(10)).await, Err(Error::NeedsReauth(a)) if a == id));
    assert_eq!(account.state(), AccountState::NeedsReauth { soft_logout: false });

    let p = mgr.begin_reauth(&id).await.unwrap();
    p.login_password("me", "pw").await.unwrap();
    assert_eq!(mgr.finish_login(p).await.unwrap(), id, "same account, not a new one");
    let account = mgr.account(&id).unwrap();
    account.wait_ready(Duration::from_secs(10)).await.unwrap();
    assert_eq!(account.state(), AccountState::Syncing);
    assert_eq!(account.client().device_id().unwrap().as_str(), "NEW");
    assert_eq!(account.meta().label, "Work", "settings survive re-auth");
    assert_eq!(mgr.accounts().len(), 1);
}
