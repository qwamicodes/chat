//! What a composer chip carries, and a comment riding in a chip's reference.
use gpui::SharedString;
use std::path::PathBuf;

/// A chip in the composer: a file, folder, symbol or snippet.
#[derive(Clone, Debug, PartialEq)]
pub struct FileMention {
    pub label: String,
    /// What the agent receives in the mention's place: a path, or a snippet.
    pub sent: String,
    /// A one-line reference kept in the transcript's chip.
    pub reference: String,
    /// The icon drawn in the chip, by kind of file.
    pub icon: SharedString,
    /// A picture to show while the chip is hovered: an image file, or a
    /// page annotation's screenshot.
    pub image: Option<PathBuf>,
}

/// A comment on part of the transcript or on lines of code: what it's about,
/// what was said, and, for the transcript, where the part is, so it stays
/// marked after the message goes. It rides in its chip's reference, which the
/// transcript keeps, so nothing else has to remember it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Comment {
    /// The quoted text, or the lines' reference (`Sprite.swift:44–47`).
    pub about: String,
    pub text: String,
    /// The quoted span's ends in the thread's transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<(crate::select::Point2, crate::select::Point2)>,
}

const COMMENT: &str = "comment:";
/// The longest quote a comment keeps, for its hover card.
pub const ABOUT: usize = 400;

impl Comment {
    /// As a chip's reference. Escaped so a Markdown link target, which turns
    /// backslashes, entities and angle brackets into something else, keeps it whole.
    pub fn reference(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_default();
        let mut out = String::from(COMMENT);
        for b in json.bytes() {
            if b.is_ascii_alphanumeric() || b" -_.,:;!?'\"(){}=+*/#@$^~|".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    /// The comment a chip's reference holds, if it's a comment's.
    pub fn from_reference(reference: &str) -> Option<Self> {
        let rest = reference.strip_prefix(COMMENT)?.as_bytes();
        let mut bytes = Vec::with_capacity(rest.len());
        let mut i = 0;
        while i < rest.len() {
            if rest[i] == b'%' && i + 2 < rest.len() {
                let hex = std::str::from_utf8(&rest[i + 1..i + 3]).ok()?;
                bytes.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            } else {
                bytes.push(rest[i]);
                i += 1;
            }
        }
        serde_json::from_slice(&bytes).ok()
    }
}

