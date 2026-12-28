//! KWin's optional, versioned compositor shadow protocol.
//!
//! The client supplies the tiles; KWin composites them outside the window.
//! Version 2 is required because v1 cannot destroy the protocol objects.
use gpui::ClientWindowShadow;
use smithay_client_toolkit::shm::{Shm, raw::RawPool};
use wayland_client::{
    Dispatch, Proxy, QueueHandle,
    globals::GlobalList,
    protocol::{wl_buffer::WlBuffer, wl_registry::WlRegistry, wl_shm, wl_surface::WlSurface},
};
use wayland_protocols_plasma::shadow::client::{
    org_kde_kwin_shadow::OrgKdeKwinShadow, org_kde_kwin_shadow_manager::OrgKdeKwinShadowManager,
};

const INTERFACE: &str = "org_kde_kwin_shadow_manager";
const VERSION: u32 = 2;

pub(super) struct ShadowManager {
    manager: Option<OrgKdeKwinShadowManager>,
    global_name: Option<u32>,
}

impl ShadowManager {
    pub(super) fn bind<D>(globals: &GlobalList, qh: &QueueHandle<D>) -> Self
    where
        D: Dispatch<OrgKdeKwinShadowManager, ()> + 'static,
    {
        let mut result = Self {
            manager: None,
            global_name: None,
        };
        if let Some(global) = globals
            .contents()
            .clone_list()
            .into_iter()
            .find(|global| global.interface == INTERFACE && global.version >= VERSION)
        {
            result.global_added(
                globals.registry(),
                global.name,
                &global.interface,
                global.version,
                qh,
            );
        }
        result
    }

    pub(super) fn global_added<D>(
        &mut self,
        registry: &WlRegistry,
        name: u32,
        interface: &str,
        version: u32,
        qh: &QueueHandle<D>,
    ) -> bool
    where
        D: Dispatch<OrgKdeKwinShadowManager, ()> + 'static,
    {
        if interface != INTERFACE || version < VERSION || self.manager.is_some() {
            return false;
        }
        let manager: OrgKdeKwinShadowManager = registry.bind(name, VERSION, qh, ());
        if !manager.is_alive() {
            return false;
        }
        self.global_name = Some(name);
        self.manager = Some(manager);
        true
    }

    pub(super) fn global_removed(&mut self, name: u32) -> bool {
        if self.global_name != Some(name) {
            return false;
        }
        self.clear();
        true
    }

    pub(super) fn current(&self) -> Option<OrgKdeKwinShadowManager> {
        self.manager.as_ref().filter(|m| m.is_alive()).cloned()
    }

    fn clear(&mut self) {
        self.global_name = None;
        if let Some(manager) = self.manager.take().filter(|m| m.is_alive()) {
            manager.destroy();
        }
    }
}

impl Drop for ShadowManager {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Immutable tiles retain their pool and buffer until the shadow is removed.
/// Buffer releases need no action: the backing bytes are never reused or modified.
pub(super) struct NativeShadow {
    manager: OrgKdeKwinShadowManager,
    surface: WlSurface,
    shadow: OrgKdeKwinShadow,
    spec: ClientWindowShadow,
    buffers: Vec<WlBuffer>,
    _pool: RawPool,
}

impl NativeShadow {
    pub(super) fn matches(
        &self,
        manager: &OrgKdeKwinShadowManager,
        spec: ClientWindowShadow,
    ) -> bool {
        self.manager == *manager && self.spec == spec && self.shadow.is_alive()
    }

