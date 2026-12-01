//! # accord-core
//!
//! Multi-account Matrix backend. One [`AccountManager`] owns any number of accounts, each with
//! its own `matrix_sdk::Client`, stores and sync loop, and merges them into:
//!
//! * a [`UnifiedInbox`] (all rooms of all accounts, filtered and sorted), and
//! * a [`NotificationRouter`] (one notification pipeline, de-duplicated across accounts).
//!
//! The crate is UI-agnostic and runs on tokio.

#![recursion_limit = "256"]

mod account;
mod auth;
pub mod beeper;
pub mod bridge;
mod calls;
mod client;
mod config;
mod emotes;
mod encryption;
mod error;
mod inbox;
mod links;
mod manager;
pub mod media;
mod members;
mod notifications;
mod push;
mod room_ops;
mod rooms;
mod runtime;
mod session;
mod settings;
mod spaces;
mod timeline;
mod tls;

pub use account::{Account, AccountState, AccountSummary, MessageSendStatus, SyncMode};
pub use auth::{loopback_redirect, IdentityProvider, LoginMethods, PendingLogin, QrLoginStep};
pub use beeper::{BridgeStatus, RemoteLogin};
pub use calls::{describe_capabilities, widget_url, CallSession, Widget, ELEMENT_CALL_URL};
pub use config::{BackendConfig, OAuthClientConfig, SyncPreference};
pub use emotes::{html_with_emotes, Emote, EmotePack};
pub use encryption::{EncryptionStatus, LinkDeviceStep, CAN_SCAN_QR, IdentityWarning, RecoveryStatus, SasEmoji, VerificationOutcome};
pub use error::{Error, Result};
pub use inbox::{AccountUnread, InboxFilter, NetworkSummary, RoomRead, UnifiedInbox, UnreadTotals};
pub use links::{consent_uri, parse_matrix_link, MatrixLink};
pub use manager::{AccountManager, BackendEvent};
pub use members::{KnockInfo, MemberInfo, RoomPermissions, RoomSettings};
pub use notifications::{
    DisplayNotification, IncomingNotification, NotificationKind, NotificationLine, NotificationResponse,
    NotificationRouter, NotificationSink,
};
pub use push::{
    discover_unifiedpush_gateway, unifiedpush_gateway_candidate, PushConfig, PushPayload, PushRegistrations,
    UNIFIEDPUSH_FALLBACK_GATEWAY,
};
pub use room_ops::{PublicRoom, UserSearchResult};
pub use rooms::{
    message_body as rooms_message_body, Membership, MessagePreview, RoomKey, RoomNotificationMode, RoomSummary,
};
pub use runtime::Backend;
pub use settings::{
    normalize_status, policy_matches_glob, DeviceInfo, ModerationPolicyList, PresenceInfo, PushRuleSnapshot,
    PushRuleToggle,
};
pub use spaces::SpaceEntry;
pub use timeline::{
    escape_html, html_to_plain, osm_tile_url, parse_geo_uri, LiveBeacon, PollSummary, RoomTimeline, SearchHit,
    UrlPreview,
};

pub use accord_store::{self as store, AccountId, AccountKind, AccountMeta, NotificationOverride, Paths};
/// Re-exported so the UI can use SDK types (timeline items, verification flows) directly.
pub use matrix_sdk;
pub use matrix_sdk_ui;
