use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

static NEWER_VERSION: OnceLock<Option<String>> = OnceLock::new();

pub(crate) fn record_release_check(version: Option<String>) {
    let _ = NEWER_VERSION.set(version);
}

pub(crate) fn about_version_line(accent: Color) -> Line<'static> {
    let newer = NEWER_VERSION.get().and_then(Option::as_deref);
    version_line(&about_info().version, newer, accent)
}

fn version_line<'a>(current: &'a str, newer: Option<&'a str>, accent: Color) -> Line<'a> {
    let spans = if let Some(newer) = newer {
        let style = Style::default().fg(accent);
        vec![
            Span::raw(current),
            Span::raw(" -> "),
            Span::styled(newer, style),
            Span::styled(" (new!)", style),
        ]
    } else {
        vec![Span::raw("v"), Span::raw(current)]
    };
    Line::from(spans).centered()
}

#[derive(Debug, Clone, Deserialize)]
pub struct BrailleImage {
    pub width: usize,
    pub height: usize,
    pub art: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AboutInfo {
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub links: BTreeMap<String, String>,
    #[serde(default)]
    pub braille_images: Vec<BrailleImage>,
}

pub fn about_info() -> &'static AboutInfo {
    static INFO: OnceLock<AboutInfo> = OnceLock::new();
    INFO.get_or_init(|| {
        let raw = include_str!("../../../about/about.toml");
        let mut info = toml::from_str(raw).unwrap_or_else(|_| AboutInfo {
            description: String::new(),
            version: String::new(),
            links: BTreeMap::new(),
            braille_images: Vec::new(),
        });
        info.version = env!("CARGO_PKG_VERSION").to_string();
        info
    })
}

#[cfg(test)]
mod tests;
