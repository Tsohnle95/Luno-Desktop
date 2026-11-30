//! Headless UI renderer for visual review.
//!
//! Renders the real Slint component with the software renderer into a PNG, so
//! layout can be checked without a window server (CI, remote sessions, or while
//! another app owns the Space).
//!
//! Note: standard widgets follow the platform colour scheme. The headless
//! backend reports light, so buttons/search render light in snapshots while the
//! real app follows the system appearance (dark on this machine).
//!
//! Run: scripts/render-native-ui.sh [output.png]

slint::include_modules!();

use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{Platform, WindowAdapter};
use slint::{Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};
use std::rc::Rc;

struct HeadlessPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn swatch(seed: u32) -> Image {
    let mut buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::new(40, 40);
    let pixels = buffer.make_mut_bytes();
    for y in 0..40u32 {
        for x in 0..40u32 {
            let index = ((y * 40 + x) * 4) as usize;
            pixels[index] = (40 + (seed * 31 + x * 3) % 180) as u8;
            pixels[index + 1] = (40 + (seed * 17 + y * 4) % 160) as u8;
            pixels[index + 2] = (60 + (seed * 7 + (x + y) * 2) % 150) as u8;
            pixels[index + 3] = 255;
        }
    }
    Image::from_rgba8(buffer)
}

fn track(id: &str, title: &str, artist: &str, album: &str, favorite: bool) -> TrackRow {
    TrackRow {
        id: id.into(),
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        favorite,
    }
}

fn main() {
    let window = MinimalSoftwareWindow::new(slint::platform::software_renderer::RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(HeadlessPlatform { window: window.clone() })).expect("headless platform");

    let ui = MainWindow::new().expect("component");
    let rows = vec![
        track("t1", "22 (feat. Delaney)", "Abstract", "Rare Seconds", false),
        track("t2", "Exposed (feat. Roze)", "Abstract", "Rare Seconds", true),
        track("t3", "I Do This (feat. Roze)", "Abstract", "Rare Seconds", false),
        track("t4", "I'm Done", "Abstract", "", false),
        track("t5", "I'm Good (feat. Roze & Drumma Battalion)", "Abstract", "Rare Seconds", false),
        track("t6", "LA Vibes", "Atmosphere", "Vibes", false),
        track("t7", "Never Gonna Die", "Abstract", "", false),
        track("t8", "Neverland (ft. Ruth B) (Prod. Blulake)", "Abstract", "", false),
        track("t9", "Not Alone", "Abstract", "", false),
    ];
    ui.set_tracks(ModelRc::from(Rc::new(VecModel::from(rows))));
    let scopes = vec![
        ScopeRow { id: "all".into(), name: "All Music".into(), count: 4339 },
        ScopeRow { id: "favorites".into(), name: "Favorites".into(), count: 16 },
        ScopeRow { id: "unsorted".into(), name: "Unsorted".into(), count: 79 },
        ScopeRow { id: "playlist:abstract".into(), name: "Abstract".into(), count: 13 },
        ScopeRow { id: "playlist:atmosphere".into(), name: "Atmosphere".into(), count: 7 },
    ];
    ui.set_scopes(ModelRc::from(Rc::new(VecModel::from(scopes))));
    ui.set_scope_id("all".into());
    ui.set_scope_name("All Music".into());
    ui.set_status("4339 tracks · Collection order".into());
    ui.set_route("library".into());
    ui.set_now_playing("22 (feat. Delaney)".into());
    ui.set_position_label("1:24".into());
    ui.set_duration_label("3:28".into());
    let swatches: Vec<Image> = (0..9).map(swatch).collect();
    let cache = Rc::new(std::cell::RefCell::new(swatches));
    let lookup = cache.clone();
    ui.on_artwork_for(move |id| {
        let index = id.rsplit('t').next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(1);
        lookup.borrow().get(index.saturating_sub(1) % 9).cloned().unwrap_or_default()
    });

    ui.show().expect("show");
    window.set_size(slint::PhysicalSize::new(1180, 720));
    slint::platform::update_timers_and_animations();
    window.request_redraw();

    let width = 1180;
    let height = 720;
    let mut buffer = vec![Rgb8Pixel { r: 18, g: 18, b: 18 }; width * height];
    window.draw_if_needed(|renderer| { renderer.render(&mut buffer, width); });

    let mut png = image::RgbImage::new(width as u32, height as u32);
    for (index, pixel) in buffer.iter().enumerate() {
        png.put_pixel((index % width) as u32, (index / width) as u32, image::Rgb([pixel.r, pixel.g, pixel.b]));
    }
    let out = std::env::args().nth(1).unwrap_or_else(|| "/tmp/luno-render.png".into());
    png.save(&out).expect("write png");
    println!("rendered {out}");
}
