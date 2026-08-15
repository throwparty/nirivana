//! Deterministic winit window fixture for the T-015 integration harness.
//!
//! Opens `--count` windows, each reporting the given `--app-id` as its Wayland
//! application id. Windows stay open until the compositor connection dies (the
//! harness tears the nested session down), so the harness never has to race a
//! window that might quit on its own.
//!
//! Each window presents solid-color frames via softbuffer: a compositor only
//! maps an xdg surface once the client commits a buffer, so a fixture that
//! creates a window but never draws stays unmapped.
//!
//! The nesting niri session treats every toplevel the fixture maps as a window
//! with `app_id == --app-id`, letting nirivana's application inference and
//! restore cycle match windows deterministically (AC-002/AC-003).

use std::collections::HashMap;
use std::error::Error;
use std::num::NonZeroU32;

use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, OwnedDisplayHandle};
use winit::platform::wayland::WindowAttributesWayland;
use winit::window::{WindowId, WindowAttributes};

#[derive(Debug)]
struct Args {
    count: u32,
    app_id: String,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut count = 1;
        let mut app_id = String::from("nirivana-fixture");
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--count" => {
                    count = it.next().ok_or("--count needs a value")?.parse().map_err(|e| format!("bad --count: {e}"))?
                }
                "--app-id" => app_id = it.next().ok_or("--app-id needs a value")?,
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        Ok(Self { count, app_id })
    }
}

struct WindowState {
    surface: Surface<OwnedDisplayHandle, Box<dyn winit::window::Window>>,
    color: u32,
}

struct App {
    args: Args,
    windows: HashMap<WindowId, WindowState>,
    context: Context<OwnedDisplayHandle>,
}

impl App {
    fn redraw(&mut self, window_id: WindowId) {
        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        let size = state.surface.as_ref().surface_size();
        let (Some(width), Some(height)) = (
            NonZeroU32::new(size.width),
            NonZeroU32::new(size.height),
        ) else {
            return;
        };
        if state.surface.resize(width, height).is_err() {
            return;
        }
        let Ok(mut buffer) = state.surface.buffer_mut() else {
            return;
        };
        buffer.fill(state.color);
        if buffer.present().is_err() {
            return;
        }
    }
}

impl ApplicationHandler for App {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        for index in 0..self.args.count {
            let title = if self.args.count == 1 {
                self.args.app_id.clone()
            } else {
                format!("{}-{}", self.args.app_id, index)
            };
            let attributes = WindowAttributes::default()
                .with_title(&title)
                .with_platform_attributes(Box::new(
                    WindowAttributesWayland::default().with_name(&self.args.app_id, ""),
                ));
            match event_loop.create_window(attributes) {
                Ok(window) => {
                    let window_id = window.id();
                    match Surface::new(&self.context, window) {
                        Ok(surface) => {
                            surface.as_ref().request_redraw();
                            self.windows.insert(
                                window_id,
                                WindowState {
                                    surface,
                                    color: 0x003366 + index * 0x204040,
                                },
                            );
                            println!("fixture window {} app_id {}", title, self.args.app_id);
                        }
                        Err(err) => eprintln!("fixture error creating surface: {err}"),
                    }
                }
                Err(err) => eprintln!("fixture error creating window: {err}"),
            }
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &dyn ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                // A close request from the compositor closes just this window
                // (the harness's destructive close-windows step). The process
                // stays alive until the session itself goes away.
                self.windows.remove(&window_id);
            }
            WindowEvent::RedrawRequested => self.redraw(window_id),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &dyn ActiveEventLoop) {
        // Redraw continuously so the window always commits a buffer at the
        // size the compositor last configured. Presenting a single frame at
        // winit's initial default size leaves the window stuck there even when
        // niri re-tiles it.
        for state in self.windows.values() {
            state.surface.as_ref().request_redraw();
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse().map_err(|e| {
        format!(
            "{e}\nusage: {} --count N --app-id ID",
            std::env::args().next().unwrap_or_default()
        )
    })?;
    let event_loop = EventLoop::new()?;
    let context = Context::new(event_loop.owned_display_handle())?;
    event_loop.run_app(App {
        args,
        windows: HashMap::new(),
        context,
    })?;
    Ok(())
}