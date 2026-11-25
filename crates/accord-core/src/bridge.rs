//! Bridge detection (mostly for Beeper, but works for any mautrix/half-shot bridge).
//!
//! Source of truth is the `m.bridge` (MSC2346) or legacy `uk.half-shot.bridge` state event.
//! For Beeper accounts we fall back to recognising bridge ghost user IDs
//! (`@whatsapp_123:beeper.local`, `@signal_…:beeper.local`, …) among the room heroes.

use serde::{Deserialize, Serialize};

pub const BRIDGE_EVENT_TYPES: [&str; 2] = ["m.bridge", "uk.half-shot.bridge"];

/// What network a room is bridged to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BridgeInfo {
    /// Stable protocol id, lowercase (`whatsapp`, `signal`, `telegram`, `imessage`, `discord`…).
    pub protocol: String,
    /// Human name for the network ("WhatsApp").
    pub network_name: String,
    pub network_avatar: Option<String>,
    /// Remote chat id / name, when the bridge exposes them.
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    /// The bridge bot MXID.
    pub bot: Option<String>,
    /// True when this was guessed from user IDs rather than read from state.
    pub heuristic: bool,
    /// Beeper: a chat from someone you haven't talked to (`com.beeper.message_request` on the
    /// bridge info's channel); kept apart until you accept or reply.
    #[serde(default)]
    pub message_request: bool,
}

#[derive(Deserialize)]
struct Section {
    id: Option<String>,
    displayname: Option<String>,
    avatar_url: Option<String>,
    #[serde(rename = "com.beeper.message_request", default)]
    message_request: bool,
}

#[derive(Deserialize)]
struct BridgeContent {
    bridgebot: Option<String>,
    protocol: Option<Section>,
    channel: Option<Section>,
}

/// Parse an `m.bridge`-style state event content.
pub fn parse_bridge_content(content: &serde_json::Value) -> Option<BridgeInfo> {
    let c: BridgeContent = serde_json::from_value(content.clone()).ok()?;
    let protocol = c.protocol?;
    let id = protocol.id.or_else(|| protocol.displayname.clone())?.to_lowercase();
    Some(BridgeInfo {
        // Known networks get one name, so variants ("Google Messages (SMS)") share a pin.
        network_name: match network_display_name(&id) {
            known if known != normalise_protocol(&id) => known.to_owned(),
            _ => protocol.displayname.unwrap_or_else(|| network_display_name(&id).to_owned()),
        },
        network_avatar: protocol.avatar_url,
        channel_id: c.channel.as_ref().and_then(|c| c.id.clone()),
        message_request: c.channel.as_ref().is_some_and(|c| c.message_request),
        channel_name: c.channel.and_then(|c| c.displayname),
        bot: c.bridgebot,
        protocol: normalise_protocol(&id).to_owned(),
        heuristic: false,
    })
}

/// Map protocol id variants onto one canonical id.
pub fn normalise_protocol(id: &str) -> &str {
    match id {
        "whatsapp" | "whatsappgo" | "wa" => "whatsapp",
        "signal" | "signalgo" => "signal",
        "telegram" | "tg" => "telegram",
        "imessage" | "imessagego" | "imessagecloud" | "bluebubbles" => "imessage",
        "facebook" | "facebookgo" | "messenger" => "facebook",
        "instagram" | "instagramgo" => "instagram",
        "discord" | "discordgo" => "discord",
        "slack" | "slackgo" => "slack",
        // Google Messages bridges SMS and RCS under separate ids (`gmessages`, `gmessages-sms`…);
        // they're one network to the user.
        g if g.starts_with("gmessages") || g.starts_with("googlemessages") || g == "rcs" || g == "sms" => "gmessages",
        "googlechat" | "gchat" => "googlechat",
        "twitter" | "x" => "twitter",
        "linkedin" => "linkedin",
        "line" => "line",
        "irc" | "heisenbridge" => "irc",
        other => other,
    }
}

