//! MTRgraph (`mtrg`) core library.
//!
//! MTRgraph continuously traceroutes one IPv4 target and records the
//! round-trip time and loss of every hop. This crate holds the engine, the
//! append-only history format, the deterministic leaf utilities, and the
//! software-rendered UI. It is intentionally dependency-free.
//!
//! The binary crate is a thin wrapper around [`cli`]; everything else is
//! exposed here so unit and integration tests can exercise it without a
//! display or a network.
//!
//! # Safety
//!
//! The crate denies `unsafe` everywhere. OS-boundary work (Linux ICMP ping
//! sockets, Windows ICMP, Win32, X11, and shared OS helpers) opts in module by
//! module, only where no safe standard-library equivalent exists, with a
//! `SAFETY:` comment on every block, as described in `PURPOSE.md` §9.

#![deny(unsafe_code)]

pub mod cli;
pub mod config;
pub mod deferred;
pub mod engine;
pub mod history;
pub mod i18n;
pub mod model;
pub mod platform;
pub mod probe;
pub mod resolve;
pub mod state;
pub mod stats;
pub mod timefmt;
pub mod timeline;
pub mod ui;
pub mod util;
pub mod whois;
