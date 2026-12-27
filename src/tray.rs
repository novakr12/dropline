use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc::UnboundedSender;

static READY: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Quit,
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

#[cfg(target_os = "linux")]
pub async fn start(tx: UnboundedSender<TrayEvent>) {
    use ksni::menu::{MenuItem, StandardItem};
    use ksni::{Error as KsniError, Icon, ToolTip, Tray, TrayMethods};

    struct DroplineTray {
        tx: UnboundedSender<TrayEvent>,
        icons: Vec<Icon>,
    }

    impl Tray for DroplineTray {
        fn id(&self) -> String {
            "io.github.novakr12.Dropline".to_string()
        }

        fn title(&self) -> String {
            "Dropline".to_string()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            self.icons.clone()
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip {
                title: "Dropline".to_string(),
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
            let _ = self.tx.send(TrayEvent::Open);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let item = |label: &str, event: TrayEvent| StandardItem {
                label: label.to_string(),
                activate: Box::new(move |tray: &mut Self, _| {
                    let _ = tray.tx.send(event);
                }),
                ..Default::default()
            };
            vec![
                item("Open Dropline", TrayEvent::Open).into(),
                MenuItem::Separator,
                item("Quit", TrayEvent::Quit).into(),
            ]
        }

        fn tray_available(&self) {
            READY.store(true, Ordering::Release);
        }

        fn tray_unavailable(&self, _reason: KsniError) -> bool {
            READY.store(false, Ordering::Release);
            true
        }
    }

    let icons = [24u32, 48]
        .into_iter()
        .filter_map(|size| {
            let mut data = crate::icons::tray_rgba(size)?;
            for pixel in data.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1);
            }
            Some(Icon {
                width: size as i32,
                height: size as i32,
                data,
            })
        })
        .collect();

    READY.store(true, Ordering::Release);
    let tray = DroplineTray { tx, icons };
    if let Err(err) = tray.assume_sni_available(true).spawn().await {
        READY.store(false, Ordering::Release);
        eprintln!("tray icon unavailable: {err}");
    }
}

#[cfg(target_os = "windows")]
const HIGHEST_TRAY_ICON_ID: u32 = 4;

#[cfg(target_os = "windows")]
static TRAY_WINDOW: std::sync::atomic::AtomicPtr<core::ffi::c_void> =
    std::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

#[cfg(target_os = "windows")]
static TRAY_THREAD_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(target_os = "windows")]
pub async fn start(tx: UnboundedSender<TrayEvent>) {
    use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, TranslateMessage,
    };

    std::thread::spawn(move || {
        TRAY_THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        let menu = Menu::new();
        let _ = menu.append(&MenuItem::with_id("open", "Open Dropline", true, None));
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&MenuItem::with_id("quit", "Quit", true, None));

        let mut builder = TrayIconBuilder::new()
            .with_tooltip("Dropline")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false);
        if let Some(icon) =
            crate::icons::tray_rgba(32).and_then(|rgba| Icon::from_rgba(rgba, 32, 32).ok())
        {
            builder = builder.with_icon(icon);
        }
        let Ok(tray) = builder.build() else {
            return;
        };
        TRAY_WINDOW.store(tray.window_handle(), Ordering::Release);
        dropline_core::notify::set_tray(show_note);

        let menu_tx = tx.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let _ = match event.id().0.as_str() {
                "open" => menu_tx.send(TrayEvent::Open),
                "quit" => menu_tx.send(TrayEvent::Quit),
                _ => Ok(()),
            };
        })));
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = tx.send(TrayEvent::Open);
            }
        }));
        READY.store(true, Ordering::Release);

        let mut msg: MSG = unsafe { core::mem::zeroed() };
        unsafe {
            while GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        READY.store(false, Ordering::Release);
    });
}

#[cfg(target_os = "windows")]
fn show_note(note: dropline_core::notify::TrayNote) {
    use dropline_core::notify::TrayNote;
    use windows_sys::Win32::UI::Shell::{
        NIF_INFO, NIF_SHOWTIP, NIF_TIP, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };

    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: TRAY_WINDOW.load(Ordering::Acquire),
        ..unsafe { core::mem::zeroed() }
    };
    match note {
        TrayNote::Message { title, body } => {
            data.uFlags = NIF_INFO;
            data.dwInfoFlags = NIIF_RESPECT_QUIET_TIME;
            copy_text(&mut data.szInfoTitle, title);
            copy_text(&mut data.szInfo, if body.is_empty() { " " } else { body });
        }
        TrayNote::Progress(text) => {
            data.uFlags = NIF_TIP | NIF_SHOWTIP;
            copy_text(&mut data.szTip, text);
        }
    }
    for id in 1..=HIGHEST_TRAY_ICON_ID {
        data.uID = id;
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0 {
            break;
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn copy_text(target: &mut [u16], text: &str) {
    let mut used = 0;
    for letter in text.chars() {
        let end = used + letter.len_utf16();
        if end >= target.len() {
            break;
        }
        letter.encode_utf16(&mut target[used..end]);
        used = end;
    }
    target[used..].fill(0);
}

#[cfg(target_os = "windows")]
pub fn shutdown() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

    let thread_id = TRAY_THREAD_ID.swap(0, Ordering::AcqRel);
    if thread_id != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub async fn start(_tx: UnboundedSender<TrayEvent>) {}

#[cfg(not(target_os = "windows"))]
pub fn shutdown() {}

#[cfg(test)]
mod tests {
    use super::copy_text;

    #[test]
    fn long_tray_texts_are_cut_between_letters() {
        let mut target = [7u16; 6];
        copy_text(&mut target, "ab");
        assert_eq!(target, [97, 98, 0, 0, 0, 0]);
        copy_text(&mut target, "abcd\u{1F600}");
        assert_eq!(target, [97, 98, 99, 100, 0, 0]);
    }
}
