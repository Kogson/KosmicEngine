// SPDX-License-Identifier: GPL-3.0-only

//! Follows the mouse, for scenes that turn with it. COSMIC tells whoever records the screen where it is, also above windows.
//! We ask for nothing else, so nothing gets recorded.

use std::{
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Once,
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use rustix::event::{PollFd, PollFlags, poll};
use sctk::reexports::protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    },
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_output::{self, Transform, WlOutput},
        wl_pointer::WlPointer,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};

/// A mouse moves up to 8000 times a second, and no screen shows that.
const PAUSE: Duration = Duration::from_millis(16);

/// Whoever follows it. It ends with this.
pub struct Mouse(#[expect(dead_code)] UnixStream);

/// `moved` hears where it is on the screen with this name, from 0 to 1, or that it is somewhere else.
pub fn follow(
    screen: String,
    mut moved: impl FnMut(Option<(f32, f32)>) + Send + 'static,
) -> Result<Mouse> {
    let (enough, ours) = UnixStream::pair()?;
    thread::spawn(move || {
        if let Err(err) = run(&screen, &ours, &mut moved) {
            static TOLD: Once = Once::new();
            TOLD.call_once(|| eprintln!("Scenes can't follow the mouse: {err:#}"));
        }
    });
    Ok(Mouse(enough))
}

#[derive(Default)]
struct State {
    outputs: Vec<Output>,
    /// Where it is on ours
    place: Option<(i32, i32)>,
    moved: bool,
}

struct Output {
    output: WlOutput,
    name: String,
    /// As it is built, in pixels
    size: (i32, i32),
    turned: Transform,
}

/// On a connection of its own. Each news on the other one wakes up everyone who draws.
fn run(
    screen: &str,
    enough: &UnixStream,
    moved: &mut impl FnMut(Option<(f32, f32)>),
) -> Result<()> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();
    let mut state = State::default();
    globals.contents().with_list(|all| {
        for one in all.iter().filter(|one| one.interface == "wl_output") {
            // Since version 4 they say how they are called.
            let output = (globals.registry()).bind(one.name, one.version.min(4), &qh, ());
            state.outputs.push(Output {
                output,
                name: String::new(),
                size: (0, 0),
                turned: Transform::Normal,
            });
        }
    });
    let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
    let sources: ExtOutputImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, ())?;
    let captures: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, ())?;
    queue.roundtrip(&mut state)?;
    let ours = state.outputs.iter().position(|one| one.name == screen);
    let ours = ours.context("The screen is gone")?;
    let source = sources.create_source(&state.outputs[ours].output, &qh, ());
    captures.create_pointer_cursor_session(&source, &seat.get_pointer(&qh, ()), &qh, ());
    loop {
        queue.dispatch_pending(&mut state)?;
        if std::mem::take(&mut state.moved) {
            let Output { size, turned, .. } = state.outputs[ours];
            let part = |place: i32, all: i32| place as f32 / all.max(1) as f32;
            let place = state.place.map(|(x, y)| (part(x, size.0), part(y, size.1)));
            moved(place.map(|place| upright(place, turned)));
            thread::sleep(PAUSE);
        }
        connection.flush()?;
        let Some(reading) = queue.prepare_read() else {
            continue;
        };
        let [news, enough] = {
            let desktop = reading.connection_fd();
            let mut both = [
                PollFd::new(&desktop, PollFlags::IN),
                PollFd::from_borrowed_fd(enough.as_fd(), PollFlags::IN),
            ];
            match poll(&mut both, None) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(err) => return Err(err.into()),
            }
            both.map(|one| !one.revents().is_empty())
        };
        if enough {
            return Ok(());
        }
        if news {
            reading.read()?;
        }
    }
}

/// COSMIC counts in pixels as the screen has them, from 0 to 1 here. On a turned one that is not how it is seen.
fn upright((x, y): (f32, f32), turned: Transform) -> (f32, f32) {
    match turned {
        Transform::_90 => (y, 1.0 - x),
        Transform::_180 => (1.0 - x, 1.0 - y),
        Transform::_270 => (1.0 - y, x),
        Transform::Flipped => (1.0 - x, y),
        Transform::Flipped90 => (y, x),
        Transform::Flipped180 => (x, 1.0 - y),
        Transform::Flipped270 => (1.0 - y, 1.0 - x),
        _ => (x, y),
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        event: ext_image_copy_capture_cursor_session_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_cursor_session_v1::Event;
        state.place = match event {
            Event::Position { x, y } => Some((x, y)),
            Event::Leave => None,
            _ => return,
        };
        state.moved = true;
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(one) = state.outputs.iter_mut().find(|one| one.output == *output) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => one.name = name,
            wl_output::Event::Geometry {
                transform: WEnum::Value(turned),
                ..
            } => one.turned = turned,
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => one.size = (width, height),
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore WlPointer);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    /// The place near the upper left corner, where it is on a screen that someone turned
    #[test]
    fn a_turned_screen_turns_the_mouse_too() {
        for (turned, place) in [
            (Transform::Normal, (0.2, 0.1)),
            (Transform::_90, (0.9, 0.2)),
            (Transform::_180, (0.8, 0.9)),
            (Transform::_270, (0.1, 0.8)),
            (Transform::Flipped, (0.8, 0.1)),
            (Transform::Flipped90, (0.1, 0.2)),
            (Transform::Flipped180, (0.2, 0.9)),
            (Transform::Flipped270, (0.9, 0.8)),
        ] {
            let (x, y) = upright(place, turned);
            assert!(
                (x - 0.2).abs() < 1e-6 && (y - 0.1).abs() < 1e-6,
                "{turned:?}"
            );
        }
    }
}
