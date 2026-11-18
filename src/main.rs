//! Entry point: window, event loop, and the small amount of wiring the UI needs.

mod player;
mod ui;
mod utils;

use std::sync::Arc;

use winit::event_loop::EventLoop;
use winit::window::WindowBuilder;

fn main() -> anyhow::Result<()> {
    utils::logger::init_file(utils::settings::Settings::log_path());
    utils::logger::info(&format!(
        "video-player {} starting",
        env!("CARGO_PKG_VERSION")
    ));

    // Every argument is a playlist entry; the first one starts playing.
    let files: Vec<String> = std::env::args().skip(1).collect();
    let event_loop = EventLoop::new()?;
    let window = Arc::new(
        WindowBuilder::new()
            .with_title("MH3 Video Player")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 780.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(640.0, 400.0))
            .build(&event_loop)?,
    );

    let mut app = ui::App::new(files, window)?;

    // winit 0.29: `run` takes the handler only; control flow is set through the
    // event loop target (`elwt.exit()` / `elwt.set_control_flow(..)`).
    event_loop.run(move |event, elwt| {
        let mut control_flow = elwt.control_flow();
        app.handle_event(elwt, &mut control_flow, event);
        elwt.set_control_flow(control_flow);
    })?;

    Ok(())
}
