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

#[path = "../app.rs"]
mod app;

#[path = "../artwork.rs"]
mod artwork;

use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{Platform, WindowAdapter};
use slint::{Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};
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
        duration_label: "3:28".into(),
        added_label: "Apr 18, 2026".into(),
    }
}

fn apply_home_fixtures(ui: &MainWindow) {

            ui.set_route("home".into());
            ui.set_home_summary("4339 tracks · 63 playlists · 16 favorites".into());
            ui.set_home_greeting("Good evening".into());
            ui.set_home_subtitle("4339 songs in your library — your next favorite is waiting.".into());
            let recent_rows = vec![
                track("t1", "22 (feat. Delaney)", "Abstract", "Rare Seconds", false),
                track("t2", "Exposed (feat. Roze)", "Abstract", "Rare Seconds", true),
            ];
            let recent_cards: Vec<HomeCard> = recent_rows
                .iter()
                .enumerate()
                .map(|(index, row)| HomeCard {
                    id: row.id.clone(),
                    key: "".into(),
                    title: row.title.clone(),
                    subtitle: row.artist.clone(),
                    art: swatch(index as u32),
                })
                .collect();
            if ui.get_home_recent_cards().row_count() == 0 {
                ui.set_home_recent_cards(ModelRc::from(Rc::new(VecModel::from(recent_cards))));
            }
            ui.set_home_recent(ModelRc::from(Rc::new(VecModel::from(recent_rows.clone()))));
            let favorite_rows = vec![track("t2", "Exposed (feat. Roze)", "Abstract", "Rare Seconds", true)];
            let favorite_cards: Vec<HomeCard> = favorite_rows
                .iter()
                .enumerate()
                .map(|(index, row)| HomeCard {
                    id: row.id.clone(),
                    key: "".into(),
                    title: row.title.clone(),
                    subtitle: row.artist.clone(),
                    art: swatch(index as u32 + 2),
                })
                .collect();
            if ui.get_home_favorite_cards().row_count() == 0 {
                ui.set_home_favorite_cards(ModelRc::from(Rc::new(VecModel::from(favorite_cards))));
            }
            ui.set_home_favorites(ModelRc::from(Rc::new(VecModel::from(favorite_rows))));
            let popular_cards: Vec<HomeCard> = recent_rows
                .iter()
                .enumerate()
                .map(|(index, row)| HomeCard {
                    id: row.id.clone(),
                    key: "".into(),
                    title: row.title.clone(),
                    subtitle: row.artist.clone(),
                    art: swatch(index as u32 + 4),
                })
                .collect();
            if ui.get_home_popular_cards().row_count() == 0 {
                ui.set_home_popular_cards(ModelRc::from(Rc::new(VecModel::from(popular_cards))));
            }
            ui.set_recommendations(ModelRc::from(Rc::new(VecModel::from(vec![
                RecRow { artist: "Abstract".into(), title: "22".into(), key: "Abstract-22".into(), score: "92%".into() },
                RecRow { artist: "Abstract".into(), title: "Exposed".into(), key: "Abstract-Exposed".into(), score: "88%".into() },
                RecRow { artist: "Bonobo".into(), title: "Kong".into(), key: "Bonobo-Kong".into(), score: "81%".into() },
                RecRow { artist: "Tycho".into(), title: "Awake".into(), key: "Tycho-Awake".into(), score: "74%".into() },
            ]))));
}

