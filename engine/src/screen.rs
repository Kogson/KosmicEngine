// SPDX-License-Identifier: GPL-3.0-only

//! A see-through surface behind the windows of every screen, for the player to draw into.

use std::{
    io::Read,
    os::{fd::AsFd, unix::net::UnixStream},
    time::Duration,
};

use anyhow::{Context, Result};
use cosmic_client_toolkit::{
    cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_handle_v1::State as Is,
    delegate_toplevel_info,
    toplevel_info::{ToplevelInfoHandler, ToplevelInfoState},
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use sctk::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    delegate_simple,
    output::{OutputHandler, OutputState},
    reexports::protocols::{
        ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
        wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    registry::{ProvidesRegistryState, RegistryState, SimpleGlobal},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    globals::registry_queue_init,
    protocol::{
        wl_output::{Transform, WlOutput},
        wl_shm::Format,
        wl_surface::WlSurface,
    },
};

/// What the player draws into.
pub struct Target {
    pub surface: WlSurface,
    /// In the units of the desktop, so on a scaled screen it has more pixels than this.
    pub size: (u32, u32),
}

struct Sheet {
    output: WlOutput,
    layer: LayerSurface,
    viewport: WpViewport,
    size: Option<(u32, u32)>,
}

impl Drop for Sheet {
    fn drop(&mut self) {
        self.viewport.destroy();
    }
}

struct State {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layers: LayerShell,
    viewporter: SimpleGlobal<WpViewporter, 1>,
    shm: Shm,
    windows: ToplevelInfoState,
    /// One see-through pixel, stretched over the screen. Without content of its own a surface shows no video either.
    pixel: Buffer,
    _pool: SlotPool,
    shown: bool,
    sheets: Vec<Sheet>,
    changed: bool,
    /// A screen came
    added: bool,
}

pub struct Screen {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
}

impl Screen {
    pub fn new() -> Result<Self> {
        let connection = Connection::connect_to_env().context("There is no Wayland desktop")?;
        let (globals, mut queue) = registry_queue_init(&connection)?;
        let qh = queue.handle();
        let shm = Shm::bind(&globals, &qh)?;
        let mut pool = SlotPool::new(4, &shm)?;
        let (pixel, bytes) = pool.create_buffer(1, 1, 4, Format::Argb8888)?;
        bytes.fill(0);
        let registry = RegistryState::new(&globals);
        let mut state = State {
            outputs: OutputState::new(&globals, &qh),
            compositor: CompositorState::bind(&globals, &qh)?,
            layers: LayerShell::bind(&globals, &qh)
                .context("This desktop has no room for a wallpaper")?,
            viewporter: SimpleGlobal::bind(&globals, &qh)?,
            shm,
            windows: ToplevelInfoState::try_new(&registry, &qh).context("This is not COSMIC")?,
            registry,
            pixel,
            _pool: pool,
            shown: false,
            sheets: Vec::new(),
            changed: false,
            added: false,
        };
        // The screens, and what is on them
        queue.roundtrip(&mut state)?;
        queue.roundtrip(&mut state)?;
        Ok(Self {
            connection,
            queue,
            state,
        })
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Puts the surfaces on every screen, or takes them away. Without a video there is nothing to pay for.
    pub fn show(&mut self, shown: bool) -> Result<()> {
        if self.state.shown != shown {
            self.state.shown = shown;
            self.state.sheets.clear();
            if shown {
                let qh = self.queue.handle();
                for output in self.state.outputs.outputs() {
                    self.state.cover(&qh, output)?;
                }
                // The desktop answers with their sizes.
                self.queue.roundtrip(&mut self.state)?;
            }
            self.state.changed = false;
            self.state.added = false;
        }
        self.connection.flush()?;
        Ok(())
    }

    /// After a screen came, all of them get new surfaces: COSMIC's own wallpaper may have come after ours and cover it.
    /// Nothing may play on the old ones any more.
    pub fn renew(&mut self) -> Result<()> {
        if self.state.added {
            self.show(false)?;
        }
        self.show(true)
    }

    pub fn surfaces(&self) -> Vec<Target> {
        let sheets = self.state.sheets.iter();
        sheets
            .filter_map(|sheet| {
                Some(Target {
                    surface: sheet.layer.wl_surface().clone(),
                    size: sheet.size?,
                })
            })
            .collect()
    }

    /// Whether a screen came, went or got another size since the last time.
    pub fn changed(&mut self) -> bool {
        std::mem::take(&mut self.state.changed)
    }

    /// Whether someone is in a fullscreen window right now, like a game or a film.
    pub fn fullscreen(&self) -> bool {
        self.in_front(Is::Fullscreen)
    }

    pub fn maximized(&self) -> bool {
        self.in_front(Is::Maximized)
    }

    fn in_front(&self, how: Is) -> bool {
        (self.state.windows.toplevels())
            .any(|window| window.state.contains(&how) && window.state.contains(&Is::Activated))
    }

    /// Sleeps until the desktop has news, `bell` rings or the time is over. Tells whether it was the bell.
    pub fn wait(&mut self, bell: &UnixStream, time: Option<Duration>) -> Result<bool> {
        self.queue.dispatch_pending(&mut self.state)?;
        self.connection.flush()?;
        let mut rang = false;
        if let Some(reading) = self.queue.prepare_read() {
            let time = time.map(|time| Timespec {
                tv_sec: time.as_secs().try_into().unwrap_or(i64::MAX),
                tv_nsec: time.subsec_nanos().into(),
            });
            let news = {
                let desktop = reading.connection_fd();
                let mut both = [
                    PollFd::new(&desktop, PollFlags::IN),
                    PollFd::from_borrowed_fd(bell.as_fd(), PollFlags::IN),
                ];
                match poll(&mut both, time.as_ref()) {
                    Ok(_) | Err(rustix::io::Errno::INTR) => {}
                    Err(err) => return Err(err.into()),
                }
                rang = !both[1].revents().is_empty();
                !both[0].revents().is_empty()
            };
            if news {
                reading.read()?;
            }
        }
        if rang {
            // However often it rang
            let _ = (&*bell).read(&mut [0; 256])?;
        }
        self.queue.dispatch_pending(&mut self.state)?;
        Ok(rang)
    }
}

impl State {
    fn cover(&mut self, qh: &QueueHandle<Self>, output: WlOutput) -> Result<()> {
        let surface = self.compositor.create_surface(qh);
        let viewport = self.viewporter.get()?.get_viewport(&surface, qh, ());
        let name = Some("kosmicengine");
        let layer =
            self.layers
                .create_layer_surface(qh, surface, Layer::Background, name, Some(&output));
        layer.set_anchor(Anchor::all());
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        // Clicks go through to whatever the desktop has there.
        layer.set_input_region(Some(Region::new(&self.compositor)?.wl_region()));
        layer.commit();
        self.sheets.push(Sheet {
            output,
            layer,
            viewport,
            size: None,
        });
        Ok(())
    }
}

impl State {
    /// The surface stays until its player is gone, but gets no new one.
    fn lost(&mut self, which: impl Fn(&Sheet) -> bool) {
        for sheet in self.sheets.iter_mut().filter(|sheet| which(sheet)) {
            self.changed |= sheet.size.take().is_some();
        }
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.lost(|sheet| sheet.layer.wl_surface() == layer.wl_surface());
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let (width, height) = configure.new_size;
        let sheet =
            (self.sheets.iter_mut()).find(|sheet| sheet.layer.wl_surface() == layer.wl_surface());
        if let Some(sheet) = sheet
            && width > 0
            && height > 0
        {
            sheet.viewport.set_destination(width as i32, height as i32);
            if self.pixel.attach_to(layer.wl_surface()).is_err() {
                // It is in use already, by this or another surface, and never changes.
                layer
                    .wl_surface()
                    .attach(Some(self.pixel.wl_buffer()), 0, 0);
            }
            layer.wl_surface().damage_buffer(0, 0, 1, 1);
            layer.commit();
            self.changed |= sheet.size.replace((width, height)) != Some((width, height));
        }
    }
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        self.added |= self.shown;
        self.changed |= self.shown;
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.lost(|sheet| sheet.output == output);
    }
}

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}

impl ToplevelInfoHandler for State {
    fn toplevel_info_state(&mut self) -> &mut ToplevelInfoState {
        &mut self.windows
    }
    fn new_toplevel(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ExtForeignToplevelHandleV1,
    ) {
    }
    fn update_toplevel(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ExtForeignToplevelHandleV1,
    ) {
    }
    fn toplevel_closed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ExtForeignToplevelHandleV1,
    ) {
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl AsMut<SimpleGlobal<WpViewporter, 1>> for State {
    fn as_mut(&mut self) -> &mut SimpleGlobal<WpViewporter, 1> {
        &mut self.viewporter
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_compositor!(State);
delegate_layer!(State);
delegate_output!(State);
delegate_registry!(State);
delegate_shm!(State);
delegate_simple!(State, WpViewporter, 1);
delegate_toplevel_info!(State);
wayland_client::delegate_noop!(State: ignore WpViewport);
