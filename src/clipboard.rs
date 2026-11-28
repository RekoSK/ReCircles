use gtk::gdk_pixbuf::{self, Pixbuf, PixbufLoader, prelude::*};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardKind {
    Text,
    Image {
        format: String,
        dimensions: String,
        size: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardItem {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub raw_preview: String,
    pub kind: ClipboardKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardEntry {
    Item(ClipboardItem),
    ClearHistory,
    ConfirmClear,
    CancelClear,
}

impl ClipboardEntry {
    pub fn label(&self) -> &str {
        match self {
            Self::Item(item) => &item.label,
            Self::ClearHistory => "Clear Clipboard History",
            Self::ConfirmClear => "Clear All",
            Self::CancelClear => "Cancel",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Item(item) => &item.detail,
            Self::ClearHistory => "Delete all saved clipboard entries",
            Self::ConfirmClear => "Permanently wipe cliphist history",
            Self::CancelClear => "Keep clipboard history",
        }
    }

    pub fn is_image(&self) -> bool {
        matches!(
            self,
            Self::Item(ClipboardItem {
                kind: ClipboardKind::Image { .. },
                ..
            })
        )
    }

    pub fn image_id(&self) -> Option<&str> {
        match self {
            Self::Item(item) if matches!(item.kind, ClipboardKind::Image { .. }) => Some(&item.id),
            _ => None,
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        let terms: Vec<&str> = q.split_whitespace().collect();
        match self {
            Self::Item(item) => {
                let hay_label = item.label.to_ascii_lowercase();
                let hay_detail = item.detail.to_ascii_lowercase();
                let hay_raw = item.raw_preview.to_ascii_lowercase();
                let kind_tag = match &item.kind {
                    ClipboardKind::Image { .. } => "image picture photo",
                    ClipboardKind::Text => "text",
                };
                terms.iter().all(|t| {
                    hay_label.contains(t)
                        || hay_detail.contains(t)
                        || hay_raw.contains(t)
                        || kind_tag.contains(t)
                })
            }
            Self::ClearHistory => {
                let hay = "clear clipboard history wipe delete";
                terms.iter().all(|t| hay.contains(t))
            }
            Self::ConfirmClear => {
                let hay = "clear all confirm";
                terms.iter().all(|t| hay.contains(t))
            }
            Self::CancelClear => {
                let hay = "cancel back";
                terms.iter().all(|t| hay.contains(t))
            }
        }
    }
}

/// Parses `[[ binary data 45 KiB png 800x600 ]]` produced by `cliphist list`.
fn parse_binary_preview(preview: &str) -> Option<ClipboardKind> {
    let inner = preview
        .trim()
        .strip_prefix("[[ binary data ")?
        .strip_suffix(" ]]")?
        .trim();
    let tokens: Vec<&str> = inner.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let mut format = String::new();
    let mut dimensions = String::new();
    let mut size_parts = Vec::new();
    for tok in &tokens {
        let lower = tok.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tiff" | "avif" | "svg"
        ) {
            format = lower.to_ascii_uppercase();
        } else if tok.contains('x')
            && tok
                .split_once('x')
                .is_some_and(|(w, h)| !w.is_empty() && !h.is_empty() && w.chars().all(|c| c.is_ascii_digit()) && h.chars().all(|c| c.is_ascii_digit()))
        {
            dimensions = (*tok).to_owned();
        } else {
            size_parts.push(*tok);
        }
    }
    if format.is_empty() && dimensions.is_empty() {
        return None;
    }
    Some(ClipboardKind::Image {
        format: if format.is_empty() {
            "IMAGE".into()
        } else {
            format
        },
        dimensions,
        size: size_parts.join(" "),
    })
}

pub fn parse_cliphist_list(stdout: &str) -> Vec<ClipboardItem> {
    let mut items = Vec::new();
    for line in stdout.lines() {
        let Some((id_raw, preview_raw)) = line.split_once('\t') else {
            continue;
        };
        let id = id_raw.trim();
        if id.is_empty() {
            continue;
        }
        let preview = preview_raw.trim();
        if let Some(kind) = parse_binary_preview(preview) {
            let (label, detail) = match &kind {
                ClipboardKind::Image {
                    format,
                    dimensions,
                    size,
                } => {
                    let lbl = if dimensions.is_empty() {
                        format!("Image ({format})")
                    } else {
                        format!("Image {dimensions}")
                    };
                    let mut parts = Vec::new();
                    parts.push(format.as_str());
                    if !size.is_empty() {
                        parts.push(size.as_str());
                    }
                    (lbl, parts.join(" · "))
                }
                ClipboardKind::Text => unreachable!(),
            };
            items.push(ClipboardItem {
                id: id.to_owned(),
                label,
                detail,
                raw_preview: preview.to_owned(),
                kind,
            });
        } else {
            let collapsed: String = preview.split_whitespace().collect::<Vec<_>>().join(" ");
            let char_count = collapsed.chars().count();
            let mut label: String = collapsed.chars().take(54).collect();
            if char_count > 54 {
                label.push('…');
            }
            if label.is_empty() {
                label = "(empty)".into();
            }
            let detail = format!("{char_count} chars");
            items.push(ClipboardItem {
                id: id.to_owned(),
                label,
                detail,
                raw_preview: preview.to_owned(),
                kind: ClipboardKind::Text,
            });
        }
    }
    items
}

pub fn list() -> Result<Vec<ClipboardItem>, String> {
    let output = Command::new("cliphist")
        .arg("list")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                "Install cliphist and wl-clipboard for clipboard history".to_owned()
            } else {
                format!("Could not run cliphist: {err}")
            }
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            format!("cliphist list failed ({})", output.status)
        } else {
            format!("cliphist list failed: {msg}")
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_cliphist_list(&stdout))
}

pub fn decode_bytes(id: &str) -> Result<Vec<u8>, String> {
    let output = Command::new("cliphist")
        .arg("decode")
        .arg(id)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Could not run cliphist decode: {err}"))?;
    if !output.status.success() {
        return Err(format!("cliphist decode failed ({})", output.status));
    }
    Ok(output.stdout)
}

pub fn thumbnail_from_bytes(bytes: &[u8], max_size: i32) -> Option<Pixbuf> {
    let loader = PixbufLoader::new();
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    let pixbuf = loader.pixbuf()?;
    let w = pixbuf.width();
    let h = pixbuf.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let max_dim = w.max(h);
    if max_dim <= max_size {
        return Some(pixbuf);
    }
    let scale = f64::from(max_size) / f64::from(max_dim);
    let nw = ((f64::from(w) * scale).round() as i32).max(1);
    let nh = ((f64::from(h) * scale).round() as i32).max(1);
    pixbuf.scale_simple(nw, nh, gdk_pixbuf::InterpType::Bilinear)
}

pub fn copy_to_clipboard(id: &str) -> Result<(), String> {
    let data = decode_bytes(id)?;
    let mut child = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                "Install wl-clipboard (wl-copy) to copy clipboard items".to_owned()
            } else {
                format!("Could not run wl-copy: {err}")
            }
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&data)
            .map_err(|err| format!("Could not write to wl-copy: {err}"))?;
    }
    let status = child
        .wait()
        .map_err(|err| format!("wl-copy wait failed: {err}"))?;
    if !status.success() {
        return Err(format!("wl-copy exited with {status}"));
    }
    Ok(())
}

