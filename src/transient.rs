//! The pool of transient offscreen images: layer backing stores, filtered
//! results, filter-chain scratches and shadow coverage.
//!
//! A transient lives until the next flush, when every one not held by an open
//! layer is deleted; a layer's images stay across the flush and return to the
//! pool when the layer ends or is discarded.
//! Between a release and that flush an image is free for the next acquire of
//! the same size and flags, so a frame's peak transient memory is what is
//! live at once - nesting depth times layer size - not the sum over every
//! layer, chain and shadow it draws. Reuse needs no synchronization: commands
//! execute in order, so a later layer drawing into an image an earlier
//! layer's composite reads is well-defined, and each consumer clears or fully
//! overwrites the image it takes.

use crate::image::ImageStore;
use crate::renderer::Renderer;
use crate::{ErrorKind, ImageFlags, ImageId, ImageInfo, PixelFormat};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub(crate) struct FreeImages {
    by_info: HashMap<ImageInfo, Vec<ImageId>>,
    ids: HashSet<ImageId>,
}

impl FreeImages {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn contains(&self, id: &ImageId) -> bool {
        self.ids.contains(id)
    }

    fn insert(&mut self, info: ImageInfo, id: ImageId) {
        let inserted = self.ids.insert(id);
        debug_assert!(inserted, "transient released twice");
        self.by_info.entry(info).or_default().push(id);
    }

    fn take_exact(&mut self, info: ImageInfo) -> Option<ImageId> {
        let bucket = self.by_info.get_mut(&info)?;
        let id = bucket.pop()?;
        let empty = bucket.is_empty();
        self.ids.remove(&id);
        if empty {
            self.by_info.remove(&info);
        }
        Some(id)
    }

    fn remove(&mut self, info: ImageInfo, id: ImageId) {
        if self.ids.remove(&id) {
            if let Some(bucket) = self.by_info.get_mut(&info) {
                bucket.retain(|&other| other != id);
                if bucket.is_empty() {
                    self.by_info.remove(&info);
                }
            }
        }
    }

    /// The sizes of the free RGBA8 images with `flags` that are at least
    /// `min` and at most `max` on each side, smallest area first.
    pub(crate) fn sizes_within(&self, flags: ImageFlags, min: [usize; 2], max: [usize; 2]) -> Vec<[usize; 2]> {
        let mut sizes: Vec<[usize; 2]> = self
            .by_info
            .iter()
            .filter(|(info, ids)| {
                !ids.is_empty()
                    && info.flags() == flags
                    && info.format() == PixelFormat::Rgba8
                    && (min[0]..=max[0]).contains(&info.width())
                    && (min[1]..=max[1]).contains(&info.height())
            })
            .map(|(info, _)| [info.width(), info.height()])
            .collect();
        sizes.sort_by_key(|[w, h]| (w * h, *w));
        sizes
    }
}

/// Default cap on live transient memory. A Raspberry Pi Zero's GPU share is
/// 64-128 MB in total, so integrations targeting it set a smaller budget; see
/// [`crate::Canvas::set_transient_image_budget`].
pub(crate) const DEFAULT_BUDGET: usize = 128 * 1024 * 1024;

/// Layer stores round up to this many pixels per axis. Sibling layers whose
/// scissors or blur reaches differ by a few pixels then request the same
/// size and share one pooled store instead of each holding its own; the cost
/// is at most 63 px per axis (a tenth of a 1080 px layer) and the extra area
/// is clipped away at the composite.
pub(crate) const LAYER_GRANULARITY: usize = 64;

/// Shadow coverage rounds more finely. Shadows are many, small and
/// differently sized (text, icons), and their coverage images are cleared and
/// blurred over their whole area: modelled on a frame of 600 glyph-sized
/// shadows, exact sizes allocate 650 images per frame, 8 px rounding 60 (for
/// 18 % more fill), 64 px rounding 8 (for 235 % more fill).
pub(crate) const SHADOW_GRANULARITY: usize = 8;

pub(crate) fn round_up(n: usize, granularity: usize) -> usize {
    debug_assert_ne!(granularity, 0);
    n.checked_add(granularity - 1)
        .and_then(|n| n.checked_div(granularity))
        .and_then(|n| n.checked_mul(granularity))
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::round_up;

    #[test]
    fn round_up_saturates_instead_of_wrapping() {
        assert_eq!(round_up(65, 64), 128);
        assert_eq!(round_up(usize::MAX, 64), usize::MAX);
    }
}

/// Flushes a free transient is kept for after its last use before it is
/// deleted: a frame like the one before takes the same images again rather
/// than allocating them anew, which on OpenGL faults fresh driver memory in
/// (`glTexImage2D`) for every image of every frame.
pub(crate) const RETAINED_FLUSHES: u64 = 3;