fn apply_route(ui: &MainWindow, route: &str) {
    if route == "library" {
        // "All Music" hashes to gradient 4 in the web shell; mirror it here so
        // the hero snapshot matches the reference.
        ui.set_hero_start(slint::Color::from_rgb_u8(0x9b, 0x59, 0xb6));
        ui.set_hero_end(slint::Color::from_rgb_u8(0x6c, 0x34, 0x83));
    }
    match route {
        "discover" => {
            ui.set_route("discover".into());
            ui.set_discover_status("ListenBrainz recommendations".into());
            ui.set_preview_status("Previewing Kong · 2/4 ready".into());
            ui.set_recommendations(ModelRc::from(Rc::new(VecModel::from(vec![
                RecRow { key: "a-k".into(), title: "Kong".into(), artist: "Bonobo".into(), score: "90%".into() },
                RecRow { key: "a-ki".into(), title: "Kiara".into(), artist: "Bonobo".into(), score: "80%".into() },
                RecRow { key: "a-be".into(), title: "Bambro Koyo Ganda".into(), artist: "Bonobo".into(), score: "70%".into() },
            ]))));
        }
        "download" => {
            ui.set_route("download".into());
            ui.set_download_status("Downloading… 2 queued".into());
            ui.set_search_results(ModelRc::from(Rc::new(VecModel::from(vec![
                SearchRow { title: "Kong".into(), artist: "Bonobo".into(), duration: "3:58".into(), index: 0 },
                SearchRow { title: "Kiara".into(), artist: "Bonobo".into(), duration: "3:50".into(), index: 1 },
            ]))));
            ui.set_jobs(ModelRc::from(Rc::new(VecModel::from(vec![JobRow {
                id: "native-dl-1".into(),
                label: "Bonobo - Kong".into(),
                detail: "Kiara · finalizing".into(),
                state: "Running".into(),
                progress: 0.62,
                terminal: false,
                retryable: false,
            }]))));
        }
        "settings" => {
            ui.set_route("settings".into());
            ui.set_music_root("/Users/tdawg/Music/app_music_folder".into());
            ui.set_media_keys_status("Media keys: active".into());
            ui.set_cookie_browser("firefox".into());
        }
        "artwork" => {
            ui.set_route("artwork".into());
            ui.set_art_status("2 tracks without artwork".into());
            ui.set_missing_art(ModelRc::from(Rc::new(VecModel::from(vec![
                ArtRow { id: "t1".into(), title: "22 (feat. Delaney)".into(), artist: "Abstract".into() },
                ArtRow { id: "t2".into(), title: "I'm Done".into(), artist: "Abstract".into() },
            ]))));
            ui.set_art_candidates(ModelRc::from(Rc::new(VecModel::from(vec![ArtCandidateRow {
                id: "c1".into(),
                track: "t1".into(),
                label: "Rare Seconds · Abstract · 1999 · 90%".into(),
            }]))));
        }
        "sync" => {
            ui.set_route("sync".into());
            ui.set_sync_status("1 unresolved entry".into());
            ui.set_sync_playlists(ModelRc::from(Rc::new(VecModel::from(vec![SyncPlaylistRow {
                id: "p1".into(), name: "Late night".into(), unresolved: 1,
            }]))));
            ui.set_sync_issues(ModelRc::from(Rc::new(VecModel::from(vec![SyncIssueRow {
                playlist: "p1".into(), video: "v1".into(), title: "Kiara".into(),
                detail: "unavailable · 1 local match(es)".into(), can_resolve: true,
            }]))));
        }
        "transfer" => {
            ui.set_route("transfer".into());
            ui.set_transfer_destination("/Users/tdawg/Music/app_music_folder".into());
            ui.set_transfer_status("Exported 1321852 bytes".into());
        }
        "queue" => {
            ui.set_queue_visible(true);
            ui.set_queue_rows(ModelRc::from(Rc::new(VecModel::from(vec![
                QueueRow { id: "q1".into(), title: "22 (feat. Delaney)".into(), artist: "Abstract".into(), current: true },
                QueueRow { id: "q2".into(), title: "Exposed (feat. Roze)".into(), artist: "Abstract".into(), current: false },
                QueueRow { id: "q3".into(), title: "I Do This (feat. Roze)".into(), artist: "Abstract".into(), current: false },
            ]))));
        }
        "song" => {
            ui.set_route("song".into());
            ui.set_song(TrackRow {
                id: "t1".into(),
                title: "22 (feat. Delaney)".into(),
                artist: "Abstract".into(),
                album: "Rare Seconds".into(),
                favorite: true,
                duration_label: "3:28".into(),
                added_label: "Apr 18, 2026".into(),
            });
            ui.set_collection_art_id("t1".into());
        }
        "collection" => {
            ui.set_route("collection".into());
            ui.set_collection_kind("Artist".into());
            ui.set_collection_title("Abstract".into());
            ui.set_collection_subtitle("13 tracks".into());
            ui.set_collection_rows(ModelRc::from(Rc::new(VecModel::from(vec![
                track("t1", "22 (feat. Delaney)", "Abstract", "Rare Seconds", false),
                track("t2", "Exposed (feat. Roze)", "Abstract", "Rare Seconds", true),
                track("t3", "I Do This (feat. Roze)", "Abstract", "Rare Seconds", false),
            ]))));
            ui.set_collection_art_id("t2".into());
        }
        "home" => {
            apply_home_fixtures(ui);
        }
        "idle" => {
            ui.set_route("library".into());
            ui.set_now_playing("—".into());
            ui.set_now_playing_artist("".into());
            ui.set_current_track_id("".into());
            ui.set_playing(false);
            ui.set_progress(0.0);
            ui.set_position_label("0:00".into());
            ui.set_duration_label("0:00".into());
            ui.set_volume(0.75);
        }
        "recent" => {
            ui.set_route("recent".into());
            ui.set_recent_rows(ModelRc::from(Rc::new(VecModel::from(vec![
                track("t1", "22 (feat. Delaney)", "Abstract", "Rare Seconds", false),
                track("t3", "I Do This (feat. Roze)", "Abstract", "Rare Seconds", false),
            ]))));
        }
        "dialog-delete" => {
            ui.set_route("library".into());
            ui.set_delete_files(ModelRc::from(Rc::new(VecModel::from(vec![
                "/Users/tdawg/Music/other/22 (feat. Delaney).m4a".to_string(),
                "/Users/tdawg/Music/backup/22 (feat. Delaney).m4a".to_string(),
            ].into_iter().map(Into::into).collect::<Vec<slint::SharedString>>()))));
            ui.set_dialog_title("Delete track".into());
            ui.set_dialog("delete-track".into());
        }
        "dialog-edit" => {
            ui.set_route("library".into());
            ui.set_edit_artist("Abstract".into());
            ui.set_edit_title("22 (feat. Delaney)".into());
            ui.set_dialog_title("Edit metadata".into());
            ui.set_dialog_detail("t1".into());
            ui.set_dialog("edit-track".into());
        }
        "dialog-url" => {
            ui.set_route("library".into());
            ui.set_dialog_title("Late night".into());
            ui.set_dialog_detail("p1".into());
            ui.set_dialog("playlist-url".into());
        }
        "dialog-candidates" => {
            ui.set_route("sync".into());
            ui.set_sync_status("2 alternate sources".into());
            ui.set_sync_candidates(ModelRc::from(Rc::new(VecModel::from(vec![
                SyncCandidateRow { playlist: "p1".into(), video: "v1".into(), source: "alt1".into(), label: "Kiara (Official Audio) · Bonobo · 3:50".into() },
                SyncCandidateRow { playlist: "p1".into(), video: "v1".into(), source: "alt2".into(), label: "Kiara (Live) · Bonobo · 4:12".into() },
            ]))));
            ui.set_dialog("sync-candidates".into());
        }
        "video" => {
            ui.set_route("library".into());
            ui.set_video_enabled(true);
            ui.set_video_status("Video".into());
            let mut buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::new(480, 270);
            let pixels = buffer.make_mut_bytes();
            for y in 0..270u32 {
                for x in 0..480u32 {
                    let index = ((y * 480 + x) * 4) as usize;
                    pixels[index] = (40 + (x * 2) % 180) as u8;
                    pixels[index + 1] = (60 + (y * 2) % 160) as u8;
                    pixels[index + 2] = 120;
                    pixels[index + 3] = 255;
                }
            }
            ui.set_video_frame(Image::from_rgba8(buffer));
        }
        "video-wait" => {
            ui.set_route("library".into());
            ui.set_video_enabled(true);
            ui.set_video_status("Downloading video… 99%".into());
        }
        "home-scrolled" => {
            ui.set_route("home".into());
            ui.set_home_scroll(-380.0);
            apply_home_fixtures(ui);
        }
        "playing" => {
            ui.set_route("library".into());
            ui.set_playing(true);
            ui.set_progress(0.42);
            ui.set_position_label("1:27".into());
            ui.set_duration_label("3:28".into());
            ui.set_now_playing("22 (feat. Delaney)".into());
            ui.set_now_playing_artist("Abstract".into());
            ui.set_current_track_id("t1".into());
            ui.set_current_favorite(true);
            ui.set_shuffle_on(true);
            ui.set_queue_visible(true);
            ui.set_queue_rows(ModelRc::from(Rc::new(VecModel::from(vec![
                QueueRow { id: "q1".into(), title: "22 (feat. Delaney)".into(), artist: "Abstract".into(), current: true },
                QueueRow { id: "q2".into(), title: "Exposed (feat. Roze)".into(), artist: "Abstract".into(), current: false },
                QueueRow { id: "q3".into(), title: "I Do This (feat. Roze)".into(), artist: "Abstract".into(), current: false },
            ]))));
        }
        _ => {}
    }

}

