//! Code both NeatLive apps use: saved follows, history and settings
//! (`store`, with secrets encrypted by `secret`), device sync, picture
//! loading, play-line hints, and the small formatting rules the screens share.

pub mod clock;
pub mod fmt;
pub mod images;
pub mod lines;
pub mod secret;
pub mod shield;
pub mod store;
pub mod sync;

#[cfg(test)]
mod release_privacy_tests;
