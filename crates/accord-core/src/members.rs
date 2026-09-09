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
        let r = self.room(room)?;
        let list = r.members(RoomMemberships::JOIN | RoomMemberships::INVITE).await?;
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
