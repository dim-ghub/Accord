//! The conversation pane: header, live timeline (one room, or the member rooms of a Beeper
//! merged chat interleaved by time), images, file attachments, reactions and the composer.

use std::{collections::HashMap, sync::Arc};

use accord_core::{
    matrix_sdk::ruma::events::room::{message::MessageType, MediaSource},
    matrix_sdk_ui::timeline::{EventTimelineItem, TimelineDetails, TimelineItem, VirtualTimelineItem},
    AccountManager, RoomKey, RoomSummary, RoomTimeline,
};
use eyeball_im::{Vector, VectorDiff};
use futures::{channel::mpsc, StreamExt};
use gpui::{
    div, img, list, prelude::*, px, AnyElement, Context, Entity, FontWeight, Image, ImageFormat, ListAlignment,
    ListState, SharedString, Subscription, Window,
};
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};

mod compose;
mod reading;
mod usercard;
mod voice;
use compose::{EmojiTarget, Suggestion};
use tokio::runtime::Handle;

use crate::{
    avatars::{avatar_or_image, AvatarStore},
    bridge::on_backend,
    theme::*,
};
use gpui_base::Placement;
use gpui_kit_material::{
    prelude::{
        ButtonVariant, IconButton, MaterialButton, MaterialDialog, MaterialMenu, MaterialMenuItem, MaterialTooltip,
        MenuPopup,
    },
    tokens::typography::TypeRole,
};

const QUICK_REACTIONS: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "😡"];

enum TimelineMsg {
    Ready(usize, RoomTimeline),
    Reset(usize, Vector<Arc<TimelineItem>>),
    Diffs(usize, Vec<VectorDiff<Arc<TimelineItem>>>),
    Error(String),
}

/// One underlying room. A normal chat has one; a merged chat has one per member.
/// A file on its way up.
struct Upload {
    id: u64,
    name: String,
    /// 0–1.
    progress: f32,
    abort: tokio::task::AbortHandle,
}

struct Source {
    key: RoomKey,
    network: Option<String>,
    own_user: String,
    items: Vector<Arc<TimelineItem>>,
    timeline: Option<RoomTimeline>,
}

#[derive(Clone)]
enum Row {
    Date(String),
    NewMarker,
    Event {
        src: usize,
        item: Arc<TimelineItem>,
    },
    /// Consecutive state events (joins, renames, …), shown collapsed.
    States(Vec<Arc<TimelineItem>>),
}

enum ImageSlot {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

/// What to draw for one message's body.
enum Body {
    /// Formatted (or linkified plain) text; edited; a bot notice.
    Text {
        blocks: Vec<crate::richtext::Block>,
        edited: bool,
        notice: bool,
    },
    Poll {
        start_id: String,
        result: accord_core::matrix_sdk_ui::timeline::PollResult,
        own: bool,
    },
    Location {
        text: String,
        uri: String,
    },
    Undecryptable,
    Deleted,
    Image {
        key: String,
        source: MediaSource,
        thumb: Option<MediaSource>,
        w: f32,
        h: f32,
        caption: Option<String>,
    },
    File {
        name: String,
        detail: String,
        source: MediaSource,
        icon: &'static str,
    },
    /// A video: its thumbnail with a play button; plays in the viewer.
    Video {
        key: String,
        name: String,
        source: MediaSource,
        thumb: Option<MediaSource>,
        w: f32,
        h: f32,
        duration: Option<std::time::Duration>,
    },
    /// Audio and voice messages, played inline.
    Audio {
        key: String,
        name: String,
        source: MediaSource,
        duration: Option<std::time::Duration>,
        /// From the event (0–1), when the sender included one.
        waveform: Option<Vec<f32>>,
        voice: bool,
    },
}

/// What the conversation asks of the window around it.
pub enum ChatEvent {
    /// Forward this message content: let the person pick a conversation on any account.
    Forward(Box<accord_core::matrix_sdk::ruma::events::room::message::RoomMessageEventContent>),
    /// A Matrix link (room, message or person) was clicked.
    OpenLink(accord_core::MatrixLink),
    /// Open a thread beside the conversation (room, root event).
    OpenThread(RoomKey, String),
    /// This is a thread panel and it should close.
    CloseThread,
    /// Show or hide the room info panel.
    ToggleInfo(RoomKey),
    /// Open this same room as another of your accounts (it is in it too).
    SwitchAccount(RoomKey),
    /// Phones: leave the conversation for the list.
    Back,
    /// Open (or start) a DM with this person, from this account.
    MessageUser(accord_core::AccountId, String),
    /// Moderators: open Room info on the pending join requests.
    OpenJoinRequests(RoomKey),
}

impl gpui::EventEmitter<ChatEvent> for ChatView {}

impl ChatView {
    /// Something open inside the conversation that Escape (or Android's back) should close
    /// first: a reply or edit, a picker, suggestions, search, a viewer or a dialog.
    /// No network, or this conversation's account has lost its connection.
    fn is_offline(&self) -> bool {
        !crate::os::network_online()
            || self
                .mgr
                .account(&self.summary.key.account)
                .is_ok_and(|a| matches!(a.state(), accord_core::AccountState::Offline))
    }

    /// The room this conversation is about (the first one for a merged chat).
    pub fn room(&self) -> &RoomKey {
        &self.summary.key
    }

    pub fn has_transient(&self) -> bool {
        self.sheet_open()
            || self.reply_to.is_some()
            || self.user_card.is_some()
            || self.editing.is_some()
            || self.emoji_open.is_some()
            || !self.suggestions.is_empty()
            || self.search.is_some()
            || self.lightbox.is_some()
            || self.doc.is_some()
            || self.video.is_some()
            || self.poll_draft.is_some()
            || self.location_draft.is_some()
            || self.confirm_delete.is_some()
    }

    /// Close mobile bottom sheets (message action drawer or inline emoji picker) if open.
    pub fn close_action_sheet(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dismiss_sheet() || self.emoji_open.take().is_some() || self.doc.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }
}

impl ChatView {
    fn sheet_open(&self) -> bool {
        self.action_sheet.as_ref().is_some_and(|s| s.closing_at.is_none())
    }

