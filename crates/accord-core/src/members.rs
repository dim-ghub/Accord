//! Members, moderation and room settings, all scoped to one account.

use std::path::Path;

use matrix_sdk::{
    ruma::{events::room::power_levels::UserPowerLevel, EventId, Int, OwnedUserId, RoomId, UserId},
    RoomMemberships,
};
use serde::{Deserialize, Serialize};

use crate::{account::Account, Error, Result};

/// A room member as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    pub user_id: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// `None` for an unlimited level (the creator of a v12+ room).
    pub power_level: Option<i64>,
    /// "join", "invite", "leave", "ban" or "knock".
    pub membership: String,
    pub is_ignored: bool,
}

impl MemberInfo {
    pub fn name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.user_id)
    }

    /// Admin (100+), moderator (50+), or none.
    pub fn role(&self) -> Option<&'static str> {
        match self.power_level {
            None => Some("Owner"),
            Some(l) if l >= 100 => Some("Admin"),
            Some(l) if l >= 50 => Some("Moderator"),
            _ => None,
        }
    }
}

/// Someone asking to join a `knock` room, as moderators see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnockInfo {
    pub user_id: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// Why they want to join, if they said.
    pub reason: Option<String>,
    /// When they asked (ms since the epoch), when known.
    pub timestamp: Option<u64>,
}

impl KnockInfo {
    pub fn name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.user_id)
    }
}

impl From<&matrix_sdk::room::knock_requests::KnockRequest> for KnockInfo {
    fn from(k: &matrix_sdk::room::knock_requests::KnockRequest) -> Self {
        Self {
            user_id: k.member_info.user_id.to_string(),
            display_name: k.member_info.display_name.clone(),
            avatar_url: k.member_info.avatar_url.as_ref().map(|u| u.to_string()),
            reason: k.member_info.reason.clone(),
            timestamp: k.timestamp.map(u64::from),
        }
    }
}

/// Runs a closure when dropped (used to stop a background helper task with its stream).
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// What the signed-in user may do in a room.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPermissions {
    pub invite: bool,
    pub kick: bool,
    pub ban: bool,
    pub redact_others: bool,
    pub change_settings: bool,
    pub change_power_levels: bool,
    pub pin: bool,
}

fn parse_user(user: &str) -> Result<OwnedUserId> {
    UserId::parse(user).map_err(|e| Error::Invalid(e.to_string()))
}

fn mime_for(path: &Path) -> mime::Mime {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => mime::IMAGE_PNG,
        Some("jpg" | "jpeg") => mime::IMAGE_JPEG,
        Some("gif") => mime::IMAGE_GIF,
        Some("webp") => "image/webp".parse().unwrap_or(mime::APPLICATION_OCTET_STREAM),
        _ => mime::APPLICATION_OCTET_STREAM,
    }
}

impl Account {
    /// Joined and invited members, admins first, then by name.
    pub async fn members(&self, room: &RoomId) -> Result<Vec<MemberInfo>> {
        self.members_inner(room, true).await
    }

    /// Members already known on this device (lazy loading: people who have spoken or been
    /// mentioned recently), without asking the server for the whole list. For very large rooms.
    pub async fn members_known(&self, room: &RoomId) -> Result<Vec<MemberInfo>> {
        self.members_inner(room, false).await
    }

    async fn members_inner(&self, room: &RoomId, fetch: bool) -> Result<Vec<MemberInfo>> {
        let r = self.room(room)?;
        let which = RoomMemberships::JOIN | RoomMemberships::INVITE;
        let list = if fetch { r.members(which).await? } else { r.members_no_sync(which).await? };
        let mut out: Vec<MemberInfo> = list
            .iter()
            .map(|m| MemberInfo {
                user_id: m.user_id().to_string(),
                display_name: m.display_name().map(ToOwned::to_owned),
                avatar_url: m.avatar_url().map(|u| u.to_string()),
                power_level: match m.power_level() {
                    UserPowerLevel::Int(i) => Some(i64::from(i)),
                    _ => None,
                },
                membership: m.membership().to_string(),
                is_ignored: m.is_ignored(),
            })
            .collect();
        out.sort_by(|a, b| {
            b.power_level
                .unwrap_or(i64::MAX)
                .cmp(&a.power_level.unwrap_or(i64::MAX))
                .then_with(|| a.name().to_lowercase().cmp(&b.name().to_lowercase()))
        });
        Ok(out)
    }

