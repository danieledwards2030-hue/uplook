//! The tray icon. Its events only send a message and wake the interface, because
//! on some systems they arrive on another thread.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Open,
    ToggleWidget,
    Quit,
}

type Error = Box<dyn std::error::Error>;

fn build() -> Result<TrayIcon, Error> {
    let image = image::load_from_memory(include_bytes!("../../../assets/tray.png"))?.into_rgba8();
    let (width, height) = image.dimensions();
    let icon = tray_icon::Icon::from_rgba(image.into_raw(), width, height)?;
    let menu = Menu::with_items(&[
        &MenuItem::with_id("open", "Open Dishylink", true, None),
        &MenuItem::with_id("widget", "Floating widget", true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("quit", "Quit", true, None),
    ])?;
    let builder = TrayIconBuilder::new();
    // A template follows the menu bar's own colour.
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(icon);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(icon);
    Ok(builder
        .with_tooltip("Dishylink")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(cfg!(target_os = "macos"))
        .build()?)
}

pub struct Tray {
    pub commands: Receiver<Command>,
    /// Whether there is an icon to come back through. Without one, closing quits.
    pub present: bool,
    #[cfg(not(target_os = "linux"))]
    _icon: Option<TrayIcon>,
}

pub fn start(wake: impl Fn() + Send + Sync + Clone + 'static) -> Tray {
    let (send, commands) = channel();
    let (send_menu, wake_menu) = (send.clone(), wake.clone());
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let command = match event.id.as_ref() {
            "open" => Command::Open,
            "widget" => Command::ToggleWidget,
            "quit" => Command::Quit,
            _ => return,
        };
        let _ = send_menu.send(command);
        wake_menu();
    })));
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let opened = matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        );
        if opened && !cfg!(target_os = "macos") {
            let _ = send.send(Command::Open);
            wake();
        }
    }));

    #[cfg(target_os = "linux")]
    {
        // GTK draws the Linux tray and needs a main loop of its own.
        let (ready, built) = channel();
        std::thread::spawn(move || {
            let icon = gtk::init().map_err(Error::from).and_then(|()| build());
            let _ = ready.send(icon.is_ok());
            if let Ok(_icon) = icon {
                gtk::main();
            }
        });
        Tray {
            commands,
            present: built.recv().unwrap_or(false),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let icon = build().ok();
        Tray {
            commands,
            present: icon.is_some(),
            _icon: icon,
        }
    }
}
