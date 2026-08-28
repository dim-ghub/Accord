//! Room, space and user pictures: downloaded once as small thumbnails through the account that
//! can see them, decoded, and shared by every view. Views observe the store and redraw when a
//! picture arrives; until then (or if it fails) they show the monogram.

use std::{collections::HashMap, sync::Arc};

use accord_core::{AccountId, AccountManager};
use gpui::{img, prelude::*, px, Context, Image};
use tokio::runtime::Handle;

use crate::{bridge::on_backend, chat::sniff_format, theme::*};

enum Slot {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

pub struct AvatarStore {
    mgr: Arc<AccountManager>,
    rt: Handle,
    slots: HashMap<String, Slot>,
}

impl AvatarStore {
    pub fn new(mgr: Arc<AccountManager>, rt: Handle) -> Self {
        Self { mgr, rt, slots: HashMap::new() }
    }

    /// The picture at `mxc`, if it has loaded; starts loading it (through `account`) otherwise.
    pub fn get(&mut self, account: AccountId, mxc: Option<&str>, cx: &mut Context<Self>) -> Option<Arc<Image>> {
        let mxc = mxc.filter(|m| m.starts_with("mxc://"))?;
        match self.slots.get(mxc) {
            Some(Slot::Ready(image)) => return Some(image.clone()),
            Some(_) => return None,
            None => {}
        }
        self.slots.insert(mxc.to_owned(), Slot::Loading);
        let (mgr, key) = (self.mgr.clone(), mxc.to_owned());
        let fetch = {
            let key = key.clone();
            on_backend(&self.rt, async move { mgr.account(&account)?.media(&key, Some((96, 96))).await })
        };
        cx.spawn(async move |this, cx| {
            let slot = match fetch.await {
                Some(Ok(bytes)) => match sniff_format(&bytes) {
                    Some(format) => Slot::Ready(Arc::new(Image::from_bytes(format, bytes))),
                    None => Slot::Failed,
                },
                _ => Slot::Failed,
            };
            let _ = this.update(cx, |store, cx| {
                store.slots.insert(key, slot);
                cx.notify();
            });
        })
        .detach();
        None
    }
}

/// A round picture, or the monogram avatar while there is none.
pub fn avatar_or_image(image: Option<Arc<Image>>, seed: &str, label: &str, size: f32) -> gpui::AnyElement {
    match image {
        Some(image) => img(image).size(px(size)).flex_none().rounded_full().into_any_element(),
        None => avatar(seed, label, size).into_any_element(),
    }
}