    /// One member of `room` (asking the server if this device doesn't know them yet).
    pub async fn member(&self, room: &RoomId, user: &str) -> Result<Option<MemberInfo>> {
        let r = self.room(room)?;
        let uid = UserId::parse(user).map_err(|e| Error::Invalid(e.to_string()))?;
        Ok(r.get_member(&uid).await?.map(|m| MemberInfo {
            user_id: m.user_id().to_string(),
            display_name: m.display_name().map(ToOwned::to_owned),
            avatar_url: m.avatar_url().map(|u| u.to_string()),
            power_level: match m.power_level() {
                UserPowerLevel::Int(i) => Some(i64::from(i)),
                _ => None,
            },
            membership: m.membership().to_string(),
            is_ignored: m.is_ignored(),
        }))
    }

    /// Banned users of a room.
    pub async fn banned(&self, room: &RoomId) -> Result<Vec<MemberInfo>> {
        let r = self.room(room)?;
        let list = r.members(RoomMemberships::BAN).await?;
        Ok(list
            .iter()
            .map(|m| MemberInfo {
                user_id: m.user_id().to_string(),
                display_name: m.display_name().map(ToOwned::to_owned),
                avatar_url: m.avatar_url().map(|u| u.to_string()),
                power_level: Some(0),
                membership: "ban".into(),
                is_ignored: m.is_ignored(),
            })
            .collect())
    }

    /// What this account may do in `room`.
    pub async fn permissions(&self, room: &RoomId) -> Result<RoomPermissions> {
        use matrix_sdk::ruma::events::StateEventType;
        let r = self.room(room)?;
        let me = r.get_member_no_sync(r.own_user_id()).await?.ok_or_else(|| Error::Other("not a member".into()))?;
        Ok(RoomPermissions {
            invite: me.can_invite(),
            kick: me.can_kick(),
            ban: me.can_ban(),
            redact_others: me.can_redact_other(),
            change_settings: me.can_send_state(StateEventType::RoomName),
            change_power_levels: me.can_send_state(StateEventType::RoomPowerLevels),
            pin: me.can_pin_or_unpin_event(),
        })
    }

    /// Pending requests to join (members whose membership is `knock`), oldest first.
    pub async fn knock_requests(&self, room: &RoomId) -> Result<Vec<KnockInfo>> {
        let r = self.room(room)?;
        let list = r.members(RoomMemberships::KNOCK).await?;
        let mut out: Vec<KnockInfo> = list
            .iter()
            .map(|m| KnockInfo {
                user_id: m.user_id().to_string(),
                display_name: m.display_name().map(ToOwned::to_owned),
                avatar_url: m.avatar_url().map(|u| u.to_string()),
                reason: m.event().reason().map(ToOwned::to_owned),
                timestamp: m.event().timestamp().map(u64::from),
            })
            .collect();
        out.sort_by_key(|k| k.timestamp.unwrap_or(0));
        Ok(out)
    }

