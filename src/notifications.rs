use crate::circle::{
    CircleBlock, CircleConfig, CircleSize, ColorSpec, Edges, FontWeight, ImageFit, MarkupMode,
    TextAlign,
};
use crate::ring::Rgb;
use crate::ring::circle::CircleViewState;
use gtk::gdk_pixbuf::Pixbuf;
use gtk::{gio, prelude::*};
use std::collections::HashMap;

pub use reko_lib::notification_history::{
    HistoryEntry as NotificationItem, HistoryWatcher as JanodiWatcher, format_relative_age,
    is_running as is_janodi_running, load_desktop_icon, load_icon_from_path,
};
#[cfg(test)]
pub use reko_lib::notification_history::NotificationUrgency;

pub const NOTIFICATION_ICON_KEY: &str = "__notification_icon__";

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";
const NOTIFY_BUS_NAME: &str = "org.freedesktop.Notifications";

/// Pure owner check: returns `true` only when both `dev.rekosk.Janodi` and
/// `org.freedesktop.Notifications` are owned by the exact same unique bus name.
pub fn owners_match_janodi(janodi_owner: Option<&str>, notify_owner: Option<&str>) -> bool {
    match (janodi_owner, notify_owner) {
        (Some(janodi), Some(notify)) => !janodi.trim().is_empty() && janodi == notify,
        _ => false,
    }
}

