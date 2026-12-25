//! Pipeline objects and their exact bind group layouts are shared by compatible
//! windows on one device. A replacement context starts with an empty cache;
//! neither raw device addresses nor process-global GPU objects are retained.
use crate::wgpu_context::WgpuContext;
use crate::wgpu_renderer::{WgpuBindGroupLayouts, WgpuPipelines, WgpuRendererCore, WgpuResources};
use parking_lot::Mutex;
use std::sync::Arc;

pub(crate) type SharedPipelines = Arc<WgpuPipelines>;
pub(crate) type SharedLayouts = Arc<WgpuBindGroupLayouts>;
#[derive(Clone, Default)]
pub(crate) struct Cache(
    Arc<Mutex<Entries<Arc<wgpu::Device>, WgpuBindGroupLayouts, WgpuPipelines>>>,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    format: wgpu::TextureFormat,
    alpha: wgpu::CompositeAlphaMode,
    samples: u32,
    dual_source: bool,
    texture_instances: bool,
}

// The factories make the same lookup path testable without a GPU. Keep the
// owning device handle: equality tests device identity, never a raw address
// which could be reused after a device is dropped.
struct Entries<D, L, P> {
    device: Option<D>,
    layouts: Vec<(bool, Arc<L>)>,
    pipelines: Vec<(Key, Arc<P>)>,
}

impl<D, L, P> Default for Entries<D, L, P> {
    fn default() -> Self {
        Self {
            device: None,
            layouts: Vec::new(),
            pipelines: Vec::new(),
        }
    }
}

impl<D: PartialEq, L, P> Entries<D, L, P> {
    fn get(
        &mut self,
        device: D,
        key: Key,
        create_layouts: impl FnOnce(bool) -> L,
        create_pipelines: impl FnOnce(&L, Key) -> P,
    ) -> (Arc<L>, Arc<P>) {
        // WgpuContext exposes its device publicly, so even a cloned context
        // can have it replaced without replacing its cache. Old renderers may
        // still use the previous device; a switch in either direction misses.
        if self.device.as_ref() != Some(&device) {
            self.pipelines.clear();
            self.layouts.clear();
            self.device = Some(device);
        }
        let layouts = match self
            .layouts
            .iter()
            .find(|(instances, _)| *instances == key.texture_instances)
        {
            Some((_, layouts)) => layouts.clone(),
            None => {
                let layouts = Arc::new(create_layouts(key.texture_instances));
                self.layouts.push((key.texture_instances, layouts.clone()));
                layouts
            }
        };
        if let Some((_, pipelines)) = self.pipelines.iter().find(|(cached, _)| *cached == key) {
            return (layouts, pipelines.clone());
        }
        let pipelines = Arc::new(create_pipelines(&layouts, key));
        self.pipelines.push((key, pipelines.clone()));
        (layouts, pipelines)
    }
}

impl Cache {
    fn get(&self, device: &Arc<wgpu::Device>, key: Key) -> (SharedLayouts, SharedPipelines) {
        self.0.lock().get(
            device.clone(),
            key,
            |texture_instances| {
                WgpuRendererCore::create_bind_group_layouts(device, texture_instances)
            },
            |layouts, key| {
                let started = std::time::Instant::now();
                let pipelines = WgpuRendererCore::create_pipelines(
                    device,
                    layouts,
                    key.format,
                    key.alpha,
                    key.samples,
                    key.dual_source,
                    key.texture_instances,
                );
                log::debug!(
                    "GPU pipelines compiled in {:?}: {:?}",
                    started.elapsed(),
                    key
                );
                pipelines
            },
        )
    }
}
pub(crate) fn get(
    context: &WgpuContext,
    format: wgpu::TextureFormat,
    alpha: wgpu::CompositeAlphaMode,
    samples: u32,
) -> (SharedLayouts, SharedPipelines) {
    let texture_instances = context.uses_webgl_instance_data();
    context.fast_pipeline_cache.get(
        &context.device,
        Key {
            format,
            alpha,
            samples,
            dual_source: context.supports_dual_source_blending() && !texture_instances,
            texture_instances,
        },
    )
}
pub(crate) fn update(
    resources: &mut WgpuResources,
    format: wgpu::TextureFormat,
    alpha: wgpu::CompositeAlphaMode,
    samples: u32,
    dual_source: bool,
    texture_instances: bool,
) {
    // Alpha variants share the exact layout objects used by existing globals,
    // atlas textures, instance data and rounded clips.
    let (_, pipelines) = resources.fast_pipeline_cache.get(
        &resources.device,
        Key {
            format,
            alpha,
            samples,
            dual_source,
            texture_instances,
        },
    );
    resources.pipelines = pipelines;
}
#[cfg(test)]
mod tests {
    use super::{Cache, Entries, Key};
    use std::{cell::Cell, sync::Arc};