    /// Live pending join requests: the current list right away, then a new list whenever a
    /// membership changes. The SDK's helper task stops when the stream is dropped.
    pub async fn watch_knock_requests(
        &self,
        room: &RoomId,
    ) -> Result<impl futures_util::Stream<Item = Vec<KnockInfo>> + Send + 'static> {
        use futures_util::StreamExt;
        let r = self.room(room)?;
        let (stream, handle) = r.subscribe_to_knock_requests().await?;
        let guard = OnDrop(move || handle.abort());
        Ok(stream.map(move |list| {
            let _keep = &guard;
            list.iter().map(KnockInfo::from).collect()
        }))
    }

    /// Let someone who knocked in (invites them).
    pub async fn approve_knock(&self, room: &RoomId, user: &str) -> Result<()> {
        self.room(room)?.invite_user_by_id(&parse_user(user)?).await?;
        Ok(())
    }

    /// Turn down a request to join (kicks the knock), with an optional reason they will see.
    pub async fn decline_knock(&self, room: &RoomId, user: &str, reason: Option<&str>) -> Result<()> {
        self.room(room)?.kick_user(&parse_user(user)?, reason).await?;
        Ok(())
    }

    pub async fn kick(&self, room: &RoomId, user: &str, reason: Option<&str>) -> Result<()> {
        self.room(room)?.kick_user(&parse_user(user)?, reason).await?;
        Ok(())
    }

    pub async fn ban(&self, room: &RoomId, user: &str, reason: Option<&str>) -> Result<()> {
        self.room(room)?.ban_user(&parse_user(user)?, reason).await?;
        Ok(())
    }

    pub async fn unban(&self, room: &RoomId, user: &str) -> Result<()> {
        self.room(room)?.unban_user(&parse_user(user)?, None).await?;
        Ok(())
    }

    /// Set a member's power level (0 member, 50 moderator, 100 admin).
    pub async fn set_power_level(&self, room: &RoomId, user: &str, level: i64) -> Result<()> {
        let uid = parse_user(user)?;
        let level = Int::new(level).ok_or_else(|| Error::Invalid("power level out of range".into()))?;
        self.room(room)?.update_power_levels(vec![(&uid, level)]).await?;
        Ok(())
    }

    /// The power level each action needs, by key: `ban`, `invite`, `kick`, `redact`,
    /// `events_default` (send messages), `state_default` (change settings), `users_default`
    /// (new members' level), `room_name`, `room_avatar`, `room_topic`, `space_child`.
    pub async fn role_levels(&self, room: &RoomId) -> Result<Vec<(String, i64)>> {
        use matrix_sdk::room::power_levels::RoomPowerLevelChanges;
        let pl = self.room(room)?.power_levels().await.map_err(Error::other)?;
        let c = RoomPowerLevelChanges::from(pl);
        let pairs = [
            ("events_default", c.events_default),
            ("invite", c.invite),
            ("kick", c.kick),
            ("ban", c.ban),
            ("redact", c.redact),
            ("room_name", c.room_name),
            ("room_topic", c.room_topic),
            ("room_avatar", c.room_avatar),
            ("state_default", c.state_default),
            ("space_child", c.space_child),
            ("users_default", c.users_default),
        ];
        Ok(pairs.into_iter().filter_map(|(k, v)| v.map(|v| (k.to_owned(), v))).collect())
    }

    /// Change the level one action needs (keys as in [`Self::role_levels`]).
    pub async fn set_role_level(&self, room: &RoomId, key: &str, level: i64) -> Result<()> {
        use matrix_sdk::room::power_levels::RoomPowerLevelChanges;
        let mut c = RoomPowerLevelChanges::new();
        let slot = match key {
            "ban" => &mut c.ban,
            "invite" => &mut c.invite,
            "kick" => &mut c.kick,
            "redact" => &mut c.redact,
            "events_default" => &mut c.events_default,
            "state_default" => &mut c.state_default,
            "users_default" => &mut c.users_default,
            "room_name" => &mut c.room_name,
            "room_avatar" => &mut c.room_avatar,
            "room_topic" => &mut c.room_topic,
            "space_child" => &mut c.space_child,
            _ => return Err(Error::Invalid(format!("unknown permission {key}"))),
        };
        *slot = Some(level);
        self.room(room)?.apply_power_level_changes(c).await?;
        Ok(())
    }

    /// Your display name in one room only.
    pub async fn set_room_nick(&self, room: &RoomId, name: &str) -> Result<()> {
        use matrix_sdk::ruma::events::room::member::{MembershipState, RoomMemberEventContent};
        let r = self.room(room)?;
        let me = r.own_user_id().to_owned();
        let mut content = RoomMemberEventContent::new(MembershipState::Join);
        content.displayname = Some(name.trim().to_owned()).filter(|n| !n.is_empty());
        if let Ok(Some(m)) = r.get_member_no_sync(&me).await {
            content.avatar_url = m.avatar_url().map(ToOwned::to_owned);
        }
        r.send_state_event_for_key(&me, content).await?;
        Ok(())
    }

    /// Your picture in this room only (`None` goes back to your usual one).
    pub async fn set_room_avatar_for_me(&self, room: &RoomId, path: Option<&Path>) -> Result<()> {
        use matrix_sdk::ruma::events::room::member::{MembershipState, RoomMemberEventContent};
        let r = self.room(room)?;
        let me = r.own_user_id().to_owned();
        let url = match path {
            Some(path) => {
                let data = tokio::fs::read(path).await.map_err(|e| Error::Other(e.to_string()))?;
                Some(self.client.media().upload(&mime_for(path), data, None).await?.content_uri)
            }
            None => self.client.account().get_avatar_url().await?,
        };
        let mut content = RoomMemberEventContent::new(MembershipState::Join);
        content.avatar_url = url;
        if let Ok(Some(m)) = r.get_member_no_sync(&me).await {
            content.displayname = m.display_name().map(ToOwned::to_owned);
        }
        r.send_state_event_for_key(&me, content).await?;
        Ok(())
    }

    pub async fn set_room_name(&self, room: &RoomId, name: &str) -> Result<()> {
        self.room(room)?.set_name(name.trim().to_owned()).await?;
        Ok(())
    }

    pub async fn set_room_topic(&self, room: &RoomId, topic: &str) -> Result<()> {
        self.room(room)?.set_room_topic(topic.trim()).await?;
        Ok(())
    }

    /// Upload an image file as the room's avatar.
    pub async fn set_room_avatar(&self, room: &RoomId, path: &Path) -> Result<()> {
        let data = tokio::fs::read(path).await.map_err(|e| Error::Other(e.to_string()))?;
        self.room(room)?.upload_avatar(&mime_for(path), data, None).await?;
        Ok(())
    }

    /// Upload an image file as this account's avatar.
    pub async fn set_own_avatar(&self, path: &Path) -> Result<()> {
        let data = tokio::fs::read(path).await.map_err(|e| Error::Other(e.to_string()))?;
        self.client.account().upload_avatar(&mime_for(path), data).await?;
        Ok(())
    }

    pub async fn enable_encryption(&self, room: &RoomId) -> Result<()> {
        self.room(room)?.enable_encryption().await?;
        Ok(())
    }

    pub async fn ignore_user(&self, user: &str) -> Result<()> {
        self.client.account().ignore_user(&parse_user(user)?).await?;
        Ok(())
    }

    pub async fn unignore_user(&self, user: &str) -> Result<()> {
        self.client.account().unignore_user(&parse_user(user)?).await?;
        Ok(())
    }

    /// Send a copy of a message (text or media) into `room` on this account.
    pub async fn forward(
        &self,
        room: &RoomId,
        content: matrix_sdk::ruma::events::room::message::RoomMessageEventContent,
    ) -> Result<()> {
        self.room(room)?.send(content).await?;
        Ok(())
    }

    /// Report a message to the server's admins.
    pub async fn report(&self, room: &RoomId, event: &str, reason: Option<&str>) -> Result<()> {
        let id = EventId::parse(event).map_err(|e| Error::Invalid(e.to_string()))?;
        self.room(room)?.report_content(id, reason.map(ToOwned::to_owned)).await?;
        Ok(())
    }
}

