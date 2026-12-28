//! The page every brief is drawn on: Apple's Human Interface Guidelines dark
//! layout, with the system font so that opening it never touches the network.

use crate::dates::now_stamp;
use crate::markdown::inline;
use crate::platform::App;
use crate::text::esc;

const TEMPLATE: &str = include_str!("page.html");

/// The phone app has its own bar with a refresh button, so the page there drops
/// this row and does not stick its header under a second one.
const NAV: &str = concat!(
    r#"<div class="nav-row">"#,
    r#"<a class="nav-btn" id="refresh" href="dailybrief:refresh" target="_self" "#,
    r#"title="Regenerate today's brief">Refresh</a></div>"#
);

/// Fill the template. `subtitle` and `body` are already HTML.
pub fn render(app: &App, heading: &str, subtitle: &str, body: &str) -> String {
    let heading = esc(heading);
    let mut out = String::with_capacity(TEMPLATE.len() + body.len() + 256);
    // Odd pieces are names, and values are never scanned for names themselves.
    for (i, piece) in TEMPLATE.split("%%").enumerate() {
        match piece {
            "title" if i % 2 == 1 => {
                out += "Daily Brief - ";
                out += &heading;
            }
            "generated" if i % 2 == 1 => out += &now_stamp(),
            "sticky" if i % 2 == 1 => out += if app.android { "" } else { " sticky" },
            "nav" if i % 2 == 1 => out += if app.android { "" } else { NAV },
            "heading" if i % 2 == 1 => out += &heading,
            "subtitle" if i % 2 == 1 => out += subtitle,
            "body" if i % 2 == 1 => out += body,
            text => out += text,
        }
    }
    out
}

/// Prose in the same frame: Claude's briefs, error pages and `render-last`.
pub fn render_prose(app: &App, heading: &str, lede: &str, html: &str, status: &[&str]) -> String {
    let subtitle = if lede.is_empty() { String::new() } else { format!("<p>{}</p>", inline(lede)) };
    let status: Vec<String> = status.iter().filter(|s| !s.is_empty()).map(|s| esc(s)).collect();
    let mut body = format!(r#"<section><div class="prose">{html}</div></section>"#);
    if !status.is_empty() {
        body += &format!(r#"<section><p class="status">{}</p></section>"#, status.join(" · "));
    }
    render(app, heading, &subtitle, &body)
}
