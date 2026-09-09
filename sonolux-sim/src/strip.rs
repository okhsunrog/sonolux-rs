use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use smart_leds_trait::{RGB8, SmartLedsWriteAsync};

/// A virtual LED strip that stores pixels for GUI rendering
#[derive(Clone)]
pub struct EguiStrip {
    pixels: Arc<Mutex<Vec<RGB8>>>,
    num_pixels: usize,
    context: Arc<Mutex<Option<eframe::egui::Context>>>,
}

impl EguiStrip {
    /// Create a new virtual LED strip with the given number of pixels
    pub fn new(num_pixels: usize) -> Self {
        Self {
            pixels: Arc::new(Mutex::new(vec![RGB8::new(0, 0, 0); num_pixels])),
            num_pixels,
            context: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_context(&self, ctx: eframe::egui::Context) {
        *self.context.lock().unwrap() = Some(ctx);
    }
    pub fn wake(&self) {
        if let Some(ctx) = self.context.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    }

    /// Get a clone of the current pixel data for rendering
    pub fn get_pixels(&self) -> Vec<RGB8> {
        self.pixels.lock().unwrap().clone()
    }
}

impl SmartLedsWriteAsync for EguiStrip {
    type Error = Infallible;
    type Color = RGB8;

    async fn write<T, I>(&mut self, iterator: T) -> Result<(), Self::Error>
    where
        T: IntoIterator<Item = I>,
        I: Into<Self::Color>,
    {
        let mut guard = self.pixels.lock().unwrap();
        guard.clear();
        guard.extend(iterator.into_iter().map(Into::into));
        // Ensure we have the right number of pixels
        guard.resize(self.num_pixels, RGB8::new(0, 0, 0));
        drop(guard);
        self.wake();
        Ok(())
    }
}
