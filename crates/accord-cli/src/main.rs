//! `accord-cli`: drive the backend without a UI.
//!
//! ```text
//! accord-cli login matrix.org          # OAuth in the browser (or password)
//! accord-cli login beeper.com          # email code
//! accord-cli accounts
//! accord-cli rooms --unread --network whatsapp
//! accord-cli tail --desktop            # live notifications from every account
//! accord-cli send 1 '!room:matrix.org' 'hello **world**'
//! accord-cli e2ee 1 --recover 'EsT0 ...'
//! accord-cli verify 2                  # emoji verification with your phone
//! ```

use std::{io::Write, sync::Arc, time::Duration};

use accord_core::{
    AccountManager, AccountState, BackendConfig, BackendEvent, InboxFilter, NotificationOverride, Paths, RoomKey,
};
use accord_store::{EncryptedFileSecretStore, KeyringSecretStore, SecretStore};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "accord-cli", about = "Headless harness for the Accord multi-account Matrix backend")]
struct Cli {
    /// Use this directory for all data instead of the XDG locations.
    #[arg(long, global = true)]
    data_dir: Option<std::path::PathBuf>,
    /// Store secrets in an encrypted file instead of the OS keyring.
    #[arg(long, global = true)]
    secrets_file: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Add an account.
    Login { server: String },
    /// Sign an account in again after its session was revoked.
    Reauth { account: usize },
    /// List accounts.
    Accounts,
    /// List rooms of all accounts (the unified inbox).
    Rooms {
        #[arg(long)]
        account: Option<usize>,
        #[arg(long)]
        network: Option<String>,
        #[arg(long)]
        unread: bool,
        #[arg(long)]
        dms: bool,
        #[arg(long)]
        search: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Bridged networks present across accounts.
    Networks,
    /// Top-level spaces of all accounts.
    Spaces,
    /// Run and print notifications / state changes.
    Tail {
        /// Also show freedesktop notifications.
        #[arg(long)]
        desktop: bool,
    },
    /// Send a message.
    Send { account: usize, room: String, text: String },
    /// Print recent messages of a room.
    History {
        account: usize,
        room: String,
        #[arg(long, default_value_t = 20)]
        count: u16,
    },
    /// Verify this device with emoji, from another signed-in device (e.g. your phone).
    Verify {
        account: usize,
        /// Wait for a request started on the other device instead of sending one.
        #[arg(long)]
        wait: bool,
    },
    /// Show / fix end-to-end encryption.
    E2ee {
        account: usize,
        #[arg(long)]
        recover: Option<String>,
        #[arg(long)]
        enable_recovery: bool,
    },
    /// Account settings.
    Set {
        account: usize,
        #[arg(long)]
        label: Option<String>,
        /// default | mentions | off
        #[arg(long)]
        notifications: Option<String>,
        #[arg(long)]
        enabled: Option<bool>,
    },
    /// Remove an account and its local data.
    Remove {
        account: usize,
        /// Also sign the device out on the server.
        #[arg(long)]
        logout: bool,
    },
}

fn prompt(label: &str) -> String {
    print!("{label}");
    std::io::stdout().flush().ok();
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).ok();
    s.trim().to_owned()
}

