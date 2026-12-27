//! Handoff between ReIsland and ReCircles: where the shared glass comes from and returns to
//! (`REISLAND_MORPH`), and the Unix socket both sides use to swap without a blank frame.
//! [`crate::glass`] moves the glass itself.

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MORPH_ENV_VAR: &str = "REISLAND_MORPH";

/// Glass shell rectangle in either global screen coordinates (over IPC) or
/// monitor-local logical surface coordinates (during rendering).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MorphRect {
    pub cx: f64,
    pub cy: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

impl MorphRect {
    pub fn to_local(self, mon_x: i32, mon_y: i32) -> Self {
        Self {
            cx: self.cx - f64::from(mon_x),
            cy: self.cy - f64::from(mon_y),
            ..self
        }
    }

    fn parse_csv(raw: &str) -> Option<Self> {
        let mut parts = raw.split(',');
        let cx = parts.next()?.trim().parse::<f64>().ok()?;
        let cy = parts.next()?.trim().parse::<f64>().ok()?;
        let width = parts.next()?.trim().parse::<f64>().ok()?;
        let height = parts.next()?.trim().parse::<f64>().ok()?;
        let radius = parts.next()?.trim().parse::<f64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Self::validated(cx, cy, width, height, radius)
    }

    fn parse_pill_reply(line: &str) -> Option<Self> {
        let rest = line.trim().strip_prefix("pill ")?;
        let mut parts = rest.split_whitespace();
        let cx = parts.next()?.parse::<f64>().ok()?;
        let cy = parts.next()?.parse::<f64>().ok()?;
        let width = parts.next()?.parse::<f64>().ok()?;
        let height = parts.next()?.parse::<f64>().ok()?;
        let radius = parts.next()?.parse::<f64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Self::validated(cx, cy, width, height, radius)
    }

    fn validated(cx: f64, cy: f64, width: f64, height: f64, radius: f64) -> Option<Self> {
        if !(cx.is_finite()
            && cy.is_finite()
            && width.is_finite()
            && height.is_finite()
            && radius.is_finite())
            || width < 16.0
            || height < 16.0
            || radius < 0.0
        {
            return None;
        }
        Some(Self {
            cx,
            cy,
            width,
            height,
            radius: radius.min(width * 0.5).min(height * 0.5),
        })
    }
}

/// Parsed launch configuration supplied by ReIsland via `REISLAND_MORPH`.
#[derive(Clone, Debug, PartialEq)]
pub struct IslandMorphConfig {
    pub from_global: MorphRect,
    pub return_pill_global: MorphRect,
    pub animate: bool,
    pub socket_path: PathBuf,
}

impl IslandMorphConfig {
    pub fn from_env() -> Option<Self> {
        let raw = env::var(MORPH_ENV_VAR).ok()?;
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.splitn(5, ';');
        if parts.next()? != "v1" {
            return None;
        }
        let from_global = MorphRect::parse_csv(parts.next()?)?;
        let return_pill_global = MorphRect::parse_csv(parts.next()?)?;
        let animate = match parts.next()?.trim() {
            "1" | "true" => true,
            "0" | "false" => false,
            _ => return None,
        };
        let sock = parts.next()?.trim();
        if sock.is_empty() || sock.contains('\n') || sock.contains('\0') {
            return None;
        }
        Some(Self {
            from_global,
            return_pill_global,
            animate,
            socket_path: PathBuf::from(sock),
        })
    }
}

/// Persistent client connection back to ReIsland's per-launch Unix socket.
pub struct IslandMorphChannel {
    stream: Option<UnixStream>,
    hide_sent: bool,
    reveal_sent: bool,
}

