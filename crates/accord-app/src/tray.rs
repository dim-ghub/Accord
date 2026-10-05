//! Linux tray icon (StatusNotifierItem): unread count in the tooltip and a dot on the icon;
//! click to show Accord; menu with Show, Do not disturb and Quit.

use futures::channel::mpsc::UnboundedSender;
use ksni::{menu::StandardItem, MenuItem, TrayMethods};
use tokio::runtime::Handle;

/// What the tray asks of the app.
pub enum TrayCmd {
    Show,
    ToggleDnd,
    Quit,
}

pub struct AccordTray {
    pub unread: u64,
    pub dnd: bool,
    tx: UnboundedSender<TrayCmd>,
}

/// A 32×32 ARGB icon: Accord's violet disc, with a red dot while there is something unread.
fn pixmap(unread: bool) -> ksni::Icon {
    const N: i32 = 32;
    let mut data = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let in_disc = (fx - 16.).powi(2) + (fy - 16.).powi(2) <= 14f32.powi(2);
            let in_bubble =
                (fx - 16.).abs() < 7. && (fy - 15.).abs() < 5. || (fx - 12.).abs() < 2. && fy > 19. && fy < 23.;
            let in_dot = unread && (fx - 25.).powi(2) + (fy - 7.).powi(2) <= 6f32.powi(2);
            let (a, r, g, b) = if in_dot {
                (255, 0xE5, 0x39, 0x35)
            } else if in_disc && in_bubble {
                (255, 0xFF, 0xFF, 0xFF)
            } else if in_disc {
                (255, 0x7B, 0x61, 0xFF)
            } else {
                (0, 0, 0, 0)
            };
            data.extend_from_slice(&[a, r, g, b]);
        }
    }
    ksni::Icon { width: N, height: N, data }
}

impl ksni::Tray for AccordTray {
    fn id(&self) -> String {
        "dev.accord.Accord".into()
    }

    fn title(&self) -> String {
        "Accord".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![pixmap(self.unread > 0)]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Accord".into(),
            description: match self.unread {
                0 => "Nothing unread".into(),
                1 => "1 conversation unread".into(),
                n => format!("{n} conversations unread"),
            },
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.unbounded_send(TrayCmd::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Show Accord".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.unbounded_send(TrayCmd::Show);
                }),
                ..Default::default()
            }
            .into(),
            ksni::menu::CheckmarkItem {
                label: "Do not disturb".into(),
                checked: self.dnd,
                activate: Box::new(|t: &mut Self| {
                    t.dnd = !t.dnd;
                    let _ = t.tx.unbounded_send(TrayCmd::ToggleDnd);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.unbounded_send(TrayCmd::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Start the tray on the backend runtime. `None` when the desktop has no tray (no
/// StatusNotifierWatcher), which is fine: Accord works without it.
pub fn spawn(rt: &Handle, tx: UnboundedSender<TrayCmd>, dnd: bool) -> Option<ksni::Handle<AccordTray>> {
    let tray = AccordTray { unread: 0, dnd, tx };
    rt.block_on(async move { tray.spawn().await.map_err(|e| tracing::info!("no tray: {e}")).ok() })
}
