//! ArchiveBot Viewer: a browsable index of ArchiveBot's WARCs on the
//! Internet Archive.
//!
//! The viewer downloads item and file listings from the Internet Archive
//! into a local SQLite database (compatible with the original Python
//! viewer's) and serves pages to browse and search it.

pub mod api;
pub mod database;
pub mod web;