impl IslandMorphChannel {
    pub fn connect(path: &Path) -> Option<Self> {
        let stream = UnixStream::connect(path).ok()?;
        let _ = stream.set_write_timeout(Some(Duration::from_millis(30)));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(30)));
        Some(Self {
            stream: Some(stream),
            hide_sent: false,
            reveal_sent: false,
        })
    }

    /// Drop the IPC connection early (for example when detaching into a floating
    /// window) so ReIsland stops waiting for a reverse morph and restores its pill.
    pub fn disconnect(&mut self) {
        if let Some(stream) = self.stream.take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Tell ReIsland that ReCircles has mapped its overlay at the exact island rect
    /// and ReIsland should become invisible immediately.
    pub fn notify_hide(&mut self) {
        if self.hide_sent {
            return;
        }
        self.hide_sent = true;
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.write_all(b"hide\n");
            let _ = stream.flush();
        }
    }

    /// Tell ReIsland we are beginning the reverse close morph and query its live
    /// resting compact pill rect in global logical coordinates.
    pub fn request_closing(&mut self) -> Option<MorphRect> {
        let stream = self.stream.as_mut()?;
        let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(30)));
        stream.write_all(b"closing\n").ok()?;
        stream.flush().ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        MorphRect::parse_pill_reply(&line)
    }

    /// Tell ReIsland that our close morph has arrived at the pill rect and wait
    /// briefly for ReIsland's first revealed frame acknowledgement so the swap
    /// has zero blank frame.
    pub fn notify_reveal_and_wait(&mut self) {
        if self.reveal_sent {
            return;
        }
        self.reveal_sent = true;
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(55)));
        if stream.write_all(b"reveal\n").is_ok() && stream.flush().is_ok() {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reisland_morph_env_and_pill_reply() {
        let raw = "v1;960.00,146.00,372.00,268.00,24.00;960.00,37.00,86.00,50.00,25.00;1;/run/user/1000/reisland/morph-1.sock";
        let cfg = IslandMorphConfig::parse(raw).expect("valid morph env");
        assert!(cfg.animate);
        assert_eq!(cfg.from_global.cx, 960.0);
        assert_eq!(cfg.from_global.width, 372.0);
        assert_eq!(cfg.return_pill_global.height, 50.0);
        assert_eq!(
            cfg.socket_path,
            PathBuf::from("/run/user/1000/reisland/morph-1.sock")
        );

        let reply = MorphRect::parse_pill_reply("pill 840.50 37.00 92.00 50.00 25.00\n").unwrap();
        assert_eq!(reply.cx, 840.5);
        assert_eq!(reply.width, 92.0);
        assert!(IslandMorphConfig::parse("v2;bad").is_none());
    }

    #[test]
    fn unix_socket_handshake_hide_closing_and_reveal_round_trip() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let path = std::env::temp_dir().join(format!(
            "recircles-morph-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind test unix socket");

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read hide");
            assert_eq!(line.trim(), "hide");

            line.clear();
            reader.read_line(&mut line).expect("read closing");
            assert_eq!(line.trim(), "closing");
            stream
                .write_all(b"pill 960.0 37.0 88.0 50.0 25.0\n")
                .expect("write pill");
            stream.flush().expect("flush pill");

            line.clear();
            reader.read_line(&mut line).expect("read reveal");
            assert_eq!(line.trim(), "reveal");
            stream.write_all(b"revealed\n").expect("write revealed");
            stream.flush().expect("flush revealed");
        });

        let mut ch = IslandMorphChannel::connect(&path).expect("connect test socket");
        ch.notify_hide();
        // Idempotent second call must not send a duplicate line.
        ch.notify_hide();
        let pill = ch.request_closing().expect("pill reply");
        assert!((pill.cx - 960.0).abs() < 1e-6);
        assert!((pill.width - 88.0).abs() < 1e-6);
        ch.notify_reveal_and_wait();

        server.join().expect("server thread finished");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn disconnect_closes_socket_immediately_for_reisland_recovery() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;

        let path = std::env::temp_dir().join(format!(
            "recircles-morph-disconnect-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind test unix socket");

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).expect("read until eof");
            assert_eq!(buf, b"hide\n");
        });

        let mut ch = IslandMorphChannel::connect(&path).expect("connect test socket");
        ch.notify_hide();
        ch.disconnect();
        assert!(ch.request_closing().is_none());
        ch.notify_reveal_and_wait();

        server.join().expect("server thread finished");
        let _ = std::fs::remove_file(&path);
    }
}