    /// Start the message drawer sliding away; true if one was open.
    fn dismiss_sheet(&mut self) -> bool {
        match self.action_sheet.as_mut() {
            Some(s) if s.closing_at.is_none() => {
                s.closing_at = Some(std::time::Instant::now());
                true
            }
            _ => false,
        }
    }
}

/// Mobile Lampcord-style bottom drawer for message reactions & actions.
struct MessageSheet {
    src: usize,
    room: RoomKey,
    sender_name: String,
    preview: String,
    event: EventTimelineItem,
    opened_at: std::time::Instant,
    /// Set once dismissed: the drawer slides away, then is dropped.
    closing_at: Option<std::time::Instant>,
}

pub struct ChatView {
    /// The bubble corners (top-left, top-right, bottom-right, bottom-left) of the message being
    /// rendered, and whether it is yours: media takes the same shape as text bubbles.
    body_shape: ([f32; 4], bool),
    /// Videos without a thumbnail of their own: their first frame, once grabbed (`None` while
    /// grabbing or when it can't be).
    video_frames: HashMap<String, Option<Arc<gpui::RenderImage>>>,
    avatars: Entity<AvatarStore>,
    mgr: Arc<AccountManager>,
    rt: Handle,
    summary: RoomSummary,
    account_label: SharedString,
    account_color: u32,
    sources: Vec<Source>,
    rows: Vec<Row>,
    list: ListState,
    input: Entity<TextareaState>,
    /// When the last "typing" notice went out (None: not typing).
    typing_sent: Option<std::time::Instant>,
    /// Autocomplete for the token being typed, and the highlighted one.
    suggestions: Vec<Suggestion>,
    suggest_sel: usize,
    /// Room members, for @-autocomplete.
    members: Vec<accord_core::MemberInfo>,
    /// A line under the composer: command help, errors.
    composer_notice: Option<String>,
    notice_tx: mpsc::UnboundedSender<String>,
    /// Files being uploaded (names).
    uploads: Vec<Upload>,
    /// Decoded audio by message (`None` while it downloads).
    clips: HashMap<String, Option<crate::audio::Clip>>,
    /// A voice message being recorded.
    recording: Option<crate::audio::Recorder>,
    /// The video viewer.
    video: Option<voice::VideoView>,
    /// People in the room's call right now (MatrixRTC), checked every few seconds.
    call_people: usize,
    /// The formatting toolbar above the composer.
    format_open: bool,
    emoji_open: Option<EmojiTarget>,
    emoji_query: Entity<InputState>,
    emoji_group: usize,
    /// Custom emoji and sticker packs usable here.
    packs: Vec<accord_core::EmotePack>,
    emoji_tone: emojis::SkinTone,
    /// Spoilers revealed, per message.
    revealed: HashMap<String, std::collections::HashSet<usize>>,
    /// Link previews (None while loading or when there is none).
    previews: HashMap<String, Option<accord_core::UrlPreview>>,
    /// Images the person asked to load (when automatic loading is off).
    load_requested: std::collections::HashSet<String>,
    /// A message to highlight briefly after jumping to it.
    flash: Option<String>,
    /// Who is typing (display names).
    typing: Vec<String>,
    /// People whose identity changed (shown above the composer until acknowledged).
    identity_warnings: Vec<accord_core::IdentityWarning>,
    /// The other person's online status in a DM, when their server shares it.
    presence: Option<accord_core::PresenceInfo>,
    /// Pinned message IDs.
    pinned: Vec<String>,
    /// Pending join requests in a knock room (only watched when you may approve them).
    knock_count: usize,
    /// What you may do in this room (single-room chats; default elsewhere).
    perms: accord_core::RoomPermissions,
    /// Poll history dialog: `Some(false)` shows active polls, `Some(true)` ended ones.
    poll_history: Option<bool>,
    lightbox: Option<reading::Lightbox>,
    /// Image viewer: zoom (1 = fit), pan offset when zoomed, and the swipe-down distance.
    lightbox_zoom: f32,
    lightbox_pan: (f32, f32),
    lightbox_swipe: f32,
    /// Runs of state events the person expanded.
    expanded_states: std::collections::HashSet<String>,
    /// The thread this view shows, if it is a thread panel.
    thread_root: Option<String>,
    attach_open: bool,
    /// Waveform scrubbing: the clip and bar last sought to while dragging.
    scrub: Option<(String, usize)>,
    /// The document viewer (PDF, Markdown, text and code attachments), while open.
    doc: Option<reading::DocView>,
    /// Files in the pre-send preview, and its caption field.
    staged: Option<compose::Staged>,
    stage_caption: Entity<InputState>,
    header_menu_open: bool,
    pinned_open: bool,
    files_open: bool,
    poll_draft: Option<compose::PollDraft>,
    location_draft: Option<compose::LocationDraft>,
    /// Active live location beacons (`m.beacon_info` / MSC3489) in this room.
    live_beacons: Vec<accord_core::LiveBeacon>,
    /// "View source": the event's JSON.
    source_view: Option<String>,
    /// Message search: the field, the results, and whether a search is running.
    search: Option<(Entity<InputState>, Vec<accord_core::SearchHit>, bool)>,
    /// Which source the composer sends to (merged chats: newest by default).
    target: Option<usize>,
    images: HashMap<String, ImageSlot>,
    /// Composer mode: replying to / editing a message (source index, item).
    reply_to: Option<(usize, EventTimelineItem)>,
    editing: Option<(usize, EventTimelineItem)>,
    /// Delete needs a second click; holds the item key that is armed.
    /// Message whose reaction picker is open.
    react_open: Option<String>,
    /// Message whose "more" menu is open.
    menu_open: Option<String>,
    /// Mobile bottom drawer of actions/reactions for a tapped message.
    action_sheet: Option<MessageSheet>,
    /// Message waiting for the delete confirmation.
    confirm_delete: Option<(usize, EventTimelineItem)>,
    /// Toolbar button under the pointer.
    bar_hover: Option<String>,
    /// The message under the pointer (its hover bar animates in).
    hovered: Option<String>,
    /// The user card open over the conversation.
    user_card: Option<usercard::UserCard>,
    /// Reply quotes already requested from the server.
    fetched_replies: std::collections::HashSet<String>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl ChatView {
    pub fn new(
        mgr: Arc<AccountManager>,
        rt: Handle,
        avatars: Entity<AvatarStore>,
        summary: RoomSummary,
        thread_root: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let avatar_sub = cx.observe(&avatars, |_, _, cx| cx.notify());
        let key = summary.key.clone();
        let account = mgr.account(&key.account).ok();
        let (account_label, account_color) = account
            .as_ref()
            .map(|a| {
                let m = a.meta();
                (SharedString::from(m.label), m.color & 0xFFFFFF)
            })
            .unwrap_or_default();
        let own_user = account.as_ref().and_then(|a| a.client().user_id().map(|u| u.to_string())).unwrap_or_default();

        // A merged chat reads from its member rooms; anything else from itself.
        let inbox = mgr.inbox();
        let sources: Vec<Source> = if summary.merged_members.is_empty() {
            vec![Source {
                key: key.clone(),
                network: None,
                own_user: own_user.clone(),
                items: Vector::new(),
                timeline: None,
            }]
        } else {
            summary
                .merged_members
                .iter()
                .map(|m| {
                    let k = RoomKey::new(key.account, m.clone());
                    let network = inbox.get(&k).and_then(|s| s.bridge.map(|b| b.network_name));
                    Source { key: k, network, own_user: own_user.clone(), items: Vector::new(), timeline: None }
                })
                .collect()
        };

        let placeholder = if thread_root.is_some() {
            "Reply in thread".to_owned()
        } else if !summary.merged_networks.is_empty() {
            tr("Message {}").replace("{}", &summary.name)
        } else {
            match &summary.bridge {
                Some(b) => format!("Message {} ({} via {})", summary.name, b.network_name, account_label),
                None if summary.is_dm => tr("Message {}").replace("{}", &format!("@{}", summary.name)),
                None => format!("Message #{}", summary.name),
            }
        };
        // Grows to 8 lines; Enter sends, Shift+Enter starts a new line. The room's draft is back.
        let input =
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true).placeholder(placeholder));
        if let Some(draft) = compose::take_draft(&key) {
            input.update(cx, |s, cx| s.set_value(draft, window, cx));
        }
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { secondary: false, shift: false } => {
                if this.suggestions.is_empty() {
                    this.send(window, cx)
                } else {
                    this.accept_suggestion(this.suggest_sel, window, cx)
                }
            }
            InputEvent::Change => this.on_text_changed(cx),
            _ => {}
        });
        let emoji_query = cx.new(|cx| InputState::new(window, cx));
        let stage_caption = cx.new(|cx| InputState::new(window, cx));
        let emoji_sub = cx.observe(&emoji_query, |_, _, cx| cx.notify());

        // Errors from slash commands come back here.
        let (notice_tx, mut notice_rx) = mpsc::unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Some(n) = notice_rx.next().await {
                if this
                    .update(cx, |this, cx| {
                        this.composer_notice = Some(n);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Who is typing (not in thread panels).
        if thread_root.is_none() {
            let (mgr, key) = (mgr.clone(), key.clone());
            let (ttx, mut trx) = mpsc::unbounded::<Vec<String>>();
            rt.spawn(async move {
                let Ok(a) = mgr.account(&key.account) else { return };
                let Ok(stream) = a.typing_stream(&key.room) else { return };
                futures::pin_mut!(stream);
                while let Some(names) = stream.next().await {
                    if ttx.unbounded_send(names).is_err() {
                        break;
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                while let Some(names) = trx.next().await {
                    if this
                        .update(cx, |this, cx| {
                            this.typing = names;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

        // Identity changes of people in the room.
        if thread_root.is_none() {
            let (mgr, key) = (mgr.clone(), key.clone());
            let (wtx, mut wrx) = mpsc::unbounded::<Vec<accord_core::IdentityWarning>>();
            rt.spawn(async move {
                let Ok(a) = mgr.account(&key.account) else { return };
                let Ok(stream) = a.identity_warnings(&key.room).await else { return };
                futures::pin_mut!(stream);
                while let Some(w) = stream.next().await {
                    if wtx.unbounded_send(w).is_err() {
                        break;
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                while let Some(w) = wrx.next().await {
                    if this
                        .update(cx, |this, cx| {
                            this.identity_warnings = w;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

        // Online status in DMs, refreshed every minute while the chat is open.
        if summary.is_dm && thread_root.is_none() {
            let (mgr, key, rt) = (mgr.clone(), key.clone(), rt.clone());
            cx.spawn(async move |this, cx| loop {
                let (mgr, key) = (mgr.clone(), key.clone());
                let task = on_backend(&rt, async move {
                    Ok::<_, accord_core::Error>(mgr.account(&key.account)?.dm_presence(&key.room).await)
                });
                let p = task.await.and_then(Result::ok).flatten();
                if this
                    .update(cx, |this, cx| {
                        if this.presence != p {
                            this.presence = p;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_secs(60)).await;
            })
            .detach();
        }

        // Whether a call is going in the room.
        if thread_root.is_none() {
            let (mgr, key) = (mgr.clone(), key.clone());
            cx.spawn(async move |this, cx| loop {
                let n = mgr.account(&key.account).map(|a| a.call_participants(&key.room).len()).unwrap_or(0);
                let alive = this
                    .update(cx, |this, cx| {
                        if this.call_people != n {
                            this.call_people = n;
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
            })
            .detach();
        }

        // Custom emoji and sticker packs.
        if thread_root.is_none() {
            let (mgr, key) = (mgr.clone(), key.clone());
            let task = on_backend(&rt, async move {
                Ok::<_, accord_core::Error>(mgr.account(&key.account)?.emote_packs(&key.room).await)
            });
            cx.spawn(async move |this, cx| {
                if let Some(Ok(packs)) = task.await {
                    let _ = this.update(cx, |this, _| this.packs = packs);
                }
            })
            .detach();
        }

        // Members, for @-autocomplete.
        {
            let (mgr, key) = (mgr.clone(), key.clone());
            // Huge rooms (thousands of people): only those already seen, not the whole list.
            let big = summary.joined_members > 1000;
            let task = on_backend(&rt, async move {
                let a = mgr.account(&key.account)?;
                if big {
                    a.members_known(&key.room).await
                } else {
                    a.members(&key.room).await
                }
            });
            cx.spawn(async move |this, cx| {
                if let Some(Ok(members)) = task.await {
                    let _ = this.update(cx, |this, _| this.members = members);
                }
            })
            .detach();
        }

        let (tx, mut rx) = mpsc::unbounded::<TimelineMsg>();
        for (ix, src) in sources.iter().enumerate() {
            let (mgr, key, tx) = (mgr.clone(), src.key.clone(), tx.clone());
            let thread = thread_root.clone();
            let private_receipts = crate::prefs::Prefs::get(cx).private_receipts;
            rt.spawn(async move {
                let run = async {
                    let account = mgr.account(&key.account)?;
                    let tl = match &thread {
                        Some(root) => account.thread_timeline(&key.room, root).await?,
                        None => account.timeline(&key.room).await?,
                    };
                    let _ = tx.unbounded_send(TimelineMsg::Ready(ix, tl.clone()));
                    let (items, stream) = tl.subscribe().await;
                    let _ = tx.unbounded_send(TimelineMsg::Reset(ix, items));
                    if private_receipts {
                        let _ = tl.mark_read_with(true).await;
                    } else {
                        let _ = account.mark_room_read(&key.room).await;
                    }
                    let tl2 = tl.clone();
                    tokio::spawn(async move {
                        let _ = tl2.paginate_back(50).await;
                    });
                    futures::pin_mut!(stream);
                    while let Some(diffs) = stream.next().await {
                        if tx.unbounded_send(TimelineMsg::Diffs(ix, diffs)).is_err() {
                            break;
                        }
                    }
                    Ok::<_, accord_core::Error>(())
                };
                if let Err(e) = run.await {
                    let _ = tx.unbounded_send(TimelineMsg::Error(e.to_string()));
                }
            });
        }
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    match msg {
                        TimelineMsg::Ready(ix, tl) => this.sources[ix].timeline = Some(tl),
                        TimelineMsg::Reset(ix, items) => this.sources[ix].items = items,
                        TimelineMsg::Diffs(ix, diffs) => {
                            for d in diffs {
                                d.apply(&mut this.sources[ix].items);
                            }
                        }
                        TimelineMsg::Error(e) => this.error = Some(e),
                    }
                    this.rebuild_rows();
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Moderators of a single (non-thread) room see a live "people want to join" banner.
        if sources.len() == 1 && thread_root.is_none() {
            let (kmgr, kkey) = (mgr.clone(), sources[0].key.clone());
            enum ModMsg {
                Perms(accord_core::RoomPermissions),
                Knocks(usize),
            }
            let (ktx, mut krx) = mpsc::unbounded::<ModMsg>();
            rt.spawn(async move {
                let Ok(account) = kmgr.account(&kkey.account) else { return };
                let perms = account.permissions(&kkey.room).await.unwrap_or_default();
                let _ = ktx.unbounded_send(ModMsg::Perms(perms));
                if !(perms.invite || perms.kick) {
                    return;
                }
                let Ok(stream) = account.watch_knock_requests(&kkey.room).await else { return };
                futures::pin_mut!(stream);
                while let Some(list) = stream.next().await {
                    if ktx.unbounded_send(ModMsg::Knocks(list.len())).is_err() {
                        break;
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                while let Some(msg) = krx.next().await {
                    let alive = this.update(cx, |this, cx| {
                        match msg {
                            ModMsg::Perms(p) => this.perms = p,
                            ModMsg::Knocks(n) => this.knock_count = n,
                        }
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        // Load active live location beacons in this room.
        if let Some(first) = sources.first() {
            let mgr = mgr.clone();
            let key = first.key.clone();
            let (b_tx, mut b_rx) = futures::channel::oneshot::channel::<Vec<accord_core::LiveBeacon>>();
            rt.spawn(async move {
                if let Ok(acct) = mgr.account(&key.account) {
                    if let Ok(beacons) = acct.live_beacons(&key.room).await {
                        let _ = b_tx.send(beacons);
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                if let Ok(beacons) = (&mut b_rx).await {
                    if !beacons.is_empty() {
                        let _ = this.update(cx, |t, cx| {
                            t.live_beacons = beacons;
                            cx.notify();
                        });
                    }
                }
            })
            .detach();
        }

        Self {
            mgr,
            rt,
            summary,
            account_label,
            account_color,
            sources,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Bottom, px(600.)),
            input,
            typing_sent: None,
            suggestions: Vec::new(),
            suggest_sel: 0,
            members: Vec::new(),
            composer_notice: None,
            notice_tx,
            uploads: Vec::new(),
            clips: HashMap::new(),
            recording: None,
            video: None,
            call_people: 0,
            format_open: false,
            emoji_open: None,
            emoji_query,
            emoji_group: 0,
            packs: Vec::new(),
            emoji_tone: emojis::SkinTone::Default,
            revealed: HashMap::new(),
            previews: HashMap::new(),
            load_requested: Default::default(),
            flash: None,
            body_shape: ([20.; 4], false),
            video_frames: HashMap::new(),
            typing: Vec::new(),
            identity_warnings: Vec::new(),
            presence: None,
            pinned: Vec::new(),
            knock_count: 0,
            perms: Default::default(),
            poll_history: None,
            lightbox: None,
            lightbox_zoom: 1.,
            lightbox_pan: (0., 0.),
            lightbox_swipe: 0.,
            expanded_states: Default::default(),
            thread_root,
            source_view: None,
            attach_open: false,
            scrub: None,
            doc: None,
            staged: None,
            stage_caption,
            header_menu_open: false,
            pinned_open: false,
            files_open: false,
            poll_draft: None,
            location_draft: None,
            live_beacons: Vec::new(),
            search: None,
            target: None,
            images: HashMap::new(),
            reply_to: None,
            editing: None,
            react_open: None,
            menu_open: None,
            action_sheet: None,
            confirm_delete: None,
            bar_hover: None,
            hovered: None,
            user_card: None,
            fetched_replies: Default::default(),
            error: None,
            avatars,
            _subs: vec![sub, avatar_sub, emoji_sub],
        }
    }

    pub fn set_summary(&mut self, summary: RoomSummary) {
        self.summary = summary;
    }

    /// Mark all sources of this open conversation as read (used by `Shift+Esc`).
    pub(crate) fn mark_current_read(&self) {
        let tls: Vec<_> = self.sources.iter().filter_map(|s| s.timeline.clone()).collect();
        self.rt.spawn(async move {
            for tl in tls {
                let _ = tl.mark_read_with(false).await;
            }
        });
    }

    fn render_live_beacons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let active: Vec<&accord_core::LiveBeacon> = self.live_beacons.iter().filter(|b| b.is_active(now_ms)).collect();
        if active.is_empty() {
            return None;
        }
        let mut stack = div().mx(px(16.)).mb(px(6.)).flex().flex_col().gap(px(6.));
        for (i, b) in active.into_iter().enumerate() {
            let rem = b.remaining_label(now_ms);
            let tile = b.last_lat.zip(b.last_lon).map(|(la, lo)| accord_core::osm_tile_url(la, lo, 15));
            let map_url = b
                .last_lat
                .zip(b.last_lon)
                .map(|(la, lo)| format!("https://www.openstreetmap.org/?mlat={la}&mlon={lo}#map=15/{la}/{lo}"));
            let own = b.own;
            stack = stack.child(
                div()
                    .id(SharedString::from(format!("live-beacon-{i}")))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(14.))
                    .bg(c(SURFACE_HIER))
                    .border_1()
                    .border_color(c(ColorRole::OUTLINE_VARIANT))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when_some(tile, |d, url| {
                        d.child(
                            gpui::img(SharedString::from(url))
                                .size(px(44.))
                                .rounded(px(8.))
                                .object_fit(gpui::ObjectFit::Cover),
                        )
                    })
                    .child(icon("my_location", 20., PRIMARY))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(typo(div().truncate(), TypeRole::LabelLarge).child(b.description.clone()))
                            .child(
                                typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodySmall)
                                    .child(format!("{} · Live · {rem}", if own { "You" } else { &b.sender })),
                            ),
                    )
                    .when_some(map_url, |d, url| {
                        d.child(
                            MaterialButton::new(SharedString::from(format!("beacon-map-{i}")))
                                .variant(ButtonVariant::Text)
                                .child(tr("Map"))
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .when(own, |d| {
                        d.child(
                            MaterialButton::new(SharedString::from(format!("beacon-stop-{i}")))
                                .variant(ButtonVariant::Tonal)
                                .child(tr("Stop sharing"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.live_beacons.retain(|b| !b.own);
                                    let src = this.send_target();
                                    let key = this.sources[src].key.clone();
                                    let mgr = this.mgr.clone();
                                    let tx = this.notice_tx.clone();
                                    this.rt.spawn(async move {
                                        if let Ok(acct) = mgr.account(&key.account) {
                                            if let Err(e) = acct.stop_live_location(&key.room).await {
                                                let _ = tx.unbounded_send(format!("Couldn't stop live location: {e}"));
                                            }
                                        }
                                    });
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        Some(stack.into_any_element())
    }

    fn rebuild_rows(&mut self) {
        let shown = |e: &EventTimelineItem| {
            let c = e.content();
            c.as_message().is_some() || c.is_unable_to_decrypt() || c.is_redacted()
        };
        let mut rows = Vec::new();
        if self.sources.len() == 1 {
            for item in self.sources[0].items.iter() {
                if let Some(v) = item.as_virtual() {
                    match v {
                        VirtualTimelineItem::DateDivider(ts) => rows.push(Row::Date(fmt_date(u64::from(ts.0)))),
                        VirtualTimelineItem::ReadMarker => rows.push(Row::NewMarker),
                        _ => {}
                    }
                } else if item.as_event().is_some_and(shown) {
                    rows.push(Row::Event { src: 0, item: item.clone() });
                } else if item.as_event().and_then(Self::state_text).is_some() {
                    // Consecutive state events collapse into one row.
                    match rows.last_mut() {
                        Some(Row::States(run)) => run.push(item.clone()),
                        _ => rows.push(Row::States(vec![item.clone()])),
                    }
                }
            }
        } else {
            let mut events: Vec<(u64, usize, Arc<TimelineItem>)> = Vec::new();
            for (ix, s) in self.sources.iter().enumerate() {
                for item in s.items.iter() {
                    if let Some(e) = item.as_event().filter(|e| shown(e)) {
                        events.push((u64::from(e.timestamp().0), ix, item.clone()));
                    }
                }
            }
            events.sort_by_key(|(ts, ix, _)| (*ts, *ix));
            let mut last_day = String::new();
            for (ts, src, item) in events {
                let day = fmt_date(ts);
                if day != last_day {
                    rows.push(Row::Date(day.clone()));
                    last_day = day;
                }
                rows.push(Row::Event { src, item });
            }
        }
        self.rows = rows;
        self.list.reset(self.rows.len());
        if let Some(tl) = &self.sources[0].timeline {
            self.pinned = tl.pinned_ids();
        }
    }

    /// The source the composer sends to: chosen, else the most recently active.
    fn send_target(&self) -> usize {
        self.target.unwrap_or_else(|| {
            self.sources
                .iter()
                .enumerate()
                .max_by_key(|(_, s)| {
                    s.items.iter().rev().find_map(|i| i.as_event().map(|e| u64::from(e.timestamp().0))).unwrap_or(0)
                })
                .map(|(ix, _)| ix)
                .unwrap_or(0)
        })
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        if self.editing.is_none() && self.run_command(text.trim(), window, cx) {
            return;
        }
        enum Action {
            Send,
            Reply(accord_core::matrix_sdk::ruma::OwnedEventId),
            Edit(accord_core::matrix_sdk_ui::timeline::TimelineEventItemId),
        }
        // Replies and edits go to the room the original message is in (matters for merged chats).
        let (src_ix, action) = if let Some((ix, item)) = self.editing.take() {
            (ix, Action::Edit(item.identifier()))
        } else if let Some((ix, item)) = self.reply_to.take() {
            match item.event_id() {
                Some(id) => (ix, Action::Reply(id.to_owned())),
                None => (ix, Action::Send),
            }
        } else {
            (self.send_target(), Action::Send)
        };
        let src = &self.sources[src_ix];
        let Some(tl) = src.timeline.clone() else { return };
        let key = src.key.clone();
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        self.after_send();
        cx.notify();
        let mgr = self.mgr.clone();
        let private_receipts = crate::prefs::Prefs::get(cx).private_receipts;
        let emotes: Vec<(String, String)> = self
            .packs
            .iter()
            .flat_map(|p| p.emotes.iter().filter(|e| e.emoticon).map(|e| (e.shortcode.clone(), e.url.clone())))
            .collect();
        self.rt.spawn(async move {
            let res = match action {
                Action::Send => tl.send_text_with_emotes(&text, &emotes).await,
                Action::Reply(id) => tl.reply_text(&text, id).await,
                Action::Edit(id) => tl.edit_text(&id, &text).await,
            };
            if let Err(e) = res {
                tracing::warn!("send failed: {e}");
            }
            if private_receipts {
                let _ = tl.mark_read_with(true).await;
            } else if let Ok(a) = mgr.account(&key.account) {
                let _ = a.mark_room_read(&key.room).await;
            }
        });
    }

    /// Polls can be ended by their creator, or by moderators who may remove others' messages.
    fn can_end_poll(&self, own: bool) -> bool {
        own || (self.sources.len() == 1 && self.perms.redact_others)
    }

    /// Send `m.poll.end` for the poll started by `start_id`.
    fn end_poll(&mut self, src: usize, start_id: String, cx: &mut Context<Self>) {
        let Some(tl) = self.sources.get(src).and_then(|s| s.timeline.clone()) else { return };
        let tx = self.notice_tx.clone();
        self.rt.spawn(async move {
            if let Err(e) = tl.end_poll(&start_id, None).await {
                let _ = tx.unbounded_send(format!("Couldn't end the poll: {e}"));
            }
        });
        cx.notify();
    }

    /// Show the poll history dialog (active polls first).
    pub fn open_poll_history(&mut self, cx: &mut Context<Self>) {
        self.poll_history = Some(false);
        cx.notify();
    }

    fn start_reply(&mut self, src: usize, item: &EventTimelineItem, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.reply_to = Some((src, item.clone()));
        self.input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn start_edit(&mut self, src: usize, item: &EventTimelineItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = item.content().as_message() else { return };
        let text = m.body().to_owned();
        self.reply_to = None;
        self.editing = Some((src, item.clone()));
        self.input.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Jump to a message by ID (from a link); returns whether it is loaded.
    pub fn reveal_event(&mut self, event_id: &str, cx: &mut Context<Self>) -> bool {
        self.jump_to_event(event_id, cx)
    }

    /// Your newest message that can still be edited (for Up in an empty composer).
    fn last_own_editable(&self) -> Option<(usize, EventTimelineItem)> {
        self.rows.iter().rev().find_map(|row| match row {
            Row::Event { src, item } => {
                item.as_event().filter(|e| e.is_own() && e.is_editable()).map(|e| (*src, e.clone()))
            }
            _ => None,
        })
    }

    fn cancel_compose_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.reply_to = None;
        cx.notify();
    }

    fn delete(&mut self, src: usize, item: &EventTimelineItem, cx: &mut Context<Self>) {
        self.confirm_delete = None;
        let Some(tl) = self.sources.get(src).and_then(|s| s.timeline.clone()) else { return };
        let id = item.identifier();
        self.rt.spawn(async move {
            if let Err(e) = tl.redact(&id, None).await {
                tracing::warn!("delete failed: {e}");
            }
        });
        cx.notify();
    }

    /// Quote shown above a reply. Fetches the replied-to event once if it isn't loaded.
    fn render_reply_quote(&mut self, src: usize, ev: &EventTimelineItem, cx: &mut Context<Self>) -> Option<AnyElement> {
        let details = ev.content().in_reply_to()?;
        let (who, text) = match &details.event {
            TimelineDetails::Ready(e) => {
                let who = match &e.sender_profile {
                    TimelineDetails::Ready(p) => p.display_name.clone().unwrap_or_else(|| e.sender.to_string()),
                    _ => e.sender.to_string(),
                };
                let text = if e.content.is_redacted() {
                    "Message deleted".to_owned()
                } else if let Some(m) = e.content.as_message() {
                    accord_core::rooms_message_body(m.msgtype())
                } else {
                    "Message".to_owned()
                };
                (who, text)
            }
            TimelineDetails::Unavailable => {
                let id = details.event_id.to_string();
                if self.fetched_replies.insert(id) {
                    if let Some(tl) = self.sources.get(src).and_then(|s| s.timeline.clone()) {
                        let item_id = ev.identifier();
                        self.rt.spawn(async move {
                            if let accord_core::matrix_sdk_ui::timeline::TimelineEventItemId::EventId(own) = item_id {
                                let _ = tl.inner().fetch_details_for_event(&own).await;
                            }
                        });
                    }
                }
                ("…".to_owned(), "Loading reply".to_owned())
            }
            _ => ("…".to_owned(), "Loading reply".to_owned()),
        };
        // Clicking the quote jumps to the original message.
        let target = details.event_id.to_string();
        Some(
            div()
                .id(SharedString::from(format!("quote-{}-{target}", item_key(ev))))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.jump_to_event(&target, cx) {
                        this.composer_notice = Some("The original message is further back than what is loaded.".into());
                        cx.notify();
                    }
                }))
                .flex()
                .items_center()
                .gap(px(6.))
                .mb(px(2.))
                .text_size(px(13.))
                .text_color(c(ON_VAR))
                .child(icon("reply", 14., ON_MUTED))
                .child(div().font_weight(FontWeight::BOLD).text_color(sender_color(&who)).child(who))
                .child(div().truncate().max_w(px(520.)).child(text))
                .into_any_element(),
        )
    }

    fn toggle_reaction(&mut self, src: usize, item: &EventTimelineItem, reaction: &str) {
        let Some(tl) = self.sources.get(src).and_then(|s| s.timeline.clone()) else { return };
        let id = item.identifier();
        let reaction = reaction.to_owned();
        self.rt.spawn(async move {
            if let Err(e) = tl.toggle_reaction(&id, &reaction).await {
                tracing::warn!("reaction failed: {e}");
            }
        });
    }

    fn load_image(
        &mut self,
        key: String,
        source: MediaSource,
        thumb: Option<MediaSource>,
        account: RoomKey,
        cx: &mut Context<Self>,
    ) {
        if self.images.contains_key(&key) {
            return;
        }
        self.images.insert(key.clone(), ImageSlot::Loading);
        let mgr = self.mgr.clone();
        let fetch = on_backend(&self.rt, async move {
            let a = mgr.account(&account.account)?;
            match (thumb, &source) {
                // Encrypted media: the sender's thumbnail if any, else the file itself.
                (Some(t), _) => a.media_source(t, None).await,
                (None, MediaSource::Plain(_)) => match a.media_source(source.clone(), Some((800, 600))).await {
                    Ok(b) => Ok(b),
                    Err(_) => a.media_source(source, None).await,
                },
                (None, _) => a.media_source(source, None).await,
            }
        });
        cx.spawn(async move |this, cx| {
            let slot = match fetch.await {
                Some(Ok(bytes)) => match sniff_format(&bytes) {
                    Some(f) => ImageSlot::Ready(Arc::new(Image::from_bytes(f, bytes))),
                    None => ImageSlot::Failed,
                },
                _ => ImageSlot::Failed,
            };
            let _ = this.update(cx, |this, cx| {
                this.images.insert(key, slot);
                cx.notify();
            });
        })
        .detach();
    }

    fn save_file(&self, name: String, source: MediaSource, account: RoomKey) {
        let mgr = self.mgr.clone();
        self.rt.spawn(async move {
            let Ok(a) = mgr.account(&account.account) else { return };
            match a.media_source(source, None).await {
                Ok(bytes) => {
                    let dir = directories::UserDirs::new()
                        .and_then(|d| d.download_dir().map(ToOwned::to_owned))
                        .unwrap_or_else(std::env::temp_dir);
                    let safe: String = name.chars().map(|c| if c == '/' || c == '\\' { '_' } else { c }).collect();
                    let path = dir.join(if safe.is_empty() { "attachment".into() } else { safe });
                    if std::fs::write(&path, bytes).is_ok() {
                        crate::os::open_path(&path);
                    }
                }
                Err(e) => tracing::warn!("download failed: {e}"),
            }
        });
    }

    fn body_of(ev: &EventTimelineItem) -> Option<Body> {
        let content = ev.content();
        if content.is_redacted() {
            return Some(Body::Deleted);
        }
        if content.is_unable_to_decrypt() {
            return Some(Body::Undecryptable);
        }
        let key = ev.event_id().map(|e| e.to_string()).unwrap_or_else(|| format!("{:?}", ev.identifier()));
        if let Some(poll) = content.as_poll() {
            return Some(Body::Poll {
                start_id: ev.event_id().map(|e| e.to_string()).unwrap_or_default(),
                result: poll.results(),
                own: ev.is_own(),
            });
        }
        if let Some(sticker) = content.as_sticker() {
            let c = sticker.content();
            let source = match &c.source {
                accord_core::matrix_sdk::ruma::events::sticker::StickerMediaSource::Plain(u) => {
                    MediaSource::Plain(u.clone())
                }
                accord_core::matrix_sdk::ruma::events::sticker::StickerMediaSource::Encrypted(f) => {
                    MediaSource::Encrypted(f.clone())
                }
                _ => return None,
            };
            let (w, h) = (
                c.info.width.map(|w| u64::from(w) as f32).unwrap_or(160.).min(200.),
                c.info.height.map(|h| u64::from(h) as f32).unwrap_or(160.).min(200.),
            );
            return Some(Body::Image { key, source, thumb: None, w, h, caption: None });
        }
        let m = content.as_message()?;
        Some(match m.msgtype() {
            MessageType::Image(i) => {
                let (w, h) = i
                    .info
                    .as_ref()
                    .and_then(|info| Some((u64::from(info.width?) as f32, u64::from(info.height?) as f32)))
                    .unwrap_or((320., 240.));
                let caption = i.filename.as_ref().filter(|f| **f != i.body).map(|_| i.body.clone());
                Body::Image {
                    key,
                    source: i.source.clone(),
                    thumb: i.info.as_ref().and_then(|info| info.thumbnail_source.clone()),
                    w,
                    h,
                    caption,
                }
            }
            MessageType::Video(v) => {
                let (w, h) = v
                    .info
                    .as_ref()
                    .and_then(|info| Some((u64::from(info.width?) as f32, u64::from(info.height?) as f32)))
                    .unwrap_or((320., 180.));
                Body::Video {
                    key,
                    name: v.filename.clone().unwrap_or_else(|| v.body.clone()),
                    source: v.source.clone(),
                    thumb: v.info.as_ref().and_then(|i| i.thumbnail_source.clone()),
                    w,
                    h,
                    duration: v.info.as_ref().and_then(|i| i.duration),
                }
            }
            MessageType::File(f) => Body::File {
                name: f.filename.clone().unwrap_or_else(|| f.body.clone()),
                detail: f
                    .info
                    .as_ref()
                    .and_then(|i| i.size)
                    .map(|s| fmt_size(u64::from(s)))
                    .unwrap_or_else(|| "File".into()),
                source: f.source.clone(),
                icon: "file",
            },
            MessageType::Audio(a) => Body::Audio {
                key: key.clone(),
                name: a.filename.clone().unwrap_or_else(|| a.body.clone()),
                source: a.source.clone(),
                duration: a.info.as_ref().and_then(|i| i.duration).or_else(|| a.audio.as_ref().map(|x| x.duration)),
                waveform: a
                    .audio
                    .as_ref()
                    .filter(|x| !x.waveform.is_empty())
                    .map(|x| x.waveform.iter().map(|v| u64::from(v.get()) as f32 / 1024.).collect()),
                voice: a.voice.is_some(),
            },
            MessageType::Location(l) => Body::Location { text: l.body.clone(), uri: l.geo_uri.clone() },
            other => {
                use accord_core::matrix_sdk::ruma::events::room::message::MessageFormat;
                let (plain, formatted, notice) = match other {
                    MessageType::Text(t) => (t.body.clone(), t.formatted.clone(), false),
                    MessageType::Notice(n) => (n.body.clone(), n.formatted.clone(), true),
                    MessageType::Emote(e) => (format!("* {}", e.body), None, false),
                    _ => (m.body().to_owned(), None, false),
                };
                let blocks = match formatted.filter(|f| f.format == MessageFormat::Html) {
                    Some(f) => crate::richtext::parse_html(&f.body),
                    None => crate::richtext::parse_plain(&plain),
                };
                Body::Text { blocks, edited: m.is_edited(), notice }
            }
        })
    }

    fn render_body(
        &mut self,
        body: Body,
        room: &RoomKey,
        local: bool,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match body {
            Body::Text { blocks, edited, notice } => {
                let preview = crate::richtext::web_links(&blocks)
                    .into_iter()
                    .next()
                    .and_then(|url| self.url_preview(&url, room, cx));
                let ctx = self.text_ctx(key, cx);
                let text = crate::richtext::render(&blocks, &ctx, window, cx);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .when(local, |d| d.opacity(0.6))
                    .when(notice, |d| d.opacity(0.85))
                    .child(text)
                    .when(edited, |d| d.child(div().text_size(px(11.)).text_color(c(ON_MUTED)).child("(edited)")))
                    .children(preview)
                    .into_any_element()
            }
            Body::Poll { start_id, result, own } => self.render_poll(start_id, result, own, room, cx),
            Body::Location { text, uri } => {
                let coords = uri.trim_start_matches("geo:").split(';').next().unwrap_or_default().to_owned();
                let (lat, lon) = coords.split_once(',').unwrap_or(("0", "0"));
                let url = format!("https://www.openstreetmap.org/?mlat={lat}&mlon={lon}#map=15/{lat}/{lon}");
                let tile_url = accord_core::parse_geo_uri(&uri).map(|(la, lo)| accord_core::osm_tile_url(la, lo, 15));
                div()
                    .id(SharedString::from(format!("loc-{key}")))
                    .accessible(gpui::Role::Link, "Open location in a map")
                    .w(px(280.))
                    .rounded(px(16.))
                    .overflow_hidden()
                    .bg(c(SURFACE_HIER))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .when_some(tile_url, |d, tile| {
                        d.child(
                            div()
                                .relative()
                                .w_full()
                                .h(px(120.))
                                .bg(c(SURFACE_HI))
                                .child(
                                    gpui::img(SharedString::from(tile))
                                        .w_full()
                                        .h_full()
                                        .object_fit(gpui::ObjectFit::Cover),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            div()
                                                .size(px(32.))
                                                .rounded_full()
                                                .bg(c(PRIMARY))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(icon("location_on", 20., ON_PRIMARY)),
                                        ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .p(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(icon("location_on", 22., PRIMARY))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w(px(0.))
                                    .child(typo(div().truncate(), TypeRole::TitleSmall).child(text))
                                    .child(
                                        typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall)
                                            .child(format!("{coords} · Open map")),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            Body::Deleted => div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(14.))
                .italic()
                .text_color(c(ON_MUTED))
                .child(icon("delete", 14., ON_MUTED))
                .child(tr("Message deleted"))
                .into_any_element(),
            Body::Undecryptable => div()
                .text_size(px(15.))
                .italic()
                .text_color(c(ON_VAR))
                .child("🔒 Waiting for the key to decrypt this message")
                .into_any_element(),
            Body::Image { key, source, thumb, w, h, caption } => {
                let scale = (420. / w).min(320. / h).min(1.);
                let (dw, dh) = ((w * scale).max(80.), (h * scale).max(60.));
                let full = source.clone();
                if !crate::prefs::Prefs::get(cx).autoload_images
                    && !self.load_requested.contains(&key)
                    && !self.images.contains_key(&key)
                {
                    // Automatic loading is off: a placeholder to click.
                    let k = key.clone();
                    return div()
                        .id(SharedString::from(format!("load-{key}")))
                        .accessible(gpui::Role::Button, "Load image")
                        .w(px(dw))
                        .h(px(dh.min(160.)))
                        .rounded(px(18.))
                        .bg(c(SURFACE_HIER))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.load_requested.insert(k.clone());
                            cx.notify();
                        }))
                        .child(icon("image", 20., ON_VAR))
                        .child(typo(div().text_color(c(ON_VAR)), TypeRole::LabelLarge).child(tr("Load image")))
                        .into_any_element();
                }
                self.load_image(key.clone(), source, thumb, room.clone(), cx);
                let frame = div()
                    .id(SharedString::from(format!("img-{key}")))
                    .accessible(gpui::Role::Image, "Image, open full size")
                    .w(px(dw))
                    .h(px(dh))
                    .overflow_hidden()
                    .bg(c(SURFACE_HI));
                let (corners, own) = self.body_shape;
                // With a caption below, the image's bottom corners join it.
                let corners = if caption.is_some() { [corners[0], corners[1], 6., 6.] } else { corners };
                let frame = shaped(frame, corners);
                let frame = match self.images.get(&key) {
                    Some(ImageSlot::Ready(image)) => {
                        // Click opens the full-size viewer.
                        let (image2, room2, name) =
                            (image.clone(), room.clone(), caption.clone().unwrap_or_else(|| "image".into()));
                        frame
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.lightbox = Some((image2.clone(), name.clone(), full.clone(), room2.clone()));
                                this.lightbox_zoom = 1.;
                                this.lightbox_pan = (0., 0.);
                                this.lightbox_swipe = 0.;
                                cx.notify();
                            }))
                            // Images aren't clipped by their parent's corners: round them too.
                            .child(shaped(img(image.clone()).w(px(dw)).h(px(dh)), corners))
                    }
                    Some(ImageSlot::Failed) => frame
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.))
                        .text_color(c(ON_VAR))
                        .child(tr("Image unavailable")),
                    _ => frame,
                };
                // The caption is a text bubble under the image, joined to it.
                let bottom = self.body_shape.0;
                let caption = caption.map(|cap| {
                    shaped(div(), [6., 6., bottom[2], bottom[3]])
                        .px(px(14.))
                        .py(px(8.))
                        .bg(c(if own { PRIMARY_CONT } else { SURFACE_HI }))
                        .text_size(px(15.))
                        .text_color(c(ON))
                        .child(cap)
                });
                div().flex().flex_col().gap(px(2.)).child(frame).children(caption).into_any_element()
            }
            Body::File { name, detail, source, icon: ic } => {
                let room = room.clone();
                let label = name.clone();
                // Previewable documents open in the viewer; the download icon still saves.
                let kind = crate::viewer::kind_for(&name, None);
                let (save_name, save_source, save_room) = (name.clone(), source.clone(), room.clone());
                div()
                    .id(SharedString::from(format!("file-{name}-{detail}")))
                    .accessible(gpui::Role::Button, format!("Download {name}"))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .w(px(320.))
                    .px(px(14.))
                    .py(px(12.))
                    .map(|d| shaped(d, self.body_shape.0))
                    .bg(c(if self.body_shape.1 { PRIMARY_CONT } else { SURFACE_HI }))
                    .cursor_pointer()
                    .when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.bg(c(SURFACE_HIER))))
                    .on_click(cx.listener(move |this, _, _, cx| match &kind {
                        Some(k) => this.open_doc(name.clone(), source.clone(), room.clone(), k.clone(), cx),
                        None => this.save_file(name.clone(), source.clone(), room.clone()),
                    }))
                    .child(
                        div()
                            .size(px(40.))
                            .rounded(px(12.))
                            .bg(c(ON_PRIMARY))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(ic, 20., PRIMARY)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.))
                            .flex_1()
                            .child(div().text_size(px(14.)).font_weight(FontWeight::BOLD).truncate().child(label))
                            .child(div().text_size(px(12.)).text_color(c(ON_VAR)).child(detail)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("file-save-{save_name}")))
                            .accessible(gpui::Role::Button, "Save")
                            .p(px(4.))
                            .rounded_full()
                            .when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.bg(c(SURFACE_HIER))))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.save_file(save_name.clone(), save_source.clone(), save_room.clone());
                            }))
                            .child(icon("download", 18., ON_VAR)),
                    )
                    .into_any_element()
            }
            Body::Video { key, name, source, thumb, w, h, duration } => {
                self.render_video_tile(key, name, source, thumb, w, h, duration, room, cx)
            }
            Body::Audio { key, name, source, duration, waveform, voice } => {
                self.render_audio(key, name, source, duration, waveform, voice, room, window, cx)
            }
        }
    }

    fn render_reactions(
        &mut self,
        src: usize,
        ix: usize,
        ev: &EventTimelineItem,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let reactions = ev.reactions();
        if reactions.is_empty() {
            return None;
        }
        let own = self.sources[src].own_user.clone();
        let mut row = div().flex().flex_wrap().gap(px(6.)).mt(px(6.));
        for (key, senders) in reactions.iter() {
            let mine = senders.keys().any(|u| u.as_str() == own);
            let k = key.clone();
            let item = ev.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("react-{ix}-{key}")))
                    .accessible(gpui::Role::Button, format!("{key}, {} reacted", senders.len()))
                    .h(px(28.))
                    .px(px(10.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(13.))
                    .border_1()
                    .cursor_pointer()
                    .when(mine, |d| d.bg(c(PRIMARY_CONT)).border_color(hex(0x6C5DD3)))
                    .when(!mine, |d| {
                        d.bg(c(SURFACE_HIER)).border_color(hex(0x343A46)).when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.border_color(c(OUTLINE))))
                    })
                    .on_click(cx.listener(move |this, _, _, _| this.toggle_reaction(src, &item, &k)))
                    .child(key.clone())
                    .child(
                        div()
                            .text_color(c(if mine { ON_PRIMARY_CONT } else { ON_VAR }))
                            .child(senders.len().to_string()),
                    ),
            );
        }
        Some(row.into_any_element())
    }

    /// A timeline row; messages that have only just arrived (or been sent) rise into place. The
    /// animation is keyed on the timeline's own id, which a sent message keeps once the server
    /// confirms it, so it plays once.
    fn render_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let fresh = match self.rows.get(ix) {
            Some(Row::Event { item, .. }) => item.as_event().and_then(|ev| {
                let now = chrono::Utc::now().timestamp_millis();
                let age = now - i64::from(ev.timestamp().0);
                (age.abs() < FRESH_MS).then(|| SharedString::from(format!("msg-in-{}", item.unique_id().0)))
            }),
            _ => None,
        };
        let el = self.render_row(ix, window, cx);
        match fresh {
            Some(id) => enter(div().w_full().child(el), id, 10.).into_any_element(),
            None => el,
        }
    }

    fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else { return div().into_any_element() };
        let (src, item) = match row {
            Row::Date(d) => return divider(d, false).into_any_element(),
            Row::NewMarker => return divider("New".into(), true).into_any_element(),
            Row::States(items) => return self.render_states(ix, &items, cx),
            Row::Event { src, item } => (src, item),
        };
        let Some(ev) = item.as_event() else { return div().into_any_element() };
        let Some(body) = Self::body_of(ev) else { return div().into_any_element() };
        let sender = ev.sender().to_string();
        let name = match ev.sender_profile() {
            TimelineDetails::Ready(p) => p.display_name.clone().unwrap_or_else(|| sender.clone()),
            _ => sender.clone(),
        };
        let sender_avatar = match ev.sender_profile() {
            TimelineDetails::Ready(p) => p.avatar_url.as_ref().map(|u| u.to_string()),
            _ => None,
        };
        let ts = u64::from(ev.timestamp().0);
        let time = chrono::DateTime::from_timestamp_millis(ts as i64)
            .map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
            .unwrap_or_default();

        // Consecutive messages from the same sender (and network) within 5 minutes form a group:
        // one name and avatar, bubbles joined by tighter corners.
        let grouped = self.grouped_with_prev(ix);
        let grouped_next = self.grouped_with_prev(ix + 1);
        // `own` decides the side; in the compact layout everyone is on the left without bubbles.
        let compact = crate::prefs::Prefs::get(cx).layout == crate::prefs::Layout::Compact;
        let own = ev.is_own() && !compact;
        let name_color = sender_color(&sender);
        let room = self.sources[src].key.clone();
        let network = self.sources[src].network.clone().filter(|_| self.sources.len() > 1);
        let quote = self.render_reply_quote(src, ev, cx);
        let deleted = matches!(body, Body::Deleted);
        let media = matches!(body, Body::Image { .. } | Body::File { .. } | Body::Audio { .. } | Body::Video { .. });
        let mentions = matches!(&body, Body::Text { blocks, .. }
            if !ev.is_own() && crate::richtext::mentions_me(blocks, &self.sources[src].own_user, ev.content().as_message().map(|m| m.body()).unwrap_or_default()));
        let item_key_str = item_key(ev);
        // The bubble's shape: large corners, except small ones on the sender's side where it
        // joins the previous or next bubble in its group.
        const BIG: f32 = 20.;
        const SMALL: f32 = 6.;
        let (top_join, bottom_join) = (if grouped { SMALL } else { BIG }, if grouped_next { SMALL } else { BIG });
        let (tl, top_r, bl, br) =
            if own { (BIG, top_join, BIG, bottom_join) } else { (top_join, BIG, bottom_join, BIG) };
        self.body_shape = ([tl, top_r, br, bl], own);
        let body = self.render_body(body, &room, ev.is_local_echo(), &item_key_str, window, cx);
        let reactions = self.render_reactions(src, ix, ev, cx);

        // Google-Messages-style toolbar beside the bubble: react, reply and more. It shows while
        // the message is hovered or one of its popups is open, fading on the effects token and
        // sliding 6 px on the spatial one.
        let key = item_key(ev);
        let picker_open = self.react_open.as_ref() == Some(&key);
        let menu_open = self.menu_open.as_ref() == Some(&key);
        let shown = self.hovered.as_ref() == Some(&key) || picker_open || menu_open;
        let fade = tween(
            SharedString::from(format!("bar-fade-{key}")),
            if shown { 1. } else { 0. },
            MotionToken::FastEffects,
            window,
            cx,
        )
        .clamp(0., 1.);
        let slide = tween(
            SharedString::from(format!("bar-slide-{key}")),
            if shown { 0. } else { 6. },
            MotionToken::FastSpatial,
            window,
            cx,
        );
        let group = SharedString::from(format!("msg-{ix}"));
        let this = cx.entity().downgrade();
        let tip = |id: String, text: &'static str, el: gpui::Stateful<gpui::Div>| {
            MaterialTooltip::plain(SharedString::from(id), text).placement(Placement::Bottom).trigger(el)
        };
        let mut bar = div().flex().items_center().gap(px(2.)).opacity(fade);
        if !deleted {
            let k = key.clone();
            bar = bar.child(tip(
                format!("react-tip-{key}"),
                "Reactions",
                self.bar_button(format!("react-{key}"), "add_reaction", picker_open, window, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.react_open = if this.react_open.as_ref() == Some(&k) { None } else { Some(k.clone()) };
                        cx.notify();
                    },
                )),
            ));
            if ev.can_be_replied_to() {
                let evc = ev.clone();
                bar = bar.child(tip(
                    format!("reply-tip-{key}"),
                    "Reply",
                    self.bar_button(format!("reply-{key}"), "reply", false, window, cx)
                        .on_click(cx.listener(move |this, _, window, cx| this.start_reply(src, &evc, window, cx))),
                ));
            }
            // More: a Material menu with what else can be done to the message.
            let mut menu = MaterialMenu::new(SharedString::from(format!("more-menu-{key}"))).width(200.);
            if let Some(text) = ev.content().as_message().map(|m| m.body().to_owned()) {
                menu = menu.item(
                    MaterialMenuItem::new(tr("Copy text"))
                        .leading(icon("content_copy", 20., ON_VAR))
                        .on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))),
                );
            }
            if let Some(msg) = ev.content().as_message() {
                let content = accord_core::matrix_sdk::ruma::events::room::message::RoomMessageEventContent::new(
                    msg.msgtype().clone(),
                );
                let this = this.clone();
                menu = menu.item(MaterialMenuItem::new(tr("Forward")).leading(icon("forward", 20., ON_VAR)).on_click(
                    move |_, _, cx| {
                        let content = content.clone();
                        let _ = this.update(cx, |_, cx| cx.emit(ChatEvent::Forward(Box::new(content))));
                    },
                ));
            }
            if let Some(event_id) = ev.event_id().filter(|_| self.thread_root.is_none()) {
                let (this, room2, eid) = (this.clone(), room.clone(), event_id.to_string());
                menu = menu.item(
                    MaterialMenuItem::new(tr("Reply in thread")).leading(icon("forum", 20., ON_VAR)).on_click(
                        move |_, _, cx| {
                            let (room2, eid) = (room2.clone(), eid.clone());
                            let _ = this.update(cx, |_, cx| cx.emit(ChatEvent::OpenThread(room2, eid)));
                        },
                    ),
                );
                let pinned = self.pinned.iter().any(|p| p == event_id.as_str());
                let (tl, eid) = (self.sources[src].timeline.clone(), event_id.to_string());
                let rt = self.rt.clone();
                menu = menu.item(
                    MaterialMenuItem::new(if pinned { "Unpin" } else { "Pin" })
                        .leading(icon("push_pin", 20., ON_VAR))
                        .on_click(move |_, _, _| {
                            if let Some(tl) = tl.clone() {
                                let eid = eid.clone();
                                rt.spawn(async move {
                                    if let Err(e) = tl.set_pinned(&eid, !pinned).await {
                                        tracing::warn!("pin failed: {e}");
                                    }
                                });
                            }
                        }),
                );
            }
            if let Some(json) = ev.original_json().or(ev.latest_json()).map(|j| j.json().get().to_owned()) {
                let this = this.clone();
                menu = menu.item(MaterialMenuItem::new(tr("View source")).leading(icon("code", 20., ON_VAR)).on_click(
                    move |_, _, cx| {
                        let pretty = serde_json::from_str::<serde_json::Value>(&json)
                            .ok()
                            .and_then(|v| serde_json::to_string_pretty(&v).ok())
                            .unwrap_or_else(|| json.clone());
                        let _ = this.update(cx, |this, cx| {
                            this.source_view = Some(pretty);
                            cx.notify();
                        });
                    },
                ));
            }
            if let Some(event_id) = ev.event_id() {
                let link = format!("https://matrix.to/#/{}/{}", room.room, event_id);
                menu =
                    menu.item(MaterialMenuItem::new(tr("Copy link")).leading(icon("link", 20., ON_VAR)).on_click(
                        move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone())),
                    ));
                if !ev.is_own() {
                    let (mgr, rt, key, eid, this) =
                        (self.mgr.clone(), self.rt.clone(), room.clone(), event_id.to_string(), this.clone());
                    menu = menu.item(MaterialMenuItem::new(tr("Report")).leading(icon("flag", 20., ON_VAR)).on_click(
                        move |_, _, cx| {
                            let (mgr, key, eid) = (mgr.clone(), key.clone(), eid.clone());
                            rt.spawn(async move {
                                if let Ok(a) = mgr.account(&key.account) {
                                    let _ = a.report(&key.room, &eid, None).await;
                                }
                            });
                            let _ = this.update(cx, |this, cx| {
                                this.composer_notice = Some("Reported to your server's admins.".into());
                                cx.notify();
                            });
                        },
                    ));
                }
            }
            if let (Some(poll), Some(event_id)) = (ev.content().as_poll(), ev.event_id()) {
                if poll.results().end_time.is_none() && self.can_end_poll(ev.is_own()) {
                    let (sid, this) = (event_id.to_string(), this.clone());
                    menu = menu.item(
                        MaterialMenuItem::new(tr("End poll")).leading(icon("how_to_vote", 20., ON_VAR)).on_click(
                            move |_, _, cx| {
                                let _ = this.update(cx, |this, cx| this.end_poll(src, sid.clone(), cx));
                            },
                        ),
                    );
                }
            }
            if ev.is_own() && ev.is_editable() {
                let (evc, this) = (ev.clone(), this.clone());
                menu = menu.item(MaterialMenuItem::new(tr("Edit")).leading(icon("edit", 20., ON_VAR)).on_click(
                    move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.start_edit(src, &evc, window, cx));
                    },
                ));
            }
            if ev.is_own() {
                let (evc, this) = (ev.clone(), this.clone());
                menu = menu.item(MaterialMenuItem::new(tr("Delete")).leading(icon("delete", 20., ON_VAR)).on_click(
                    move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.confirm_delete = Some((src, evc.clone()));
                            cx.notify();
                        });
                    },
                ));
            }
            let k = key.clone();
            bar = bar.child(
                MenuPopup::new(
                    SharedString::from(format!("more-{key}")),
                    self.bar_button(format!("more-btn-{key}"), "more_vert", menu_open, window, cx),
                    menu,
                )
                .open(menu_open)
                .on_open_change(cx.listener(move |this, open: &bool, _, cx| {
                    this.menu_open = if *open { Some(k.clone()) } else { None };
                    cx.notify();
                })),
            );
        }
        let bar = div()
            .absolute()
            .top_0()
            .bottom_0()
            .flex()
            .items_center()
            .map(|b| {
                // Each side slides in towards its bubble.
                if own {
                    b.right(gpui::relative(1.)).pr(px(4. + slide))
                } else {
                    b.left(gpui::relative(1.)).pl(px(4. + slide))
                }
            })
            .child(bar);

        // Reaction picker: a pill of quick reactions above the bubble.
        let picker = picker_open.then(|| {
            let mut pill = div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(4.))
                .rounded_full()
                .bg(c(SURFACE_HIER))
                .shadow(gpui_kit_material::tokens::elevation::level2());
            for r in QUICK_REACTIONS {
                let evc = ev.clone();
                pill = pill.child(
                    div()
                        .id(SharedString::from(format!("pick-{key}-{r}")))
                        .accessible(gpui::Role::Button, format!("React with {r}"))
                        .size(px(40.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(22.))
                        .cursor_pointer()
                        .when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.bg(c(SELECTED))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_reaction(src, &evc, r);
                            this.react_open = None;
                            cx.notify();
                        }))
                        .child(r),
                );
            }
            let evc = ev.clone();
            pill = pill.child(
                IconButton::new(SharedString::from(format!("pick-more-{key}")), sym("add_reaction"), "More reactions")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.react_open = None;
                        this.open_emoji(EmojiTarget::Reaction(src, Box::new(evc.clone())), window, cx);
                    })),
            );
            // Just above the bubble, so it covers neither the message nor its action bar.
            let pill = div()
                .absolute()
                .bottom(gpui::relative(1.))
                .mb(px(6.))
                .map(|d| if own { d.right(px(0.)) } else { d.left(px(0.)) })
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.react_open = None;
                    cx.notify();
                }))
                .child(pill);
            enter_overlay(pill, SharedString::from(format!("picker-{key}")), 8.)
        });

        // The bubble: own messages on the right in the primary container, others on the left on a
        // raised surface. Large corners, except small ones on the sender's side where the bubble
        // joins the previous or next one in its group.
        let phone = crate::theme::is_compact(window);
        let bubble = div()
            .id(SharedString::from(format!("bubble-{key}")))
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded_tl(px(tl))
            .rounded_tr(px(top_r))
            .rounded_bl(px(bl))
            .rounded_br(px(br))
            .map(|d| match (media, deleted) {
                (true, _) => d,
                (_, true) => d.px(px(14.)).py(px(8.)).border_1().border_color(c(OUTLINE)),
                _ if compact => d.px(px(4.)).py(px(2.)),
                _ => d
                    .px(px(14.))
                    .py(px(8.))
                    .bg(c(if own { PRIMARY_CONT } else { SURFACE_HI }))
                    .text_color(c(if own { ON_PRIMARY_CONT } else { ON })),
            })
            // Mentions of you get an outline; a message you jumped to flashes.
            .when(mentions, |d| d.border_2().border_color(c(ColorRole::TERTIARY)))
            .when(
                self.flash.as_deref() == Some(key.as_str())
                    || self.flash.as_deref() == ev.event_id().map(|e| e.as_str()),
                |d| d.border_2().border_color(c(PRIMARY)),
            )
            // On mobile, long-pressing a message (which Android maps to right-click) opens the
            // Lampcord-style bottom action drawer instead of the desktop hover toolbar.
            .when(phone && !deleted, |d| {
                let (evc, room_c, sname) = (ev.clone(), room.clone(), name.clone());
                let preview = ev
                    .content()
                    .as_message()
                    .map(|m| m.body().replace('\n', " "))
                    .unwrap_or_default();
                d.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, _, _, cx| {
                        this.action_sheet = Some(MessageSheet {
                            src,
                            room: room_c.clone(),
                            sender_name: sname.clone(),
                            preview: preview.clone(),
                            event: evc.clone(),
                            opened_at: std::time::Instant::now(),
                            closing_at: None,
                        });
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
            })
            // Double-tap (mobile) / double-click (desktop): edit your own editable message,
            // otherwise reply. Horizontal swipes stay reserved for the 3-panel navigation, so
            // there is deliberately no swipe-to-reply. Single taps (links, spoilers, media,
            // audio controls) are untouched because only the second click of a pair acts.
            .when(!deleted, |d| {
                let evc = ev.clone();
                d.on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, e: &gpui::MouseDownEvent, window, cx| {
                        if e.click_count != 2 {
                            return;
                        }
                        if let Some(action) = double_tap_action(evc.is_own(), evc.is_editable(), evc.can_be_replied_to()) {
                            match action {
                                DoubleTapAction::Edit => this.start_edit(src, &evc, window, cx),
                                DoubleTapAction::Reply => this.start_reply(src, &evc, window, cx),
                            }
                            cx.stop_propagation();
                        }
                    }),
                )
            })
            .children(quote)
            .child(body);
        let bubble = div()
            .relative()
            .max_w(gpui::relative(if phone { 0.84 } else { 0.72 }))
            .flex()
            .child(bubble)
            .when(!phone && fade > 0.01, |d| d.child(bar))
            .when(!phone, |d| d.children(picker));
        // Your bridged messages: what the network said about delivering them (Beeper).
        let delivery = (ev.is_own() && self.summary.bridge.is_some()
            || !self.summary.merged_networks.is_empty() && ev.is_own())
        .then(|| ev.event_id().and_then(|id| self.mgr.account(&room.account).ok()?.send_status(id.as_str())))
        .flatten();
        let failed_delivery = delivery.as_ref().is_some_and(|d| d.status.starts_with("FAIL"));
        let delivery_text = delivery.map(|d| match d.status.as_str() {
            s if s.starts_with("FAIL") => {
                format!("Not delivered{}", d.message.map(|m| format!(": {m}")).unwrap_or_default())
            }
            "PENDING" => "Sending…".to_owned(),
            _ if d.delivered => "Delivered".to_owned(),
            _ => "Sent".to_owned(),
        });
        // Element-style shield: a warning about who really sent an encrypted message.
        let shield = {
            use accord_core::matrix_sdk_ui::timeline::{
                TimelineEventShieldState as S, TimelineEventShieldStateCode as K,
            };
            let (red, code) = match ev.get_shield(false) {
                S::Red { code } => (true, Some(code)),
                S::Grey { code } => (false, Some(code)),
                _ => (false, None),
            };
            code.map(|code| {
                let why = match code {
                    K::AuthenticityNotGuaranteed => {
                        "The authenticity of this message can't be guaranteed on this device"
                    }
                    K::UnknownDevice => "Sent from a device that isn't known",
                    K::UnsignedDevice => "Sent from a device its owner hasn't verified",
                    K::UnverifiedIdentity => "Sent by someone you haven't verified",
                    K::VerificationViolation => "This person's verified identity changed",
                    K::MismatchedSender => "The sender doesn't match who encrypted it",
                    K::SentInClear => "Not encrypted",
                };
                (red, why)
            })
        };
        // Time under the last bubble of a group (or a delivery problem on any), on the sender's side.
        let time_el = (!grouped_next || failed_delivery || shield.is_some_and(|(red, _)| red)).then(|| {
            div()
                .px(px(4.))
                .pt(px(2.))
                .flex()
                .gap(px(6.))
                .text_size(px(11.))
                .text_color(c(ON_VAR))
                .child(time.clone())
                .when_some(shield, |d, (red, why)| {
                    d.child(MaterialTooltip::plain(SharedString::from(format!("shield-{key}")), why).trigger(
                        div().id(SharedString::from(format!("shield-icon-{key}"))).child(icon(
                            if red { "gpp_maybe" } else { "shield" },
                            13.,
                            if red { DANGER } else { ON_VAR },
                        )),
                    ))
                })
                .when_some(delivery_text, |d, t| {
                    d.child(div().text_color(c(if failed_delivery { DANGER } else { ON_VAR })).child(t))
                })
        });
        // Thread replies under this message.
        let thread = ev.content().thread_summary().filter(|_| self.thread_root.is_none()).and_then(|t| {
            let root = ev.event_id()?.to_string();
            let room2 = room.clone();
            Some(
                div()
                    .id(SharedString::from(format!("thread-{root}")))
                    .accessible(gpui::Role::Button, "Open thread")
                    .mt(px(4.))
                    .px(px(12.))
                    .py(px(4.))
                    .rounded_full()
                    .bg(c(SURFACE_HIER))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .when(!crate::theme::IS_MOBILE, |d| d.hover(|d| d.bg(c(SELECTED))))
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(ChatEvent::OpenThread(room2.clone(), root.clone()))),
                    )
                    .child(icon("forum", 14., PRIMARY))
                    .child(typo(div().text_color(c(PRIMARY)), TypeRole::LabelMedium).child(match t.num_replies {
                        1 => "1 reply".to_owned(),
                        n => format!("{n} replies"),
                    })),
            )
        });
        // A message that failed to send: retry or give up. A server that wants its terms accepted
        // first (matrix.org) says where.
        let consent = match ev.send_state() {
            Some(accord_core::matrix_sdk_ui::timeline::EventSendState::SendingFailed { error, .. }) => {
                accord_core::consent_uri(&error.to_string())
            }
            _ => None,
        };
        let failed =
            matches!(ev.send_state(), Some(accord_core::matrix_sdk_ui::timeline::EventSendState::SendingFailed { .. }))
                .then(|| {
                    let (tl1, tl2) = (self.sources[src].timeline.clone(), self.sources[src].timeline.clone());
                    let (id1, id2) = (ev.identifier(), ev.identifier());
                    let (rt1, rt2) = (self.rt.clone(), self.rt.clone());
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .mt(px(2.))
                        .child(typo(div().text_color(c(DANGER)), TypeRole::LabelMedium).child(if consent.is_some() {
                            "Your server wants you to accept its terms first"
                        } else {
                            "Couldn't send"
                        }))
                        .when_some(consent.clone(), |d, url| {
                            d.child(
                                MaterialButton::new(SharedString::from(format!("terms-{key}")))
                                    .variant(ButtonVariant::Tonal)
                                    .child(tr("Review terms"))
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                        })
                        .child(
                            MaterialButton::new(SharedString::from(format!("retry-{key}")))
                                .variant(ButtonVariant::Text)
                                .child(tr("Retry"))
                                .on_click(move |_, _, _| {
                                    if let Some(tl) = tl1.clone() {
                                        let id = id1.clone();
                                        rt1.spawn(async move {
                                            let _ = tl.retry_send(&id).await;
                                        });
                                    }
                                }),
                        )
                        .child(
                            MaterialButton::new(SharedString::from(format!("abort-{key}")))
                                .variant(ButtonVariant::Text)
                                .child(tr("Delete"))
                                .on_click(move |_, _, _| {
                                    if let Some(tl) = tl2.clone() {
                                        let id = id2.clone();
                                        rt2.spawn(async move {
                                            let _ = tl.abort_send(&id).await;
                                        });
                                    }
                                }),
                        )
                });
        // Written while offline: it waits in the send queue; it can still be cancelled.
        let queued = (failed.is_none()
            && matches!(ev.send_state(), Some(accord_core::matrix_sdk_ui::timeline::EventSendState::NotSentYet { .. }))
            && self.is_offline())
        .then(|| {
            let tl = self.sources[src].timeline.clone();
            let id = ev.identifier();
            let rt = self.rt.clone();
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .mt(px(2.))
                .child(icon("schedule", 14., ON_VAR))
                .child(typo(div().text_color(c(ON_VAR)), TypeRole::LabelMedium).child(tr("Waiting for connection")))
                .child(
                    MaterialButton::new(SharedString::from(format!("cancel-{key}")))
                        .variant(ButtonVariant::Text)
                        .child(tr("Cancel"))
                        .on_click(move |_, _, _| {
                            if let Some(tl) = tl.clone() {
                                let id = id.clone();
                                rt.spawn(async move {
                                    let _ = tl.abort_send(&id).await;
                                });
                            }
                        }),
                )
        });
        let receipts = self.receipts(ev, src);
        let receipts = self.render_receipts(&receipts, &key, cx);
        let column = div()
            .flex()
            .flex_col()
            .min_w(px(0.))
            .flex_1()
            .when(own, |d| d.items_end())
            .when(!own, |d| d.items_start())
            .when(!grouped, |d| {
                d.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .items_center()
                        .pb(px(4.))
                        .px(px(4.))
                        .when(!own, |d| {
                            d.child(
                                self.user_trigger(
                                    SharedString::from(format!("name-{key}")),
                                    src,
                                    &sender,
                                    &name,
                                    sender_avatar.clone(),
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(name_color)
                                        .when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.underline()))
                                        .child(name.clone()),
                                    cx,
                                ),
                            )
                        })
                        .when_some(network, |d, n| {
                            d.child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .px(px(7.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(c(SURFACE_HIER))
                                    .text_color(c(ON_VAR))
                                    .child(n),
                            )
                        }),
                )
            })
            .child(bubble)
            .children(reactions)
            .children(thread)
            .children(failed)
            .children(queued)
            .children(time_el)
            .children(receipts);
        let hover_key = key.clone();
        let row = div()
            .id(group.clone())
            .group(group)
            .when(!crate::theme::IS_MOBILE, |d| {
                d.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.hovered = Some(hover_key.clone());
                    } else if this.hovered.as_ref() == Some(&hover_key) {
                        this.hovered = None;
                    }
                    cx.notify();
                }))
            })
            .relative()
            .w_full()
            .flex()
            .items_end()
            .gap(px(8.))
            .px(px(12.))
            .pt(px(if grouped { 2. } else { 12. }))
            .pb(px(if grouped_next { 0. } else { 2. }));
        // Others' avatar sits beside the last bubble of their group.
        let row = if own {
            row.child(column)
        } else if grouped_next {
            row.child(div().w(px(32.)).flex_none()).child(column)
        } else {
            let account = self.sources[src].key.account;
            let image = self.avatars.update(cx, |a, cx| a.get(account, sender_avatar.as_deref(), cx));
            // Level with the bottom of the bubble, above the time line; click for their card.
            let avatar = self.user_trigger(
                SharedString::from(format!("avatar-{key}")),
                src,
                &sender,
                &name,
                sender_avatar.clone(),
                avatar_or_image(image, &sender, &name, 32.),
                cx,
            );
            row.child(div().flex_none().mb(px(18.)).child(avatar)).child(column)
        };
        // Full-width row inside an 8 px gutter, so the toolbar always sits at the right edge,
        // however short the message is.
        div().w_full().px(px(8.)).child(row).into_any_element()
    }
}

