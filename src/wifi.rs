use crate::ring::Icon;
use gtk::{gio, glib, prelude::*};
use std::collections::{BTreeMap, HashMap};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub bssid: String,
    pub signal: u8,
    pub security: String,
    pub freq: String,
    pub active: bool,
    pub saved_uuid: Option<String>,
    pub saved_name: Option<String>,
    pub autoconnect: bool,
}

impl WifiNetwork {
    pub fn is_secured(&self) -> bool {
        let sec = self.security.trim();
        !sec.is_empty() && sec != "--"
    }

    pub fn is_saved(&self) -> bool {
        self.saved_uuid.is_some()
    }

    pub fn band_label(&self) -> Option<&'static str> {
        let mhz: u32 = self
            .freq
            .split_whitespace()
            .next()
            .and_then(|s| s.parse().ok())?;
        if mhz >= 5900 {
            Some("6 GHz")
        } else if mhz >= 4900 {
            Some("5 GHz")
        } else if mhz >= 2400 {
            Some("2.4 GHz")
        } else {
            None
        }
    }

    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if self.active {
            parts.push("Connected".to_string());
        } else if self.is_saved() {
            parts.push("Saved".to_string());
        }
        parts.push(format!("{}%", self.signal));
        if self.is_secured() {
            parts.push(self.security.clone());
        } else {
            parts.push("Open".to_string());
        }
        if let Some(band) = self.band_label() {
            parts.push(band.to_string());
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedNetwork {
    pub name: String,
    pub uuid: String,
    pub autoconnect: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiState {
    pub adapter_available: bool,
    pub enabled: bool,
    pub device_name: Option<String>,
    pub active_connection: Option<String>,
    pub networks: Vec<WifiNetwork>,
    pub saved: Vec<SavedNetwork>,
}

impl WifiState {
    pub fn connected_network(&self) -> Option<&WifiNetwork> {
        self.networks.iter().find(|net| net.active)
    }

    pub fn find_network(&self, ssid: &str) -> Option<&WifiNetwork> {
        self.networks.iter().find(|net| net.ssid == ssid)
    }

    pub fn find_saved(&self, uuid: &str) -> Option<&SavedNetwork> {
        self.saved.iter().find(|saved| saved.uuid == uuid)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiView {
    Root,
    Settings,
    Saved,
    Network {
        ssid: String,
        saved_uuid: Option<String>,
        saved_name: Option<String>,
    },
    ConfirmForget {
        uuid: String,
        name: String,
    },
}

impl WifiView {
    pub fn title(&self) -> String {
        match self {
            Self::Root => "Wi-Fi".into(),
            Self::Settings => "Wi-Fi Settings".into(),
            Self::Saved => "Saved Networks".into(),
            Self::Network {
                ssid, saved_name, ..
            } => {
                if !ssid.is_empty() {
                    ssid.clone()
                } else {
                    saved_name.clone().unwrap_or_else(|| "Network".into())
                }
            }
            Self::ConfirmForget { .. } => "Forget Network?".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiAction {
    OpenView(WifiView),
    GoBack,
    ToggleRadio(bool),
    Rescan,
    Connect(WifiNetwork),
    ConnectSaved {
        uuid: String,
        name: String,
    },
    ConnectWithPassword {
        ssid: String,
        saved_uuid: Option<String>,
    },
    ConnectHidden,
    Disconnect {
        uuid: Option<String>,
        device: Option<String>,
        label: String,
    },
    SetAutoconnect {
        uuid: String,
        name: String,
        enable: bool,
    },
    Forget {
        uuid: String,
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiItem {
    pub label: String,
    pub detail: String,
    pub icon: Icon,
    pub active: bool,
    pub action: WifiAction,
    pub secondary_action: Option<WifiAction>,
}

pub fn build_items(state: &WifiState, view: &WifiView) -> Vec<WifiItem> {
    match view {
        WifiView::Root => build_root_items(state),
        WifiView::Settings => build_settings_items(state),
        WifiView::Saved => build_saved_items(state),
        WifiView::Network {
            ssid,
            saved_uuid,
            saved_name,
        } => build_network_items(state, ssid, saved_uuid.as_deref(), saved_name.as_deref()),
        WifiView::ConfirmForget { uuid, name } => vec![
            WifiItem {
                label: "Forget Network".into(),
                detail: format!("Permanently delete saved profile for {name}"),
                icon: Icon::Forget,
                active: false,
                action: WifiAction::Forget {
                    uuid: uuid.clone(),
                    name: name.clone(),
                },
                secondary_action: None,
            },
            WifiItem {
                label: "Cancel".into(),
                detail: format!("Keep saved profile for {name}"),
                icon: Icon::Disconnect,
                active: false,
                action: WifiAction::GoBack,
                secondary_action: None,
            },
        ],
    }
}

pub fn idle_status(state: &WifiState, view: &WifiView) -> String {
    match view {
        WifiView::Root => {
            if !state.adapter_available {
                "No Wi-Fi adapter found · Press Esc to go back".into()
            } else if !state.enabled {
                "Wi-Fi is off · Select Turn Wi-Fi On".into()
            } else if let Some(net) = state.connected_network() {
                format!("Connected to {} · Right-click to manage", net.ssid)
            } else if let Some(conn) = &state.active_connection {
                format!("Connected to {conn} · Right-click to manage")
            } else if state.networks.is_empty() {
                "No networks found · Select Rescan".into()
            } else {
                "Click to connect · Right-click to manage".into()
            }
        }
        WifiView::Settings => {
            if !state.adapter_available {
                "No Wi-Fi adapter found · Press Esc to go back".into()
            } else if state.enabled {
                "Wi-Fi is on · Manage radio and profiles".into()
            } else {
                "Wi-Fi is off · Select Wi-Fi: Off to enable".into()
            }
        }
        WifiView::Saved => {
            if state.saved.is_empty() {
                "No saved networks · Connect to a network or press Esc".into()
            } else {
                "Click to manage or connect".into()
            }
        }
        WifiView::Network {
            ssid, saved_uuid, ..
        } => {
            if let Some(net) = state.find_network(ssid) {
                net.detail()
            } else if let Some(saved) = saved_uuid.as_deref().and_then(|u| state.find_saved(u)) {
                let mut parts = Vec::new();
                if saved.active {
                    parts.push("Connected");
                } else {
                    parts.push("Saved");
                }
                if saved.autoconnect {
                    parts.push("Auto-connect on");
                } else {
                    parts.push("Auto-connect off");
                }
                parts.join(" · ")
            } else {
                "Manage network · Press Esc to go back".into()
            }
        }
        WifiView::ConfirmForget { name, .. } => {
            format!("Delete saved Wi-Fi credentials for {name}?")
        }
    }
}

fn build_root_items(state: &WifiState) -> Vec<WifiItem> {
    if !state.adapter_available {
        return Vec::new();
    }
    let mut items = Vec::new();
    if !state.enabled {
        items.push(WifiItem {
            label: "Turn Wi-Fi On".into(),
            detail: "Enable Wi-Fi radio and scan for networks".into(),
            icon: Icon::ToggleOff,
            active: false,
            action: WifiAction::ToggleRadio(true),
            secondary_action: None,
        });
        items.push(WifiItem {
            label: "Saved Networks".into(),
            detail: format!("{} saved profile(s)", state.saved.len()),
            icon: Icon::Submenu,
            active: false,
            action: WifiAction::OpenView(WifiView::Saved),
            secondary_action: None,
        });
        items.push(WifiItem {
            label: "Settings".into(),
            detail: "Wi-Fi radio, hidden network and profiles".into(),
            icon: Icon::Settings,
            active: false,
            action: WifiAction::OpenView(WifiView::Settings),
            secondary_action: None,
        });
        return items;
    }

    items.push(WifiItem {
        label: "Rescan".into(),
        detail: "Scan for nearby Wi-Fi networks".into(),
        icon: Icon::Scan,
        active: false,
        action: WifiAction::Rescan,
        secondary_action: None,
    });
    items.push(WifiItem {
        label: "Settings".into(),
        detail: "Wi-Fi on/off, hidden network & saved profiles".into(),
        icon: Icon::Settings,
        active: false,
        action: WifiAction::OpenView(WifiView::Settings),
        secondary_action: None,
    });

    for net in &state.networks {
        let icon = if net.active {
            Icon::WifiConnected
        } else if net.is_secured() {
            Icon::WifiLocked
        } else {
            Icon::WifiNetwork
        };
        let manage_view = WifiView::Network {
            ssid: net.ssid.clone(),
            saved_uuid: net.saved_uuid.clone(),
            saved_name: net.saved_name.clone(),
        };
        let primary = if net.active {
            WifiAction::OpenView(manage_view.clone())
        } else {
            WifiAction::Connect(net.clone())
        };
        items.push(WifiItem {
            label: net.ssid.clone(),
            detail: net.detail(),
            icon,
            active: net.active,
            action: primary,
            secondary_action: Some(WifiAction::OpenView(manage_view)),
        });
    }

    items
}

fn build_settings_items(state: &WifiState) -> Vec<WifiItem> {
    let mut items = Vec::new();
    items.push(WifiItem {
        label: if state.enabled {
            "Wi-Fi: On".into()
        } else {
            "Wi-Fi: Off".into()
        },
        detail: if state.enabled {
            "Click to turn Wi-Fi radio off".into()
        } else {
            "Click to turn Wi-Fi radio on".into()
        },
        icon: if state.enabled {
            Icon::ToggleOn
        } else {
            Icon::ToggleOff
        },
        active: state.enabled,
        action: WifiAction::ToggleRadio(!state.enabled),
        secondary_action: None,
    });

    if state.enabled {
        items.push(WifiItem {
            label: "Rescan Networks".into(),
            detail: "Trigger a fresh Wi-Fi scan".into(),
            icon: Icon::Scan,
            active: false,
            action: WifiAction::Rescan,
            secondary_action: None,
        });
        items.push(WifiItem {
            label: "Hidden Network…".into(),
            detail: "Connect to a network that hides its SSID".into(),
            icon: Icon::Add,
            active: false,
            action: WifiAction::ConnectHidden,
            secondary_action: None,
        });
        if let Some(active) = state.connected_network() {
            items.push(WifiItem {
                label: "Disconnect".into(),
                detail: format!("Disconnect from {}", active.ssid),
                icon: Icon::Disconnect,
                active: false,
                action: WifiAction::Disconnect {
                    uuid: active.saved_uuid.clone(),
                    device: state.device_name.clone(),
                    label: active.ssid.clone(),
                },
                secondary_action: None,
            });
        } else if let Some(conn) = &state.active_connection {
            items.push(WifiItem {
                label: "Disconnect".into(),
                detail: format!("Disconnect from {conn}"),
                icon: Icon::Disconnect,
                active: false,
                action: WifiAction::Disconnect {
                    uuid: None,
                    device: state.device_name.clone(),
                    label: conn.clone(),
                },
                secondary_action: None,
            });
        }
    }

    items.push(WifiItem {
        label: "Saved Networks".into(),
        detail: format!("Manage {} saved Wi-Fi profile(s)", state.saved.len()),
        icon: Icon::Submenu,
        active: false,
        action: WifiAction::OpenView(WifiView::Saved),
        secondary_action: None,
    });

    items
}

fn build_saved_items(state: &WifiState) -> Vec<WifiItem> {
    state
        .saved
        .iter()
        .map(|saved| {
            let mut parts = Vec::new();
            if saved.active {
                parts.push("Connected");
            }
            if saved.autoconnect {
                parts.push("Auto-connect");
            } else {
                parts.push("Manual");
            }
            let manage_view = WifiView::Network {
                ssid: saved.name.clone(),
                saved_uuid: Some(saved.uuid.clone()),
                saved_name: Some(saved.name.clone()),
            };
            let primary = if saved.active {
                WifiAction::OpenView(manage_view.clone())
            } else {
                WifiAction::ConnectSaved {
                    uuid: saved.uuid.clone(),
                    name: saved.name.clone(),
                }
            };
            WifiItem {
                label: saved.name.clone(),
                detail: parts.join(" · "),
                icon: if saved.active {
                    Icon::WifiConnected
                } else {
                    Icon::WifiNetwork
                },
                active: saved.active,
                action: primary,
                secondary_action: Some(WifiAction::OpenView(manage_view)),
            }
        })
        .collect()
}

fn build_network_items(
    state: &WifiState,
    ssid: &str,
    saved_uuid: Option<&str>,
    saved_name: Option<&str>,
) -> Vec<WifiItem> {
    let live = state.find_network(ssid);
    let saved = saved_uuid
        .and_then(|u| state.find_saved(u))
        .or_else(|| live.and_then(|n| n.saved_uuid.as_deref()).and_then(|u| state.find_saved(u)))
        .or_else(|| state.saved.iter().find(|s| s.name == ssid));

    let is_active = live.is_some_and(|n| n.active) || saved.is_some_and(|s| s.active);
    let is_secured = live.is_none_or(WifiNetwork::is_secured);
    let display_name = if !ssid.is_empty() {
        ssid.to_owned()
    } else {
        saved
            .map(|s| s.name.clone())
            .or_else(|| saved_name.map(str::to_owned))
            .unwrap_or_else(|| "Network".into())
    };
    let uuid = saved
        .map(|s| s.uuid.clone())
        .or_else(|| saved_uuid.map(str::to_owned));

    let mut items = Vec::new();
    if is_active {
        items.push(WifiItem {
            label: "Disconnect".into(),
            detail: format!("Disconnect from {display_name}"),
            icon: Icon::Disconnect,
            active: false,
            action: WifiAction::Disconnect {
                uuid: uuid.clone(),
                device: state.device_name.clone(),
                label: display_name.clone(),
            },
            secondary_action: None,
        });
    } else if let Some(net) = live {
        items.push(WifiItem {
            label: "Connect".into(),
            detail: net.detail(),
            icon: Icon::WifiConnected,
            active: false,
            action: WifiAction::Connect(net.clone()),
            secondary_action: None,
        });
    } else if let Some(ref uuid) = uuid {
        items.push(WifiItem {
            label: "Connect".into(),
            detail: format!("Activate saved profile {display_name}"),
            icon: Icon::WifiConnected,
            active: false,
            action: WifiAction::ConnectSaved {
                uuid: uuid.clone(),
                name: display_name.clone(),
            },
            secondary_action: None,
        });
    }

    if is_secured && !ssid.is_empty() {
        items.push(WifiItem {
            label: if uuid.is_some() {
                "Change Password…".into()
            } else {
                "Enter Password…".into()
            },
            detail: format!("Set password and connect to {display_name}"),
            icon: Icon::WifiLocked,
            active: false,
            action: WifiAction::ConnectWithPassword {
                ssid: ssid.to_owned(),
                saved_uuid: uuid.clone(),
            },
            secondary_action: None,
        });
    }

    if let Some(saved) = saved {
        items.push(WifiItem {
            label: if saved.autoconnect {
                "Auto-Connect: On".into()
            } else {
                "Auto-Connect: Off".into()
            },
            detail: if saved.autoconnect {
                "Automatically join when in range".into()
            } else {
                "Only connect when selected manually".into()
            },
            icon: if saved.autoconnect {
                Icon::ToggleOn
            } else {
                Icon::ToggleOff
            },
            active: saved.autoconnect,
            action: WifiAction::SetAutoconnect {
                uuid: saved.uuid.clone(),
                name: saved.name.clone(),
                enable: !saved.autoconnect,
            },
            secondary_action: None,
        });
        items.push(WifiItem {
            label: "Forget Network".into(),
            detail: format!("Delete saved profile for {}", saved.name),
            icon: Icon::Forget,
            active: false,
            action: WifiAction::OpenView(WifiView::ConfirmForget {
                uuid: saved.uuid.clone(),
                name: saved.name.clone(),
            }),
            secondary_action: None,
        });
    }

    items
}

pub fn load_state(rescan: bool) -> Result<WifiState, String> {
    let (radio_res, dev_res, saved_res) = std::thread::scope(|s| {
        let radio = s.spawn(|| run_nmcli(&["radio", "wifi"]));
        let dev = s.spawn(|| {
            run_nmcli(&["-t", "-f", "DEVICE,TYPE,STATE,CONNECTION", "device", "status"])
        });
        let saved = s.spawn(|| {
            run_nmcli(&[
                "-t",
                "-f",
                "NAME,UUID,TYPE,AUTOCONNECT,ACTIVE",
                "connection",
                "show",
            ])
        });
        (
            radio.join().unwrap_or_else(|_| Err("nmcli thread panicked".into())),
            dev.join().unwrap_or_else(|_| Err("nmcli thread panicked".into())),
            saved.join().unwrap_or_else(|_| Err("nmcli thread panicked".into())),
        )
    });
    let radio_out = radio_res?;
    let enabled = radio_out.trim().eq_ignore_ascii_case("enabled");

    let dev_out = dev_res?;
    let (device_name, active_connection) = parse_wifi_device(&dev_out);
    let adapter_available = device_name.is_some();

    let saved_out = saved_res?;
    let saved = parse_saved_connections(&saved_out);

    let networks = if adapter_available && enabled {
        let rescan_arg = if rescan { "yes" } else { "no" };
        let list_out = run_nmcli(&[
            "-t",
            "-f",
            "ACTIVE,SSID,SIGNAL,SECURITY,FREQ,BSSID",
            "device",
            "wifi",
            "list",
            "--rescan",
            rescan_arg,
        ])?;
        parse_wifi_list(&list_out, &saved)
    } else {
        Vec::new()
    };

    Ok(WifiState {
        adapter_available,
        enabled,
        device_name,
        active_connection,
        networks,
        saved,
    })
}

pub fn set_radio(enable: bool) -> Result<(), String> {
    let arg = if enable { "on" } else { "off" };
    run_nmcli(&["radio", "wifi", arg]).map(|_| ())
}

pub fn connect_saved_or_open(network: &WifiNetwork) -> Result<(), String> {
    if let Some(uuid) = &network.saved_uuid {
        return connect_saved(uuid);
    }
    run_nmcli(&["device", "wifi", "connect", &network.ssid]).map(|_| ())
}

pub fn connect_saved(uuid: &str) -> Result<(), String> {
    run_nmcli(&["connection", "up", "uuid", uuid]).map(|_| ())
}

pub fn connect_with_password(
    ssid: &str,
    saved_uuid: Option<&str>,
    password: &str,
) -> Result<(), String> {
    let bus = SystemNmBus::connect().map_err(|err| format_dbus_error(&err, ssid))?;
    connect_with_password_on(&bus, ssid, saved_uuid, password, ConnectTimings::default())
}

pub fn connect_hidden(ssid: &str, password: Option<&str>) -> Result<(), String> {
    let bus = SystemNmBus::connect().map_err(|err| format_dbus_error(&err, ssid))?;
    connect_hidden_on(&bus, ssid, password, ConnectTimings::default())
}

pub fn disconnect(uuid: Option<&str>, device: Option<&str>) -> Result<(), String> {
    if let Some(uuid) = uuid {
        return run_nmcli(&["connection", "down", "uuid", uuid]).map(|_| ());
    }
    if let Some(dev) = device {
        return run_nmcli(&["device", "disconnect", dev]).map(|_| ());
    }
    Err("No active Wi-Fi connection to disconnect.".into())
}

pub fn set_autoconnect(uuid: &str, enable: bool) -> Result<(), String> {
    let val = if enable { "yes" } else { "no" };
    run_nmcli(&["connection", "modify", "uuid", uuid, "connection.autoconnect", val]).map(|_| ())
}

pub fn forget(uuid: &str) -> Result<(), String> {
    run_nmcli(&["connection", "delete", "uuid", uuid]).map(|_| ())
}

const NM_BUS_NAME: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const NM_SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const NM_SETTINGS_IFACE: &str = "org.freedesktop.NetworkManager.Settings";
const NM_SETTINGS_CONN_IFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const NM_DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const NM_DEVICE_WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
const NM_ACTIVE_CONN_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_IFACE: &str = "org.freedesktop.DBus";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const NM_NO_OBJECT: &str = "/";

const DBUS_CALL_TIMEOUT_MS: i32 = 10_000;
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(45);
const SCAN_TIMEOUT: Duration = Duration::from_secs(4);
const ACTIVATION_POLL_INTERVAL: Duration = Duration::from_millis(1500);

// NMDeviceType
const NM_DEVICE_TYPE_WIFI: u32 = 2;

// NMDeviceState
const NM_DEVICE_STATE_UNMANAGED: u32 = 10;
const NM_DEVICE_STATE_UNAVAILABLE: u32 = 20;
const NM_DEVICE_STATE_DISCONNECTED: u32 = 30;
const NM_DEVICE_STATE_PREPARE: u32 = 40;
const NM_DEVICE_STATE_CONFIG: u32 = 50;
const NM_DEVICE_STATE_NEED_AUTH: u32 = 60;
const NM_DEVICE_STATE_ACTIVATED: u32 = 100;
const NM_DEVICE_STATE_FAILED: u32 = 120;

// NMDeviceStateReason
const NM_DEVICE_STATE_REASON_NONE: u32 = 0;
const NM_DEVICE_STATE_REASON_UNKNOWN: u32 = 1;
const NM_DEVICE_STATE_REASON_CONFIG_FAILED: u32 = 4;
const NM_DEVICE_STATE_REASON_IP_CONFIG_UNAVAILABLE: u32 = 5;
const NM_DEVICE_STATE_REASON_IP_CONFIG_EXPIRED: u32 = 6;
const NM_DEVICE_STATE_REASON_NO_SECRETS: u32 = 7;
const NM_DEVICE_STATE_REASON_SUPPLICANT_DISCONNECT: u32 = 8;
const NM_DEVICE_STATE_REASON_SUPPLICANT_CONFIG_FAILED: u32 = 9;
const NM_DEVICE_STATE_REASON_SUPPLICANT_FAILED: u32 = 10;
const NM_DEVICE_STATE_REASON_SUPPLICANT_TIMEOUT: u32 = 11;
const NM_DEVICE_STATE_REASON_DHCP_START_FAILED: u32 = 15;
const NM_DEVICE_STATE_REASON_DHCP_ERROR: u32 = 16;
const NM_DEVICE_STATE_REASON_DHCP_FAILED: u32 = 17;
const NM_DEVICE_STATE_REASON_FIRMWARE_MISSING: u32 = 35;
const NM_DEVICE_STATE_REASON_REMOVED: u32 = 36;
const NM_DEVICE_STATE_REASON_SLEEPING: u32 = 37;
const NM_DEVICE_STATE_REASON_CONNECTION_REMOVED: u32 = 38;
const NM_DEVICE_STATE_REASON_USER_REQUESTED: u32 = 39;
const NM_DEVICE_STATE_REASON_SSID_NOT_FOUND: u32 = 53;
const NM_DEVICE_STATE_REASON_NEW_ACTIVATION: u32 = 60;
const NM_DEVICE_STATE_REASON_IP_ADDRESS_DUPLICATE: u32 = 64;
const NM_DEVICE_STATE_REASON_NETWORKING_OFF: u32 = 78;

// NMActiveConnectionState
const NM_ACTIVE_CONNECTION_STATE_ACTIVATED: u32 = 2;
const NM_ACTIVE_CONNECTION_STATE_DEACTIVATING: u32 = 3;
const NM_ACTIVE_CONNECTION_STATE_DEACTIVATED: u32 = 4;

// NMActiveConnectionStateReason
const NM_ACTIVE_CONNECTION_STATE_REASON_UNKNOWN: u32 = 0;
const NM_ACTIVE_CONNECTION_STATE_REASON_NONE: u32 = 1;
const NM_ACTIVE_CONNECTION_STATE_REASON_USER_DISCONNECTED: u32 = 2;
const NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_DISCONNECTED: u32 = 3;
const NM_ACTIVE_CONNECTION_STATE_REASON_IP_CONFIG_INVALID: u32 = 5;
const NM_ACTIVE_CONNECTION_STATE_REASON_CONNECT_TIMEOUT: u32 = 6;
const NM_ACTIVE_CONNECTION_STATE_REASON_NO_SECRETS: u32 = 9;
const NM_ACTIVE_CONNECTION_STATE_REASON_LOGIN_FAILED: u32 = 10;
const NM_ACTIVE_CONNECTION_STATE_REASON_CONNECTION_REMOVED: u32 = 11;
const NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_REMOVED: u32 = 14;

// NM80211ApFlags
const NM_802_11_AP_FLAGS_PRIVACY: u32 = 0x0000_0001;

// NM80211ApSecurityFlags
const NM_802_11_AP_SEC_PAIR_WEP40: u32 = 0x0000_0001;
const NM_802_11_AP_SEC_PAIR_WEP104: u32 = 0x0000_0002;
const NM_802_11_AP_SEC_GROUP_WEP40: u32 = 0x0000_0010;
const NM_802_11_AP_SEC_GROUP_WEP104: u32 = 0x0000_0020;
const NM_802_11_AP_SEC_KEY_MGMT_PSK: u32 = 0x0000_0100;
const NM_802_11_AP_SEC_KEY_MGMT_802_1X: u32 = 0x0000_0200;
const NM_802_11_AP_SEC_KEY_MGMT_SAE: u32 = 0x0000_0400;
const NM_802_11_AP_SEC_KEY_MGMT_OWE: u32 = 0x0000_0800;
const NM_802_11_AP_SEC_KEY_MGMT_OWE_TM: u32 = 0x0000_1000;
const NM_802_11_AP_SEC_KEY_MGMT_EAP_SUITE_B_192: u32 = 0x0000_2000;

// NM80211Mode
const NM_802_11_MODE_ADHOC: u32 = 1;
const NM_802_11_MODE_INFRA: u32 = 2;
const NM_802_11_MODE_MESH: u32 = 4;

// NMSettingsConnectionFlags
const NM_SETTINGS_CONNECTION_FLAG_UNSAVED: u32 = 0x01;
const NM_SETTINGS_CONNECTION_FLAG_NM_GENERATED: u32 = 0x02;
const NM_SETTINGS_CONNECTION_FLAG_VOLATILE: u32 = 0x04;

// NMSettingsUpdate2Flags
const NM_SETTINGS_UPDATE2_FLAG_TO_DISK: u32 = 0x01;
const NM_SETTINGS_UPDATE2_FLAG_IN_MEMORY: u32 = 0x02;
const NM_SETTINGS_UPDATE2_FLAG_BLOCK_AUTOCONNECT: u32 = 0x20;

// NMWepKeyType
const NM_WEP_KEY_TYPE_KEY: u32 = 1;
const NM_WEP_KEY_TYPE_PASSPHRASE: u32 = 2;

type NmSection = BTreeMap<String, glib::Variant>;
type NmSettingsMap = BTreeMap<String, NmSection>;

#[derive(Clone, Copy, Debug)]
struct ConnectTimings {
    activation_timeout: Duration,
    scan_timeout: Duration,
}

impl Default for ConnectTimings {
    fn default() -> Self {
        Self {
            activation_timeout: ACTIVATION_TIMEOUT,
            scan_timeout: SCAN_TIMEOUT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NmCallError {
    dbus_name: Option<String>,
    message: String,
}

impl NmCallError {
    fn from_glib(err: &glib::Error) -> Self {
        let raw = err.message().to_string();
        if let Some(rest) = raw.strip_prefix("GDBus.Error:") {
            if let Some((name, detail)) = rest.split_once(':') {
                return Self {
                    dbus_name: Some(name.trim().to_owned()),
                    message: detail.trim().to_owned(),
                };
            }
            return Self {
                dbus_name: Some(rest.trim().to_owned()),
                message: String::new(),
            };
        }
        if err.matches(gio::IOErrorEnum::TimedOut) {
            return Self {
                dbus_name: Some("org.freedesktop.DBus.Error.Timeout".into()),
                message: raw,
            };
        }
        Self {
            dbus_name: None,
            message: raw,
        }
    }

    fn local(message: impl Into<String>) -> Self {
        Self {
            dbus_name: None,
            message: message.into(),
        }
    }

    fn is_dbus_error(&self, name: &str) -> bool {
        self.dbus_name.as_deref() == Some(name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActivationOutcome {
    Activated,
    Failed {
        active_reason: u32,
        device_reason: Option<u32>,
        saw_need_auth: bool,
    },
    TimedOut,
    DaemonDisconnected,
}

#[derive(Clone, Debug)]
struct ActivationStartOutcome {
    created_conn_path: Option<String>,
    active_conn_path: String,
    outcome: ActivationOutcome,
}

enum ActivationStart {
    AddAndActivate2 {
        settings: NmSettingsMap,
        device_path: String,
        specific_object: String,
        options: BTreeMap<String, glib::Variant>,
    },
    ActivateSaved {
        conn_path: String,
        device_path: String,
        specific_object: String,
    },
}

#[derive(Debug, Default)]
struct ActivationTracker {
    saw_preparing: bool,
    saw_need_auth: bool,
    device_failure_reason: Option<u32>,
    active_failure_reason: Option<u32>,
    outcome: Option<ActivationOutcome>,
}

impl ActivationTracker {
    fn on_device_state_changed(&mut self, new_state: u32, _old_state: u32, reason: u32) {
        if self.outcome.is_some() {
            return;
        }
        match new_state {
            NM_DEVICE_STATE_PREPARE | NM_DEVICE_STATE_CONFIG => {
                self.saw_preparing = true;
                if !self.saw_need_auth {
                    self.device_failure_reason = None;
                }
            }
            NM_DEVICE_STATE_NEED_AUTH => {
                self.saw_preparing = true;
                self.saw_need_auth = true;
                if reason != NM_DEVICE_STATE_REASON_NONE && reason != NM_DEVICE_STATE_REASON_UNKNOWN
                {
                    self.device_failure_reason = Some(reason);
                }
            }
            NM_DEVICE_STATE_FAILED => {
                if reason != NM_DEVICE_STATE_REASON_NONE && reason != NM_DEVICE_STATE_REASON_UNKNOWN
                {
                    self.device_failure_reason = Some(reason);
                } else if self.device_failure_reason.is_none() {
                    self.device_failure_reason = Some(reason);
                }
            }
            NM_DEVICE_STATE_DISCONNECTED
            | NM_DEVICE_STATE_UNAVAILABLE
            | NM_DEVICE_STATE_UNMANAGED => {
                if !self.saw_preparing && reason == NM_DEVICE_STATE_REASON_NEW_ACTIVATION {
                    return;
                }
                if self.device_failure_reason.is_none()
                    && reason != NM_DEVICE_STATE_REASON_NONE
                    && reason != NM_DEVICE_STATE_REASON_UNKNOWN
                {
                    self.device_failure_reason = Some(reason);
                }
            }
            _ => {}
        }
    }

    fn on_active_state_changed(&mut self, state: u32, reason: u32) {
        if self.outcome.is_some() {
            return;
        }
        match state {
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED => {
                self.outcome = Some(ActivationOutcome::Activated);
            }
            NM_ACTIVE_CONNECTION_STATE_DEACTIVATING => {
                if reason != NM_ACTIVE_CONNECTION_STATE_REASON_NONE
                    && reason != NM_ACTIVE_CONNECTION_STATE_REASON_UNKNOWN
                {
                    self.active_failure_reason = Some(reason);
                }
            }
            NM_ACTIVE_CONNECTION_STATE_DEACTIVATED => {
                if reason != NM_ACTIVE_CONNECTION_STATE_REASON_NONE
                    && reason != NM_ACTIVE_CONNECTION_STATE_REASON_UNKNOWN
                {
                    self.active_failure_reason = Some(reason);
                }
                self.outcome = Some(ActivationOutcome::Failed {
                    active_reason: self.active_failure_reason.unwrap_or(reason),
                    device_reason: self.device_failure_reason,
                    saw_need_auth: self.saw_need_auth,
                });
            }
            _ => {}
        }
    }

    fn on_daemon_disconnected(&mut self) {
        if self.outcome.is_none() {
            self.outcome = Some(ActivationOutcome::DaemonDisconnected);
        }
    }

    fn on_timed_out(&mut self) {
        if self.outcome.is_none() {
            self.outcome = Some(ActivationOutcome::TimedOut);
        }
    }

    fn finish_missing_active_connection(&mut self, device_state: u32, device_reason: u32) {
        if self.outcome.is_some() {
            return;
        }
        if device_reason != NM_DEVICE_STATE_REASON_NONE
            && device_reason != NM_DEVICE_STATE_REASON_UNKNOWN
            && self.device_failure_reason.is_none()
            && (self.saw_preparing || device_reason != NM_DEVICE_STATE_REASON_NEW_ACTIVATION)
        {
            self.device_failure_reason = Some(device_reason);
        }
        if device_state == NM_DEVICE_STATE_NEED_AUTH {
            self.saw_need_auth = true;
        }
        self.outcome = Some(ActivationOutcome::Failed {
            active_reason: self
                .active_failure_reason
                .unwrap_or(NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_DISCONNECTED),
            device_reason: self.device_failure_reason,
            saw_need_auth: self.saw_need_auth,
        });
    }
}

trait NmBus {
    fn call(
        &self,
        object_path: &str,
        interface: &str,
        method: &str,
        params: Option<&glib::Variant>,
    ) -> Result<glib::Variant, NmCallError>;

    fn start_and_wait_activation(
        &self,
        device_path: &str,
        start: ActivationStart,
        timeout: Duration,
    ) -> Result<ActivationStartOutcome, NmCallError>;

    fn wait_for_scan(
        &self,
        device_path: &str,
        previous_last_scan: i64,
        timeout: Duration,
    ) -> Result<(), NmCallError>;
}

struct SignalGuard<'a> {
    conn: &'a gio::DBusConnection,
    ids: Vec<gio::SignalSubscriptionId>,
}

impl<'a> SignalGuard<'a> {
    fn new(conn: &'a gio::DBusConnection) -> Self {
        Self {
            conn,
            ids: Vec::new(),
        }
    }

    fn push(&mut self, id: gio::SignalSubscriptionId) {
        self.ids.push(id);
    }
}

impl Drop for SignalGuard<'_> {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            self.conn.signal_unsubscribe(id);
        }
    }
}

struct SourceGuard(Vec<glib::Source>);

impl SourceGuard {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn push(&mut self, source: glib::Source) {
        self.0.push(source);
    }
}

impl Drop for SourceGuard {
    fn drop(&mut self) {
        for source in self.0.drain(..) {
            source.destroy();
        }
    }
}

struct SystemNmBus {
    conn: gio::DBusConnection,
}

impl SystemNmBus {
    fn connect() -> Result<Self, NmCallError> {
        let conn = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE)
            .map_err(|err| NmCallError::from_glib(&err))?;
        Ok(Self { conn })
    }
}

impl NmBus for SystemNmBus {
    fn call(
        &self,
        object_path: &str,
        interface: &str,
        method: &str,
        params: Option<&glib::Variant>,
    ) -> Result<glib::Variant, NmCallError> {
        self.conn
            .call_sync(
                Some(NM_BUS_NAME),
                object_path,
                interface,
                method,
                params,
                None,
                gio::DBusCallFlags::NONE,
                DBUS_CALL_TIMEOUT_MS,
                gio::Cancellable::NONE,
            )
            .map_err(|err| NmCallError::from_glib(&err))
    }

    fn start_and_wait_activation(
        &self,
        device_path: &str,
        start: ActivationStart,
        timeout: Duration,
    ) -> Result<ActivationStartOutcome, NmCallError> {
        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let main_loop = glib::MainLoop::new(Some(&ctx), false);
            let state = Arc::new(Mutex::new(ActivationMonitorState::default()));
            let mut signals = SignalGuard::new(&self.conn);
            let mut sources = SourceGuard::new();

            let dev_state = Arc::clone(&state);
            let dev_loop = main_loop.clone();
            signals.push(self.conn.signal_subscribe(
                Some(NM_BUS_NAME),
                Some(NM_DEVICE_IFACE),
                Some("StateChanged"),
                Some(device_path),
                None,
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, params| {
                    if let Some((new_state, old_state, reason)) = params.get::<(u32, u32, u32)>() {
                        let mut guard = dev_state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.tracker.on_device_state_changed(new_state, old_state, reason);
                        if guard.tracker.outcome.is_some() {
                            dev_loop.quit();
                        }
                    }
                },
            ));

            let act_state = Arc::clone(&state);
            let act_loop = main_loop.clone();
            signals.push(self.conn.signal_subscribe(
                Some(NM_BUS_NAME),
                Some(NM_ACTIVE_CONN_IFACE),
                Some("StateChanged"),
                None,
                None,
                gio::DBusSignalFlags::NONE,
                move |_, _, object_path, _, _, params| {
                    if let Some((new_state, reason)) = params.get::<(u32, u32)>() {
                        let mut guard = act_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(ref target) = guard.target_active_path {
                            if target == object_path {
                                guard.tracker.on_active_state_changed(new_state, reason);
                                if guard.tracker.outcome.is_some() {
                                    act_loop.quit();
                                }
                            }
                        } else {
                            guard.buffered_active_signals.push((
                                object_path.to_owned(),
                                new_state,
                                reason,
                            ));
                        }
                    }
                },
            ));

            let owner_state = Arc::clone(&state);
            let owner_loop = main_loop.clone();
            signals.push(self.conn.signal_subscribe(
                Some(DBUS_NAME),
                Some(DBUS_IFACE),
                Some("NameOwnerChanged"),
                Some(DBUS_PATH),
                Some(NM_BUS_NAME),
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, params| {
                    if let Some((name, _old_owner, new_owner)) =
                        params.get::<(String, String, String)>()
                        && name == NM_BUS_NAME
                        && new_owner.is_empty()
                    {
                        let mut guard = owner_state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.tracker.on_daemon_disconnected();
                        owner_loop.quit();
                    }
                },
            ));

            let (created_conn_path, active_conn_path) = invoke_activation_start(self, start)?;

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.target_active_path = Some(active_conn_path.clone());
                let buffered = std::mem::take(&mut guard.buffered_active_signals);
                for (path, new_state, reason) in buffered {
                    if path == active_conn_path {
                        guard.tracker.on_active_state_changed(new_state, reason);
                    }
                }
            }

            while ctx.iteration(false) {}

            let already_done = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tracker
                .outcome
                .is_some();

            if !already_done {
                poll_active_connection_state(self, device_path, &active_conn_path, &state);
                while ctx.iteration(false) {}
            }

            let still_pending = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tracker
                .outcome
                .is_none();

            if still_pending {
                let timeout_state = Arc::clone(&state);
                let timeout_loop = main_loop.clone();
                let timeout_src = glib::timeout_source_new(
                    timeout,
                    None,
                    glib::Priority::DEFAULT,
                    move || {
                        let mut guard = timeout_state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.tracker.on_timed_out();
                        timeout_loop.quit();
                        glib::ControlFlow::Break
                    },
                );
                timeout_src.attach(Some(&ctx));
                sources.push(timeout_src);

                let poll_conn = self.conn.clone();
                let poll_dev = device_path.to_owned();
                let poll_active = active_conn_path.clone();
                let poll_state = Arc::clone(&state);
                let poll_loop = main_loop.clone();
                let poll_src = glib::timeout_source_new(
                    ACTIVATION_POLL_INTERVAL,
                    None,
                    glib::Priority::LOW,
                    move || {
                        let bus = SystemNmBus {
                            conn: poll_conn.clone(),
                        };
                        poll_active_connection_state(&bus, &poll_dev, &poll_active, &poll_state);
                        let done = poll_state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .tracker
                            .outcome
                            .is_some();
                        if done {
                            poll_loop.quit();
                            glib::ControlFlow::Break
                        } else {
                            glib::ControlFlow::Continue
                        }
                    },
                );
                poll_src.attach(Some(&ctx));
                sources.push(poll_src);

                main_loop.run();
            }

            drop(sources);
            drop(signals);

            let outcome = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tracker
                .outcome
                .clone()
                .unwrap_or(ActivationOutcome::TimedOut);

            Ok(ActivationStartOutcome {
                created_conn_path,
                active_conn_path,
                outcome,
            })
        })
        .map_err(|_| NmCallError::local("Could not initialize D-Bus event loop."))?
    }

    fn wait_for_scan(
        &self,
        device_path: &str,
        previous_last_scan: i64,
        timeout: Duration,
    ) -> Result<(), NmCallError> {
        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let main_loop = glib::MainLoop::new(Some(&ctx), false);
            let done = Arc::new(Mutex::new(false));
            let mut signals = SignalGuard::new(&self.conn);
            let mut sources = SourceGuard::new();

            let prop_done = Arc::clone(&done);
            let prop_loop = main_loop.clone();
            signals.push(self.conn.signal_subscribe(
                Some(NM_BUS_NAME),
                Some(DBUS_PROPS_IFACE),
                Some("PropertiesChanged"),
                Some(device_path),
                Some(NM_DEVICE_WIRELESS_IFACE),
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, params| {
                    if let Some((iface, changed, _invalidated)) =
                        params.get::<(String, BTreeMap<String, glib::Variant>, Vec<String>)>()
                        && iface == NM_DEVICE_WIRELESS_IFACE
                        && let Some(val) = changed.get("LastScan").and_then(|v| v.get::<i64>())
                        && val != previous_last_scan
                    {
                        *prop_done.lock().unwrap_or_else(|e| e.into_inner()) = true;
                        prop_loop.quit();
                    }
                },
            ));

            if let Ok(current) = get_dbus_prop_i64(self, device_path, NM_DEVICE_WIRELESS_IFACE, "LastScan")
                && current != previous_last_scan
            {
                return Ok(());
            }

            while ctx.iteration(false) {}
            if *done.lock().unwrap_or_else(|e| e.into_inner()) {
                return Ok(());
            }

            let timeout_loop = main_loop.clone();
            let timeout_src =
                glib::timeout_source_new(timeout, None, glib::Priority::DEFAULT, move || {
                    timeout_loop.quit();
                    glib::ControlFlow::Break
                });
            timeout_src.attach(Some(&ctx));
            sources.push(timeout_src);

            main_loop.run();
            drop(sources);
            drop(signals);
            Ok(())
        })
        .map_err(|_| NmCallError::local("Could not initialize D-Bus scan loop."))?
    }
}

#[derive(Default)]
struct ActivationMonitorState {
    target_active_path: Option<String>,
    buffered_active_signals: Vec<(String, u32, u32)>,
    tracker: ActivationTracker,
}

fn poll_active_connection_state(
    bus: &dyn NmBus,
    device_path: &str,
    active_conn_path: &str,
    state: &Arc<Mutex<ActivationMonitorState>>,
) {
    match get_dbus_prop_u32(bus, active_conn_path, NM_ACTIVE_CONN_IFACE, "State") {
        Ok(ac_state) => {
            if ac_state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.tracker.on_active_state_changed(
                    NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                    NM_ACTIVE_CONNECTION_STATE_REASON_NONE,
                );
            } else if ac_state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATED {
                let (dev_state, dev_reason) = get_device_state_reason(bus, device_path)
                    .unwrap_or((NM_DEVICE_STATE_DISCONNECTED, NM_DEVICE_STATE_REASON_NONE));
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .tracker
                    .finish_missing_active_connection(dev_state, dev_reason);
            }
        }
        Err(err)
            if err.is_dbus_error("org.freedesktop.DBus.Error.UnknownObject")
                || err.is_dbus_error("org.freedesktop.DBus.Error.UnknownMethod")
                || err.is_dbus_error("org.freedesktop.DBus.Error.UnknownInterface") =>
        {
            let active_on_dev =
                get_dbus_prop_object_path(bus, device_path, NM_DEVICE_IFACE, "ActiveConnection")
                    .ok();
            let (dev_state, dev_reason) = get_device_state_reason(bus, device_path)
                .unwrap_or((NM_DEVICE_STATE_DISCONNECTED, NM_DEVICE_STATE_REASON_NONE));
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if active_on_dev.as_deref() == Some(active_conn_path)
                && dev_state == NM_DEVICE_STATE_ACTIVATED
            {
                guard.tracker.on_active_state_changed(
                    NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                    NM_ACTIVE_CONNECTION_STATE_REASON_NONE,
                );
            } else {
                guard
                    .tracker
                    .finish_missing_active_connection(dev_state, dev_reason);
            }
        }
        Err(err)
            if err.is_dbus_error("org.freedesktop.DBus.Error.ServiceUnknown")
                || err.is_dbus_error("org.freedesktop.DBus.Error.NameHasNoOwner")
                || err.is_dbus_error("org.freedesktop.DBus.Error.Disconnected") =>
        {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.tracker.on_daemon_disconnected();
        }
        Err(_) => {}
    }
}

fn invoke_activation_start(
    bus: &dyn NmBus,
    start: ActivationStart,
) -> Result<(Option<String>, String), NmCallError> {
    match start {
        ActivationStart::AddAndActivate2 {
            settings,
            device_path,
            specific_object,
            options,
        } => {
            let dev_obj = object_path(&device_path)?;
            let spec_obj = object_path(&specific_object)?;
            let params = (settings, dev_obj, spec_obj, options).to_variant();
            let reply = bus.call(NM_PATH, NM_IFACE, "AddAndActivateConnection2", Some(&params))?;
            let (conn_path, active_path, _result) = reply
                .get::<(
                    glib::variant::ObjectPath,
                    glib::variant::ObjectPath,
                    BTreeMap<String, glib::Variant>,
                )>()
                .ok_or_else(|| {
                    NmCallError::local("Unexpected NetworkManager reply for AddAndActivateConnection2.")
                })?;
            Ok((
                Some(conn_path.as_str().to_owned()),
                active_path.as_str().to_owned(),
            ))
        }
        ActivationStart::ActivateSaved {
            conn_path,
            device_path,
            specific_object,
        } => {
            let conn_obj = object_path(&conn_path)?;
            let dev_obj = object_path(&device_path)?;
            let spec_obj = object_path(&specific_object)?;
            let params = (conn_obj, dev_obj, spec_obj).to_variant();
            let reply = bus.call(NM_PATH, NM_IFACE, "ActivateConnection", Some(&params))?;
            let (active_path,) = reply
                .get::<(glib::variant::ObjectPath,)>()
                .ok_or_else(|| {
                    NmCallError::local("Unexpected NetworkManager reply for ActivateConnection.")
                })?;
            Ok((None, active_path.as_str().to_owned()))
        }
    }
}

fn object_path(path: &str) -> Result<glib::variant::ObjectPath, NmCallError> {
    glib::variant::ObjectPath::try_from(path)
        .map_err(|_| NmCallError::local("Invalid NetworkManager object path."))
}

fn get_dbus_prop(
    bus: &dyn NmBus,
    object_path: &str,
    interface: &str,
    property: &str,
) -> Result<glib::Variant, NmCallError> {
    let params = (interface, property).to_variant();
    let reply = bus.call(object_path, DBUS_PROPS_IFACE, "Get", Some(&params))?;
    reply
        .get::<(glib::Variant,)>()
        .map(|(v,)| v)
        .ok_or_else(|| NmCallError::local("Unexpected D-Bus property reply."))
}

fn get_dbus_all_props(
    bus: &dyn NmBus,
    object_path: &str,
    interface: &str,
) -> Result<BTreeMap<String, glib::Variant>, NmCallError> {
    let params = (interface,).to_variant();
    let reply = bus.call(object_path, DBUS_PROPS_IFACE, "GetAll", Some(&params))?;
    reply
        .get::<(BTreeMap<String, glib::Variant>,)>()
        .map(|(m,)| m)
        .ok_or_else(|| NmCallError::local("Unexpected D-Bus GetAll reply."))
}

fn get_dbus_prop_u32(
    bus: &dyn NmBus,
    object_path: &str,
    interface: &str,
    property: &str,
) -> Result<u32, NmCallError> {
    get_dbus_prop(bus, object_path, interface, property)?
        .get::<u32>()
        .ok_or_else(|| NmCallError::local("Unexpected integer property from NetworkManager."))
}

fn get_dbus_prop_i64(
    bus: &dyn NmBus,
    object_path: &str,
    interface: &str,
    property: &str,
) -> Result<i64, NmCallError> {
    get_dbus_prop(bus, object_path, interface, property)?
        .get::<i64>()
        .ok_or_else(|| NmCallError::local("Unexpected timestamp property from NetworkManager."))
}

fn get_dbus_prop_bool(
    bus: &dyn NmBus,
    object_path: &str,
    interface: &str,
    property: &str,
) -> Result<bool, NmCallError> {
    get_dbus_prop(bus, object_path, interface, property)?
        .get::<bool>()
        .ok_or_else(|| NmCallError::local("Unexpected boolean property from NetworkManager."))
}

fn get_dbus_prop_object_path(
    bus: &dyn NmBus,
    object_path: &str,
    interface: &str,
    property: &str,
) -> Result<String, NmCallError> {
    get_dbus_prop(bus, object_path, interface, property)?
        .get::<glib::variant::ObjectPath>()
        .map(|p| p.as_str().to_owned())
        .ok_or_else(|| NmCallError::local("Unexpected object path property from NetworkManager."))
}

fn get_device_state_reason(bus: &dyn NmBus, device_path: &str) -> Result<(u32, u32), NmCallError> {
    get_dbus_prop(bus, device_path, NM_DEVICE_IFACE, "StateReason")?
        .get::<(u32, u32)>()
        .ok_or_else(|| NmCallError::local("Unexpected device StateReason property."))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApSecurity {
    Open,
    Owe,
    Wep,
    WpaPsk,
    Wpa3Sae,
    Enterprise,
}

impl ApSecurity {
    fn from_flags(flags: u32, wpa_flags: u32, rsn_flags: u32) -> Self {
        let all_sec = wpa_flags | rsn_flags;
        if (rsn_flags & NM_802_11_AP_SEC_KEY_MGMT_SAE) != 0 {
            Self::Wpa3Sae
        } else if (all_sec & NM_802_11_AP_SEC_KEY_MGMT_PSK) != 0 {
            Self::WpaPsk
        } else if (all_sec
            & (NM_802_11_AP_SEC_KEY_MGMT_802_1X | NM_802_11_AP_SEC_KEY_MGMT_EAP_SUITE_B_192))
            != 0
        {
            Self::Enterprise
        } else if (all_sec & (NM_802_11_AP_SEC_KEY_MGMT_OWE | NM_802_11_AP_SEC_KEY_MGMT_OWE_TM)) != 0
        {
            Self::Owe
        } else if (flags & NM_802_11_AP_FLAGS_PRIVACY) != 0
            || (all_sec
                & (NM_802_11_AP_SEC_PAIR_WEP40
                    | NM_802_11_AP_SEC_PAIR_WEP104
                    | NM_802_11_AP_SEC_GROUP_WEP40
                    | NM_802_11_AP_SEC_GROUP_WEP104))
                != 0
        {
            Self::Wep
        } else {
            Self::Open
        }
    }

    fn security_rank(self) -> u8 {
        match self {
            Self::Wpa3Sae => 5,
            Self::WpaPsk => 4,
            Self::Enterprise => 3,
            Self::Owe => 2,
            Self::Wep => 1,
            Self::Open => 0,
        }
    }
}

#[derive(Clone, Debug)]
struct WifiDeviceInfo {
    path: String,
    interface: String,
    state: u32,
    managed: bool,
}

impl WifiDeviceInfo {
    fn is_usable(&self) -> bool {
        self.managed
            && self.state != NM_DEVICE_STATE_UNMANAGED
            && self.state != NM_DEVICE_STATE_UNAVAILABLE
    }
}

#[derive(Clone, Debug)]
struct AccessPointInfo {
    device_path: String,
    ap_path: String,
    ssid: Vec<u8>,
    security: ApSecurity,
    mode: u32,
    strength: u8,
}

fn validate_ssid(ssid: &str) -> Result<(), String> {
    if ssid.is_empty() {
        return Err("Wi-Fi network name (SSID) cannot be empty.".into());
    }
    if ssid.len() > 32 {
        return Err("Wi-Fi network name (SSID) cannot exceed 32 bytes.".into());
    }
    Ok(())
}

fn check_wireless_enabled(bus: &dyn NmBus, ssid: &str) -> Result<(), String> {
    let enabled = get_dbus_prop_bool(bus, NM_PATH, NM_IFACE, "WirelessEnabled")
        .map_err(|err| format_dbus_error(&err, ssid))?;
    if !enabled {
        return Err("Wi-Fi is turned off.".into());
    }
    Ok(())
}

fn list_wifi_devices(bus: &dyn NmBus) -> Result<Vec<WifiDeviceInfo>, NmCallError> {
    let reply = bus.call(NM_PATH, NM_IFACE, "GetDevices", None)?;
    let (paths,) = reply
        .get::<(Vec<glib::variant::ObjectPath>,)>()
        .ok_or_else(|| NmCallError::local("Unexpected NetworkManager device list."))?;
    let mut devices = Vec::new();
    for path in paths {
        let path_str = path.as_str();
        let Ok(props) = get_dbus_all_props(bus, path_str, NM_DEVICE_IFACE) else {
            continue;
        };
        let dev_type = props
            .get("DeviceType")
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
        if dev_type != NM_DEVICE_TYPE_WIFI {
            continue;
        }
        let interface = props
            .get("Interface")
            .and_then(|v| v.str())
            .unwrap_or_default()
            .to_owned();
        let state = props
            .get("State")
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
        let managed = props
            .get("Managed")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(state != NM_DEVICE_STATE_UNMANAGED);
        devices.push(WifiDeviceInfo {
            path: path_str.to_owned(),
            interface,
            state,
            managed,
        });
    }
    Ok(devices)
}

fn list_access_points_for_ssid(
    bus: &dyn NmBus,
    devices: &[WifiDeviceInfo],
    ssid_bytes: &[u8],
) -> Vec<AccessPointInfo> {
    let mut matches = Vec::new();
    for dev in devices {
        if !dev.is_usable() {
            continue;
        }
        let ap_paths = bus
            .call(&dev.path, NM_DEVICE_WIRELESS_IFACE, "GetAllAccessPoints", None)
            .ok()
            .and_then(|reply| reply.get::<(Vec<glib::variant::ObjectPath>,)>())
            .map(|(paths,)| paths)
            .or_else(|| {
                get_dbus_prop(bus, &dev.path, NM_DEVICE_WIRELESS_IFACE, "AccessPoints")
                    .ok()
                    .and_then(|v| v.get::<Vec<glib::variant::ObjectPath>>())
            })
            .unwrap_or_default();

        for ap in ap_paths {
            let ap_str = ap.as_str();
            let Ok(props) = get_dbus_all_props(bus, ap_str, NM_AP_IFACE) else {
                continue;
            };
            let Some(ap_ssid) = props.get("Ssid").and_then(|v| v.get::<Vec<u8>>()) else {
                continue;
            };
            if ap_ssid != ssid_bytes {
                continue;
            }
            let flags = props.get("Flags").and_then(|v| v.get::<u32>()).unwrap_or(0);
            let wpa_flags = props
                .get("WpaFlags")
                .and_then(|v| v.get::<u32>())
                .unwrap_or(0);
            let rsn_flags = props
                .get("RsnFlags")
                .and_then(|v| v.get::<u32>())
                .unwrap_or(0);
            let mode = props
                .get("Mode")
                .and_then(|v| v.get::<u32>())
                .unwrap_or(NM_802_11_MODE_INFRA);
            let strength = props
                .get("Strength")
                .and_then(|v| v.get::<u8>())
                .unwrap_or(0);

            matches.push(AccessPointInfo {
                device_path: dev.path.clone(),
                ap_path: ap_str.to_owned(),
                ssid: ap_ssid,
                security: ApSecurity::from_flags(flags, wpa_flags, rsn_flags),
                mode,
                strength,
            });
        }
    }
    matches
}

fn select_best_ap(matches: Vec<AccessPointInfo>) -> Option<AccessPointInfo> {
    matches.into_iter().max_by_key(|ap| {
        (
            ap.security.security_rank(),
            ap.mode == NM_802_11_MODE_INFRA,
            ap.strength,
        )
    })
}

fn find_ap_with_optional_scan(
    bus: &dyn NmBus,
    devices: &[WifiDeviceInfo],
    ssid_bytes: &[u8],
    scan_timeout: Duration,
) -> Option<AccessPointInfo> {
    if let Some(ap) = select_best_ap(list_access_points_for_ssid(bus, devices, ssid_bytes)) {
        return Some(ap);
    }
    let usable: Vec<&WifiDeviceInfo> = devices.iter().filter(|d| d.is_usable()).collect();
    for dev in usable {
        let prev_scan =
            get_dbus_prop_i64(bus, &dev.path, NM_DEVICE_WIRELESS_IFACE, "LastScan").unwrap_or(-1);
        let mut opts: BTreeMap<String, glib::Variant> = BTreeMap::new();
        opts.insert("ssids".into(), vec![ssid_bytes.to_vec()].to_variant());
        let params = (opts,).to_variant();
        if bus
            .call(&dev.path, NM_DEVICE_WIRELESS_IFACE, "RequestScan", Some(&params))
            .is_ok()
        {
            let _ = bus.wait_for_scan(&dev.path, prev_scan, scan_timeout);
            if let Some(ap) = select_best_ap(list_access_points_for_ssid(bus, devices, ssid_bytes))
            {
                return Some(ap);
            }
        }
    }
    None
}

fn pick_usable_wifi_device<'a>(
    devices: &'a [WifiDeviceInfo],
    preferred_iface: Option<&str>,
) -> Result<&'a WifiDeviceInfo, String> {
    if devices.is_empty() {
        return Err("No Wi-Fi adapter found.".into());
    }
    if let Some(iface) = preferred_iface.filter(|i| !i.is_empty()) {
        let matched = devices
            .iter()
            .find(|d| d.interface == iface)
            .ok_or_else(|| format!("Wi-Fi adapter \"{iface}\" was not found."))?;
        if !matched.is_usable() {
            return Err(format!("Wi-Fi adapter \"{iface}\" is unavailable."));
        }
        return Ok(matched);
    }
    devices
        .iter()
        .filter(|d| d.is_usable())
        .max_by_key(|d| (d.state == NM_DEVICE_STATE_ACTIVATED, d.state))
        .ok_or_else(|| "Wi-Fi adapter is unavailable.".into())
}

fn infer_wep_key_type(key: &str) -> u32 {
    let is_hex_key = (key.len() == 10 || key.len() == 26) && key.bytes().all(|b| b.is_ascii_hexdigit());
    let is_ascii_key = (key.len() == 5 || key.len() == 13) && key.is_ascii();
    if is_hex_key || is_ascii_key {
        NM_WEP_KEY_TYPE_KEY
    } else {
        NM_WEP_KEY_TYPE_PASSPHRASE
    }
}

fn wireless_mode_name(mode: u32) -> &'static str {
    match mode {
        NM_802_11_MODE_ADHOC => "adhoc",
        NM_802_11_MODE_MESH => "mesh",
        _ => "infrastructure",
    }
}

fn build_security_section(
    ssid: &str,
    security: ApSecurity,
    password: Option<&str>,
) -> Result<Option<NmSection>, String> {
    match (security, password) {
        (ApSecurity::Wpa3Sae, Some(pw)) => {
            let mut sec = NmSection::new();
            sec.insert("key-mgmt".into(), "sae".to_variant());
            sec.insert("psk".into(), pw.to_variant());
            Ok(Some(sec))
        }
        (ApSecurity::WpaPsk, Some(pw)) => {
            let mut sec = NmSection::new();
            sec.insert("key-mgmt".into(), "wpa-psk".to_variant());
            sec.insert("psk".into(), pw.to_variant());
            Ok(Some(sec))
        }
        (ApSecurity::Wep, Some(pw)) => {
            let mut sec = NmSection::new();
            sec.insert("key-mgmt".into(), "none".to_variant());
            sec.insert("wep-key0".into(), pw.to_variant());
            sec.insert("wep-key-type".into(), infer_wep_key_type(pw).to_variant());
            Ok(Some(sec))
        }
        (ApSecurity::Enterprise, _) => Err(
            "WPA-Enterprise (802.1X) networks require full EAP configuration and cannot be joined with only a password."
                .into(),
        ),
        (ApSecurity::Owe, Some(_)) => Err(format!(
            "Network \"{ssid}\" uses passwordless OWE encryption and does not use a password."
        )),
        (ApSecurity::Owe, None) => {
            let mut sec = NmSection::new();
            sec.insert("key-mgmt".into(), "owe".to_variant());
            Ok(Some(sec))
        }
        (ApSecurity::Open, Some(_)) => Err(format!(
            "Network \"{ssid}\" does not advertise password-based Wi-Fi security."
        )),
        (ApSecurity::Open, None) => Ok(None),
        (ApSecurity::Wpa3Sae | ApSecurity::WpaPsk | ApSecurity::Wep, None) => {
            Err(format!("Network \"{ssid}\" requires a password."))
        }
    }
}

fn build_new_wifi_settings(
    ssid: &str,
    ssid_bytes: &[u8],
    mode: u32,
    hidden: bool,
    security: Option<NmSection>,
) -> NmSettingsMap {
    let mut settings = NmSettingsMap::new();

    let mut conn = NmSection::new();
    conn.insert("type".into(), "802-11-wireless".to_variant());
    conn.insert("id".into(), ssid.to_variant());
    settings.insert("connection".into(), conn);

    let mut wifi = NmSection::new();
    wifi.insert("ssid".into(), ssid_bytes.to_vec().to_variant());
    wifi.insert("mode".into(), wireless_mode_name(mode).to_variant());
    if hidden {
        wifi.insert("hidden".into(), true.to_variant());
    }
    settings.insert("802-11-wireless".into(), wifi);

    if let Some(sec) = security {
        settings.insert("802-11-wireless-security".into(), sec);
    }

    settings
}

fn add_and_activate_new(
    bus: &dyn NmBus,
    ssid: &str,
    device_path: &str,
    specific_object: &str,
    settings: NmSettingsMap,
    timeout: Duration,
) -> Result<(), String> {
    let mut options: BTreeMap<String, glib::Variant> = BTreeMap::new();
    options.insert("persist".into(), "disk".to_variant());

    let start_res = bus
        .start_and_wait_activation(
            device_path,
            ActivationStart::AddAndActivate2 {
                settings,
                device_path: device_path.to_owned(),
                specific_object: specific_object.to_owned(),
                options,
            },
            timeout,
        )
        .map_err(|err| format_dbus_error(&err, ssid))?;

    match start_res.outcome {
        ActivationOutcome::Activated => Ok(()),
        outcome => {
            if matches!(outcome, ActivationOutcome::TimedOut) {
                deactivate_connection_best_effort(bus, &start_res.active_conn_path);
            }
            if let Some(conn_path) = start_res.created_conn_path.as_deref() {
                delete_connection_best_effort(bus, conn_path);
            }
            Err(format_activation_failure(ssid, &outcome))
        }
    }
}

fn connect_with_password_on(
    bus: &dyn NmBus,
    ssid: &str,
    saved_uuid: Option<&str>,
    password: &str,
    timings: ConnectTimings,
) -> Result<(), String> {
    validate_ssid(ssid)?;
    if password.is_empty() {
        return Err("Wi-Fi password cannot be empty.".into());
    }

    if let Some(uuid) = saved_uuid {
        return update_and_activate_saved(bus, ssid, uuid, password, timings);
    }

    check_wireless_enabled(bus, ssid)?;
    let devices =
        list_wifi_devices(bus).map_err(|err| format_dbus_error(&err, ssid))?;
    let _ = pick_usable_wifi_device(&devices, None)?;

    let ap = find_ap_with_optional_scan(bus, &devices, ssid.as_bytes(), timings.scan_timeout)
        .ok_or_else(|| {
            format!("Wi-Fi network \"{ssid}\" could not be found. Rescan and try again.")
        })?;
    let security = build_security_section(ssid, ap.security, Some(password))?;
    let settings = build_new_wifi_settings(ssid, &ap.ssid, ap.mode, false, security);
    add_and_activate_new(
        bus,
        ssid,
        &ap.device_path,
        &ap.ap_path,
        settings,
        timings.activation_timeout,
    )
}

fn connect_hidden_on(
    bus: &dyn NmBus,
    ssid: &str,
    password: Option<&str>,
    timings: ConnectTimings,
) -> Result<(), String> {
    validate_ssid(ssid)?;
    let password = password.filter(|pw| !pw.is_empty());

    check_wireless_enabled(bus, ssid)?;
    let devices = list_wifi_devices(bus).map_err(|err| format_dbus_error(&err, ssid))?;
    let fallback_device = pick_usable_wifi_device(&devices, None)?;

    let matched_ap =
        find_ap_with_optional_scan(bus, &devices, ssid.as_bytes(), timings.scan_timeout);

    let (device_path, specific_object, ssid_bytes, mode, security_mode) = match matched_ap {
        Some(ap) => (
            ap.device_path,
            ap.ap_path,
            ap.ssid,
            ap.mode,
            ap.security,
        ),
        None => (
            fallback_device.path.clone(),
            NM_NO_OBJECT.to_owned(),
            ssid.as_bytes().to_vec(),
            NM_802_11_MODE_INFRA,
            if password.is_some() {
                ApSecurity::WpaPsk
            } else {
                ApSecurity::Open
            },
        ),
    };

    let security = build_security_section(ssid, security_mode, password)?;
    let settings = build_new_wifi_settings(ssid, &ssid_bytes, mode, true, security);
    add_and_activate_new(
        bus,
        ssid,
        &device_path,
        &specific_object,
        settings,
        timings.activation_timeout,
    )
}

enum SavedSecretTarget {
    Psk,
    Wep { key_idx: u32 },
    LeapPassword,
    NewSecurity(ApSecurity),
}

fn is_secret_capable_section(name: &str, section: &NmSection) -> bool {
    matches!(
        name,
        "802-11-wireless-security"
            | "802-1x"
            | "vpn"
            | "macsec"
            | "wireguard"
            | "pppoe"
            | "gsm"
            | "cdma"
            | "adsl"
    ) || section.keys().any(|k| k.ends_with("-flags"))
}

fn is_no_secrets_error(err: &NmCallError) -> bool {
    matches!(
        err.dbus_name.as_deref(),
        Some(
            "org.freedesktop.NetworkManager.Settings.Connection.NoSecrets"
                | "org.freedesktop.NetworkManager.AgentManager.NoSecrets"
                | "org.freedesktop.NetworkManager.Settings.Connection.SettingNotFound"
                | "org.freedesktop.NetworkManager.Settings.Connection.PropertyNotSecret"
        )
    )
}

fn merge_connection_secrets(
    settings: &mut NmSettingsMap,
    secrets_map: NmSettingsMap,
) {
    for (sec_name, sec_values) in secrets_map {
        let target_section = settings.entry(sec_name).or_default();
        for (key, value) in sec_values {
            if key == "secrets"
                && let Some(mut incoming) = value.get::<BTreeMap<String, String>>()
                && let Some(mut existing) = target_section
                    .get("secrets")
                    .and_then(|v| v.get::<BTreeMap<String, String>>())
            {
                existing.append(&mut incoming);
                target_section.insert(key, existing.to_variant());
            } else {
                target_section.insert(key, value);
            }
        }
    }
}

fn read_connection_storage_in_memory(bus: &dyn NmBus, conn_path: &str) -> Result<bool, NmCallError> {
    if let Ok(flags) = get_dbus_prop_u32(bus, conn_path, NM_SETTINGS_CONN_IFACE, "Flags") {
        return Ok((flags
            & (NM_SETTINGS_CONNECTION_FLAG_UNSAVED
                | NM_SETTINGS_CONNECTION_FLAG_NM_GENERATED
                | NM_SETTINGS_CONNECTION_FLAG_VOLATILE))
            != 0);
    }
    get_dbus_prop_bool(bus, conn_path, NM_SETTINGS_CONN_IFACE, "Unsaved")
}

fn update_connection_settings(
    bus: &dyn NmBus,
    conn_path: &str,
    settings: NmSettingsMap,
    in_memory: bool,
) -> Result<(), NmCallError> {
    let update_flags = if in_memory {
        NM_SETTINGS_UPDATE2_FLAG_IN_MEMORY | NM_SETTINGS_UPDATE2_FLAG_BLOCK_AUTOCONNECT
    } else {
        NM_SETTINGS_UPDATE2_FLAG_TO_DISK | NM_SETTINGS_UPDATE2_FLAG_BLOCK_AUTOCONNECT
    };
    let args: BTreeMap<String, glib::Variant> = BTreeMap::new();
    let params = (settings.clone(), update_flags, args).to_variant();
    match bus.call(conn_path, NM_SETTINGS_CONN_IFACE, "Update2", Some(&params)) {
        Ok(_) => Ok(()),
        Err(err) if err.is_dbus_error("org.freedesktop.DBus.Error.UnknownMethod") => {
            let legacy_method = if in_memory { "UpdateUnsaved" } else { "Update" };
            let legacy_params = (settings,).to_variant();
            bus.call(conn_path, NM_SETTINGS_CONN_IFACE, legacy_method, Some(&legacy_params))
                .map(|_| ())
        }
        Err(err) => Err(err),
    }
}

fn update_and_activate_saved(
    bus: &dyn NmBus,
    ssid: &str,
    uuid: &str,
    password: &str,
    timings: ConnectTimings,
) -> Result<(), String> {
    check_wireless_enabled(bus, ssid)?;

    let uuid_params = (uuid,).to_variant();
    let conn_reply = bus
        .call(
            NM_SETTINGS_PATH,
            NM_SETTINGS_IFACE,
            "GetConnectionByUuid",
            Some(&uuid_params),
        )
        .map_err(|err| {
            if err.is_dbus_error("org.freedesktop.NetworkManager.Settings.InvalidConnection")
                || err.is_dbus_error("org.freedesktop.NetworkManager.Settings.InvalidUuid")
                || err.message.to_ascii_lowercase().contains("uuid")
            {
                format!("Saved Wi-Fi profile for \"{ssid}\" was not found.")
            } else {
                format_dbus_error(&err, ssid)
            }
        })?;
    let (conn_obj,) = conn_reply
        .get::<(glib::variant::ObjectPath,)>()
        .ok_or_else(|| "Unexpected NetworkManager reply for GetConnectionByUuid.".to_owned())?;
    let conn_path = conn_obj.as_str().to_owned();

    let settings_reply = bus
        .call(&conn_path, NM_SETTINGS_CONN_IFACE, "GetSettings", None)
        .map_err(|err| format_dbus_error(&err, ssid))?;
    let (mut settings,) = settings_reply
        .get::<(NmSettingsMap,)>()
        .ok_or_else(|| "Unexpected NetworkManager reply for GetSettings.".to_owned())?;

    let conn_type = settings
        .get("connection")
        .and_then(|c| c.get("type"))
        .and_then(|v| v.str());
    if conn_type != Some("802-11-wireless") {
        return Err("Selected saved profile is not a Wi-Fi connection.".into());
    }

    let profile_ssid_bytes = settings
        .get("802-11-wireless")
        .and_then(|w| w.get("ssid"))
        .and_then(|v| v.get::<Vec<u8>>())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| ssid.as_bytes().to_vec());

    let preferred_iface = settings
        .get("connection")
        .and_then(|c| c.get("interface-name"))
        .and_then(|v| v.str())
        .map(str::to_owned);

    let devices =
        list_wifi_devices(bus).map_err(|err| format_dbus_error(&err, ssid))?;

    let existing_key_mgmt = settings
        .get("802-11-wireless-security")
        .and_then(|sec| sec.get("key-mgmt"))
        .and_then(|v| v.str())
        .map(str::to_owned);

    let target = match existing_key_mgmt.as_deref() {
        Some("sae") | Some("wpa-psk") => SavedSecretTarget::Psk,
        Some("none") => {
            let key_idx = settings
                .get("802-11-wireless-security")
                .and_then(|sec| sec.get("wep-tx-keyidx"))
                .and_then(|v| v.get::<u32>())
                .unwrap_or(0);
            if key_idx > 3 {
                return Err("Saved WEP profile has an invalid key index.".into());
            }
            SavedSecretTarget::Wep { key_idx }
        }
        Some("ieee8021x") => {
            let auth_alg = settings
                .get("802-11-wireless-security")
                .and_then(|sec| sec.get("auth-alg"))
                .and_then(|v| v.str());
            if auth_alg == Some("leap") {
                SavedSecretTarget::LeapPassword
            } else {
                return Err(
                    "WPA-Enterprise (802.1X) profiles cannot change passwords from this prompt."
                        .into(),
                );
            }
        }
        Some("wpa-eap") | Some("wpa-eap-suite-b-192") => {
            return Err(
                "WPA-Enterprise (802.1X) profiles cannot change passwords from this prompt.".into(),
            );
        }
        Some("owe") => {
            return Err(format!(
                "Network \"{ssid}\" uses passwordless OWE encryption and does not use a password."
            ));
        }
        Some(other) => {
            return Err(format!("Unsupported Wi-Fi security mode \"{other}\"."));
        }
        None => {
            let live_ap =
                select_best_ap(list_access_points_for_ssid(bus, &devices, &profile_ssid_bytes));
            let inferred = match live_ap {
                Some(ap) => {
                    let _ = build_security_section(ssid, ap.security, Some(password))?;
                    ap.security
                }
                None => ApSecurity::WpaPsk,
            };
            SavedSecretTarget::NewSecurity(inferred)
        }
    };

    let device_path = if preferred_iface.is_some() {
        pick_usable_wifi_device(&devices, preferred_iface.as_deref())?.path.clone()
    } else if let Some(ap) =
        select_best_ap(list_access_points_for_ssid(bus, &devices, &profile_ssid_bytes))
    {
        ap.device_path
    } else {
        pick_usable_wifi_device(&devices, None)?.path.clone()
    };

    // Never default an unreadable storage preference to a persistent write.
    let in_memory = read_connection_storage_in_memory(bus, &conn_path)
        .map_err(|_| "Could not determine how NetworkManager stores this profile.")?;

    let secret_sections: Vec<String> = settings
        .iter()
        .filter(|(name, section)| is_secret_capable_section(name, section))
        .map(|(name, _)| name.clone())
        .collect();

    for section_name in secret_sections {
        let params = (section_name.as_str(),).to_variant();
        match bus.call(&conn_path, NM_SETTINGS_CONN_IFACE, "GetSecrets", Some(&params)) {
            Ok(reply) => {
                let (secrets_map,) = reply.get::<(NmSettingsMap,)>().ok_or(
                    "Could not read existing connection secrets to safely update the profile.",
                )?;
                merge_connection_secrets(&mut settings, secrets_map);
            }
            Err(err) if is_no_secrets_error(&err) => {}
            Err(err) => {
                if section_name == "802-11-wireless-security" {
                    return Err(format_dbus_error(&err, ssid));
                }
                return Err(
                    "Could not read existing connection secrets to safely update the profile."
                        .into(),
                );
            }
        }
    }

    match target {
        SavedSecretTarget::Psk => {
            let sec = settings
                .entry("802-11-wireless-security".into())
                .or_default();
            sec.insert("psk".into(), password.to_variant());
        }
        SavedSecretTarget::Wep { key_idx } => {
            let sec = settings
                .entry("802-11-wireless-security".into())
                .or_default();
            sec.insert(format!("wep-key{key_idx}"), password.to_variant());
            let has_valid_type = sec
                .get("wep-key-type")
                .and_then(|v| v.get::<u32>())
                .is_some_and(|t| t == NM_WEP_KEY_TYPE_KEY || t == NM_WEP_KEY_TYPE_PASSPHRASE);
            if !has_valid_type {
                sec.insert("wep-key-type".into(), infer_wep_key_type(password).to_variant());
            }
        }
        SavedSecretTarget::LeapPassword => {
            let sec = settings
                .entry("802-11-wireless-security".into())
                .or_default();
            sec.insert("leap-password".into(), password.to_variant());
        }
        SavedSecretTarget::NewSecurity(ap_sec) => {
            if let Some(new_sec) = build_security_section(ssid, ap_sec, Some(password))? {
                let sec = settings
                    .entry("802-11-wireless-security".into())
                    .or_default();
                for (k, v) in new_sec {
                    sec.insert(k, v);
                }
            }
        }
    }

    update_connection_settings(bus, &conn_path, settings, in_memory)
        .map_err(|err| format_dbus_error(&err, ssid))?;

    let start_res = bus
        .start_and_wait_activation(
            &device_path,
            ActivationStart::ActivateSaved {
                conn_path,
                device_path: device_path.clone(),
                specific_object: NM_NO_OBJECT.to_owned(),
            },
            timings.activation_timeout,
        )
        .map_err(|err| format_dbus_error(&err, ssid))?;

    match start_res.outcome {
        ActivationOutcome::Activated => Ok(()),
        outcome => {
            if matches!(outcome, ActivationOutcome::TimedOut) {
                deactivate_connection_best_effort(bus, &start_res.active_conn_path);
            }
            Err(format_activation_failure(ssid, &outcome))
        }
    }
}

fn deactivate_connection_best_effort(bus: &dyn NmBus, active_conn_path: &str) {
    if let Ok(obj) = object_path(active_conn_path) {
        let params = (obj,).to_variant();
        let _ = bus.call(NM_PATH, NM_IFACE, "DeactivateConnection", Some(&params));
    }
}

fn delete_connection_best_effort(bus: &dyn NmBus, conn_path: &str) {
    let _ = bus.call(conn_path, NM_SETTINGS_CONN_IFACE, "Delete", None);
}

fn format_activation_failure(ssid: &str, outcome: &ActivationOutcome) -> String {
    match outcome {
        ActivationOutcome::Activated => String::new(),
        ActivationOutcome::TimedOut => {
            format!("Timed out waiting to connect to \"{ssid}\".")
        }
        ActivationOutcome::DaemonDisconnected => {
            "NetworkManager stopped while connecting.".into()
        }
        ActivationOutcome::Failed {
            active_reason,
            device_reason,
            saw_need_auth,
        } => {
            if *active_reason == NM_ACTIVE_CONNECTION_STATE_REASON_USER_DISCONNECTED
                || *device_reason == Some(NM_DEVICE_STATE_REASON_USER_REQUESTED)
            {
                return format!("Connection to \"{ssid}\" was cancelled.");
            }
            if *device_reason == Some(NM_DEVICE_STATE_REASON_NEW_ACTIVATION) {
                return format!(
                    "Connection to \"{ssid}\" was superseded by another network connection."
                );
            }
            if *active_reason == NM_ACTIVE_CONNECTION_STATE_REASON_NO_SECRETS
                || *active_reason == NM_ACTIVE_CONNECTION_STATE_REASON_LOGIN_FAILED
                || *device_reason == Some(NM_DEVICE_STATE_REASON_NO_SECRETS)
                || (*saw_need_auth
                    && matches!(
                        *device_reason,
                        None | Some(NM_DEVICE_STATE_REASON_NONE)
                            | Some(NM_DEVICE_STATE_REASON_UNKNOWN)
                            | Some(NM_DEVICE_STATE_REASON_SUPPLICANT_DISCONNECT)
                            | Some(NM_DEVICE_STATE_REASON_SUPPLICANT_TIMEOUT)
                    ))
            {
                return format!(
                    "Authentication failed for \"{ssid}\". Check the Wi-Fi password and try again."
                );
            }
            match *device_reason {
                Some(NM_DEVICE_STATE_REASON_SSID_NOT_FOUND) => {
                    format!("Wi-Fi network \"{ssid}\" could not be found.")
                }
                Some(
                    NM_DEVICE_STATE_REASON_SUPPLICANT_DISCONNECT
                    | NM_DEVICE_STATE_REASON_SUPPLICANT_TIMEOUT,
                ) => format!(
                    "Wi-Fi authentication failed or timed out for \"{ssid}\". Check the password and security mode."
                ),
                Some(
                    NM_DEVICE_STATE_REASON_SUPPLICANT_CONFIG_FAILED
                    | NM_DEVICE_STATE_REASON_SUPPLICANT_FAILED
                    | NM_DEVICE_STATE_REASON_CONFIG_FAILED,
                ) => format!("Could not configure Wi-Fi security for \"{ssid}\"."),
                Some(
                    NM_DEVICE_STATE_REASON_IP_CONFIG_UNAVAILABLE
                    | NM_DEVICE_STATE_REASON_IP_CONFIG_EXPIRED
                    | NM_DEVICE_STATE_REASON_DHCP_START_FAILED
                    | NM_DEVICE_STATE_REASON_DHCP_ERROR
                    | NM_DEVICE_STATE_REASON_DHCP_FAILED,
                ) => format!("Connected to \"{ssid}\", but IP configuration failed."),
                Some(NM_DEVICE_STATE_REASON_IP_ADDRESS_DUPLICATE) => {
                    format!("IP address conflict while connecting to \"{ssid}\".")
                }
                Some(NM_DEVICE_STATE_REASON_FIRMWARE_MISSING) => {
                    "Wi-Fi adapter firmware is missing.".into()
                }
                Some(NM_DEVICE_STATE_REASON_CONNECTION_REMOVED) => {
                    format!("Wi-Fi profile for \"{ssid}\" was removed.")
                }
                Some(
                    NM_DEVICE_STATE_REASON_REMOVED
                    | NM_DEVICE_STATE_REASON_SLEEPING
                    | NM_DEVICE_STATE_REASON_NETWORKING_OFF,
                ) => format!("Wi-Fi connection to \"{ssid}\" was interrupted."),
                _ => match *active_reason {
                    NM_ACTIVE_CONNECTION_STATE_REASON_IP_CONFIG_INVALID => {
                        format!("Connected to \"{ssid}\", but IP configuration failed.")
                    }
                    NM_ACTIVE_CONNECTION_STATE_REASON_CONNECT_TIMEOUT => {
                        format!("Timed out waiting to connect to \"{ssid}\".")
                    }
                    NM_ACTIVE_CONNECTION_STATE_REASON_CONNECTION_REMOVED => {
                        format!("Wi-Fi profile for \"{ssid}\" was removed.")
                    }
                    NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_REMOVED => {
                        format!("Wi-Fi connection to \"{ssid}\" was interrupted.")
                    }
                    _ => format!("Could not connect to \"{ssid}\"."),
                },
            }
        }
    }
}

// The service may quote, truncate or escape credentials in an error. Only
// display locally written messages, including for unfamiliar D-Bus errors.
fn format_dbus_error(err: &NmCallError, ssid: &str) -> String {
    match err.dbus_name.as_deref() {
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner",
        ) => "NetworkManager is not running.".into(),
        Some(
            "org.freedesktop.DBus.Error.AccessDenied"
            | "org.freedesktop.NetworkManager.PermissionDenied"
            | "org.freedesktop.NetworkManager.Settings.PermissionDenied",
        ) => "Permission denied by NetworkManager.".into(),
        Some("org.freedesktop.DBus.Error.Timeout" | "org.freedesktop.DBus.Error.NoReply") => {
            "NetworkManager did not respond in time.".into()
        }
        Some("org.freedesktop.DBus.Error.Disconnected") => {
            "Disconnected from the system D-Bus.".into()
        }
        Some(
            "org.freedesktop.NetworkManager.Settings.InvalidUuid"
            | "org.freedesktop.NetworkManager.Settings.Connection.NotFound"
            | "org.freedesktop.NetworkManager.UnknownConnection",
        ) => format!("Saved Wi-Fi profile for \"{ssid}\" was not found."),
        Some("org.freedesktop.NetworkManager.Settings.ReadOnlyConnection") => {
            "This Wi-Fi profile is read-only and cannot be modified.".into()
        }
        Some("org.freedesktop.NetworkManager.ConnectionNotAvailable") => {
            format!("Wi-Fi network \"{ssid}\" is not currently available.")
        }
        Some("org.freedesktop.NetworkManager.Device.SpecificObjectNotFound") => {
            format!("Wi-Fi network \"{ssid}\" is no longer in range. Rescan and try again.")
        }
        Some("org.freedesktop.NetworkManager.Device.IncompatibleConnection") => {
            "This Wi-Fi profile is not compatible with the Wi-Fi adapter.".into()
        }
        Some("org.freedesktop.NetworkManager.AgentManager.UserCanceled") => {
            format!("Connection to \"{ssid}\" was cancelled.")
        }
        Some(
            "org.freedesktop.NetworkManager.Settings.InvalidProperty"
            | "org.freedesktop.NetworkManager.Settings.Connection.InvalidProperty"
            | "org.freedesktop.NetworkManager.Settings.InvalidConnection"
            | "org.freedesktop.NetworkManager.Device.InvalidConnection"
            | "org.freedesktop.NetworkManager.Settings.Connection.InvalidSetting"
            | "org.freedesktop.NetworkManager.Settings.Connection.MissingProperty"
            | "org.freedesktop.NetworkManager.Settings.Connection.MissingSetting",
        ) => {
            let lower = err.message.to_ascii_lowercase();
            if lower.contains("psk")
                || lower.contains("wep")
                || lower.contains("leap")
                || lower.contains("password")
                || lower.contains("secret")
                || lower.contains("802-11-wireless-security")
            {
                "The Wi-Fi password is not valid for this network's security mode.".into()
            } else {
                "NetworkManager rejected the Wi-Fi connection settings.".into()
            }
        }
        Some(
            "org.freedesktop.NetworkManager.Settings.Connection.NotAllowed"
            | "org.freedesktop.NetworkManager.Device.NotAllowed"
            | "org.freedesktop.NetworkManager.NotAllowed",
        ) => "NetworkManager does not allow modifying this connection.".into(),
        Some(
            "org.freedesktop.NetworkManager.UnknownDevice"
            | "org.freedesktop.NetworkManager.Device.NotActive",
        ) => "Wi-Fi adapter is not available.".into(),
        _ => "NetworkManager rejected the Wi-Fi connection request.".into(),
    }
}