pub fn network_display_name(protocol: &str) -> &str {
    match normalise_protocol(protocol) {
        "whatsapp" => "WhatsApp",
        "signal" => "Signal",
        "telegram" => "Telegram",
        "imessage" => "iMessage",
        "facebook" => "Messenger",
        "instagram" => "Instagram",
        "discord" => "Discord",
        "slack" => "Slack",
        "gmessages" => "Google Messages",
        "googlechat" => "Google Chat",
        "twitter" => "X",
        "linkedin" => "LinkedIn",
        "line" => "LINE",
        "irc" => "IRC",
        other => other,
    }
}

/// Guess from a single user id. Handles `@whatsapp_123:beeper.local`, `@whatsappbot:…`,
/// `@telegram_123:…`, `@_discord_123:…` (appservice puppets) etc.
pub fn guess_from_user_id(user_id: &str) -> Option<BridgeInfo> {
    let local = user_id.strip_prefix('@')?.split(':').next()?;
    let local = local.trim_start_matches('_');
    let (prefix, is_bot) = match local.split_once('_') {
        Some((p, _)) => (p, false),
        None => (local.strip_suffix("bot")?, true),
    };
    let protocol = normalise_protocol(prefix);
    if network_display_name(protocol) == protocol {
        return None; // not a network we know; don't guess
    }
    Some(BridgeInfo {
        protocol: protocol.to_owned(),
        network_name: network_display_name(protocol).to_owned(),
        network_avatar: None,
        channel_id: None,
        channel_name: None,
        bot: is_bot.then(|| user_id.to_owned()),
        heuristic: true,
        message_request: false,
    })
}

/// Is this user a bridge bot / service account rather than a real participant?
pub fn is_bot(user_id: &str, bridge: Option<&BridgeInfo>, service_members: &[String]) -> bool {
    if bridge.and_then(|b| b.bot.as_deref()) == Some(user_id) || service_members.iter().any(|m| m == user_id) {
        return true;
    }
    let local = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or_default();
    local.ends_with("bot") && !local.contains('_')
}

/// Name for a bridged room that has no explicit `m.room.name`.
///
/// The Matrix naming algorithm counts every member, so a bridged 1:1 chat (you + bridge bot +
/// the remote contact's ghost) comes out as "Alice and 2 others". Here bots and our own user
/// are dropped first: one participant gives their name, a few are joined, more are summarised.
/// `participants` is `(user_id, display_name)`.
pub fn bridged_room_name(
    participants: &[(String, Option<String>)],
    own_user: &str,
    bridge: Option<&BridgeInfo>,
    service_members: &[String],
) -> Option<String> {
    let names: Vec<String> = bridged_participants(participants, own_user, bridge, service_members)
        .into_iter()
        .map(|(id, name)| name.unwrap_or(id))
        .collect();
    match names.len() {
        0 => None,
        1..=3 => Some(names.join(", ")),
        n => Some(format!("{}, {} and {} others", names[0], names[1], n - 2)),
    }
}

/// The real people in a bridged room: no bots, not us, each once, with the first non-empty
/// display name any entry gives them (heroes often come without one; member events have it).
pub fn bridged_participants(
    participants: &[(String, Option<String>)],
    own_user: &str,
    bridge: Option<&BridgeInfo>,
    service_members: &[String],
) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    for (id, name) in participants {
        if id == own_user || is_bot(id, bridge, service_members) {
            continue;
        }
        let name = name.clone().filter(|n| !n.trim().is_empty());
        match out.iter_mut().find(|(i, _)| i == id) {
            Some((_, n)) => {
                if n.is_none() {
                    *n = name;
                }
            }
            None => out.push((id.clone(), name)),
        }
    }
    out
}

/// A bridge "network" whose id is a login's UUID (some bridges put that in a management room's
/// bridge info): not a network anyone chats on.
pub fn is_login_id(protocol: &str) -> bool {
    let parts: Vec<&str> = protocol.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12].iter().zip(&parts).all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// True for rooms that only exist to talk to a bridge bot (login / management rooms).
