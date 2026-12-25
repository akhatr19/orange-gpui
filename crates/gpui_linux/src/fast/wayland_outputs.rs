//! Logical output geometry is available before mapping a surface. Unlike the
//! integer wl_output scale, mode/logical-size ratios also describe fractional DPI.
use crate::linux::wayland::display::WaylandDisplay;
use crate::linux::{Output, WaylandClientState, WaylandClientStatePtr};
use gpui::{Bounds, Pixels, PlatformDisplay, point, px, size};
use std::{collections::HashMap, rc::Rc};
use wayland_backend::client::ObjectId;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, globals::GlobalList, protocol::wl_output,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
#[derive(Default)]
struct Logical {
    position: Option<gpui::Point<Pixels>>,
    size: Option<gpui::Size<Pixels>>,
    object: Option<ZxdgOutputV1>,
}
#[derive(Default)]
pub(crate) struct Outputs {
    manager: Option<ZxdgOutputManagerV1>,
    logical: HashMap<ObjectId, Logical>,
}
impl Outputs {
    pub(crate) fn new<'a>(
        globals: &GlobalList,
        qh: &QueueHandle<WaylandClientStatePtr>,
        outputs: impl Iterator<Item = &'a wl_output::WlOutput>,
    ) -> Self {
        let mut this = Self {
            manager: globals.bind(qh, 1..=3, ()).ok(),
            ..Self::default()
        };
        for output in outputs {
            this.add(output, qh);
        }
        this
    }
    pub(crate) fn add(
        &mut self,
        output: &wl_output::WlOutput,
        qh: &QueueHandle<WaylandClientStatePtr>,
    ) {
        if let Some(manager) = &self.manager {
            let object = manager.get_xdg_output(output, qh, output.id());
            self.logical.insert(
                output.id(),
                Logical {
                    object: Some(object),
                    ..Logical::default()
                },
            );
        }
    }
    pub(crate) fn remove(&mut self, id: &ObjectId) {
        if let Some(logical) = self.logical.remove(id)
            && let Some(object) = logical.object
        {
            object.destroy();
        }
    }
    pub(crate) fn bounds(&self, id: &ObjectId, output: &Output) -> Bounds<Pixels> {
        self.logical
            .get(id)
            .and_then(|logical| Some(Bounds::new(logical.position?, logical.size?)))
            .unwrap_or_else(|| output.bounds.to_pixels(output.scale as f32))
    }
    pub(crate) fn scale(&self, id: &ObjectId, output: &Output) -> f32 {
        self.logical
            .get(id)
            .and_then(|logical| logical.size)
            .map(|size| {
                fractional_scale(
                    output.bounds.size.width.0,
                    output.bounds.size.height.0,
                    f32::from(size.width),
                    f32::from(size.height),
                )
            })
            .unwrap_or(output.scale as f32)
    }
}
fn fractional_scale(width: i32, height: i32, logical_width: f32, logical_height: f32) -> f32 {
    // Account for output rotation by matching the shorter and longer axes.
    let physical = width.min(height) as f32;
    let logical = logical_width.min(logical_height);
    if physical > 0. && logical > 0. {
        physical / logical
    } else {
        1.
    }
}
pub(crate) fn displays(state: &WaylandClientState) -> Vec<Rc<dyn PlatformDisplay>> {
    state
        .outputs
        .iter()
        .map(|(id, output)| {
            Rc::new(WaylandDisplay {
                id: id.clone(),
                name: output.name.clone(),
                bounds: state.fast_outputs.bounds(id, output),
                refresh_interval: output.refresh_interval,
            }) as Rc<dyn PlatformDisplay>
        })
        .collect()
}
impl Dispatch<ZxdgOutputManagerV1, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: <ZxdgOutputManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZxdgOutputV1, ObjectId> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();
        let Some(logical) = state.fast_outputs.logical.get_mut(id) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                logical.position = Some(point(px(x as f32), px(y as f32)))
            }
            zxdg_output_v1::Event::LogicalSize { width, height } if width > 0 && height > 0 => {
                logical.size = Some(size(px(width as f32), px(height as f32)))
            }
            _ => return,
        }
        drop(state);
        this.report_displays_changed();
    }
}
#[cfg(test)]
mod tests {
    use super::fractional_scale;
    #[test]
    fn output_ratios_cover_integer_fractional_and_rotated_displays() {
        assert_eq!(fractional_scale(1920, 1080, 1920., 1080.), 1.);
        assert_eq!(fractional_scale(3840, 2160, 1920., 1080.), 2.);
        assert_eq!(fractional_scale(1920, 1080, 1536., 864.), 1.25);
        assert_eq!(fractional_scale(1920, 1080, 864., 1536.), 1.25);
    }
}