fn run_nmcli(args: &[&str]) -> Result<String, String> {
    let output = Command::new("nmcli").args(args).output().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            "NetworkManager (nmcli) is not installed.".to_string()
        } else {
            format!("Could not run nmcli: {err}")
        }
    })?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("NetworkManager request failed.");
        Err(clean_nmcli_error(detail))
    }
}

fn clean_nmcli_error(raw: &str) -> String {
    raw.strip_prefix("Error: ").unwrap_or(raw).trim().to_owned()
}

/// Splits an `nmcli -t` colon-delimited line while respecting `\:` and `\\` escapes.
pub fn split_nmcli_terse(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ':' {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    if escaped {
        current.push('\\');
    }
    fields.push(current);
    fields
}

fn parse_wifi_device(output: &str) -> (Option<String>, Option<String>) {
    let mut found_device = None;
    let mut active_conn = None;
    for line in output.lines() {
        let fields = split_nmcli_terse(line);
        if fields.len() < 4 || fields[1] != "wifi" {
            continue;
        }
        let dev = fields[0].trim();
        if dev.is_empty() {
            continue;
        }
        let state = fields[2].trim();
        let conn = fields[3].trim();
        if state == "connected" && !conn.is_empty() && conn != "--" {
            return (Some(dev.to_owned()), Some(conn.to_owned()));
        }
        if found_device.is_none() {
            found_device = Some(dev.to_owned());
            if !conn.is_empty() && conn != "--" {
                active_conn = Some(conn.to_owned());
            }
        }
    }
    (found_device, active_conn)
}

fn parse_saved_connections(output: &str) -> Vec<SavedNetwork> {
    let mut saved = Vec::new();
    for line in output.lines() {
        let fields = split_nmcli_terse(line);
        if fields.len() < 5 || fields[2] != "802-11-wireless" {
            continue;
        }
        let name = fields[0].trim();
        let uuid = fields[1].trim();
        if name.is_empty() || uuid.is_empty() {
            continue;
        }
        saved.push(SavedNetwork {
            name: name.to_owned(),
            uuid: uuid.to_owned(),
            autoconnect: fields[3].eq_ignore_ascii_case("yes"),
            active: fields[4].eq_ignore_ascii_case("yes"),
        });
    }
    saved.sort_by_cached_key(|s| (!s.active, s.name.to_lowercase(), s.uuid.clone()));
    saved
}

fn parse_wifi_list(output: &str, saved: &[SavedNetwork]) -> Vec<WifiNetwork> {
    let saved_by_name: HashMap<&str, &SavedNetwork> =
        saved.iter().map(|s| (s.name.as_str(), s)).collect();
    let mut dedup: HashMap<String, WifiNetwork> = HashMap::new();

    for line in output.lines() {
        let fields = split_nmcli_terse(line);
        if fields.len() < 6 {
            continue;
        }
        let ssid = fields[1].trim();
        if ssid.is_empty() {
            continue;
        }
        let active = fields[0].eq_ignore_ascii_case("yes");
        let signal = fields[2].trim().parse::<u8>().unwrap_or(0).min(100);
        let security = fields[3].trim().to_owned();
        let freq = fields[4].trim().to_owned();
        let bssid = fields[5].trim().to_owned();
        let matched = saved_by_name.get(ssid).copied();

        let candidate = WifiNetwork {
            ssid: ssid.to_owned(),
            bssid,
            signal,
            security,
            freq,
            active,
            saved_uuid: matched.map(|s| s.uuid.clone()),
            saved_name: matched.map(|s| s.name.clone()),
            autoconnect: matched.is_some_and(|s| s.autoconnect),
        };

        match dedup.get_mut(ssid) {
            Some(existing) => {
                let replace = (candidate.active && !existing.active)
                    || (candidate.active == existing.active && candidate.signal > existing.signal);
                if replace {
                    *existing = candidate;
                }
            }
            None => {
                dedup.insert(ssid.to_owned(), candidate);
            }
        }
    }

    let mut networks: Vec<_> = dedup.into_values().collect();
    networks.sort_by_cached_key(|n| {
        (
            !n.active,
            !n.is_saved(),
            std::cmp::Reverse(n.signal),
            n.ssid.to_lowercase(),
        )
    });
    networks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_nmcli_terse_fields_with_escaped_colons_and_backslashes() {
        assert_eq!(
            split_nmcli_terse(r"yes:My\:Home\\Net:88:WPA2:5180 MHz:AA\:BB\:CC\:DD\:EE\:FF"),
            vec![
                "yes",
                r"My:Home\Net",
                "88",
                "WPA2",
                "5180 MHz",
                "AA:BB:CC:DD:EE:FF"
            ]
        );
        assert_eq!(split_nmcli_terse("no::40::2412 MHz:"), vec!["no", "", "40", "", "2412 MHz", ""]);
    }

    #[test]
    fn parses_deduplicates_and_ranks_wifi_networks() {
        let saved_raw = "\
HomeNet:uuid-home:802-11-wireless:yes:no
Cafe:uuid-cafe:802-11-wireless:no:yes
Wired:uuid-eth:802-3-ethernet:yes:yes
";
        let saved = parse_saved_connections(saved_raw);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].name, "Cafe");
        assert!(saved[0].active);
        assert_eq!(saved[1].name, "HomeNet");
        assert!(saved[1].autoconnect);

        let list_raw = r"no:HomeNet:52:WPA2:2437 MHz:11\:22\:33\:44\:55\:66
no:HomeNet:84:WPA2:5180 MHz:11\:22\:33\:44\:55\:67
no::99:WPA2:5200 MHz:AA\:BB\:CC\:DD\:EE\:FF
yes:Cafe:60:--:2412 MHz:22\:33\:44\:55\:66\:77
no:Neighbor:95:WPA2 WPA3:5500 MHz:33\:44\:55\:66\:77\:88
";
        let networks = parse_wifi_list(list_raw, &saved);
        assert_eq!(networks.len(), 3);
        // Active first, then saved, then unsaved by signal.
        assert_eq!(networks[0].ssid, "Cafe");
        assert!(networks[0].active);
        assert!(!networks[0].is_secured());

        assert_eq!(networks[1].ssid, "HomeNet");
        assert_eq!(networks[1].signal, 84);
        assert_eq!(networks[1].band_label(), Some("5 GHz"));
        assert_eq!(networks[1].saved_uuid.as_deref(), Some("uuid-home"));

        assert_eq!(networks[2].ssid, "Neighbor");
        assert!(networks[2].is_secured());
        assert!(!networks[2].is_saved());
    }

    #[test]
    fn parses_wifi_device_status() {
        let out = "\
enp3s0:ethernet:disconnected:--
wlan0:wifi:connected:HomeNet
lo:loopback:connected:lo
";
        assert_eq!(
            parse_wifi_device(out),
            (Some("wlan0".into()), Some("HomeNet".into()))
        );
    }

    #[test]
    fn builds_root_settings_and_network_submenu_items() {
        let state = WifiState {
            adapter_available: true,
            enabled: true,
            device_name: Some("wlan0".into()),
            active_connection: Some("HomeNet".into()),
            networks: vec![
                WifiNetwork {
                    ssid: "HomeNet".into(),
                    bssid: "AA:BB:CC:DD:EE:FF".into(),
                    signal: 90,
                    security: "WPA2".into(),
                    freq: "5180 MHz".into(),
                    active: true,
                    saved_uuid: Some("uuid-1".into()),
                    saved_name: Some("HomeNet".into()),
                    autoconnect: true,
                },
                WifiNetwork {
                    ssid: "Guest".into(),
                    bssid: "11:22:33:44:55:66".into(),
                    signal: 65,
                    security: "".into(),
                    freq: "2412 MHz".into(),
                    active: false,
                    saved_uuid: None,
                    saved_name: None,
                    autoconnect: false,
                },
            ],
            saved: vec![SavedNetwork {
                name: "HomeNet".into(),
                uuid: "uuid-1".into(),
                autoconnect: true,
                active: true,
            }],
        };

        let root = build_items(&state, &WifiView::Root);
        let labels: Vec<_> = root.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["Rescan", "Settings", "HomeNet", "Guest"]);
        assert!(root[2].active);
        assert!(matches!(root[2].action, WifiAction::OpenView(WifiView::Network { .. })));
        assert!(matches!(root[3].action, WifiAction::Connect(_)));

        let settings = build_items(&state, &WifiView::Settings);
        let setting_labels: Vec<_> = settings.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            setting_labels,
            ["Wi-Fi: On", "Rescan Networks", "Hidden Network…", "Disconnect", "Saved Networks"]
        );

        let net_sub = build_items(
            &state,
            &WifiView::Network {
                ssid: "HomeNet".into(),
                saved_uuid: Some("uuid-1".into()),
                saved_name: Some("HomeNet".into()),
            },
        );
        let sub_labels: Vec<_> = net_sub.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            sub_labels,
            ["Disconnect", "Change Password…", "Auto-Connect: On", "Forget Network"]
        );
    }

    use std::collections::{HashSet, VecDeque};

    #[derive(Clone, Debug)]
    struct SimDevice {
        path: String,
        interface: String,
        dev_type: u32,
        state: u32,
        managed: bool,
        last_scan: i64,
        aps: Vec<String>,
    }

    #[derive(Clone, Debug)]
    struct SimAp {
        path: String,
        ssid: Vec<u8>,
        flags: u32,
        wpa_flags: u32,
        rsn_flags: u32,
        mode: u32,
        strength: u8,
        revealed_by_scan: bool,
    }

    #[derive(Clone, Debug)]
    struct SimProfile {
        path: String,
        uuid: String,
        settings: NmSettingsMap,
        secrets: NmSettingsMap,
        flags: u32,
        get_secrets_errors: HashMap<String, NmCallError>,
    }

    #[derive(Clone, Debug)]
    enum SimEvent {
        DeviceState(u32, u32, u32),
        ActiveState(u32, u32),
        MissingActive { dev_state: u32, dev_reason: u32 },
        TimedOut,
        DaemonDisconnected,
    }

    #[derive(Clone, Debug)]
    struct RecordedAddAndActivate {
        device_path: String,
        specific_object: String,
        settings: NmSettingsMap,
        options: BTreeMap<String, glib::Variant>,
        created_path: String,
        active_path: String,
    }

    #[derive(Clone, Debug)]
    struct RecordedUpdate {
        conn_path: String,
        method: String,
        settings: NmSettingsMap,
        flags: Option<u32>,
    }

    #[derive(Default)]
    struct FakeNmState {
        wireless_enabled: bool,
        devices: Vec<SimDevice>,
        aps: HashMap<String, SimAp>,
        profiles: HashMap<String, SimProfile>,
        next_conn_id: u32,
        next_active_id: u32,
        activation_scripts: VecDeque<Vec<SimEvent>>,
        add_activate_error: Option<NmCallError>,
        update2_error: Option<NmCallError>,
        update2_unknown_method: bool,
        activate_error: Option<NmCallError>,
        recorded_adds: Vec<RecordedAddAndActivate>,
        recorded_updates: Vec<RecordedUpdate>,
        recorded_activates: Vec<(String, String, String)>,
        recorded_deactivates: Vec<String>,
        deleted_connections: Vec<String>,
        requested_scans: Vec<(String, Vec<Vec<u8>>)>,
    }

    struct FakeNmBus {
        state: Mutex<FakeNmState>,
    }

    impl FakeNmBus {
        fn new() -> Self {
            Self {
                state: Mutex::new(FakeNmState {
                    wireless_enabled: true,
                    next_conn_id: 100,
                    next_active_id: 200,
                    ..Default::default()
                }),
            }
        }

        fn with_default_wifi_device(self) -> Self {
            self.add_device(SimDevice {
                path: "/org/freedesktop/NetworkManager/Devices/2".into(),
                interface: "wlan0".into(),
                dev_type: NM_DEVICE_TYPE_WIFI,
                state: NM_DEVICE_STATE_DISCONNECTED,
                managed: true,
                last_scan: 10,
                aps: Vec::new(),
            });
            self
        }

        fn add_device(&self, dev: SimDevice) {
            self.state.lock().unwrap().devices.push(dev);
        }

        fn add_ap(&self, device_path: &str, ap: SimAp) {
            let mut st = self.state.lock().unwrap();
            let ap_path = ap.path.clone();
            st.aps.insert(ap_path.clone(), ap);
            if let Some(dev) = st.devices.iter_mut().find(|d| d.path == device_path) {
                dev.aps.push(ap_path);
            }
        }

        fn add_profile(&self, profile: SimProfile) {
            let mut st = self.state.lock().unwrap();
            st.profiles.insert(profile.path.clone(), profile);
        }

        fn push_script(&self, events: Vec<SimEvent>) {
            self.state.lock().unwrap().activation_scripts.push_back(events);
        }

        fn push_success(&self) {
            self.push_script(vec![
                SimEvent::DeviceState(
                    NM_DEVICE_STATE_PREPARE,
                    NM_DEVICE_STATE_DISCONNECTED,
                    NM_DEVICE_STATE_REASON_NONE,
                ),
                SimEvent::DeviceState(
                    NM_DEVICE_STATE_CONFIG,
                    NM_DEVICE_STATE_PREPARE,
                    NM_DEVICE_STATE_REASON_NONE,
                ),
                SimEvent::DeviceState(
                    NM_DEVICE_STATE_ACTIVATED,
                    NM_DEVICE_STATE_CONFIG,
                    NM_DEVICE_STATE_REASON_NONE,
                ),
                SimEvent::ActiveState(
                    NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                    NM_ACTIVE_CONNECTION_STATE_REASON_NONE,
                ),
            ]);
        }

        fn fast_timings() -> ConnectTimings {
            ConnectTimings {
                activation_timeout: Duration::from_millis(200),
                scan_timeout: Duration::from_millis(50),
            }
        }
    }

    fn strip_secrets_from_settings(settings: &NmSettingsMap) -> (NmSettingsMap, NmSettingsMap) {
        let mut clean = settings.clone();
        let mut secrets = NmSettingsMap::new();
        if let Some(sec) = clean.get_mut("802-11-wireless-security") {
            let mut sec_secrets = NmSection::new();
            for key in ["psk", "wep-key0", "wep-key1", "wep-key2", "wep-key3", "leap-password"] {
                if let Some(val) = sec.remove(key) {
                    sec_secrets.insert(key.into(), val);
                }
            }
            if !sec_secrets.is_empty() {
                secrets.insert("802-11-wireless-security".into(), sec_secrets);
            }
        }
        if let Some(macsec) = clean.get_mut("macsec")
            && let Some(val) = macsec.remove("mka-cak")
        {
            let mut m = NmSection::new();
            m.insert("mka-cak".into(), val);
            secrets.insert("macsec".into(), m);
        }
        (clean, secrets)
    }

    impl NmBus for FakeNmBus {
        fn call(
            &self,
            object_path: &str,
            interface: &str,
            method: &str,
            params: Option<&glib::Variant>,
        ) -> Result<glib::Variant, NmCallError> {
            let mut st = self.state.lock().unwrap();
            match (object_path, interface, method) {
                (NM_PATH, DBUS_PROPS_IFACE, "Get") => {
                    let (iface, prop) = params
                        .and_then(|v| v.get::<(String, String)>())
                        .expect("Properties.Get expects (ss)");
                    assert_eq!(iface, NM_IFACE);
                    assert_eq!(prop, "WirelessEnabled");
                    Ok((st.wireless_enabled.to_variant(),).to_variant())
                }
                (NM_PATH, NM_IFACE, "GetDevices") => {
                    assert!(params.is_none());
                    let paths: Vec<glib::variant::ObjectPath> = st
                        .devices
                        .iter()
                        .map(|d| glib::variant::ObjectPath::try_from(d.path.as_str()).unwrap())
                        .collect();
                    Ok((paths,).to_variant())
                }
                (NM_PATH, NM_IFACE, "AddAndActivateConnection2") => {
                    let p = params.expect("AddAndActivateConnection2 requires params");
                    assert_eq!(p.type_().as_str(), "(a{sa{sv}}ooa{sv})");
                    if let Some(err) = st.add_activate_error.take() {
                        return Err(err);
                    }
                    let (settings, dev_obj, spec_obj, options) = p
                        .get::<(
                            NmSettingsMap,
                            glib::variant::ObjectPath,
                            glib::variant::ObjectPath,
                            BTreeMap<String, glib::Variant>,
                        )>()
                        .unwrap();
                    st.next_conn_id += 1;
                    st.next_active_id += 1;
                    let created_path =
                        format!("/org/freedesktop/NetworkManager/Settings/{}", st.next_conn_id);
                    let active_path = format!(
                        "/org/freedesktop/NetworkManager/ActiveConnection/{}",
                        st.next_active_id
                    );
                    let uuid = format!("uuid-new-{}", st.next_conn_id);
                    let (clean, secrets) = strip_secrets_from_settings(&settings);
                    st.profiles.insert(
                        created_path.clone(),
                        SimProfile {
                            path: created_path.clone(),
                            uuid,
                            settings: clean,
                            secrets,
                            flags: 0,
                            get_secrets_errors: HashMap::new(),
                        },
                    );
                    st.recorded_adds.push(RecordedAddAndActivate {
                        device_path: dev_obj.as_str().to_owned(),
                        specific_object: spec_obj.as_str().to_owned(),
                        settings,
                        options,
                        created_path: created_path.clone(),
                        active_path: active_path.clone(),
                    });
                    let empty_res: BTreeMap<String, glib::Variant> = BTreeMap::new();
                    Ok((
                        glib::variant::ObjectPath::try_from(created_path).unwrap(),
                        glib::variant::ObjectPath::try_from(active_path).unwrap(),
                        empty_res,
                    )
                        .to_variant())
                }
                (NM_PATH, NM_IFACE, "ActivateConnection") => {
                    let p = params.expect("ActivateConnection requires params");
                    assert_eq!(p.type_().as_str(), "(ooo)");
                    if let Some(err) = st.activate_error.take() {
                        return Err(err);
                    }
                    let (conn_obj, dev_obj, spec_obj) = p
                        .get::<(
                            glib::variant::ObjectPath,
                            glib::variant::ObjectPath,
                            glib::variant::ObjectPath,
                        )>()
                        .unwrap();
                    st.next_active_id += 1;
                    let active_path = format!(
                        "/org/freedesktop/NetworkManager/ActiveConnection/{}",
                        st.next_active_id
                    );
                    st.recorded_activates.push((
                        conn_obj.as_str().to_owned(),
                        dev_obj.as_str().to_owned(),
                        spec_obj.as_str().to_owned(),
                    ));
                    Ok((glib::variant::ObjectPath::try_from(active_path).unwrap(),).to_variant())
                }
                (NM_PATH, NM_IFACE, "DeactivateConnection") => {
                    let p = params.expect("DeactivateConnection requires params");
                    assert_eq!(p.type_().as_str(), "(o)");
                    let (active_obj,) = p.get::<(glib::variant::ObjectPath,)>().unwrap();
                    st.recorded_deactivates
                        .push(active_obj.as_str().to_owned());
                    Ok(().to_variant())
                }
                (NM_SETTINGS_PATH, NM_SETTINGS_IFACE, "GetConnectionByUuid") => {
                    let p = params.expect("GetConnectionByUuid requires params");
                    assert_eq!(p.type_().as_str(), "(s)");
                    let (uuid,) = p.get::<(String,)>().unwrap();
                    if let Some(profile) = st.profiles.values().find(|pr| pr.uuid == uuid) {
                        Ok((glib::variant::ObjectPath::try_from(profile.path.as_str()).unwrap(),)
                            .to_variant())
                    } else {
                        Err(NmCallError {
                            dbus_name: Some(
                                "org.freedesktop.NetworkManager.Settings.InvalidConnection".into(),
                            ),
                            message: "No connection with the UUID was found.".into(),
                        })
                    }
                }
                (path, DBUS_PROPS_IFACE, "GetAll") => {
                    let (iface,) = params
                        .and_then(|v| v.get::<(String,)>())
                        .expect("GetAll expects (s)");
                    if iface == NM_DEVICE_IFACE {
                        let dev = st
                            .devices
                            .iter()
                            .find(|d| d.path == path)
                            .ok_or_else(|| NmCallError::local("unknown device"))?;
                        let mut m: BTreeMap<String, glib::Variant> = BTreeMap::new();
                        m.insert("DeviceType".into(), dev.dev_type.to_variant());
                        m.insert("Interface".into(), dev.interface.to_variant());
                        m.insert("State".into(), dev.state.to_variant());
                        m.insert("Managed".into(), dev.managed.to_variant());
                        Ok((m,).to_variant())
                    } else if iface == NM_AP_IFACE {
                        let ap = st
                            .aps
                            .get(path)
                            .ok_or_else(|| NmCallError::local("unknown AP"))?;
                        let mut m: BTreeMap<String, glib::Variant> = BTreeMap::new();
                        m.insert("Ssid".into(), ap.ssid.to_variant());
                        m.insert("Flags".into(), ap.flags.to_variant());
                        m.insert("WpaFlags".into(), ap.wpa_flags.to_variant());
                        m.insert("RsnFlags".into(), ap.rsn_flags.to_variant());
                        m.insert("Mode".into(), ap.mode.to_variant());
                        m.insert("Strength".into(), ap.strength.to_variant());
                        Ok((m,).to_variant())
                    } else {
                        Err(NmCallError::local("unexpected GetAll interface"))
                    }
                }
                (path, DBUS_PROPS_IFACE, "Get") => {
                    let (iface, prop) = params
                        .and_then(|v| v.get::<(String, String)>())
                        .expect("Get expects (ss)");
                    if iface == NM_DEVICE_WIRELESS_IFACE && prop == "LastScan" {
                        let dev = st
                            .devices
                            .iter()
                            .find(|d| d.path == path)
                            .ok_or_else(|| NmCallError::local("unknown device"))?;
                        Ok((dev.last_scan.to_variant(),).to_variant())
                    } else if iface == NM_SETTINGS_CONN_IFACE && prop == "Flags" {
                        let pr = st
                            .profiles
                            .get(path)
                            .ok_or_else(|| NmCallError::local("unknown connection"))?;
                        Ok((pr.flags.to_variant(),).to_variant())
                    } else if iface == NM_SETTINGS_CONN_IFACE && prop == "Unsaved" {
                        let pr = st
                            .profiles
                            .get(path)
                            .ok_or_else(|| NmCallError::local("unknown connection"))?;
                        let unsaved = (pr.flags & NM_SETTINGS_CONNECTION_FLAG_UNSAVED) != 0;
                        Ok((unsaved.to_variant(),).to_variant())
                    } else {
                        Err(NmCallError::local("unexpected property Get"))
                    }
                }
                (path, NM_DEVICE_WIRELESS_IFACE, "GetAllAccessPoints") => {
                    let dev = st
                        .devices
                        .iter()
                        .find(|d| d.path == path)
                        .ok_or_else(|| NmCallError::local("unknown device"))?;
                    let paths: Vec<glib::variant::ObjectPath> = dev
                        .aps
                        .iter()
                        .filter(|ap_path| {
                            st.aps.get(*ap_path).is_some_and(|ap| !ap.revealed_by_scan)
                        })
                        .map(|p| glib::variant::ObjectPath::try_from(p.as_str()).unwrap())
                        .collect();
                    Ok((paths,).to_variant())
                }
                (path, NM_DEVICE_WIRELESS_IFACE, "RequestScan") => {
                    let p = params.expect("RequestScan requires params");
                    assert_eq!(p.type_().as_str(), "(a{sv})");
                    let (opts,) = p.get::<(BTreeMap<String, glib::Variant>,)>().unwrap();
                    let ssids = opts
                        .get("ssids")
                        .and_then(|v| v.get::<Vec<Vec<u8>>>())
                        .unwrap_or_default();
                    let requested_set: HashSet<Vec<u8>> = ssids.iter().cloned().collect();
                    st.requested_scans.push((path.to_owned(), ssids));
                    if let Some(dev) = st.devices.iter_mut().find(|d| d.path == path) {
                        dev.last_scan += 1;
                    }
                    for ap in st.aps.values_mut() {
                        if ap.revealed_by_scan && requested_set.contains(&ap.ssid) {
                            ap.revealed_by_scan = false;
                        }
                    }
                    Ok(().to_variant())
                }
                (path, NM_SETTINGS_CONN_IFACE, "GetSettings") => {
                    let pr = st
                        .profiles
                        .get(path)
                        .ok_or_else(|| NmCallError::local("unknown connection"))?;
                    Ok((pr.settings.clone(),).to_variant())
                }
                (path, NM_SETTINGS_CONN_IFACE, "GetSecrets") => {
                    let p = params.expect("GetSecrets requires params");
                    assert_eq!(p.type_().as_str(), "(s)");
                    let (sec_name,) = p.get::<(String,)>().unwrap();
                    let pr = st
                        .profiles
                        .get(path)
                        .ok_or_else(|| NmCallError::local("unknown connection"))?;
                    if let Some(err) = pr.get_secrets_errors.get(&sec_name) {
                        return Err(err.clone());
                    }
                    if let Some(sec_map) = pr.secrets.get(&sec_name) {
                        let mut out = NmSettingsMap::new();
                        out.insert(sec_name, sec_map.clone());
                        Ok((out,).to_variant())
                    } else {
                        Err(NmCallError {
                            dbus_name: Some(
                                "org.freedesktop.NetworkManager.Settings.Connection.NoSecrets"
                                    .into(),
                            ),
                            message: "No secrets were available.".into(),
                        })
                    }
                }
                (path, NM_SETTINGS_CONN_IFACE, "Update2") => {
                    let p = params.expect("Update2 requires params");
                    assert_eq!(p.type_().as_str(), "(a{sa{sv}}ua{sv})");
                    if st.update2_unknown_method {
                        return Err(NmCallError {
                            dbus_name: Some("org.freedesktop.DBus.Error.UnknownMethod".into()),
                            message: "No such method 'Update2'".into(),
                        });
                    }
                    if let Some(err) = st.update2_error.take() {
                        return Err(err);
                    }
                    let (settings, flags, _args) = p
                        .get::<(NmSettingsMap, u32, BTreeMap<String, glib::Variant>)>()
                        .unwrap();
                    let (clean, secrets) = strip_secrets_from_settings(&settings);
                    if let Some(pr) = st.profiles.get_mut(path) {
                        pr.settings = clean;
                        pr.secrets = secrets;
                    }
                    st.recorded_updates.push(RecordedUpdate {
                        conn_path: path.to_owned(),
                        method: "Update2".into(),
                        settings,
                        flags: Some(flags),
                    });
                    let empty: BTreeMap<String, glib::Variant> = BTreeMap::new();
                    Ok((empty,).to_variant())
                }
                (path, NM_SETTINGS_CONN_IFACE, method @ ("Update" | "UpdateUnsaved")) => {
                    let p = params.expect("Update requires params");
                    assert_eq!(p.type_().as_str(), "(a{sa{sv}})");
                    let (settings,) = p.get::<(NmSettingsMap,)>().unwrap();
                    let (clean, secrets) = strip_secrets_from_settings(&settings);
                    if let Some(pr) = st.profiles.get_mut(path) {
                        pr.settings = clean;
                        pr.secrets = secrets;
                    }
                    st.recorded_updates.push(RecordedUpdate {
                        conn_path: path.to_owned(),
                        method: method.to_owned(),
                        settings,
                        flags: None,
                    });
                    Ok(().to_variant())
                }
                (path, NM_SETTINGS_CONN_IFACE, "Delete") => {
                    st.profiles.remove(path);
                    st.deleted_connections.push(path.to_owned());
                    Ok(().to_variant())
                }
                _ => Err(NmCallError::local(format!(
                    "unexpected fake D-Bus call: {object_path} {interface}.{method}"
                ))),
            }
        }

        fn start_and_wait_activation(
            &self,
            _device_path: &str,
            start: ActivationStart,
            _timeout: Duration,
        ) -> Result<ActivationStartOutcome, NmCallError> {
            let (created_conn_path, active_conn_path) = invoke_activation_start(self, start)?;
            let script = self
                .state
                .lock()
                .unwrap()
                .activation_scripts
                .pop_front()
                .unwrap_or_else(|| {
                    vec![SimEvent::ActiveState(
                        NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                        NM_ACTIVE_CONNECTION_STATE_REASON_NONE,
                    )]
                });
            let mut tracker = ActivationTracker::default();
            for event in script {
                match event {
                    SimEvent::DeviceState(new_s, old_s, reason) => {
                        tracker.on_device_state_changed(new_s, old_s, reason);
                    }
                    SimEvent::ActiveState(state, reason) => {
                        tracker.on_active_state_changed(state, reason);
                    }
                    SimEvent::MissingActive {
                        dev_state,
                        dev_reason,
                    } => {
                        tracker.finish_missing_active_connection(dev_state, dev_reason);
                    }
                    SimEvent::TimedOut => tracker.on_timed_out(),
                    SimEvent::DaemonDisconnected => tracker.on_daemon_disconnected(),
                }
            }
            let outcome = tracker.outcome.unwrap_or(ActivationOutcome::TimedOut);
            Ok(ActivationStartOutcome {
                created_conn_path,
                active_conn_path,
                outcome,
            })
        }

        fn wait_for_scan(
            &self,
            _device_path: &str,
            _previous_last_scan: i64,
            _timeout: Duration,
        ) -> Result<(), NmCallError> {
            Ok(())
        }
    }

    #[test]
    fn gvariant_settings_map_round_trips_complex_nm_types() {
        let mut settings = NmSettingsMap::new();
        let mut conn = NmSection::new();
        conn.insert("id".into(), "Office".to_variant());
        conn.insert("uuid".into(), "uuid-office".to_variant());
        conn.insert("type".into(), "802-11-wireless".to_variant());
        conn.insert("autoconnect".into(), false.to_variant());
        conn.insert("timestamp".into(), 1_700_000_000u64.to_variant());
        conn.insert("permissions".into(), vec!["user:andrej:".to_owned()].to_variant());
        settings.insert("connection".into(), conn);

        let mut wifi = NmSection::new();
        wifi.insert("ssid".into(), b"Office-5G".to_vec().to_variant());
        wifi.insert("hidden".into(), true.to_variant());
        settings.insert("802-11-wireless".into(), wifi);

        let mut ipv4 = NmSection::new();
        ipv4.insert("method".into(), "manual".to_variant());
        ipv4.insert("dns".into(), vec![0x0101_0101u32, 0x0808_0808u32].to_variant());
        let mut addr = BTreeMap::<String, glib::Variant>::new();
        addr.insert("address".into(), "192.168.10.25".to_variant());
        addr.insert("prefix".into(), 24u32.to_variant());
        ipv4.insert("address-data".into(), vec![addr].to_variant());
        settings.insert("ipv4".into(), ipv4);

        let encoded = (settings.clone(),).to_variant();
        assert_eq!(encoded.type_().as_str(), "(a{sa{sv}})");
        let (decoded,) = encoded.get::<(NmSettingsMap,)>().unwrap();
        assert_eq!(
            decoded["connection"]["permissions"].get::<Vec<String>>().unwrap(),
            vec!["user:andrej:"]
        );
        assert_eq!(
            decoded["802-11-wireless"]["ssid"].get::<Vec<u8>>().unwrap(),
            b"Office-5G"
        );
        assert_eq!(
            decoded["ipv4"]["dns"].get::<Vec<u32>>().unwrap(),
            vec![0x0101_0101u32, 0x0808_0808u32]
        );
        let addrs = decoded["ipv4"]["address-data"]
            .get::<Vec<BTreeMap<String, glib::Variant>>>()
            .unwrap();
        assert_eq!(addrs[0]["address"].str(), Some("192.168.10.25"));
        assert_eq!(addrs[0]["prefix"].get::<u32>(), Some(24));
    }

    #[test]
    fn connects_new_wpa2_psk_network_over_dbus_without_nmcli() {
        let dummy_pw = "Dummy-WPA2-Passphrase!123";
        let bus = FakeNmBus::new().with_default_wifi_device();
        bus.add_ap(
            "/org/freedesktop/NetworkManager/Devices/2",
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/10".into(),
                ssid: b"HomeNet".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_PSK,
                mode: NM_802_11_MODE_INFRA,
                strength: 82,
                revealed_by_scan: false,
            },
        );
        bus.push_success();

        connect_with_password_on(&bus, "HomeNet", None, dummy_pw, FakeNmBus::fast_timings())
            .expect("WPA2 connection should succeed");

        let st = bus.state.lock().unwrap();
        assert_eq!(st.recorded_adds.len(), 1);
        let add = &st.recorded_adds[0];
        assert_eq!(add.device_path, "/org/freedesktop/NetworkManager/Devices/2");
        assert_eq!(
            add.specific_object,
            "/org/freedesktop/NetworkManager/AccessPoint/10"
        );
        assert_eq!(add.options.get("persist").and_then(|v| v.str()), Some("disk"));
        assert_eq!(
            add.settings["connection"]["type"].str(),
            Some("802-11-wireless")
        );
        assert_eq!(add.settings["connection"]["id"].str(), Some("HomeNet"));
        assert_eq!(
            add.settings["802-11-wireless"]["ssid"].get::<Vec<u8>>().unwrap(),
            b"HomeNet"
        );
        assert_eq!(
            add.settings["802-11-wireless"]["mode"].str(),
            Some("infrastructure")
        );
        assert!(!add.settings["802-11-wireless"].contains_key("hidden"));
        assert_eq!(
            add.settings["802-11-wireless-security"]["key-mgmt"].str(),
            Some("wpa-psk")
        );
        assert_eq!(
            add.settings["802-11-wireless-security"]["psk"].str(),
            Some(dummy_pw)
        );
        assert!(st.deleted_connections.is_empty());
    }

    #[test]
    fn connects_new_wpa3_sae_and_transition_mode_without_weakening_auth() {
        let dummy_pw = "Dummy-WPA3-SAE-Pass!99";
        let bus = FakeNmBus::new().with_default_wifi_device();
        let dev = "/org/freedesktop/NetworkManager/Devices/2";

        // Pure WPA3-SAE AP
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/20".into(),
                ssid: b"PureWPA3".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_SAE,
                mode: NM_802_11_MODE_INFRA,
                strength: 75,
                revealed_by_scan: false,
            },
        );
        // WPA2/WPA3 transition AP + higher-signal evil-twin Open AP for the same SSID
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/21".into(),
                ssid: b"TransitionNet".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_PSK | NM_802_11_AP_SEC_KEY_MGMT_SAE,
                mode: NM_802_11_MODE_INFRA,
                strength: 60,
                revealed_by_scan: false,
            },
        );
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/22".into(),
                ssid: b"TransitionNet".to_vec(),
                flags: 0,
                wpa_flags: 0,
                rsn_flags: 0,
                mode: NM_802_11_MODE_INFRA,
                strength: 99,
                revealed_by_scan: false,
            },
        );

        bus.push_success();
        connect_with_password_on(&bus, "PureWPA3", None, dummy_pw, FakeNmBus::fast_timings())
            .expect("Pure WPA3-SAE should succeed");

        bus.push_success();
        connect_with_password_on(
            &bus,
            "TransitionNet",
            None,
            dummy_pw,
            FakeNmBus::fast_timings(),
        )
        .expect("WPA2/WPA3 transition mode should succeed");

        let st = bus.state.lock().unwrap();
        assert_eq!(st.recorded_adds.len(), 2);
        assert_eq!(
            st.recorded_adds[0].settings["802-11-wireless-security"]["key-mgmt"].str(),
            Some("sae")
        );
        assert_eq!(
            st.recorded_adds[1].specific_object,
            "/org/freedesktop/NetworkManager/AccessPoint/21",
            "must select WPA3 AP over stronger evil-twin open AP"
        );
        assert_eq!(
            st.recorded_adds[1].settings["802-11-wireless-security"]["key-mgmt"].str(),
            Some("sae"),
            "must not downgrade WPA2/WPA3 transition AP to wpa-psk"
        );
    }

    #[test]
    fn connects_new_wep_and_rejects_enterprise_owe_and_open_when_password_supplied() {
        let dummy_pw = "Dummy-Not-Used!77";
        let bus = FakeNmBus::new().with_default_wifi_device();
        let dev = "/org/freedesktop/NetworkManager/Devices/2";

        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/30".into(),
                ssid: b"LegacyWep".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: 0,
                mode: NM_802_11_MODE_INFRA,
                strength: 70,
                revealed_by_scan: false,
            },
        );
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/31".into(),
                ssid: b"Corp8021x".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_802_1X,
                mode: NM_802_11_MODE_INFRA,
                strength: 80,
                revealed_by_scan: false,
            },
        );
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/32".into(),
                ssid: b"OpenCafe".to_vec(),
                flags: 0,
                wpa_flags: 0,
                rsn_flags: 0,
                mode: NM_802_11_MODE_INFRA,
                strength: 90,
                revealed_by_scan: false,
            },
        );
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/33".into(),
                ssid: b"OweHotspot".to_vec(),
                flags: 0,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_OWE,
                mode: NM_802_11_MODE_INFRA,
                strength: 85,
                revealed_by_scan: false,
            },
        );

        bus.push_success();
        connect_with_password_on(&bus, "LegacyWep", None, "abcde", FakeNmBus::fast_timings())
            .expect("WEP 5-char ASCII key should succeed");

        let eap_err =
            connect_with_password_on(&bus, "Corp8021x", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(eap_err.contains("802.1X"));
        assert!(!eap_err.contains(dummy_pw));

        let open_err =
            connect_with_password_on(&bus, "OpenCafe", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(!open_err.contains(dummy_pw));

        let owe_err =
            connect_with_password_on(&bus, "OweHotspot", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(owe_err.contains("OWE"));
        assert!(!owe_err.contains(dummy_pw));

        let st = bus.state.lock().unwrap();
        assert_eq!(st.recorded_adds.len(), 1);
        let sec = &st.recorded_adds[0].settings["802-11-wireless-security"];
        assert_eq!(sec["key-mgmt"].str(), Some("none"));
        assert_eq!(sec["wep-key0"].str(), Some("abcde"));
        assert_eq!(sec["wep-key-type"].get::<u32>(), Some(NM_WEP_KEY_TYPE_KEY));
    }

    #[test]
    fn connects_hidden_wpa3_via_directed_scan_plus_fallback_open_and_owe() {
        let dummy_pw = "Dummy-Hidden-Pass!88";
        let bus = FakeNmBus::new().with_default_wifi_device();
        let dev = "/org/freedesktop/NetworkManager/Devices/2";

        // Hidden WPA3 AP only appears after directed probe RequestScan({"ssids": [b"GhostWPA3"]}).
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/40".into(),
                ssid: b"GhostWPA3".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_SAE,
                mode: NM_802_11_MODE_INFRA,
                strength: 77,
                revealed_by_scan: true,
            },
        );
        // Hidden OWE AP revealed on scan.
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/41".into(),
                ssid: b"GhostOWE".to_vec(),
                flags: 0,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_OWE,
                mode: NM_802_11_MODE_INFRA,
                strength: 72,
                revealed_by_scan: true,
            },
        );

        // 1. Hidden WPA3 discovered via directed scan
        bus.push_success();
        connect_hidden_on(&bus, "GhostWPA3", Some(dummy_pw), FakeNmBus::fast_timings())
            .expect("hidden WPA3 should succeed");

        // 2. Hidden protected network not visible in scan -> fallback to wpa-psk with specific_object "/"
        bus.push_success();
        connect_hidden_on(
            &bus,
            "SilentHidden",
            Some(dummy_pw),
            FakeNmBus::fast_timings(),
        )
        .expect("hidden fallback protected should succeed");

        // 3. Hidden open network (no password)
        bus.push_success();
        connect_hidden_on(&bus, "OpenHidden", None, FakeNmBus::fast_timings())
            .expect("hidden open should succeed");

        // 4. Hidden OWE network without password -> preserves OWE encryption
        bus.push_success();
        connect_hidden_on(&bus, "GhostOWE", None, FakeNmBus::fast_timings())
            .expect("hidden OWE should succeed");

        // 5. Hidden WPA3 AP with empty password -> rejected cleanly
        let missing_pw_err =
            connect_hidden_on(&bus, "GhostWPA3", None, FakeNmBus::fast_timings()).unwrap_err();
        assert!(missing_pw_err.contains("requires a password"));

        let st = bus.state.lock().unwrap();
        assert!(st
            .requested_scans
            .iter()
            .any(|(_, ssids)| ssids.iter().any(|s| s == b"GhostWPA3")));
        assert_eq!(st.recorded_adds.len(), 4);

        // Check hidden WPA3
        assert_eq!(
            st.recorded_adds[0].specific_object,
            "/org/freedesktop/NetworkManager/AccessPoint/40"
        );
        assert_eq!(
            st.recorded_adds[0].settings["802-11-wireless"]["hidden"].get::<bool>(),
            Some(true)
        );
        assert_eq!(
            st.recorded_adds[0].settings["802-11-wireless-security"]["key-mgmt"].str(),
            Some("sae")
        );
        assert_eq!(
            st.recorded_adds[0].settings["802-11-wireless-security"]["psk"].str(),
            Some(dummy_pw)
        );

        // Check hidden fallback protected
        assert_eq!(st.recorded_adds[1].specific_object, NM_NO_OBJECT);
        assert_eq!(
            st.recorded_adds[1].settings["802-11-wireless"]["hidden"].get::<bool>(),
            Some(true)
        );
        assert_eq!(
            st.recorded_adds[1].settings["802-11-wireless-security"]["key-mgmt"].str(),
            Some("wpa-psk")
        );

        // Check hidden open
        assert_eq!(
            st.recorded_adds[2].settings["802-11-wireless"]["hidden"].get::<bool>(),
            Some(true)
        );
        assert!(!st.recorded_adds[2]
            .settings
            .contains_key("802-11-wireless-security"));

        // Check hidden OWE
        assert_eq!(
            st.recorded_adds[3].settings["802-11-wireless-security"]["key-mgmt"].str(),
            Some("owe")
        );
    }

    #[test]
    fn saved_profile_password_change_preserves_settings_wpa3_secrets_and_storage_flags() {
        let new_dummy_pw = "Dummy-Rotated-WPA3!55";
        let old_dummy_pw = "Old-Dummy-WPA3!11";
        let unrelated_secret = "Unrelated-Macsec-Key-Keep-Me";

        let bus = FakeNmBus::new().with_default_wifi_device();
        bus.add_device(SimDevice {
            path: "/org/freedesktop/NetworkManager/Devices/9".into(),
            interface: "wlan1".into(),
            dev_type: NM_DEVICE_TYPE_WIFI,
            state: NM_DEVICE_STATE_DISCONNECTED,
            managed: true,
            last_scan: 5,
            aps: Vec::new(),
        });

        // 1. Disk-persisted WPA3 profile with AGENT_OWNED psk-flags, PMF required, custom IPv4,
        //    interface-name binding, hidden flag, and an unrelated macsec secret.
        let mut settings = NmSettingsMap::new();
        let mut conn = NmSection::new();
        conn.insert("id".into(), "Home-Renamed".to_variant());
        conn.insert("uuid".into(), "uuid-wpa3-disk".to_variant());
        conn.insert("type".into(), "802-11-wireless".to_variant());
        conn.insert("autoconnect".into(), false.to_variant());
        conn.insert("zone".into(), "home".to_variant());
        conn.insert("interface-name".into(), "wlan1".to_variant());
        conn.insert("permissions".into(), vec!["user:andrej:".to_owned()].to_variant());
        settings.insert("connection".into(), conn);

        let mut wifi = NmSection::new();
        wifi.insert("ssid".into(), b"HomeNet".to_vec().to_variant());
        wifi.insert("mode".into(), "infrastructure".to_variant());
        wifi.insert("hidden".into(), true.to_variant());
        wifi.insert("mac-address-randomization".into(), 2u32.to_variant());
        settings.insert("802-11-wireless".into(), wifi);

        let mut sec = NmSection::new();
        sec.insert("key-mgmt".into(), "sae".to_variant());
        sec.insert("psk-flags".into(), 1u32.to_variant()); // AGENT_OWNED
        sec.insert("pmf".into(), 3i32.to_variant()); // REQUIRED
        settings.insert("802-11-wireless-security".into(), sec);

        let mut ipv4 = NmSection::new();
        ipv4.insert("method".into(), "manual".to_variant());
        ipv4.insert("dns".into(), vec![0x0101_0101u32].to_variant());
        settings.insert("ipv4".into(), ipv4);

        let mut macsec = NmSection::new();
        macsec.insert("mka-cak-flags".into(), 0u32.to_variant());
        settings.insert("macsec".into(), macsec);

        let mut secrets = NmSettingsMap::new();
        let mut sec_secrets = NmSection::new();
        sec_secrets.insert("psk".into(), old_dummy_pw.to_variant());
        secrets.insert("802-11-wireless-security".into(), sec_secrets);
        let mut macsec_secrets = NmSection::new();
        macsec_secrets.insert("mka-cak".into(), unrelated_secret.to_variant());
        secrets.insert("macsec".into(), macsec_secrets);

        bus.add_profile(SimProfile {
            path: "/org/freedesktop/NetworkManager/Settings/7".into(),
            uuid: "uuid-wpa3-disk".into(),
            settings,
            secrets,
            flags: 0, // persisted on disk
            get_secrets_errors: HashMap::new(),
        });

        // 2. Unsaved in-memory profile with NOT_SAVED psk-flags
        let mut mem_settings = NmSettingsMap::new();
        let mut mem_conn = NmSection::new();
        mem_conn.insert("id".into(), "TempNet".to_variant());
        mem_conn.insert("uuid".into(), "uuid-mem-1".to_variant());
        mem_conn.insert("type".into(), "802-11-wireless".to_variant());
        mem_settings.insert("connection".into(), mem_conn);
        let mut mem_wifi = NmSection::new();
        mem_wifi.insert("ssid".into(), b"TempNet".to_vec().to_variant());
        mem_settings.insert("802-11-wireless".into(), mem_wifi);
        let mut mem_sec = NmSection::new();
        mem_sec.insert("key-mgmt".into(), "wpa-psk".to_variant());
        mem_sec.insert("psk-flags".into(), 2u32.to_variant()); // NOT_SAVED
        mem_settings.insert("802-11-wireless-security".into(), mem_sec);

        bus.add_profile(SimProfile {
            path: "/org/freedesktop/NetworkManager/Settings/8".into(),
            uuid: "uuid-mem-1".into(),
            settings: mem_settings,
            secrets: NmSettingsMap::new(),
            flags: NM_SETTINGS_CONNECTION_FLAG_UNSAVED,
            get_secrets_errors: HashMap::new(),
        });

        // 3. Saved Enterprise 802.1X profile (must refuse without modifying)
        let mut eap_settings = NmSettingsMap::new();
        let mut eap_conn = NmSection::new();
        eap_conn.insert("id".into(), "Eduroam".to_variant());
        eap_conn.insert("uuid".into(), "uuid-eap-1".to_variant());
        eap_conn.insert("type".into(), "802-11-wireless".to_variant());
        eap_settings.insert("connection".into(), eap_conn);
        let mut eap_sec = NmSection::new();
        eap_sec.insert("key-mgmt".into(), "wpa-eap".to_variant());
        eap_settings.insert("802-11-wireless-security".into(), eap_sec);
        bus.add_profile(SimProfile {
            path: "/org/freedesktop/NetworkManager/Settings/9".into(),
            uuid: "uuid-eap-1".into(),
            settings: eap_settings,
            secrets: NmSettingsMap::new(),
            flags: 0,
            get_secrets_errors: HashMap::new(),
        });

        // 4. Saved profile whose unrelated secret section returns PermissionDenied -> must abort safely
        let mut locked_settings = NmSettingsMap::new();
        let mut l_conn = NmSection::new();
        l_conn.insert("id".into(), "LockedSec".to_variant());
        l_conn.insert("uuid".into(), "uuid-locked-1".to_variant());
        l_conn.insert("type".into(), "802-11-wireless".to_variant());
        locked_settings.insert("connection".into(), l_conn);
        let mut l_sec = NmSection::new();
        l_sec.insert("key-mgmt".into(), "wpa-psk".to_variant());
        locked_settings.insert("802-11-wireless-security".into(), l_sec);
        let mut l_macsec = NmSection::new();
        l_macsec.insert("mka-cak-flags".into(), 0u32.to_variant());
        locked_settings.insert("macsec".into(), l_macsec);
        let mut locked_errs = HashMap::new();
        locked_errs.insert(
            "macsec".into(),
            NmCallError {
                dbus_name: Some("org.freedesktop.NetworkManager.Settings.PermissionDenied".into()),
                message: "Not authorized".into(),
            },
        );
        bus.add_profile(SimProfile {
            path: "/org/freedesktop/NetworkManager/Settings/10".into(),
            uuid: "uuid-locked-1".into(),
            settings: locked_settings,
            secrets: NmSettingsMap::new(),
            flags: 0,
            get_secrets_errors: locked_errs,
        });

        bus.push_success();
        connect_with_password_on(
            &bus,
            "HomeNet",
            Some("uuid-wpa3-disk"),
            new_dummy_pw,
            FakeNmBus::fast_timings(),
        )
        .expect("saved WPA3 password change should succeed");

        bus.push_success();
        connect_with_password_on(
            &bus,
            "TempNet",
            Some("uuid-mem-1"),
            new_dummy_pw,
            FakeNmBus::fast_timings(),
        )
        .expect("in-memory saved profile update should succeed");

        let eap_err = connect_with_password_on(
            &bus,
            "Eduroam",
            Some("uuid-eap-1"),
            new_dummy_pw,
            FakeNmBus::fast_timings(),
        )
        .unwrap_err();
        assert!(eap_err.contains("802.1X"));
        assert!(!eap_err.contains(new_dummy_pw));

        let locked_err = connect_with_password_on(
            &bus,
            "LockedSec",
            Some("uuid-locked-1"),
            new_dummy_pw,
            FakeNmBus::fast_timings(),
        )
        .unwrap_err();
        assert!(locked_err.contains("existing connection secrets"));
        assert!(!locked_err.contains(new_dummy_pw));

        let st = bus.state.lock().unwrap();
        assert!(st.recorded_adds.is_empty(), "saved profile must never call AddAndActivateConnection2");
        assert_eq!(st.recorded_updates.len(), 2);

        // Verify disk WPA3 update preserved every setting, flag, and unrelated secret
        let u0 = &st.recorded_updates[0];
        assert_eq!(u0.conn_path, "/org/freedesktop/NetworkManager/Settings/7");
        assert_eq!(
            u0.flags,
            Some(NM_SETTINGS_UPDATE2_FLAG_TO_DISK | NM_SETTINGS_UPDATE2_FLAG_BLOCK_AUTOCONNECT)
        );
        assert_eq!(u0.settings["connection"]["id"].str(), Some("Home-Renamed"));
        assert_eq!(u0.settings["connection"]["autoconnect"].get::<bool>(), Some(false));
        assert_eq!(u0.settings["connection"]["zone"].str(), Some("home"));
        assert_eq!(
            u0.settings["connection"]["permissions"].get::<Vec<String>>().unwrap(),
            vec!["user:andrej:"]
        );
        assert_eq!(u0.settings["802-11-wireless"]["hidden"].get::<bool>(), Some(true));
        assert_eq!(
            u0.settings["802-11-wireless"]["mac-address-randomization"].get::<u32>(),
            Some(2)
        );
        assert_eq!(
            u0.settings["802-11-wireless-security"]["key-mgmt"].str(),
            Some("sae")
        );
        assert_eq!(
            u0.settings["802-11-wireless-security"]["psk-flags"].get::<u32>(),
            Some(1),
            "must preserve AGENT_OWNED psk-flags"
        );
        assert_eq!(
            u0.settings["802-11-wireless-security"]["pmf"].get::<i32>(),
            Some(3)
        );
        assert_eq!(
            u0.settings["802-11-wireless-security"]["psk"].str(),
            Some(new_dummy_pw)
        );
        assert_eq!(
            u0.settings["ipv4"]["dns"].get::<Vec<u32>>().unwrap(),
            vec![0x0101_0101u32]
        );
        assert_eq!(
            u0.settings["macsec"]["mka-cak"].str(),
            Some(unrelated_secret),
            "must preserve unrelated profile secrets"
        );
        assert_eq!(
            st.recorded_activates[0],
            (
                "/org/freedesktop/NetworkManager/Settings/7".into(),
                "/org/freedesktop/NetworkManager/Devices/9".into(),
                NM_NO_OBJECT.into()
            )
        );

        // Verify in-memory profile stayed in-memory and preserved NOT_SAVED psk-flags
        let u1 = &st.recorded_updates[1];
        assert_eq!(
            u1.flags,
            Some(NM_SETTINGS_UPDATE2_FLAG_IN_MEMORY | NM_SETTINGS_UPDATE2_FLAG_BLOCK_AUTOCONNECT)
        );
        assert_eq!(
            u1.settings["802-11-wireless-security"]["psk-flags"].get::<u32>(),
            Some(2),
            "must preserve NOT_SAVED psk-flags"
        );
    }

    #[test]
    fn wrong_password_cleans_up_new_and_hidden_profiles_hides_secret_and_allows_reconnection() {
        let wrong_pw = "Dummy-Wrong-Pass!000";
        let right_pw = "Dummy-Right-Pass!999";
        let bus = FakeNmBus::new().with_default_wifi_device();
        let dev = "/org/freedesktop/NetworkManager/Devices/2";

        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/50".into(),
                ssid: b"CoffeeShop".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_PSK,
                mode: NM_802_11_MODE_INFRA,
                strength: 88,
                revealed_by_scan: false,
            },
        );

        // Wrong password on new network -> NEED_AUTH + FAILED(NO_SECRETS) -> Active DEACTIVATED
        bus.push_script(vec![
            SimEvent::DeviceState(
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_CONFIG,
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_NEED_AUTH,
                NM_DEVICE_STATE_CONFIG,
                NM_DEVICE_STATE_REASON_SUPPLICANT_DISCONNECT,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_FAILED,
                NM_DEVICE_STATE_NEED_AUTH,
                NM_DEVICE_STATE_REASON_NO_SECRETS,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_FAILED,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::ActiveState(
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
                NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_DISCONNECTED,
            ),
        ]);

        let err =
            connect_with_password_on(&bus, "CoffeeShop", None, wrong_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(err.contains("Authentication failed"));
        assert!(!err.contains(wrong_pw));
        {
            let st = bus.state.lock().unwrap();
            assert_eq!(st.deleted_connections.len(), 1);
            assert_eq!(st.deleted_connections[0], st.recorded_adds[0].created_path);
        }

        // Reconnect immediately with the right password -> succeeds and keeps profile!
        bus.push_success();
        connect_with_password_on(&bus, "CoffeeShop", None, right_pw, FakeNmBus::fast_timings())
            .expect("reconnection with right password should succeed");
        assert_eq!(bus.state.lock().unwrap().deleted_connections.len(), 1);
        assert_eq!(bus.state.lock().unwrap().profiles.len(), 1);

        // Wrong password on hidden network -> cleans up newly created profile!
        bus.push_script(vec![
            SimEvent::DeviceState(
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_ACTIVATED,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::ActiveState(
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
                NM_ACTIVE_CONNECTION_STATE_REASON_NO_SECRETS,
            ),
        ]);
        let hidden_err =
            connect_hidden_on(&bus, "SecretNet", Some(wrong_pw), FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(hidden_err.contains("Authentication failed"));
        assert!(!hidden_err.contains(wrong_pw));
        assert_eq!(bus.state.lock().unwrap().deleted_connections.len(), 2);

        // Wrong password on a SAVED profile -> reports auth failure, hides secret, NEVER deletes profile!
        let saved_uuid = bus
            .state
            .lock()
            .unwrap()
            .profiles
            .values()
            .next()
            .unwrap()
            .uuid
            .clone();
        bus.push_script(vec![
            SimEvent::DeviceState(
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_NEED_AUTH,
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_FAILED,
                NM_DEVICE_STATE_NEED_AUTH,
                NM_DEVICE_STATE_REASON_NO_SECRETS,
            ),
            SimEvent::ActiveState(
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
                NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_DISCONNECTED,
            ),
        ]);
        let saved_err = connect_with_password_on(
            &bus,
            "CoffeeShop",
            Some(&saved_uuid),
            wrong_pw,
            FakeNmBus::fast_timings(),
        )
        .unwrap_err();
        assert!(saved_err.contains("Authentication failed"));
        assert!(!saved_err.contains(wrong_pw));
        assert_eq!(
            bus.state.lock().unwrap().deleted_connections.len(),
            2,
            "must never delete an existing saved profile on wrong password"
        );
        assert_eq!(bus.state.lock().unwrap().profiles.len(), 1);
    }

    #[test]
    fn reconnection_replacing_active_saved_connection_ignores_old_teardown_and_succeeds() {
        let dummy_pw = "Dummy-Reconnect-Pass!42";
        let bus = FakeNmBus::new().with_default_wifi_device();
        let mut settings = NmSettingsMap::new();
        let mut conn = NmSection::new();
        conn.insert("id".into(), "ActiveHome".to_variant());
        conn.insert("uuid".into(), "uuid-active".to_variant());
        conn.insert("type".into(), "802-11-wireless".to_variant());
        settings.insert("connection".into(), conn);
        let mut wifi = NmSection::new();
        wifi.insert("ssid".into(), b"ActiveHome".to_vec().to_variant());
        settings.insert("802-11-wireless".into(), wifi);
        let mut sec = NmSection::new();
        sec.insert("key-mgmt".into(), "sae".to_variant());
        settings.insert("802-11-wireless-security".into(), sec);
        bus.add_profile(SimProfile {
            path: "/org/freedesktop/NetworkManager/Settings/12".into(),
            uuid: "uuid-active".into(),
            settings,
            secrets: NmSettingsMap::new(),
            flags: 0,
            get_secrets_errors: HashMap::new(),
        });

        // Old connection tears down with NEW_ACTIVATION before our new activation enters PREPARE.
        bus.push_script(vec![
            SimEvent::DeviceState(
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_ACTIVATED,
                NM_DEVICE_STATE_REASON_NEW_ACTIVATION,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_CONFIG,
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_ACTIVATED,
                NM_DEVICE_STATE_CONFIG,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::ActiveState(
                NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                NM_ACTIVE_CONNECTION_STATE_REASON_NONE,
            ),
        ]);

        connect_with_password_on(
            &bus,
            "ActiveHome",
            Some("uuid-active"),
            dummy_pw,
            FakeNmBus::fast_timings(),
        )
        .expect("reconnecting an active saved profile must succeed");
    }

    #[test]
    fn handles_cancellation_failures_timeouts_and_scrubs_leaky_dbus_errors() {
        let dummy_pw = "Dummy-TopSecret-42!";
        let bus = FakeNmBus::new().with_default_wifi_device();
        let dev = "/org/freedesktop/NetworkManager/Devices/2";
        bus.add_ap(
            dev,
            SimAp {
                path: "/org/freedesktop/NetworkManager/AccessPoint/60".into(),
                ssid: b"LabNet".to_vec(),
                flags: NM_802_11_AP_FLAGS_PRIVACY,
                wpa_flags: 0,
                rsn_flags: NM_802_11_AP_SEC_KEY_MGMT_PSK,
                mode: NM_802_11_MODE_INFRA,
                strength: 70,
                revealed_by_scan: false,
            },
        );

        // 1. User cancellation during activation -> cleans up newly added profile
        bus.push_script(vec![
            SimEvent::DeviceState(
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_REASON_USER_REQUESTED,
            ),
            SimEvent::ActiveState(
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
                NM_ACTIVE_CONNECTION_STATE_REASON_USER_DISCONNECTED,
            ),
        ]);
        let cancel_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(cancel_err.contains("cancelled"));
        assert!(!cancel_err.contains(dummy_pw));
        assert_eq!(bus.state.lock().unwrap().deleted_connections.len(), 1);

        // 2. Superseded by another activation mid-connection
        bus.push_script(vec![
            SimEvent::DeviceState(
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_REASON_NONE,
            ),
            SimEvent::DeviceState(
                NM_DEVICE_STATE_DISCONNECTED,
                NM_DEVICE_STATE_PREPARE,
                NM_DEVICE_STATE_REASON_NEW_ACTIVATION,
            ),
            SimEvent::ActiveState(
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
                NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_DISCONNECTED,
            ),
        ]);
        let sup_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(sup_err.contains("superseded"));
        assert!(!sup_err.contains(dummy_pw));

        // 3. Timeout -> deactivates active connection AND deletes newly added profile
        bus.push_script(vec![SimEvent::TimedOut]);
        let timeout_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(timeout_err.contains("Timed out"));
        assert!(!timeout_err.contains(dummy_pw));
        {
            let st = bus.state.lock().unwrap();
            assert_eq!(st.recorded_deactivates.len(), 1);
            assert_eq!(st.recorded_deactivates[0], st.recorded_adds[2].active_path);
            assert_eq!(st.deleted_connections.len(), 3);
            assert_eq!(st.deleted_connections[2], st.recorded_adds[2].created_path);
        }

        // 4. SSID not found / DHCP failure / daemon disconnect
        bus.push_script(vec![SimEvent::MissingActive {
            dev_state: NM_DEVICE_STATE_FAILED,
            dev_reason: NM_DEVICE_STATE_REASON_SSID_NOT_FOUND,
        }]);
        let not_found =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(not_found.contains("could not be found"));

        bus.push_script(vec![
            SimEvent::DeviceState(
                NM_DEVICE_STATE_FAILED,
                NM_DEVICE_STATE_CONFIG,
                NM_DEVICE_STATE_REASON_DHCP_FAILED,
            ),
            SimEvent::ActiveState(
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
                NM_ACTIVE_CONNECTION_STATE_REASON_DEVICE_DISCONNECTED,
            ),
        ]);
        let dhcp_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(dhcp_err.contains("IP configuration failed"));

        bus.push_script(vec![SimEvent::DaemonDisconnected]);
        let daemon_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(daemon_err.contains("NetworkManager stopped"));

        // 5. Leaky D-Bus InvalidProperty echoing password -> completely scrubbed!
        bus.state.lock().unwrap().add_activate_error = Some(NmCallError {
            dbus_name: Some(
                "org.freedesktop.NetworkManager.Settings.Connection.InvalidProperty".into(),
            ),
            message: format!("802-11-wireless-security.psk: invalid value '{dummy_pw}'"),
        });
        let leaky_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(leaky_err.contains("password is not valid"));
        assert!(!leaky_err.contains(dummy_pw));

        // 6. Leaky unknown D-Bus error echoing secret -> scrubbed!
        bus.state.lock().unwrap().add_activate_error = Some(NmCallError {
            dbus_name: Some("org.example.CustomError".into()),
            message: format!("unexpected failure for {dummy_pw}"),
        });
        let custom_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert!(!custom_err.contains(dummy_pw));

        // Never show raw diagnostics, even if they only contain part of the secret.
        for detail in ["rejected 'abc'", "unexpected suffix Only-Synthetic 94277", "bad%20value"] {
            let error = NmCallError {
                dbus_name: Some("org.example.Unknown".into()),
                message: detail.into(),
            };
            assert_eq!(
                format_dbus_error(&error, "LabNet"),
                "NetworkManager rejected the Wi-Fi connection request."
            );
        }

        // 8. Wi-Fi radio disabled
        bus.state.lock().unwrap().wireless_enabled = false;
        let off_err =
            connect_with_password_on(&bus, "LabNet", None, dummy_pw, FakeNmBus::fast_timings())
                .unwrap_err();
        assert_eq!(off_err, "Wi-Fi is turned off.");
        assert!(!off_err.contains(dummy_pw));

        // 9. Leaky Update2 error on saved profile echoing both new password and old profile secret -> scrubbed!
        let old_secret = "Old-Saved-Secret!88";
        let unrelated_secret = "Unrelated-Macsec-Secret!77";
        let mut s_settings = NmSettingsMap::new();
        let mut s_conn = NmSection::new();
        s_conn.insert("id".into(), "LeakySaved".to_variant());
        s_conn.insert("uuid".into(), "uuid-leaky-1".to_variant());
        s_conn.insert("type".into(), "802-11-wireless".to_variant());
        s_settings.insert("connection".into(), s_conn);
        let mut s_sec = NmSection::new();
        s_sec.insert("key-mgmt".into(), "sae".to_variant());
        s_settings.insert("802-11-wireless-security".into(), s_sec);
        let mut s_macsec = NmSection::new();
        s_macsec.insert("mka-cak-flags".into(), 0u32.to_variant());
        s_settings.insert("macsec".into(), s_macsec);
        let mut s_secrets = NmSettingsMap::new();
        let mut s_sec_secrets = NmSection::new();
        s_sec_secrets.insert("psk".into(), old_secret.to_variant());
        s_secrets.insert("802-11-wireless-security".into(), s_sec_secrets);
        let mut s_macsec_secrets = NmSection::new();
        s_macsec_secrets.insert("mka-cak".into(), unrelated_secret.to_variant());
        s_secrets.insert("macsec".into(), s_macsec_secrets);
        bus.add_profile(SimProfile {
            path: "/org/freedesktop/NetworkManager/Settings/88".into(),
            uuid: "uuid-leaky-1".into(),
            settings: s_settings,
            secrets: s_secrets,
            flags: 0,
            get_secrets_errors: HashMap::new(),
        });
        bus.state.lock().unwrap().wireless_enabled = true;
        bus.state.lock().unwrap().update2_error = Some(NmCallError {
            dbus_name: Some("org.example.LeakyUpdate".into()),
            message: format!("failed updating {dummy_pw} from {old_secret} with {unrelated_secret}"),
        });
        let leaky_update_err = connect_with_password_on(
            &bus,
            "LeakySaved",
            Some("uuid-leaky-1"),
            dummy_pw,
            FakeNmBus::fast_timings(),
        )
        .unwrap_err();
        assert!(!leaky_update_err.contains(dummy_pw));
        assert!(!leaky_update_err.contains(old_secret));
        assert!(!leaky_update_err.contains(unrelated_secret));
    }

    #[test]
    fn saved_wep_and_legacy_update_fallback_preserve_secrets_and_storage() {
        let dummy_key = "1234567890";
        let other_wep_key = "fedcba9876";
        let bus = FakeNmBus::new().with_default_wifi_device();
        bus.state.lock().unwrap().update2_unknown_method = true;

        let mut settings = NmSettingsMap::new();
        let mut conn = NmSection::new();
        conn.insert("id".into(), "OldWep".to_variant());
        conn.insert("uuid".into(), "uuid-wep-1".to_variant());
        conn.insert("type".into(), "802-11-wireless".to_variant());
        settings.insert("connection".into(), conn);
        let mut wifi = NmSection::new();
        wifi.insert("ssid".into(), b"OldWep".to_vec().to_variant());
        settings.insert("802-11-wireless".into(), wifi);
        let mut sec = NmSection::new();
        sec.insert("key-mgmt".into(), "none".to_variant());
        sec.insert("wep-tx-keyidx".into(), 2u32.to_variant());
        sec.insert("auth-alg".into(), "open".to_variant());
        sec.insert("wep-key-flags".into(), 1u32.to_variant());
        settings.insert("802-11-wireless-security".into(), sec);

        let mut secrets = NmSettingsMap::new();
        let mut sec_secrets = NmSection::new();
        sec_secrets.insert("wep-key0".into(), other_wep_key.to_variant());
        secrets.insert("802-11-wireless-security".into(), sec_secrets);

        bus.add_profile(SimProfile {
            path: "/org/freedesktop/NetworkManager/Settings/30".into(),
            uuid: "uuid-wep-1".into(),
            settings,
            secrets,
            flags: NM_SETTINGS_CONNECTION_FLAG_UNSAVED,
            get_secrets_errors: HashMap::new(),
        });

        bus.push_success();
        connect_with_password_on(
            &bus,
            "OldWep",
            Some("uuid-wep-1"),
            dummy_key,
            FakeNmBus::fast_timings(),
        )
        .expect("legacy UpdateUnsaved fallback should succeed");

        let st = bus.state.lock().unwrap();
        assert_eq!(st.recorded_updates.len(), 1);
        assert_eq!(st.recorded_updates[0].method, "UpdateUnsaved");
        let updated_sec = &st.recorded_updates[0].settings["802-11-wireless-security"];
        assert_eq!(updated_sec["key-mgmt"].str(), Some("none"));
        assert_eq!(updated_sec["wep-key0"].str(), Some(other_wep_key));
        assert_eq!(updated_sec["wep-key2"].str(), Some(dummy_key));
        assert_eq!(updated_sec["wep-key-flags"].get::<u32>(), Some(1));
        assert_eq!(
            updated_sec["wep-key-type"].get::<u32>(),
            Some(NM_WEP_KEY_TYPE_KEY)
        );
    }
}