fn secret_store(paths: &Paths, force_file: bool) -> Arc<dyn SecretStore> {
    if !force_file {
        match KeyringSecretStore::platform() {
            Ok(k) => return Arc::new(k),
            Err(e) => eprintln!("OS keyring unavailable ({e}); falling back to an encrypted file."),
        }
    }
    let pass = rpassword::prompt_password("Passphrase for Accord's secrets file: ").unwrap_or_default();
    match EncryptedFileSecretStore::open(paths.secrets_file(), &pass) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn account_at(mgr: &AccountManager, n: usize) -> Arc<accord_core::Account> {
    match mgr.accounts().into_iter().nth(n.saturating_sub(1)) {
        Some(a) => a,
        None => {
            eprintln!("no account #{n}; see `accord-cli accounts`");
            std::process::exit(2);
        }
    }
}

/// Show the SAS emojis and ask whether they match the other device.
async fn confirm_emojis(emojis: Vec<accord_core::SasEmoji>) -> bool {
    println!("\nDo these emojis match the ones on your other device?\n");
    println!("  {}", emojis.iter().map(|e| e.symbol.as_str()).collect::<Vec<_>>().join("   "));
    println!("  {}\n", emojis.iter().map(|e| e.description.as_str()).collect::<Vec<_>>().join(" · "));
    let answer = tokio::task::spawn_blocking(|| prompt("Match? [y/N] ")).await.unwrap_or_default();
    matches!(answer.to_lowercase().as_str(), "y" | "yes")
}

/// The account at rail position `n`, once it has started. Fails with a clear message when the
/// server has signed it out.
async fn ready(mgr: &AccountManager, n: usize) -> accord_core::Result<Arc<accord_core::Account>> {
    let a = account_at(mgr, n);
    match a.wait_ready(Duration::from_secs(60)).await {
        Err(accord_core::Error::NeedsReauth(_)) => {
            let m = a.meta();
            Err(accord_core::Error::Other(format!(
                "{} ({}) was signed out on the server. Run `accord-cli reauth {n}` to sign in again.",
                m.label, m.user_id
            )))
        }
        Err(e) => Err(e),
        Ok(()) => Ok(a),
    }
}

async fn wait_synced(mgr: &AccountManager, secs: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < deadline {
        let all = mgr.accounts().iter().all(|a| !matches!(a.state(), AccountState::Initialising));
        if all && !mgr.accounts().is_empty() {
            // Sliding sync loads the room list in pages; wait until the inbox stops changing.
            let mut last = mgr.inbox().subscribe().get();
            loop {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let now = mgr.inbox().subscribe().get();
                if now == last || tokio::time::Instant::now() >= deadline {
                    return;
                }
                last = now;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn do_login(mgr: &AccountManager, pending: accord_core::PendingLogin) -> accord_core::Result<()> {
    let m = pending.methods.clone();
    if m.beeper_email_code {
        let email = prompt("Beeper email: ");
        pending.beeper_request_code(&email).await?;
        let code = prompt("Code from the email: ");
        pending.beeper_submit_code(&code).await?;
    } else if m.oauth {
        let (redirect, waiter) = accord_core::loopback_redirect().await?;
        let url = pending.oauth_start(redirect).await?;
        println!("Open this URL to sign in:\n\n  {url}\n");
        let query = waiter.await.ok_or_else(|| accord_core::Error::Other("browser redirect never arrived".into()))?;
        pending.oauth_finish(&query.0).await?;
    } else if m.password {
        let user = prompt("Username: ");
        let pass = rpassword::prompt_password("Password: ").unwrap_or_default();
        pending.login_password(&user, &pass).await?;
    } else if m.sso {
        let (redirect, waiter) = accord_core::loopback_redirect().await?;
        let url = pending.sso_start(&redirect, m.identity_providers.first().map(|p| p.id.as_str())).await?;
        println!("Open this URL to sign in:\n\n  {url}\n");
        let query = waiter.await.ok_or_else(|| accord_core::Error::Other("browser redirect never arrived".into()))?;
        pending.sso_finish(&query.0).await?;
    } else {
        return Err(accord_core::Error::Unsupported("any login method Accord knows"));
    }
    let id = mgr.finish_login(pending).await?;
    println!("Signed in as {} ({id})", mgr.account(&id)?.meta().user_id);
    Ok(())
}

fn state_str(s: &AccountState) -> String {
    match s {
        AccountState::Initialising => "starting".into(),
        AccountState::Syncing => "syncing".into(),
        AccountState::Offline => "offline".into(),
        AccountState::NeedsReauth { .. } => "NEEDS SIGN-IN (accord-cli reauth N)".into(),
        AccountState::Disabled => "disabled".into(),
        AccountState::Error(e) => format!("error: {e}"),
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        // Quiet by default: the SDK logs a lot of expected noise (undecryptable history before the
        // device is verified, first-sync races). Use RUST_LOG=info,matrix_sdk=debug to see it.
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "error,accord_core=info,accord_notify=info,matrix_sdk::latest_events=off,matrix_sdk_crypto::machine=error,matrix_sdk::event_cache::redecryptor=error,matrix_sdk_ui::timeline::controller::aggregations=error,matrix_sdk::http_client=off,gpui_component::theme::mono_font=error,gpui::text_system=error".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let paths = match &cli.data_dir {
        Some(d) => Paths::under(d),
        None => Paths::platform_default().expect("no XDG dirs; pass --data-dir"),
    };
    let secrets = secret_store(&paths, cli.secrets_file);
    let mgr = AccountManager::new(BackendConfig::new(paths, secrets)).expect("load registry");
    if let Err(e) = run(&mgr, cli.cmd).await {
        eprintln!("error: {e}");
        mgr.shutdown().await;
        std::process::exit(1);
    }
    mgr.shutdown().await;
}

async fn run(mgr: &Arc<AccountManager>, cmd: Cmd) -> accord_core::Result<()> {
    if !matches!(cmd, Cmd::Login { .. }) {
        mgr.restore_all().await?;
    }
    match cmd {
        Cmd::Login { server } => {
            mgr.restore_all().await?;
            let host = server.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/');
            for s in mgr.summaries() {
                if s.meta.user_id.ends_with(&format!(":{host}")) {
                    println!(
                        "Note: {} is already signed in. Use `reauth` if it needs signing in again.",
                        s.meta.user_id
                    );
                }
            }
            let pending = mgr.begin_login(&server).await?;
            do_login(mgr, pending).await?;
        }
        Cmd::Reauth { account } => {
            let a = account_at(mgr, account);
            let _ = a.wait_ready(Duration::from_secs(30)).await;
            match a.state() {
                AccountState::NeedsReauth { soft_logout: false } => println!(
                    "This device was removed on the server, so Accord will sign in as a new device. \
                     Verify it afterwards with `accord-cli verify {account}` to read encrypted history."
                ),
                AccountState::NeedsReauth { soft_logout: true } => {}
                _ => println!("Note: {} still has a valid session; signing in again anyway.", a.meta().user_id),
            }
            let pending = mgr.begin_reauth(&a.id()).await?;
            do_login(mgr, pending).await?;
        }
        Cmd::Accounts => {
            for a in mgr.accounts() {
                let _ = a.wait_ready(Duration::from_secs(15)).await;
            }
            for (i, s) in mgr.summaries().iter().enumerate() {
                println!(
                    "{:>2}. {:<12} {:<28} {:?}/{:?}  {}",
                    i + 1,
                    s.meta.label,
                    s.meta.user_id,
                    s.meta.kind,
                    s.sync_mode,
                    state_str(&s.state)
                );
            }
        }
        Cmd::Rooms { account, network, unread, dms, search, limit } => {
            wait_synced(mgr, 60).await;
            let filter = InboxFilter {
                accounts: account.map(|n| vec![account_at(mgr, n).id()]),
                network,
                unread_only: unread,
                dms_only: dms,
                query: search,
                ..Default::default()
            };
            let labels: std::collections::HashMap<_, _> =
                mgr.accounts().iter().map(|a| (a.id(), a.meta().label)).collect();
            for r in mgr.inbox().snapshot(&filter).into_iter().take(limit) {
                let badge = if r.unread_mentions > 0 {
                    format!("@{}", r.unread_mentions)
                } else if r.unread_notifications > 0 {
                    r.unread_notifications.to_string()
                } else {
                    String::new()
                };
                let net = r.bridge.as_ref().map(|b| b.network_name.as_str()).unwrap_or("Matrix");
                let preview = r
                    .preview
                    .as_ref()
                    .map(|p| format!("{}: {}", p.sender_name.as_deref().unwrap_or(&p.sender), p.body))
                    .unwrap_or_default();
                println!(
                    "{:>4} [{:<10}] {:<22} {:<34} {}  {}",
                    badge,
                    labels.get(&r.key.account).map(String::as_str).unwrap_or("?"),
                    net,
                    r.name.chars().take(34).collect::<String>(),
                    r.key.room,
                    preview.chars().take(60).collect::<String>()
                );
            }
            let t = mgr.inbox().totals();
            println!(
                "\n{} unread rooms, {} notifications, {} mentions, {} invites",
                t.rooms, t.notifications, t.mentions, t.invites
            );
        }
        Cmd::Networks => {
            wait_synced(mgr, 60).await;
            for n in mgr.inbox().networks(None) {
                println!("{:<16} {:>5} rooms  {:>4} unread", n.name, n.rooms, n.unread_rooms);
            }
        }
        Cmd::Spaces => {
            wait_synced(mgr, 60).await;
            for s in mgr.all_spaces().await {
                println!("{:<32} {:>4} rooms  {}", s.name, s.children_count, s.key.room);
            }
        }
        Cmd::Tail { desktop } => {
            let (resp_tx, resp_rx) = accord_notify::response_channel();
            if desktop {
                #[cfg(all(target_os = "linux", not(target_os = "android")))]
                mgr.set_notification_sink(Arc::new(accord_notify::FreedesktopSink::new("Accord", resp_tx.clone())));
            }
            tokio::spawn(accord_notify::pump_responses(mgr.clone(), resp_rx));
            let mut notes = mgr.notifications().subscribe();
            let mut events = mgr.subscribe();
            let mut seen_flows = std::collections::HashSet::new();
            println!("Listening on {} account(s). Ctrl-C to stop.", mgr.accounts().len());
            loop {
                tokio::select! {
                    Ok(n) = notes.recv() => {
                        let last = n.lines.last().map(|l| format!("{}: {}", l.sender_name, l.body)).unwrap_or_default();
                        println!("🔔 {} ({})  {}", n.title, n.subtitle(), last);
                    }
                    Ok(e) = events.recv() => match e {
                        BackendEvent::IncomingCall { caller, room_name, video, .. } => {
                            println!("📞 {caller} is calling ({}) in {room_name}", if video { "video" } else { "voice" });
                        }
                        BackendEvent::CallEnded { .. } => {}
                        BackendEvent::AccountStateChanged { account, state } => {
                            let label = mgr.account(&account).map(|a| a.meta().label).unwrap_or_default();
                            println!("• {label}: {}", state_str(&state));
                        }
                        BackendEvent::VerificationRequested { account, user_id, flow_id } => {
                            // Clients often send the same request more than once; answer each flow once.
                            if !seen_flows.insert(flow_id.clone()) {
                                continue;
                            }
                            let Ok(a) = mgr.account(&account) else { continue };
                            println!("• verification requested by {user_id} on {}", a.meta().label);
                            tokio::spawn(async move {
                                let Some(request) = a.verification_request(&user_id, &flow_id).await else {
                                    println!("• that verification request is no longer available");
                                    return;
                                };
                                match a.run_verification(request, confirm_emojis).await {
                                    Ok(outcome) => println!("• verification on {}: {outcome:?}", a.meta().label),
                                    Err(e) => println!("• verification failed: {e}"),
                                }
                            });
                        }
                        BackendEvent::Error { message, .. } => println!("• error: {message}"),
                        BackendEvent::OpenRoom(k) => println!("• open {k}"),
                        BackendEvent::AccountsChanged => {}
                    },
                    _ = tokio::signal::ctrl_c() => break,
                }
            }
        }
        Cmd::Send { account, room, text } => {
            let a = ready(mgr, account).await?;
            let room_id = accord_core::matrix_sdk::ruma::OwnedRoomId::try_from(room.as_str())
                .map_err(|e| accord_core::Error::Invalid(e.to_string()))?;
            wait_synced(mgr, 60).await;
            let tl = a.timeline(&room_id).await?;
            tl.send_text(&text).await?;
            // Wait for the send queue to flush.
            tokio::time::sleep(Duration::from_secs(3)).await;
            println!("sent to {}", RoomKey::new(a.id(), room_id));
        }
        Cmd::History { account, room, count } => {
            let a = ready(mgr, account).await?;
            let room_id = accord_core::matrix_sdk::ruma::OwnedRoomId::try_from(room.as_str())
                .map_err(|e| accord_core::Error::Invalid(e.to_string()))?;
            wait_synced(mgr, 60).await;
            let tl = a.timeline(&room_id).await?;
            tl.paginate_back(count).await?;
            let (items, _) = tl.subscribe().await;
            for item in items.iter() {
                if let Some(ev) = item.as_event() {
                    let body = ev
                        .content()
                        .as_message()
                        .map(|m| {
                            accord_core::matrix_sdk::ruma::events::room::message::MessageType::body(m.msgtype())
                                .to_owned()
                        })
                        .unwrap_or_else(|| "(non-message event)".into());
                    println!("{:<24} {}", ev.sender().as_str(), body);
                }
            }
        }
        Cmd::Verify { account, wait } => {
            let a = ready(mgr, account).await?;
            let mut events = mgr.subscribe();
            wait_synced(mgr, 60).await;
            let request = if wait {
                println!("Waiting: start verification of \"Accord on Linux\" on your other device…");
                loop {
                    match events.recv().await {
                        Ok(BackendEvent::VerificationRequested { account: id, user_id, flow_id }) if id == a.id() => {
                            if let Some(r) = a.verification_request(&user_id, &flow_id).await {
                                break r;
                            }
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(_) => return Err(accord_core::Error::Other("event stream closed".into())),
                    }
                }
            } else {
                let r = a.request_self_verification().await?;
                println!("Sent a verification request. Accept it on your other device (e.g. your phone).");
                r
            };
            let outcome = a.run_verification(request, confirm_emojis).await?;
            println!("{outcome:?}");
            if outcome == accord_core::VerificationOutcome::Verified {
                println!("Fetching encryption secrets and key backup from your other device…");
                tokio::time::sleep(Duration::from_secs(8)).await;
                println!("{:#?}", a.encryption_status().await?);
            }
        }
        Cmd::E2ee { account, recover, enable_recovery } => {
            let a = ready(mgr, account).await?;
            if let Some(key) = recover {
                a.recover(&key).await?;
                println!("recovered");
            }
            if enable_recovery {
                let key = a.enable_recovery(None).await?;
                println!("Recovery key (store it safely):\n\n  {key}\n");
            }
            println!("{:#?}", a.encryption_status().await?);
        }
        Cmd::Set { account, label, notifications, enabled } => {
            let a = account_at(mgr, account);
            let ov = match notifications.as_deref() {
                None => None,
                Some("default") => Some(NotificationOverride::Default),
                Some("mentions") => Some(NotificationOverride::MentionsOnly),
                Some("off") => Some(NotificationOverride::Off),
                Some(o) => return Err(accord_core::Error::Invalid(format!("unknown notification level {o}"))),
            };
            mgr.update_meta(&a.id(), |m| {
                if let Some(l) = label {
                    m.label = l;
                }
                if let Some(o) = ov {
                    m.notifications = o;
                }
            })
            .await?;
            if let Some(e) = enabled {
                mgr.set_enabled(&a.id(), e).await?;
            }
            println!("{:#?}", mgr.account(&a.id())?.meta());
        }
        Cmd::Remove { account, logout } => {
            let a = account_at(mgr, account);
            let user = a.meta().user_id;
            mgr.remove(&a.id(), logout).await?;
            println!("removed {user}");
        }
    }
    Ok(())
}
