//! Deferred deletion of offscreen render targets.
use smithay::backend::renderer::{
    Renderer,
    gles::{GlesRenderer, GlesTexture},
};
use std::{cell::RefCell, rc::Rc};

/// Holds dropped offscreen textures until a later frame, when the GPU has
/// finished sampling them. Mesa Iris without buffer reuse parks a buffer freed
/// while busy until another free in a later second, so textures deleted
/// mid-frame would stay resident while the desktop is idle.
#[derive(Clone, Default)]
pub(crate) struct TextureRetirement(Rc<RefCell<Vec<GlesTexture>>>);

impl TextureRetirement {
    pub(crate) fn hold(&self, texture: GlesTexture) -> GlesTexture {
        self.0.borrow_mut().push(texture.clone());
        texture
    }

    pub(crate) fn pending(&self) -> bool {
        !self.0.borrow().is_empty()
    }

    /// Deletes held textures. Call before a frame records GPU work; the
    /// previous frame has normally flipped already, so the wait is short.
    pub(crate) fn release(&self, renderer: &mut GlesRenderer) {
        if !self.pending() {
            return;
        }
        if let Err(error) = renderer.with_context(|gl| unsafe { gl.Finish() }) {
            tracing::debug!(%error, "retired textures wait for the next frame");
            return;
        }
        self.0.borrow_mut().clear();
        // A damage-free frame may skip rendering, which would leave GL deletions queued.
        if let Err(error) = renderer.cleanup_texture_cache() {
            tracing::debug!(%error, "texture cleanup will retry on the next render");
        }
    }
}

/// Retires a cache entry's texture when the entry is dropped, which may happen
/// in the same frame that sampled it.
pub(crate) struct RetireOnDrop {
    texture: GlesTexture,
    retirement: TextureRetirement,
}

impl RetireOnDrop {
    pub(crate) fn new(texture: &GlesTexture, retirement: &TextureRetirement) -> Self {
        Self {
            texture: texture.clone(),
            retirement: retirement.clone(),
        }
    }
}

impl Drop for RetireOnDrop {
    fn drop(&mut self) {
        self.retirement.hold(self.texture.clone());
    }
}
