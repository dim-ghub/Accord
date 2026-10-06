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

/// A 32×32 ARGB icon drawn from the Accord logo (assets/logo/accord-icon.svg): a circle and a
/// nine-scallop cookie woven together, white on a violet disc, plus a red dot while something is
/// unread.
fn pixmap(unread: bool) -> ksni::Icon {
    const N: i32 = 32;
    // The logo's 100-unit mark sits in the 512 px icon at scale 3.7 around (51, 50).
    let unit = N as f32 / 512. * 3.7;
    // Distance from a point to each ring's centre line, in logo units.
    let ring_a = |u: f32, v: f32| (((u - 37.).powi(2) + (v - 50.).powi(2)).sqrt() - 23.).abs();
    let ring_b = |u: f32, v: f32| {
        let (dx, dy) = (u - 63., v - 50.);
        let t = dy.atan2(dx) + std::f32::consts::FRAC_PI_2;
        let r = 25. * (1. - 0.1 + 0.1 * (0.5 + 0.5 * (9. * t).cos()));
        ((dx * dx + dy * dy).sqrt() - r).abs()
    };
    let mut data = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let (u, v) = ((fx - 16.) / unit + 51., (fy - 16.) / unit + 50.);
            let in_disc = (fx - 16.).powi(2) + (fy - 16.).powi(2) <= 16f32.powi(2);
            // Each ring is 10 units wide; where they cross, the one underneath stops 4 units short.
            let (da, db) = (ring_a(u, v), ring_b(u, v));
            let a = da <= 5. && !(v < 50. && db <= 9.);
            let b = db <= 5. && !(v >= 50. && da <= 9.);
            let in_dot = unread && (fx - 26.).powi(2) + (fy - 6.).powi(2) <= 5.5f32.powi(2);
            let (alpha, r, g, bl) = if in_dot {
                (255, 0xE5, 0x39, 0x35)
            } else if !in_disc {
                (0, 0, 0, 0)
            } else if a || b {
                (255, 0xFF, 0xFF, 0xFF)
            } else {
                (255, 0x7B, 0x61, 0xFF)
            };
            data.extend_from_slice(&[alpha, r, g, bl]);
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
