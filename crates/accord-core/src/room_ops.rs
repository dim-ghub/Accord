//! Room actions, all scoped to one account.

use futures_util::FutureExt;
use matrix_sdk::{
    ruma::{
        api::client::room::create_room::v3::Request as CreateRoomRequest,
        events::tag::{TagInfo, TagName},
        OwnedRoomId, OwnedRoomOrAliasId, OwnedUserId, RoomId, UserId,
    },
    Room,
};
use serde::{Deserialize, Serialize};

use crate::{account::Account, rooms::RoomNotificationMode, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSearchResult {
    pub user_id: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

/// A room listed in a server's public room directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicRoom {
    pub room_id: String,
    pub alias: Option<String>,
    pub name: Option<String>,
    pub topic: Option<String>,
    pub avatar_url: Option<String>,
    pub members: u64,
    pub is_space: bool,
    /// Anyone can join; otherwise it has to be asked for (knock) or needs an invite.
    pub open: bool,
}

impl Account {
    /// Search a server's public room directory (this account's own server when `server` is None).
    pub async fn search_public_rooms(&self, server: Option<&str>, term: &str, limit: u32) -> Result<Vec<PublicRoom>> {
        use matrix_sdk::ruma::{
            api::client::directory::get_public_rooms_filtered::v3::Request,
            directory::Filter,
            room::{JoinRuleKind, RoomType},
            OwnedServerName,
        };
        let mut req = Request::new();
        let mut filter = Filter::new();
        filter.generic_search_term = Some(term.trim().to_owned()).filter(|t| !t.is_empty());
        req.filter = filter;
        req.limit = Some(limit.into());
        req.server =
            server.map(|s| s.parse::<OwnedServerName>()).transpose().map_err(|e| Error::Invalid(e.to_string()))?;
        let res = self.client.public_rooms_filtered(req).await?;
        Ok(res
            .chunk
            .into_iter()
            .map(|r| PublicRoom {
                room_id: r.room_id.to_string(),
                alias: r.canonical_alias.map(|a| a.to_string()),
                name: r.name,
                topic: r.topic,
                avatar_url: r.avatar_url.map(|u| u.to_string()),
                members: u64::from(r.num_joined_members),
                is_space: r.room_type == Some(RoomType::Space),
                open: matches!(r.join_rule, JoinRuleKind::Public),
            })
            .collect())
    }

    /// What a room is before joining it (name, topic, members; from the room summary API).
    pub async fn preview_room(&self, room: &str, via: &[&str]) -> Result<PublicRoom> {
        use matrix_sdk::ruma::room::{JoinRuleSummary, RoomType};
        let id = OwnedRoomOrAliasId::try_from(room).map_err(|e| Error::Invalid(e.to_string()))?;
        let via = via.iter().filter_map(|s| s.parse().ok()).collect::<Vec<_>>();
        let p = self.client.get_room_preview(&id, via).await?;
        Ok(PublicRoom {
            room_id: p.room_id.to_string(),
            alias: p.canonical_alias.map(|a| a.to_string()),
            name: p.name,
            topic: p.topic,
            avatar_url: p.avatar_url.map(|u| u.to_string()),
            members: p.num_joined_members,
            is_space: p.room_type == Some(RoomType::Space),
            open: matches!(p.join_rule, Some(JoinRuleSummary::Public)),
        })
    }

    /// Ask to join a room whose join rule is `knock`.
    pub async fn knock(&self, room: &str, via: &[&str], reason: Option<&str>) -> Result<()> {
        let id = OwnedRoomOrAliasId::try_from(room).map_err(|e| Error::Invalid(e.to_string()))?;
        let via = via.iter().filter_map(|s| s.parse().ok()).collect::<Vec<_>>();
        self.client.knock(id, reason.map(ToOwned::to_owned), via).await?;
        Ok(())
    }

    /// Read receipt on the latest event + clear the manual unread flag.
    pub fn mark_room_read<'a>(&'a self, room: &'a RoomId) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            let r = self.room(room)?;
            if r.is_marked_unread() {
                r.set_unread_flag(false).await?;
            }
            let tl = self.timeline(room).await?;
            tl.mark_read().await?;
            Ok(())
        }
        .boxed()
    }

    pub async fn set_marked_unread(&self, room: &RoomId, unread: bool) -> Result<()> {
        self.room(room)?.set_unread_flag(unread).await?;
        Ok(())
    }

    pub async fn set_favourite(&self, room: &RoomId, on: bool) -> Result<()> {
        self.room(room)?.set_is_favourite(on, None).await?;
        Ok(())
    }

    pub async fn set_low_priority(&self, room: &RoomId, on: bool) -> Result<()> {
        self.room(room)?.set_is_low_priority(on, None).await?;
        Ok(())
    }

    pub async fn set_tag(&self, room: &RoomId, tag: &str, on: bool) -> Result<()> {
        let r = self.room(room)?;
        let tag = TagName::from(tag);
        if on {
            r.set_tag(tag, TagInfo::new()).await?;
        } else {
            r.remove_tag(tag).await?;
        }
        Ok(())
    }

    /// Push-rule based per-room mode (shared with every other client of this account).
    pub async fn set_notification_mode(&self, room: &RoomId, mode: Option<RoomNotificationMode>) -> Result<()> {
        let r = self.room(room)?;
        let settings = self.client.notification_settings().await;
        match mode {
            Some(m) => {
                settings.set_room_notification_mode(room, m.into()).await?;
            }
            None => {
                settings.delete_user_defined_room_rules(room).await?;
            }
        }
        self.refresh_room(&r).await;
        Ok(())
    }

    pub async fn join(&self, room: &str, via: &[&str]) -> Result<Room> {
        let id = OwnedRoomOrAliasId::try_from(room).map_err(|e| Error::Invalid(e.to_string()))?;
        let via = via.iter().filter_map(|s| s.parse().ok()).collect::<Vec<_>>();
        Ok(self.client.join_room_by_id_or_alias(&id, &via).await?)
    }

    pub async fn accept_invite(&self, room: &RoomId) -> Result<()> {
        self.room(room)?.join().await?;
        Ok(())
    }

    pub async fn decline_invite(&self, room: &RoomId) -> Result<()> {
        self.room(room)?.leave().await?;
        Ok(())
    }

    pub async fn leave(&self, room: &RoomId) -> Result<()> {
        self.room(room)?.leave().await?;
        Ok(())
    }

    pub async fn forget(&self, room: &RoomId) -> Result<()> {
        self.room(room)?.forget().await?;
        self.shared.inbox.remove(&self.key(room));
        Ok(())
    }

    pub async fn invite(&self, room: &RoomId, user: &str) -> Result<()> {
        let uid = UserId::parse(user).map_err(|e| Error::Invalid(e.to_string()))?;
        self.room(room)?.invite_user_by_id(&uid).await?;
        Ok(())
    }

    /// Existing DM with `user`, or a new encrypted one.
    pub async fn open_dm(&self, user: &str) -> Result<OwnedRoomId> {
        let uid = OwnedUserId::try_from(user).map_err(|e| Error::Invalid(e.to_string()))?;
        if let Some(room) = self.client.get_dm_room(&uid) {
            return Ok(room.room_id().to_owned());
        }
        Ok(self.client.create_dm(&uid).await?.room_id().to_owned())
    }

    pub async fn create_room(&self, name: &str, topic: Option<&str>, encrypted: bool) -> Result<OwnedRoomId> {
        self.create(name, topic, encrypted, false, None).await
    }

    /// A new space, optionally nested in `parent`.
    pub async fn create_space(&self, name: &str, topic: Option<&str>, parent: Option<&RoomId>) -> Result<OwnedRoomId> {
        self.create(name, topic, false, true, parent).await
    }

    /// A new room (or space). With `parent`, it is added to that space as a child, and the
    /// child points back at it, so it shows up inside the space for everyone.
    pub async fn create(
        &self,
        name: &str,
        topic: Option<&str>,
        encrypted: bool,
        space: bool,
        parent: Option<&RoomId>,
    ) -> Result<OwnedRoomId> {
        use matrix_sdk::ruma::{
            api::client::room::create_room::v3::CreationContent,
            events::{
                room::encryption::RoomEncryptionEventContent, space::child::SpaceChildEventContent,
                space::parent::SpaceParentEventContent, InitialStateEvent,
            },
            room::RoomType,
            serde::Raw,
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("a name is required".into()));
        }
        let parent_room = parent.map(|p| self.room(p)).transpose()?;
        let via =
            vec![self.client.user_id().ok_or_else(|| Error::Other("not signed in".into()))?.server_name().to_owned()];

        let mut req = CreateRoomRequest::new();
        req.name = Some(name.to_owned());
        req.topic = topic.map(str::trim).filter(|t| !t.is_empty()).map(ToOwned::to_owned);
        if space {
            let mut content = CreationContent::new();
            content.room_type = Some(RoomType::Space);
            req.creation_content = Some(Raw::new(&content).map_err(|e| Error::Other(e.to_string()))?);
        }
        if encrypted && !space {
            req.initial_state.push(
                InitialStateEvent::with_empty_state_key(RoomEncryptionEventContent::with_recommended_defaults())
                    .to_raw_any(),
            );
        }
        if let Some(p) = parent {
            let mut content = SpaceParentEventContent::new(via.clone());
            content.canonical = true;
            req.initial_state.push(InitialStateEvent::new(p.to_owned(), content).to_raw_any());
        }
        let room = self.client.create_room(req).await?;
        let id = room.room_id().to_owned();
        if let Some(parent_room) = parent_room {
            parent_room.send_state_event_for_key(&id, SpaceChildEventContent::new(via)).await?;
        }
        Ok(id)
    }

    pub async fn set_typing(&self, room: &RoomId, typing: bool) -> Result<()> {
        self.room(room)?.typing_notice(typing).await?;
        Ok(())
    }

    pub async fn search_users(&self, term: &str, limit: u64) -> Result<Vec<UserSearchResult>> {
        let resp = self.client.search_users(term, limit).await?;
        Ok(resp
            .results
            .into_iter()
            .map(|u| UserSearchResult {
                user_id: u.user_id.to_string(),
                display_name: u.display_name,
                avatar_url: u.avatar_url.map(|a| a.to_string()),
            })
            .collect())
    }

    pub async fn set_display_name(&self, name: Option<&str>) -> Result<()> {
        self.client.account().set_display_name(name).await?;
        Ok(())
    }
}
