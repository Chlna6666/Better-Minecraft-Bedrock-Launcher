#![doc = include_str!("../README.md")]
#![deny(missing_docs)]
#![allow(clippy::type_complexity)] // Not useful, GPUI makes heavy use of callbacks
#![allow(clippy::collapsible_else_if)] // False positives in platform specific code
#![allow(unused_mut)] // False positives in platform specific code

extern crate self as gpui;

#[macro_use]
mod input;
mod app;
mod fast;

mod animation;
mod assets;
/// Diagnostic snapshots and profiling data exposed by GPUI.
pub mod diagnostics;
mod element;
mod foundation;
mod geometry;
mod gestures;
#[cfg(gpui_hot_reload)]
mod hot_reload;
mod layout;
mod paint;
/// Interfaces used by native GPUI platform providers.
pub mod platform;
mod render_pipeline;
pub(crate) use paint::BackdropBlurDamagePlan;
mod resource_identity;
pub(crate) use resource_identity::RetainedChunkId;
#[cfg(test)]
pub(crate) use window::retained::PreparedRetainedQuadChunk;
mod primitives;
mod scene;
pub use primitives::*;
mod style;
mod text_system;
mod window;
#[doc(hidden)]
pub use window::element_work;

/// APIs used only by GPUI's Criterion benchmark targets.
#[cfg(feature = "bench-support")]
#[doc(hidden)]
pub mod benchmark;

#[cfg(doc)]
pub use app::ownership_and_data_flow as _ownership_and_data_flow;

#[cfg(any(test, feature = "test-support"))]
pub use app::test_support as test;
pub use foundation::prelude;

/// Do not touch, here be dragons for use by gpui_macros and such.
#[doc(hidden)]
pub mod private {
    pub use anyhow;
    pub use inventory;
    pub use schemars;
    pub use serde;
    pub use serde_json;
}

mod seal {
    /// A mechanism for restricting implementations of a trait to only those in GPUI.
    /// See: <https://predr.ag/blog/definitive-guide-to-sealed-traits-in-rust/>
    pub trait Sealed {}
}

pub use animation::*;
pub use anyhow::Result;
pub use app::*;
pub use assets::*;
pub use ctor::ctor;
pub(crate) use diagnostics::*;
pub use element::*;
pub use foundation::*;
pub use geometry::*;
pub use gestures::*;
#[cfg(feature = "bench-support")]
pub use gpui_macros::bench;
pub use gpui_macros::{AppContext, IntoElement, Render, VisualContext, register_action, test};
/// Subsecond entry points for hot-patching callbacks outside GPUI's render boundaries.
#[cfg(all(
    feature = "hot-reload",
    any(target_os = "windows", target_os = "linux", target_os = "macos")
))]
pub use subsecond;

/// Defines a Criterion benchmark group for functions annotated with `gpui::bench`.
#[cfg(feature = "bench-support")]
#[macro_export]
macro_rules! bench_group {
    ($($tokens:tt)*) => {
        criterion::criterion_group!($($tokens)*);
    };
}

/// Defines the entry point for GPUI Criterion benchmark groups.
#[cfg(feature = "bench-support")]
#[macro_export]
macro_rules! bench_main {
    ($($tokens:tt)*) => {
        criterion::criterion_main!($($tokens)*);
    };
}
pub use http_client;
pub use image;
pub use input::*;
pub use layout::{
    AvailableSpace, LayoutId, absolute_fill, center, h_stack, relative_fill, v_stack,
};
pub use platform::*;
pub use refineable::*;
pub use render_pipeline::*;
pub(crate) use scene::*;
pub use smol::Timer;
pub use style::*;
#[cfg(any(test, feature = "test-support"))]
pub use test::*;
pub use text_system::*;
pub use window::*;

pub(crate) use layout::TaffyLayoutEngine;