    pub(super) fn new<D>(
        manager: OrgKdeKwinShadowManager,
        surface: &WlSurface,
        shm: &Shm,
        qh: &QueueHandle<D>,
        spec: ClientWindowShadow,
    ) -> anyhow::Result<Self>
    where
        D: Dispatch<OrgKdeKwinShadow, ()> + Dispatch<WlBuffer, ()> + 'static,
    {
        let tiles = tiles(spec)?;
        let bytes = tiles.iter().map(|tile| tile.bytes.len()).sum();
        // wl_shm ARGB8888 is mandatory. The tiles use native-endian ARGB and
        // logical sizes: KWin applies the actual output scale during composition.
        let mut pool = RawPool::new(bytes, shm)?;
        anyhow::ensure!(pool.pool().is_alive(), "shadow SHM pool is unavailable");
        let mut offset = 0usize;
        let mut buffers: Vec<WlBuffer> = Vec::with_capacity(8);
        for tile in tiles {
            pool.mmap()[offset..offset + tile.bytes.len()].copy_from_slice(&tile.bytes);
            let buffer = pool.create_buffer(
                offset as i32,
                tile.width,
                tile.height,
                tile.width * 4,
                wl_shm::Format::Argb8888,
                (),
                qh,
            );
            if !buffer.is_alive() {
                for buffer in buffers {
                    buffer.destroy();
                }
                anyhow::bail!("could not allocate compositor shadow tile");
            }
            buffers.push(buffer);
            offset += tile.bytes.len();
        }
        let shadow = manager.create(surface, qh, ());
        if !shadow.is_alive() {
            for buffer in buffers {
                buffer.destroy();
            }
            anyhow::bail!("could not create compositor shadow");
        }
        shadow.attach_left(&buffers[0]);
        shadow.attach_top_left(&buffers[1]);
        shadow.attach_top(&buffers[2]);
        shadow.attach_top_right(&buffers[3]);
        shadow.attach_right(&buffers[4]);
        shadow.attach_bottom_right(&buffers[5]);
        shadow.attach_bottom(&buffers[6]);
        shadow.attach_bottom_left(&buffers[7]);
        let margin = f64::from(f32::from(spec.margin));
        shadow.set_left_offset(margin);
        shadow.set_top_offset(margin);
        shadow.set_right_offset(margin);
        shadow.set_bottom_offset(margin);
        shadow.commit();
        // The next regular surface commit applies the queued shadow along with
        // the frame. Do not independently commit an old client buffer here.
        Ok(Self {
            manager,
            surface: surface.clone(),
            shadow,
            spec,
            buffers,
            _pool: pool,
        })
    }
}

impl Drop for NativeShadow {
    fn drop(&mut self) {
        if self.manager.is_alive() && self.surface.is_alive() {
            self.manager.unset(&self.surface);
        }
        // v2 destruction also removes a still-set shadow immediately; safe on
        // registry revocation and window close without committing an old buffer.
        if self.shadow.is_alive() {
            self.shadow.destroy();
        }
        for buffer in &self.buffers {
            if buffer.is_alive() {
                buffer.destroy();
            }
        }
    }
}

struct Tile {
    width: i32,
    height: i32,
    bytes: Vec<u8>,
}

fn tiles(spec: ClientWindowShadow) -> anyhow::Result<Vec<Tile>> {
    let r = f32::from(spec.radius);
    let m = f32::from(spec.margin);
    let blur = f32::from(spec.blur);
    let ox = f32::from(spec.offset.x);
    let oy = f32::from(spec.offset.y);
    anyhow::ensure!(
        r.is_finite()
            && (0.0..=64.).contains(&r)
            && m.is_finite()
            && (1.0..=64.).contains(&m)
            && m.fract() == 0.
            && blur.is_finite()
            && (0.01..=32.).contains(&blur)
            && ox.is_finite()
            && oy.is_finite()
            && ox.abs() <= m
            && oy.abs() <= m
            && (0.0..=1.0).contains(&spec.opacity),
        "invalid compositor shadow geometry"
    );
    let margin = m as i32;
    let corner = margin + r.ceil() as i32;
    // Ordered as the eight attach requests; an unused dimension is stretched by KWin.
    let sides = [
        (Some(false), None),
        (Some(false), Some(false)),
        (None, Some(false)),
        (Some(true), Some(false)),
        (Some(true), None),
        (Some(true), Some(true)),
        (None, Some(true)),
        (Some(false), Some(true)),
    ];
    Ok(sides
        .into_iter()
        .map(|(horizontal, vertical)| {
            let width = if horizontal.is_none() {
                1
            } else if vertical.is_none() {
                margin
            } else {
                corner
            };
            let height = if vertical.is_none() {
                1
            } else if horizontal.is_none() {
                margin
            } else {
                corner
            };
            let inward = |i: i32, len: i32, reverse: bool, shift: f32| {
                (if reverse { len - 1 - i } else { i }) as f32 + 0.5 - m
                    + if reverse { shift } else { -shift }
            };
            let mut bytes = Vec::with_capacity((width * height * 4) as usize);
            for y in 0..height {
                for x in 0..width {
                    let ix = horizontal.map(|reverse| inward(x, width, reverse, ox));
                    let iy = vertical.map(|reverse| inward(y, height, reverse, oy));
                    let distance = match (ix, iy) {
                        (Some(x), Some(y)) => {
                            let (qx, qy) = (r - x, r - y);
                            qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - r
                        }
                        (Some(x), None) => -x,
                        (None, Some(y)) => -y,
                        _ => unreachable!(),
                    };
                    // Approximate the Gaussian edge integral using the same erf family
                    // as GPUI's shadow shader, with a transparent tail beyond 3 sigma.
                    let alpha = if distance >= blur * 3.0 {
                        0
                    } else {
                        let z = distance / (std::f32::consts::SQRT_2 * blur);
                        let a = z.abs();
                        let t =
                            1. + (0.278393 + (0.230389 + (0.000972 + 0.078108 * a) * a) * a) * a;
                        let erf = z.signum() * (1. - t.recip().powi(4));
                        (255. * spec.opacity * (0.5 - 0.5 * erf)).round() as u8
                    };
                    // Neutral black premultiplied ARGB, independent of native byte order.
                    bytes.extend_from_slice(&(u32::from(alpha) << 24).to_ne_bytes());
                }
            }
            Tile {
                width,
                height,
                bytes,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    #[test]
    fn tiles_are_bounded_and_have_transparent_outer_edges() {
        let spec = ClientWindowShadow {
            radius: px(12.),
            margin: px(12.),
            blur: px(3.25),
            offset: point(px(0.), px(2.)),
            opacity: 0.28,
        };
        let tiles = tiles(spec).unwrap();
        assert_eq!(tiles.len(), 8);
        assert_eq!((tiles[0].width, tiles[0].height), (12, 1));
        assert_eq!((tiles[1].width, tiles[1].height), (24, 24));
        assert_eq!((tiles[2].width, tiles[2].height), (1, 12));
        for tile in &tiles {
            assert_eq!(tile.bytes.len(), (tile.width * tile.height * 4) as usize);
            assert!(
                tile.bytes
                    .chunks_exact(4)
                    .all(|p| (u32::from_ne_bytes(p.try_into().unwrap()) >> 24) <= 72)
            );
        }
        let edge_alpha = |index: usize| {
            u32::from_ne_bytes(tiles[0].bytes[index * 4..index * 4 + 4].try_into().unwrap()) >> 24
        };
        assert_eq!(edge_alpha(0), 0);
        assert!(edge_alpha(11) > 0);
        assert!((1..12).all(|i| edge_alpha(i) >= edge_alpha(i - 1)));
    }
}
