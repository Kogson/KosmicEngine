// SPDX-License-Identifier: GPL-3.0-only

//! A see-through surface behind the windows of every screen, for the player to draw into.

use std::{
    collections::HashSet,
    ffi::{OsString, c_void},
    io::Read,
    os::{fd::AsFd, unix::net::UnixStream},
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use cosmic_client_toolkit::{
    cosmic_protocols::{
        overlap_notify::v1::client::{
            zcosmic_overlap_notification_v1::{self, ZcosmicOverlapNotificationV1},
            zcosmic_overlap_notify_v1::ZcosmicOverlapNotifyV1,
        },
        session_lock_layer::v1::client::cosmic_session_lock_layer_manager_v1::CosmicSessionLockLayerManagerV1,
        toplevel_info::v1::client::zcosmic_toplevel_handle_v1::State as Is,
    },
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
    reexports::protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1,
    registry::{ProvidesRegistryState, RegistryState, SimpleGlobal},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure, SurfaceKind,
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
};
use wayland_backend::client::ObjectId;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    globals::registry_queue_init,
    protocol::{
        wl_output::{Transform, WlOutput},
        wl_shm::Format,
        wl_surface::WlSurface,
    },
};

/// What the player draws into.
#[derive(Clone)]
pub struct Target {
    pub surface: WlSurface,
    /// How the screen is called
    pub name: String,
    /// In pixels
    pub size: (u32, u32),
    /// So many pictures the screen shows in a second.
    pub rate: f32,
    /// In the units of the desktop. On a scaled screen these are larger than a pixel.
    units: (u32, u32),
    viewporter: WpViewporter,
    qh: QueueHandle<State>,
}

impl Target {
    /// Shows another surface, which has `size` pixels, as large as the screen. That starts with its next picture.
    ///
    /// # Safety
    /// It has to be a `wl_surface` of the same connection.
    pub unsafe fn fit(&self, other: *mut c_void) -> Result<WpViewport> {
        let backend = (self.surface.backend().upgrade()).context("The desktop is gone")?;
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), other.cast()) }?;
        let other = WlSurface::from_id(&Connection::from_backend(backend), id)?;
        let viewport = self.viewporter.get_viewport(&other, &self.qh, ());
        viewport.set_destination(self.units.0 as i32, self.units.1 as i32);
        Ok(viewport)
    }
}

/// How many pixels something has that is as large as the screen. `mode` has those of the screen, maybe turned. COSMIC
/// rounds the size, so it can be one more.
fn pixels(size: (u32, u32), mode: (i32, i32)) -> (u32, u32) {
    // Wayland counts scales in steps of 1/120.
    let scale = 120.0 * mode.0.max(mode.1) as f32 / size.0.max(size.1) as f32;
    let all = |units: u32| (units as f32 * scale.round() / 120.0).round() as u32;
    (all(size.0), all(size.1))
}

fn pixels_on(outputs: &OutputState, output: &WlOutput, size: (u32, u32)) -> (u32, u32) {
    let info = outputs.info(output);
    let mode = info.and_then(|info| info.modes.into_iter().find(|mode| mode.current));
    mode.map_or(size, |mode| pixels(size, mode.dimensions))
}

struct Sheet {
    output: WlOutput,
    layer: LayerSurface,
    viewport: WpViewport,
    /// Tells what else is there.
    others: Option<ZcosmicOverlapNotificationV1>,
    /// In the units of the desktop
    size: Option<(u32, u32)>,
    pixels: (u32, u32),
}

impl Drop for Sheet {
    fn drop(&mut self) {
        self.viewport.destroy();
        if let Some(others) = &self.others {
            others.destroy();
        }
    }
}

/// What we call our surfaces
const NAME: &str = "kosmicengine";

struct State {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layers: LayerShell,
    viewporter: SimpleGlobal<WpViewporter, 1>,
    overlaps: SimpleGlobal<ZcosmicOverlapNotifyV1, 1>,
    lock: SimpleGlobal<CosmicSessionLockLayerManagerV1, 1>,
    shm: Shm,
    windows: ToplevelInfoState,
    /// One see-through pixel, stretched over the screen. Without content of its own a surface shows no video either.
    pixel: Buffer,
    _pool: SlotPool,
    shown: bool,
    sheets: Vec<Sheet>,
    changed: bool,
    /// A screen came, or a wallpaper of someone else
    added: bool,
    /// The other wallpapers so far. The last one that came is on top.
    known: HashSet<String>,
    /// How often we were told of one, since our surfaces are there
    heard: usize,
}

