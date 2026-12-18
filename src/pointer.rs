use std::{
    env, fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

/// Outcome of asking Hyprland over IPC to float and position our window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HyprlandFloatResult {
    /// Hyprland accepted the float/move/resize batch.
    Ok,
    /// Hyprland is active, but the window has not been registered yet.
    NotReady,
    /// Not running under a matching Hyprland session.
    Unavailable,
}

fn hyprland_socket_path() -> Option<PathBuf> {
    // An inherited Wayland fd takes precedence over WAYLAND_DISPLAY and cannot be
    // matched to a socket pathname here. Use the surface's pointer event instead.
    if env::var_os("WAYLAND_SOCKET").is_some() {
        return None;
    }
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
    let signature = PathBuf::from(env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?);
    if signature.file_name()? != signature.as_os_str() {
        return None;
    }
    let instance = runtime.join("hypr").join(signature);
    // The instance lock records its PID and Wayland display name on separate lines.
    // A nested compositor can inherit both the Hyprland signature and desktop name.
    let lock = fs::read_to_string(instance.join("hyprland.lock")).ok()?;
    let display = env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let socket = runtime.join(display);
    if !same_display(&runtime, &socket, &lock) {
        return None;
    }
    Some(instance.join(".socket.sock"))
}

fn hyprland_request(socket_path: &Path, payload: &[u8], max_bytes: u64) -> Option<String> {
    let mut ipc = UnixStream::connect(socket_path).ok()?;
    let timeout = Some(Duration::from_millis(70));
    ipc.set_read_timeout(timeout).ok()?;
    ipc.set_write_timeout(timeout).ok()?;
    ipc.write_all(payload).ok()?;
    let mut reply = String::new();
    ipc.take(max_bytes).read_to_string(&mut reply).ok()?;
    Some(reply)
}

/// Hyprland's cursor position in global logical coordinates, including negative output origins.
pub fn hyprland_position() -> Option<(f64, f64)> {
    let socket = hyprland_socket_path()?;
    let reply = hyprland_request(&socket, b"/cursorpos", 128)?;
    parse_position(&reply)
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
struct HyprClient {
    address: String,
    pid: i64,
    #[serde(default)]
    mapped: bool,
    #[serde(default)]
    floating: bool,
}

fn find_mapped_client_for_pid(clients_json: &str, pid: u32) -> Option<HyprClient> {
    let clients: Vec<HyprClient> = serde_json::from_str(clients_json).ok()?;
    clients
        .into_iter()
        .find(|c| c.pid == i64::from(pid) && c.mapped && !c.address.is_empty())
}

fn float_window_batch(
    address: &str,
    float_cmd: Option<&str>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> String {
    let mut cmds = Vec::with_capacity(4);
    if let Some(cmd) = float_cmd {
        cmds.push(format!("dispatch {cmd} address:{address}"));
    }
    cmds.push(format!(
        "dispatch resizewindowpixel exact {w} {h},address:{address}"
    ));
    cmds.push(format!(
        "dispatch movewindowpixel exact {x} {y},address:{address}"
    ));
    cmds.push(format!("dispatch focuswindow address:{address}"));
    format!("[[BATCH]]{}", cmds.join(";"))
}

/// Ask Hyprland to float, size, position, and focus this process's mapped toplevel window,
/// keeping Hyprland's default borders and decorations untouched.
///
/// Queries `j/clients` first so we only declare success once Hyprland actually has our
/// mapped window and reports `"floating": true`.
pub fn hyprland_float_window(
    pid: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    use_toggle_fallback: bool,
) -> HyprlandFloatResult {
    let Some(socket) = hyprland_socket_path() else {
        return HyprlandFloatResult::Unavailable;
    };
    let Some(clients_json) = hyprland_request(&socket, b"j/clients", 2 * 1024 * 1024) else {
        return HyprlandFloatResult::Unavailable;
    };
    let Some(client) = find_mapped_client_for_pid(&clients_json, pid) else {
        return HyprlandFloatResult::NotReady;
    };
    let w = w.max(1);
    let h = h.max(1);
    let float_cmd = if client.floating {
        None
    } else if use_toggle_fallback {
        Some("togglefloating")
    } else {
        Some("setfloating")
    };
    let batch = float_window_batch(&client.address, float_cmd, x, y, w, h);
    if hyprland_request(&socket, batch.as_bytes(), 1024).is_none() {
        return HyprlandFloatResult::Unavailable;
    }
    if client.floating {
        return HyprlandFloatResult::Ok;
    }
    // Verify the window actually transitioned to floating rather than trusting `"ok"`.
    match hyprland_request(&socket, b"j/clients", 2 * 1024 * 1024)
        .and_then(|json| find_mapped_client_for_pid(&json, pid))
    {
        Some(updated) if updated.floating => HyprlandFloatResult::Ok,
        _ => HyprlandFloatResult::NotReady,
    }
}

fn same_display(runtime: &Path, display: &Path, lock: &str) -> bool {
    let Some(name) = lock.lines().nth(1).filter(|line| !line.is_empty()) else {
        return false;
    };
    runtime.join(name) == display
}

fn parse_position(reply: &str) -> Option<(f64, f64)> {
    let (x, y) = reply.split_once(',')?;
    Some((
        x.trim().parse::<i32>().ok()?.into(),
        y.trim().parse::<i32>().ok()?.into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_reply_preserves_signed_coordinates() {
        assert_eq!(parse_position("-617, 43\n"), Some((-617., 43.)));
        assert_eq!(parse_position("0,0"), Some((0., 0.)));
        assert_eq!(parse_position("unknown request"), None);
        assert_eq!(parse_position("5, NaN"), None);
        assert_eq!(parse_position("4, 8, 10"), None);
    }

    #[test]
    fn nested_display_with_same_basename_does_not_match() {
        let runtime = Path::new("/run/user/1000");
        let lock = "143\nwayland-1\n";
        assert!(same_display(runtime, &runtime.join("wayland-1"), lock));
        assert!(!same_display(runtime, &runtime.join("wayland-2"), lock));
        assert!(!same_display(
            runtime,
            Path::new("/tmp/nested/wayland-1"),
            lock
        ));
    }

    #[test]
    fn float_window_batch_and_client_lookup_target_mapped_window_by_address() {
        let json = r#"[
            {"address":"0x111","pid":4242,"mapped":false,"floating":false},
            {"address":"0x222","pid":9999,"mapped":true,"floating":true},
            {"address":"0x333","pid":4242,"mapped":true,"floating":false}
        ]"#;
        let client = find_mapped_client_for_pid(json, 4242).expect("mapped client");
        assert_eq!(client.address, "0x333");
        assert!(!client.floating);
        assert!(find_mapped_client_for_pid(json, 7777).is_none());

        let batch = float_window_batch("0x333", Some("setfloating"), 300, 200, 602, 468);
        assert_eq!(
            batch,
            "[[BATCH]]dispatch setfloating address:0x333;dispatch resizewindowpixel exact 602 468,address:0x333;dispatch movewindowpixel exact 300 200,address:0x333;dispatch focuswindow address:0x333"
        );
        let pos_only = float_window_batch("0x333", None, 300, 200, 602, 468);
        assert_eq!(
            pos_only,
            "[[BATCH]]dispatch resizewindowpixel exact 602 468,address:0x333;dispatch movewindowpixel exact 300 200,address:0x333;dispatch focuswindow address:0x333"
        );
    }
}
