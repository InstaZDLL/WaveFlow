//! What `run` hands to the builder, kept out of the assembly itself: the
//! pre-flights that run before the builder exists, the `setup` hook, the
//! tray, and the window and run-event handlers.

#[cfg(test)]
mod csp_tests;
mod events;
mod fatal;
mod preflight;
pub(crate) mod resume_point;
mod setup;
mod tls;
mod tray;
mod window;

pub(crate) use events::{on_run_event, on_second_instance, on_window_event};
#[cfg(target_os = "linux")]
pub(crate) use preflight::{
    preflight_appimage_gstreamer, preflight_file_dialogs, preflight_gstreamer_asset_plugin,
};
pub(crate) use preflight::{preflight_render_mode, preflight_schema_guard};
pub(crate) use setup::setup;
pub(crate) use tls::install_crypto_provider;
pub(crate) use window::restore_bounds_and_reveal;
