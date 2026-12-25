#[cfg(target_os = "linux")]
mod platform {
    use std::collections::HashMap;
    use std::pin::Pin;
    use std::time::Duration;
    use zbus::export::futures_core::Stream;
    use zbus::proxy::SignalStream;
    use zbus::zvariant::Value;

    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";
    const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
    const EXPIRED: u32 = 1;
    const DISMISSED: u32 = 2;

    pub(crate) struct ProgressNotes {
        desktop: Option<(zbus::Proxy<'static>, SignalStream<'static>)>,
    }

    impl ProgressNotes {
        pub(crate) async fn connect() -> Self {
            let desktop = async {
                let bus = zbus::Connection::session().await.ok()?;
                let proxy = zbus::Proxy::new(&bus, NAME, PATH, NAME).await.ok()?;
                let closed = proxy.receive_signal("NotificationClosed").await.ok()?;
                Some((proxy, closed))
            };
            Self {
                desktop: desktop.await,
            }
        }

        pub(crate) async fn show(
            &self,
            note: Option<u32>,
            title: &str,
            body: &str,
            percent: Option<u8>,
        ) -> Option<u32> {
            let (proxy, _) = self.desktop.as_ref()?;
            let mut hints = HashMap::from([
                ("urgency", Value::from(0u8)),
                ("transient", Value::from(true)),
                ("category", Value::from("transfer")),
            ]);
            if let Some(percent) = percent {
                hints.insert("value", Value::from(i32::from(percent)));
            }
            let actions: [&str; 0] = [];
            let request = (
                "Dropline",
                note.unwrap_or(0),
                "",
                title,
                body,
                &actions[..],
                hints,
                0i32,
            );
            let reply = proxy.call::<_, _, u32>("Notify", &request);
            tokio::time::timeout(REPLY_TIMEOUT, reply).await.ok()?.ok()
        }

        pub(crate) async fn close(&self, note: u32) {
            if let Some((proxy, _)) = &self.desktop {
                let reply = proxy.call::<_, _, ()>("CloseNotification", &note);
                let _ = tokio::time::timeout(REPLY_TIMEOUT, reply).await;
            }
        }

        pub(crate) async fn dismissed(&mut self) -> u32 {
            while let Some((_, closed)) = &mut self.desktop {
                let signal = std::future::poll_fn(|cx| Pin::new(&mut *closed).poll_next(cx)).await;
                let Some(signal) = signal else {
                    self.desktop = None;
                    break;
                };
                if let Ok((note, EXPIRED | DISMISSED)) = signal.body().deserialize::<(u32, u32)>() {
                    return note;
                }
            }
            std::future::pending().await
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use crate::notify::{TrayNote, send_notification, tell_tray};

    pub(crate) struct ProgressNotes;

    impl ProgressNotes {
        pub(crate) async fn connect() -> Self {
            Self
        }

        pub(crate) async fn show(
            &self,
            note: Option<u32>,
            title: &str,
            body: &str,
            _percent: Option<u8>,
        ) -> Option<u32> {
            if note.is_none() {
                send_notification(title, body);
            }
            tell_tray(TrayNote::Progress(&format!("{title}\n{body}")));
            Some(0)
        }

        pub(crate) async fn close(&self, _note: u32) {
            tell_tray(TrayNote::Progress("Dropline"));
        }

        pub(crate) async fn dismissed(&mut self) -> u32 {
            std::future::pending().await
        }
    }
}

pub(crate) use platform::ProgressNotes;
