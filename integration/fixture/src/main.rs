//! Provide deterministic winit windows for the T-015 integration harness.
//!
//! Open `--count` windows and set their Wayland application ids to `--app-id`
//! through winit. A compositor close request closes an individual window. Keep
//! the fixture process alive until the harness ends the nested session and the
//! compositor disconnects. This prevents the harness from racing a process that
//! exits on its own.
//!
//! Each window presents solid-color frames through softbuffer. A compositor
//! maps an xdg surface only after the client commits a buffer. A fixture that
//! creates a window without drawing remains unmapped.
//!
//! Nested Niri exposes the fixture's app_id to Nirivana for every mapped
//! toplevel. Nirivana can then infer applications and match restored windows
//! deterministically. See AC-002 and AC-003.

use std::collections::HashMap;
use std::error::Error;
use std::num::NonZeroU32;

use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, OwnedDisplayHandle};
use winit::platform::wayland::WindowAttributesWayland;
use winit::window::{WindowAttributes, WindowId};

#[derive(Debug)]
struct Args {
    count: u32,
    app_id: String,
}

impl Args {
    fn parse() -> Result<Self, String> {
        Self::parse_from(std::env::args().skip(1))
    }

    fn parse_from(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut count = 1;
        let mut app_id = String::from("nirivana-fixture");
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--count" => {
                    count = it
                        .next()
                        .ok_or("--count requires a value")?
                        .parse()
                        .map_err(|e| format!("invalid --count value: {e}"))?
                }
                "--app-id" => app_id = it.next().ok_or("--app-id requires a value")?,
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        Ok(Self { count, app_id })
    }
}

fn usage(program: &str) -> String {
    format!("Usage: {program} [--count N] [--app-id ID]")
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
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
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
                        Err(err) => eprintln!("fixture failed to create surface: {err}"),
                    }
                }
                Err(err) => eprintln!("fixture failed to create window: {err}"),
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
                // The harness's destructive close-windows step closes only this
                // window. Keep the process alive until the session ends.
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
            "{e}\n{}",
            usage(&std::env::args().next().unwrap_or_default())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn args_default_to_one_fixture_window() {
        let args = Args::parse_from(Vec::new()).unwrap();

        assert_eq!(args.count, 1);
        assert_eq!(args.app_id, "nirivana-fixture");
    }

    #[test]
    fn args_accept_count_and_app_id() {
        let args =
            Args::parse_from(strings(&["--count", "3", "--app-id", "com.test.fixture"])).unwrap();

        assert_eq!(args.count, 3);
        assert_eq!(args.app_id, "com.test.fixture");
    }

    #[test]
    fn args_report_exact_errors() {
        let cases = [
            (&["--count"][..], "--count requires a value"),
            (
                &["--count", "many"][..],
                "invalid --count value: invalid digit found in string",
            ),
            (&["--app-id"][..], "--app-id requires a value"),
            (&["--unknown"][..], "unknown argument: --unknown"),
        ];

        for (args, expected) in cases {
            assert_eq!(Args::parse_from(strings(args)).unwrap_err(), expected);
        }
    }

    #[test]
    fn usage_marks_arguments_as_optional() {
        assert_eq!(
            usage("nirivana-fixture"),
            "Usage: nirivana-fixture [--count N] [--app-id ID]"
        );
    }
}
