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
}

#[derive(Deserialize)]
struct Section {
    id: Option<String>,
    displayname: Option<String>,
    avatar_url: Option<String>,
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
        network_name: protocol.displayname.unwrap_or_else(|| network_display_name(&id).to_owned()),
        network_avatar: protocol.avatar_url,
        channel_id: c.channel.as_ref().and_then(|c| c.id.clone()),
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
        "gmessages" | "googlemessages" | "rcs" => "gmessages",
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
    })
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
}
