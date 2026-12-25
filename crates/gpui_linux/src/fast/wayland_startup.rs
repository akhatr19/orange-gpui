//! Wayland discovery runs on a worker. One ordinary calloop run drives startup
//! and later mode changes; there is no nested dispatch or thread-local handoff.
use crate::linux::LinuxPlatform;
#[cfg(feature = "wayland")]
use crate::linux::{WaylandClientStatePtr, detect_compositor_gpu, wayland_socket_path};
#[cfg(feature = "wayland")]
use gpui::{GraphicalEnvironment, WindowingRequest};
use gpui_util::ResultExt as _;
#[cfg(feature = "wayland")]
use std::{cell::RefCell, os::unix::net::UnixStream, rc::Rc};
#[cfg(feature = "wayland")]
use wayland_client::{
    Connection, EventQueue,
    globals::{GlobalList, registry_queue_init},
};

#[cfg(feature = "wayland")]
pub(crate) type Prepared = (
    Connection,
    GlobalList,
    EventQueue<WaylandClientStatePtr>,
    Option<gpui_wgpu::CompositorGpuHint>,
);
#[cfg(feature = "wayland")]
#[derive(Default, Clone)]
pub(crate) struct Startup {
    #[cfg(feature = "wayland")]
    state: Rc<RefCell<Preparation>>,
}
#[cfg(feature = "wayland")]
#[derive(Default)]
struct Preparation {
    generation: u64,
    pending: bool,
    environment: Option<GraphicalEnvironment>,
    ready: Option<anyhow::Result<Prepared>>,
}

pub(crate) fn run(platform: &LinuxPlatform, on_finish_launching: Box<dyn FnOnce()>) {
    let mut event_loop = platform
        .event_loop
        .borrow_mut()
        .take()
        .expect("App is already running");
    let mut launch = Some(on_finish_launching);
    #[cfg(feature = "wayland")]
    let waiting = begin_initial(platform);
    #[cfg(not(feature = "wayland"))]
    let waiting = false;
    if !waiting {
        platform.connect_initially();
        launch.take().expect("launch callback")();
    }
    event_loop
        .run(None, &mut (), |_| {
            if launch.is_some() {
                #[cfg(feature = "wayland")]
                if platform.fast_startup.state.borrow().ready.is_none() {
                    return;
                }
                platform.connect_initially();
                launch.take().expect("launch callback")();
            }
            platform.apply_pending_mode();
        })
        .log_err();
    #[cfg(feature = "wayland")]
    cancel(&platform.fast_startup);
    let quit = platform.with_common(|common| common.callbacks.quit.take());
    if let Some(mut quit) = quit {
        quit();
    }
    #[cfg(feature = "x11")]
    crate::linux::wait_for_clipboard_handovers();
}
#[cfg(feature = "wayland")]
fn begin_initial(platform: &LinuxPlatform) -> bool {
    let request = platform.initial_windowing.borrow();
    let environment = match request.as_ref() {
        Some(WindowingRequest::Headless) => return false,
        Some(WindowingRequest::Windowed(environment)) => environment.clone(),
        None => GraphicalEnvironment::detect(),
    };
    drop(request);
    if !is_wayland(platform, &environment) {
        return false;
    }
    let inherited = platform
        .startup_environment
        .borrow_mut()
        .as_mut()
        .and_then(|startup| startup.wayland_socket.take());
    begin(platform, environment, inherited);
    true
}
#[cfg(feature = "wayland")]
fn is_wayland(platform: &LinuxPlatform, environment: &GraphicalEnvironment) -> bool {
    matches!(
        crate::linux::select_backend(platform.allowed_modes, environment),
        Some(crate::linux::Backend::Wayland)
    )
}
#[cfg(feature = "wayland")]
fn same_connection(a: &GraphicalEnvironment, b: &GraphicalEnvironment) -> bool {
    a.wayland_display == b.wayland_display && a.xdg_runtime_dir == b.xdg_runtime_dir
}
#[cfg(feature = "wayland")]
fn begin(
    platform: &LinuxPlatform,
    environment: GraphicalEnvironment,
    inherited: Option<UnixStream>,
) {
    let startup = platform.fast_startup.clone();
    let generation = {
        let mut state = startup.state.borrow_mut();
        state.generation = state.generation.wrapping_add(1);
        state.pending = true;
        state.ready = None;
        state.environment = Some(environment.clone());
        state.generation
    };
    platform
        .common
        .borrow()
        .foreground_executor
        .spawn(async move {
            let prepared = smol::unblock(move || prepare(&environment, inherited)).await;
            let mut state = startup.state.borrow_mut();
            if state.generation == generation {
                state.pending = false;
                state.ready = Some(prepared);
            }
        })
        .detach();
}
#[cfg(feature = "wayland")]
fn cancel(startup: &Startup) {
    let mut state = startup.state.borrow_mut();
    state.generation = state.generation.wrapping_add(1);
    state.pending = false;
    state.ready = None;
    state.environment = None;
}
#[cfg(feature = "wayland")]
fn prepare(
    environment: &GraphicalEnvironment,
    inherited: Option<UnixStream>,
) -> anyhow::Result<Prepared> {
    use anyhow::Context as _;
    let stream = match inherited {
        Some(stream) => stream,
        None => {
            let path = wayland_socket_path(environment)?;
            UnixStream::connect(&path).with_context(|| {
                format!(
                    "failed to connect to Wayland compositor at {}",
                    path.display()
                )
            })?
        }
    };
    let connection = Connection::from_socket(stream)?;
    let (globals, queue) = registry_queue_init::<WaylandClientStatePtr>(&connection)?;
    // The probe must use this connection, including explicit environments and
    // inherited sockets; it must never probe the user's ambient compositor.
    let gpu = detect_compositor_gpu(&connection);
    Ok((connection, globals, queue, gpu))
}
#[cfg(feature = "wayland")]
pub(crate) fn take_registry(
    startup: &Startup,
    environment: &GraphicalEnvironment,
) -> anyhow::Result<Prepared> {
    let mut state = startup.state.borrow_mut();
    if !state
        .environment
        .as_ref()
        .is_some_and(|prepared| same_connection(prepared, environment))
    {
        anyhow::bail!("Wayland registry belongs to another graphical environment");
    }
    state.environment = None;
    state
        .ready
        .take()
        .unwrap_or_else(|| Err(anyhow::anyhow!("Wayland registry was not prepared")))
}
/// Mode changes use the same worker path as startup, without nesting calloop.
pub(crate) fn defer_mode(platform: &LinuxPlatform) -> bool {
    #[cfg(feature = "wayland")]
    {
        let mode = platform.pending_mode.borrow().clone();
        let Some(WindowingRequest::Windowed(environment)) = mode else {
            cancel(&platform.fast_startup);
            return false;
        };
        if !is_wayland(platform, &environment) || platform.connection.borrow().has_windows() {
            cancel(&platform.fast_startup);
            return false;
        }
        let state = platform.fast_startup.state.borrow();
        let same = state
            .environment
            .as_ref()
            .is_some_and(|prepared| same_connection(prepared, &environment));
        if same && state.ready.is_some() {
            return false;
        }
        if same && state.pending {
            return true;
        }
        drop(state);
        begin(platform, environment, None);
        true
    }
    #[cfg(not(feature = "wayland"))]
    {
        let _ = platform;
        false
    }
}