impl ChatView {
    /// Lampcord-style mobile bottom sheet for message reactions and actions.
    fn render_action_sheet(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sheet = self.action_sheet.as_ref()?;
        let src = sheet.src;
        let room = sheet.room.clone();
        let ev = sheet.event.clone();
        let sender_name = sheet.sender_name.clone();
        let preview = sheet.preview.clone();

        // Slides up on open and back down when dismissed.
        let t = crate::theme::sheet_progress(sheet.opened_at, sheet.closing_at, window);
        let scrim_a = ((0.45 * t).clamp(0.0, 1.0) * 255.0) as u32;
        let slide_y = (1.0 - t) * (f32::from(window.viewport_size().height) * 0.85).max(320.0);
        let inset = crate::os::safe_area();

        // Quick reactions row (48dp circles + add reaction button, matching Lampcord MessageItem.kt).
        let mut react_row = div().w_full().flex().items_center().justify_between().gap(px(6.));
        for r in QUICK_REACTIONS {
            let evc = ev.clone();
            react_row = react_row.child(
                div()
                    .id(SharedString::from(format!("sheet-react-{r}")))
                    .size(px(48.))
                    .rounded_full()
                    .bg(c(SURFACE_HIER))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(24.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.dismiss_sheet() {
                            return;
                        }
                        this.toggle_reaction(src, &evc, r);
                        cx.notify();
                    }))
                    .child(r),
            );
        }
        let ev_more = ev.clone();
        react_row = react_row.child(
            div()
                .id("sheet-react-more")
                .size(px(48.))
                .rounded_full()
                .bg(c(SURFACE_HIER))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if !this.dismiss_sheet() {
                        return;
                    }
                    this.open_emoji(EmojiTarget::Reaction(src, Box::new(ev_more.clone())), window, cx);
                }))
                .child(icon("add_reaction", 24., ON_VAR)),
        );

        // Build action rows in a Lampcord-style segmented Material 3 card.
        type ActionRow = (&'static str, &'static str, SharedString, bool, Box<dyn Fn(&mut ChatView, &mut Window, &mut Context<ChatView>)>);
        let mut actions: Vec<ActionRow> = Vec::new();

        if ev.can_be_replied_to() {
            let evc = ev.clone();
            actions.push((
                "sheet-reply",
                "reply",
                tr("Reply"),
                false,
                Box::new(move |this, window, cx| this.start_reply(src, &evc, window, cx)),
            ));
        }
        if let Some(event_id) = ev.event_id().filter(|_| self.thread_root.is_none()) {
            let (room2, eid) = (room.clone(), event_id.to_string());
            actions.push((
                "sheet-thread",
                "forum",
                tr("Reply in thread"),
                false,
                Box::new(move |_, _, cx| cx.emit(ChatEvent::OpenThread(room2.clone(), eid.clone()))),
            ));
        }
        if ev.is_own() && ev.is_editable() {
            let evc = ev.clone();
            actions.push((
                "sheet-edit",
                "edit",
                tr("Edit"),
                false,
                Box::new(move |this, window, cx| this.start_edit(src, &evc, window, cx)),
            ));
        }
        if let (Some(poll), Some(event_id)) = (ev.content().as_poll(), ev.event_id()) {
            if poll.results().end_time.is_none() && self.can_end_poll(ev.is_own()) {
                let sid = event_id.to_string();
                actions.push((
                    "sheet-end-poll",
                    "how_to_vote",
                    tr("End poll"),
                    false,
                    Box::new(move |this, _, cx| this.end_poll(src, sid.clone(), cx)),
                ));
            }
        }
        if let Some(text) = ev.content().as_message().map(|m| m.body().to_owned()) {
            actions.push((
                "sheet-copy",
                "content_copy",
                tr("Copy text"),
                false,
                Box::new(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))),
            ));
        }
        if let Some(msg) = ev.content().as_message() {
            let content = accord_core::matrix_sdk::ruma::events::room::message::RoomMessageEventContent::new(
                msg.msgtype().clone(),
            );
            actions.push((
                "sheet-forward",
                "forward",
                tr("Forward"),
                false,
                Box::new(move |_, _, cx| cx.emit(ChatEvent::Forward(Box::new(content.clone())))),
            ));
        }
        if let Some(event_id) = ev.event_id().filter(|_| self.thread_root.is_none()) {
            let pinned = self.pinned.iter().any(|p| p == event_id.as_str());
            let (tl, eid, rt) = (self.sources[src].timeline.clone(), event_id.to_string(), self.rt.clone());
            actions.push((
                "sheet-pin",
                "push_pin",
                SharedString::from(if pinned { "Unpin" } else { "Pin" }),
                false,
                Box::new(move |_, _, _| {
                    if let Some(tl) = tl.clone() {
                        let eid = eid.clone();
                        rt.spawn(async move {
                            if let Err(e) = tl.set_pinned(&eid, !pinned).await {
                                tracing::warn!("pin failed: {e}");
                            }
                        });
                    }
                }),
            ));
        }
        if let Some(event_id) = ev.event_id() {
            let link = format!("https://matrix.to/#/{}/{}", room.room, event_id);
            actions.push((
                "sheet-link",
                "link",
                tr("Copy link"),
                false,
                Box::new(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()))),
            ));
        }
        if let Some(json) = ev.original_json().or(ev.latest_json()).map(|j| j.json().get().to_owned()) {
            actions.push((
                "sheet-source",
                "code",
                tr("View source"),
                false,
                Box::new(move |this, _, cx| {
                    let pretty = serde_json::from_str::<serde_json::Value>(&json)
                        .ok()
                        .and_then(|v| serde_json::to_string_pretty(&v).ok())
                        .unwrap_or_else(|| json.clone());
                    this.source_view = Some(pretty);
                    cx.notify();
                }),
            ));
        }
        if let Some(event_id) = ev.event_id().filter(|_| !ev.is_own()) {
            let (mgr, rt, key, eid) = (self.mgr.clone(), self.rt.clone(), room.clone(), event_id.to_string());
            actions.push((
                "sheet-report",
                "flag",
                tr("Report"),
                true,
                Box::new(move |this, _, cx| {
                    let (mgr, key, eid) = (mgr.clone(), key.clone(), eid.clone());
                    rt.spawn(async move {
                        if let Ok(a) = mgr.account(&key.account) {
                            let _ = a.report(&key.room, &eid, None).await;
                        }
                    });
                    this.composer_notice = Some("Reported to your server's admins.".into());
                    cx.notify();
                }),
            ));
        }
        if ev.is_own() {
            let evc = ev.clone();
            actions.push((
                "sheet-delete",
                "delete",
                tr("Delete"),
                true,
                Box::new(move |this, _, cx| {
                    this.confirm_delete = Some((src, evc.clone()));
                    cx.notify();
                }),
            ));
        }

        let n = actions.len();
        let mut list = div().w_full().flex().flex_col().gap(px(2.));
        for (i, (id, ic, label, danger, action)) in actions.into_iter().enumerate() {
            let (top_r, bot_r) = match (i == 0, i + 1 == n) {
                (true, true) => (20., 20.),
                (true, false) => (20., 4.),
                (false, true) => (4., 20.),
                (false, false) => (4., 4.),
            };
            let role = if danger { ColorRole::ERROR } else { ON };
            let ic_role = if danger { ColorRole::ERROR } else { ON_VAR };
            list = list.child(
                div()
                    .id(id)
                    .w_full()
                    .h(px(50.))
                    .px(px(16.))
                    .rounded_t(px(top_r))
                    .rounded_b(px(bot_r))
                    .bg(c(SURFACE_HIER))
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.dismiss_sheet() {
                            return;
                        }
                        action(this, window, cx);
                        cx.notify();
                    }))
                    .child(icon(ic, 22., ic_role))
                    .child(typo(div().flex_1().text_color(c(role)), TypeRole::BodyLarge).child(label)),
            );
        }

        let preview_trunc: String = if preview.chars().count() > 96 {
            format!("{}…", preview.chars().take(95).collect::<String>())
        } else {
            preview
        };

        let drawer = div()
            .id("msg-action-drawer")
            .w_full()
            .max_w(px(560.))
            .max_h(gpui::relative(0.84))
            .rounded_t(px(28.))
            .bg(c(SURFACE_HI))
            .shadow(gpui_kit_material::tokens::elevation::level3())
            .relative()
            .top(px(slide_y))
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_click(|_, _, cx| cx.stop_propagation())
            // Drag handle pill (matches DiscordBottomSheet.kt: 36x4dp).
            .child(
                div()
                    .w_full()
                    .pt(px(10.))
                    .pb(px(6.))
                    .flex()
                    .justify_center()
                    .child(div().w(px(36.)).h(px(4.)).rounded_full().bg(c(ON_VAR)).opacity(0.4)),
            )
            .child(
                div()
                    .id("msg-action-drawer-scroll")
                    .w_full()
                    .overflow_y_scroll()
                    .px(px(16.))
                    .pt(px(4.))
                    .pb(px(inset.bottom + 16.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    // Sender + message preview header (Lampcord showContextMenuMessage).
                    .child(
                        div()
                            .px(px(4.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                typo(div().text_color(c(ON)).truncate(), TypeRole::TitleMedium)
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(sender_name),
                            )
                            .when(!preview_trunc.is_empty(), |d| {
                                d.child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(preview_trunc))
                            }),
                    )
                    .child(react_row)
                    .child(list),
            );

        Some(
            gpui::deferred(
                div()
                    .id("msg-action-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(gpui::rgba(scrim_a))
                    .flex()
                    .flex_col()
                    .justify_end()
                    .items_center()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dismiss_sheet();
                        cx.notify();
                    }))
                    .child(drawer),
            )
            .with_priority(8)
            .into_any_element(),
        )
    }

    /// A 40 px icon button for the message toolbar. Drawn here rather than with the library's
    /// IconButton because that one blocks the pointer from the message row, which then stops
    /// being hovered and hides the toolbar. Its hover layer fades on the effects token.
    fn bar_button(
        &self,
        id: String,
        icon_name: &str,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let hovered = self.bar_hover.as_deref() == Some(id.as_str());
        let hover = tween(
            SharedString::from(format!("{id}-hover")),
            if hovered { 1. } else { 0. },
            MotionToken::FastEffects,
            window,
            cx,
        )
        .clamp(0., 1.);
        let base = if selected { c(ColorRole::SECONDARY_CONTAINER) } else { c(ON_VAR).opacity(0.) };
        let ink = if selected { ColorRole::ON_SECONDARY_CONTAINER } else { ON_VAR };
        let hover_id = id.clone();
        div()
            .id(SharedString::from(id))
            .accessible(
                gpui::Role::Button,
                match icon_name {
                    "add_reaction" | "mood" => "React",
                    "reply" => "Reply",
                    "forum" => "Reply in a thread",
                    "edit" => "Edit",
                    "more_vert" => "More",
                    other => other,
                }
                .to_owned(),
            )
            .size(px(40.))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(state_layer(base, c(ink), hover))
            .when(!crate::theme::IS_MOBILE, |d| {
                d.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.bar_hover = Some(hover_id.clone());
                    } else if this.bar_hover.as_ref() == Some(&hover_id) {
                        this.bar_hover = None;
                    }
                    cx.notify();
                }))
            })
            .child(icon(icon_name, 22., ink))
    }

    /// Whether row `ix` continues the group of row `ix - 1` (same source and sender, within five
    /// minutes).
    fn grouped_with_prev(&self, ix: usize) -> bool {
        let (Some(Row::Event { src, item }), Some(Row::Event { src: psrc, item: p })) =
            (self.rows.get(ix), ix.checked_sub(1).and_then(|i| self.rows.get(i)))
        else {
            return false;
        };
        let (Some(ev), Some(p)) = (item.as_event(), p.as_event()) else { return false };
        src == psrc
            && ev.sender() == p.sender()
            && u64::from(ev.timestamp().0).saturating_sub(u64::from(p.timestamp().0)) < 5 * 60_000
    }
}