/// A room's settings as the settings screen shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSettings {
    pub name: String,
    pub topic: String,
    /// "invite", "public", "knock", "restricted" (space members) or "private".
    pub join_rule: String,
    /// "shared", "invited", "joined" or "world_readable".
    pub history: String,
    pub encrypted: bool,
    /// Whether guest users can join (`m.room.guest_access`).
    pub guest_access: bool,
    /// Whether the room federates with other Matrix servers (`m.room.create` `m.federate`).
    pub federated: bool,
    pub canonical_alias: Option<String>,
    /// Listed in the server's public room directory.
    pub published: bool,
    pub room_version: Option<String>,
}

impl Account {
    pub async fn room_settings(&self, room: &RoomId) -> Result<RoomSettings> {
        use matrix_sdk::ruma::{api::client::room::Visibility, events::room::guest_access::GuestAccess};
        let r = self.room(room)?;
        let published = matches!(r.privacy_settings().get_room_visibility().await, Ok(Visibility::Public));
        let federated = r.create_content().map(|c| c.federate).unwrap_or(true);
        Ok(RoomSettings {
            name: r.name().unwrap_or_default(),
            topic: r.topic().unwrap_or_default(),
            join_rule: r.join_rule().map(|j| j.as_str().to_owned()).unwrap_or_else(|| "invite".into()),
            history: r.history_visibility_or_default().to_string(),
            encrypted: r.encryption_state().is_encrypted(),
            guest_access: matches!(r.guest_access(), GuestAccess::CanJoin),
            federated,
            canonical_alias: r.canonical_alias().map(|a| a.to_string()),
            published,
            room_version: r.version().map(|v| v.to_string()),
        })
    }