pub fn is_management_room(bridge: Option<&BridgeInfo>, joined_members: u64, heroes: &[String]) -> bool {
    joined_members <= 2
        && heroes.len() == 1
        && guess_from_user_id(&heroes[0]).is_some_and(|b| b.bot.is_some())
        && bridge.is_none_or(|b| b.channel_id.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_ids_are_not_networks() {
        assert!(is_login_id("897e5d92-9ac0-4b1d-99a3-b827adcaf917"));
        assert!(!is_login_id("gmessages"));
        assert!(!is_login_id("whatsapp"));
    }

    #[test]
    fn parses_message_request() {
        let c = serde_json::json!({
            "bridgebot": "@whatsappbot:beeper.local",
            "protocol": {"id": "whatsapp", "displayname": "WhatsApp"},
            "channel": {"id": "123", "com.beeper.message_request": true}
        });
        assert!(parse_bridge_content(&c).unwrap().message_request);
        let c = serde_json::json!({"protocol": {"id": "whatsapp"}, "channel": {"id": "123"}});
        assert!(!parse_bridge_content(&c).unwrap().message_request);
    }

    #[test]
    fn parses_mautrix_state() {
        let v = serde_json::json!({
            "bridgebot": "@whatsappbot:beeper.local",
            "creator": "@whatsappbot:beeper.local",
            "protocol": {"id": "whatsapp", "displayname": "WhatsApp", "avatar_url": "mxc://maunium.net/x"},
            "channel": {"id": "123@s.whatsapp.net", "displayname": "Mum"}
        });
        let b = parse_bridge_content(&v).unwrap();
        assert_eq!(b.protocol, "whatsapp");
        assert_eq!(b.network_name, "WhatsApp");
        assert_eq!(b.channel_name.as_deref(), Some("Mum"));
        assert!(!b.heuristic);
    }

    #[test]
    fn guesses_from_ids() {
        assert_eq!(guess_from_user_id("@signal_abc:beeper.local").unwrap().protocol, "signal");
        assert_eq!(guess_from_user_id("@_discord_1234:example.org").unwrap().protocol, "discord");
        let bot = guess_from_user_id("@telegrambot:beeper.local").unwrap();
        assert_eq!(bot.protocol, "telegram");
        assert!(bot.bot.is_some());
        assert!(guess_from_user_id("@alice:matrix.org").is_none());
        assert!(guess_from_user_id("@john_smith:matrix.org").is_none());
        assert!(is_management_room(None, 2, &["@whatsappbot:beeper.local".into()]));
    }

    #[test]
    fn names_bridged_rooms_without_bots_or_self() {
        let me = "@me:beeper.com";
        let p = |id: &str, n: Option<&str>| (id.to_owned(), n.map(ToOwned::to_owned));
        let dm = [
            p(me, Some("Me")),
            p("@gmessagesbot:beeper.local", Some("Google Messages bridge bot")),
            p("@gmessages_1:beeper.local", Some("(321) 301-1171")),
        ];
        assert_eq!(bridged_room_name(&dm, me, None, &[]).as_deref(), Some("(321) 301-1171"));
        let group = [
            p(me, None),
            p("@whatsappbot:beeper.local", None),
            p("@whatsapp_1:x", Some("Ann")),
            p("@whatsapp_2:x", Some("Bo")),
            p("@whatsapp_3:x", Some("Cy")),
            p("@whatsapp_4:x", None),
        ];
        assert_eq!(bridged_room_name(&group, me, None, &[]).as_deref(), Some("Ann, Bo and 2 others"));
        assert_eq!(bridged_room_name(&[p(me, None)], me, None, &[]), None);
        // A real user whose name happens to end in "bot" but is a puppet stays.
        assert!(!is_bot("@whatsapp_robot:x", None, &[]));
    }
}
