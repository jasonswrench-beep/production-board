//! The board's image library: pictures (book covers and the like) that can
//! go with a post. The files themselves live on the server, in the data
//! folder's media/ directory, named by their SHA-256; the board file keeps a
//! record of each, which syncs like the other records.
//!
//! Sync rules: only the server makes a record, when it receives the file.
//! After that a copy anywhere can rename it, change its tags or remove it, and
//! the most recent edit wins. The file never changes.

use crate::store::Board;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Largest image accepted, in bytes.
pub const MAX_BYTES: usize = 7 * 1024 * 1024;
const MAX_ITEMS: usize = 500;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaItem {
    pub id: String,
    pub name: String,
    /// The stored file's name: <sha256>.<ext>.
    pub file: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
    /// Who it belongs to, e.g. pen names; an agent limited to some tags sees
    /// only images carrying one of them.
    pub tags: Vec<String>,
    pub added_at: String,
    pub added_where: String,
    pub updated_at: String,
    pub deleted: bool,
}

fn clip(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n { t.to_string() } else { t.chars().take(n).collect() }
}

fn later(a: &str, b: &str) -> bool {
    match (chrono::DateTime::parse_from_rfc3339(a), chrono::DateTime::parse_from_rfc3339(b)) {
        (Ok(x), Ok(y)) => x > y,
        (Ok(_), Err(_)) => true,
        _ => false,
    }
}

pub fn clean_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags.iter().map(|t| clip(t, 60)).filter(|t| !t.is_empty()) {
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&t)) && out.len() < 10 {
            out.push(t);
        }
    }
    out
}

/// The image type, from the file's first bytes: (mime, extension).
pub fn sniff(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(("image/png", "png"))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", "jpg"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(("image/gif", "gif"))
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("image/webp", "webp"))
    } else {
        None
    }
}

/// A file name is only ever <64 hex>.<ext>, so it can't point elsewhere.
pub fn safe_file(name: &str) -> bool {
    let Some((h, ext)) = name.split_once('.') else { return false };
    h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()) && matches!(ext, "png" | "jpg" | "gif" | "webp")
}

/// The server records a file it has stored. The same file twice is one item.
pub fn add(b: &mut Board, sha256: &str, ext: &str, mime: &str, size: u64, name: &str, tags: &[String], place: &str) -> Result<MediaItem, String> {
    if let Some(m) = b.media.iter_mut().find(|m| m.sha256 == sha256) {
        if m.deleted {
            m.deleted = false;
            m.name = clip(name, 120);
            m.tags = clean_tags(tags);
            m.updated_at = crate::agents::now_stamp();
        }
        return Ok(m.clone());
    }
    if b.media.iter().filter(|m| !m.deleted).count() >= MAX_ITEMS {
        return Err(format!("The library already has {MAX_ITEMS} images. Remove some first."));
    }
    let now = crate::agents::now_stamp();
    let m = MediaItem {
        id: format!("img-{}", &sha256[..12]),
        name: if name.trim().is_empty() { "Image".into() } else { clip(name, 120) },
        file: format!("{sha256}.{ext}"),
        mime: mime.into(),
        size,
        sha256: sha256.into(),
        tags: clean_tags(tags),
        added_at: now.clone(),
        added_where: if place == "web" { "web".into() } else { "desktop".into() },
        updated_at: now,
        deleted: false,
    };
    b.media.push(m.clone());
    Ok(m)
}

/// Rename an image or change its tags.
pub fn update(b: &mut Board, id: &str, name: &str, tags: &[String]) -> Result<(), String> {
    let m = b.media.iter_mut().find(|m| m.id == id && !m.deleted).ok_or("That image is no longer in the library.")?;
    if !name.trim().is_empty() {
        m.name = clip(name, 120);
    }
    m.tags = clean_tags(tags);
    m.updated_at = crate::agents::now_stamp();
    Ok(())
}

/// Take an image out of the library. Posts already sent keep their copy.
pub fn remove(b: &mut Board, id: &str) -> Result<(), String> {
    let m = b.media.iter_mut().find(|m| m.id == id && !m.deleted).ok_or("That image is no longer in the library.")?;
    m.deleted = true;
    m.updated_at = crate::agents::now_stamp();
    Ok(())
}

/// Bring in a client's edits. A client can't make a new item: only the
/// server, which has the file, can.
pub fn absorb_pushed(b: &mut Board, items: &[MediaItem]) {
    for inc in items {
        if let Some(m) = b.media.iter_mut().find(|m| m.id == inc.id) {
            if later(&inc.updated_at, &m.updated_at) {
                m.name = clip(&inc.name, 120);
                m.tags = clean_tags(&inc.tags);
                m.deleted = inc.deleted;
                m.updated_at = inc.updated_at.clone();
            }
        }
    }
}

pub fn visible<'a>(b: &'a Board, tags: Option<&'a Vec<String>>) -> impl Iterator<Item = &'a MediaItem> + 'a {
    b.media.iter().filter(move |m| !m.deleted && tags.is_none_or(|t| m.tags.iter().any(|x| t.iter().any(|y| y.eq_ignore_ascii_case(x)))))
}

pub fn payload(b: &Board) -> Value {
    json!(b.media.iter().filter(|m| !m.deleted).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_image_files_with_safe_names() {
        assert_eq!(sniff(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]), Some(("image/png", "png")));
        assert_eq!(sniff(b"<svg onload=alert(1)>"), None);
        assert!(safe_file(&format!("{}.png", "a".repeat(64))));
        assert!(!safe_file("../board.json"));
        assert!(!safe_file(&format!("{}.html", "a".repeat(64))));
    }
}
