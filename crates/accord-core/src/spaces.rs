//! Spaces. In the Discord-style UI each top-level space is a "server" in the rail.

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk_ui::spaces::SpaceRoom;
use serde::{Deserialize, Serialize};

use crate::{account::Account, manager::AccountManager, rooms::RoomKey, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpaceEntry {
    pub key: RoomKey,
    pub name: String,
    pub topic: Option<String>,
    pub avatar_url: Option<String>,
    pub canonical_alias: Option<String>,
    pub joined_members: u64,
    pub children_count: u64,
    pub is_space: bool,
    /// Whether this account has joined the room/space.
    pub joined: bool,
    pub suggested: bool,
}

impl SpaceEntry {
    fn from_sdk(account: &Account, r: &SpaceRoom) -> Self {
        Self {
            key: account.key(&r.room_id),
            name: r.display_name.clone(),
            topic: r.topic.clone(),
            avatar_url: r.avatar_url.as_ref().map(|u| u.to_string()),
            canonical_alias: r.canonical_alias.as_ref().map(|a| a.to_string()),
            joined_members: r.num_joined_members,
            children_count: r.children_count,
            is_space: r.room_type.as_ref().is_some_and(|t| *t == matrix_sdk::ruma::room::RoomType::Space),
            joined: r.state == Some(matrix_sdk::RoomState::Joined),
            suggested: r.suggested,
        }
    }
}

impl Account {
    /// Top-level joined spaces of this account.
    pub async fn top_level_spaces(&self) -> Vec<SpaceEntry> {
        self.spaces().await.top_level_joined_spaces().await.iter().map(|r| SpaceEntry::from_sdk(self, r)).collect()
    }

    /// Children of a space (joined or not), from the server's space hierarchy. Pages until done.
    pub async fn space_children(&self, space: &RoomId) -> Result<Vec<SpaceEntry>> {
        let list = self.spaces().await.space_room_list(space.to_owned()).await;
        loop {
            let before = list.rooms().await.len();
            if list.paginate().await.is_err() {
                break;
            }
            let after = list.rooms().await.len();
            if after == before {
                break;
            }
        }
        Ok(list.rooms().await.iter().map(|r| SpaceEntry::from_sdk(self, r)).collect())
    }

    /// Add `child` to `space` (and point the child back at it). Needs permission in both.
    pub async fn add_to_space(&self, space: &RoomId, child: &RoomId) -> Result<()> {
        use matrix_sdk::ruma::events::space::{child::SpaceChildEventContent, parent::SpaceParentEventContent};
        let via = vec![self
            .client
            .user_id()
            .ok_or_else(|| crate::Error::Other("not signed in".into()))?
            .server_name()
            .to_owned()];
        self.room(space)?.send_state_event_for_key(child, SpaceChildEventContent::new(via.clone())).await?;
        // The back-reference is optional; ignore a refusal (no permission in the child).
        let _ = self.room(child)?.send_state_event_for_key(space, SpaceParentEventContent::new(via)).await;
        Ok(())
    }

    /// Remove `child` from `space` (an empty `m.space.child` removes the link).
    pub async fn remove_from_space(&self, space: &RoomId, child: &RoomId) -> Result<()> {
        let content = serde_json::json!({});
        self.room(space)?.send_state_event_raw("m.space.child", child.as_str(), content).await?;
        Ok(())
    }

    /// Joined parent spaces of a room.
    pub async fn parent_spaces(&self, room: &RoomId) -> Vec<OwnedRoomId> {
        self.spaces().await.joined_parent_ids_of_child(room).await
    }
}

impl AccountManager {
    /// Every account's top-level spaces, in account rail order.
    pub async fn all_spaces(&self) -> Vec<SpaceEntry> {
        let mut out = Vec::new();
        for a in self.accounts() {
            if a.meta().enabled {
                out.extend(a.top_level_spaces().await);
            }
        }
        out
    }
}
