//! Клієнт Hik-Connect: вхід, список пристроїв, адреси.
//!
//! API хмари неофіційний: відомості — з версії застосунку на Go (гілка `main`) і відкритої
//! бібліотеки `tomasbedrich/hikconnect`. Хмара віддає лише адреси пристроїв; відео йде
//! напряму по RTSP, тож пристрій має бути доступний за однією з адрес.

mod client;
mod device;
mod error;
mod shape;
pub mod sync;

pub use client::{
    Client, Config, DEFAULT_BASE_URL, MAX_PAGES, PAGE_LIMIT, Session, TRUSTED_DOMAINS,
    new_feature_code,
};
pub use device::{
    Address, Channel, DEFAULT_HTTP_PORT, DEFAULT_RTSP_PORT, Device, Target, TargetKind, mask_tail,
    parse_page as parse_devices,
};
pub use error::HikConnectError;
pub use serde_json::Value;
pub use shape::shape;