#[derive(Debug)]
pub(crate) struct TransientPool {
    /// Every live transient: in use, free this frame, or kept from an
    /// earlier frame for reuse (see [`RETAINED_FLUSHES`]).
    pub(crate) images: Vec<ImageId>,
    /// Transients whose last consumer command has been recorded; a subset of
    /// `images`, taken by the next acquire of the same size and flags.
    pub(crate) free: FreeImages,
    /// Images already referenced by a recorded command in this frame. A
    /// failed reservation may delete only images absent from this set.
    recorded: HashSet<ImageId>,
    // A promoted stencil stays on its store, including while it is free.
    persistent_clips: HashMap<ImageId, usize>,
    /// The flush during which each image was last taken.
    last_used: HashMap<ImageId, u64>,
    /// Flushes so far.
    flushes: u64,
    /// Backend-estimated allocation charged for `images`.
    bytes: usize,
    budget: usize,
}

impl TransientPool {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            images: Vec::new(),
            free: FreeImages::default(),
            recorded: HashSet::new(),
            persistent_clips: HashMap::new(),
            last_used: HashMap::new(),
            flushes: 0,
            bytes: 0,
            budget,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether `id` is a live transient: a layer's store or scratch.
    pub(crate) fn owns(&self, id: ImageId) -> bool {
        self.images.contains(&id)
    }