fn dbus_name_owner(conn: &gio::DBusConnection, name: &str) -> Option<String> {
    let reply = conn
        .call_sync(
            Some(DBUS_NAME),
            DBUS_PATH,
            DBUS_INTERFACE,
            "GetNameOwner",
            Some(&(name,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            300,
            gio::Cancellable::NONE,
        )
        .ok()?;
    reply
        .get::<(String,)>()
        .map(|(owner,)| owner)
        .filter(|owner| !owner.trim().is_empty())
}

/// Returns `true` only if JANODI is currently running AND is the active owner
/// of `org.freedesktop.Notifications` on the session D-Bus.
pub fn janodi_is_notification_daemon() -> bool {
    if !is_janodi_running() {
        return false;
    }
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    let janodi_owner = dbus_name_owner(&conn, reko_lib::notification_history::BUS_NAME);
    let notify_owner = dbus_name_owner(&conn, NOTIFY_BUS_NAME);
    owners_match_janodi(janodi_owner.as_deref(), notify_owner.as_deref())
}

#[cfg(test)]
pub fn parse_history_json(json: &str) -> Result<Vec<NotificationItem>, String> {
    reko_lib::notification_history::parse_history_json(json).map_err(Into::into)
}

pub fn list() -> Result<Vec<NotificationItem>, String> {
    reko_lib::notification_history::list(false).map_err(Into::into)
}

pub fn remove_many(ids: &[u32]) -> (usize, Option<String>) {
    let (removed, err) = reko_lib::notification_history::remove_many(ids);
    (removed, err.map(Into::into))
}

pub fn build_circle_view(
    item: &NotificationItem,
    icon: Option<Pixbuf>,
    accent: Rgb,
    shortcuts: bool,
) -> CircleViewState {
    let mut blocks = Vec::new();
    let mut images = HashMap::new();

    if let Some(pb) = icon {
        images.insert(NOTIFICATION_ICON_KEY.to_owned(), Some(pb));
        blocks.push(CircleBlock::Image {
            src: NOTIFICATION_ICON_KEY.to_owned(),
            width: Some(48.0),
            height: Some(48.0),
            fit: ImageFit::Contain,
            radius: Some(12.0),
            circle: false,
            align: Some(TextAlign::Center),
            caption: None,
            margin: Some(Edges {
                top: 0.0,
                right: 0.0,
                bottom: 2.0,
                left: 0.0,
            }),
        });
    }

    if item.critical {
        blocks.push(CircleBlock::Badge {
            label: "Critical".to_owned(),
            icon: None,
            accent: Some(ColorSpec("danger".to_owned())),
            margin: None,
        });
    }

    let summary = item.summary.trim();
    let body = item.body.trim();

    let mut header_items = vec![CircleBlock::Text {
        content: format!(
            "{} · {}",
            item.display_app(),
            format_relative_age(item.age_secs)
        ),
        size: Some(12.0),
        weight: Some(FontWeight::Medium),
        italic: false,
        mono: false,
        align: Some(TextAlign::Center),
        color: Some(ColorSpec("muted".to_owned())),
        line_spacing: None,
        max_lines: Some(2),
        markup: Some(MarkupMode::Plain),
        margin: None,
        padding: None,
        background: None,
        radius: None,
    }];

    if !summary.is_empty() {
        header_items.push(CircleBlock::Text {
            content: summary.to_owned(),
            size: Some(17.0),
            weight: Some(FontWeight::Bold),
            italic: false,
            mono: false,
            align: Some(TextAlign::Center),
            color: None,
            line_spacing: Some(2.4),
            max_lines: None,
            markup: Some(MarkupMode::Plain),
            margin: None,
            padding: None,
            background: None,
            radius: None,
        });
    }

    blocks.push(CircleBlock::Column {
        items: header_items,
        gap: Some(3.0),
        align: Some(TextAlign::Center),
        padding: None,
        margin: None,
        background: None,
        radius: None,
    });

    if !body.is_empty() {
        blocks.push(CircleBlock::Divider {
            color: None,
            thickness: Some(1.0),
            inset: Some(28.0),
            margin: Some(Edges::hv(1.0, 0.0)),
        });
        blocks.push(CircleBlock::Text {
            content: body.to_owned(),
            size: Some(13.5),
            weight: Some(FontWeight::Normal),
            italic: false,
            mono: false,
            align: Some(TextAlign::Center),
            color: None,
            line_spacing: Some(3.4),
            max_lines: None,
            markup: Some(MarkupMode::Plain),
            margin: None,
            padding: None,
            background: None,
            radius: None,
        });
    }

    let config = CircleConfig {
        size: Some(CircleSize::Px(420.0)),
        padding: Some(Edges::hv(6.0, 4.0)),
        spacing: Some(9.0),
        align: Some(TextAlign::Center),
        font_size: Some(13.5),
        line_spacing: Some(3.2),
        accent: item.critical.then(|| ColorSpec("danger".to_owned())),
        show_title: Some(false),
        markup: Some(MarkupMode::Plain),
        ..Default::default()
    };

    CircleViewState::new(
        item.display_label(),
        config,
        blocks,
        images,
        shortcuts,
        accent,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(id: u32, critical: bool) -> NotificationItem {
        NotificationItem {
            id,
            revision: 1,
            app: "Discord".into(),
            summary: "Alex".into(),
            body: "Hey, <tag> & *markdown* _test_ `code`?".into(),
            urgency: if critical {
                NotificationUrgency::Critical
            } else {
                NotificationUrgency::Normal
            },
            critical,
            timestamp_ms: 1_796_045_528_123,
            age_secs: 42,
            active: false,
            app_icon: "discord".into(),
            desktop_entry: Some("discord".into()),
            icon_path: None,
        }
    }

    #[test]
    fn parses_janodi_history_json_with_defaults() {
        let raw = r#"[
            {
                "id": 14,
                "revision": 15,
                "app": "Discord",
                "summary": "Alex",
                "body": "Hey, are you free tonight?",
                "urgency": "normal",
                "critical": false,
                "timestamp_ms": 1796045528123,
                "age_secs": 42,
                "active": false,
                "app_icon": "discord",
                "desktop_entry": "discord",
                "icon_path": "/run/user/1000/janodi/icons/icon-8421-9.png"
            },
            {
                "id": 15,
                "app": "Battery",
                "summary": "Low Battery",
                "body": "5% remaining",
                "urgency": "critical",
                "critical": true,
                "age_secs": 3
            }
        ]"#;
        let items = parse_history_json(raw).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, 14);
        assert_eq!(items[0].app, "Discord");
        assert_eq!(items[0].urgency, NotificationUrgency::Normal);
        assert_eq!(
            items[0].icon_path.as_deref(),
            Some("/run/user/1000/janodi/icons/icon-8421-9.png")
        );
        assert_eq!(items[1].id, 15);
        assert_eq!(items[1].urgency, NotificationUrgency::Critical);
        assert!(items[1].critical);
        assert_eq!(items[1].desktop_entry, None);
    }

    #[test]
    fn formats_relative_ages_and_matches_queries() {
        assert_eq!(format_relative_age(0), "just now");
        assert_eq!(format_relative_age(4), "just now");
        assert_eq!(format_relative_age(5), "5s ago");
        assert_eq!(format_relative_age(59), "59s ago");
        assert_eq!(format_relative_age(60), "1m ago");
        assert_eq!(format_relative_age(3599), "59m ago");
        assert_eq!(format_relative_age(3600), "1h ago");
        assert_eq!(format_relative_age(86_399), "23h ago");
        assert_eq!(format_relative_age(86_400), "1d ago");

        let normal = sample_item(1, false);
        assert!(normal.matches_query(""));
        assert!(normal.matches_query("discord alex"));
        assert!(normal.matches_query("markdown"));
        assert!(!normal.matches_query("critical"));

        let crit = sample_item(2, true);
        assert!(crit.matches_query("critical"));
        assert!(crit.matches_query("urgent discord"));
    }

    #[test]
    fn build_circle_view_has_no_buttons_and_keeps_plain_text_safe() {
        let item = sample_item(10, true);
        let state = build_circle_view(&item, None, (0.72, 0.61, 1.0), true);
        assert!(state.buttons.is_empty(), "notification circle view must have no buttons");
        assert_eq!(state.config.show_title, Some(false));
        assert_eq!(state.config.markup, Some(MarkupMode::Plain));
        assert_eq!(state.title, "Alex");
        assert!(state.blocks.iter().all(|b| !matches!(b, CircleBlock::Button { .. })));
        assert!(state.blocks.iter().any(|b| matches!(b, CircleBlock::Badge { label, .. } if label == "Critical")));

        let pixbuf = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 16, 16).unwrap();
        let with_icon = build_circle_view(&sample_item(11, false), Some(pixbuf), (0.72, 0.61, 1.0), true);
        assert!(with_icon.buttons.is_empty());
        assert!(with_icon.images.contains_key(NOTIFICATION_ICON_KEY));
        assert!(with_icon.blocks.iter().any(|b| matches!(b, CircleBlock::Image { src, .. } if src == NOTIFICATION_ICON_KEY)));
    }

    #[test]
    fn janodi_notification_daemon_owner_comparison_requires_exact_match() {
        assert!(owners_match_janodi(Some(":1.42"), Some(":1.42")));
        assert!(!owners_match_janodi(Some(":1.42"), Some(":1.99")));
        assert!(!owners_match_janodi(Some(":1.42"), None));
        assert!(!owners_match_janodi(None, Some(":1.42")));
        assert!(!owners_match_janodi(None, None));
        assert!(!owners_match_janodi(Some(""), Some("")));
        assert!(!owners_match_janodi(Some("   "), Some("   ")));
    }
}
