//! Row artwork: raw core bytes → `slint::Image` textures with a byte budget.
//!
//! Decode is synchronous for the first slice; moving it off the UI thread is
//! tracked in P3.4. The cache makes repeat paints a hash lookup.

use std::collections::{HashMap, VecDeque};

use luno_core::state::AppState;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Decoded RGBA textures retained for visible rows. 32 MiB ≈ 128 row covers
/// at 256²; the list only paints a screenful, so this is generous.
pub const TEXTURE_BUDGET_BYTES: usize = 32 * 1024 * 1024;

/// Decoded RGBA pixels, `Send` so a worker thread can hand them to the UI
/// thread (a `slint::Image` itself is not `Send`).
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub fn decode_rgba(bytes: &[u8]) -> Option<DecodedImage> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let rgba = decoded.to_rgba8();
    Some(DecodedImage { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

pub fn into_image(decoded: DecodedImage) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(decoded.width, decoded.height);
    buffer.make_mut_bytes().copy_from_slice(&decoded.rgba);
    Image::from_rgba8(buffer)
}

pub fn decode(bytes: &[u8]) -> Option<Image> {
    decode_rgba(bytes).map(into_image)
}

#[derive(Default)]
pub struct ArtworkTextures {
    entries: HashMap<String, (usize, Image)>,
    order: VecDeque<String>,
    bytes: usize,
    pub budget: usize,
    pub decodes: usize,
}

impl ArtworkTextures {
    pub fn new(budget: usize) -> Self {
        Self { entries: HashMap::new(), order: VecDeque::new(), bytes: 0, budget, decodes: 0 }
    }

    fn insert(&mut self, id: String, image: Image) {
        let size = (image.size().width as usize) * (image.size().height as usize) * 4;
        if let Some((previous, _)) = self.entries.insert(id.clone(), (size, image)) {
            self.bytes = self.bytes.saturating_sub(previous);
        }
        self.bytes += size;
        self.order.retain(|entry| entry != &id);
        self.order.push_back(id);
        while self.bytes > self.budget {
            let Some(evicted) = self.order.pop_front() else { break };
            if let Some((size, _)) = self.entries.remove(&evicted) {
                self.bytes = self.bytes.saturating_sub(size);
            }
        }
    }

    /// Already-decoded texture for a track, touching its LRU position.
    pub fn get(&mut self, track_id: &str) -> Option<Image> {
        let (_, image) = self.entries.get(track_id)?;
        let image = image.clone();
        self.order.retain(|entry| entry != track_id);
        self.order.push_back(track_id.to_string());
        Some(image)
    }

    /// Adopt a texture decoded elsewhere (worker thread) without decoding
    /// again. Keeps the same byte budget and eviction policy.
    pub fn insert_image(&mut self, track_id: String, image: Image) {
        self.insert(track_id, image);
    }

    /// Texture for a track, decoding on first sight. Missing art (or a
    /// non-macOS build without the extractor) yields an empty image.
    #[cfg(target_os = "macos")]
    pub fn for_track(&mut self, state: &AppState, track_id: &str) -> Image {
        if let Some(image) = self.get(track_id) {
            return image;
        }
        let Some(raw) = state.track_artwork_image(track_id, luno_core::library::artwork::ROW_ARTWORK_DIM) else {
            return Image::default();
        };
        let Some(image) = decode(&raw.bytes) else { return Image::default() };
        self.decodes += 1;
        self.insert_image(track_id.to_string(), image.clone());
        image
    }

    #[cfg(not(target_os = "macos"))]
    pub fn for_track(&mut self, _state: &AppState, _track_id: &str) -> Image {
        Image::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let frame: image::RgbImage = image::ImageBuffer::from_fn(width, height, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
            .encode_image(&frame)
            .expect("fixture encodes");
        out
    }

    #[test]
    fn decode_produces_rgba_texture_at_source_dimensions() {
        let image = decode(&jpeg(64, 32)).expect("decodes");
        assert_eq!((image.size().width, image.size().height), (64, 32));
        assert!(decode(b"not an image").is_none());
    }

    #[test]
    fn texture_cache_stays_within_its_byte_budget() {
        // One 64x64 RGBA texture is 16 KiB.
        let mut cache = ArtworkTextures::new(40 * 1024);
        let texture = decode(&jpeg(64, 64)).expect("decodes");
        for index in 0..10 {
            cache.insert(format!("t{index}"), texture.clone());
        }
        assert!(cache.bytes <= cache.budget, "budget holds: {}", cache.bytes);
        assert!(cache.entries.len() < 10, "oldest textures were evicted");
        assert!(cache.entries.contains_key("t9"), "newest texture is retained");
    }
}
