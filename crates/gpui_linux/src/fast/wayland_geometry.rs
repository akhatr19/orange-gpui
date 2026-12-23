use crate::linux::wayland::window::WaylandSurfaceState;
use gpui::{Pixels, WindowDecorations, px};

// Layer-shell configure and set_size describe the full surface, including
// client shadows. Only xdg geometry excludes the client decoration inset.
pub(crate) fn inset(
    surface: &WaylandSurfaceState,
    decorations: WindowDecorations,
    client_inset: Option<Pixels>,
) -> Pixels {
    match (surface, decorations) {
        (WaylandSurfaceState::LayerShell(_), _) | (_, WindowDecorations::Server) => px(0.),
        (_, WindowDecorations::Client) => client_inset.unwrap_or(px(0.)),
    }
}
