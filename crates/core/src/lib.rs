//! Platform-independent camera server.
//!
//! A front end (Android app, PC/router binary) creates a [`Hub`], pushes media
//! into it, implements [`Device`] for camera controls and runs [`server::serve`].
#![forbid(unsafe_code)]

pub mod audio;
pub mod config;
pub mod hub;
pub mod media;
pub mod motion;
pub mod onvif;
pub mod record;
pub mod rtsp;
pub mod server;
pub mod state;
pub mod tls;
pub mod video;

pub use config::Config;
pub use hub::{Demand, Hub, MediaKind, Subscription};
pub use state::{Command, Device, State};