    pub(crate) fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes;
    }

    /// Reserves a persistent clip for a pooled store when it fits. Otherwise
    /// the canvas replays the clip into a memoryless attachment each pass.
    pub(crate) fn reserve_clip(&mut self, id: ImageId, cost: usize) -> bool {
        if cost == 0 || !self.owns(id) || self.persistent_clips.contains_key(&id) {
            return true;
        }
        if cost > self.budget.saturating_sub(self.bytes) {
            return false;
        }
        self.bytes += cost;
        self.persistent_clips.insert(id, cost);
        true
    }

    /// A pooled image of exactly `width` x `height` with `flags` if one is
    /// free, otherwise a fresh RGBA8 image counted against the budget.
    pub(crate) fn acquire<T: Renderer>(
        &mut self,
        images: &mut ImageStore<T::Image>,
        renderer: &mut T,
        width: usize,
        height: usize,
        flags: ImageFlags,
    ) -> Result<ImageId, ErrorKind> {
        self.acquire_reserving(images, renderer, width, height, flags, 0)
    }

    pub(crate) fn acquire_reserving<T: Renderer>(
        &mut self,
        images: &mut ImageStore<T::Image>,
        renderer: &mut T,
        width: usize,
        height: usize,
        flags: ImageFlags,
        headroom: usize,
    ) -> Result<ImageId, ErrorKind> {
        let info = ImageInfo::new(flags, width, height, PixelFormat::Rgba8);
        if let Some(id) = self.free.take_exact(info) {
            if self.bytes.saturating_add(headroom) > self.budget {
                self.evict_retained(images, renderer, headroom);
            }
            if self.bytes.saturating_add(headroom) > self.budget {
                self.free.insert(info, id);
                return Err(ErrorKind::TransientImageBudgetExceeded);
            }
            self.last_used.insert(id, self.flushes);
            return Ok(id);
        }
        if self.bytes.saturating_add(headroom) > self.budget {
            self.evict_retained(images, renderer, headroom);
            if self.bytes.saturating_add(headroom) > self.budget {
                return Err(ErrorKind::TransientImageBudgetExceeded);
            }
        }
        self.allocate(images, renderer, info, headroom)
    }

    /// Deletes every image kept from an earlier frame: after a resize their
    /// sizes rarely fit again.
    pub(crate) fn drop_retained<T: Renderer>(&mut self, images: &mut ImageStore<T::Image>, renderer: &mut T) {
        let retained: Vec<ImageId> = self.images.iter().copied().filter(|id| self.is_retained(*id)).collect();
        for id in retained {
            self.delete(images, renderer, id);
        }
    }

    /// Deletes images kept from earlier frames, oldest first, until the pool
    /// is within its budget again.
    pub(crate) fn fit_budget<T: Renderer>(&mut self, images: &mut ImageStore<T::Image>, renderer: &mut T) {
        self.evict_retained(images, renderer, 0);
    }

    /// Free, and not taken this frame, so no recorded command reads it.
    fn is_retained(&self, id: ImageId) -> bool {
        self.free.contains(&id) && self.last_used.get(&id).is_some_and(|&at| at < self.flushes)
    }

    /// Deletes images kept from earlier frames, least recently used first,
    /// until `needed` more bytes fit the budget or none is left. An image
    /// taken this frame may back a recorded command, so it stays.
    fn evict_retained<T: Renderer>(&mut self, images: &mut ImageStore<T::Image>, renderer: &mut T, needed: usize) {
        while self.bytes.saturating_add(needed) > self.budget {
            let oldest = self
                .images
                .iter()
                .copied()
                .filter(|&id| self.is_retained(id))
                .min_by_key(|id| self.last_used[id]);
            let Some(id) = oldest else { break };
            self.delete(images, renderer, id);
        }
    }

    fn delete<T: Renderer>(&mut self, images: &mut ImageStore<T::Image>, renderer: &mut T, id: ImageId) {
        if let Some(info) = images.info(id) {
            self.free.remove(info, id);
        }
        if let Some(at) = self.images.iter().position(|&image| image == id) {
            self.images.swap_remove(at);
        }
        self.refund(images, renderer, id);
        self.recorded.remove(&id);
        self.last_used.remove(&id);
        images.remove(renderer, id);
    }

    fn allocate<T: Renderer>(
        &mut self,
        images: &mut ImageStore<T::Image>,
        renderer: &mut T,
        info: ImageInfo,
        headroom: usize,
    ) -> Result<ImageId, ErrorKind> {
        let bytes = renderer.transient_image_cost(info);
        if self.bytes.saturating_add(bytes).saturating_add(headroom) > self.budget {
            self.evict_retained(images, renderer, bytes.saturating_add(headroom));
            if self.bytes.saturating_add(bytes).saturating_add(headroom) > self.budget {
                return Err(ErrorKind::TransientImageBudgetExceeded);
            }
        }
        let id = images.alloc_transient(renderer, info)?;
        self.bytes = self.bytes.saturating_add(bytes);
        self.images.push(id);
        self.last_used.insert(id, self.flushes);
        Ok(id)
    }

    /// Returns an image to the pool once every command that reads it has
    /// been recorded. Whoever takes it next must clear or overwrite it.
    pub(crate) fn release<I>(&mut self, images: &ImageStore<I>, id: ImageId) {
        debug_assert!(self.images.contains(&id), "released image is not a transient");
        debug_assert!(!self.free.contains(&id), "transient released twice");
        self.recorded.insert(id);
        self.free
            .insert(images.info(id).expect("a transient has image info"), id);
    }

    /// Rolls back an admission that recorded no commands. A fresh image can
    /// be deleted immediately; a reused one may still back an earlier command.
    pub(crate) fn rollback<T: Renderer>(&mut self, images: &mut ImageStore<T::Image>, renderer: &mut T, id: ImageId) {
        debug_assert!(self.images.contains(&id), "rolled back image is not a transient");
        debug_assert!(!self.free.contains(&id), "transient rolled back twice");
        if self.recorded.contains(&id) {
            self.free
                .insert(images.info(id).expect("a transient has image info"), id);
            return;
        }
        if self.images.contains(&id) {
            self.delete(images, renderer, id);
        }
    }

    /// Ends the frame: every transient but those in `held` (the images of
    /// layers still open across the flush, which stay in use) is free for
    /// the next frames, and one not taken for [`RETAINED_FLUSHES`] flushes,
    /// or past a budget lowered since, is deleted.
    pub(crate) fn release_all<T: Renderer>(
        &mut self,
        images: &mut ImageStore<T::Image>,
        renderer: &mut T,
        held: &[ImageId],
    ) {
        let held: HashSet<ImageId> = held.iter().copied().collect();
        self.recorded.clear();
        for id in self.images.clone() {
            if held.contains(&id) || self.free.contains(&id) {
                continue;
            }
            match images.info(id) {
                Some(info) => self.free.insert(info, id),
                None => self.delete(images, renderer, id),
            }
        }
        self.flushes += 1;
        let stale: Vec<ImageId> = self
            .images
            .iter()
            .copied()
            .filter(|id| {
                !held.contains(id)
                    && self
                        .last_used
                        .get(id)
                        .is_none_or(|&at| self.flushes.saturating_sub(at) > RETAINED_FLUSHES)
            })
            .collect();
        for id in stale {
            self.delete(images, renderer, id);
        }
        self.evict_retained(images, renderer, 0);
    }

    /// Deletes every free image now, retained or not: a test's fresh pool.
    #[cfg(test)]
    pub(crate) fn purge<T: Renderer>(&mut self, images: &mut ImageStore<T::Image>, renderer: &mut T) {
        let free: Vec<ImageId> = self
            .images
            .iter()
            .copied()
            .filter(|id| self.free.contains(id))
            .collect();
        for id in free {
            self.delete(images, renderer, id);
        }
    }

    fn refund<T: Renderer>(&mut self, images: &ImageStore<T::Image>, renderer: &T, id: ImageId) {
        self.bytes = self.bytes.saturating_sub(image_cost(images, renderer, id));
        self.bytes -= self.persistent_clips.remove(&id).unwrap_or(0);
    }
}

/// Backend-estimated allocation charged for an image.
fn image_cost<I, R: Renderer<Image = I>>(images: &ImageStore<I>, renderer: &R, id: ImageId) -> usize {
    images
        .info(id)
        .map(|info| renderer.transient_image_cost(info))
        .unwrap_or(0)
}