    /// Who can join: "invite", "public" or "knock".
    pub async fn set_join_rule(&self, room: &RoomId, rule: &str) -> Result<()> {
        use matrix_sdk::ruma::events::room::join_rules::JoinRule;
        let rule = match rule {
            "public" => JoinRule::Public,
            "knock" => JoinRule::Knock,
            _ => JoinRule::Invite,
        };
        self.room(room)?.privacy_settings().update_join_rule(rule).await?;
        Ok(())
    }

    /// Who can read history: "shared", "invited", "joined" or "world_readable".
    pub async fn set_history_visibility(&self, room: &RoomId, value: &str) -> Result<()> {
        use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility;
        let v = match value {
            "invited" => HistoryVisibility::Invited,
            "joined" => HistoryVisibility::Joined,
            "world_readable" => HistoryVisibility::WorldReadable,
            _ => HistoryVisibility::Shared,
        };
        self.room(room)?.privacy_settings().update_room_history_visibility(v).await?;
        Ok(())
    }

    /// Allow or forbid guest access (`m.room.guest_access`).
    pub async fn set_guest_access(&self, room: &RoomId, allow: bool) -> Result<()> {
        use matrix_sdk::ruma::events::room::guest_access::{GuestAccess, RoomGuestAccessEventContent};
        let access = if allow { GuestAccess::CanJoin } else { GuestAccess::Forbidden };
        self.room(room)?.send_state_event(RoomGuestAccessEventContent::new(access)).await?;
        Ok(())
    }

    /// Give the room an address on this account's server (`#name:server`) and make it the main
    /// one.
    pub async fn set_room_address(&self, room: &RoomId, localpart: &str) -> Result<String> {
        use matrix_sdk::ruma::RoomAliasId;
        let server =
            self.client.user_id().ok_or_else(|| Error::Other("not signed in".into()))?.server_name().to_owned();
        let alias = RoomAliasId::parse(format!("#{}:{server}", localpart.trim().trim_start_matches('#')))
            .map_err(|e| Error::Invalid(e.to_string()))?;
        let r = self.room(room)?;
        let settings = r.privacy_settings();
        if !settings.publish_room_alias_in_room_directory(&alias).await? {
            return Err(Error::Invalid("that address is taken".into()));
        }
        settings.update_canonical_alias(Some(alias.clone()), r.alt_aliases()).await?;
        Ok(alias.to_string())
    }

    /// List or unlist the room in the server's public directory.
    pub async fn set_published(&self, room: &RoomId, published: bool) -> Result<()> {
        use matrix_sdk::ruma::api::client::room::Visibility;
        let v = if published { Visibility::Public } else { Visibility::Private };
        self.room(room)?.privacy_settings().update_room_visibility(v).await?;
        Ok(())
    }

    /// Upgrade the room to a newer room version (the old room points to the new one).
    pub async fn upgrade_room(&self, room: &RoomId, version: &str) -> Result<()> {
        use matrix_sdk::ruma::{api::client::room::upgrade_room::v3::Request, RoomVersionId};
        let v = RoomVersionId::try_from(version).map_err(|e| Error::Invalid(e.to_string()))?;
        self.client.send(Request::new(room.to_owned(), v)).await?;
        Ok(())
    }
}
