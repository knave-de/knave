//! Villain, a deliberately small Smithay compositor.
//!
//! Winit runs nested in a desktop; the TTY backend owns a Linux seat and output.
//! Both backends use the same Wayland protocol and workspace state.

mod appearance;
mod backend_selection;
mod capture;
mod capture_sources;
mod capture_window;
mod color_management;
mod color_pipeline;
mod config;
mod cursor;
mod dispatch;
mod drm_hdr;
mod ext_workspace;
mod focus;
mod foreign_toplevel;
mod frame_clock;
mod game_mode;
mod gamma_control;
mod gesture_test;
mod gestures;
mod handlers;
mod heap;
mod idle;
mod input_devices;
mod input_method;
mod ipc;
mod keybinds;
mod layer_shell;
mod motion;
mod night_light;
mod output_layout;
mod output_management;
mod output_pair;
mod output_power;
mod overview_motion;
mod overview_render;
mod pointer_capture;
mod preview;
#[cfg(test)]
mod protocol_tests;
mod render;
mod screenshot;
mod screenshot_notification;
mod security_context;
mod session;
mod session_lock;
mod shutdown;
mod split_grab;
mod state;
mod tablet_touch;
mod tearing_control;
mod tty;
mod virtual_keyboard;
mod vrr;
mod window_grab;
mod workspace_motion;
mod workspace_navigation;
mod workspaces;
mod xdg_activation;
mod xdg_dialog;
mod xdg_foreign;
mod xdg_toplevel_icon;
mod xwayland;

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
use state::Villain;

/// Validate a configuration as strictly as a compositor start or reload does.
pub fn check_config(document: knave_config::ConfigDocument) -> Result<(), String> {
    config::RuntimeConfig::check(document).map_err(|error| error.to_string())
}

/// Report the DRM device a supervised compositor would open for this backend.
pub fn direct_device_for_backend(
    backend: &knave_config::SessionBackend,
) -> Option<std::path::PathBuf> {
    let direct = match backend {
        knave_config::SessionBackend::Auto => backend_selection::default_is_direct(),
        knave_config::SessionBackend::Tty => true,
        knave_config::SessionBackend::Winit => false,
    };
    if !direct {
        return None;
    }
    let seat = std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".into());
    tty::device_for_seat(&seat).ok().flatten()
}

fn unrestrict_application_egl(command: &mut std::process::Command) {
    use knave_desktop_api::{
        AUTO_EGL_VENDOR, AUTO_MESA_BO_REUSE, EGL_VENDOR_FILENAMES, MESA_BO_REUSE,
    };
    if std::env::var_os(AUTO_EGL_VENDOR).is_some() {
        command
            .env_remove(AUTO_EGL_VENDOR)
            .env_remove(EGL_VENDOR_FILENAMES);
    }
    if std::env::var_os(AUTO_MESA_BO_REUSE).is_some() {
        command
            .env_remove(AUTO_MESA_BO_REUSE)
            .env_remove(MESA_BO_REUSE);
    }
}

pub fn run(args: impl IntoIterator<Item = String>) -> Result<(), Box<dyn std::error::Error>> {
    init_logging();

    let args: Vec<_> = args.into_iter().collect();
    let direct = match args.as_slice() {
        [] => backend_selection::default_is_direct(),
        [arg] if arg == "--tty" => true,
        [arg] if arg == "--winit" => false,
        [arg] if arg == "--help" => {
            println!(
                "knave --internal compositor [--tty | --winit]\nDefault: Winit inside a desktop, DRM/KMS from a TTY."
            );
            return Ok(());
        }
        _ => return Err("usage: knave --internal compositor [--tty | --winit]".into()),
    };
    tracing::info!(
        backend = if direct { "tty" } else { "winit" },
        "selected backend"
    );
    // Parse options before creating sockets so --help works without a session.
    let mut event_loop: EventLoop<'static, Villain> = EventLoop::try_new()?;
    shutdown::install(&mut event_loop)?;
    let display = Display::new()?;
    let config = config::RuntimeConfig::load()?;
    let mut state = Villain::new(&mut event_loop, display, config);
    let _socket_cleanup = session::SocketCleanup::new(&state.socket_name);
    state.owns_session = direct;
    let requested = std::mem::take(&mut state.config.keyboard);
    match state.apply_keyboard(&requested) {
        Ok(()) => state.config.keyboard = requested,
        Err(error) => tracing::warn!(%error,"using default keyboard"),
    }
    state.arm_idle();
    session::prepare_environment(&mut state);
    xwayland::init(&mut state);
    if direct {
        tty::init(&mut event_loop, &mut state)?;
    } else {
        render::init_winit(&mut event_loop, &mut state)?;
    }
    if direct {
        session::activate(&mut state, true);
    }

    let _gesture_test = if !direct {
        gesture_test::install(&mut state)?
    } else {
        None
    };
    tracing::info!(socket = ?state.socket_name, "Villain is ready");
    if direct {
        tracing::info!("submitting initial direct TTY frame");
    }
    state.render_if_needed();
    if direct {
        tracing::info!("initial direct TTY frame request completed");
    }
    event_loop.run(None, &mut state, |state| {
        state.maintain_swipe();
        state.reap_children();
        tty::reconcile_if_needed(state);
        state.space.refresh();
        state.update_inhibition();
        state.popups.cleanup();
        state.publish_desktop_state();
        let _ = state.display_handle.flush_clients();
        state.render_if_needed();
    })?;

    state.cancel_swipe(0);
    state.cancel_workspace_motion();
    shutdown::reset();
    Ok(())
}

fn init_logging() {
    let subscriber = tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "villain=info".into()),
    );
    subscriber.init();
}
