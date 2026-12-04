//! Sans-IO session logic shared by the desktop station and the Android driver
//! (port of `hf_dsstv/session/`). No clock, thread, socket or audio lives here.
pub mod actions;
pub mod arq_config;
pub mod arq_sender;
pub mod common;
pub mod profile_select;
pub mod rate;
pub mod arq_receiver;
pub mod driver;