/// Renders every state and fails when a frame is blank or nearly monochrome.
/// This is a cheap structural guard against "the UI renders nothing" on any
/// platform, without pixel-perfect baselines that fonts would make brittle.
fn check_states(ui: &MainWindow, window: &MinimalSoftwareWindow) -> bool {
    let routes = [
        "library", "playing", "discover", "download", "settings", "queue", "artwork", "sync",
        "transfer", "home", "recent", "song", "collection", "dialog-delete", "dialog-edit",
        "dialog-url", "dialog-candidates", "video", "video-wait", "home-scrolled", "idle",
    ];
    let mut ok = true;
    for route in routes {
        reset_baseline(ui);
        apply_route(ui, route);
        // Force a full repaint so the painted-ratio reflects the whole frame,
        // not just the damaged region (which could hide a blank shell).
        window.set_size(slint::PhysicalSize::new(1, 1));
        slint::platform::update_timers_and_animations();
        {
            let (width, height) = render_size();
            window.set_size(slint::PhysicalSize::new(width as u32, height as u32));
        }
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let (width, height) = render_size();
        let mut buffer = vec![Rgb8Pixel { r: 18, g: 18, b: 18 }; width * height];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, width);
        });
        let mut painted = 0usize;
        let mut colors = std::collections::HashSet::new();
        for pixel in &buffer {
            colors.insert((pixel.r, pixel.g, pixel.b));
            if (pixel.r, pixel.g, pixel.b) != (18, 18, 18) {
                painted += 1;
            }
        }
        let ratio = painted as f64 / buffer.len() as f64;
        let pass = ratio > 0.001 && colors.len() > 20;
        ok &= pass;
        println!(
            "state {route}: {} ({:.1}% painted, {} colors)",
            if pass { "ok" } else { "FAILED" },
            ratio * 100.0,
            colors.len()
        );
    }
    ok
}

