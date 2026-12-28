//! Daily Brief: a morning briefing built from keyless public APIs.
//!
//! The same library runs on Windows, Linux and Android. It fetches the sources
//! in parallel, renders one standalone HTML page, and tells the user it is ready.

pub mod android;
pub mod claude;
pub mod cli;
pub mod commands;
pub mod compose;
pub mod config;
pub mod dates;
pub mod feed;
pub mod icon;
pub mod location;
pub mod markdown;
pub mod net;
pub mod page;
pub mod platform;
pub mod previews;
pub mod process;
pub mod proxy;
pub mod sources;
pub mod text;
pub mod url;
#[cfg(windows)]
pub mod windows;

mod data {
    pub mod codepages;
}
