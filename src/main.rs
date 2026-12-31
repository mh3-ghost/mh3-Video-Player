#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Entry point: window, event loop, and the small amount of wiring the UI needs.

mod player;
mod ui;
mod utils;

use std::io::Cursor;
use std::sync::Arc;

use winit::event_loop::EventLoop;
use winit::window::{Icon, WindowBuilder};

fn app_icon() -> anyhow::Result<Icon> {
    let decoder = png::Decoder::new(Cursor::new(include_bytes!(
        "../assets/mh3-video-player-icon.png"
    )));
    let mut reader = decoder.read_info()?;
    let mut pixels = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut pixels)?;
    let rgba = pixels[..frame.buffer_size()].to_vec();
    Icon::from_rgba(rgba, frame.width, frame.height)
        .map_err(|error| anyhow::anyhow!("invalid application icon: {error}"))
}

fn main() -> anyhow::Result<()> {
    utils::logger::init_file(utils::settings::Settings::log_path());
    // A release build aborts on a panic instead of unwinding, so this hook is
    // the only chance to write down what went wrong and where.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        utils::logger::error(&format!("panic: {info}"));
        utils::logger::flush();
        previous_hook(info);
    }));
    utils::logger::info(&format!(
        "video-player {} starting",
        env!("CARGO_PKG_VERSION")
    ));

    // Every argument is a playlist entry; the first one starts playing.
    let files: Vec<String> = std::env::args().skip(1).collect();
    // A second launch hands its files to the running window and exits; if the
    // handoff lands nowhere the launch starts its own window instead.
    let instance = utils::instance::acquire();
    if instance.is_none() && utils::instance::hand_off(&files) {
        return Ok(());
    }
    let _instance = instance;
    let event_loop = EventLoop::new()?;
    let window = Arc::new(
        WindowBuilder::new()
            .with_title("MH3 Video Player")
            .with_window_icon(Some(app_icon()?))
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 780.0))
            .with_min_inner_size(ui::NORMAL_MIN_WINDOW_SIZE)
            .build(&event_loop)?,
    );

    let mut app = ui::App::new(files, window, event_loop.create_proxy())?;

    // winit 0.29: `run` takes the handler only; control flow is set through the
    // event loop target (`elwt.exit()` / `elwt.set_control_flow(..)`).
    event_loop.run(move |event, elwt| {
        let mut control_flow = elwt.control_flow();
        app.handle_event(elwt, &mut control_flow, event);
        elwt.set_control_flow(control_flow);
    })?;

    Ok(())
}