#[cfg(feature = "wayland")]
pub(crate) fn probe_gpu(connection: &Connection) -> Option<gpui_wgpu::CompositorGpuHint> {
    use crate::linux::DmabufProbeState;
    use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
    let (globals, mut queue) = registry_queue_init::<DmabufProbeState>(connection).ok()?;
    let handle = queue.handle();
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&handle, 4..=4, ()).ok()?;
    let feedback = dmabuf.get_default_feedback(&handle, ());
    let mut state = DmabufProbeState { device: None };
    queue.roundtrip(&mut state).ok()?;
    feedback.destroy();
    dmabuf.destroy();
    crate::linux::compositor_gpu_hint_from_dev_t(state.device?)
}

#[cfg(all(test, feature = "wayland"))]
mod tests {
    use super::{Startup, cancel, same_connection, take_registry};
    use gpui::GraphicalEnvironment;
    #[test]
    fn preparation_is_scoped_to_the_requested_connection() {
        let first = GraphicalEnvironment {
            wayland_display: Some("private-a".into()),
            xdg_runtime_dir: Some("/tmp/test-a".into()),
            ..Default::default()
        };
        let mut second = first.clone();
        assert!(same_connection(&first, &second));
        second.wayland_display = Some("private-b".into());
        assert!(!same_connection(&first, &second));
        let startup = Startup::default();
        startup.state.borrow_mut().environment = Some(first);
        assert!(take_registry(&startup, &second).is_err());
        cancel(&startup);
        assert!(startup.state.borrow().environment.is_none());
    }
    #[test]
    fn cancellation_invalidates_inflight_completion_and_drops_ready_state() {
        let startup = Startup::default();
        let generation = startup.state.borrow().generation;
        startup.state.borrow_mut().pending = true;
        startup.state.borrow_mut().ready = Some(Err(anyhow::anyhow!("test failure")));
        cancel(&startup);
        let state = startup.state.borrow();
        assert_ne!(generation, state.generation);
        assert!(!state.pending);
        assert!(state.ready.is_none());
    }
}