    fn key() -> Key {
        Key {
            format: wgpu::TextureFormat::Bgra8Unorm,
            alpha: wgpu::CompositeAlphaMode::PreMultiplied,
            samples: 4,
            dual_source: true,
            texture_instances: false,
        }
    }

    #[test]
    fn clones_share_cache_but_new_contexts_do_not() {
        let cache = Cache::default();
        assert!(Arc::ptr_eq(&cache.0, &cache.clone().0));
        assert!(!Arc::ptr_eq(&cache.0, &Cache::default().0));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn headless_context_clones_reuse_gpu_objects_and_alpha_layouts() -> anyhow::Result<()> {
        let (context, format) = match crate::WgpuContext::new_headless() {
            Ok(context) => context,
            Err(error) => {
                eprintln!(
                    "headless GPU unavailable; deterministic factory regression still runs: {error:#}"
                );
                return Ok(());
            }
        };
        let alpha = wgpu::CompositeAlphaMode::Opaque;
        let first = super::get(&context, format, alpha, 1);
        let second = super::get(&context.clone(), format, alpha, 1);
        assert!(Arc::ptr_eq(&first.0, &second.0));
        assert!(Arc::ptr_eq(&first.1, &second.1));
        let transparent = super::get(&context, format, wgpu::CompositeAlphaMode::PreMultiplied, 1);
        assert!(Arc::ptr_eq(&first.0, &transparent.0));
        assert!(!Arc::ptr_eq(&first.1, &transparent.1));
        let restored = super::get(&context, format, alpha, 1);
        assert!(Arc::ptr_eq(&first.1, &restored.1));
        Ok(())
    }

    #[test]
    fn factories_reuse_compatible_windows_and_invalidate_every_pipeline_input() {
        let layouts_created = Cell::new(0);
        let pipelines_created = Cell::new(0);
        let mut entries = Entries::default();
        let mut get = |device, key| {
            entries.get(
                device,
                key,
                |_| {
                    layouts_created.set(layouts_created.get() + 1);
                    layouts_created.get()
                },
                |_, _| {
                    pipelines_created.set(pipelines_created.get() + 1);
                    pipelines_created.get()
                },
            )
        };
        let base = key();
        let first_window = get(1, base);
        let second_window = get(1, base);
        assert!(Arc::ptr_eq(&first_window.0, &second_window.0));
        assert!(Arc::ptr_eq(&first_window.1, &second_window.1));
        assert_eq!((layouts_created.get(), pipelines_created.get()), (1, 1));

        for variant in [
            Key {
                format: wgpu::TextureFormat::Rgba8Unorm,
                ..base
            },
            Key {
                alpha: wgpu::CompositeAlphaMode::Opaque,
                ..base
            },
            Key { samples: 1, ..base },
            Key {
                dual_source: false,
                ..base
            },
        ] {
            let changed = get(1, variant);
            assert!(
                Arc::ptr_eq(&first_window.0, &changed.0),
                "existing bind groups must keep their layouts"
            );
            assert!(!Arc::ptr_eq(&first_window.1, &changed.1));
            let hit = get(1, variant);
            assert!(Arc::ptr_eq(&changed.1, &hit.1));
        }
        assert_eq!((layouts_created.get(), pipelines_created.get()), (1, 5));
        let webgl = get(
            1,
            Key {
                texture_instances: true,
                ..base
            },
        );
        assert!(!Arc::ptr_eq(&first_window.0, &webgl.0));
        assert!(!Arc::ptr_eq(&first_window.1, &webgl.1));
        assert_eq!((layouts_created.get(), pipelines_created.get()), (2, 6));

        // Switching alpha back reuses the original pipeline and layouts.
        let restored = get(1, base);
        assert!(Arc::ptr_eq(&first_window.0, &restored.0));
        assert!(Arc::ptr_eq(&first_window.1, &restored.1));
        let replacement_device = get(2, base);
        assert!(!Arc::ptr_eq(&first_window.0, &replacement_device.0));
        assert!(!Arc::ptr_eq(&first_window.1, &replacement_device.1));
        assert_eq!((layouts_created.get(), pipelines_created.get()), (3, 7));
        let old_renderer = get(1, base);
        assert!(!Arc::ptr_eq(&replacement_device.1, &old_renderer.1));
        assert_eq!((layouts_created.get(), pipelines_created.get()), (4, 8));
    }
}

pub(crate) fn is_srgb(format: &wgpu::TextureFormat) -> bool {
    #[cfg(feature = "fast-wgpu-30")]
    {
        format.is_srgb()
    }
    #[cfg(not(feature = "fast-wgpu-30"))]
    {
        format.has_srgb_suffix()
    }
}