pub fn delete_entry(id: &str) -> Result<(), String> {
    let mut child = Command::new("cliphist")
        .arg("delete")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Could not run cliphist delete: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let line = format!("{id}\t\n");
        stdin
            .write_all(line.as_bytes())
            .map_err(|err| format!("Could not send entry id to cliphist delete: {err}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("cliphist delete failed: {err}"))?;
    if !output.status.success() {
        let msg = String::from_utf8_lossy(&output.stderr);
        let msg = msg.trim();
        return Err(if msg.is_empty() {
            format!("cliphist delete failed ({})", output.status)
        } else {
            format!("cliphist delete failed: {msg}")
        });
    }
    Ok(())
}

pub fn clear_history() -> Result<(), String> {
    let status = Command::new("cliphist")
        .arg("wipe")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| format!("Could not run cliphist wipe: {err}"))?;
    if !status.success() {
        return Err(format!("cliphist wipe failed ({status})"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_and_binary_image_entries() {
        let raw = "\
4285\thello   world\n\
4284\t[[ binary data 45 KiB png 1920x1080 ]]\n\
4283\t[[ binary data 12 KiB jpeg 640x480 ]]\n\
invalid-line-without-tab\n";
        let items = parse_cliphist_list(raw);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id, "4285");
        assert_eq!(items[0].label, "hello world");
        assert_eq!(items[0].kind, ClipboardKind::Text);

        assert_eq!(items[1].id, "4284");
        assert_eq!(items[1].label, "Image 1920x1080");
        assert_eq!(items[1].detail, "PNG · 45 KiB");
        assert!(matches!(items[1].kind, ClipboardKind::Image { .. }));

        assert_eq!(items[2].id, "4283");
        assert_eq!(items[2].label, "Image 640x480");
        assert_eq!(items[2].detail, "JPEG · 12 KiB");
    }
}
