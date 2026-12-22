// Modified by ibis inc. for ibisOffice (2026-12-22, #349): add Fcitx5 D-Bus IME client for X11 inline preedit.
// Modified by ibis inc. for ibisOffice (2026-12-22, #472): add XSETTINGS v0.5 parser for X11 display scaling.
mod client;
mod clipboard;
mod display;
mod event;
mod fcitx5;
mod window;
mod xim_handler;
mod xsettings;

pub(crate) use client::*;
pub(crate) use display::*;
pub(crate) use event::*;
pub(crate) use window::*;
pub(crate) use xim_handler::*;
