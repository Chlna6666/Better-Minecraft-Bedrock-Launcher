pub mod api;
mod integrity;
pub mod manager;
mod md5;
mod multi;
mod progress_ranges;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod resumable;
mod single;
pub(crate) mod verified;
pub mod wu_client;

pub(crate) use integrity::verify_download_integrity;
