//! Headless session D-Bus notification client for background file operations.
//!
//! Uses `gio::DBusConnection` and a private `glib::MainContext`/`MainLoop` thread
//! (no GTK initialization and no display required) to post progress notifications to
//! `org.freedesktop.Notifications` (JANODI) and listen for the `"stop"` action.

use crate::file_ops::{OpProgress, ProgressSnapshot};
use gtk::{gio, glib, prelude::*};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const NOTIFY_BUS_NAME: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_INTERFACE: &str = "org.freedesktop.Notifications";
const APP_NAME: &str = "ReCircles";
const APP_ICON: &str = "folder";
const DESKTOP_ENTRY: &str = "recircles";
const STOP_ACTION_KEY: &str = "stop";
const SYNC_TAG: &str = "recircles-file-op";

/// Rate limit intermediate progress notifications to at most ~5 Hz.
const MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(200);
const DBUS_CALL_TIMEOUT_MS: i32 = 1_500;
const FINAL_EXPIRE_TIMEOUT_MS: i32 = 5_000;

/// Freedesktop Notifications close reason: dismissed by user (`×`).
const CLOSE_REASON_DISMISSED: u32 = 2;

pub struct FileOpNotifier {
    conn: gio::DBusConnection,
    title: String,
    notification_id: Arc<AtomicU32>,
    dismissed_by_user: Arc<AtomicBool>,
    main_loop: glib::MainLoop,
    loop_thread: Option<JoinHandle<()>>,
    last_sent: Option<Instant>,
    last_percent: Option<i32>,
    last_body: String,
    last_cancelling: bool,
    failed: bool,
}

impl FileOpNotifier {
    /// Connects to the session D-Bus, subscribes to `ActionInvoked` and
    /// `NotificationClosed` on a dedicated `glib::MainLoop` thread, and posts the
    /// initial progress notification. Returns `None` if D-Bus or the initial
    /// `Notify` call fails so the worker can fall back to the launcher bubble.
    pub fn start(title: String, progress: Arc<OpProgress>) -> Option<Self> {
        let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
        let notification_id = Arc::new(AtomicU32::new(0));
        let dismissed_by_user = Arc::new(AtomicBool::new(false));

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<glib::MainLoop, ()>>(1);
        let loop_conn = conn.clone();
        let loop_id = notification_id.clone();
        let loop_dismissed = dismissed_by_user.clone();
        let loop_progress = progress;

        let loop_thread = thread::Builder::new()
            .name("recircles-op-dbus".into())
            .spawn(move || {
                let ctx = glib::MainContext::new();
                let _ = ctx.with_thread_default(|| {
                    let main_loop = glib::MainLoop::new(Some(&ctx), false);
                    let id_for_action = loop_id.clone();
                    let prog_for_action = loop_progress.clone();
                    let sub_action = loop_conn.signal_subscribe(
                        Some(NOTIFY_BUS_NAME),
                        Some(NOTIFY_INTERFACE),
                        Some("ActionInvoked"),
                        Some(NOTIFY_PATH),
                        None,
                        gio::DBusSignalFlags::NONE,
                        move |_, _, _, _, _, params| {
                            if let Some((invoked_id, key)) = params.get::<(u32, String)>() {
                                let current = id_for_action.load(Ordering::Acquire);
                                if current != 0 && invoked_id == current && key == STOP_ACTION_KEY {
                                    prog_for_action.request_cancel();
                                }
                            }
                        },
                    );
                    let id_for_closed = loop_id.clone();
                    let dismissed_for_closed = loop_dismissed.clone();
                    let sub_closed = loop_conn.signal_subscribe(
                        Some(NOTIFY_BUS_NAME),
                        Some(NOTIFY_INTERFACE),
                        Some("NotificationClosed"),
                        Some(NOTIFY_PATH),
                        None,
                        gio::DBusSignalFlags::NONE,
                        move |_, _, _, _, _, params| {
                            if let Some((closed_id, reason)) = params.get::<(u32, u32)>() {
                                let current = id_for_closed.load(Ordering::Acquire);
                                if current != 0
                                    && closed_id == current
                                    && reason == CLOSE_REASON_DISMISSED
                                {
                                    dismissed_for_closed.store(true, Ordering::Release);
                                }
                            }
                        },
                    );

                    let _ = ready_tx.send(Ok(main_loop.clone()));
                    main_loop.run();

                    loop_conn.signal_unsubscribe(sub_action);
                    loop_conn.signal_unsubscribe(sub_closed);
                });
            })
            .ok()?;

        let main_loop = match ready_rx.recv() {
            Ok(Ok(ml)) => ml,
            _ => {
                let _ = loop_thread.join();
                return None;
            }
        };

        let mut notifier = Self {
            conn,
            title,
            notification_id,
            dismissed_by_user,
            main_loop,
            loop_thread: Some(loop_thread),
            last_sent: None,
            last_percent: None,
            last_body: String::new(),
            last_cancelling: false,
            failed: false,
        };

        let initial_body = "Scanning…";
        match notifier.send_progress(initial_body, None, false) {
            Ok(id) => {
                notifier.notification_id.store(id, Ordering::Release);
                notifier.last_sent = Some(Instant::now());
                notifier.last_body = initial_body.to_owned();
                Some(notifier)
            }
            Err(_) => {
                notifier.shutdown();
                None
            }
        }
    }