pub struct Screen {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    /// How long the next [`Screen::listen`] may take
    patience: Duration,
}

const PATIENCE: Duration = Duration::from_millis(200);
/// Started by `kosmicengine.path`, the service is there before COSMIC's own wallpaper. That would come above the video,
/// which had to start again.
const PATIENCE_AT_LOGIN: Duration = Duration::from_millis(1500);

/// `kosmicengine.path` starts the service as soon as COSMIC's socket is there. COSMIC only says how it is called when it is
/// ready, most of a second later. Has to run before there are other threads. Tells whether there is a desktop.
pub fn find_desktop() -> bool {
    let folder = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default());
    let answers = |name: &OsString| UnixStream::connect(folder.join(name)).is_ok();
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| answers(&name)) {
        return true;
    }
    let files = std::fs::read_dir(&folder).into_iter().flatten().flatten();
    let mut names = files.map(|file| file.file_name());
    let found = names.find(|name| name.to_string_lossy().starts_with("wayland-") && answers(name));
    if let Some(name) = &found {
        // SAFETY: nothing else runs yet that could read it.
        unsafe { std::env::set_var("WAYLAND_DISPLAY", name) };
    }
    found.is_some()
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
            overlaps: SimpleGlobal::bind(&globals, &qh)?,
            lock: SimpleGlobal::bind(&globals, &qh)?,
            shm,
            windows: ToplevelInfoState::try_new(&registry, &qh).context("This is not COSMIC")?,
            registry,
            pixel,
            _pool: pool,
            shown: false,
            sheets: Vec::new(),
            changed: false,
            added: false,
            known: HashSet::new(),
            heard: 0,
        };
        // The screens, and what is on them
        queue.roundtrip(&mut state)?;
        queue.roundtrip(&mut state)?;
        Ok(Self {
            connection,
            queue,
            state,
            patience: match std::env::var_os("TRIGGER_UNIT") {
                Some(_) => PATIENCE_AT_LOGIN,
                None => PATIENCE,
            },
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
            let mut known = self.state.known.len();
            if shown {
                self.cover()?;
                self.listen()?;
                // One that we hear of for the first time may have come just after ours. The next try is above it.
                if known != self.state.known.len() {
                    known = self.state.known.len();
                    self.state.sheets.clear();
                    self.cover()?;
                }
            }
            self.state.added = known != self.state.known.len();
            self.state.changed = self.state.added;
        }
        self.connection.flush()?;
        Ok(())
    }

    fn cover(&mut self) -> Result<()> {
        self.state.heard = 0;
        let qh = self.queue.handle();
        for output in self.state.outputs.outputs() {
            self.state.cover(&qh, output)?;
        }
        // The desktop answers with their sizes.
        self.queue.roundtrip(&mut self.state)?;
        Ok(())
    }

    /// Waits until COSMIC told for each of our surfaces what else is there. It looks every 150 ms, and says nothing if
    /// there is nothing.
    fn listen(&mut self) -> Result<()> {
        let (quiet, _ringer) = UnixStream::pair()?;
        let start = Instant::now();
        let patience = std::mem::replace(&mut self.patience, PATIENCE);
        while self.state.heard < self.state.sheets.len()
            && let Some(rest) = patience.checked_sub(start.elapsed())
        {
            self.wait(&quiet, Some(rest))?;
        }
        Ok(())
    }

    /// After a screen or another wallpaper came, all of them get new surfaces: COSMIC's own may cover ours now.
    /// Nothing may play on the old ones any more.
    pub fn renew(&mut self) -> Result<()> {
        if self.state.added {
            self.show(false)?;
        }
        self.show(true)
    }

    pub fn surfaces(&self) -> Result<Vec<Target>> {
        let viewporter = self.state.viewporter.get()?;
        let sheets = self.state.sheets.iter();
        let targets = sheets.filter_map(|sheet| {
            let info = self.state.outputs.info(&sheet.output)?;
            let mode = info.modes.into_iter().find(|mode| mode.current);
            let mode = mode.filter(|mode| mode.refresh_rate > 0); // some have none
            Some(Target {
                surface: sheet.layer.wl_surface().clone(),
                name: info.name.unwrap_or_default(),
                size: sheet.pixels,
                rate: mode.map_or(60.0, |mode| mode.refresh_rate as f32 / 1000.0),
                units: sheet.size?,
                viewporter: viewporter.clone(),
                qh: self.queue.handle(),
            })
        });
        Ok(targets.collect())
    }

    /// The size in pixels and the pictures a second of every screen
    pub fn modes(&self) -> Vec<((u32, u32), f64)> {
        let outputs = &self.state.outputs;
        let infos = outputs.outputs().filter_map(|output| outputs.info(&output));
        let modes = infos.filter_map(|info| info.modes.into_iter().find(|mode| mode.current));
        modes
            .map(|mode| {
                let (width, height) = mode.dimensions;
                let size = (width.max(0) as u32, height.max(0) as u32);
                (size, f64::from(mode.refresh_rate) / 1000.0)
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
        let layer = self.layers.create_layer_surface(
            qh,
            surface,
            Layer::Background,
            Some(NAME),
            Some(&output),
        );
        layer.set_anchor(Anchor::all());
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        // Clicks go through to whatever the desktop has there.
        layer.set_input_region(Some(Region::new(&self.compositor)?.wl_region()));
        // COSMIC's own wallpaper is behind the lock screen too.
        if let (Ok(lock), SurfaceKind::Wlr(surface)) = (self.lock.get(), layer.kind()) {
            lock.set_show_on_lock(surface);
        }
        layer.commit();
        self.sheets.push(Sheet {
            output,
            layer,
            viewport,
            others: None,
            size: None,
            pixels: (0, 0),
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
        qh: &QueueHandle<Self>,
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
            if let (None, Ok(overlaps), SurfaceKind::Wlr(layer)) =
                (&sheet.others, self.overlaps.get(), layer.kind())
            {
                sheet.others = Some(overlaps.notify_on_overlap(layer, qh, ()));
            }
            let pixels = pixels_on(&self.outputs, &sheet.output, (width, height));
            self.changed |= sheet.size.replace((width, height)) != Some((width, height));
            self.changed |= std::mem::replace(&mut sheet.pixels, pixels) != pixels;
        }
    }
}

/// COSMIC starts its own wallpaper about when it starts us, and starts it again if it ends.
impl Dispatch<ZcosmicOverlapNotificationV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZcosmicOverlapNotificationV1,
        event: zcosmic_overlap_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zcosmic_overlap_notification_v1::Event::LayerEnter {
            identifier,
            namespace,
            layer: WEnum::Value(zwlr_layer_shell_v1::Layer::Background),
            ..
        } = event
            && namespace != NAME
        {
            state.heard += 1;
            if state.known.insert(identifier) {
                state.changed = true;
                state.added = true;
            }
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

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        for sheet in self
            .sheets
            .iter_mut()
            .filter(|sheet| sheet.output == output)
        {
            let Some(size) = sheet.size else { continue };
            let pixels = pixels_on(&self.outputs, &output, size);
            self.changed |= std::mem::replace(&mut sheet.pixels, pixels) != pixels;
        }
    }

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
delegate_simple!(State, ZcosmicOverlapNotifyV1, 1);
delegate_simple!(State, CosmicSessionLockLayerManagerV1, 1);
delegate_toplevel_info!(State);
wayland_client::delegate_noop!(State: ignore WpViewport);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scaled_screen_gets_all_its_pixels() {
        assert_eq!(pixels((2560, 1440), (2560, 1440)), (2560, 1440));
        assert_eq!(pixels((1920, 1080), (3840, 2160)), (3840, 2160)); // 200 %
        assert_eq!(pixels((2194, 1234), (3840, 2160)), (3840, 2160)); // 175 %
        // At 150 % COSMIC makes the screen half a pixel wider than it is, and draws that one too.
        assert_eq!(pixels((1707, 960), (2560, 1440)), (2561, 1440));
        assert_eq!(pixels((1080, 1920), (3840, 2160)), (2160, 3840)); // turned
    }
}
