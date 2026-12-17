//! Клієнт Hik-Connect: вхід, список пристроїв, адреси.
//!
//! API хмари неофіційний: відомості — з версії застосунку на Go (гілка `main`) і відкритої
//! бібліотеки `tomasbedrich/hikconnect`. Хмара віддає адреси пристроїв для прямого RTSP, а
//! для пристроїв за NAT — відео через ретранслятор VTM/VTDU (`vtm`, `relay`).

mod client;
mod device;
mod error;
pub mod ps;
pub mod records;
pub mod relay;
mod shape;
pub mod sync;
pub mod video;
pub mod vtm;

pub use client::{
    Client, Config, DEFAULT_BASE_URL, MAX_PAGES, PAGE_LIMIT, STREAM_TRUSTED_DOMAINS, Session,
    TRUSTED_DOMAINS, new_feature_code,
};
pub use device::{
    Address, Channel, DEFAULT_HTTP_PORT, DEFAULT_RTSP_PORT, Device, Target, TargetKind, mask_tail,
    parse_page as parse_devices,
};
pub use error::HikConnectError;
pub use serde_json::Value;
pub use shape::shape;
