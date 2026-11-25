//! Native Luno shell spike (migration P0.6).
//!
//! Validates the Slint toolchain end to end on the target machine: one UI
//! process, no webview, no base64 artwork. Engine wiring follows in P1.

slint::slint! {
    #[edition = "1.19"]
    import { Button } from "std-widgets.slint";

    export component SpikeWindow inherits Window {
        in-out property <string> engine-status: "starting";
        title: "Luno (native spike)";
        width: 520px;
        height: 220px;
        VerticalLayout {
            padding: 24px;
            spacing: 8px;
            Text { text: "Luno native spike"; font-size: 22px; font-weight: 700; }
            Text { text: "Slint + Rust engine — no webview, one process."; font-size: 13px; }
            HorizontalLayout {
                spacing: 8px;
                Button {
                    text: "Ping";
                    clicked => { root.engine-status = "pong"; }
                }
                Text { text: root.engine-status; vertical-alignment: center; }
            }
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // Engine is Tauri-free: it links into this process with no webview.
    let state = luno_desktop_lib::state::AppState::new(2);
    let library = state.library();
    let status = format!(
        "engine online: {} tracks · {} playlists",
        library.tracks.len(),
        library.playlists.len()
    );

    let window = SpikeWindow::new()?;
    window.set_engine_status(status.as_str().into());
    window.run()
}

#[cfg(test)]
mod tests {
    use crate::SpikeWindow;

    /// Headless component instantiation: proves the UI layer is testable in CI
    /// without a window server (foundation for the parity/screenshot suites).
    #[test]
    fn window_instantiates_without_a_display() {
        i_slint_backend_testing::init_no_event_loop();
        let window = SpikeWindow::new().expect("spike window instantiates");
        assert_eq!(window.get_engine_status(), "starting");
    }
}