/// What a double-tap / double-click on a message bubble does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DoubleTapAction {
    Edit,
    Reply,
}

/// Your own editable messages are edited; anything else that accepts replies is replied to.
fn double_tap_action(own: bool, editable: bool, repliable: bool) -> Option<DoubleTapAction> {
    if own && editable {
        Some(DoubleTapAction::Edit)
    } else if repliable {
        Some(DoubleTapAction::Reply)
    } else {
        None
    }
}

#[cfg(test)]
mod double_tap_tests {
    use super::*;

    #[test]
    fn own_editable_edits_others_reply() {
        assert_eq!(double_tap_action(true, true, true), Some(DoubleTapAction::Edit));
        assert_eq!(double_tap_action(true, false, true), Some(DoubleTapAction::Reply));
        assert_eq!(double_tap_action(false, true, true), Some(DoubleTapAction::Reply));
        assert_eq!(double_tap_action(false, false, false), None);
    }
}

/// How recent a message must be to animate in when it is first drawn.
const FRESH_MS: i64 = 3_000;

fn item_key(item: &EventTimelineItem) -> String {
    item.event_id().map(|e| e.to_string()).unwrap_or_else(|| format!("{:?}", item.identifier()))
}

fn fmt_date(ts: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ts as i64)
        .map(|d| d.with_timezone(&chrono::Local).format("%A, %e %B").to_string())
        .unwrap_or_default()
}

