//! Desktop embedded web-view subprocess for Element Call and Matrix widgets.
//!
//! GPUI runs its own Wayland/X11 event loop on the main thread, while GTK/tao also requires the
//! main thread. Running the web view in a child process (`accord --webview <title> <url> <kind>`)
//! keeps both loops isolated while exchanging Matrix Widget API JSON messages over stdin/stdout.

use std::io::{BufRead, Write};

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
};
use wry::WebViewBuilder;

/// Control commands sent by the parent Accord process over stdin.
pub const CMD_SHOW: &str = r#"{"__accord_cmd":"show"}"#;
pub const CMD_HIDE: &str = r#"{"__accord_cmd":"hide"}"#;
pub const CMD_CLOSE: &str = r#"{"__accord_cmd":"close"}"#;

/// Only messages meant for the Matrix client: requests from the widget and its replies to us.
const LISTENER: &str = "window.addEventListener('message', function(e) {\
  var d = e.data; if (!d || typeof d !== 'object') return;\
  if ((d.api === 'fromWidget' && !d.response) || (d.api === 'toWidget' && d.response)) {\
    window.ipc.postMessage(JSON.stringify(d));\
  }\
});";

enum UserEvent {
    ToWidget(String),
    Show,
    Hide,
    Close,
}

/// Entry point when invoked as `accord --webview <title> <url> <call|widget>`.
pub fn run_subprocess(title: &str, url: &str, is_call: bool) -> anyhow::Result<()> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let (w, h) = if is_call { (1080.0, 720.0) } else { (900.0, 680.0) };
    let window = WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(w, h))
        .build(&event_loop)?;

    let ipc_proxy = proxy.clone();
    let builder = WebViewBuilder::new()
        .with_url(url)
        .with_initialization_script(LISTENER)
        .with_devtools(cfg!(debug_assertions))
        .with_ipc_handler(move |req| {
            let body = req.into_body();
            let line = body.replace('\n', " ");
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
            if line.contains("\"im.vector.hangup\"") || line.contains("\"io.element.close\"") {
                let _ = ipc_proxy.send_event(UserEvent::Close);
            }
        });

    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().ok_or_else(|| anyhow::anyhow!("missing GTK vbox"))?;
        builder.build_gtk(vbox)?
    };
    #[cfg(not(target_os = "linux"))]
    let webview = builder.build(&window)?;

    // Read widget-driver messages and window control commands from parent stdin.
    let stdin_proxy = proxy.clone();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let ev = match trimmed {
                CMD_SHOW => UserEvent::Show,
                CMD_HIDE => UserEvent::Hide,
                CMD_CLOSE => UserEvent::Close,
                _ => UserEvent::ToWidget(trimmed.to_owned()),
            };
            if stdin_proxy.send_event(ev).is_err() {
                break;
            }
        }
        let _ = stdin_proxy.send_event(UserEvent::Close);
    });

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::ToWidget(json)) => {
                let _ = webview.evaluate_script(&format!("window.postMessage({json}, '*');"));
            }
            Event::UserEvent(UserEvent::Show) => {
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
            }
            Event::UserEvent(UserEvent::Hide) => {
                window.set_visible(false);
            }
            Event::UserEvent(UserEvent::Close) => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