/// Re-establishes a neutral state so every route actually dirties the scene:
/// re-applying an unchanged property (e.g. queue-visible from the previous
/// state) would otherwise leave draw_if_needed with nothing to paint.
fn reset_baseline(ui: &MainWindow) {
    ui.set_route("library".into());
    ui.set_dialog("".into());
    // The shell opens with the queue visible; mirror that in staged snapshots.
    ui.set_queue_visible(true);
    ui.set_video_enabled(false);
    ui.set_playing(false);
}

fn render_size() -> (usize, usize) {
    let env = |key: &str, default: usize| {
        std::env::var(key).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
    };
    (env("LUNO_RENDER_W", 1180), env("LUNO_RENDER_H", 720))
}

fn render_window(window: &MinimalSoftwareWindow, out: &std::path::Path, buffer: &mut [Rgb8Pixel]) {
    let (width, height) = render_size();
    window.draw_if_needed(|renderer| {
        renderer.render(buffer, width);
    });
    let mut png = image::RgbImage::new(width as u32, height as u32);
    for (index, pixel) in buffer.iter().enumerate() {
        png.put_pixel((index % width) as u32, (index / width) as u32, image::Rgb([pixel.r, pixel.g, pixel.b]));
    }
    png.save(out).expect("write png");
    println!("rendered {}", out.display());
}