    /// Sends a rate-limited progress update when the integer percentage, body text,
    /// or cancellation state changes. Returns `false` if D-Bus failed and the
    /// worker should downgrade to the launcher bubble.
    pub fn update(&mut self, snap: &ProgressSnapshot, prefer_bytes: bool) -> bool {
        if self.failed {
            return false;
        }
        if self.dismissed_by_user.load(Ordering::Acquire) {
            return true;
        }

        let (frac, label, _) = snap.display(prefer_bytes);
        let cancelling = snap.cancelled;
        // Even a full byte count can precede permission restoration or move cleanup.
        // JANODI treats a value of 100 as a terminal notification.
        let percent_value = frac.map(|f| ((f * 100.0).floor() as i32).clamp(0, 99));
        let body = if cancelling {
            "Cancelling…".to_owned()
        } else if let Some(percent) = percent_value {
            format!("{label} · {percent}%")
        } else {
            label
        };

        let changed = percent_value != self.last_percent
            || body != self.last_body
            || cancelling != self.last_cancelling;
        if !changed {
            return true;
        }
        if !cancelling
            && self
                .last_sent
                .is_some_and(|prev| prev.elapsed() < MIN_UPDATE_INTERVAL)
        {
            return true;
        }

        match self.send_progress(&body, percent_value, cancelling) {
            Ok(id) => {
                self.notification_id.store(id, Ordering::Release);
                self.last_sent = Some(Instant::now());
                self.last_percent = percent_value;
                self.last_body = body;
                self.last_cancelling = cancelling;
                true
            }
            Err(_) => {
                self.failed = true;
                false
            }
        }
    }

    /// Posts the final completion/cancellation/error notification and shuts down
    /// the background signal loop cleanly.
    pub fn finish(mut self, summary: &str) {
        if !self.failed {
            let replaces_id = if self.dismissed_by_user.load(Ordering::Acquire) {
                0
            } else {
                self.notification_id.load(Ordering::Acquire)
            };
            let _ = self.send_notify(
                replaces_id,
                summary,
                "",
                Vec::new(),
                final_hints(),
                FINAL_EXPIRE_TIMEOUT_MS,
            );
            let _ = self.conn.flush_sync(gio::Cancellable::NONE);
        }
        self.shutdown();
    }

    fn send_progress(
        &self,
        body: &str,
        percent_value: Option<i32>,
        cancelling: bool,
    ) -> Result<u32, glib::Error> {
        let replaces_id = self.notification_id.load(Ordering::Acquire);
        let actions = if cancelling {
            Vec::new()
        } else {
            vec![STOP_ACTION_KEY.to_owned(), "Stop".to_owned()]
        };
        let hints = progress_hints(percent_value, !cancelling);
        if cancelling {
            self.send_notify(replaces_id, "Cancelling…", &self.title, actions, hints, 0)
        } else {
            self.send_notify(replaces_id, &self.title, body, actions, hints, 0)
        }
    }

    fn send_notify(
        &self,
        replaces_id: u32,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, glib::Variant>,
        expire_timeout: i32,
    ) -> Result<u32, glib::Error> {
        let params = (
            APP_NAME,
            replaces_id,
            APP_ICON,
            summary,
            body,
            actions,
            hints,
            expire_timeout,
        )
            .to_variant();
        let reply = self.conn.call_sync(
            Some(NOTIFY_BUS_NAME),
            NOTIFY_PATH,
            NOTIFY_INTERFACE,
            "Notify",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            DBUS_CALL_TIMEOUT_MS,
            gio::Cancellable::NONE,
        )?;
        Ok(reply.get::<(u32,)>().map_or(replaces_id, |(id,)| id))
    }

    fn shutdown(&mut self) {
        if let Some(handle) = self.loop_thread.take() {
            // Queue quit on the loop itself. A fast worker may finish before run() starts.
            let main_loop = self.main_loop.clone();
            self.main_loop.context().invoke(move || main_loop.quit());
            let _ = handle.join();
        }
    }
}

impl Drop for FileOpNotifier {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn progress_hints(percent_value: Option<i32>, resident: bool) -> HashMap<String, glib::Variant> {
    let mut hints = HashMap::new();
    hints.insert("transient".to_owned(), true.to_variant());
    hints.insert("resident".to_owned(), resident.to_variant());
    hints.insert("urgency".to_owned(), 1u8.to_variant());
    hints.insert("desktop-entry".to_owned(), DESKTOP_ENTRY.to_variant());
    hints.insert("synchronous".to_owned(), SYNC_TAG.to_variant());
    if let Some(val) = percent_value {
        hints.insert("value".to_owned(), val.clamp(0, 100).to_variant());
    }
    hints
}

fn final_hints() -> HashMap<String, glib::Variant> {
    let mut hints = HashMap::new();
    hints.insert("transient".to_owned(), false.to_variant());
    hints.insert("urgency".to_owned(), 1u8.to_variant());
    hints.insert("desktop-entry".to_owned(), DESKTOP_ENTRY.to_variant());
    hints
}