fn fmt_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / (1 << 10) as f64),
        b => format!("{b} B"),
    }
}

/// Image format from magic bytes (servers do not always send a reliable MIME type).
pub(crate) fn sniff_format(b: &[u8]) -> Option<ImageFormat> {
    match b {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xFF, 0xD8, ..] => Some(ImageFormat::Jpeg),
        [b'G', b'I', b'F', b'8', ..] => Some(ImageFormat::Gif),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(ImageFormat::Webp),
        [b'B', b'M', ..] => Some(ImageFormat::Bmp),
        _ => None,
    }
}

fn divider(label: String, accent: bool) -> gpui::Div {
    // A centred label across the timeline, no rules.
    typo(div(), TypeRole::LabelMedium)
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.))
        .py(px(10.))
        .text_color(c(if accent { DANGER } else { ON_MUTED }))
        .child(label)
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if crate::theme::sheet_gone(self.action_sheet.as_ref().and_then(|s| s.closing_at)) {
            self.action_sheet = None;
        }
        let (account, url) = (self.summary.key.account, self.summary.avatar_url.clone());
        let header_image = self.avatars.update(cx, |a, cx| a.get(account, url.as_deref(), cx));
        let has_unread_marker = self.rows.iter().any(|r| matches!(r, Row::NewMarker));
        let s = &self.summary;
        let merged = !s.merged_networks.is_empty();
        let mut subtitle: Vec<String> = Vec::new();
        if merged {
            subtitle.push(s.merged_networks.iter().map(|b| b.network_name.clone()).collect::<Vec<_>>().join(" + "));
        } else if let Some(b) = &s.bridge {
            subtitle.push(b.network_name.clone());
        }
        if let Some(p) = &self.presence {
            let ago = p.last_active_ms_ago.map(|ms| crate::info::fmt_duration(ms.max(60_000)));
            subtitle.push(match (p.online, p.away, ago) {
                (true, _, _) => "Online".into(),
                (_, true, _) => "Away".into(),
                (_, _, Some(a)) => format!("Active {a} ago"),
                _ => "Offline".into(),
            });
            if let Some(st) = &p.status {
                subtitle.push(st.clone());
            }
        }
        subtitle.push(format!("via {}", self.account_label));
        if s.joined_members > 2 && !merged {
            subtitle.push(format!("{} members", s.joined_members));
        }
        if s.is_encrypted {
            subtitle.push("Encrypted".into());
        }
        if let Some(ms) = s.disappearing_ms {
            subtitle.push(format!("Disappearing after {}", crate::info::fmt_duration(ms)));
        }
        // Phones show one pane at a time: a back arrow returns to the list.
        let compact = crate::theme::is_compact(window) && self.thread_root.is_none();
        let inset = if compact { crate::os::safe_area() } else { crate::os::Insets::default() };
        let header = div()
            .h(px(if compact { 60. + inset.top } else { 64. }))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .pt(px(inset.top))
            .px(px(if compact { 8. } else { 24. }))
            .when(!compact, |d| d.rounded_t(px(28.)))
            .bg(c(ColorRole::SURFACE_CONTAINER_LOW))
            .when(compact, |d| {
                d.child(
                    IconButton::new("chat-back", sym("arrow_back"), "Back")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatEvent::Back))),
                )
            })
            .child(if let Some(image) = header_image {
                avatar_or_image(Some(image), "", "", 36.)
            } else if s.is_dm || s.bridge.is_some() || merged {
                avatar(s.key.room.as_str(), &s.name, 36.).into_any_element()
            } else {
                div().text_size(px(22.)).text_color(c(ON_MUTED)).child("#").into_any_element()
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .child(div().text_size(px(17.)).font_weight(FontWeight::EXTRA_BOLD).truncate().child(
                        if self.thread_root.is_some() { format!("Thread · {}", s.name) } else { s.name.clone() },
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .text_color(c(ON_VAR))
                            .child(div().size(px(8.)).rounded_full().bg(hex(self.account_color)))
                            .child(subtitle.join(" · ")),
                    ),
            )
            .when_some(s.topic.clone().filter(|_| !merged), |d, t| {
                d.child(div().max_w(px(360.)).text_size(px(13.)).text_color(c(ON_VAR)).truncate().child(t))
            })
            // The room is shared with another of your accounts: choose who you are here.
            .when(!s.shared_with.is_empty() && self.thread_root.is_none(), |d| {
                let next = s.shared_with[0];
                let room = s.key.room.clone();
                let label = self.mgr.account(&next).map(|a| a.meta().label).unwrap_or_else(|_| "other account".into());
                d.child(
                    MaterialTooltip::plain("as-tip", format!("Switch to {label} in this room")).trigger(
                        div()
                            .id("reply-as")
                            .h(px(32.))
                            .px(px(12.))
                            .rounded_full()
                            .bg(c(ColorRole::SECONDARY_CONTAINER))
                            .text_color(c(ColorRole::ON_SECONDARY_CONTAINER))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ChatEvent::SwitchAccount(RoomKey::new(next, room.clone())))
                            }))
                            .child(icon("swap_horiz", 16., ColorRole::ON_SECONDARY_CONTAINER))
                            .child(format!("As {}", self.account_label)),
                    ),
                )
            })
            .when(has_unread_marker, |d| {
                d.child(
                    MaterialTooltip::plain("jump-unread-tip", tr("Jump to first unread")).trigger(
                        IconButton::new("jump-unread", sym("mark_chat_unread"), "Jump to first unread")
                            .on_click(cx.listener(|this, _, _, cx| this.jump_to_unread(cx))),
                    ),
                )
            })
            // Beeper has no calling (its bridges don't carry calls), so no call button there.
            .when(
                self.thread_root.is_none() && !self.mgr.account(&self.summary.key.account).is_ok_and(|a| a.is_beeper()),
                |d| {
                    // Calls run in Element Call: inside the app on Android (with this account's
                    // session), in the browser elsewhere. Join one that's going, or start one.
                    let open = cx.listener(|this, _, _, cx| {
                        if crate::os::IN_APP_CALLS {
                            let (mgr, key, tx) = (this.mgr.clone(), this.summary.key.clone(), this.notice_tx.clone());
                            this.rt.spawn(async move {
                                if let Err(e) = crate::os::open_call(mgr, key, false).await {
                                    let _ = tx.unbounded_send(format!("Couldn't start the call: {e}"));
                                }
                            });
                        } else if let Ok(a) = this.mgr.account(&this.summary.key.account) {
                            cx.open_url(&a.call_link(&this.summary.key.room));
                        }
                    });
                    if self.call_people > 0 {
                        d.child(
                            MaterialButton::new("join-call")
                                .variant(ButtonVariant::Tonal)
                                .icon(sym("call"))
                                .child(format!("Join call · {}", self.call_people))
                                .on_click(open),
                        )
                    } else {
                        d.child(
                            MaterialTooltip::plain("call-tip", tr("Start a call (Element Call)"))
                                .trigger(IconButton::new("start-call", sym("call"), "Start a call").on_click(open)),
                        )
                    }
                },
            )
            .child({
                // More: shared files and exporting the conversation.
                let this = cx.entity().downgrade();
                let (t1, t2, t3, t4) = (this.clone(), this.clone(), this.clone(), this);
                MenuPopup::new(
                    "chat-more",
                    IconButton::new("chat-more-btn", sym("more_vert"), "More"),
                    MaterialMenu::new("chat-more-items")
                        .width(220.)
                        .item(MaterialMenuItem::new(tr("Shared files")).leading(icon("folder", 20., ON_VAR)).on_click(
                            move |_, _, cx| {
                                let _ = t1.update(cx, |this, cx| {
                                    this.files_open = true;
                                    cx.notify();
                                });
                            },
                        ))
                        .item(
                            MaterialMenuItem::new(tr("Poll history")).leading(icon("ballot", 20., ON_VAR)).on_click(
                                move |_, _, cx| {
                                    let _ = t4.update(cx, |this, cx| this.open_poll_history(cx));
                                },
                            ),
                        )
                        .item(
                            MaterialMenuItem::new(tr("Export chat (HTML)"))
                                .leading(icon("html", 20., ON_VAR))
                                .on_click(move |_, window, cx| {
                                    let _ = t2.update(cx, |this, cx| this.export_chat(true, window, cx));
                                }),
                        )
                        .item(
                            MaterialMenuItem::new(tr("Export chat (JSON)"))
                                .leading(icon("data_object", 20., ON_VAR))
                                .on_click(move |_, window, cx| {
                                    let _ = t3.update(cx, |this, cx| this.export_chat(false, window, cx));
                                }),
                        ),
                )
                .anchor(gpui::Anchor::TopRight)
                .open(self.header_menu_open)
                .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                    this.header_menu_open = *open;
                    cx.notify();
                }))
            })
            .child(
                MaterialTooltip::plain("search-tip", tr("Search messages")).trigger(
                    IconButton::new("search", sym("search"), "Search messages")
                        .on_click(cx.listener(|this, _, window, cx| this.open_search(window, cx))),
                ),
            )
            .when(self.thread_root.is_none(), |d| {
                d.child(MaterialTooltip::plain("info-tip", tr("Room info")).trigger(
                    IconButton::new("room-info", sym("info"), "Room info").on_click(
                        cx.listener(|this, _, _, cx| cx.emit(ChatEvent::ToggleInfo(this.summary.key.clone()))),
                    ),
                ))
            })
            .when(self.thread_root.is_some(), |d| {
                d.child(
                    IconButton::new("close-thread", sym("close"), "Close thread")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatEvent::CloseThread))),
                )
            });
        let has_pinned = self.thread_root.is_none();

        let body = if let Some(e) = &self.error {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c(DANGER))
                .child(e.clone())
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h(px(0.))
                .relative()
                .flex()
                .flex_col()
                .child(
                    list(self.list.clone(), cx.processor(|this, ix, window, cx| this.render_item(ix, window, cx)))
                        .flex_1()
                        .pb(px(8.)),
                )
                .children(edge_fades(BG, list_overflow(&self.list)))
                .into_any_element()
        };

        // Merged chats: show (and let the user change) which network the reply goes to.
        let target_chip = (self.sources.len() > 1).then(|| {
            let t = self.send_target();
            let label = self.sources[t].network.clone().unwrap_or_else(|| "Matrix".into());
            div()
                .id("send-target")
                .flex_none()
                .h(px(32.))
                .px(px(12.))
                .rounded_full()
                .bg(c(PRIMARY_CONT))
                .text_color(c(ON_PRIMARY_CONT))
                .text_size(px(12.))
                .font_weight(FontWeight::BOLD)
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.target = Some((this.send_target() + 1) % this.sources.len());
                    cx.notify();
                }))
                .child(format!("via {label}"))
                .child(icon("unfold_more", 14., ON_PRIMARY_CONT))
        });

        let mode = match (&self.editing, &self.reply_to) {
            (Some(_), _) => Some(("pencil", "Editing message".to_owned())),
            (None, Some((_, item))) => {
                let who = match item.sender_profile() {
                    TimelineDetails::Ready(p) => p.display_name.clone().unwrap_or_else(|| item.sender().to_string()),
                    _ => item.sender().to_string(),
                };
                Some(("reply", format!("Replying to {who}")))
            }
            _ => None,
        };
        let banner_id = SharedString::from(format!(
            "banner-{}",
            self.editing.as_ref().or(self.reply_to.as_ref()).map(|(_, i)| item_key(i)).unwrap_or_default()
        ));
        let banner = mode.map(|(ic, text)| {
            let banner = div()
                .mx(px(16.))
                .px(px(16.))
                .py(px(8.))
                .rounded_t(px(20.))
                .bg(c(SURFACE_HIER))
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(13.))
                .text_color(c(ON_VAR))
                .child(icon(ic, 14., PRIMARY))
                .child(div().flex_1().child(text))
                .child(
                    div()
                        .id("cancel-mode")
                        .accessible(gpui::Role::Button, "Cancel reply or edit")
                        .size(px(24.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.bg(c(SELECTED))))
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_compose_mode(window, cx)))
                        .child(icon("close", 14., ON_VAR)),
                );
            enter(banner, banner_id.clone(), 8.)
        });
        // 48 px tall and 16 px above the window's bottom edge, level with the user panel.
        // The text box: 48 px tall and 16 px above the window's bottom edge, level with the user
        // panel. The reply/edit banner sits on top of it.
        let field = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(48.))
            .px(px(4.))
            .rounded(px(24.))
            .bg(c(SURFACE_HI))
            .child({
                // Attach: files, a poll or a location.
                let this = cx.entity().downgrade();
                let (t1, t2, t3) = (this.clone(), this.clone(), this);
                let mut items = MaterialMenu::new("attach-items").width(200.);
                if crate::os::HAS_CAMERA {
                    for (mode, label, ic) in
                        [("photo", "Take a photo", "photo_camera"), ("video", "Record a video", "videocam"), ("gallery", "Photos & videos", "photo_library")]
                    {
                        items = items.item(
                            MaterialMenuItem::new(tr(label))
                                .leading(icon(ic, 20., ON_VAR))
                                .on_click(move |_, _, _| crate::os::pick_media(mode)),
                        );
                    }
                }
                MenuPopup::new(
                    "attach-menu",
                    IconButton::new("attach", sym("add_circle"), "Attach"),
                    items
                        .item(MaterialMenuItem::new(tr("Files")).leading(icon("attach_file", 20., ON_VAR)).on_click(
                            move |_, _, cx| {
                                let _ = t1.update(cx, |this, cx| this.pick_files(cx));
                            },
                        ))
                        .item(MaterialMenuItem::new(tr("Poll")).leading(icon("ballot", 20., ON_VAR)).on_click(
                            move |_, window, cx| {
                                let _ = t2.update(cx, |this, cx| this.start_poll(window, cx));
                            },
                        ))
                        .item(
                            MaterialMenuItem::new(tr("Location")).leading(icon("location_on", 20., ON_VAR)).on_click(
                                move |_, window, cx| {
                                    let _ = t3.update(cx, |this, cx| this.start_location(window, cx));
                                },
                            ),
                        ),
                )
                .anchor(gpui::Anchor::BottomLeft)
                .open(self.attach_open)
                .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                    this.attach_open = *open;
                    cx.notify();
                }))
            })
            .children(target_chip)
            .child(div().flex_1().py(px(8.)).child(Textarea::new(&self.input).appearance(false)))
            .child(IconButton::new("format", sym("text_format"), "Formatting").selected(self.format_open).on_click(
                cx.listener(|this, _, _, cx| {
                    this.format_open = !this.format_open;
                    cx.notify();
                }),
            ))
            .when(self.input.read(cx).value().is_empty(), |d| {
                d.child(
                    IconButton::new("record", sym("mic"), "Record a voice message")
                        .on_click(cx.listener(|this, _, _, cx| this.start_recording(cx))),
                )
            })
            .child(
                IconButton::new(
                    "emoji",
                    sym(if compact && self.emoji_open.is_some() { "keyboard" } else { "mood" }),
                    "Emoji",
                )
                .selected(self.emoji_open.is_some())
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.emoji_open.is_some() {
                        this.emoji_open = None;
                        cx.notify();
                    } else {
                        this.open_emoji(EmojiTarget::Composer, window, cx);
                    }
                })),
            );
        // Files on their way up, and the composer's notice line.
        let uploads = (!self.uploads.is_empty()).then(|| {
            div().mx(px(12.)).mb(px(6.)).flex().flex_wrap().gap(px(6.)).children(self.uploads.iter().map(|u| {
                let id = u.id;
                // Name, percentage and the kit's progress bar.
                div()
                    .w(px(280.))
                    .pl(px(14.))
                    .pr(px(4.))
                    .py(px(4.))
                    .rounded(px(18.))
                    .bg(c(SURFACE_HIER))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(typo(div().truncate(), TypeRole::LabelMedium).child(format!(
                                "{} · {}%",
                                u.name,
                                (u.progress * 100.).round() as u32
                            )))
                            .child(
                                gpui_kit_material::prelude::LinearProgress::new(
                                    SharedString::from(format!("up-progress-{id}")),
                                    tr("Uploading"),
                                )
                                .value(Some(u.progress.clamp(0., 1.))),
                            ),
                    )
                    .child(
                        div().child(
                            IconButton::new(
                                SharedString::from(format!("up-cancel-{id}")),
                                sym("close"),
                                "Cancel upload",
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(i) = this.uploads.iter().position(|u| u.id == id) {
                                    this.uploads.remove(i).abort.abort();
                                    this.composer_notice = Some("Upload cancelled.".into());
                                }
                                cx.notify();
                            })),
                        ),
                    )
            }))
        });
        let notice = self
            .composer_notice
            .clone()
            .map(|n| typo(div().mx(px(16.)).mb(px(6.)).text_color(c(ON_VAR)), TypeRole::BodySmall).child(n));
        let field = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            // Keys the composer handles before the text box: autocomplete navigation, Escape to
            // leave reply/edit, Up to edit your last message, and pasting an image.
            .capture_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                let k = &ev.keystroke;
                let empty = this.input.read(cx).value().is_empty();
                match k.key.as_str() {
                    "up" | "down" if !this.suggestions.is_empty() => {
                        let n = this.suggestions.len();
                        this.suggest_sel =
                            if k.key == "down" { (this.suggest_sel + 1) % n } else { (this.suggest_sel + n - 1) % n };
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "tab" if !this.suggestions.is_empty() => {
                        this.accept_suggestion(this.suggest_sel, window, cx);
                        cx.stop_propagation();
                    }
                    "b" | "i" if k.modifiers.control || k.modifiers.platform => {
                        let f = if k.key == "b" { compose::Format::Bold } else { compose::Format::Italic };
                        this.apply_format(f, window, cx);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        if !this.suggestions.is_empty() {
                            this.suggestions.clear();
                            cx.notify();
                        } else if this.emoji_open.is_some() {
                            this.emoji_open = None;
                            cx.notify();
                        } else if this.editing.is_some() || this.reply_to.is_some() {
                            this.cancel_compose_mode(window, cx);
                        }
                        cx.stop_propagation();
                    }
                    "up" if empty && this.editing.is_none() => {
                        if let Some((src, item)) = this.last_own_editable() {
                            this.start_edit(src, &item, window, cx);
                            cx.stop_propagation();
                        }
                    }
                    "v" if (k.modifiers.control || k.modifiers.platform) && this.paste_image(cx) => {
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .children(self.render_request_banner(cx))
            .children(self.render_live_beacons(cx))
            .children(self.render_identity_warning(cx))
            .children(self.render_typing())
            .children(self.render_suggestions(cx))
            .children(self.format_open.then(|| self.render_format_bar(cx)))
            .children(uploads)
            .children(notice)
            .children(banner)
            .child(match &self.recording {
                Some(rec) => self.render_recording(rec, cx),
                None => field.into_any_element(),
            });

        // Send: hidden while there is nothing to send, then a squircle slides in from the right,
        // outside the text box (default spatial for the slide, fast effects for the fade).
        let recording = self.recording.is_some();
        let has_text = !self.input.read(cx).value().trim().is_empty() || recording;
        let shown = tween("send-shown", if has_text { 1. } else { 0. }, MotionToken::DefaultSpatial, window, cx);
        let fade =
            tween("send-fade", if has_text { 1. } else { 0. }, MotionToken::FastEffects, window, cx).clamp(0., 1.);
        const SEND: f32 = 48.;
        let send = div()
            .id("send")
            .accessible(gpui::Role::Button, "Send")
            .size(px(SEND))
            .flex_none()
            .rounded(px(16.))
            .bg(c(PRIMARY))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.opacity(0.92)))
            .active(|s| s.rounded(px(12.)))
            .on_click(cx.listener(|this, _, window, cx| {
                if this.recording.is_some() {
                    this.send_recording(cx);
                } else {
                    this.send(window, cx);
                }
            }))
            .child(icon("send", 22., ON_PRIMARY));
        let slot = div()
            .flex_none()
            .h(px(SEND))
            .w(px((SEND + 8.) * shown.max(0.)))
            .overflow_hidden()
            .child(div().relative().left(px(8. + (1. - shown) * SEND)).opacity(fade).child(send));

        let emoji_open = self.emoji_open.is_some();
        let composer = div()
            .mx(px(8.))
            .mb(px(if compact && !emoji_open { inset.bottom + 8. } else { 8. }))
            .flex()
            .items_end()
            .child(field)
            .child(slot);

        // Deleting asks first.
        let confirm = self.confirm_delete.clone().map(|(src, item)| {
            MaterialDialog::new("confirm-delete")
                .modal(true)
                .width(360.)
                .headline(tr("Delete message?"))
                .supporting_text(tr("It will be removed for everyone in the conversation."))
                .on_dismiss({
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.confirm_delete = None;
                            cx.notify();
                        });
                    }
                })
                .action(MaterialButton::new("delete-cancel").variant(ButtonVariant::Text).child(tr("Cancel")).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.confirm_delete = None;
                        cx.notify();
                    }),
                ))
                .action(
                    MaterialButton::new("delete-confirm")
                        .variant(ButtonVariant::Filled)
                        .child(tr("Delete"))
                        .on_click(cx.listener(move |this, _, _, cx| this.delete(src, &item, cx))),
                )
        });

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            // Drop files anywhere on the conversation to send them.
            .drag_over::<gpui::ExternalPaths>(|s, _, _, _| s.bg(c(SURFACE_HIER)))
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| this.stage_files(paths.paths().to_vec(), cx)),
            )
            .child(header)
            .children(self.render_join_requests(cx))
            .children(has_pinned.then(|| self.render_pinned(cx)).flatten())
            .child(body)
            .child(composer)
            .children(self.render_emoji_picker(window, cx))
            .children(confirm)
            .children(self.render_source(cx))
            .children(self.render_drafts(cx))
            .children(self.render_pinned_list(cx))
            .children(self.render_files(cx))
            .children(self.render_poll_history(cx))
            .children(self.render_staged(cx))
            .children(self.render_doc(window, cx))
            .children(self.render_search(cx))
            .children(self.render_lightbox(cx))
            .children(self.render_video_viewer(window, cx))
            .children(self.render_user_card(cx))
            .children(self.render_action_sheet(window, cx))
    }
}

/// Round each corner of `e`: top-left, top-right, bottom-right, bottom-left.
pub(crate) fn shaped<E: Styled>(e: E, c: [f32; 4]) -> E {
    e.rounded_tl(px(c[0])).rounded_tr(px(c[1])).rounded_br(px(c[2])).rounded_bl(px(c[3]))
}