fn normalized(title: &str) -> String {
    title
        .split(" (")
        .next()
        .unwrap_or(title)
        .split(" - ")
        .next()
        .unwrap_or(title)
        .trim()
        .to_lowercase()
}

fn main() {
    let window = MinimalSoftwareWindow::new(slint::platform::software_renderer::RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(HeadlessPlatform { window: window.clone() })).expect("headless platform");

    let live = std::env::args().any(|argument| argument == "--live");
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
    ui.set_tracks(ModelRc::from(Rc::new(VecModel::from(rows.clone()))));
    let scopes = vec![
        ScopeRow { id: "all".into(), name: "All Music".into(), count: 4339, art1: "t1".into(), art2: "t2".into(), art3: "t3".into(), art4: "t4".into() },
        ScopeRow { id: "favorites".into(), name: "Favorites".into(), count: 16, art1: "t2".into(), art2: "t3".into(), art3: "".into(), art4: "".into() },
        ScopeRow { id: "unsorted".into(), name: "Unsorted".into(), count: 79, art1: "t3".into(), art2: "t4".into(), art3: "".into(), art4: "".into() },
        ScopeRow { id: "playlist:abstract".into(), name: "Abstract".into(), count: 13, art1: "t1".into(), art2: "t2".into(), art3: "t3".into(), art4: "".into() },
        ScopeRow { id: "playlist:atmosphere".into(), name: "Atmosphere".into(), count: 7, art1: "t3".into(), art2: "t1".into(), art3: "".into(), art4: "".into() },
    ];
    ui.set_scopes(ModelRc::from(Rc::new(VecModel::from(scopes))));
    ui.set_scope_id("all".into());
    ui.set_scope_name("All Music".into());
    ui.set_status("4339 tracks · Collection order".into());
    if std::env::args().any(|arg| arg == "--live") {
        let state = app::bootstrap(None).expect("live engine");
        let snapshot = state.library();
        let scopes: Vec<ScopeRow> = app::scopes(&snapshot)
            .into_iter()
            .map(|entry| {
                let art = app::scope_sample_ids(&snapshot, &entry.id, 4);
                let mut art = art.into_iter();
                ScopeRow {
                    id: entry.id.into(),
                    name: entry.name.into(),
                    count: entry.count as i32,
                    art1: art.next().unwrap_or_default().into(),
                    art2: art.next().unwrap_or_default().into(),
                    art3: art.next().unwrap_or_default().into(),
                    art4: art.next().unwrap_or_default().into(),
                }
            })
            .collect();
        ui.set_scopes(ModelRc::from(Rc::new(VecModel::from(scopes))));
        let mut rows: Vec<TrackRow> = app::rows_for_scope(&snapshot, "all")
            .into_iter()
            .map(|row| TrackRow {
                id: row.id.clone().into(),
                title: row.title.clone().into(),
                artist: row.artist.clone().into(),
                album: row.album.clone().into(),
                favorite: row.favorite,
                duration_label: app::format_duration(row.duration_ms).into(),
                added_label: app::format_added(row.added_ms).into(),
            })
            .collect();
        // Hero mosaic uses the scope order (before the table sort), as the web does.
        let hero_ids: Vec<slint::SharedString> =
            rows.iter().take(4).map(|row| row.id.clone()).collect();
        ui.set_hero_art_ids(ModelRc::from(Rc::new(VecModel::from(hero_ids))));
        // The reference capture is sorted by title; sort the live rows to match
        // so the paired comparison uses the same order.
        rows.sort_by(|left, right| {
            left.title.to_lowercase().cmp(&right.title.to_lowercase())
        });
        ui.set_status(format!("{} tracks · Title", rows.len()).into());
        ui.set_home_summary(
            format!(
                "{} tracks · {} playlists · {} favorites",
                rows.len(),
                snapshot.playlists.len(),
                rows.iter().filter(|row| row.favorite).count()
            )
            .into(),
        );
        ui.set_home_greeting(app::home_greeting().into());
        ui.set_home_subtitle(
            format!("{} songs in your library — your next favorite is waiting.", rows.len()).into(),
        );
        let recent: Vec<TrackRow> = rows.iter().take(10).cloned().collect();
        let favorites: Vec<TrackRow> = rows.iter().filter(|row| row.favorite).take(10).cloned().collect();
        ui.set_home_recent(ModelRc::from(Rc::new(VecModel::from(recent.clone()))));
        ui.set_home_favorites(ModelRc::from(Rc::new(VecModel::from(favorites.clone()))));
        if let Some(first) = rows.first() {
            ui.set_queue_current(QueueRow {
                id: first.id.clone(),
                title: first.title.clone(),
                artist: first.artist.clone(),
                current: true,
            });
        }
        let queue: Vec<QueueRow> = rows
            .iter()
            .skip(1)
            .take(6)
            .map(|row| QueueRow {
                id: row.id.clone(),
                title: row.title.clone(),
                artist: row.artist.clone(),
                current: false,
            })
            .collect();
        ui.set_queue_rows(ModelRc::from(Rc::new(VecModel::from(queue))));
        if let Some(playlist) = snapshot.playlists.first() {
            ui.set_queue_source(playlist.name.clone().into());
        }
        // Mirror the reference state for layout comparison where possible.
        ui.set_volume(0.75);
        let reference_track = rows
            .iter()
            .find(|row| row.title.to_lowercase().contains("pandemonium"))
            .cloned();
        if let Some(first) = reference_track.as_ref().or_else(|| rows.first()) {
            ui.set_now_playing(first.title.clone());
            ui.set_now_playing_artist(first.artist.clone());
            ui.set_current_track_id(first.id.clone());
            ui.set_playing(true);
            ui.set_progress(0.35);
            ui.set_position_label("1:24".into());
            ui.set_duration_label(first.duration_label.clone());
        }
        ui.set_tracks(ModelRc::from(Rc::new(VecModel::from(rows.clone()))));
        // Real covers, like the running app: decode through the engine.
        let textures = Rc::new(std::cell::RefCell::new(artwork::ArtworkTextures::new(artwork::TEXTURE_BUDGET_BYTES)));
        let lookup: Rc<std::cell::RefCell<std::collections::HashMap<String, String>>> =
            Rc::new(std::cell::RefCell::new(
                snapshot
                    .tracks
                    .iter()
                    .map(|track| (format!("{}|{}", track.artist.as_deref().unwrap_or("").trim().to_lowercase(), normalized(&track.title)), track.id.0.clone()))
                    .collect(),
            ));
        let state_for_art = state.clone();
        let textures_for_art = textures.clone();
        ui.on_artwork_for(move |id| textures_for_art.borrow_mut().for_track(&state_for_art, id.as_str()));
        let by_artist: Rc<std::cell::RefCell<std::collections::HashMap<String, String>>> =
            Rc::new(std::cell::RefCell::new(
                snapshot
                    .tracks
                    .iter()
                    .filter_map(|track| {
                        let artist = track.artist.as_deref().unwrap_or("").trim().to_lowercase();
                        (!artist.is_empty()).then(|| (artist, track.id.0.clone()))
                    })
                    .collect(),
            ));
        let textures_for_rec = textures.clone();
        let state_for_rec = state.clone();
        ui.on_artwork_for_rec(move |artist, title| {
            let key = format!("{}|{}", artist.trim().to_lowercase(), normalized(title.as_str()));
            let id = lookup.borrow().get(&key).cloned().or_else(|| by_artist.borrow().get(artist.trim().to_lowercase().as_str()).cloned());
            match id {
                Some(id) => textures_for_rec.borrow_mut().for_track(&state_for_rec, &id),
                None => slint::Image::default(),
            }
        });
        // Card models carry real artwork, like the app's Home refresh.
        let cards_from = |rows: &[TrackRow]| -> Vec<HomeCard> {
            rows.iter()
                .map(|row| HomeCard {
                    id: row.id.clone(),
                    key: "".into(),
                    title: row.title.clone(),
                    subtitle: row.artist.clone(),
                    art: textures.borrow_mut().for_track(&state, row.id.as_str()),
                })
                .collect()
        };
        ui.set_home_recent_cards(ModelRc::from(Rc::new(VecModel::from(cards_from(&recent)))));
        ui.set_home_favorite_cards(ModelRc::from(Rc::new(VecModel::from(cards_from(&favorites)))));
        // Most popular: the live renderer has no play statistics, so mirror the
        // section with the first ranked rows to keep the layout comparable.
        let popular: Vec<HomeCard> = cards_from(&rows.iter().take(4).cloned().collect::<Vec<_>>());
        ui.set_home_popular_cards(ModelRc::from(Rc::new(VecModel::from(popular))));
    }

    ui.set_route("library".into());
    if !live {
        // Fixture transport values; live mode sets these from the real track.
        ui.set_now_playing("22 (feat. Delaney)".into());
        ui.set_position_label("1:24".into());
        ui.set_duration_label("3:28".into());
    }
    let swatches: Vec<Image> = (0..9).map(swatch).collect();
    let cache = Rc::new(std::cell::RefCell::new(swatches));
    if !live {
    let lookup = cache.clone();
    {
        let lookup = cache.clone();
        ui.on_artwork_for_rec(move |artist, _title| {
            if artist.eq_ignore_ascii_case("Abstract") {
                lookup.borrow().first().cloned().unwrap_or_default()
            } else {
                slint::Image::default()
            }
        });
    }
    ui.on_artwork_for(move |id| {
        if id.is_empty() {
            return slint::Image::default();
        }
        let hash = id.bytes().fold(0u32, |acc, byte| acc.wrapping_mul(31).wrapping_add(byte as u32));
        lookup.borrow().get((hash % 9) as usize).cloned().unwrap_or_default()
    });
    }

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--check") {
        ui.show().expect("show");
        {
            let (width, height) = render_size();
            window.set_size(slint::PhysicalSize::new(width as u32, height as u32));
        }
        if !check_states(&ui, &window) {
            std::process::exit(1);
        }
        return;
    }
    let all = args.iter().any(|arg| arg == "--all") || args.get(1).map(|arg| arg == "all").unwrap_or(false);
    let out = if all {
        let dir = args.iter().skip(1).find(|arg| !arg.starts_with("--") && arg.as_str() != "all").cloned().unwrap_or_else(|| "/tmp".into());
        dir
    } else {
        args.get(1).cloned().unwrap_or_else(|| "/tmp/luno-render.png".into())
    };
    ui.show().expect("show");
    if all {
        let directory = std::path::Path::new(&out);
        std::fs::create_dir_all(directory).expect("snapshot dir");
        let (width, height) = render_size();
        let mut buffer = vec![Rgb8Pixel { r: 18, g: 18, b: 18 }; width * height];
        for route in [
            "library", "playing", "discover", "download", "settings", "queue", "artwork", "sync",
            "transfer", "home", "recent", "song", "collection", "dialog-delete", "dialog-edit",
            "dialog-url", "dialog-candidates", "video", "video-wait", "home-scrolled", "idle",
        ] {
            reset_baseline(&ui);
            apply_route(&ui, route);
            // draw_if_needed only repaints the damaged region; toggling the size
            // forces a full relayout and a whole-window repaint for every state.
            window.set_size(slint::PhysicalSize::new(1, 1));
            slint::platform::update_timers_and_animations();
            {
            let (width, height) = render_size();
            window.set_size(slint::PhysicalSize::new(width as u32, height as u32));
        }
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            render_window(&window, &directory.join(format!("ui-{route}.png")), &mut buffer);
        }
        return;
    }
    let route = args.get(2).cloned().unwrap_or_else(|| "library".into());
    apply_route(&ui, &route);
    ui.show().expect("show");
    {
            let (width, height) = render_size();
            window.set_size(slint::PhysicalSize::new(width as u32, height as u32));
        }
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let (width, height) = render_size();
        let mut buffer = vec![Rgb8Pixel { r: 18, g: 18, b: 18 }; width * height];
    render_window(&window, std::path::Path::new(&out), &mut buffer);
}
